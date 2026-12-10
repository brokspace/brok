//! The sync engine against real indexes in temporary workspaces and an
//! in-memory object store, with faults injected between the two.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use brok_core::Workspace;
use brok_core::init::{InitOptions, init_workspace};
use brok_index::{Access, EmbedKind, Embedder, Index, SearchQuery};
use brok_sync::manifest::{Embedding, Manifest};
use brok_sync::{Engine, Expected, Layout, PullOptions, PushOptions, Relation, Remote, SyncError, classify, kind_of};
use bytes::Bytes;
use futures::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, ObjectStoreExt,
    PutMultipartOptions, PutOptions, PutPayload, PutResult,
};

const WORKSPACE: &str = "team-index";

struct HashEmbedder;

impl Embedder for HashEmbedder {
    fn dims(&self) -> usize {
        16
    }
    fn model_id(&self) -> &str {
        "test-hash"
    }
    fn embed(&self, texts: &[String], _kind: EmbedKind) -> Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|text| {
                let mut v = vec![0f32; 16];
                for word in text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
                    let h =
                        word.to_lowercase().bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
                    v[(h % 16) as usize] += 1.0;
                }
                let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
                v.iter_mut().for_each(|x| *x /= norm);
                v
            })
            .collect())
    }
}

/// An object store that fails on demand. Everything else goes to the memory store behind it.
#[derive(Default)]
struct Faults {
    /// Fail every object upload after this many succeeded.
    fail_uploads_after: Mutex<Option<usize>>,
    /// Fail every object download after this many succeeded.
    fail_downloads_after: Mutex<Option<usize>>,
    uploads: AtomicUsize,
    downloads: AtomicUsize,
    /// Runs once, just before the first conditional update of the manifest.
    before_manifest_update: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Keys whose content is replaced on download (corruption).
    corrupt: Mutex<Vec<String>>,
}

struct Flaky {
    inner: Arc<InMemory>,
    faults: Arc<Faults>,
}

impl std::fmt::Debug for Flaky {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Flaky")
    }
}

impl std::fmt::Display for Flaky {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Flaky({})", self.inner)
    }
}

fn injected() -> object_store::Error {
    object_store::Error::Generic { store: "flaky", source: "injected failure".into() }
}

#[async_trait]
impl ObjectStore for Flaky {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> object_store::Result<PutResult> {
        let key = location.to_string();
        if key.contains("/objects/") {
            let limit = *self.faults.fail_uploads_after.lock().unwrap();
            if limit.is_some_and(|limit| self.faults.uploads.load(Ordering::SeqCst) >= limit) {
                return Err(injected());
            }
            self.faults.uploads.fetch_add(1, Ordering::SeqCst);
        }
        if key.ends_with("/manifest.json") && matches!(opts.mode, object_store::PutMode::Update(_)) {
            let hook = self.faults.before_manifest_update.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        self.inner.put_opts(location, payload, opts).await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(location, opts).await
    }

    async fn get_opts(&self, location: &Path, options: GetOptions) -> object_store::Result<GetResult> {
        let key = location.to_string();
        if key.contains("/objects/") {
            let limit = *self.faults.fail_downloads_after.lock().unwrap();
            if limit.is_some_and(|limit| self.faults.downloads.load(Ordering::SeqCst) >= limit) {
                return Err(injected());
            }
            self.faults.downloads.fetch_add(1, Ordering::SeqCst);
            if self.faults.corrupt.lock().unwrap().iter().any(|k| key.ends_with(k.as_str())) {
                let result = self.inner.get_opts(location, options).await?;
                let meta = result.meta.clone();
                let mut bytes = result.bytes().await?.to_vec();
                if let Some(first) = bytes.first_mut() {
                    *first ^= 0xff;
                }
                return Ok(GetResult {
                    payload: object_store::GetResultPayload::Stream(Box::pin(futures::stream::once(async move {
                        Ok(Bytes::from(bytes))
                    }))),
                    range: 0..meta.size,
                    meta,
                    attributes: Default::default(),
                    extensions: Default::default(),
                });
            }
        }
        self.inner.get_opts(location, options).await
    }

    async fn get_ranges(&self, location: &Path, ranges: &[Range<u64>]) -> object_store::Result<Vec<Bytes>> {
        self.inner.get_ranges(location, ranges).await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, object_store::Result<Path>>,
    ) -> BoxStream<'static, object_store::Result<Path>> {
        self.inner.delete_stream(locations)
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}

/// The bucket, with its fault switches.
struct Bucket {
    memory: Arc<InMemory>,
    faults: Arc<Faults>,
}

impl Bucket {
    fn new() -> Self {
        Self { memory: Arc::new(InMemory::new()), faults: Arc::new(Faults::default()) }
    }

    fn remote(&self, workspace: &str) -> Remote {
        let store = Flaky { inner: self.memory.clone(), faults: self.faults.clone() };
        Remote::new(Arc::new(store), workspace, "memory://test/brokspace").unwrap()
    }

    async fn keys(&self) -> Vec<String> {
        use futures::StreamExt;
        let mut keys: Vec<String> =
            self.memory.list(None).map(|meta| meta.unwrap().location.to_string()).collect::<Vec<_>>().await;
        keys.sort();
        keys
    }

    async fn read(&self, key: &str) -> Bytes {
        self.memory.get(&Path::from(key)).await.unwrap().bytes().await.unwrap()
    }

    async fn write(&self, key: &str, bytes: Vec<u8>) {
        self.memory.put(&Path::from(key), PutPayload::from(bytes)).await.unwrap();
    }
}

/// One machine: a workspace with its own index.
struct Site {
    dir: tempfile::TempDir,
    ws: Workspace,
}

impl Site {
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ws = init_workspace(dir.path(), InitOptions::default()).unwrap().workspace;
        let site = Self { dir, ws };
        for (path, content) in files {
            site.write(path, content);
        }
        site
    }

    fn write(&self, path: &str, content: &str) {
        let full = self.ws.root().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, content).unwrap();
    }

    async fn index(&self) {
        let mut index = Index::open(&self.ws, Some(Arc::new(HashEmbedder)), Access::ReadWrite).await.unwrap();
        index.index_all(false, &|_| {}).await.unwrap();
    }

    fn layout(&self) -> Layout {
        let paths = self.ws.paths();
        Layout { databases: paths.databases.clone(), work: paths.cache.join("sync") }
    }

    fn engine(&self, remote: Remote) -> Engine {
        let expected = Expected {
            embedding: Some(Embedding { model: "test-hash".into(), dims: 16 }),
            store: brok_core::config::StoreBackend::Auto,
        };
        Engine::new(remote, self.layout(), expected, BTreeMap::new()).with_concurrency(2)
    }

    /// Every file of the live index with its content.
    fn snapshot(&self) -> BTreeMap<String, Vec<u8>> {
        let root = self.layout().databases;
        let mut files = BTreeMap::new();
        fn walk(base: &std::path::Path, dir: &std::path::Path, out: &mut BTreeMap<String, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(base, &path, out);
                } else if path.file_name().is_some_and(|n| n != ".lock") {
                    let name = path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                    out.insert(name, std::fs::read(&path).unwrap());
                }
            }
        }
        walk(&root, &root, &mut files);
        files
    }

    async fn first_hit(&self, text: &str) -> String {
        let index = Index::open(&self.ws, None, Access::ReadOnly).await.unwrap();
        let results = index.search(&SearchQuery { text: text.into(), limit: 3, focus: None }).await.unwrap();
        results.hits[0].path.clone()
    }
}

const SOURCES: [(&str, &str); 3] = [
    (
        "src/config.rs",
        "/// Loads the configuration file.\npub fn load_config(path: &str) -> String {\n    std::fs::read_to_string(path).unwrap()\n}\n",
    ),
    ("src/render.py", "def render_page(page):\n    return f'<h1>{page}</h1>'\n"),
    ("README.md", "# Demo\n\nHow to configure the server.\n"),
];

fn kind(error: &anyhow::Error) -> &'static str {
    kind_of(error)
}

#[tokio::test]
async fn an_index_pushed_from_one_machine_is_searchable_on_another() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    let pushed = a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();
    assert_eq!((pushed.outcome, pushed.generation, pushed.parent), ("published", Some(1), None));
    assert!(pushed.transfer.objects_transferred > 0 && pushed.transfer.objects_reused == 0);

    // The layout in the bucket is the documented one.
    let keys = bucket.keys().await;
    assert!(keys.contains(&format!("workspaces/{WORKSPACE}/manifest.json")), "{keys:?}");
    assert!(keys.contains(&format!("workspaces/{WORKSPACE}/snapshots/0000000001.json")), "{keys:?}");
    assert!(keys.contains(&format!("workspaces/{WORKSPACE}/history/0000000001.json")), "{keys:?}");
    assert!(keys.iter().any(|k| k.contains("/objects/sha256/")), "{keys:?}");
    assert!(!keys.iter().any(|k| k.ends_with(".lock") || k.contains("credential")), "{keys:?}");

    let b = Site::new(&[]);
    let pulled = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap();
    assert_eq!((pulled.outcome, pulled.generation), ("activated", 1));
    assert!(pulled.backup.is_none(), "there was nothing to replace");
    assert_eq!(a.snapshot(), b.snapshot(), "byte for byte the same index");
    assert_eq!(b.first_hit("load config").await, "src/config.rs");

    // Nothing is left behind in the sync folder but the record.
    let work: Vec<String> = std::fs::read_dir(b.layout().work)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(work, ["state.json"], "no staging, journal or previous index");

    let again = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap();
    assert_eq!(again.outcome, "up-to-date");
    let status = b.engine(bucket.remote(WORKSPACE)).status().await.unwrap();
    assert_eq!(
        (status.relation, status.remote_generation, status.last_synced_generation),
        (Relation::InSync, Some(1), Some(1))
    );
}

#[tokio::test]
async fn only_what_changed_moves() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    // Enough files that changing one leaves the built-in store's first segment as it is
    // (it rewrites a segment once a quarter of its rows are gone).
    for n in 0..40 {
        a.write(&format!("src/generated_{n}.rs"), &format!("pub fn generated_{n}() -> u32 {{ {n} }}\n"));
    }
    a.index().await;
    a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();
    let b = Site::new(&[]);
    b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap();

    a.write("src/render.py", "def render_table(rows):\n    return rows\n");
    a.index().await;
    let second = a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();
    assert_eq!((second.generation, second.parent), (Some(2), Some(1)));
    assert!(second.transfer.objects_reused > 0, "the unchanged segments stay where they are: {:?}", second.transfer);
    assert!(second.transfer.bytes_transferred < second.transfer.bytes, "{:?}", second.transfer);

    let pulled = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap();
    assert_eq!(pulled.generation, 2);
    assert!(pulled.transfer.objects_reused > 0, "{:?}", pulled.transfer);
    assert!(pulled.backup.is_none(), "the replaced index equals generation 1: nothing to back up");
    assert_eq!(a.snapshot(), b.snapshot());
    assert_eq!(b.first_hit("render table").await, "src/render.py");
}

#[tokio::test]
async fn dry_runs_change_nothing_anywhere() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    let planned = a.engine(bucket.remote(WORKSPACE)).push(PushOptions { dry_run: true, force: false }).await.unwrap();
    assert_eq!((planned.outcome, planned.generation), ("dry-run", Some(1)));
    assert!(planned.transfer.objects_transferred > 0);
    assert!(bucket.keys().await.is_empty(), "nothing uploaded");
    assert!(!a.layout().work.join("export").exists());

    a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();
    let b = Site::new(&[]);
    let before = b.snapshot();
    let planned =
        b.engine(bucket.remote(WORKSPACE)).pull(PullOptions { dry_run: true, ..PullOptions::default() }).await.unwrap();
    assert_eq!(planned.outcome, "dry-run");
    assert_eq!(b.snapshot(), before);
    assert!(!b.layout().work.join("staging").exists());
}

#[tokio::test]
async fn an_interrupted_push_publishes_nothing_and_the_next_one_finishes_the_job() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    *bucket.faults.fail_uploads_after.lock().unwrap() = Some(2);
    let error = a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "remote", "{error:#}");
    let keys = bucket.keys().await;
    assert!(!keys.iter().any(|k| k.ends_with("manifest.json") || k.contains("/snapshots/")), "no head: {keys:?}");
    assert!(!a.layout().work.join("export").exists(), "the export is removed");
    assert!(!a.layout().work.join("state.json").exists(), "nothing recorded");

    *bucket.faults.fail_uploads_after.lock().unwrap() = None;
    let done = a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();
    assert_eq!(done.generation, Some(1));
    assert!(
        done.transfer.objects_reused >= 2,
        "what was sent before the failure is not sent again: {:?}",
        done.transfer
    );

    // Every object the head names exists.
    let manifest = Manifest::parse(&bucket.read(&format!("workspaces/{WORKSPACE}/manifest.json")).await).unwrap();
    let keys = bucket.keys().await;
    for hash in manifest.objects().keys() {
        assert!(keys.iter().any(|k| k.ends_with(hash)), "{hash} missing");
    }
}

#[tokio::test]
async fn an_interrupted_pull_leaves_the_local_index_alone_and_resumes() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();

    // B already has an older index of its own, synchronized.
    let b = Site::new(&[]);
    b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap();
    a.write("src/render.py", "def render_table(rows):\n    return rows\n");
    a.write("src/new.rs", "pub fn brand_new_function() {}\n");
    a.index().await;
    a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();

    let before = b.snapshot();
    bucket.faults.downloads.store(0, Ordering::SeqCst);
    *bucket.faults.fail_downloads_after.lock().unwrap() = Some(1);
    let error = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "remote", "{error:#}");
    assert_eq!(b.snapshot(), before, "the usable index is untouched");
    assert_eq!(b.first_hit("load config").await, "src/config.rs", "and still searchable");

    *bucket.faults.fail_downloads_after.lock().unwrap() = None;
    bucket.faults.downloads.store(0, Ordering::SeqCst);
    let done = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap();
    assert_eq!(done.generation, 2);
    assert_eq!(a.snapshot(), b.snapshot());
    assert_eq!(b.first_hit("brand new function").await, "src/new.rs");
}

#[tokio::test]
async fn damaged_objects_are_never_activated() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();
    let manifest = Manifest::parse(&bucket.read(&format!("workspaces/{WORKSPACE}/manifest.json")).await).unwrap();
    let victim = manifest.partitions[0].files.iter().find(|f| f.path.starts_with("seg-")).unwrap().clone();

    // Same size, different content.
    bucket.faults.corrupt.lock().unwrap().push(victim.sha256.clone());
    let b = Site::new(&[]);
    let error = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "integrity", "{error:#}");
    assert!(error.to_string().contains("checksum"), "{error:#}");
    assert!(b.snapshot().is_empty(), "nothing was activated");
    bucket.faults.corrupt.lock().unwrap().clear();

    // A truncated object.
    let key = format!("workspaces/{WORKSPACE}/objects/sha256/{}", victim.sha256);
    let mut bytes = bucket.read(&key).await.to_vec();
    bytes.truncate(bytes.len() - 1);
    bucket.write(&key, bytes).await;
    let error = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "integrity", "{error:#}");
    assert!(b.snapshot().is_empty());

    // A missing one.
    bucket.memory.delete(&Path::from(key)).await.unwrap();
    let error = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "integrity", "{error:#}");
    assert!(error.to_string().contains("not in"), "{error:#}");
}

#[tokio::test]
async fn a_concurrent_writer_is_detected_and_nothing_is_overwritten() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();
    let b = Site::new(&[]);
    b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap();

    // Both change; B publishes between A's read of the head and A's publication.
    b.write("src/other.rs", "pub fn from_machine_b() {}\n");
    b.index().await;
    a.write("src/render.py", "def render_table(rows):\n    return rows\n");
    a.index().await;
    let other = b.engine(bucket.remote(WORKSPACE));
    *bucket.faults.before_manifest_update.lock().unwrap() = Some(Box::new(move || {
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                runtime.block_on(async { other.push(PushOptions::default()).await.unwrap() });
            });
        });
    }));
    let error = a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "concurrent-update", "{error:#}");

    let head = Manifest::parse(&bucket.read(&format!("workspaces/{WORKSPACE}/manifest.json")).await).unwrap();
    // A had already written snapshot 2 when B published: B numbered past it, and the head is B's.
    assert_eq!((head.generation, head.parent), (3, Some(1)), "B's snapshot is the head");
    let orphan =
        Manifest::parse(&bucket.read(&format!("workspaces/{WORKSPACE}/snapshots/0000000002.json")).await).unwrap();
    assert_ne!(orphan.digest(), head.digest(), "A's unreferenced snapshot did not become the head");
    let status = a.engine(bucket.remote(WORKSPACE)).status().await.unwrap();
    assert_eq!(status.relation, Relation::Diverged);
}

#[tokio::test]
async fn conflicts_are_reported_not_merged() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();
    let b = Site::new(&[]);
    b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap();

    // The remote moves on; B has not pulled: pushing is refused, pulling is fine.
    a.write("README.md", "# Demo\n\nChanged by A.\n");
    a.index().await;
    a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();
    b.write("src/b_only.rs", "pub fn b_only() {}\n");
    b.index().await;

    // Both changed: neither direction goes ahead.
    let diverged = b.engine(bucket.remote(WORKSPACE));
    assert_eq!(diverged.status().await.unwrap().relation, Relation::Diverged);
    let error = diverged.push(PushOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "conflict", "{error:#}");
    let local_before = b.snapshot();
    let error = diverged.pull(PullOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "conflict", "{error:#}");
    assert!(error.to_string().contains("--force"), "{error:#}");
    assert_eq!(b.snapshot(), local_before, "a refused pull changes nothing");
    let head = Manifest::parse(&bucket.read(&format!("workspaces/{WORKSPACE}/manifest.json")).await).unwrap();
    assert_eq!(head.generation, 2, "a refused push changes nothing");

    // The person decides: take the remote. B's own index is kept.
    let forced = diverged.pull(PullOptions { force: true, ..PullOptions::default() }).await.unwrap();
    assert_eq!(forced.generation, 2);
    let backup = forced.backup.expect("the local changes exist nowhere else");
    assert!(backup.join("cold/files.json").is_file(), "{}", backup.display());
    assert_eq!(a.snapshot(), b.snapshot());
}

#[tokio::test]
async fn a_newer_local_index_is_never_silently_overwritten() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();
    a.write("src/more.rs", "pub fn more_content() {}\n");
    a.index().await;
    let before = a.snapshot();
    let error = a.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "conflict", "{error:#}");
    assert!(error.to_string().contains("brok sync push"), "{error:#}");
    assert_eq!(a.snapshot(), before);

    // A machine that never synced, with an index of its own, is not overwritten either.
    let c = Site::new(&SOURCES);
    c.index().await;
    let status = c.engine(bucket.remote(WORKSPACE)).status().await.unwrap();
    assert_eq!(status.relation, Relation::Unrelated);
    let error = c.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "conflict", "{error:#}");
    let error = c.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "conflict", "{error:#}");
}

#[tokio::test]
async fn an_incompatible_snapshot_is_refused_before_anything_local_is_touched() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();

    let b = Site::new(&[]);
    // Another embedding model or size.
    for (model, dims) in [("other-model", 16), ("test-hash", 8)] {
        let expected = Expected {
            embedding: Some(Embedding { model: model.into(), dims }),
            store: brok_core::config::StoreBackend::Auto,
        };
        let engine = Engine::new(bucket.remote(WORKSPACE), b.layout(), expected, BTreeMap::new());
        let error = engine.pull(PullOptions::default()).await.unwrap_err();
        assert_eq!(kind(&error), "incompatible", "{error:#}");
        assert!(error.to_string().contains("embeddings.model"), "{error:#}");
    }
    // Embeddings turned off locally.
    let expected = Expected { embedding: None, store: brok_core::config::StoreBackend::Auto };
    let error = Engine::new(bucket.remote(WORKSPACE), b.layout(), expected, BTreeMap::new())
        .pull(PullOptions::default())
        .await
        .unwrap_err();
    assert_eq!(kind(&error), "incompatible", "{error:#}");
    // The store `index.store` forces.
    let expected = Expected {
        embedding: Some(Embedding { model: "test-hash".into(), dims: 16 }),
        store: brok_core::config::StoreBackend::Lancedb,
    };
    let error = Engine::new(bucket.remote(WORKSPACE), b.layout(), expected, BTreeMap::new())
        .pull(PullOptions::default())
        .await
        .unwrap_err();
    assert_eq!(kind(&error), "incompatible", "{error:#}");
    assert!(b.snapshot().is_empty());

    // A snapshot of a newer index format, and of a newer protocol.
    let key = format!("workspaces/{WORKSPACE}/manifest.json");
    let mut value: serde_json::Value = serde_json::from_slice(&bucket.read(&key).await).unwrap();
    let good = value.clone();
    value["partitions"][0]["schema_version"] = 99.into();
    bucket.write(&key, serde_json::to_vec(&value).unwrap()).await;
    let error = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "incompatible", "{error:#}");
    assert!(error.to_string().contains("newer brok"), "{error:#}");
    let mut value = good.clone();
    value["protocol"] = 2.into();
    bucket.write(&key, serde_json::to_vec(&value).unwrap()).await;
    let error = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "incompatible", "{error:#}");
    assert!(error.to_string().contains("update brok"), "{error:#}");
    assert!(b.snapshot().is_empty());

    // LanceDB in a build without it.
    if !brok_index::lancedb_supported() {
        let mut value = good;
        value["partitions"][0]["store"] = "lancedb".into();
        bucket.write(&key, serde_json::to_vec(&value).unwrap()).await;
        let error = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap_err();
        assert_eq!(kind(&error), "incompatible", "{error:#}");
        assert!(error.to_string().contains("LanceDB"), "{error:#}");
    }
}

#[tokio::test]
async fn a_pulled_index_can_replace_a_compatible_local_one_and_a_bad_one_never_does() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();
    let b = Site::new(&SOURCES);
    b.index().await;
    let before = b.snapshot();

    // Paths that could leave the partition, in a manifest someone tampered with.
    let key = format!("workspaces/{WORKSPACE}/manifest.json");
    let mut value: serde_json::Value = serde_json::from_slice(&bucket.read(&key).await).unwrap();
    value["partitions"][0]["files"][0]["path"] = "../../../escape".into();
    bucket.write(&key, serde_json::to_vec(&value).unwrap()).await;
    let error = b
        .engine(bucket.remote(WORKSPACE))
        .pull(PullOptions { force: true, ..PullOptions::default() })
        .await
        .unwrap_err();
    assert_eq!(kind(&error), "integrity", "{error:#}");
    assert_eq!(b.snapshot(), before);
    assert!(!b.dir.path().join("escape").exists());
}

#[tokio::test]
async fn a_snapshot_of_another_workspace_is_refused() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    a.engine(bucket.remote("other-team")).push(PushOptions::default()).await.unwrap();
    // The manifest of `other-team` copied under `team-index`.
    let copy = bucket.read("workspaces/other-team/manifest.json").await;
    bucket.write(&format!("workspaces/{WORKSPACE}/manifest.json"), copy.to_vec()).await;
    let b = Site::new(&[]);
    let error = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "integrity", "{error:#}");
    assert!(error.to_string().contains("belongs to workspace `other-team`"), "{error:#}");
    assert!(b.snapshot().is_empty());
}

#[tokio::test]
async fn a_writer_holding_the_index_stops_a_sync_before_it_reads_anything() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    let writer = brok_index::lock_databases(&a.layout().databases).unwrap();
    let error = a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "busy", "{error:#}");
    assert!(error.to_string().contains("brok stop"), "{error:#}");
    assert!(bucket.keys().await.is_empty());
    // Status still answers, saying it cannot compare.
    let status = a.engine(bucket.remote(WORKSPACE)).status().await.unwrap();
    assert_eq!(status.relation, Relation::Unknown);
    drop(writer);
    a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();
}

#[tokio::test]
async fn credential_files_in_the_index_folder_stop_a_push() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    std::fs::write(a.layout().databases.join("cold/.env"), "TOKEN=secret").unwrap();
    let error = a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap_err();
    assert!(error.to_string().contains("credential"), "{error:#}");
    assert!(bucket.keys().await.is_empty());
}

#[tokio::test]
async fn history_and_restore_bring_back_an_earlier_generation() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    let remote = || a.engine(bucket.remote(WORKSPACE));
    remote().push(PushOptions::default()).await.unwrap();
    let first = a.snapshot();
    a.write("src/second.rs", "pub fn second_generation() {}\n");
    a.index().await;
    remote().push(PushOptions::default()).await.unwrap();
    let second = a.snapshot();
    assert_ne!(first, second);

    let history = remote().history(10).await.unwrap();
    assert_eq!(history.iter().map(|e| (e.generation, e.current)).collect::<Vec<_>>(), [(2, true), (1, false)]);
    assert_eq!(history[0].parent, Some(1));

    // Restore locally: the index is generation 1 again; the remote head is still 2.
    let restored = remote().restore(1, PullOptions::default()).await.unwrap();
    assert_eq!((restored.generation, restored.published), (1, None));
    assert_eq!(a.snapshot(), first);
    assert_eq!(remote().status().await.unwrap().relation, Relation::RemoteAhead);

    // Restore and publish: the remote head follows, as a new generation with its history intact.
    let published = remote().restore(1, PullOptions { publish: true, ..PullOptions::default() }).await.unwrap();
    assert_eq!(published.published, Some(3));
    let history = remote().history(10).await.unwrap();
    assert_eq!(history[0].generation, 3);
    assert_eq!(history[0].origin, "restore of generation 1");
    assert_eq!(history[0].parent, Some(2));
    assert_eq!(remote().status().await.unwrap().relation, Relation::InSync);

    let error = remote().restore(42, PullOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "nothing-to-do", "{error:#}");
    assert!(error.to_string().contains("brok sync history"), "{error:#}");
}

#[tokio::test]
async fn hot_partitions_travel_too() {
    let bucket = Bucket::new();
    let a = Site::new(&SOURCES);
    a.index().await;
    // A second partition: a copy of the first stands in for a submodule's index.
    let databases = a.layout().databases;
    brok_core::fsutil::copy_dir(&databases.join("cold"), &databases.join("hot/sub-lib")).unwrap();
    a.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap();
    let b = Site::new(&[]);
    let pulled = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap();
    assert!(pulled.warnings.iter().any(|w| w.contains("sub-lib")), "{:?}", pulled.warnings);
    assert_eq!(a.snapshot(), b.snapshot());
    // Identical files are stored once.
    let manifest = Manifest::parse(&bucket.read(&format!("workspaces/{WORKSPACE}/manifest.json")).await).unwrap();
    let files: usize = manifest.partitions.iter().map(|p| p.files.len()).sum();
    assert!(manifest.objects().len() < files, "{} objects for {files} files", manifest.objects().len());
}

#[tokio::test]
async fn pulling_from_an_empty_bucket_and_pushing_without_an_index_say_what_to_do() {
    let bucket = Bucket::new();
    let b = Site::new(&[]);
    let error = b.engine(bucket.remote(WORKSPACE)).pull(PullOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "nothing-to-do");
    assert!(error.to_string().contains("brok sync push"), "{error:#}");
    let error = b.engine(bucket.remote(WORKSPACE)).push(PushOptions::default()).await.unwrap_err();
    assert_eq!(kind(&error), "nothing-to-do");
    assert!(error.to_string().contains("brok index"), "{error:#}");
    let status = b.engine(bucket.remote(WORKSPACE)).status().await.unwrap();
    assert_eq!(status.relation, Relation::RemoteEmpty);
}

#[test]
fn the_rules_for_comparing_generations() {
    let head = Some((3, "h"));
    // (head, local, base) -> relation
    assert_eq!(classify(None, Some("l"), None), Relation::RemoteEmpty);
    assert_eq!(classify(head, None, None), Relation::LocalEmpty);
    assert_eq!(classify(head, Some("h"), None), Relation::InSync, "same content, whatever the history");
    assert_eq!(classify(head, Some("x"), None), Relation::Unrelated);
    assert_eq!(classify(head, Some("b"), Some((3, "h"))), Relation::LocalAhead, "base is head, local moved: x != base");
    assert_eq!(classify(head, Some("x"), Some((3, "h"))), Relation::LocalAhead);
    assert_eq!(classify(head, Some("b"), Some((2, "b"))), Relation::RemoteAhead, "local still is what was synced");
    assert_eq!(classify(head, Some("x"), Some((2, "b"))), Relation::Diverged);
    // The remote was reset to the same number with other content: it changed.
    assert_eq!(classify(head, Some("b"), Some((3, "b"))), Relation::RemoteAhead);
}

#[test]
fn errors_have_stable_kinds_for_json_output() {
    for (error, kind) in [
        (SyncError::Conflict(String::new()), "conflict"),
        (SyncError::ConcurrentUpdate(String::new()), "concurrent-update"),
        (SyncError::Credentials(String::new()), "credentials"),
    ] {
        assert_eq!(error.kind(), kind);
    }
    assert_eq!(kind_of(&anyhow::anyhow!("plain")), "error");
}

/// Against a real MinIO (or any S3 server): `brok sync` end to end, with the signed requests,
/// conditional writes and multipart uploads a memory store cannot exercise. Skipped in the normal
/// run; see docs/integrations.md for how to start one.
#[tokio::test]
#[ignore = "needs a MinIO server: BROK_SYNC_TEST_ENDPOINT, _BUCKET, _ACCESS_KEY and _SECRET_KEY (docs/integrations.md)"]
async fn against_a_real_minio() {
    use brok_core::config::{RemoteStore, SyncBackend};
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name} (docs/integrations.md)"));
    let remote_config = RemoteStore {
        bucket: var("BROK_SYNC_TEST_BUCKET"),
        prefix: format!("brok-test-{}", std::process::id()),
        region: Some("us-east-1".into()),
        endpoint: Some(var("BROK_SYNC_TEST_ENDPOINT")),
        access_key_env: "BROK_SYNC_TEST_ACCESS_KEY".into(),
        secret_key_env: "BROK_SYNC_TEST_SECRET_KEY".into(),
        session_token_env: None,
        workspace: None,
    };
    let connect = || {
        let target =
            brok_sync::Target { backend: SyncBackend::Minio, remote: &remote_config, workspace: WORKSPACE.into() };
        brok_sync::connect(&target, &|name| std::env::var(name).ok()).unwrap().remote
    };

    let a = Site::new(&SOURCES);
    a.index().await;
    // A file above the single-request limit goes through the multipart path.
    std::fs::write(a.layout().databases.join("cold/big.bin"), vec![7u8; 20 << 20]).unwrap();
    let pushed = a.engine(connect()).push(PushOptions::default()).await.unwrap();
    assert_eq!(pushed.generation, Some(1));

    let b = Site::new(&[]);
    let pulled = b.engine(connect()).pull(PullOptions::default()).await.unwrap();
    assert_eq!(pulled.generation, 1);
    assert_eq!(a.snapshot(), b.snapshot());

    // The conditional write refuses a stale version.
    let remote = connect();
    let (bytes, version) = remote.read(&remote.manifest_key()).await.unwrap().unwrap();
    assert!(remote.replace(&remote.manifest_key(), bytes.clone(), Some(version.clone())).await.unwrap());
    assert!(!remote.replace(&remote.manifest_key(), bytes, Some(version)).await.unwrap(), "stale version accepted");
}
