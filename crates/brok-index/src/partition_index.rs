//! The on-disk state of one partition: chunk store, BM25 index and the file
//! manifest that makes indexing incremental.
//!
//! ```text
//! databases/cold/            (or databases/hot/<id>/)
//! ├── files.json   manifest: path → hash, size, mtime, chunk count
//! ├── bm25.bin     BM25 index (postcard)
//! └── ...          chunk store (LanceDB table or Arrow generations)
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use brok_core::config::StoreBackend;
use brok_core::{Partition, WorkspacePaths};
use serde::{Deserialize, Serialize};

use crate::bm25::Bm25Index;
use crate::qdrant::{Replica, SyncReport};
use crate::schema::Precision;
use crate::store::{ChunkStore, ann, resolve_backend};

pub(crate) const MANIFEST_FILE: &str = "files.json";
pub(crate) const BM25_FILE: &str = "bm25.bin";
const MANIFEST_VERSION: u32 = 1;
/// Manifest of a partition with `Float16` vectors. brok 0.10 and earlier do
/// not know it, so they rebuild the partition instead of finding no vectors.
const HALF_VECTORS_VERSION: u32 = 2;
/// Manifest of a partition whose rows may wait for their vectors (ADR 0018).
/// brok 0.11 and earlier rebuild it.
const PENDING_VECTORS_VERSION: u32 = 3;
/// Manifest of a partition whose built-in store is made of segments, written
/// by what changed (brokspace/brok#308). brok 0.17 and earlier rebuild it.
const SEGMENTS_VERSION: u32 = 4;

/// Embedding settings an index was built with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddingInfo {
    /// Model id.
    pub model: String,
    /// Vector dimensions.
    pub dims: usize,
}

/// What we know about an indexed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    /// SHA-256 of the content.
    pub hash: String,
    /// Size in bytes when indexed.
    pub size: u64,
    /// Modification time (ns since epoch) when indexed.
    pub modified: u64,
    /// Number of chunks produced.
    pub chunks: u32,
    /// The chunks are stored without vectors, which are still to be computed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Manifest {
    version: u32,
    backend: String,
    embedding: Option<EmbeddingInfo>,
    files: BTreeMap<String, FileRecord>,
}

impl Manifest {
    fn empty(backend: &str, embedding: Option<EmbeddingInfo>) -> Self {
        Self { version: MANIFEST_VERSION, backend: backend.to_owned(), embedding, files: BTreeMap::new() }
    }
}

/// One partition's index.
pub struct PartitionIndex {
    /// The partition.
    pub partition: Partition,
    dir: PathBuf,
    pub(crate) store: ChunkStore,
    pub(crate) bm25: Bm25Index,
    manifest: Manifest,
    ann: ann::Settings,
    /// The vector server holding a search copy of this partition's vectors (`index.store: qdrant`).
    replica: Option<Replica>,
}

impl PartitionIndex {
    /// Removes what is stored for the partition, without reading it.
    pub(crate) fn discard(paths: &WorkspacePaths, partition: &Partition, backend: StoreBackend) -> Result<()> {
        // A build that cannot write this store must not remove it.
        resolve_backend(backend)?;
        let dir = partition.database_dir(paths);
        brok_core::fsutil::not_out_of_project(&paths.root, &dir)?;
        wipe(&dir)
    }

    /// Opens the partition. In write mode, an index built with other
    /// settings (backend, embedding model or dimensions) is discarded so it
    /// can be rebuilt consistently.
    pub async fn open(
        paths: &WorkspacePaths,
        partition: Partition,
        backend: StoreBackend,
        embedding: Option<EmbeddingInfo>,
        writable: bool,
    ) -> Result<Self> {
        let dir = partition.database_dir(paths);
        if writable {
            // Writing an index also removes what it replaces.
            brok_core::fsutil::not_out_of_project(&paths.root, &dir)?;
        }
        let stored: Option<Manifest> =
            std::fs::read(dir.join(MANIFEST_FILE)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let requested = backend;
        let mut backend = backend_for(backend, stored.as_ref(), writable)?;
        let backend_name = match resolve_backend(backend)? {
            StoreBackend::Lancedb => "lancedb",
            _ => "arrow",
        };
        let expected = Manifest::empty(backend_name, embedding.clone());

        let manifest = match stored {
            Some(m)
                if matches!(
                    m.version,
                    MANIFEST_VERSION | HALF_VECTORS_VERSION | PENDING_VECTORS_VERSION | SEGMENTS_VERSION
                ) && m.backend == expected.backend
                    && m.embedding == expected.embedding =>
            {
                m
            }
            Some(_) if writable => {
                tracing::info!(partition = %partition.id, "index settings changed; rebuilding the partition");
                wipe(&dir)?;
                // A new index: with `auto`, the built-in store.
                let follows = matches!(requested, StoreBackend::Auto | StoreBackend::Qdrant);
                if follows {
                    backend = StoreBackend::Auto;
                }
                Manifest::empty(if follows { "arrow" } else { backend_name }, embedding.clone())
            }
            // Read-only: keep whatever is there and search what is compatible.
            Some(m) => m,
            None => expected,
        };

        let store = ChunkStore::open(&dir, backend, embedding.as_ref().map(|e| e.dims)).await?;
        let bm25 = Bm25Index::load(&dir.join(BM25_FILE));
        Ok(Self { partition, dir, store, bm25, manifest, ann: ann::Settings::default(), replica: None })
    }

    /// Sets when the store builds and uses approximate vector graphs (`index.ann`).
    #[must_use]
    pub fn with_ann(mut self, settings: ann::Settings) -> Self {
        self.ann = settings;
        self.store.set_ann(settings);
        self
    }

    /// Keeps a search copy of the vectors on the server of `connection`, when this
    /// partition has vectors in the built-in store. Nothing is sent until the next save.
    pub fn attach_replica(&mut self, state_dir: &Path, connection: &brok_core::vector_server::Connection) {
        if self.store.backend_name() == "arrow" && self.store.dims().is_some() {
            self.replica = Some(Replica::open(state_dir, &self.partition.id, connection));
        }
    }

    /// What the files recorded in the manifest say about the local state: the
    /// server is searched only when it holds exactly this.
    fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        if let Some(e) = &self.manifest.embedding {
            hasher.update(format!("{} {}\n", e.model, e.dims));
        }
        for (path, file) in &self.manifest.files {
            hasher.update(format!("{path}\0{}\0{}\0{}\n", file.hash, file.chunks, file.pending));
        }
        hex::encode(hasher.finalize())
    }

    /// Brings the server's copy of the vectors to the saved state. `None` when
    /// this partition has no replica. An error leaves searches local.
    pub async fn sync_replica(&mut self) -> Result<Option<SyncReport>> {
        let fingerprint = self.fingerprint();
        let (Some(replica), Some(dims), Some(ids)) =
            (self.replica.as_mut(), self.store.dims(), self.store.vector_ids())
        else {
            return Ok(None);
        };
        if ids.is_empty() {
            return Ok(None);
        }
        let store = &self.store;
        let report = replica.sync(&fingerprint, dims, &ids, &|wanted| store.vectors_of(wanted)).await?;
        Ok(Some(report))
    }

    /// What the server holds of this partition and whether it is the saved state.
    pub fn replica_state(&self) -> Option<(usize, bool)> {
        let replica = self.replica.as_ref()?;
        Some((replica.held(), replica.current(&self.fingerprint())))
    }

    /// Deletes this partition's points from the server and forgets them, so the
    /// next sync sends the vectors again.
    pub async fn reset_replica(&mut self) -> Result<()> {
        if let Some(replica) = self.replica.as_mut() {
            replica.reset_server().await?;
        }
        Ok(())
    }

    /// The server's copy of the vectors, if the partition has one.
    pub fn replica(&self) -> Option<&Replica> {
        self.replica.as_ref()
    }

    /// Nearest chunks to `query`, from the server when it holds this exact state
    /// and answers, otherwise from the local store.
    pub(crate) async fn vector_search(&self, query: &[f32], k: usize) -> Result<Vec<(String, f32)>> {
        if let Some(replica) = &self.replica
            && let Some(hits) = replica.search(&self.fingerprint(), query, k).await
        {
            return Ok(hits);
        }
        self.store.vector_search(query, k).await
    }

    /// Builds the vector graphs the store lacks (when it is big enough and
    /// `index.ann` allows), without any other change.
    pub async fn build_ann(&mut self) -> Result<()> {
        self.store.commit().await
    }

    /// What the approximate vector graphs of the store are doing.
    pub fn ann_status(&self) -> Option<ann::Status> {
        self.store.ann_status()
    }

    /// Percent of the exact top 10 that graph searches return (a sampled check).
    pub fn ann_recall(&self, queries: usize) -> Option<u8> {
        self.store.ann_recall(queries)
    }

    /// Embedding model and dimensions the stored vectors were made with.
    pub fn embedding(&self) -> Option<&EmbeddingInfo> {
        self.manifest.embedding.as_ref()
    }

    /// Recorded state of every indexed file.
    pub fn files(&self) -> &BTreeMap<String, FileRecord> {
        &self.manifest.files
    }

    pub(crate) fn record(&mut self, path: String, record: FileRecord) {
        self.manifest.files.insert(path, record);
    }

    pub(crate) fn forget(&mut self, path: &str) {
        self.manifest.files.remove(path);
    }

    /// Whether chunks can be stored first and get their vectors later.
    pub fn defers_vectors(&self) -> bool {
        self.store.dims().is_some() && self.store.format().optional
    }

    /// Chunks recorded in the manifest, and how many of them still wait for a
    /// vector.
    pub fn chunk_counts(&self) -> (usize, usize) {
        self.manifest.files.values().fold((0, 0), |(all, waiting), file| {
            let chunks = file.chunks as usize;
            (all + chunks, waiting + if file.pending { chunks } else { 0 })
        })
    }

    /// Whether searches use this partition's vectors: at least 95% of its
    /// chunks have one. Ranking a partly embedded partition by meaning would
    /// favour whatever was embedded first.
    pub fn searches_by_meaning(&self) -> bool {
        let (chunks, waiting) = self.chunk_counts();
        self.store.dims().is_some() && waiting.saturating_mul(20) <= chunks
    }

    /// Commits the store and persists BM25 and the manifest.
    pub async fn save(&mut self) -> Result<()> {
        self.store.commit().await?;
        let format = self.store.format();
        self.manifest.version = match self.store.dims() {
            _ if self.store.backend_name() == "arrow" => SEGMENTS_VERSION,
            Some(_) if format.optional => PENDING_VECTORS_VERSION,
            Some(_) if format.precision == Precision::Half => HALF_VECTORS_VERSION,
            _ => MANIFEST_VERSION,
        };
        self.bm25.save(&self.dir.join(BM25_FILE))?;
        let json = serde_json::to_vec_pretty(&self.manifest)?;
        brok_core::fsutil::write_atomic(&self.dir.join(MANIFEST_FILE), &json)?;
        // The local index is complete and saved; the server never blocks or fails a save.
        if let Err(e) = self.sync_replica().await {
            tracing::warn!(partition = %self.partition.id, "the vector server was not brought up to date: {e:#}");
        }
        Ok(())
    }

    /// Deletes everything and reopens an empty partition.
    pub async fn reset(&mut self, backend: StoreBackend) -> Result<()> {
        let embedding = self.manifest.embedding.clone();
        wipe(&self.dir)?;
        self.store = ChunkStore::open(&self.dir, backend, embedding.as_ref().map(|e| e.dims)).await?;
        self.store.set_ann(self.ann);
        self.bm25 = Bm25Index::default();
        self.manifest = Manifest::empty(self.store.backend_name(), embedding);
        Ok(())
    }
}

/// The files and terms of the partition kept in `dir`, without opening its
/// store. `None` when there is no index there.
pub(crate) fn indexed(dir: &Path) -> Option<(BTreeMap<String, FileRecord>, Bm25Index)> {
    let bytes = std::fs::read(dir.join(MANIFEST_FILE)).ok()?;
    let manifest: Manifest = serde_json::from_slice(&bytes).ok()?;
    Some((manifest.files, Bm25Index::load(&dir.join(BM25_FILE))))
}

/// What the files of a partition directory say about the index in it: what
/// `brok sync` compares before it moves an index between machines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPartition {
    /// Version of the partition manifest (`files.json`), which says how the store is laid out.
    pub version: u32,
    /// `arrow` or `lancedb`.
    pub backend: String,
    /// Embedding model and dimensions the vectors were made with.
    pub embedding: Option<EmbeddingInfo>,
}

/// Whether this build reads a partition manifest of `version`.
pub fn supports_format(version: u32) -> bool {
    matches!(version, MANIFEST_VERSION | HALF_VECTORS_VERSION | PENDING_VECTORS_VERSION | SEGMENTS_VERSION)
}

/// Whether this build can read and write LanceDB indexes.
pub const fn lancedb_supported() -> bool {
    cfg!(feature = "lancedb")
}

/// Reads `files.json` of the partition kept in `dir`, and says why an index
/// this build cannot use is refused: a manifest version it does not know (made
/// by a newer brok), or a LanceDB index in a build without LanceDB.
pub fn stored_partition(dir: &Path) -> Result<StoredPartition> {
    let path = dir.join(MANIFEST_FILE);
    let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    let manifest: Manifest = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} is not a valid partition manifest", path.display()))?;
    if !supports_format(manifest.version) {
        anyhow::bail!(
            "index format version {} is not one this brok reads (it reads {MANIFEST_VERSION} to {SEGMENTS_VERSION}); \
             it was made by a newer brok: update brok",
            manifest.version
        );
    }
    if !matches!(manifest.backend.as_str(), "arrow" | "lancedb") {
        anyhow::bail!("unknown index store `{}`", manifest.backend);
    }
    if manifest.backend == "lancedb" && !cfg!(feature = "lancedb") {
        anyhow::bail!(
            "this index was made with LanceDB, which this brok was built without \
             (`cargo install brok-cli --features lancedb`, or rebuild the index with the built-in store)"
        );
    }
    Ok(StoredPartition { version: manifest.version, backend: manifest.backend, embedding: manifest.embedding })
}

/// The workspace relative paths of the files indexed in the partition kept in `dir`, read from its manifest only
/// (read only: nothing is opened for writing). An error when there is no index there or this brok cannot read it.
pub fn indexed_files(dir: &Path) -> Result<Vec<String>> {
    stored_partition(dir)?;
    let path = dir.join(MANIFEST_FILE);
    let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    let manifest: Manifest = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} is not a valid partition manifest", path.display()))?;
    Ok(manifest.files.into_keys().collect())
}

/// Checks that the store of the partition in `dir` is complete: for the
/// built-in store, that the live generation and every segment it names exist
/// (an approximate index graph that is missing does not count: search is exact without it).
pub fn check_partition(dir: &Path) -> Result<()> {
    let stored = stored_partition(dir)?;
    if stored.backend == "arrow"
        && let Some(files) = crate::store::arrow::live_files(dir)
    {
        // A graph file (`.ann`) is optional: search is exact without it (ADR 0029).
        let mut missing: Vec<&String> =
            files.iter().filter(|file| !file.ends_with(".ann") && !dir.join(file).is_file()).collect();
        missing.sort();
        if let Some(file) = missing.first() {
            anyhow::bail!("{} is missing {file} of its live generation", dir.display());
        }
    }
    Ok(())
}

/// The store of a partition: what the settings ask for, and with `auto` what
/// the index was made with, so an index made with LanceDB keeps working
/// (ADR 0021). A build without LanceDB does not touch such an index when it
/// would write to it; `brok index --rebuild` converts it.
fn backend_for(requested: StoreBackend, stored: Option<&Manifest>, writable: bool) -> Result<StoreBackend> {
    // `qdrant` follows the built-in store, so it keeps an index made with LanceDB too (it is not replicated).
    if !matches!(requested, StoreBackend::Auto | StoreBackend::Qdrant) || stored.is_none_or(|m| m.backend != "lancedb")
    {
        return Ok(requested);
    }
    if cfg!(feature = "lancedb") {
        return Ok(StoreBackend::Lancedb);
    }
    if writable {
        anyhow::bail!(
            "this index was made with LanceDB, which this brok was built without: nothing was changed. \
             Run `brok index --rebuild` to convert it to the built-in store (embeds everything again), \
             or use a build with LanceDB (`cargo install brok-cli --features lancedb`)"
        );
    }
    Ok(requested)
}

/// Whether any partition under `databases` was made with LanceDB and this
/// build has no LanceDB: it cannot be searched or updated until it is
/// rebuilt (ADR 0021). Opened read only it looks like an empty index, so
/// whoever shows or searches an index asks here.
pub fn needs_conversion(databases: &Path) -> bool {
    if cfg!(feature = "lancedb") {
        return false;
    }
    let mut dirs = vec![databases.join("cold")];
    if let Ok(entries) = std::fs::read_dir(databases.join("hot")) {
        dirs.extend(entries.filter_map(std::result::Result::ok).map(|e| e.path()));
    }
    dirs.iter().any(|dir| {
        std::fs::read(dir.join(MANIFEST_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Manifest>(&bytes).ok())
            .is_some_and(|manifest| manifest.backend == "lancedb")
    })
}

fn wipe(dir: &Path) -> Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir).with_context(|| format!("removing {}", dir.display()))?;
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use brok_core::{PartitionMap, Workspace};

    use super::*;
    use crate::schema::VectorFormat;
    use crate::schema::tests::sample;

    #[tokio::test]
    async fn an_index_with_single_precision_is_kept_until_rebuilt() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".brokspace")).unwrap();
        std::fs::write(dir.path().join(".brokspace/brok.yml"), "version: 1\n").unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();
        let partition = PartitionMap::discover(dir.path(), false).root().clone();
        let embedding = Some(EmbeddingInfo { model: "test".into(), dims: 2 });
        let open =
            || PartitionIndex::open(workspace.paths(), partition.clone(), StoreBackend::Arrow, embedding.clone(), true);
        let version = || -> u32 {
            let bytes = std::fs::read(partition.database_dir(workspace.paths()).join(MANIFEST_FILE)).unwrap();
            serde_json::from_slice::<Manifest>(&bytes).unwrap().version
        };

        // What brok 0.10 wrote: version 1 and required `Float32` vectors.
        let mut old = open().await.unwrap();
        // Irrefutable in builds without LanceDB.
        #[allow(irrefutable_let_patterns)]
        let ChunkStore::Arrow(store) = &mut old.store else { unreachable!("the arrow backend") };
        store.set_format(VectorFormat { precision: Precision::Single, optional: false });
        old.store.append(&[sample("a1", "a.rs")], Some(&[vec![1.0, 0.0]])).await.unwrap();
        old.record("a.rs".into(), FileRecord { hash: "h".into(), size: 1, modified: 1, chunks: 1, pending: false });
        old.save().await.unwrap();
        assert_eq!(version(), 4, "the built-in store is made of segments from 0.18");

        let mut kept = open().await.unwrap();
        assert_eq!((kept.files().len(), kept.store.format().precision), (1, Precision::Single), "not rebuilt");
        assert!(!kept.defers_vectors(), "its table requires them");
        kept.save().await.unwrap();
        assert_eq!(version(), 4);

        kept.reset(StoreBackend::Arrow).await.unwrap();
        kept.store.append(&[sample("a1", "a.rs")], Some(&[vec![1.0, 0.0]])).await.unwrap();
        kept.record("a.rs".into(), FileRecord { hash: "h".into(), size: 1, modified: 1, chunks: 1, pending: false });
        kept.save().await.unwrap();
        assert_eq!(version(), 4);
        let reopened = open().await.unwrap();
        assert_eq!((reopened.files().len(), reopened.store.format()), (1, VectorFormat::default()));
    }

    fn workspace_with_partition() -> (tempfile::TempDir, Workspace, Partition) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".brokspace")).unwrap();
        std::fs::write(dir.path().join(".brokspace/brok.yml"), "version: 1\n").unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();
        let partition = PartitionMap::discover(dir.path(), false).root().clone();
        (dir, workspace, partition)
    }

    #[tokio::test]
    async fn the_graph_settings_stay_with_the_partition_after_a_rebuild() {
        let (_dir, workspace, partition) = workspace_with_partition();
        let off = ann::Settings { enabled: false, ..ann::Settings::default() };
        let mut index = PartitionIndex::open(workspace.paths(), partition, StoreBackend::Auto, None, true)
            .await
            .unwrap()
            .with_ann(off);
        assert!(index.ann_status().is_some_and(|status| !status.enabled));
        index.reset(StoreBackend::Auto).await.unwrap();
        assert!(index.ann_status().is_some_and(|status| !status.enabled && !status.active));
        index.build_ann().await.unwrap();
    }

    #[tokio::test]
    async fn a_stored_partition_says_what_it_is_and_whether_it_is_complete() {
        let (_dir, workspace, partition) = workspace_with_partition();
        let embedding = Some(EmbeddingInfo { model: "test".into(), dims: 2 });
        let mut index =
            PartitionIndex::open(workspace.paths(), partition.clone(), StoreBackend::Arrow, embedding.clone(), true)
                .await
                .unwrap();
        index.store.append(&[sample("a1", "a.rs")], Some(&[vec![1.0, 0.0]])).await.unwrap();
        index.record("a.rs".into(), FileRecord { hash: "h".into(), size: 1, modified: 1, chunks: 1, pending: false });
        index.save().await.unwrap();
        drop(index);
        let dir = partition.database_dir(workspace.paths());

        let stored = stored_partition(&dir).unwrap();
        assert_eq!((stored.version, stored.backend.as_str(), stored.embedding), (4, "arrow", embedding));
        check_partition(&dir).unwrap();

        // A segment of the live generation that is not there.
        let segment = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|path| path.file_name().unwrap().to_string_lossy().starts_with("seg-"))
            .unwrap();
        let kept = std::fs::read(&segment).unwrap();
        std::fs::remove_file(&segment).unwrap();
        assert!(format!("{:#}", check_partition(&dir).unwrap_err()).contains("seg-"));
        std::fs::write(&segment, kept).unwrap();

        // A format from the future, and a manifest that is not one.
        let manifest = std::fs::read_to_string(dir.join(MANIFEST_FILE)).unwrap();
        std::fs::write(dir.join(MANIFEST_FILE), manifest.replace("\"version\": 4", "\"version\": 99")).unwrap();
        assert!(format!("{:#}", stored_partition(&dir).unwrap_err()).contains("newer brok"));
        std::fs::write(dir.join(MANIFEST_FILE), "nope").unwrap();
        assert!(stored_partition(&dir).is_err());
    }

    #[tokio::test]
    async fn auto_makes_a_new_index_with_the_built_in_store() {
        let (_dir, workspace, partition) = workspace_with_partition();
        let index = PartitionIndex::open(workspace.paths(), partition, StoreBackend::Auto, None, true).await.unwrap();
        assert_eq!(index.store.backend_name(), "arrow");
    }

    #[tokio::test]
    async fn auto_keeps_the_built_in_index_of_the_previous_release() {
        let (_dir, workspace, partition) = workspace_with_partition();
        let embedding = Some(EmbeddingInfo { model: "test".into(), dims: 2 });
        // What brok 0.17 wrote: version 3, one `chunks-N.arrow`, no segment manifest.
        let mut old =
            PartitionIndex::open(workspace.paths(), partition.clone(), StoreBackend::Arrow, embedding.clone(), true)
                .await
                .unwrap();
        old.store.append(&[sample("a1", "a.rs")], Some(&[vec![1.0, 0.0]])).await.unwrap();
        old.record("a.rs".into(), FileRecord { hash: "h".into(), size: 1, modified: 1, chunks: 1, pending: false });
        old.save().await.unwrap();
        let dir = partition.database_dir(workspace.paths());
        let generation = std::fs::read_to_string(dir.join("CURRENT")).unwrap();
        let generation = generation.trim().parse::<u64>().unwrap();
        let segment = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .find(|name| name.starts_with("seg-"))
            .unwrap();
        std::fs::rename(dir.join(segment), dir.join(format!("chunks-{generation:08}.arrow"))).unwrap();
        std::fs::remove_file(dir.join(format!("manifest-{generation:08}.json"))).unwrap();
        let manifest =
            std::fs::read_to_string(dir.join(MANIFEST_FILE)).unwrap().replace("\"version\": 4", "\"version\": 3");
        std::fs::write(dir.join(MANIFEST_FILE), manifest).unwrap();
        drop(old);

        let kept =
            PartitionIndex::open(workspace.paths(), partition, StoreBackend::Auto, embedding, true).await.unwrap();
        assert_eq!((kept.files().len(), kept.store.count().await.unwrap()), (1, 1), "not rebuilt");
    }

    /// What brok 0.17 and earlier wrote with LanceDB: only the manifest matters here.
    fn lancedb_manifest(workspace: &Workspace, partition: &Partition) -> PathBuf {
        let dir = partition.database_dir(workspace.paths());
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = Manifest::empty("lancedb", None);
        std::fs::write(dir.join(MANIFEST_FILE), serde_json::to_vec(&manifest).unwrap()).unwrap();
        dir
    }

    #[cfg(not(feature = "lancedb"))]
    #[tokio::test]
    async fn a_build_without_lancedb_leaves_a_lancedb_index_alone() {
        let (_dir, workspace, partition) = workspace_with_partition();
        let dir = lancedb_manifest(&workspace, &partition);
        std::fs::create_dir_all(dir.join("chunks.lance")).unwrap();
        std::fs::write(dir.join("chunks.lance/data"), b"rows").unwrap();

        let written = PartitionIndex::open(workspace.paths(), partition.clone(), StoreBackend::Auto, None, true).await;
        let message = format!("{:#}", written.err().expect("refused"));
        assert!(message.contains("brok index --rebuild"), "{message}");
        assert!(dir.join("chunks.lance/data").exists(), "nothing deleted");

        assert!(needs_conversion(&workspace.paths().databases));

        // Opening it to read works (it has nothing to give), and changes nothing.
        PartitionIndex::open(workspace.paths(), partition, StoreBackend::Auto, None, false).await.unwrap();
        assert!(dir.join("chunks.lance/data").exists());
    }

    #[cfg(feature = "lancedb")]
    #[tokio::test]
    async fn auto_keeps_a_lancedb_index_and_rebuild_converts_it() {
        let (_dir, workspace, partition) = workspace_with_partition();
        lancedb_manifest(&workspace, &partition);
        let mut index =
            PartitionIndex::open(workspace.paths(), partition, StoreBackend::Auto, None, true).await.unwrap();
        assert_eq!(index.store.backend_name(), "lancedb");
        index.reset(StoreBackend::Auto).await.unwrap();
        assert_eq!(index.store.backend_name(), "arrow");
    }

    #[tokio::test]
    async fn saving_sends_the_vectors_and_searches_use_the_server_until_it_fails() {
        use crate::qdrant::tests::serve;
        let (url, fake) = serve(None).await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".brokspace")).unwrap();
        std::fs::write(dir.path().join(".brokspace/brok.yml"), "version: 1\n").unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();
        let partition = PartitionMap::discover(dir.path(), false).root().clone();
        let embedding = Some(EmbeddingInfo { model: "test".into(), dims: 2 });
        let connection = brok_core::vector_server::Connection {
            url,
            api_key_env: None,
            collection: "brok_test".into(),
            point_key: "k".repeat(64),
            workspace_id: None,
        };
        let state = dir.path().join("replica");

        let mut index =
            PartitionIndex::open(workspace.paths(), partition.clone(), StoreBackend::Qdrant, embedding.clone(), true)
                .await
                .unwrap();
        index.attach_replica(&state, &connection);
        index
            .store
            .append(&[sample("a1", "a.rs"), sample("b1", "b.rs")], Some(&[vec![1.0, 0.0], vec![0.0, 1.0]]))
            .await
            .unwrap();
        index.record("a.rs".into(), FileRecord { hash: "h".into(), size: 1, modified: 1, chunks: 1, pending: false });
        index.record("b.rs".into(), FileRecord { hash: "h2".into(), size: 1, modified: 1, chunks: 1, pending: false });
        index.save().await.unwrap();

        assert_eq!(index.store.backend_name(), "arrow", "the local index stays complete");
        assert_eq!(fake.lock().unwrap().collections["brok_test"].points.len(), 2);
        assert_eq!(index.replica_state(), Some((2, true)));
        let asked = fake.lock().unwrap().seen.len();
        let hits = index.vector_search(&[0.0, 1.0], 1).await.unwrap();
        assert_eq!(hits[0].0, "b1");
        assert!(fake.lock().unwrap().seen.len() > asked, "the server answered");

        // The server fails: the local store answers, with the same result.
        fake.lock().unwrap().fail_with = Some(500);
        let hits = index.vector_search(&[0.0, 1.0], 1).await.unwrap();
        assert_eq!(hits[0].0, "b1");
        assert!(index.replica().unwrap().notice().unwrap().contains("searching locally"));

        // A file removed locally is removed from the server at the next save.
        fake.lock().unwrap().fail_with = None;
        index.store.delete_paths(&["b.rs".to_owned()]).await.unwrap();
        index.forget("b.rs");
        index.save().await.unwrap();
        assert_eq!(fake.lock().unwrap().collections["brok_test"].points.len(), 1);

        // Without the replica nothing is sent: the same index, opened as `arrow`.
        let before = fake.lock().unwrap().seen.len();
        let mut plain =
            PartitionIndex::open(workspace.paths(), partition, StoreBackend::Arrow, embedding, true).await.unwrap();
        plain.save().await.unwrap();
        plain.vector_search(&[1.0, 0.0], 1).await.unwrap();
        assert_eq!(fake.lock().unwrap().seen.len(), before);
    }
}
