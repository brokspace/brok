//! Approximate nearest neighbour search over the vectors of one Arrow segment
//! (HNSW, ADR 0029).
//!
//! The graph holds only links: the vectors stay in the memory-mapped segment
//! and are read from there, so an index costs about `rows * 4 * 2 * M` bytes
//! on disk and in memory (`M` = 16: 128 bytes per row), against 1.5 KB for the
//! vector itself.
//!
//! Everything here is deterministic. Levels come from a seeded hash of the row
//! number, rows are inserted in row order, and the parallel build works in
//! batches: the searches of one batch run on the graph as it was before the
//! batch (so they do not depend on the threads), then the links are written
//! in row order. The same segment always gives the same graph, and the same
//! graph and query always give the same result.
//!
//! A sidecar file is `header | levels | links | checksum`, little endian. It
//! is checked whole before use (magic, version, sizes, fingerprint of the
//! segment's vectors, checksum): anything off and the caller searches exactly.
//! Candidates found here are re-scored with the stored vectors, so a damaged
//! graph can lower recall but never produces a wrong score.

use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BinaryHeap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

use anyhow::{Result, bail, ensure};
use rayon::prelude::*;

/// Marks a free link slot.
const EMPTY: u32 = u32::MAX;
/// Level of a row without a vector.
const ABSENT: u8 = u8::MAX;
const MAX_LEVEL: u8 = 15;
const MAGIC: &[u8; 8] = b"BROKANN\x01";
const VERSION: u32 = 1;
const HEADER: usize = 64;
const SEED: u64 = 0x0B20_C5A1_7E57_0001;
/// Rows inserted at once, at most. Early on the batch is smaller, so that the
/// first rows form a graph before others search it.
const MAX_BATCH: usize = 128;
/// Rows of the segment used as queries to measure recall.
const CHECK_QUERIES: usize = 12;

/// Rows a segment needs, with a vector, to get a graph: below it a scan costs
/// about what a graph search does.
pub const MIN_ROWS: usize = 8192;
/// A graph that found less of the exact top 10 than this when built is not
/// used.
pub const MIN_RECALL: f32 = 0.9;

/// What the store is asked to do (`index.ann`, `index.ann_threshold`). The
/// default is off; [`Settings::from_config`] gives what the workspace asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// `index.ann: auto` (true) or `off`.
    pub enabled: bool,
    /// Live chunks of the store from which graphs are built and used.
    pub threshold: usize,
    /// Rows with a vector a segment needs to get a graph.
    pub min_rows: usize,
}

impl Default for Settings {
    /// Graphs off: a store opened without being told about the workspace's
    /// settings (benchmarks, tools) searches exactly, as it always did.
    fn default() -> Self {
        Self { enabled: false, threshold: 100_000, min_rows: MIN_ROWS }
    }
}

impl Settings {
    /// The settings of a workspace.
    pub fn from_config(config: &brok_core::config::IndexConfig) -> Self {
        Self {
            enabled: config.ann == brok_core::config::AnnMode::Auto,
            threshold: config.ann_threshold,
            min_rows: MIN_ROWS,
        }
    }
}

/// What `brok status` and `brok doctor` show about a store's graphs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// `index.ann` is `auto`.
    pub enabled: bool,
    /// Chunks from which graphs are used.
    pub threshold: usize,
    /// Live chunks of the store.
    pub chunks: usize,
    /// Searches use graphs now: enabled, above the threshold and with at least one usable graph.
    pub active: bool,
    /// Segments with a usable graph, and all segments.
    pub graphs: usize,
    /// Segments of the store.
    pub segments: usize,
    /// Rows the usable graphs reach.
    pub rows: usize,
    /// Size of the graph files.
    pub bytes: u64,
    /// The lowest recall of the exact top 10, in percent, that a usable graph measured when built.
    pub build_recall: Option<u8>,
    /// Graph files that were damaged, made for other data or measured too low: searched exactly.
    pub unusable: usize,
}

/// The vectors of a segment, row by row.
pub trait VectorSource: Sync {
    /// Rows of the segment, with or without a vector.
    fn rows(&self) -> usize;
    /// Dimensions of a vector.
    fn dims(&self) -> usize;
    /// Writes the vector of `row`, widened to `f32`, into `out`; `false` when the row has none.
    fn load(&self, row: usize, out: &mut [f32]) -> bool;
    /// The dot product of the row's vector and `query`; `None` when the row has none.
    fn similarity(&self, row: usize, query: &[f32]) -> Option<f32>;
}

/// How a graph is built and searched.
#[derive(Debug, Clone, Copy)]
pub struct Params {
    /// Links per row on the upper layers, twice as many on the bottom one.
    pub m: usize,
    /// Candidates kept while inserting.
    pub ef_construction: usize,
    /// Candidates kept while searching, at least the results asked for.
    pub ef_search: usize,
}

impl Default for Params {
    fn default() -> Self {
        Self { m: 16, ef_construction: 96, ef_search: 96 }
    }
}

/// A scored row; the better one is greater, equal scores favour the lower row.
#[derive(Clone, Copy, PartialEq)]
struct Scored(f32, u32);

impl Eq for Scored {}

impl Ord for Scored {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0).then_with(|| other.1.cmp(&self.1))
    }
}

impl PartialOrd for Scored {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut sums = [0f32; 8];
    let ((a8, a_tail), (b8, b_tail)) = (a.as_chunks::<8>(), b.as_chunks::<8>());
    let tail: f32 = a_tail.iter().zip(b_tail).map(|(a, b)| a * b).sum();
    for (a, b) in a8.iter().zip(b8) {
        for i in 0..8 {
            sums[i] += a[i] * b[i];
        }
    }
    sums.iter().sum::<f32>() + tail
}

#[derive(Default)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3);
        }
    }

    fn write_u32(&mut self, id: u32) {
        self.0 = u64::from(id).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type Visited = HashSet<u32, BuildHasherDefault<IdHasher>>;

fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn checksum(bytes: &[u8]) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    let (words, rest) = bytes.as_chunks::<8>();
    for word in words {
        hash = (hash ^ u64::from_le_bytes(*word)).wrapping_mul(0x0100_0000_01B3);
        hash ^= hash >> 29;
    }
    for &byte in rest {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3);
    }
    hash
}

/// A hash of some vectors of the segment, to tell the file was made for these.
pub fn fingerprint(src: &impl VectorSource) -> u64 {
    let (rows, mut buffer) = (src.rows(), vec![0f32; src.dims()]);
    let mut hash = checksum(&(rows as u64).to_le_bytes()) ^ src.dims() as u64;
    for i in 0..16usize {
        let row = (rows.saturating_sub(1) * i) / 15;
        if rows > 0 && src.load(row, &mut buffer) {
            for value in &buffer {
                hash = (hash ^ u64::from(value.to_bits())).wrapping_mul(0x0100_0000_01B3);
            }
        }
        hash = (hash ^ row as u64).wrapping_mul(0x0100_0000_01B3);
    }
    hash
}

/// The links of one segment.
pub struct Graph {
    rows: usize,
    m: usize,
    entry: u32,
    max_level: u8,
    present: usize,
    fingerprint: u64,
    /// Share of the exact top 10 found at build time, over sampled queries.
    recall: f32,
    levels: Vec<u8>,
    /// `2 * m` slots per row.
    bottom: Vec<u32>,
    /// Rows with a level above 0, ascending, and where their slots start in `upper`.
    upper_rows: Vec<u32>,
    upper_start: Vec<u32>,
    /// `m` slots per layer above the bottom one, for each row in `upper_rows`.
    upper: Vec<u32>,
}

impl Graph {
    /// Rows with a vector, which the graph reaches.
    pub fn present(&self) -> usize {
        self.present
    }

    /// Share of the exact top 10 that the graph found when it was built.
    pub fn recall(&self) -> f32 {
        self.recall
    }

    /// Rows of the segment the graph was made for.
    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    fn empty(src: &impl VectorSource, params: Params) -> Self {
        let rows = src.rows();
        let mut buffer = vec![0f32; src.dims()];
        let scale = 1.0 / (params.m as f64).ln();
        let levels: Vec<u8> = (0..rows)
            .map(|row| {
                if !src.load(row, &mut buffer) {
                    return ABSENT;
                }
                let unit = ((splitmix(SEED ^ row as u64) >> 11) + 1) as f64 / (1u64 << 53) as f64;
                ((-unit.ln() * scale).floor() as u64).min(u64::from(MAX_LEVEL)) as u8
            })
            .collect();
        let upper_rows: Vec<u32> = (0..rows as u32).filter(|&r| matches!(levels[r as usize], 1..=MAX_LEVEL)).collect();
        let mut start = 0u32;
        let upper_start = upper_rows
            .iter()
            .map(|&r| {
                let at = start;
                start += u32::from(levels[r as usize]) * params.m as u32;
                at
            })
            .collect();
        Self {
            rows,
            m: params.m,
            entry: EMPTY,
            max_level: 0,
            present: levels.iter().filter(|&&l| l != ABSENT).count(),
            fingerprint: 0,
            recall: 0.0,
            bottom: vec![EMPTY; rows * params.m * 2],
            upper: vec![EMPTY; start as usize],
            levels,
            upper_rows,
            upper_start,
        }
    }

    fn slots(&self, row: u32, layer: u8) -> Option<std::ops::Range<usize>> {
        let row_u = row as usize;
        if row_u >= self.rows || self.levels[row_u] == ABSENT || layer > self.levels[row_u] {
            return None;
        }
        if layer == 0 {
            return Some(row_u * self.m * 2..(row_u + 1) * self.m * 2);
        }
        let at = self.upper_rows.binary_search(&row).ok()?;
        let start = self.upper_start[at] as usize + (layer as usize - 1) * self.m;
        Some(start..start + self.m)
    }

    fn links(&self, row: u32, layer: u8) -> &[u32] {
        let Some(range) = self.slots(row, layer) else { return &[] };
        let slice = if layer == 0 { self.bottom.get(range) } else { self.upper.get(range) }.unwrap_or(&[]);
        let used = slice.iter().position(|&l| l == EMPTY).unwrap_or(slice.len());
        &slice[..used]
    }

    fn set_links(&mut self, row: u32, layer: u8, links: &[u32]) {
        let Some(range) = self.slots(row, layer) else { return };
        let slice = if layer == 0 { &mut self.bottom[range] } else { &mut self.upper[range] };
        let n = links.len().min(slice.len());
        slice[..n].copy_from_slice(&links[..n]);
        slice[n..].fill(EMPTY);
    }

    fn capacity(&self, layer: u8) -> usize {
        if layer == 0 { self.m * 2 } else { self.m }
    }

    /// The best `ef` rows for `query` on one layer, best first, starting from `entries`.
    /// Rows `live` rejects are crossed but not returned.
    fn search_layer<S: VectorSource>(
        &self,
        src: &S,
        query: &[f32],
        entries: &[Scored],
        ef: usize,
        layer: u8,
        live: &dyn Fn(u32) -> bool,
    ) -> Vec<Scored> {
        let mut visited = Visited::default();
        let mut open: BinaryHeap<Scored> = BinaryHeap::new();
        let mut found: BinaryHeap<Reverse<Scored>> = BinaryHeap::new();
        for &entry in entries {
            if visited.insert(entry.1) {
                open.push(entry);
                if live(entry.1) {
                    found.push(Reverse(entry));
                }
            }
        }
        while found.len() > ef {
            found.pop();
        }
        while let Some(best) = open.pop() {
            if found.len() >= ef && found.peek().is_some_and(|Reverse(worst)| best < *worst) {
                break;
            }
            for &next in self.links(best.1, layer) {
                if !visited.insert(next) {
                    continue;
                }
                let Some(score) = src.similarity(next as usize, query) else { continue };
                let scored = Scored(score, next);
                if found.len() < ef || found.peek().is_some_and(|Reverse(worst)| scored > *worst) {
                    open.push(scored);
                    if live(next) {
                        found.push(Reverse(scored));
                        if found.len() > ef {
                            found.pop();
                        }
                    }
                }
            }
        }
        let mut out: Vec<Scored> = found.into_iter().map(|Reverse(s)| s).collect();
        out.sort_unstable_by(|a, b| b.cmp(a));
        out
    }

    /// The row nearest to `query` on the layers above `layer`.
    fn descend<S: VectorSource>(&self, src: &S, query: &[f32], to: u8) -> Option<Scored> {
        let mut best = Scored(src.similarity(self.entry as usize, query)?, self.entry);
        for layer in (to + 1..=self.max_level).rev() {
            best = *self.search_layer(src, query, &[best], 1, layer, &|_| true).first().unwrap_or(&best);
        }
        Some(best)
    }

    /// The `k` rows of the segment nearest to `query` that `live` accepts,
    /// best first, with their similarity.
    pub fn search<S: VectorSource>(
        &self,
        src: &S,
        query: &[f32],
        k: usize,
        params: Params,
        live: &dyn Fn(u32) -> bool,
    ) -> Vec<(f32, u32)> {
        if self.entry == EMPTY || k == 0 || src.rows() != self.rows {
            return Vec::new();
        }
        let Some(entry) = self.descend(src, query, 0) else { return Vec::new() };
        let mut found = self.search_layer(src, query, &[entry], params.ef_search.max(k), 0, live);
        found.truncate(k);
        found.into_iter().map(|Scored(score, row)| (score, row)).collect()
    }

    /// Picks up to `m` of `candidates` (best first) that are not closer to a
    /// row already picked than to the query, then fills with the best of the
    /// others, so clusters of near copies stay connected.
    fn select<S: VectorSource>(&self, src: &S, candidates: &[Scored], m: usize) -> Vec<u32> {
        let dims = src.dims();
        let mut picked: Vec<(u32, Vec<f32>)> = Vec::with_capacity(m);
        let mut skipped: Vec<u32> = Vec::new();
        let mut wide = vec![0f32; dims];
        for &Scored(score, row) in candidates {
            if picked.len() >= m {
                break;
            }
            if !src.load(row as usize, &mut wide) {
                continue;
            }
            if picked.iter().all(|(_, other)| dot(&wide, other) < score) {
                picked.push((row, wide.clone()));
            } else {
                skipped.push(row);
            }
        }
        let mut out: Vec<u32> = picked.into_iter().map(|(row, _)| row).collect();
        out.extend(skipped.into_iter().take(m - out.len()));
        out
    }

    /// Plans the links of `row` against the graph as it is, with `peers`
    /// (rows of the same batch, already planned) as extra candidates.
    fn plan<S: VectorSource>(&self, src: &S, row: u32, peers: &[u32], params: Params) -> Plan {
        let level = self.levels[row as usize];
        let mut wide = vec![0f32; src.dims()];
        src.load(row as usize, &mut wide);
        let mut links: Vec<Vec<u32>> = vec![Vec::new(); level as usize + 1];
        if self.entry != EMPTY {
            let all = |_: u32| true;
            if let Some(mut entries) = self.descend(src, &wide, level.min(self.max_level)).map(|e| vec![e]) {
                for layer in (0..=level.min(self.max_level)).rev() {
                    let mut found = self.search_layer(src, &wide, &entries, params.ef_construction, layer, &all);
                    entries.clone_from(&found);
                    for &peer in peers.iter().filter(|&&p| self.levels[p as usize] >= layer) {
                        if let Some(score) = src.similarity(peer as usize, &wide) {
                            found.push(Scored(score, peer));
                        }
                    }
                    found.sort_unstable_by(|a, b| b.cmp(a));
                    found.dedup_by_key(|s| s.1);
                    links[layer as usize] = self.select(src, &found, params.m);
                }
            }
        }
        Plan { row, level, links }
    }

    /// Writes a batch of plans: their own links first, then the links back to
    /// them from the rows they chose, pruned where a list overflows.
    fn apply<S: VectorSource>(&mut self, src: &S, plans: Vec<Plan>) {
        let mut back: BTreeMap<(u8, u32), Vec<u32>> = BTreeMap::new();
        for plan in plans {
            for (layer, links) in plan.links.iter().enumerate() {
                let layer = layer as u8;
                self.set_links(plan.row, layer, links);
                for &other in links {
                    back.entry((layer, other)).or_default().push(plan.row);
                }
            }
            if self.entry == EMPTY || plan.level > self.max_level {
                self.entry = plan.row;
                self.max_level = plan.level;
            }
        }
        let graph = &*self;
        let updated: Vec<(u8, u32, Vec<u32>)> = back
            .into_par_iter()
            .map(|((layer, row), added)| {
                let mut all: Vec<u32> = graph.links(row, layer).to_vec();
                for other in added {
                    if !all.contains(&other) {
                        all.push(other);
                    }
                }
                let capacity = graph.capacity(layer);
                if all.len() > capacity {
                    let mut wide = vec![0f32; src.dims()];
                    src.load(row as usize, &mut wide);
                    let mut scored: Vec<Scored> =
                        all.iter().filter_map(|&r| src.similarity(r as usize, &wide).map(|s| Scored(s, r))).collect();
                    scored.sort_unstable_by(|a, b| b.cmp(a));
                    all = graph.select(src, &scored, capacity);
                }
                (layer, row, all)
            })
            .collect();
        for (layer, row, links) in updated {
            self.set_links(row, layer, &links);
        }
    }

    /// Builds the graph of every row of `src` that has a vector.
    pub fn build<S: VectorSource>(src: &S, params: Params) -> Self {
        let mut graph = Self::empty(src, params);
        let order: Vec<u32> = (0..graph.rows as u32).filter(|&r| graph.levels[r as usize] != ABSENT).collect();
        let mut done = 0;
        while done < order.len() {
            let size = (done / 16).clamp(1, MAX_BATCH).min(order.len() - done);
            let batch = &order[done..done + size];
            let plans: Vec<Plan> =
                batch.par_iter().enumerate().map(|(i, &row)| graph.plan(src, row, &batch[..i], params)).collect();
            graph.apply(src, plans);
            done += size;
        }
        graph.fingerprint = fingerprint(src);
        graph.recall = graph.measure_recall(src, params);
        graph
    }

    /// The share of the exact top 10 that a search returns, for a few
    /// queries made from rows of the segment: each is a row averaged with one
    /// of its closer neighbours, so no query is a stored vector and none is
    /// far from all of them.
    pub fn measure_recall<S: VectorSource>(&self, src: &S, params: Params) -> f32 {
        let present: Vec<u32> = (0..self.rows as u32).filter(|&r| self.levels[r as usize] != ABSENT).collect();
        if present.len() < 2 {
            return 1.0;
        }
        let dims = src.dims();
        let (mut hit, mut total) = (0usize, 0usize);
        for i in 0..CHECK_QUERIES {
            let a = present[(present.len() - 1) * i / CHECK_QUERIES];
            let (mut x, mut y) = (vec![0f32; dims], vec![0f32; dims]);
            src.load(a as usize, &mut x);
            let near = exact_top(src, &x, 21);
            let b = near.get(20).or(near.last()).copied().unwrap_or(a);
            src.load(b as usize, &mut y);
            let mut query: Vec<f32> = x.iter().zip(&y).map(|(x, y)| x + y).collect();
            let norm = dot(&query, &query).sqrt();
            if norm > 0.0 {
                query.iter_mut().for_each(|v| *v /= norm);
            }
            let exact = exact_top(src, &query, 10);
            let found = self.search(src, &query, 10, params, &|_| true);
            hit += exact.iter().filter(|row| found.iter().any(|(_, f)| f == *row)).count();
            total += exact.len();
        }
        if total == 0 { 1.0 } else { hit as f32 / total as f32 }
    }

    /// The sidecar file's content.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER + self.rows + (self.bottom.len() + self.upper.len()) * 4 + 8);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(self.rows as u32).to_le_bytes());
        out.extend_from_slice(&(self.m as u32).to_le_bytes());
        out.extend_from_slice(&self.entry.to_le_bytes());
        out.extend_from_slice(&u32::from(self.max_level).to_le_bytes());
        out.extend_from_slice(&(self.present as u32).to_le_bytes());
        out.extend_from_slice(&self.recall.to_le_bytes());
        out.extend_from_slice(&self.fingerprint.to_le_bytes());
        out.extend_from_slice(&(self.upper_rows.len() as u32).to_le_bytes());
        out.resize(HEADER, 0);
        out.extend_from_slice(&self.levels);
        for link in self.bottom.iter().chain(&self.upper) {
            out.extend_from_slice(&link.to_le_bytes());
        }
        let sum = checksum(&out);
        out.extend_from_slice(&sum.to_le_bytes());
        out
    }

    /// Reads a sidecar file. Fails on anything that is not a whole, intact graph.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() >= HEADER + 8, "too short");
        ensure!(&bytes[..8] == MAGIC, "not a graph file");
        let (body, tail) = bytes.split_at(bytes.len() - 8);
        ensure!(checksum(body).to_le_bytes() == tail, "checksum mismatch");
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
        ensure!(word(8) == VERSION, "version {} is not understood", word(8));
        let (rows, m, entry, max_level) = (word(12) as usize, word(16) as usize, word(20), word(24));
        let (present, upper_count) = (word(28) as usize, word(44) as usize);
        let recall = f32::from_le_bytes(bytes[32..36].try_into().expect("4 bytes"));
        let fingerprint = u64::from_le_bytes(bytes[36..44].try_into().expect("8 bytes"));
        ensure!((2..=64).contains(&m) && max_level <= u32::from(MAX_LEVEL), "implausible parameters");
        ensure!(rows < u32::MAX as usize && present <= rows && upper_count <= rows, "implausible sizes");
        ensure!(entry == EMPTY || (entry as usize) < rows, "entry out of range");
        let levels = &body[HEADER..];
        ensure!(levels.len() >= rows, "levels cut short");
        let levels: Vec<u8> = levels[..rows].to_vec();
        ensure!(levels.iter().all(|&l| l == ABSENT || l <= MAX_LEVEL), "bad level");
        let upper_rows: Vec<u32> = (0..rows as u32).filter(|&r| matches!(levels[r as usize], 1..=MAX_LEVEL)).collect();
        ensure!(upper_rows.len() == upper_count, "upper layers disagree with levels");
        let mut start = 0u32;
        let upper_start: Vec<u32> = upper_rows
            .iter()
            .map(|&r| {
                let at = start;
                start += u32::from(levels[r as usize]) * m as u32;
                at
            })
            .collect();
        let slots = rows * m * 2 + start as usize;
        let links = &body[HEADER + rows..];
        if links.len() != slots * 4 {
            bail!("links cut short or too long");
        }
        // Each link is read once into the vector it belongs to: no copy of all
        // the links first, which doubled the memory of a big graph while loading.
        let link = |c: &[u8; 4]| u32::from_le_bytes(*c);
        let (bottom_bytes, upper_bytes) = links.split_at(rows * m * 2 * 4);
        let bottom: Vec<u32> = bottom_bytes.as_chunks::<4>().0.iter().map(link).collect();
        let upper: Vec<u32> = upper_bytes.as_chunks::<4>().0.iter().map(link).collect();
        ensure!(bottom.iter().chain(&upper).all(|&l| l == EMPTY || (l as usize) < rows), "link out of range");
        Ok(Self {
            rows,
            m,
            entry,
            max_level: max_level as u8,
            present,
            fingerprint,
            recall,
            levels,
            bottom,
            upper_rows,
            upper_start,
            upper,
        })
    }
}

struct Plan {
    row: u32,
    level: u8,
    links: Vec<Vec<u32>>,
}

/// The `k` rows most similar to `query`, by comparing every row. Equal scores
/// favour the lower row. Used to check recall.
pub fn exact_top(src: &impl VectorSource, query: &[f32], k: usize) -> Vec<u32> {
    let mut best: Vec<Scored> = (0..src.rows())
        .into_par_iter()
        .filter_map(|row| src.similarity(row, query).map(|s| Scored(s, row as u32)))
        .collect();
    best.sort_unstable_by(|a, b| b.cmp(a));
    best.truncate(k);
    best.into_iter().map(|s| s.1).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Random unit vectors in clusters, in memory.
    pub(crate) struct Flat {
        pub dims: usize,
        pub data: Vec<f32>,
        pub absent: Vec<usize>,
    }

    impl Flat {
        pub fn clustered(rows: usize, dims: usize, clusters: usize, spread: f32, seed: u64) -> Self {
            let mut state = seed | 1;
            let mut next = move || {
                state = splitmix(state);
                ((state >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
            };
            let centres: Vec<Vec<f32>> = (0..clusters).map(|_| (0..dims).map(|_| next()).collect()).collect();
            let mut data = Vec::with_capacity(rows * dims);
            for row in 0..rows {
                let v: Vec<f32> = centres[row % clusters].iter().map(|c| c + spread * next()).collect();
                let norm = dot(&v, &v).sqrt();
                data.extend(v.iter().map(|x| x / norm));
            }
            Self { dims, data, absent: Vec::new() }
        }

        pub fn row(&self, row: usize) -> &[f32] {
            &self.data[row * self.dims..(row + 1) * self.dims]
        }
    }

    impl VectorSource for Flat {
        fn rows(&self) -> usize {
            self.data.len() / self.dims
        }
        fn dims(&self) -> usize {
            self.dims
        }
        fn load(&self, row: usize, out: &mut [f32]) -> bool {
            if self.absent.contains(&row) {
                return false;
            }
            out.copy_from_slice(self.row(row));
            true
        }
        fn similarity(&self, row: usize, query: &[f32]) -> Option<f32> {
            (!self.absent.contains(&row)).then(|| dot(self.row(row), query))
        }
    }

    fn recall(src: &Flat, graph: &Graph, queries: usize) -> f32 {
        let (mut hit, mut total) = (0, 0);
        for q in 0..queries {
            let mut query: Vec<f32> =
                src.row(q * 37 % src.rows()).iter().zip(src.row(q * 91 % src.rows())).map(|(a, b)| a + b).collect();
            let norm = dot(&query, &query).sqrt();
            query.iter_mut().for_each(|v| *v /= norm);
            let exact = exact_top(src, &query, 10);
            let found = graph.search(src, &query, 10, Params::default(), &|_| true);
            hit += exact.iter().filter(|r| found.iter().any(|(_, f)| f == *r)).count();
            total += 10;
        }
        hit as f32 / total as f32
    }

    #[test]
    fn finds_most_of_the_exact_neighbours() {
        let src = Flat::clustered(6000, 48, 40, 0.8, 1);
        let graph = Graph::build(&src, Params::default());
        assert_eq!(graph.present(), 6000);
        let found = recall(&src, &graph, 40);
        assert!(found >= 0.95, "recall {found}");
        assert!(graph.recall() >= 0.9, "build check {}", graph.recall());
    }

    #[test]
    fn the_same_rows_give_the_same_bytes_and_results() {
        let src = Flat::clustered(3000, 32, 20, 0.8, 2);
        let a = Graph::build(&src, Params::default());
        let b = Graph::build(&src, Params::default());
        assert!(a.to_bytes() == b.to_bytes(), "builds differ");
        let query = src.row(5).to_vec();
        let live = |_: u32| true;
        assert_eq!(
            a.search(&src, &query, 10, Params::default(), &live),
            Graph::from_bytes(&a.to_bytes()).unwrap().search(&src, &query, 10, Params::default(), &live)
        );
    }

    #[test]
    fn rows_without_a_vector_and_removed_rows_are_left_out() {
        let mut src = Flat::clustered(2000, 32, 10, 0.8, 3);
        src.absent = (0..2000).filter(|r| r % 10 == 0).collect();
        let graph = Graph::build(&src, Params::default());
        assert_eq!(graph.present(), 1800);
        let query = src.row(1).to_vec();
        let found = graph.search(&src, &query, 20, Params::default(), &|row| row % 3 != 1);
        assert_eq!(found.len(), 20);
        assert!(found.iter().all(|&(_, row)| row % 10 != 0 && row % 3 != 1), "{found:?}");
    }

    #[test]
    fn a_damaged_file_is_refused() {
        let src = Flat::clustered(500, 16, 5, 0.8, 4);
        let bytes = Graph::build(&src, Params::default()).to_bytes();
        assert!(Graph::from_bytes(&bytes).is_ok());
        assert!(Graph::from_bytes(&bytes[..bytes.len() - 1]).is_err(), "cut short");
        assert!(Graph::from_bytes(&[]).is_err());
        let mut flipped = bytes.clone();
        flipped[HEADER + 700] ^= 0x40;
        assert!(Graph::from_bytes(&flipped).is_err(), "checksum");
        let mut other = bytes;
        other[0] = b'X';
        assert!(Graph::from_bytes(&other).is_err(), "magic");
    }

    #[test]
    fn tiny_and_empty_segments_work() {
        let one = Flat::clustered(1, 8, 1, 0.1, 5);
        let graph = Graph::build(&one, Params::default());
        assert_eq!(graph.search(&one, one.row(0), 5, Params::default(), &|_| true).len(), 1);
        let none = Flat { dims: 8, data: Vec::new(), absent: Vec::new() };
        let graph = Graph::build(&none, Params::default());
        assert!(graph.search(&none, &[0.0; 8], 5, Params::default(), &|_| true).is_empty());
        assert!(Graph::from_bytes(&graph.to_bytes()).is_ok());
    }
}
