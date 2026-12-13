//! Memory-mapped Arrow IPC chunk store.
//!
//! Layout of a partition directory:
//!
//! ```text
//! CURRENT                  generation number of the live manifest
//! manifest-00000007.json   the segments of generation 7 and their removed rows
//! seg-00000005.arrow       immutable Arrow IPC file written by generation 5
//! chunks-00000003.arrow    a segment written by brok 0.17 and earlier
//! ```
//!
//! A commit writes only what changed: the new rows go into one new segment
//! and the rows that disappeared are recorded in the manifest (they stay in
//! their segment until it is merged). Segments are never modified after being
//! written, which makes memory mapping them sound and lets concurrent readers
//! (e.g. `brok search` while `brok run` indexes) keep using the segments of an
//! older manifest until they reopen. Record batches are decoded zero-copy
//! straight from the mapping, so the resident memory is whatever pages the OS
//! decides to keep around.
//!
//! Small segments are merged when there are too many, and a segment that is
//! mostly removed rows is rewritten, so removed content leaves the disk then.
//! An index written by brok 0.17 or earlier has no manifest: its one file is a
//! segment, and the first commit writes the manifest next to it.
//!
//! Above a number of chunks (`index.ann_threshold`) a big segment also gets a
//! sidecar `<segment>.ann`: an approximate nearest neighbour graph over its
//! vectors (ADR 0029, [`super::ann`]). A sidecar belongs to one immutable
//! segment, so it never goes stale: a merge writes a new segment and a new
//! graph, rows that disappear are skipped at search time, and small new
//! segments are scanned. A missing, damaged or foreign sidecar is ignored and
//! the segment is scanned, as before. brok versions without graphs ignore
//! the files (and remove them with the segment they belong to).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::BufWriter;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use arrow_array::{BooleanArray, RecordBatch};
use arrow_buffer::Buffer;
use arrow_ipc::convert::fb_to_schema;
use arrow_ipc::reader::{FileDecoder, read_footer_length};
use arrow_ipc::root_as_footer;
use arrow_ipc::writer::FileWriter;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use super::ann::{self, Graph, MIN_RECALL, Params, VectorSource};
use crate::chunk::Chunk;
use crate::schema::{ChunkColumns, VectorFormat, chunk_schema, schema_dims, schema_format, to_record_batch};

pub(crate) const CURRENT: &str = "CURRENT";
/// Segments kept before the smallest are merged.
const MAX_SEGMENTS: usize = 8;
/// A segment with more than this share of removed rows is rewritten.
const REWRITE_SHARE: f64 = 0.25;
/// Generations a reader tries before giving up on a very busy writer.
const READ_ATTEMPTS: usize = 100;

/// Rows compared as one piece of work.
const SCAN_PIECE: usize = 2048;

/// A row's similarity to the query, and where it is: part and row.
type Scored = (f32, usize, usize);

fn by_rank(a: &Scored, b: &Scored) -> std::cmp::Ordering {
    b.0.total_cmp(&a.0).then_with(|| (a.1, a.2).cmp(&(b.1, b.2)))
}

/// Drops all but the `k` best rows, in no particular order.
fn keep_best(rows: &mut Vec<Scored>, k: usize) {
    if rows.len() > k {
        rows.select_nth_unstable_by(k, by_rank);
        rows.truncate(k);
    }
}

/// What a generation is made of, as saved in `manifest-<generation>.json`.
#[derive(Serialize, Deserialize, Default)]
struct Manifest {
    segments: Vec<SegmentEntry>,
}

#[derive(Serialize, Deserialize)]
struct SegmentEntry {
    file: String,
    /// Rows of the segment (counted over all its batches) that were removed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed: Vec<u32>,
}

/// One record batch of a segment.
struct Part {
    batch: RecordBatch,
    /// Index of the batch's first row inside its segment.
    first: usize,
    /// Per row: removed. Empty when no row of this batch is.
    removed: Vec<bool>,
}

impl Part {
    fn is_removed(&self, row: usize) -> bool {
        self.removed.get(row).copied().unwrap_or(false)
    }

    /// The rows that are still live.
    fn live_batch(&self) -> Result<RecordBatch> {
        if self.removed.is_empty() {
            return Ok(self.batch.clone());
        }
        let keep: BooleanArray = self.removed.iter().map(|&removed| Some(!removed)).collect();
        Ok(arrow_select::filter::filter_record_batch(&self.batch, &keep)?)
    }
}

struct Segment {
    file: String,
    parts: Vec<Part>,
    /// The segment's graph, read the first time it is needed.
    graph: Mutex<GraphSlot>,
}

enum GraphSlot {
    Unread,
    Read(Option<Arc<Graph>>),
}

/// The record batches of a segment with their columns bound.
type Bound<'a> = Vec<(&'a Part, ChunkColumns<'a>)>;

fn bind(segment: &Segment) -> Option<Bound<'_>> {
    segment.parts.iter().map(|part| ChunkColumns::new(&part.batch).ok().map(|columns| (part, columns))).collect()
}

/// The vectors of some batches of a store, numbered as the rows of their segment.
struct SegmentVectors<'a> {
    parts: &'a [(&'a Part, ChunkColumns<'a>)],
    rows: usize,
    dims: usize,
}

impl<'a> SegmentVectors<'a> {
    fn new(parts: &'a [(&'a Part, ChunkColumns<'a>)], dims: usize) -> Self {
        Self { parts, rows: parts.iter().map(|(part, _)| part.batch.num_rows()).sum(), dims }
    }

    /// The batch a row is in (its index in `parts`) and the row inside it.
    fn locate(&self, row: usize) -> Option<(usize, usize)> {
        let at = self.parts.partition_point(|(part, _)| part.first <= row).checked_sub(1)?;
        let inside = row - self.parts[at].0.first;
        (inside < self.parts[at].1.len()).then_some((at, inside))
    }
}

impl VectorSource for SegmentVectors<'_> {
    fn rows(&self) -> usize {
        self.rows
    }

    fn dims(&self) -> usize {
        self.dims
    }

    fn load(&self, row: usize, out: &mut [f32]) -> bool {
        self.locate(row).is_some_and(|(at, inside)| self.parts[at].1.vector_into(inside, out))
    }

    fn similarity(&self, row: usize, query: &[f32]) -> Option<f32> {
        let (at, inside) = self.locate(row)?;
        self.parts[at].1.similarity(inside, query)
    }
}

fn graph_name(segment: &str) -> String {
    format!("{}.ann", segment.strip_suffix(".arrow").unwrap_or(segment))
}

impl Segment {
    fn rows(&self) -> usize {
        self.parts.iter().map(|part| part.batch.num_rows()).sum()
    }

    fn removed(&self) -> usize {
        self.parts.iter().map(|part| part.removed.iter().filter(|&&removed| removed).count()).sum()
    }

    fn live(&self) -> usize {
        self.rows() - self.removed()
    }

    /// The segment's graph, if it has an intact one made for these vectors.
    fn graph(&self, dir: &Path, dims: usize) -> Option<Arc<Graph>> {
        let mut slot = self.graph.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*slot, GraphSlot::Unread) {
            *slot = GraphSlot::Read(self.read_graph(dir, dims));
        }
        match &*slot {
            GraphSlot::Read(graph) => graph.clone(),
            GraphSlot::Unread => None,
        }
    }

    fn read_graph(&self, dir: &Path, dims: usize) -> Option<Arc<Graph>> {
        let path = dir.join(graph_name(&self.file));
        // Mapped, not read into memory: the links are copied once, into the
        // graph, and the mapping is dropped after this function.
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => {
                tracing::warn!(file = %path.display(), "cannot read the vector graph; searching exactly: {e}");
                return None;
            }
        };
        // SAFETY: a graph file is written once and renamed into place (see
        // `write_atomic`), never modified afterwards, like the segment files.
        #[allow(unsafe_code)]
        let bytes = match unsafe { memmap2::Mmap::map(&file) } {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!(file = %path.display(), "cannot read the vector graph; searching exactly: {e}");
                return None;
            }
        };
        let graph = match Graph::from_bytes(&bytes) {
            Ok(graph) => graph,
            Err(e) => {
                tracing::warn!(file = %path.display(), "ignoring a damaged vector graph; searching exactly: {e:#}");
                return None;
            }
        };
        let bound = bind(self)?;
        let vectors = SegmentVectors::new(&bound, dims);
        if graph.rows() != vectors.rows || graph.fingerprint() != ann::fingerprint(&vectors) {
            tracing::warn!(file = %path.display(), "ignoring a vector graph made for other data; searching exactly");
            return None;
        }
        Some(Arc::new(graph))
    }

    fn entry(&self) -> SegmentEntry {
        let removed = self
            .parts
            .iter()
            .flat_map(|part| {
                let first = part.first;
                part.removed
                    .iter()
                    .enumerate()
                    .filter(|(_, removed)| **removed)
                    .map(move |(row, _)| (first + row) as u32)
            })
            .collect();
        SegmentEntry { file: self.file.clone(), removed }
    }
}

/// See the module documentation.
pub struct ArrowStore {
    dir: PathBuf,
    dims: Option<usize>,
    format: VectorFormat,
    generation: u64,
    segments: Vec<Segment>,
    /// Live chunk id to (segment, part, row).
    ids: HashMap<String, (usize, usize, usize)>,
    pending_deletes: HashSet<String>,
    pending_appends: Vec<RecordBatch>,
    ann: ann::Settings,
    /// A graph could not be written: not tried again by this process.
    ann_failed: AtomicBool,
}

impl ArrowStore {
    /// Opens the live generation in `dir`, creating the directory if needed.
    pub fn open(dir: &Path, dims: Option<usize>) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let (generation, segments) = read_live(dir, read_generation)?;
        let schema = segments.iter().flat_map(|segment| segment.parts.first()).next().map(|part| part.batch.schema());
        // Existing data keeps its own layout; `dims` only applies to new stores.
        let dims = schema.as_ref().map_or(dims, |schema| schema_dims(schema));
        let format = schema.as_ref().and_then(|schema| schema_format(schema)).unwrap_or_default();
        let mut store = Self {
            dir: dir.to_path_buf(),
            dims,
            format,
            generation,
            segments,
            ids: HashMap::new(),
            pending_deletes: HashSet::new(),
            pending_appends: Vec::new(),
            ann: ann::Settings::default(),
            ann_failed: AtomicBool::new(false),
        };
        store.rebuild_id_map()?;
        Ok(store)
    }

    pub(crate) fn dims(&self) -> Option<usize> {
        self.dims
    }

    /// Sets when graphs are built and used (`index.ann`).
    pub(crate) fn set_ann(&mut self, settings: ann::Settings) {
        self.ann = settings;
    }

    /// Live rows, counted over the segments (also the ones just written).
    fn live_rows(&self) -> usize {
        self.segments.iter().map(Segment::live).sum()
    }

    /// Whether graphs are built and used now.
    fn ann_active(&self) -> bool {
        self.ann.enabled && self.dims.is_some() && self.live_rows() >= self.ann.threshold
    }

    /// Makes an empty store write another format, as older versions did.
    #[cfg(test)]
    pub(crate) fn set_format(&mut self, format: VectorFormat) {
        assert!(self.segments.is_empty(), "the store already has a format");
        self.format = format;
    }

    pub(crate) fn format(&self) -> VectorFormat {
        self.format
    }

    pub(crate) fn count(&self) -> usize {
        self.ids.len()
    }

    pub(crate) fn delete_paths(&mut self, paths: &[String]) {
        self.pending_deletes.extend(paths.iter().cloned());
    }

    pub(crate) fn append(&mut self, chunks: &[Chunk], vectors: Option<&[Vec<f32>]>) -> Result<()> {
        self.pending_appends.push(to_record_batch(chunks, vectors, self.dims, self.format)?);
        Ok(())
    }

    pub(crate) fn commit(&mut self) -> Result<()> {
        if self.pending_deletes.is_empty() && self.pending_appends.is_empty() {
            // Nothing to write, but a store that grew past the threshold, or
            // came from a brok without graphs, gets them now.
            self.build_graphs();
            return Ok(());
        }
        let result = self.publish();
        if result.is_err() {
            // The marks made on the way are not published: go back to what is.
            if let Ok((generation, segments)) = read_live(&self.dir, read_generation) {
                self.generation = generation;
                self.segments = segments;
                let _ = self.rebuild_id_map();
            }
        }
        result
    }

    fn publish(&mut self) -> Result<()> {
        let generation = self.generation + 1;
        let schema = chunk_schema(self.dims, self.format);

        // Rows that disappear are marked, not rewritten.
        if !self.pending_deletes.is_empty() {
            for segment in &mut self.segments {
                for part in &mut segment.parts {
                    let columns = ChunkColumns::new(&part.batch)?;
                    let removed: Vec<bool> = (0..columns.len())
                        .map(|row| part.is_removed(row) || self.pending_deletes.contains(columns.path(row)))
                        .collect();
                    if removed.iter().any(|&removed| removed) {
                        part.removed = removed;
                    }
                }
            }
        }

        // The new rows form one segment.
        if self.pending_appends.iter().any(|batch| batch.num_rows() > 0) {
            let batch = arrow_select::concat::concat_batches(&schema, &self.pending_appends)?;
            let file = segment_name(generation, "");
            write_ipc(&self.dir.join(&file), &schema, std::slice::from_ref(&batch))?;
            self.segments.push(read_segment(&self.dir, &file, &[])?);
        }

        self.merge(generation, &schema)?;
        // Before the manifest: whoever reads the new generation finds the graphs.
        self.build_graphs();

        let manifest = Manifest { segments: self.segments.iter().map(Segment::entry).collect() };
        brok_core::fsutil::write_atomic(&self.dir.join(manifest_name(generation)), &serde_json::to_vec(&manifest)?)?;
        brok_core::fsutil::write_atomic(&self.dir.join(CURRENT), generation.to_string().as_bytes())?;

        self.pending_deletes.clear();
        self.pending_appends.clear();
        self.generation = generation;
        self.rebuild_id_map()?;
        self.remove_stale_files();
        Ok(())
    }

    /// Drops segments without live rows, and rewrites into one new segment the
    /// ones that are mostly removed rows and, when there are too many segments,
    /// the smallest.
    fn merge(&mut self, generation: u64, schema: &arrow_schema::SchemaRef) -> Result<()> {
        self.segments.retain(|segment| segment.live() > 0);
        let mut group: Vec<bool> = self
            .segments
            .iter()
            .map(|segment| segment.removed() as f64 > segment.rows() as f64 * REWRITE_SHARE)
            .collect();
        if self.segments.len() > MAX_SEGMENTS {
            // Leave room for several more commits before the next merge.
            let keep = MAX_SEGMENTS / 2;
            let mut by_size: Vec<usize> = (0..self.segments.len()).collect();
            by_size.sort_by_key(|&i| self.segments[i].live());
            for &i in by_size.iter().take(self.segments.len() - keep + 1) {
                group[i] = true;
            }
        }
        if !group.contains(&true) {
            return Ok(());
        }
        let mut live = Vec::new();
        for (segment, merged) in self.segments.iter().zip(&group) {
            if *merged {
                for part in &segment.parts {
                    live.push(part.live_batch()?);
                }
            }
        }
        let batch = arrow_select::concat::concat_batches(schema, &live)?;
        drop(live);
        let file = segment_name(generation, "m");
        write_ipc(&self.dir.join(&file), schema, std::slice::from_ref(&batch))?;
        drop(batch);
        let merged = read_segment(&self.dir, &file, &[])?;
        let mut keep = group.iter();
        self.segments.retain(|_| !keep.next().copied().unwrap_or(false));
        self.segments.push(merged);
        Ok(())
    }

    /// Ids of the live chunks that have a vector.
    pub(crate) fn vector_ids(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (id, &(segment, part, row)) in &self.ids {
            let batch = &self.segments[segment].parts[part].batch;
            if ChunkColumns::new(batch).is_ok_and(|columns| columns.has_vector(row)) {
                out.push(id.clone());
            }
        }
        out.sort_unstable();
        out
    }

    /// The vectors of the live chunks `ids` that have one.
    pub(crate) fn vectors_of(&self, ids: &[String]) -> Vec<(String, Vec<f32>)> {
        let Some(dims) = self.dims else { return Vec::new() };
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(&(segment, part, row)) = self.ids.get(id) else { continue };
            let Ok(columns) = ChunkColumns::new(&self.segments[segment].parts[part].batch) else { continue };
            let mut vector = vec![0.0; dims];
            if columns.vector_into(row, &mut vector) {
                out.push((id.clone(), vector));
            }
        }
        out
    }

    pub(crate) fn get(&self, ids: &[String]) -> Result<Vec<Chunk>> {
        let mut chunks = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(&(segment, part, row)) = self.ids.get(id) {
                chunks.push(ChunkColumns::new(&self.segments[segment].parts[part].batch)?.chunk(row));
            }
        }
        Ok(chunks)
    }

    /// The `k` rows most similar to `query`, best first. Segments with a
    /// graph are searched through it when graphs are in use; every live row
    /// of the others is compared, in pieces spread over the cores. Equal
    /// scores keep the order of the rows, so the result does not depend on
    /// the threads.
    pub(crate) fn vector_search(&self, query: &[f32], k: usize) -> Vec<(String, f32)> {
        self.search_with(query, k, true)
    }

    /// Like [`Self::vector_search`] comparing every row: the oracle of recall checks.
    pub(crate) fn exact_vector_search(&self, query: &[f32], k: usize) -> Vec<(String, f32)> {
        self.search_with(query, k, false)
    }

    /// The graph of each segment that searches may use.
    fn usable_graphs(&self, query_len: usize) -> Vec<Option<Arc<Graph>>> {
        let dims = match self.dims {
            Some(dims) if dims == query_len && self.ann_active() => dims,
            _ => return vec![None; self.segments.len()],
        };
        self.segments
            .iter()
            .map(|segment| segment.graph(&self.dir, dims).filter(|graph| graph.recall() >= MIN_RECALL))
            .collect()
    }

    fn search_with(&self, query: &[f32], k: usize, allow_ann: bool) -> Vec<(String, f32)> {
        let graphs = if allow_ann { self.usable_graphs(query.len()) } else { vec![None; self.segments.len()] };
        let mut parts: Vec<(&Part, ChunkColumns<'_>)> = Vec::new();
        // The batches of each segment, in `parts`, and whether it has a graph.
        let mut ranges: Vec<Range<usize>> = Vec::with_capacity(self.segments.len());
        for segment in &self.segments {
            let start = parts.len();
            parts.extend(
                segment
                    .parts
                    .iter()
                    .filter_map(|part| ChunkColumns::new(&part.batch).ok().map(|columns| (part, columns))),
            );
            ranges.push(start..parts.len());
        }
        let scanned: Vec<usize> = ranges
            .iter()
            .zip(&graphs)
            .filter(|(_, graph)| graph.is_none())
            .flat_map(|(range, _)| range.clone())
            .collect();
        let pieces: Vec<(usize, usize)> = scanned
            .iter()
            .flat_map(|&p| (0..parts[p].1.len()).step_by(SCAN_PIECE).map(move |start| (p, start)))
            .collect();
        let scan = |(p, start): (usize, usize)| {
            let (part, columns) = &parts[p];
            let end = columns.len().min(start + SCAN_PIECE);
            let mut best: Vec<Scored> = (start..end)
                .filter(|&row| !part.is_removed(row))
                .filter_map(|row| columns.similarity(row, query).map(|similarity| (similarity, p, row)))
                .collect();
            keep_best(&mut best, k);
            best
        };
        let merge = |mut all: Vec<Scored>, more: Vec<Scored>| {
            all.extend(more);
            keep_best(&mut all, k);
            all
        };
        // A single piece is not worth handing to another thread.
        let mut best = if pieces.len() > 1 {
            pieces.into_par_iter().map(scan).reduce(Vec::new, merge)
        } else {
            pieces.into_iter().map(scan).fold(Vec::new(), merge)
        };
        if k > 0 && graphs.iter().any(Option::is_some) {
            let dims = query.len();
            let through_graphs: Vec<Scored> = ranges
                .iter()
                .zip(&graphs)
                .filter_map(|(range, graph)| graph.as_ref().map(|graph| (range, graph)))
                .collect::<Vec<_>>()
                .into_par_iter()
                .flat_map_iter(|(range, graph)| {
                    let vectors = SegmentVectors::new(&parts[range.clone()], dims);
                    let live = |row: u32| {
                        vectors.locate(row as usize).is_some_and(|(at, inside)| !vectors.parts[at].0.is_removed(inside))
                    };
                    graph
                        .search(&vectors, query, k, Params::default(), &live)
                        .into_iter()
                        .filter_map(|(score, row)| {
                            vectors.locate(row as usize).map(|(at, inside)| (score, range.start + at, inside))
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            best = merge(best, through_graphs);
        }
        best.sort_unstable_by(by_rank);
        best.into_iter().map(|(score, p, row)| (parts[p].1.id(row).to_owned(), score)).collect()
    }

    /// Writes the graph of every big segment that has none, when graphs are
    /// in use. A failure is logged and leaves the segment searched exactly.
    fn build_graphs(&self) {
        let Some(dims) = self.dims else { return };
        if !self.ann_active() || self.ann_failed.load(Ordering::Relaxed) {
            return;
        }
        for segment in &self.segments {
            if segment.live() < self.ann.min_rows || segment.graph(&self.dir, dims).is_some() {
                continue;
            }
            let Some(bound) = bind(segment) else { continue };
            let vectors = SegmentVectors::new(&bound, dims);
            let with_vector: usize =
                bound.iter().map(|(_, columns)| (0..columns.len()).filter(|&r| columns.has_vector(r)).count()).sum();
            if with_vector < self.ann.min_rows {
                continue;
            }
            let graph = Graph::build(&vectors, Params::default());
            let path = self.dir.join(graph_name(&segment.file));
            match brok_core::fsutil::write_atomic(&path, &graph.to_bytes()) {
                Ok(()) => {
                    *segment.graph.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                        GraphSlot::Read(Some(Arc::new(graph)));
                }
                Err(e) => {
                    tracing::warn!(file = %path.display(), "cannot write the vector graph; searching exactly: {e}");
                    self.ann_failed.store(true, Ordering::Relaxed);
                    return;
                }
            }
        }
    }

    /// What the graphs of this store are doing, for `brok status`.
    pub(crate) fn ann_status(&self) -> ann::Status {
        let mut status = ann::Status {
            enabled: self.ann.enabled,
            threshold: self.ann.threshold,
            chunks: self.live_rows(),
            segments: self.segments.len(),
            ..ann::Status::default()
        };
        let Some(dims) = self.dims else { return status };
        let mut lowest: Option<f32> = None;
        for segment in &self.segments {
            let path = self.dir.join(graph_name(&segment.file));
            let Some(size) = std::fs::metadata(&path).ok().map(|m| m.len()) else { continue };
            status.bytes += size;
            match segment.graph(&self.dir, dims) {
                Some(graph) if graph.recall() >= MIN_RECALL => {
                    status.graphs += 1;
                    status.rows += graph.present();
                    lowest = Some(lowest.map_or(graph.recall(), |l| l.min(graph.recall())));
                }
                _ => status.unusable += 1,
            }
        }
        status.build_recall = lowest.map(|recall| (recall * 100.0).round() as u8);
        status.active = self.ann_active() && status.graphs > 0;
        status
    }

    /// The share, in percent, of the exact top 10 that searches through the
    /// graphs return, over `queries` stored vectors spread over the store
    /// (each without itself). `None` when searches do not use graphs.
    pub(crate) fn ann_recall(&self, queries: usize) -> Option<u8> {
        if !self.ann_status().active || queries == 0 {
            return None;
        }
        let bound: Vec<(&Part, ChunkColumns<'_>)> = self
            .segments
            .iter()
            .flat_map(|segment| &segment.parts)
            .filter_map(|part| ChunkColumns::new(&part.batch).ok().map(|columns| (part, columns)))
            .collect();
        let rows: Vec<(usize, usize)> = bound
            .iter()
            .enumerate()
            .flat_map(|(p, (part, columns))| {
                (0..columns.len())
                    .filter(move |&row| !part.is_removed(row) && columns.has_vector(row))
                    .map(move |row| (p, row))
            })
            .collect();
        if rows.is_empty() {
            return None;
        }
        let (mut found, mut wanted) = (0usize, 0usize);
        for i in 0..queries {
            let (p, row) = rows[(rows.len() - 1) * i / (queries - 1).max(1)];
            let columns = &bound[p].1;
            let (own, query) = (columns.id(row), columns.vector(row)?);
            let without_own = |hits: Vec<(String, f32)>| -> Vec<String> {
                hits.into_iter().map(|hit| hit.0).filter(|id| id != own).take(10).collect()
            };
            let exact = without_own(self.exact_vector_search(&query, 11));
            let approximate = without_own(self.vector_search(&query, 11));
            found += exact.iter().filter(|id| approximate.contains(id)).count();
            wanted += exact.len();
        }
        Some(if wanted == 0 { 100 } else { (found as f64 * 100.0 / wanted as f64).round() as u8 })
    }

    fn rebuild_id_map(&mut self) -> Result<()> {
        self.ids.clear();
        for (s, segment) in self.segments.iter().enumerate() {
            for (p, part) in segment.parts.iter().enumerate() {
                let columns = ChunkColumns::new(&part.batch)?;
                for row in (0..columns.len()).filter(|&row| !part.is_removed(row)) {
                    self.ids.insert(columns.id(row).to_owned(), (s, p, row));
                }
            }
        }
        Ok(())
    }

    /// Removes what the live generation no longer uses, and what an
    /// interrupted commit left behind.
    fn remove_stale_files(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return };
        let mut live: HashSet<String> = self.segments.iter().map(|segment| segment.file.clone()).collect();
        live.extend(self.segments.iter().map(|segment| graph_name(&segment.file)));
        live.insert(manifest_name(self.generation));
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            if is_store_file(name) && !live.contains(name) {
                // May fail on Windows while another process maps it; retried next commit.
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

fn is_store_file(name: &str) -> bool {
    ["chunks-", "seg-", "manifest-"].iter().any(|prefix| name.starts_with(prefix))
}

/// The generation a store file was written by, if its name says.
pub(crate) fn file_generation(name: &str) -> Option<u64> {
    let rest = ["chunks-", "seg-", "manifest-"].iter().find_map(|prefix| name.strip_prefix(prefix))?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The files the live generation in `dir` is made of, `None` without one.
pub(crate) fn live_files(dir: &Path) -> Option<HashSet<String>> {
    let generation = current_generation(dir);
    if generation == 0 {
        return None;
    }
    let mut files = HashSet::from([manifest_name(generation)]);
    match read_manifest_file(dir, generation) {
        Some(manifest) => {
            files.extend(manifest.segments.iter().map(|entry| graph_name(&entry.file)));
            files.extend(manifest.segments.into_iter().map(|entry| entry.file));
        }
        None => {
            files.insert(legacy_name(generation));
            files.insert(graph_name(&legacy_name(generation)));
        }
    }
    Some(files)
}

fn segment_name(generation: u64, suffix: &str) -> String {
    format!("seg-{generation:08}{suffix}.arrow")
}

fn legacy_name(generation: u64) -> String {
    format!("chunks-{generation:08}.arrow")
}

fn manifest_name(generation: u64) -> String {
    format!("manifest-{generation:08}.json")
}

fn read_manifest_file(dir: &Path, generation: u64) -> Option<Manifest> {
    serde_json::from_slice(&std::fs::read(dir.join(manifest_name(generation))).ok()?).ok()
}

/// Maps a segment and splits its removed rows over its batches.
fn read_segment(dir: &Path, file: &str, removed: &[u32]) -> Result<Segment> {
    let mut first = 0;
    let mut parts = Vec::new();
    for batch in read_ipc(&dir.join(file))? {
        let rows = batch.num_rows();
        let mut marks = vec![false; rows];
        for &row in removed.iter().filter(|&&row| (first..first + rows).contains(&(row as usize))) {
            marks[row as usize - first] = true;
        }
        let removed = if marks.iter().any(|&mark| mark) { marks } else { Vec::new() };
        parts.push(Part { batch, first, removed });
        first += rows;
    }
    Ok(Segment { file: file.to_owned(), parts, graph: Mutex::new(GraphSlot::Unread) })
}

/// Reads one generation: its manifest, or for an index written by brok 0.17
/// and earlier its single file.
fn read_generation(dir: &Path, generation: u64) -> Result<Vec<Segment>> {
    let manifest_path = dir.join(manifest_name(generation));
    match std::fs::read(&manifest_path) {
        Ok(bytes) => {
            let manifest: Manifest =
                serde_json::from_slice(&bytes).with_context(|| format!("reading {}", manifest_path.display()))?;
            manifest.segments.iter().map(|entry| read_segment(dir, &entry.file, &entry.removed)).collect()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(vec![read_segment(dir, &legacy_name(generation), &[])?])
        }
        Err(e) => Err(e).with_context(|| format!("opening {}", manifest_path.display())),
    }
}

fn write_ipc(path: &Path, schema: &arrow_schema::Schema, batches: &[RecordBatch]) -> Result<()> {
    let tmp = path.with_extension("arrow.tmp");
    let file = brok_core::fsutil::create_replacing(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
    let mut writer = FileWriter::try_new(BufWriter::new(file), schema)?;
    for batch in batches {
        for start in (0..batch.num_rows()).step_by(WRITE_BATCH_ROWS) {
            writer.write(&batch.slice(start, WRITE_BATCH_ROWS.min(batch.num_rows() - start)))?;
        }
    }
    writer.finish()?;
    let file = writer.into_inner()?.into_inner().map_err(|e| e.into_error())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path).with_context(|| format!("publishing {}", path.display()))?;
    Ok(())
}

/// The generation `CURRENT` names, 0 before the first commit.
fn current_generation(dir: &Path) -> u64 {
    std::fs::read_to_string(dir.join(CURRENT)).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}

/// Reads the live generation with `read`. A writer removes the files of a
/// generation as soon as it has replaced it, possibly between reading
/// `CURRENT` and opening them: then the newer one is read.
fn read_live(dir: &Path, mut read: impl FnMut(&Path, u64) -> Result<Vec<Segment>>) -> Result<(u64, Vec<Segment>)> {
    let mut generation = current_generation(dir);
    let mut attempts = 1;
    loop {
        if generation == 0 {
            return Ok((generation, Vec::new()));
        }
        match read(dir, generation) {
            Ok(segments) => return Ok((generation, segments)),
            Err(e) => {
                let newer = current_generation(dir);
                // Unchanged: the live files themselves cannot be read.
                if newer == generation || attempts == READ_ATTEMPTS {
                    return Err(e);
                }
                generation = newer;
                attempts += 1;
            }
        }
    }
}

/// Maps an IPC file and decodes its batches without copying.
/// The mapping of a segment, shared with the buffers decoded from it.
struct Mapped(Arc<memmap2::Mmap>);

impl AsRef<[u8]> for Mapped {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Lets the process forget the pages of `range` of a mapped file. They stay in
/// the system's cache and are read again if needed, but no longer count as
/// memory of this process: decoding checks a whole batch, text included,
/// while a search only reads the vectors.
#[cfg(target_os = "linux")]
fn release_pages(mmap: &memmap2::Mmap, range: std::ops::Range<usize>) {
    const PAGE: usize = 4096;
    let start = range.start.div_ceil(PAGE) * PAGE;
    let end = range.end / PAGE * PAGE;
    if end > start {
        // SAFETY: the mapping is read-only over a file that is never modified
        // (see `read_ipc`), so dropping its pages loses nothing: they are read
        // from the file again.
        #[allow(unsafe_code)]
        let _ = unsafe { mmap.unchecked_advise_range(memmap2::UncheckedAdvice::DontNeed, start, end - start) };
    }
}

#[cfg(not(target_os = "linux"))]
fn release_pages(_: &memmap2::Mmap, _: std::ops::Range<usize>) {}

fn read_ipc(path: &Path) -> Result<Vec<RecordBatch>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    // SAFETY: segment files are written once, renamed into place and
    // never modified afterwards (see module docs), so the mapping cannot
    // change underneath us.
    #[allow(unsafe_code)]
    let mmap = Arc::new(unsafe { memmap2::Mmap::map(&file) }.with_context(|| format!("mapping {}", path.display()))?);
    let buffer = Buffer::from(bytes::Bytes::from_owner(Mapped(Arc::clone(&mmap))));

    ensure!(buffer.len() >= 10, "{} is not an Arrow IPC file", path.display());
    let trailer_start = buffer.len() - 10;
    let footer_len = read_footer_length(buffer[trailer_start..].try_into()?)?;
    let footer = root_as_footer(&buffer[trailer_start - footer_len..trailer_start])
        .map_err(|e| anyhow::anyhow!("corrupt Arrow footer in {}: {e}", path.display()))?;
    let schema = fb_to_schema(footer.schema().context("Arrow file without schema")?);
    let mut decoder = FileDecoder::new(Arc::new(schema), footer.version());

    for block in footer.dictionaries().iter().flatten() {
        let len = block.bodyLength() as usize + block.metaDataLength() as usize;
        decoder.read_dictionary(block, &buffer.slice_with_length(block.offset() as usize, len))?;
    }
    let mut batches = Vec::new();
    for block in footer.recordBatches().iter().flatten() {
        let (start, len) = (block.offset() as usize, block.bodyLength() as usize + block.metaDataLength() as usize);
        if let Some(batch) = decoder.read_record_batch(block, &buffer.slice_with_length(start, len))? {
            batches.push(batch);
        }
        release_pages(&mmap, start..start + len);
    }
    Ok(batches)
}

/// Rows of one record batch in a written segment: the unit a file is checked
/// and forgotten by when it is opened.
const WRITE_BATCH_ROWS: usize = 8192;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Precision;
    use crate::schema::tests::sample;

    #[test]
    fn a_generation_replaced_while_opening_is_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let live = |n: u64| std::fs::write(dir.path().join(CURRENT), n.to_string()).unwrap();
        live(1);
        let mut tried = Vec::new();
        let (generation, _) = read_live(dir.path(), |_, generation| {
            tried.push(generation);
            if tried.len() == 1 {
                live(2);
                anyhow::bail!("removed by the writer");
            }
            Ok(Vec::new())
        })
        .unwrap();
        assert_eq!(generation, 2);
        assert_eq!(tried, [1, 2]);

        // A live file that cannot be read stays an error, without retrying.
        let mut reads = 0;
        let broken = read_live(dir.path(), |_, _| {
            reads += 1;
            anyhow::bail!("damaged")
        });
        assert!(broken.is_err());
        assert_eq!(reads, 1);
    }

    #[test]
    fn a_search_over_many_pieces_and_batches_ranks_like_a_single_scan() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ArrowStore::open(dir.path(), Some(2)).unwrap();
        // Three batches of more than one piece each; many equal scores.
        let count = SCAN_PIECE * 3 + 100;
        // Five angles, far enough apart to stay different in half precision.
        let angle = |i: usize| (i * 7 % 5) as f32 * 0.2;
        for batch in 0..3 {
            let rows: Vec<usize> = (0..count).map(|i| batch * count + i).collect();
            let chunks: Vec<_> = rows.iter().map(|i| sample(&format!("c{i}"), "a.rs")).collect();
            let vectors: Vec<_> = rows.iter().map(|&i| vec![angle(i).cos(), angle(i).sin()]).collect();
            store.append(&chunks, Some(&vectors)).unwrap();
        }
        store.commit().unwrap();
        let found: Vec<String> = store.vector_search(&[1.0, 0.0], 40).into_iter().map(|hit| hit.0).collect();
        // The closest rows are those with the smallest angle, earlier ones first.
        let mut expected: Vec<usize> = (0..count * 3).collect();
        expected.sort_by_key(|&i| (i * 7 % 5, i));
        let expected: Vec<String> = expected.into_iter().take(40).map(|i| format!("c{i}")).collect();
        assert_eq!(found, expected);
        assert!(store.vector_search(&[1.0, 0.0], 0).is_empty());
        assert_eq!(store.vector_search(&[1.0, 0.0], count * 4).len(), count * 3);
    }

    #[test]
    fn commit_delete_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ArrowStore::open(dir.path(), Some(2)).unwrap();
        let chunks = vec![sample("a1", "a.rs"), sample("b1", "b.rs"), sample("b2", "b.rs")];
        let vectors = vec![vec![1.0, 0.0], vec![0.0, 1.0], vec![0.6, 0.8]];
        store.append(&chunks, Some(&vectors)).unwrap();
        store.commit().unwrap();
        assert_eq!(store.count(), 3);

        let hits = store.vector_search(&[0.0, 1.0], 2);
        assert_eq!(hits.iter().map(|h| h.0.as_str()).collect::<Vec<_>>(), vec!["b1", "b2"]);

        store.delete_paths(&["b.rs".to_string()]);
        store.commit().unwrap();
        assert_eq!(store.count(), 1);
        assert_eq!(store.get(&["a1".into(), "b1".into()]).unwrap().len(), 1);

        let reopened = ArrowStore::open(dir.path(), Some(2)).unwrap();
        assert_eq!(reopened.count(), 1);
        let generations = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("seg-"))
            .count();
        assert_eq!(generations, 1, "stale segments are garbage collected");

        assert_eq!(ArrowStore::open(dir.path(), Some(3)).unwrap().dims(), Some(2), "stored layout wins");
    }

    #[test]
    fn a_new_store_is_half_precision_and_an_old_one_stays_single() {
        let vectors = vec![vec![1.0, 0.0], vec![0.0, 1.0]];
        let chunks = [sample("a1", "a.rs"), sample("b1", "b.rs")];

        let new = tempfile::tempdir().unwrap();
        let mut store = ArrowStore::open(new.path(), Some(2)).unwrap();
        store.append(&chunks, Some(&vectors)).unwrap();
        store.commit().unwrap();
        assert_eq!(ArrowStore::open(new.path(), Some(2)).unwrap().format(), VectorFormat::default());

        // An index written by an earlier brok.
        let old = tempfile::tempdir().unwrap();
        let single = VectorFormat { precision: Precision::Single, optional: false };
        let batch = to_record_batch(&chunks, Some(&vectors), Some(2), single).unwrap();
        write_ipc(&old.path().join(legacy_name(1)), &batch.schema(), std::slice::from_ref(&batch)).unwrap();
        std::fs::write(old.path().join(CURRENT), "1").unwrap();
        let mut store = ArrowStore::open(old.path(), Some(2)).unwrap();
        assert_eq!(store.format(), single);
        store.append(&[sample("c1", "c.rs")], Some(&[vec![0.6, 0.8]])).unwrap();
        store.commit().unwrap();
        let reopened = ArrowStore::open(old.path(), Some(2)).unwrap();
        assert_eq!((reopened.format(), reopened.count()), (single, 3));
        assert_eq!(reopened.vector_search(&[0.6, 0.8], 1)[0].0, "c1");
    }

    #[test]
    fn rows_waiting_for_vectors_are_kept_and_not_matched() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ArrowStore::open(dir.path(), Some(2)).unwrap();
        store.append(&[sample("a1", "a.rs"), sample("b1", "b.rs")], None).unwrap();
        store.commit().unwrap();
        let mut store = ArrowStore::open(dir.path(), Some(2)).unwrap();
        assert_eq!(store.count(), 2);
        assert!(store.vector_search(&[1.0, 0.0], 5).is_empty());
        store.delete_paths(&["a.rs".to_string()]);
        store.append(&[sample("a1", "a.rs")], Some(&[vec![1.0, 0.0]])).unwrap();
        store.commit().unwrap();
        let found = store.vector_search(&[1.0, 0.0], 5);
        assert_eq!((store.count(), found.len(), found[0].0.as_str()), (2, 1, "a1"));
    }

    #[test]
    fn many_appends_are_coalesced() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ArrowStore::open(dir.path(), None).unwrap();
        for i in 0..20 {
            store.append(&[sample(&format!("c{i}"), &format!("f{i}.rs"))], None).unwrap();
        }
        store.commit().unwrap();
        assert_eq!(store.segments.len(), 1);
        assert_eq!(store.count(), 20);
    }

    fn files(dir: &Path, prefix: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(prefix))
            .collect();
        names.sort();
        names
    }

    /// `count` chunks spread over files of `per_file` chunks, named after `tag`.
    fn fill(store: &mut ArrowStore, tag: &str, count: usize, per_file: usize) {
        let chunks: Vec<_> =
            (0..count).map(|i| sample(&format!("{tag}{i}"), &format!("{tag}{}.rs", i / per_file))).collect();
        let vectors: Vec<_> = (0..count).map(|i| vec![1.0, i as f32 / count as f32]).collect();
        store.append(&chunks, Some(&vectors)).unwrap();
    }

    #[test]
    fn replacing_a_file_writes_a_small_segment_and_leaves_the_big_one_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ArrowStore::open(dir.path(), Some(2)).unwrap();
        fill(&mut store, "a", 1000, 10);
        store.commit().unwrap();
        let big = files(dir.path(), "seg-");
        let size = std::fs::metadata(dir.path().join(&big[0])).unwrap().len();

        store.delete_paths(&["a0.rs".to_string()]);
        fill(&mut store, "n", 10, 10);
        store.commit().unwrap();

        let after = files(dir.path(), "seg-");
        assert_eq!(after.len(), 2, "{after:?}");
        assert!(after.contains(&big[0]), "the big segment is kept as it was");
        assert_eq!(std::fs::metadata(dir.path().join(&big[0])).unwrap().len(), size);
        assert_eq!(store.count(), 1000);
        // The ten removed chunks are not found, and the new ones are.
        assert!(store.get(&["a0".to_string(), "a9".to_string()]).unwrap().is_empty());
        assert_eq!(store.get(&["a10".to_string(), "n3".to_string()]).unwrap().len(), 2);
        let found = store.vector_search(&[1.0, 0.0], 5);
        assert!(found.iter().all(|(id, _)| !(0..10).any(|i| id == &format!("a{i}"))), "{found:?}");

        // The same after reopening.
        let reopened = ArrowStore::open(dir.path(), Some(2)).unwrap();
        assert_eq!(reopened.count(), 1000);
        assert_eq!(reopened.vector_search(&[1.0, 0.0], 5), found);
    }

    #[test]
    fn an_index_of_the_previous_release_is_read_and_converted_on_the_first_commit() {
        let dir = tempfile::tempdir().unwrap();
        let chunks = [sample("a1", "a.rs"), sample("b1", "b.rs")];
        let vectors = vec![vec![1.0, 0.0], vec![0.0, 1.0]];
        let batch = to_record_batch(&chunks, Some(&vectors), Some(2), VectorFormat::default()).unwrap();
        write_ipc(&dir.path().join(legacy_name(4)), &batch.schema(), std::slice::from_ref(&batch)).unwrap();
        std::fs::write(dir.path().join(CURRENT), "4").unwrap();

        let mut store = ArrowStore::open(dir.path(), Some(2)).unwrap();
        assert_eq!(store.count(), 2);
        assert_eq!(store.vector_search(&[0.0, 1.0], 1)[0].0, "b1");
        store.delete_paths(&["a.rs".to_string()]);
        store.append(&[sample("c1", "c.rs")], Some(&[vec![0.6, 0.8]])).unwrap();
        store.commit().unwrap();

        assert!(files(dir.path(), "chunks-").len() <= 1, "the old file stays only while a segment");
        let reopened = ArrowStore::open(dir.path(), Some(2)).unwrap();
        assert_eq!(reopened.count(), 2);
        assert_eq!(reopened.get(&["a1".to_string(), "b1".to_string(), "c1".to_string()]).unwrap().len(), 2);
        let live = live_files(dir.path()).unwrap();
        assert_eq!(live.iter().filter(|name| !name.ends_with(".ann")).count(), 1 + reopened.segments.len());
    }

    #[test]
    fn many_small_commits_are_merged_and_removed_rows_leave_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ArrowStore::open(dir.path(), Some(2)).unwrap();
        for i in 0..30 {
            fill(&mut store, &format!("f{i}-"), 5, 5);
            store.commit().unwrap();
            assert!(store.segments.len() <= MAX_SEGMENTS, "{} segments after {i} commits", store.segments.len());
        }
        assert_eq!(store.count(), 150);
        assert!(files(dir.path(), "seg-").len() <= MAX_SEGMENTS);

        // Everything of a file removed, then its segment is rewritten without it.
        let victims: Vec<String> = (0..30).map(|i| format!("f{i}-0.rs")).collect();
        store.delete_paths(&victims);
        store.commit().unwrap();
        assert_eq!(store.count(), 0);
        assert!(store.segments.is_empty());
        assert!(files(dir.path(), "seg-").is_empty(), "nothing live, nothing kept");
        assert!(store.vector_search(&[1.0, 0.0], 3).is_empty());
    }

    #[test]
    fn what_an_interrupted_commit_left_is_ignored_and_then_removed() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ArrowStore::open(dir.path(), Some(2)).unwrap();
        fill(&mut store, "a", 4, 2);
        store.commit().unwrap();
        // A segment written, but CURRENT never moved.
        let orphan = dir.path().join(segment_name(9, ""));
        std::fs::copy(dir.path().join(&files(dir.path(), "seg-")[0]), &orphan).unwrap();
        std::fs::write(dir.path().join("seg-00000010.arrow.tmp"), b"half").unwrap();

        let reader = ArrowStore::open(dir.path(), Some(2)).unwrap();
        assert_eq!(reader.count(), 4, "published rows only");
        fill(&mut store, "b", 2, 2);
        store.commit().unwrap();
        assert!(!orphan.exists());
        assert!(!dir.path().join("seg-00000010.arrow.tmp").exists());
        assert_eq!(ArrowStore::open(dir.path(), Some(2)).unwrap().count(), 6);
    }

    const DIMS: usize = 24;

    /// Settings that make graphs for the small stores of the tests.
    fn small_graphs() -> ann::Settings {
        ann::Settings { enabled: true, threshold: 1500, min_rows: 400 }
    }

    /// The unit vector of row `i`: one of 30 clusters, plus noise of its own.
    fn clustered(i: usize) -> Vec<f32> {
        let centre = |c: usize, d: usize| ((c * 31 + d * 17) % 23) as f32 - 11.0;
        let noise = |d: usize| ((i * 7919 + d * 104_729 + i * i * 13) % 1009) as f32 / 1009.0 - 0.5;
        let v: Vec<f32> = (0..DIMS).map(|d| centre(i % 30, d) + 9.0 * noise(d)).collect();
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.into_iter().map(|x| x / norm).collect()
    }

    /// `count` chunks `{tag}{i}` of files `{tag}{i / 10}.rs`, committed at once.
    fn add_clustered(store: &mut ArrowStore, tag: &str, range: std::ops::Range<usize>) {
        let chunks: Vec<_> =
            range.clone().map(|i| sample(&format!("{tag}{i}"), &format!("{tag}{}.rs", i / 10))).collect();
        let vectors: Vec<_> = range.map(clustered).collect();
        store.append(&chunks, Some(&vectors)).unwrap();
        store.commit().unwrap();
    }

    fn graph_files(dir: &Path) -> Vec<String> {
        files(dir, "seg-").into_iter().filter(|name| name.ends_with(".ann")).collect()
    }

    /// Queries between stored vectors, to compare graph and exact search.
    fn recall_of(store: &ArrowStore, rows: usize) -> f64 {
        let (mut found, mut wanted) = (0, 0);
        for q in 0..40 {
            let (a, b) = (clustered(q * 53 % rows), clustered(q * 97 % rows));
            let query: Vec<f32> = a.iter().zip(&b).map(|(a, b)| a + b).collect();
            let norm = query.iter().map(|x| x * x).sum::<f32>().sqrt();
            let query: Vec<f32> = query.into_iter().map(|x| x / norm).collect();
            let exact = store.exact_vector_search(&query, 10);
            let approximate = store.vector_search(&query, 10);
            wanted += exact.len();
            found += exact.iter().filter(|hit| approximate.iter().any(|other| other.0 == hit.0)).count();
            // A found row has the score exact search gives it.
            for (id, score) in &approximate {
                if let Some(same) = exact.iter().find(|hit| &hit.0 == id) {
                    assert_eq!(same.1, *score);
                }
            }
        }
        found as f64 / wanted as f64
    }

    fn big_store(dir: &Path, settings: ann::Settings) -> ArrowStore {
        let mut store = ArrowStore::open(dir, Some(DIMS)).unwrap();
        store.set_ann(settings);
        for n in 0..3 {
            add_clustered(&mut store, "a", n * 1000..(n + 1) * 1000);
        }
        store
    }

    #[test]
    fn a_store_above_the_threshold_searches_through_graphs_and_keeps_recall() {
        let dir = tempfile::tempdir().unwrap();
        let store = big_store(dir.path(), small_graphs());
        let status = store.ann_status();
        assert!(status.active, "{status:?}");
        assert_eq!((status.graphs, status.unusable), (graph_files(dir.path()).len(), 0), "{status:?}");
        assert!(status.graphs >= 1 && status.bytes > 0 && status.build_recall.is_some_and(|r| r >= 90), "{status:?}");
        let recall = recall_of(&store, 3000);
        assert!(recall >= 0.95, "recall@10 {recall}");
        assert!(store.ann_recall(6).is_some_and(|percent| percent >= 90));

        // The same after reopening, and the graphs are not made again.
        let before: Vec<_> = graph_files(dir.path())
            .iter()
            .map(|n| std::fs::metadata(dir.path().join(n)).unwrap().modified().unwrap())
            .collect();
        let mut reopened = ArrowStore::open(dir.path(), Some(DIMS)).unwrap();
        reopened.set_ann(small_graphs());
        reopened.commit().unwrap();
        let after: Vec<_> = graph_files(dir.path())
            .iter()
            .map(|n| std::fs::metadata(dir.path().join(n)).unwrap().modified().unwrap())
            .collect();
        assert_eq!(before, after);
        assert!(recall_of(&reopened, 3000) >= 0.95);
    }

    #[test]
    fn a_store_below_the_threshold_or_with_graphs_off_is_searched_exactly() {
        let below = tempfile::tempdir().unwrap();
        let mut store = big_store(below.path(), ann::Settings { threshold: 5000, ..small_graphs() });
        assert!(graph_files(below.path()).is_empty());
        let status = store.ann_status();
        assert!((status.active, status.graphs, status.chunks) == (false, 0, 3000), "{status:?}");
        assert!(store.ann_recall(3).is_none());
        // It grows past the threshold: graphs appear at that commit.
        store.set_ann(ann::Settings { threshold: 2500, ..small_graphs() });
        add_clustered(&mut store, "b", 0..10);
        assert!(!graph_files(below.path()).is_empty());

        let off = tempfile::tempdir().unwrap();
        let store = big_store(off.path(), ann::Settings { enabled: false, ..small_graphs() });
        assert!(graph_files(off.path()).is_empty());
        let status = store.ann_status();
        assert!(!status.enabled && !status.active, "{status:?}");
        assert_eq!(recall_of(&store, 3000), 1.0, "exact search");
    }

    #[test]
    fn an_index_without_graphs_opens_searches_and_gets_them_at_the_next_commit() {
        let dir = tempfile::tempdir().unwrap();
        let old = big_store(dir.path(), ann::Settings { enabled: false, ..small_graphs() });
        let query = clustered(42);
        let exact = old.vector_search(&query, 10);
        drop(old);

        // What the previous release wrote has no graphs: it opens and answers the same.
        let mut store = ArrowStore::open(dir.path(), Some(DIMS)).unwrap();
        store.set_ann(small_graphs());
        let status = store.ann_status();
        assert!(!status.active && status.graphs == 0, "no graph, so exact: {status:?}");
        assert_eq!(store.vector_search(&query, 10), exact);

        store.commit().unwrap();
        assert!(store.ann_status().active);
        assert!(recall_of(&store, 3000) >= 0.95);
        let reopened = ArrowStore::open(dir.path(), Some(DIMS)).unwrap();
        assert_eq!(reopened.count(), 3000);
        assert_eq!(reopened.vector_search(&query, 10), exact, "default settings: exact, same as before");
    }

    #[test]
    fn a_damaged_or_foreign_graph_is_ignored_and_the_answer_stays_exact() {
        let dir = tempfile::tempdir().unwrap();
        drop(big_store(dir.path(), small_graphs()));
        let graphs = graph_files(dir.path());
        assert!(graphs.len() >= 2, "{graphs:?}");
        let query = clustered(7);
        let exact = {
            let mut store = ArrowStore::open(dir.path(), Some(DIMS)).unwrap();
            store.set_ann(ann::Settings { enabled: false, ..small_graphs() });
            store.vector_search(&query, 10)
        };
        let open = || {
            let mut store = ArrowStore::open(dir.path(), Some(DIMS)).unwrap();
            store.set_ann(small_graphs());
            store
        };

        // One flipped byte.
        let mut bytes = std::fs::read(dir.path().join(&graphs[0])).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0x55;
        std::fs::write(dir.path().join(&graphs[0]), &bytes).unwrap();
        // The graph of another segment, copied over this one's.
        std::fs::copy(dir.path().join(&graphs[1]), dir.path().join(&graphs[1]).with_extension("copy")).unwrap();
        let store = open();
        let status = store.ann_status();
        assert!(status.unusable >= 1, "{status:?}");
        assert_eq!(
            store.vector_search(&query, 10).iter().map(|h| &h.0).collect::<Vec<_>>(),
            exact.iter().map(|h| &h.0).collect::<Vec<_>>()
        );

        std::fs::copy(dir.path().join(&graphs[1]), dir.path().join(&graphs[0])).unwrap();
        let store = open();
        assert!(store.ann_status().unusable >= 1, "made for another segment");
        assert!(recall_of(&store, 3000) >= 0.95);

        // Cut short, empty, and gone.
        std::fs::write(dir.path().join(&graphs[0]), &bytes[..bytes.len() / 3]).unwrap();
        std::fs::write(dir.path().join(&graphs[1]), b"").unwrap();
        let store = open();
        assert_eq!(store.ann_status().graphs, graphs.len() - 2);
        assert!(recall_of(&store, 3000) >= 0.95);
        for name in &graphs {
            std::fs::remove_file(dir.path().join(name)).unwrap();
        }
        assert_eq!(open().vector_search(&query, 10), exact);

        // The next commit makes them again.
        let mut store = open();
        store.commit().unwrap();
        assert_eq!(graph_files(dir.path()).len(), graphs.len());
    }

    #[test]
    fn a_saved_file_leaves_the_graph_alone_and_is_found_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = big_store(dir.path(), small_graphs());
        let graphs = graph_files(dir.path());
        let bytes: Vec<_> = graphs.iter().map(|n| std::fs::read(dir.path().join(n)).unwrap()).collect();

        // One file replaced: its rows are removed from a big segment, the new rows are a small segment.
        let victim = clustered(5);
        store.delete_paths(&["a0.rs".to_string()]);
        let fresh: Vec<f32> = clustered(2999).iter().map(|x| -x).collect();
        store.append(&[sample("n1", "n.rs")], Some(std::slice::from_ref(&fresh))).unwrap();
        store.commit().unwrap();

        assert_eq!(graph_files(dir.path()), graphs, "no graph for a small segment, none rewritten");
        for (name, before) in graphs.iter().zip(&bytes) {
            assert_eq!(&std::fs::read(dir.path().join(name)).unwrap(), before);
        }
        let found: Vec<String> = store.vector_search(&victim, 30).into_iter().map(|h| h.0).collect();
        assert!(
            found.iter().all(|id| !(0..10).any(|i| id == &format!("a{i}"))),
            "removed rows are not returned: {found:?}"
        );
        assert_eq!(store.vector_search(&fresh, 1)[0].0, "n1");
        assert!(recall_of(&store, 3000) >= 0.95);

        // Merging the segments makes one new graph and removes the old ones.
        for n in 0..9 {
            add_clustered(&mut store, "m", n * 10..(n + 1) * 10);
        }
        assert!(store.segments.len() <= MAX_SEGMENTS);
        let live = live_files(dir.path()).unwrap();
        assert!(files(dir.path(), "seg-").iter().all(|name| live.contains(name)), "no graph of a segment that is gone");
        assert_eq!(store.count(), 3000 - 10 + 1 + 90);
        assert!(store.ann_status().chunks == store.count());
        assert!(recall_of(&store, 3000) >= 0.95);
    }

    #[test]
    fn the_same_data_gives_the_same_graphs_and_results() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (first, second) = (big_store(a.path(), small_graphs()), big_store(b.path(), small_graphs()));
        let (names_a, names_b) = (graph_files(a.path()), graph_files(b.path()));
        assert_eq!(names_a, names_b);
        for name in &names_a {
            assert!(std::fs::read(a.path().join(name)).unwrap() == std::fs::read(b.path().join(name)).unwrap());
        }
        for q in [3, 400, 2999] {
            assert_eq!(first.vector_search(&clustered(q), 12), second.vector_search(&clustered(q), 12));
        }
    }
}
