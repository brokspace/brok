//! The workspace index: every partition, plus the indexing pipeline.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use brok_core::config::{IndexConfig, StoreBackend};
use brok_core::resources::Resources;
use brok_core::{BrokConfig, PartitionMap, Tier, Workspace, WorkspacePaths};
use brok_sdk::payload::IndexUpdated;
use globset::{Glob, GlobSet, GlobSetBuilder};
use rayon::prelude::*;
use sha2::{Digest, Sha256};

use crate::chunk::{Chunk, ChunkOptions, chunk_file};
use crate::embed::{EmbedKind, Embedder};
use crate::links::{LinkStatus, LinkedIndex};
use crate::memory::MemorySearch;
use crate::os;
use crate::partition_index::{EmbeddingInfo, FileRecord, MANIFEST_FILE, PartitionIndex};
use crate::store::ann;

/// How often the vector pass saves what it embedded (ADR 0018).
const CHECKPOINT: Duration = Duration::from_secs(60);
/// A save may take at most this fraction (1 / n) of the time between saves.
const SAVE_SHARE: u32 = 50;
/// Fewest chunks embedded between two saves.
const MIN_JOB: usize = 64;
/// Replaced data younger than this is kept: a reader may still be using it.
const KEEP_REPLACED: Duration = Duration::from_secs(10 * 60);

/// How the index is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Search only; never modifies anything on disk.
    ReadOnly,
    /// Exclusive writer (holds `databases/.lock`).
    ReadWrite,
    /// [`Self::ReadWrite`] starting from nothing: the stored partitions are
    /// removed unread, so a damaged index can be rebuilt.
    Rebuild,
}

/// Indexing progress notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Walking the workspace.
    Scanning,
    /// Files that need (re)indexing in a partition.
    Partition {
        /// Partition id.
        id: String,
        /// Files to process.
        files: usize,
    },
    /// Every change is searchable by keywords; `waiting` chunks still have to
    /// be embedded.
    TextReady {
        /// Chunks without a vector yet.
        waiting: usize,
    },
    /// Chunks embedded and saved so far.
    Vectors {
        /// Saved.
        done: usize,
        /// Waiting when this pass started.
        total: usize,
    },
    /// Files processed so far in the current partition.
    Files {
        /// Processed.
        done: usize,
        /// Total.
        total: usize,
    },
}

/// Outcome of an indexing run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexReport {
    /// Files seen on disk.
    pub files_scanned: usize,
    /// Files (re)chunked.
    pub files_indexed: usize,
    /// Files whose content did not change.
    pub files_unchanged: usize,
    /// Files removed from the index (deleted, excluded or binary).
    pub files_removed: usize,
    /// Chunks written.
    pub chunks: usize,
    /// Chunks that got their vector, including ones left by an earlier run.
    pub vectors_added: usize,
    /// Wall clock time.
    pub duration: Duration,
}

impl From<&IndexReport> for IndexUpdated {
    fn from(report: &IndexReport) -> Self {
        Self {
            files_indexed: report.files_indexed,
            files_removed: report.files_removed,
            chunks: report.chunks,
            duration_ms: u64::try_from(report.duration.as_millis()).unwrap_or(u64::MAX),
        }
    }
}

/// Chunks up to which the built-in store's exact search is the design
/// (ADR 0021): about 15 000 source files.
pub const EXACT_SEARCH_CHUNKS: usize = 100_000;

/// Per-partition summary for `brok status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionStatus {
    /// Partition id.
    pub id: String,
    /// Workspace relative path (`""` for the root).
    pub path: String,
    /// Storage tier.
    pub tier: Tier,
    /// Store backend.
    pub backend: &'static str,
    /// Indexed files.
    pub files: usize,
    /// Indexed chunks.
    pub chunks: usize,
    /// Chunks that have their vector (0 without semantic search).
    pub embedded: usize,
    /// Chunks still waiting for their vector.
    pub waiting: usize,
    /// Whether searches use the vectors: enough chunks have one.
    pub semantic: bool,
    /// The approximate vector graphs of the built-in store (`None` for other stores).
    pub ann: Option<ann::Status>,
    /// Embedding model and dimensions the stored vectors were made with.
    pub embedding: Option<EmbeddingInfo>,
}

/// What `brok status` and `brok doctor` say when the stored vectors were
/// made with another model or width than `brok.yml` asks for: the next
/// `brok index` discards and embeds those partitions again (ADR 0048).
/// `None` when they agree, when embeddings are off, or for text-only
/// partitions.
pub fn embedding_mismatch(config: &brok_core::config::EmbeddingsConfig, parts: &[PartitionStatus]) -> Option<String> {
    if !config.enabled {
        return None;
    }
    // The id the embedder records: the canonical one for known models.
    let wanted = config.profile().map_or(config.model.as_str(), |m| m.id());
    let stored =
        parts.iter().filter_map(|p| p.embedding.as_ref()).find(|e| e.model != wanted || e.dims != config.dimensions)?;
    Some(format!(
        "the index was built with {} ({} dims) but brok.yml asks for {} ({} dims); the next `brok index` embeds \
         every file again (run `brok index --rebuild` now, or set embeddings.model back to {})",
        stored.model, stored.dims, wanted, config.dimensions, stored.model
    ))
}

/// Embeds some waiting files. It borrows nothing from the index, so searches
/// go on while it runs; [`Index::save_vectors`] applies the result.
pub struct VectorJob {
    partition: usize,
    /// Path and the content hash the index has for it.
    files: Vec<(String, String)>,
    root: PathBuf,
    embedder: Arc<dyn Embedder>,
    options: ChunkOptions,
    max_bytes: u64,
    /// Runs at low OS priority (`index.low_priority`).
    low_priority: bool,
    /// Chunks embedded per call.
    chunk_batch: usize,
    /// Free memory after the job (`runtime.resource_profile: low`).
    trim: bool,
}

/// What a [`VectorJob`] computed.
pub struct VectorBatch {
    partition: usize,
    files: Vec<EmbeddedFile>,
}

/// A waiting file as it is on disk now: path, expected hash and content.
type ReadFile = (String, String, Option<(FileRecord, Vec<Chunk>)>);

struct EmbeddedFile {
    rel: String,
    /// The hash the index had when the job was made.
    expected: String,
    /// `None` when the file is gone or no longer indexable.
    content: Option<(FileRecord, Vec<Chunk>, Vec<Vec<f32>>)>,
}

impl VectorJob {
    /// Reads, chunks and embeds the files.
    pub async fn run(self) -> Result<VectorBatch> {
        let VectorJob { partition, files, root, embedder, options, max_bytes, low_priority, chunk_batch, trim } = self;
        crate::priority::background(low_priority, None, move || {
            let read: Vec<ReadFile> = files
                .into_iter()
                .map(|(rel, expected)| {
                    let outcome = FileMeta::stat(&root, &rel)
                        .map(|file| read_and_chunk(&root, file, &HashMap::new(), max_bytes, options));
                    let content = match outcome {
                        Some(Outcome::Chunked { record, chunks, .. }) => Some((record, chunks)),
                        _ => None,
                    };
                    (rel, expected, content)
                })
                .collect();
            // Embedded together, whatever file they come from: batches stay full.
            let texts: Vec<String> = read
                .iter()
                .filter_map(|(_, _, content)| content.as_ref())
                .flat_map(|(_, chunks)| chunks.iter().map(Chunk::embedding_text))
                .collect();
            let mut vectors = Vec::with_capacity(texts.len());
            for group in texts.chunks(chunk_batch) {
                vectors.extend(embedder.embed(group, EmbedKind::Document)?);
            }
            anyhow::ensure!(
                vectors.len() == texts.len(),
                "the model returned {} vectors for {} texts",
                vectors.len(),
                texts.len()
            );
            let mut vectors = vectors.into_iter();
            let out = read
                .into_iter()
                .map(|(rel, expected, content)| {
                    let content = content.map(|(record, chunks)| {
                        let own = vectors.by_ref().take(chunks.len()).collect();
                        (record, chunks, own)
                    });
                    EmbeddedFile { rel, expected, content }
                })
                .collect();
            if trim {
                os::release_freed_memory();
            }
            Ok(VectorBatch { partition, files: out })
        })
        .await?
    }
}

/// The index of a whole workspace.
pub struct Index {
    pub(crate) root: PathBuf,
    pub(crate) config: BrokConfig,
    /// What indexing may use (`runtime.resource_profile` and its keys).
    resources: Resources,
    /// Adapts the limits to the machine between batches (`index.adaptive`).
    throttle: crate::throttle::Throttle,
    pub(crate) partitions: PartitionMap,
    pub(crate) parts: Vec<PartitionIndex>,
    pub(crate) embedder: Option<Arc<dyn Embedder>>,
    /// Linked workspaces, opened on the first search.
    pub(crate) links: tokio::sync::Mutex<Vec<LinkedIndex>>,
    pub(crate) memory: MemorySearch,
    /// Local metrics of this workspace (`brok stats`).
    pub(crate) metrics: brok_core::metrics::Recorder,
    filter: FileFilter,
    checkpoint: Duration,
    _lock: Option<File>,
}

impl Index {
    /// Opens the index of `workspace`.
    ///
    /// In [`Access::ReadWrite`] mode the embedder must be present whenever
    /// embeddings are enabled, so that a missing model can never silently
    /// produce an index without vectors.
    pub async fn open(workspace: &Workspace, embedder: Option<Arc<dyn Embedder>>, access: Access) -> Result<Self> {
        Self::open_with(workspace, embedder, access, true).await
    }

    /// Opens the index of a linked workspace: always searched with its local
    /// vectors, so a question asked in one project never reaches a vector server
    /// that project does not use (ADR 0026).
    pub(crate) async fn open_local(workspace: &Workspace, access: Access) -> Result<Self> {
        Self::open_with(workspace, None, access, false).await
    }

    async fn open_with(
        workspace: &Workspace,
        embedder: Option<Arc<dyn Embedder>>,
        access: Access,
        replicas: bool,
    ) -> Result<Self> {
        let config = workspace.config().clone();
        let paths = workspace.paths();
        let writable = access != Access::ReadOnly;
        let lock = if writable { Some(acquire_write_lock(paths)?) } else { None };
        if writable && config.embeddings.enabled && embedder.is_none() {
            bail!("embeddings are enabled but no embedding model is loaded");
        }

        let embedding = embedder.as_ref().map(|e| EmbeddingInfo { model: e.model_id().to_owned(), dims: e.dims() });
        let partitions = PartitionMap::discover(workspace.root(), config.workspace.submodules);
        // Only `index.store: qdrant` and a connection the user made on this machine reach a server.
        let connection = (replicas && config.index.store == StoreBackend::Qdrant)
            .then(|| {
                brok_core::vector_server::VectorServers::user()?
                    .get(workspace.root(), brok_core::state::read_id(&paths.brokspace).as_deref())
            })
            .flatten();
        let replica_dir = paths.state.join("replica");
        let mut parts = Vec::with_capacity(partitions.len());
        for partition in partitions.iter() {
            if !writable && !partition.database_dir(paths).exists() {
                continue; // never indexed: nothing to search, and read-only must not create it
            }
            if access == Access::Rebuild {
                PartitionIndex::discard(paths, partition, config.index.store)?;
            }
            let mut part =
                PartitionIndex::open(paths, partition.clone(), config.index.store, embedding.clone(), writable)
                    .await?
                    .with_ann(ann::Settings::from_config(&config.index));
            if let Some(connection) = &connection {
                part.attach_replica(&replica_dir, connection);
            }
            parts.push(part);
        }

        let links = LinkedIndex::all(workspace);
        let shown: Vec<_> = links.iter().map(|l| (l.link.clone(), l.prefix.clone())).collect();
        let memory = MemorySearch::new(workspace, &shown);
        let metrics = brok_core::metrics::Recorder::new(paths, &config.metrics);
        Ok(Self {
            root: workspace.root().to_path_buf(),
            filter: FileFilter::new(&config.index)?,
            resources: config.resources(),
            throttle: crate::throttle::Throttle::new(config.index.adaptive),
            config,
            partitions,
            parts,
            embedder,
            links: tokio::sync::Mutex::new(links),
            memory,
            metrics,
            checkpoint: CHECKPOINT,
            _lock: lock,
        })
    }

    /// Indexes the whole workspace incrementally (or from scratch with
    /// `rebuild`): first the text of every change, then the vectors, saved
    /// as they are computed. Interrupted, it resumes where it stopped.
    pub async fn index_all(&mut self, rebuild: bool, progress: &(dyn Fn(Progress) + Sync)) -> Result<IndexReport> {
        let started = Instant::now();
        let mut report = self.index_text(rebuild, progress).await?;
        report.vectors_added = self.fill_vectors(progress).await?;
        // A store that grew past `index.ann_threshold`, or came from a brok
        // without vector graphs, gets them here even when nothing changed.
        for part in &mut self.parts {
            part.build_ann().await?;
            // Brings a vector server up to date when nothing else changed (a first connection).
            if let Err(e) = part.sync_replica().await {
                tracing::warn!(partition = %part.partition.id, "the vector server was not brought up to date: {e:#}");
            }
        }
        report.duration = started.elapsed();
        Ok(report)
    }

    /// The first pass of [`Self::index_all`]: afterwards every change is
    /// found by keywords, and chunks may wait for their vectors.
    pub async fn index_text(&mut self, rebuild: bool, progress: &(dyn Fn(Progress) + Sync)) -> Result<IndexReport> {
        let started = Instant::now();
        if rebuild {
            for part in &mut self.parts {
                part.reset(self.config.index.store).await?;
            }
        }
        progress(Progress::Scanning);
        let (files_scanned, work) = self.scan().await?;
        let mut report = IndexReport { files_scanned, ..IndexReport::default() };

        for (i, (candidates, deleted)) in work.into_iter().enumerate() {
            if candidates.is_empty() && deleted.is_empty() {
                continue;
            }
            progress(Progress::Partition { id: self.parts[i].partition.id.clone(), files: candidates.len() });
            self.process(i, candidates, deleted, progress, &mut report).await?;
        }
        if self.waiting_chunks() > 0 {
            // Embedding runs next to this process' largest buffers.
            os::release_freed_memory();
        }
        report.duration = started.elapsed();
        self.record_index("full", &report);
        Ok(report)
    }

    /// Walks the workspace and returns the number of files seen and, for each
    /// partition, the files to (re)index and the ones that disappeared. Files
    /// arrive in batches and unchanged ones are dropped at once, so memory
    /// grows with what changed rather than with the size of the workspace.
    async fn scan(&self) -> Result<(usize, Vec<PartitionWork>)> {
        let (batches, mut walked) = tokio::sync::mpsc::channel(SCAN_BATCHES);
        let root = self.root.clone();
        let walker = tokio::task::spawn_blocking(move || walk(&root, &batches));

        let positions: HashMap<&str, usize> =
            self.parts.iter().enumerate().map(|(i, part)| (part.partition.id.as_str(), i)).collect();
        // Indexed files not seen yet; whatever is left at the end was deleted.
        let mut unseen: Vec<BTreeSet<&str>> =
            self.parts.iter().map(|part| part.files().keys().map(String::as_str).collect()).collect();
        let mut work: Vec<PartitionWork> = self.parts.iter().map(|_| PartitionWork::default()).collect();
        let mut scanned = 0;
        while let Some(batch) = walked.recv().await {
            scanned += batch.len();
            for file in batch {
                if !self.filter.allows(&file.rel) {
                    continue;
                }
                let Some(&i) = positions.get(self.partitions.resolve(&file.rel).id.as_str()) else { continue };
                unseen[i].remove(file.rel.as_str());
                let record = self.parts[i].files().get(&file.rel);
                if record.is_none_or(|r| r.size != file.size || r.modified != file.modified) {
                    work[i].0.push(file);
                }
            }
        }
        // A walk that failed halfway must not read as files being deleted.
        walker.await??;
        for (work, unseen) in work.iter_mut().zip(unseen) {
            work.1 = unseen.into_iter().map(str::to_owned).collect();
        }
        Ok((scanned, work))
    }

    /// Chunks waiting for a vector, in every partition.
    pub fn waiting_chunks(&self) -> usize {
        if self.embedder.is_none() {
            return 0;
        }
        self.parts.iter().map(|part| part.chunk_counts().1).sum()
    }

    /// The next files to embed, about `max_chunks` chunks of one partition;
    /// `None` when nothing waits.
    pub fn vector_job(&self, max_chunks: usize) -> Option<VectorJob> {
        let embedder = self.embedder.clone()?;
        for (partition, part) in self.parts.iter().enumerate() {
            if !part.defers_vectors() {
                continue;
            }
            let mut chunks = 0;
            let mut bytes = 0u64;
            let mut files = Vec::new();
            for (rel, record) in part.files().iter().filter(|(_, record)| record.pending) {
                // The first file always goes, however large: the job must move.
                if !files.is_empty() && self.resources.inflight_bytes.is_some_and(|budget| bytes + record.size > budget)
                {
                    break;
                }
                chunks += record.chunks as usize;
                bytes += record.size;
                files.push((rel.clone(), record.hash.clone()));
                if chunks >= max_chunks {
                    break;
                }
            }
            if !files.is_empty() {
                return Some(VectorJob {
                    partition,
                    files,
                    root: self.root.clone(),
                    embedder,
                    options: ChunkOptions { max_lines: self.config.index.max_chunk_lines },
                    max_bytes: self.config.index.max_file_kb * 1024,
                    low_priority: self.config.index.low_priority,
                    chunk_batch: self.resources.chunk_batch,
                    trim: self.resources.trim_each_batch,
                });
            }
        }
        None
    }

    /// Stores what a job computed and returns the chunks that got a vector.
    /// A file indexed again since the job was made is left for a later one.
    pub async fn save_vectors(&mut self, batch: VectorBatch) -> Result<usize> {
        let chunk_batch = self.resources.chunk_batch;
        let part = &mut self.parts[batch.partition];
        let mut replaced = Vec::new();
        let mut apply = Vec::new();
        for file in batch.files {
            let current = part.files().get(&file.rel).is_some_and(|r| r.pending && r.hash == file.expected);
            if current {
                replaced.push(file.rel.clone());
                apply.push(file);
            }
        }
        if apply.is_empty() {
            return Ok(0);
        }
        part.store.delete_paths(&replaced).await?;
        let mut saved = 0;
        for file in apply {
            let Some((record, chunks, vectors)) = file.content else {
                part.bm25.remove_path(&file.rel);
                part.forget(&file.rel);
                continue;
            };
            // Edited since the text pass: its keywords changed too.
            if record.hash != file.expected {
                part.bm25.remove_path(&file.rel);
                for chunk in &chunks {
                    part.bm25.add(&chunk.id, &chunk.path, &chunk.embedding_text());
                }
            }
            for (group, vectors) in chunks.chunks(chunk_batch).zip(vectors.chunks(chunk_batch)) {
                part.store.append(group, Some(vectors)).await?;
            }
            saved += chunks.len();
            part.record(file.rel, record);
        }
        part.save().await?;
        os::release_freed_memory();
        Ok(saved)
    }

    /// The second pass of [`Self::index_all`]: embeds everything waiting,
    /// saving about once a minute. Returns the chunks that got a vector.
    pub async fn fill_vectors(&mut self, progress: &(dyn Fn(Progress) + Sync)) -> Result<usize> {
        let total = self.waiting_chunks();
        if total == 0 {
            return Ok(0);
        }
        progress(Progress::TextReady { waiting: total });
        let mut pace = self.pace();
        let mut done = 0;
        while let Some(job) = self.vector_job(pace.chunks) {
            // Waits, briefly, while memory is nearly gone.
            let _ = self.throttle.next_batch(self.resources).await;
            let started = Instant::now();
            let batch = job.run().await?;
            let embedding = started.elapsed();
            let saving = Instant::now();
            let saved = self.save_vectors(batch).await?;
            pace.record(saved, embedding, saving.elapsed());
            done += saved;
            progress(Progress::Vectors { done: done.min(total), total });
        }
        self.prune_replaced().await;
        Ok(done)
    }

    /// Frees the space of rows replaced a while ago. Failing costs disk only.
    pub async fn prune_replaced(&mut self) {
        for part in &mut self.parts {
            if let Err(e) = part.store.prune(KEEP_REPLACED).await {
                tracing::warn!(partition = %part.partition.id, error = %e, "cannot remove replaced index data");
            }
        }
    }

    pub(crate) fn pace(&self) -> Pace {
        Pace::new(self.checkpoint, self.resources.vector_job_chunks)
    }

    /// When any partition was last saved to disk: a reader holding an older
    /// snapshot opens the index again.
    pub fn saved_at(paths: &WorkspacePaths) -> Option<std::time::SystemTime> {
        let manifest = |dir: PathBuf| std::fs::metadata(dir.join(MANIFEST_FILE)).and_then(|m| m.modified()).ok();
        let nested = std::fs::read_dir(paths.databases.join("hot")).into_iter().flatten().flatten();
        std::iter::once(paths.databases.join("cold")).chain(nested.map(|e| e.path())).filter_map(manifest).max()
    }

    /// Replaces the resolved limits (tests).
    #[doc(hidden)]
    pub fn set_resources(&mut self, resources: Resources) {
        self.resources = resources;
    }

    /// Saves vectors this often instead of about once a minute (tests).
    #[doc(hidden)]
    pub fn set_checkpoint(&mut self, interval: Duration) {
        self.checkpoint = interval;
    }

    /// Applies a set of workspace relative changes (from `file:changed`).
    pub async fn apply_changes(&mut self, changed: &[String], deleted: &[String]) -> Result<IndexReport> {
        let mut report = self.apply_changes_text(changed, deleted).await?;
        let started = Instant::now();
        report.vectors_added = self.fill_vectors(&|_| {}).await?;
        report.duration += started.elapsed();
        Ok(report)
    }

    /// [`Self::apply_changes`] without computing the vectors.
    pub async fn apply_changes_text(&mut self, changed: &[String], deleted: &[String]) -> Result<IndexReport> {
        let started = Instant::now();
        let mut report = IndexReport::default();
        let mut work: HashMap<usize, (Vec<FileMeta>, Vec<String>)> = HashMap::new();

        let paths: BTreeSet<String> = changed.iter().chain(deleted).map(|p| normalize(p)).collect();
        // What the walk of the whole workspace would not reach (ignored by git) is
        // not indexed because an event names it either.
        let present: Vec<String> = paths
            .iter()
            .filter(|rel| {
                self.filter.allows(rel)
                    && !brok_core::fsutil::in_managed_dir(&self.root, rel)
                    && !is_shared_memory(rel)
                    && FileMeta::stat(&self.root, rel).is_some()
            })
            .cloned()
            .collect();
        let root = self.root.clone();
        let reached = tokio::task::spawn_blocking(move || {
            reachable(&root, &present.iter().map(String::as_str).collect::<Vec<_>>())
        })
        .await
        .context("looking for what git ignores")?;
        for rel in paths {
            let Some(i) = self.part_index_for(&rel) else { continue };
            let entry = work.entry(i).or_default();
            match FileMeta::stat(&self.root, &rel).filter(|_| reached.contains(&rel)) {
                Some(meta) => entry.0.push(meta),
                None if self.parts[i].files().contains_key(&rel) => entry.1.push(rel),
                None => {}
            }
        }
        for (i, (candidates, removed)) in work {
            report.files_scanned += candidates.len();
            self.process(i, candidates, removed, &|_| {}, &mut report).await?;
        }
        report.duration = started.elapsed();
        if report.files_indexed + report.files_removed > 0 {
            self.record_index("changes", &report);
        }
        Ok(report)
    }

    fn record_index(&self, mode: &str, report: &IndexReport) {
        self.metrics.record(
            "index",
            Some(report.duration),
            serde_json::json!({
                "mode": mode,
                "files_scanned": report.files_scanned,
                "files_indexed": report.files_indexed,
                "files_removed": report.files_removed,
                "chunks": report.chunks,
            }),
        );
    }

    /// Brings the vector server's copy of every partition to the saved state
    /// (`index.store: qdrant` and a connection). Says how many vectors were
    /// uploaded and how many points deleted. A failure leaves searches local.
    pub async fn sync_replicas(&mut self, reset: bool) -> Result<crate::qdrant::SyncReport> {
        let mut total = crate::qdrant::SyncReport::default();
        for part in &mut self.parts {
            if reset {
                part.reset_replica().await?;
            }
            if let Some(report) = part.sync_replica().await? {
                total.uploaded += report.uploaded;
                total.deleted += report.deleted;
            }
        }
        Ok(total)
    }

    /// For each partition with a vector server: points held and whether the server holds the saved state.
    pub fn replica_status(&self) -> Vec<(String, usize, bool)> {
        self.parts
            .iter()
            .filter_map(|p| p.replica_state().map(|(held, current)| (p.partition.id.clone(), held, current)))
            .collect()
    }

    /// Why a search did not use the vector server, if it did not.
    pub fn replica_notices(&self) -> Vec<String> {
        let mut notices: Vec<String> = self.parts.iter().filter_map(|p| p.replica()?.notice()).collect();
        notices.sort();
        notices.dedup();
        notices
    }

    /// Per-partition statistics.
    pub async fn status(&self) -> Result<Vec<PartitionStatus>> {
        let mut out = Vec::with_capacity(self.parts.len());
        for part in &self.parts {
            // The manifest is what is indexed; a store may hold rows of an
            // interrupted run until the next one replaces them.
            let (chunks, waiting) = part.chunk_counts();
            out.push(PartitionStatus {
                id: part.partition.id.clone(),
                path: part.partition.path.clone(),
                tier: part.partition.tier,
                backend: part.store.backend_name(),
                files: part.files().len(),
                chunks,
                embedded: if part.store.dims().is_some() { chunks - waiting } else { 0 },
                waiting: if part.store.dims().is_some() { waiting } else { 0 },
                semantic: part.searches_by_meaning(),
                ann: part.ann_status(),
                embedding: part.embedding().cloned(),
            });
        }
        Ok(out)
    }

    /// For each partition whose searches use vector graphs, the percent of the
    /// exact top 10 they return over `queries` stored vectors. Compares
    /// against exact search: use it in a check, not on every command.
    pub fn ann_recall(&self, queries: usize) -> Vec<(String, u8)> {
        self.parts.iter().filter_map(|part| Some((part.partition.id.clone(), part.ann_recall(queries)?))).collect()
    }

    /// Linked workspaces and whether they can be searched.
    pub async fn link_status(&self) -> Vec<LinkStatus> {
        let mut links = self.links.lock().await;
        let mut out = Vec::with_capacity(links.len());
        for link in links.iter_mut() {
            out.push(link.status(&self.config).await);
        }
        out
    }

    /// The loaded embedder, if any.
    pub fn embedder(&self) -> Option<&Arc<dyn Embedder>> {
        self.embedder.as_ref()
    }

    fn part_index_for(&self, rel: &str) -> Option<usize> {
        let id = &self.partitions.resolve(rel).id;
        self.parts.iter().position(|p| &p.partition.id == id)
    }

    async fn process(
        &mut self,
        i: usize,
        candidates: Vec<FileMeta>,
        deleted: Vec<String>,
        progress: &(dyn Fn(Progress) + Sync),
        report: &mut IndexReport,
    ) -> Result<()> {
        let total = candidates.len();
        let options = ChunkOptions { max_lines: self.config.index.max_chunk_lines };
        let max_bytes = self.config.index.max_file_kb * 1024;

        // Removals first.
        if !deleted.is_empty() {
            self.parts[i].store.delete_paths(&deleted).await?;
            for path in &deleted {
                self.parts[i].bm25.remove_path(path);
                self.parts[i].forget(path);
            }
            report.files_removed += deleted.len();
        }

        let mut done = 0;
        // File bytes indexed since the last commit.
        let mut uncommitted = 0u64;
        let mut remaining = candidates;
        while !remaining.is_empty() {
            // The profile's limits, or smaller ones while the machine is pressed.
            let resources = self.throttle.next_batch(self.resources).await;
            // The next batch is read only once this one is written, so the bytes in
            // flight are the bytes of one batch: a file over `max_bytes` is not read.
            let admitted = crate::budget::admit(&remaining, resources.file_batch, resources.inflight_bytes, |file| {
                if file.size > max_bytes { 0 } else { file.size }
            });
            let batch: Vec<FileMeta> = remaining.drain(..admitted).collect();
            uncommitted += batch.iter().map(|file| if file.size > max_bytes { 0 } else { file.size }).sum::<u64>();
            done += batch.len();
            let previous: HashMap<String, FileRecord> = batch
                .iter()
                .filter_map(|f| self.parts[i].files().get(&f.rel).map(|r| (f.rel.clone(), r.clone())))
                .collect();
            let root = self.root.clone();
            let outcomes =
                crate::priority::background(self.config.index.low_priority, resources.parallel_files, move || {
                    batch
                        .into_par_iter()
                        .map(|file| read_and_chunk(&root, file, &previous, max_bytes, options))
                        .collect::<Vec<_>>()
                })
                .await?;

            let mut stale = Vec::new();
            let mut chunks: Vec<Chunk> = Vec::new();
            let mut records = Vec::new();
            for outcome in outcomes {
                match outcome {
                    Outcome::Unchanged { rel, record } => {
                        report.files_unchanged += 1;
                        self.parts[i].record(rel, record);
                    }
                    Outcome::Skipped { rel } => {
                        if self.parts[i].files().contains_key(&rel) {
                            report.files_removed += 1;
                            self.parts[i].forget(&rel);
                            stale.push(rel);
                        }
                    }
                    Outcome::Chunked { rel, record, chunks: file_chunks } => {
                        report.files_indexed += 1;
                        stale.push(rel.clone());
                        records.push((rel, record));
                        chunks.extend(file_chunks);
                    }
                }
            }

            if !stale.is_empty() {
                self.parts[i].store.delete_paths(&stale).await?;
                for path in &stale {
                    self.parts[i].bm25.remove_path(path);
                }
            }
            // A store that allows it gets the text now and the vectors in
            // the second pass.
            let defer = self.embedder.is_some() && self.parts[i].defers_vectors();
            for group in chunks.chunks(resources.chunk_batch) {
                let vectors = if defer { None } else { self.embed_documents(group).await? };
                self.parts[i].store.append(group, vectors.as_deref()).await?;
                for chunk in group {
                    self.parts[i].bm25.add(&chunk.id, &chunk.path, &chunk.embedding_text());
                }
            }
            report.chunks += chunks.len();
            for (rel, mut record) in records {
                record.pending = defer && record.chunks > 0;
                self.parts[i].record(rel, record);
            }
            progress(Progress::Files { done, total });
            // The store keeps what is appended in memory until it is committed:
            // a run bounded by `commit_after_bytes` writes it out as it goes.
            if resources.commit_after_bytes.is_some_and(|limit| uncommitted >= limit) && !remaining.is_empty() {
                self.parts[i].save().await?;
                uncommitted = 0;
            }
            if resources.trim_each_batch {
                os::release_freed_memory();
            }
        }

        self.parts[i].save().await
    }

    async fn embed_documents(&self, chunks: &[Chunk]) -> Result<Option<Vec<Vec<f32>>>> {
        let Some(embedder) = self.embedder.clone() else { return Ok(None) };
        let texts: Vec<String> = chunks.iter().map(Chunk::embedding_text).collect();
        let low = self.config.index.low_priority;
        let vectors =
            crate::priority::background(low, None, move || embedder.embed(&texts, EmbedKind::Document)).await??;
        Ok(Some(vectors))
    }
}

/// How many chunks to embed before the next save: about `checkpoint` worth
/// of work, longer when saving is slow (a large Arrow store).
pub(crate) struct Pace {
    checkpoint: Duration,
    /// Most chunks between two saves.
    max_job: usize,
    pub(crate) chunks: usize,
}

impl Pace {
    pub(crate) fn new(checkpoint: Duration, max_job: usize) -> Self {
        Self { checkpoint, max_job: max_job.max(MIN_JOB), chunks: MIN_JOB }
    }

    pub(crate) fn record(&mut self, saved: usize, embedding: Duration, saving: Duration) {
        // A zero checkpoint (tests) saves as often as it can.
        let spaced = if self.checkpoint.is_zero() { Duration::ZERO } else { saving * SAVE_SHARE };
        let interval = self.checkpoint.max(spaced);
        let per_second = saved as f64 / embedding.as_secs_f64().max(0.001);
        // Grows at most four times at once: the first measure is rough.
        let wanted = (per_second * interval.as_secs_f64()) as usize;
        self.chunks = wanted.clamp(MIN_JOB, self.max_job.min(self.chunks * 4));
    }
}

/// File in `databases/` an index writer holds locked.
pub(crate) const LOCK_FILE: &str = ".lock";

fn acquire_write_lock(paths: &WorkspacePaths) -> Result<File> {
    lock_databases(&paths.databases)
}

/// Takes the write lock of the index in `databases`, the one every writer
/// holds while it lives. Whoever moves or copies a whole index (`brok sync`)
/// holds it too, so no writer changes the files meanwhile. Fails at once when
/// another process holds it.
pub fn lock_databases(databases: &Path) -> Result<File> {
    std::fs::create_dir_all(databases)?;
    let path = databases.join(LOCK_FILE);
    brok_core::fsutil::not_a_link(&path).with_context(|| format!("locking {}", path.display()))?;
    let file = OpenOptions::new().create(true).truncate(false).write(true).open(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            bail!("another brok process is writing the index (`brok run` indexes changes automatically while it runs)")
        }
        Err(TryLockError::Error(e)) => Err(e).with_context(|| format!("locking {}", path.display())),
    }
}

/// Include/exclude rules from `brok.yml`.
pub(crate) struct FileFilter {
    include: GlobSet,
    exclude: GlobSet,
}

impl FileFilter {
    pub(crate) fn new(config: &IndexConfig) -> Result<Self> {
        let build = |patterns: &[String]| -> Result<GlobSet> {
            let mut builder = GlobSetBuilder::new();
            for pattern in patterns {
                builder.add(Glob::new(pattern).with_context(|| format!("invalid glob `{pattern}` in brok.yml"))?);
            }
            Ok(builder.build()?)
        };
        Ok(Self { include: build(&config.include)?, exclude: build(&config.exclude)? })
    }

    pub(crate) fn allows(&self, rel: &str) -> bool {
        // Not configurable: a pattern must not be able to put a key in a prompt.
        !brok_core::fsutil::is_credential_file(rel) && self.include.is_match(rel) && !self.exclude.is_match(rel)
    }
}

/// A partition's files to (re)index, and its files that disappeared.
type PartitionWork = (Vec<FileMeta>, Vec<String>);

/// Files per batch sent by the walker, and batches that may wait.
const SCAN_BATCH: usize = 512;
const SCAN_BATCHES: usize = 4;

#[derive(Debug, Clone)]
struct FileMeta {
    rel: String,
    abs: PathBuf,
    size: u64,
    modified: u64,
}

impl FileMeta {
    fn from_metadata(rel: String, abs: PathBuf, metadata: &std::fs::Metadata) -> Self {
        let modified = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
        Self { rel, abs, size: metadata.len(), modified }
    }

    /// A file named by a change event or an earlier run. Only what the walk
    /// would reach: a link is not followed, in the file or a folder on the way,
    /// and nothing outside `root` is looked at.
    fn stat(root: &Path, rel: &str) -> Option<Self> {
        // Stored paths are workspace relative: an absolute one would replace `root`.
        if Path::new(rel).has_root() {
            return None;
        }
        let abs = root.join(rel);
        let metadata = brok_core::fsutil::metadata_without_links(root, &abs).ok().filter(std::fs::Metadata::is_file)?;
        Some(Self::from_metadata(rel.to_owned(), abs, &metadata))
    }
}

/// The walker over the whole workspace: it honors `.gitignore` (including nested
/// ones), follows no link and leaves out `.git`, `.brokspace`, shared memories
/// and folders brok generated. `only` narrows it further.
fn workspace_walker(root: &Path, only: impl Fn(&ignore::DirEntry) -> bool + Send + Sync + 'static) -> ignore::Walk {
    ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(true)
        .require_git(false)
        .follow_links(false)
        .filter_entry(move |entry| {
            // Shared memories are searched as memories, not as code.
            let skip_name = matches!(
                entry.file_name().to_str(),
                Some(".git" | ".brokspace" | brok_core::workspace::SHARED_MEMORY_DIR)
            );
            // Folders brok generated for other tools (exported skills) are not workspace knowledge.
            let generated = entry.file_type().is_some_and(|t| t.is_dir())
                && entry.path().join(brok_core::fsutil::MANAGED_MARKER).is_file();
            !skip_name && !generated && only(entry)
        })
        .build()
}

/// Which of the workspace relative `paths` the walk of the whole workspace would
/// reach: not ignored by a `.gitignore` (or `.git/info/exclude`, or the user's
/// global rules), not under an ignored folder. A change event names a path, and
/// whoever published it may name one that `brok index` would never read. Only the
/// folders on the way to the paths are listed.
fn reachable(root: &Path, paths: &[&str]) -> HashSet<String> {
    let wanted: HashSet<String> = paths.iter().map(|path| (*path).to_owned()).collect();
    // Every folder on the way, so the walk goes only where a path is.
    let folders: HashSet<String> =
        paths.iter().flat_map(|path| path.match_indices('/').map(|(at, _)| path[..at].to_owned())).collect();
    let base = root.to_path_buf();
    let (on_the_way, wanted_here) = (wanted.clone(), wanted.clone());
    let walker = workspace_walker(root, move |entry| {
        let Some(rel) = brok_core::fsutil::to_workspace_relative(&base, entry.path()) else { return false };
        rel.is_empty() || on_the_way.contains(&rel) || folders.contains(&rel)
    });
    walker
        .flatten()
        .filter(|entry| entry.file_type().is_some_and(|t| t.is_file()))
        .filter_map(|entry| brok_core::fsutil::to_workspace_relative(root, entry.path()))
        .filter(|rel| wanted_here.contains(rel))
        .collect()
}

/// Sends the indexable files to `batches`, honoring `.gitignore` (including
/// nested ones). Stops early if the receiver is gone.
fn walk(root: &Path, batches: &tokio::sync::mpsc::Sender<Vec<FileMeta>>) -> Result<()> {
    let walker = workspace_walker(root, |_| true);
    let mut files = Vec::with_capacity(SCAN_BATCH);
    for entry in walker {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                tracing::debug!(error = %e, "skipping unreadable path");
                continue;
            }
        };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Some(rel) = brok_core::fsutil::to_workspace_relative(root, entry.path()) else { continue };
        if let Ok(metadata) = entry.metadata() {
            files.push(FileMeta::from_metadata(rel, entry.path().to_path_buf(), &metadata));
        }
        if files.len() == SCAN_BATCH {
            let batch = std::mem::replace(&mut files, Vec::with_capacity(SCAN_BATCH));
            if batches.blocking_send(batch).is_err() {
                return Ok(());
            }
        }
    }
    let _ = batches.blocking_send(files);
    Ok(())
}

enum Outcome {
    Unchanged { rel: String, record: FileRecord },
    Skipped { rel: String },
    Chunked { rel: String, record: FileRecord, chunks: Vec<Chunk> },
}

fn read_and_chunk(
    root: &Path,
    file: FileMeta,
    previous: &HashMap<String, FileRecord>,
    max_bytes: u64,
    options: ChunkOptions,
) -> Outcome {
    if file.size > max_bytes {
        return Outcome::Skipped { rel: file.rel };
    }
    // The file may have been replaced by a link since it was listed.
    let mut bytes = Vec::new();
    let read = brok_core::fsutil::open_without_links(root, &file.abs).and_then(|mut open| open.read_to_end(&mut bytes));
    if read.is_err() {
        return Outcome::Skipped { rel: file.rel };
    }
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return Outcome::Skipped { rel: file.rel }; // binary
    }
    let hash = hex::encode(Sha256::digest(&bytes));
    let record = |chunks: u32| FileRecord {
        hash: hash.clone(),
        size: file.size,
        modified: file.modified,
        chunks,
        pending: false,
    };
    if let Some(old) = previous.get(&file.rel).filter(|old| old.hash == hash) {
        // Touched but identical: only refresh the stat data.
        return Outcome::Unchanged { record: FileRecord { pending: old.pending, ..record(old.chunks) }, rel: file.rel };
    }
    let Ok(text) = String::from_utf8(bytes) else { return Outcome::Skipped { rel: file.rel } };
    let chunks = chunk_file(&file.rel, &text, &hash, options);
    Outcome::Chunked { record: record(u32::try_from(chunks.len()).unwrap_or(u32::MAX)), rel: file.rel, chunks }
}

fn is_shared_memory(rel: &str) -> bool {
    rel.split('/').next() == Some(brok_core::workspace::SHARED_MEMORY_DIR)
}

fn normalize(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches("./").to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_other_than_the_index_one_is_reported() {
        use brok_core::config::{EmbeddingModel, EmbeddingsConfig};
        let part = |model: &str, dims| PartitionStatus {
            id: "root".into(),
            path: String::new(),
            tier: Tier::Cold,
            backend: "arrow",
            files: 1,
            chunks: 1,
            embedded: 1,
            waiting: 0,
            semantic: true,
            ann: None,
            embedding: Some(EmbeddingInfo { model: model.into(), dims }),
        };
        let nomic = EmbeddingsConfig::default();
        let qwen =
            EmbeddingsConfig { model: EmbeddingModel::Qwen3Embedding0_6B.id().into(), ..EmbeddingsConfig::default() };
        assert_eq!(embedding_mismatch(&nomic, &[part("nomic-embed-text-v1.5", 768)]), None);
        assert_eq!(embedding_mismatch(&qwen, &[part("qwen3-embedding-0.6b", 768)]), None);
        let upper = EmbeddingsConfig { model: "Qwen3-Embedding-0.6B".into(), ..qwen.clone() };
        assert_eq!(embedding_mismatch(&upper, &[part("qwen3-embedding-0.6b", 768)]), None, "ids are canonical");
        let warning = embedding_mismatch(&qwen, &[part("nomic-embed-text-v1.5", 768)]).unwrap();
        assert!(warning.contains("brok index --rebuild") && warning.contains("nomic-embed-text-v1.5"), "{warning}");
        assert!(embedding_mismatch(&nomic, &[part("nomic-embed-text-v1.5", 256)]).is_some(), "width counts too");
        let off = EmbeddingsConfig { enabled: false, ..qwen };
        assert_eq!(embedding_mismatch(&off, &[part("nomic-embed-text-v1.5", 768)]), None);
        let text_only = PartitionStatus { embedding: None, ..part("x", 1) };
        assert_eq!(embedding_mismatch(&nomic, &[text_only]), None);
    }

    #[test]
    fn the_pace_follows_the_machine_within_limits() {
        let second = Duration::from_secs(1);
        let mut pace = Pace::new(Duration::from_secs(60), 4096);
        assert_eq!(pace.chunks, MIN_JOB);
        pace.record(64, second, Duration::ZERO);
        assert_eq!(pace.chunks, 256, "grows gradually");
        pace.record(256, second * 4, Duration::ZERO);
        pace.record(1024, second * 16, Duration::ZERO);
        assert_eq!(pace.chunks, 64 * 60);
        pace.record(100, second * 1000, Duration::ZERO);
        assert_eq!(pace.chunks, MIN_JOB, "a slow machine still saves whole files");
        let mut paused = Pace::new(Duration::ZERO, 4096);
        paused.record(1000, second, Duration::ZERO);
        assert_eq!(paused.chunks, MIN_JOB);
        pace.record(64, second, second * 10);
        assert_eq!(pace.chunks, 256, "slow saves are spaced out");
    }
}
