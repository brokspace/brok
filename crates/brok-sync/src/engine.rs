//! The sync engine: reconciles the local index with the snapshots in the bucket.
//!
//! It knows manifests, generations and checksums, and nothing about S3: it
//! speaks to a [`Remote`]. It knows what an index is made of only through
//! `local` (hash, stage, swap). The protocol is described in ADR 0032.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use anyhow::{Context, Result};
use brok_core::config::StoreBackend;
use brok_index::{check_partition, lancedb_supported, stored_partition, supports_format};
use bytes::Bytes;
use futures::{StreamExt, TryStreamExt};
use object_store::ObjectStoreExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::error::SyncError;
use crate::local::{self, Captured, IndexLock, Layout, State};
use crate::manifest::{
    Embedding, Encryption, IndexInfo, Manifest, PROTOCOL, PartitionEntry, ResourceInfo, is_sha256, tree_digest,
};
use crate::remote::{Remote, Version};

/// Largest object sent in one request; bigger ones go in parts.
const SINGLE_PUT_LIMIT: u64 = 16 << 20;
/// Part size of a multipart upload.
const PART_SIZE: usize = 8 << 20;

/// What this machine expects of an index it is going to use: the settings in `brok.yml`.
#[derive(Debug, Clone)]
pub struct Expected {
    /// The embedding the configuration produces, `None` when embeddings are off.
    pub embedding: Option<Embedding>,
    /// `index.store`.
    pub store: StoreBackend,
}

/// How far a transfer is.
#[derive(Debug, Clone, Serialize)]
pub struct Progress {
    /// `scan`, `upload`, `download`, `verify`, `publish` or `activate`.
    pub phase: &'static str,
    /// Files finished in this phase.
    pub done: u64,
    /// Files in this phase.
    pub total: u64,
    /// Bytes finished.
    pub bytes_done: u64,
    /// Bytes in this phase.
    pub bytes_total: u64,
}

/// Receives [`Progress`]; called from several tasks.
pub type ProgressFn = Arc<dyn Fn(&Progress) + Send + Sync>;

/// How the local index and the remote head relate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Relation {
    /// Nothing was published yet.
    RemoteEmpty,
    /// There is no local index; the remote has one.
    LocalEmpty,
    /// Both hold the same content.
    InSync,
    /// Only this machine changed since the last sync.
    LocalAhead,
    /// Only the remote changed since the last sync.
    RemoteAhead,
    /// Both changed.
    Diverged,
    /// Both have an index and this machine never synchronized with this remote.
    Unrelated,
    /// The local index could not be read because a writer holds it.
    Unknown,
}

impl Relation {
    /// What to do about it.
    pub fn advice(self) -> &'static str {
        match self {
            Self::RemoteEmpty => "nothing was published yet: `brok sync push` uploads this index",
            Self::LocalEmpty => "there is no local index: `brok sync pull` downloads the remote one",
            Self::InSync => "up to date",
            Self::LocalAhead => "this machine has newer content: `brok sync push` publishes it",
            Self::RemoteAhead => "the remote has newer content: `brok sync pull` downloads it",
            Self::Diverged => {
                "both changed since the last sync: nothing is merged. Keep the remote with `brok sync pull --force` (the local \
                 index is kept as a backup) or the local one with `brok sync push --force`"
            }
            Self::Unrelated => {
                "this machine never synchronized with this remote and both have an index: `brok sync pull --force` takes \
                 the remote (the local index is kept as a backup), `brok sync push --force` replaces the remote head"
            }
            Self::Unknown => "a brok is writing the index: stop it (`brok stop`) to compare exactly",
        }
    }
}

/// The relation of a local index to the remote head, from what is known:
/// `head` and `local` are (generation, digest) and digest, `base` is what the
/// last sync recorded. Pure, so the rules can be tested on their own.
pub fn classify(head: Option<(u64, &str)>, local: Option<&str>, base: Option<(u64, &str)>) -> Relation {
    let Some((head_generation, head_digest)) = head else { return Relation::RemoteEmpty };
    let Some(local) = local else { return Relation::LocalEmpty };
    if local == head_digest {
        return Relation::InSync;
    }
    let Some((base_generation, base_digest)) = base else { return Relation::Unrelated };
    let remote_changed = base_generation != head_generation || base_digest != head_digest;
    match (remote_changed, local != base_digest) {
        (false, _) => Relation::LocalAhead,
        (true, false) => Relation::RemoteAhead,
        (true, true) => Relation::Diverged,
    }
}

/// Counters of a transfer.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Transfer {
    /// Files in the snapshot.
    pub files: u64,
    /// Their size.
    pub bytes: u64,
    /// Objects sent or fetched.
    pub objects_transferred: u64,
    /// Bytes sent or fetched.
    pub bytes_transferred: u64,
    /// Objects that did not need to move (already remote, or already here).
    pub objects_reused: u64,
    /// Their size.
    pub bytes_reused: u64,
    /// Seconds it took.
    pub seconds: f64,
}

/// `brok sync status`.
#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    /// Where the remote is.
    pub remote: String,
    /// The workspace name in the bucket.
    pub workspace: String,
    /// Generation of the remote head.
    pub remote_generation: Option<u64>,
    /// When it was published.
    pub remote_created_at: Option<String>,
    /// What published it.
    pub remote_origin: Option<String>,
    /// Files and bytes of the remote head.
    pub remote_files: Option<u64>,
    /// Bytes of the remote head.
    pub remote_bytes: Option<u64>,
    /// Partitions and files and bytes of the local index.
    pub local_partitions: Option<u64>,
    /// Local files.
    pub local_files: Option<u64>,
    /// Local bytes.
    pub local_bytes: Option<u64>,
    /// Generation this machine last pushed or pulled.
    pub last_synced_generation: Option<u64>,
    /// How they relate.
    pub relation: Relation,
    /// What to do about it.
    pub advice: String,
    /// Things worth knowing.
    pub warnings: Vec<String>,
}

/// `brok sync plan`: the status and what each direction would transfer.
#[derive(Debug, Clone, Serialize)]
pub struct PlanReport {
    /// The status.
    pub status: StatusReport,
    /// Whether `push` would go ahead without `--force`, and why not.
    pub push: Direction,
    /// Whether `pull` would go ahead without `--force`, and why not.
    pub pull: Direction,
}

/// One direction of a plan.
#[derive(Debug, Clone, Serialize)]
pub struct Direction {
    /// It would go ahead without `--force`.
    pub allowed: bool,
    /// Why not, or what would happen.
    pub note: String,
    /// Objects and bytes that would move.
    pub transfer: Option<Transfer>,
}

/// Options of `push`.
#[derive(Debug, Clone, Default)]
pub struct PushOptions {
    /// Compute and report, change nothing.
    pub dry_run: bool,
    /// Publish even when the remote moved on (the new head replaces its content).
    pub force: bool,
}

/// Options of `pull` and `restore`.
#[derive(Debug, Clone, Default)]
pub struct PullOptions {
    /// Compute and report, change nothing.
    pub dry_run: bool,
    /// Replace a local index that changed (it is kept as a backup).
    pub force: bool,
    /// `restore` only: also publish the restored snapshot as the new head.
    pub publish: bool,
}

/// What a push did.
#[derive(Debug, Clone, Serialize)]
pub struct PushReport {
    /// `published`, `up-to-date` or `dry-run`.
    pub outcome: &'static str,
    /// The generation published (or that would be).
    pub generation: Option<u64>,
    /// Its parent.
    pub parent: Option<u64>,
    /// What moved.
    pub transfer: Transfer,
    /// Things worth knowing.
    pub warnings: Vec<String>,
}

/// What a pull or restore did.
#[derive(Debug, Clone, Serialize)]
pub struct PullReport {
    /// `activated`, `up-to-date` or `dry-run`.
    pub outcome: &'static str,
    /// The generation now (or that would be) in use.
    pub generation: u64,
    /// With `--publish`, the generation published from it.
    pub published: Option<u64>,
    /// What moved.
    pub transfer: Transfer,
    /// Where the replaced index was kept, when it held changes nobody else has.
    pub backup: Option<PathBuf>,
    /// Things worth knowing.
    pub warnings: Vec<String>,
}

/// One generation in `brok sync history`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Generation.
    pub generation: u64,
    /// Its parent.
    pub parent: Option<u64>,
    /// When it was published.
    pub created_at: String,
    /// `push`, or `restore of generation N`.
    pub origin: String,
    /// The brok that published it.
    pub client: String,
    /// Files in it.
    pub files: u64,
    /// Bytes in it.
    pub bytes: u64,
    /// Whether it is the current head.
    #[serde(default)]
    pub current: bool,
}

/// The current head with the version a conditional write needs.
struct Head {
    manifest: Manifest,
    version: Version,
}

/// What the local side looks like when a command starts.
struct LocalView {
    captured: Captured,
    /// `None` when there is no index to speak of.
    digest: Option<String>,
    state: Option<State>,
    _lock: Option<IndexLock>,
}

/// The engine. Cheap to build; every command reads what it needs afresh.
pub struct Engine {
    remote: Remote,
    layout: Layout,
    expected: Expected,
    sources: BTreeMap<String, String>,
    progress: Option<ProgressFn>,
    concurrency: usize,
}

async fn blocking<T: Send + 'static>(job: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(job).await.context("a background task failed")?
}

impl Engine {
    /// An engine for `remote`, the index in `layout`, and the settings in `expected`.
    /// `sources` maps the id of each local partition to its source path, for the manifest.
    pub fn new(remote: Remote, layout: Layout, expected: Expected, sources: BTreeMap<String, String>) -> Self {
        Self { remote, layout, expected, sources, progress: None, concurrency: 4 }
    }

    /// Reports progress through `progress`.
    #[must_use]
    pub fn with_progress(mut self, progress: ProgressFn) -> Self {
        self.progress = Some(progress);
        self
    }

    /// Objects in flight at once (at least 1).
    #[must_use]
    pub fn with_concurrency(mut self, concurrency: usize) -> Self {
        self.concurrency = concurrency.max(1);
        self
    }

    fn identity(&self) -> String {
        format!("{}#{}", self.remote.location(), self.remote.workspace())
    }

    fn report(&self, phase: &'static str, done: u64, total: u64, bytes_done: u64, bytes_total: u64) {
        if let Some(progress) = &self.progress {
            progress(&Progress { phase, done, total, bytes_done, bytes_total });
        }
    }

    // ---- the remote -------------------------------------------------------------------------------

    async fn head(&self) -> Result<Option<Head>> {
        let Some((bytes, version)) = self.remote.read(&self.remote.manifest_key()).await? else { return Ok(None) };
        let manifest = Manifest::parse(&bytes)?;
        manifest.validate(self.remote.workspace())?;
        Ok(Some(Head { manifest, version }))
    }

    async fn snapshot(&self, generation: u64) -> Result<Manifest> {
        let key = self.remote.snapshot_key(generation);
        let Some((bytes, _)) = self.remote.read(&key).await? else {
            return Err(SyncError::Nothing(format!(
                "generation {generation} does not exist in {}: `brok sync history` lists the generations",
                self.remote.location()
            ))
            .into());
        };
        let manifest = Manifest::parse(&bytes)?;
        manifest.validate(self.remote.workspace())?;
        if manifest.generation != generation {
            return Err(SyncError::Integrity(format!(
                "{key} holds generation {}, not {generation}: the snapshot was moved or tampered with",
                manifest.generation
            ))
            .into());
        }
        Ok(manifest)
    }

    /// Names (last path segment) and sizes of what is under `folder`.
    async fn list(&self, folder: &str) -> Result<BTreeMap<String, u64>> {
        let prefix = self.remote.folder(folder);
        let mut found = BTreeMap::new();
        let mut stream = self.remote.store().list(Some(&prefix));
        while let Some(meta) = stream.next().await {
            let meta = meta.map_err(|e| self.remote.failed("listing", &prefix, e))?;
            if let Some(name) = meta.location.filename() {
                found.insert(name.to_owned(), meta.size);
            }
        }
        Ok(found)
    }

    // ---- the local side ---------------------------------------------------------------------------

    /// Locks the index, completes an interrupted activation, describes the index.
    async fn view(&self, export: bool) -> Result<LocalView> {
        let layout = self.layout.clone();
        let lock = {
            let layout = layout.clone();
            blocking(move || Ok(local::lock(&layout)?)).await?
        };
        let sources = self.sources.clone();
        let remote_id = self.identity();
        let (captured, state) = blocking(move || {
            local::recover(&layout)?;
            let captured = local::capture(&layout, &sources, export)?;
            Ok((captured, State::load(&layout).filter(|state| state.remote == remote_id)))
        })
        .await?;
        let digest = (!captured.partitions.is_empty()).then(|| tree_digest(&captured.partitions));
        Ok(LocalView { captured, digest, state, _lock: Some(lock) })
    }

    // ---- status and plan ----------------------------------------------------------------------------

    /// How the local index and the remote head relate.
    pub async fn status(&self) -> Result<StatusReport> {
        let head = self.head().await?;
        let mut warnings = Vec::new();
        let view = match self.view(false).await {
            Ok(view) => Some(view),
            Err(error) if matches!(error.downcast_ref::<SyncError>(), Some(SyncError::Busy(_))) => None,
            Err(error) => return Err(error),
        };
        Ok(self.status_from(head.as_ref(), view.as_ref(), &mut warnings))
    }

    fn status_from(&self, head: Option<&Head>, view: Option<&LocalView>, warnings: &mut Vec<String>) -> StatusReport {
        let relation = match view {
            None => Relation::Unknown,
            Some(view) => classify(
                head.map(|h| (h.manifest.generation, h.manifest.digest())).as_ref().map(|(g, d)| (*g, d.as_str())),
                view.digest.as_deref(),
                view.state.as_ref().map(|s| (s.generation, s.digest.as_str())),
            ),
        };
        if let Some(view) = view {
            warnings.extend(view.captured.notes.clone());
        }
        let local_totals = view.map(|view| crate::manifest::totals(&view.captured.partitions));
        StatusReport {
            remote: self.remote.location().to_owned(),
            workspace: self.remote.workspace().to_owned(),
            remote_generation: head.map(|h| h.manifest.generation),
            remote_created_at: head.map(|h| h.manifest.created_at.clone()),
            remote_origin: head.map(|h| h.manifest.origin.clone()),
            remote_files: head.map(|h| h.manifest.totals().0),
            remote_bytes: head.map(|h| h.manifest.totals().1),
            local_partitions: view.map(|v| v.captured.partitions.len() as u64),
            local_files: local_totals.map(|t| t.0),
            local_bytes: local_totals.map(|t| t.1),
            last_synced_generation: view.and_then(|v| v.state.as_ref()).map(|s| s.generation),
            relation,
            advice: relation.advice().to_owned(),
            warnings: warnings.clone(),
        }
    }

    /// The status, and what `push` and `pull` would each transfer.
    pub async fn plan(&self) -> Result<PlanReport> {
        let head = self.head().await?;
        let view = self.view(false).await?;
        let mut warnings = Vec::new();
        let status = self.status_from(head.as_ref(), Some(&view), &mut warnings);
        let relation = status.relation;

        let push = if view.captured.partitions.is_empty() {
            Direction {
                allowed: false,
                note: "there is no local index to push: run `brok index`".into(),
                transfer: None,
            }
        } else {
            let remote_objects = self.list("objects/sha256").await?;
            let transfer = push_transfer(&view.captured.partitions, &remote_objects);
            let allowed = matches!(relation, Relation::RemoteEmpty | Relation::LocalAhead);
            let note = match relation {
                Relation::InSync => "nothing to push".to_owned(),
                _ if allowed => {
                    format!("would publish generation {}", head.as_ref().map_or(1, |h| h.manifest.generation + 1))
                }
                r => format!("refused without --force: {}", r.advice()),
            };
            Direction { allowed: allowed || relation == Relation::InSync, note, transfer: Some(transfer) }
        };

        let pull = match &head {
            None => Direction { allowed: false, note: "the remote has no snapshot yet".into(), transfer: None },
            Some(head) => {
                let compatible = self.check_compat(&head.manifest);
                let local_hashes = local_hashes(&view.captured.partitions);
                let transfer = pull_transfer(&head.manifest, &local_hashes);
                match compatible {
                    Err(error) => Direction { allowed: false, note: error.to_string(), transfer: Some(transfer) },
                    Ok(_) => {
                        let allowed = matches!(relation, Relation::LocalEmpty | Relation::RemoteAhead);
                        let note = match relation {
                            Relation::InSync => "nothing to pull".to_owned(),
                            _ if allowed => format!("would activate generation {}", head.manifest.generation),
                            r => format!("refused without --force: {}", r.advice()),
                        };
                        Direction { allowed: allowed || relation == Relation::InSync, note, transfer: Some(transfer) }
                    }
                }
            }
        };
        Ok(PlanReport { status, push, pull })
    }

    // ---- compatibility ----------------------------------------------------------------------------

    /// Whether this brok, with these settings, can use the snapshot. Nothing is touched.
    /// Returns what is worth a warning.
    pub fn check_compat(&self, manifest: &Manifest) -> Result<Vec<String>, SyncError> {
        let mut warnings = Vec::new();
        for partition in &manifest.partitions {
            if !supports_format(partition.schema_version) {
                return Err(SyncError::Incompatible(format!(
                    "partition `{}` was saved in index format {}, which this brok does not read: it was made by a newer \
                     brok. Update brok (`brok upgrade`); the local index was not touched",
                    partition.id, partition.schema_version
                )));
            }
            if partition.store == "lancedb" && !lancedb_supported() {
                return Err(SyncError::Incompatible(
                    "the snapshot was made with the LanceDB store, which this brok was built without. Use a build with \
                     LanceDB (`cargo install brok-cli --features lancedb`) or publish the index from a built-in store \
                     (`brok index --rebuild`); the local index was not touched"
                        .into(),
                ));
            }
            match (self.expected.store, partition.store.as_str()) {
                (StoreBackend::Arrow, "lancedb") => {
                    return Err(SyncError::Incompatible(
                        "the snapshot uses the LanceDB store but index.store is `arrow`: set index.store to `auto`, or \
                         rebuild the remote index with the built-in store; the local index was not touched"
                            .into(),
                    ));
                }
                (StoreBackend::Lancedb, "arrow") => {
                    return Err(SyncError::Incompatible(
                        "the snapshot uses the built-in store but index.store is `lancedb`: set index.store to `auto`; \
                         the local index was not touched"
                            .into(),
                    ));
                }
                _ => {}
            }
            if partition.embedding != self.expected.embedding {
                return Err(SyncError::Incompatible(format!(
                    "partition `{}` was embedded with {} but this workspace is configured for {}: a pulled index would be \
                     discarded and rebuilt at the next `brok index`. Align embeddings.model, embeddings.dimensions and \
                     embeddings.enabled in brok.yml with the snapshot, or push the index you want from the machine that \
                     owns it; the local index was not touched",
                    partition.id,
                    describe_embedding(partition.embedding.as_ref()),
                    describe_embedding(self.expected.embedding.as_ref()),
                )));
            }
        }
        for partition in manifest.partitions.iter().filter(|p| p.tier == "hot") {
            if !self.sources.contains_key(&partition.id) {
                warnings.push(format!(
                    "partition `{}` ({}) is in the snapshot but not in this workspace (a submodule that is not checked out here): \
                     it is stored but will not be searched",
                    partition.id, partition.path
                ));
            }
        }
        Ok(warnings)
    }

    // ---- push --------------------------------------------------------------------------------------

    /// Publishes the local index as the next generation.
    pub async fn push(&self, options: PushOptions) -> Result<PushReport> {
        let started = Instant::now();
        let head = self.head().await?;
        let view = self.view(!options.dry_run).await?;
        let LocalView { captured, digest, state, _lock } = view;
        // The export is what is uploaded: writers may resume.
        drop(_lock);
        let result = self.push_captured(options, head, &captured, digest, state, started).await;
        let layout = self.layout.clone();
        local::discard_export(&layout);
        result
    }

    async fn push_captured(
        &self,
        options: PushOptions,
        head: Option<Head>,
        captured: &Captured,
        digest: Option<String>,
        state: Option<State>,
        started: Instant,
    ) -> Result<PushReport> {
        let warnings = captured.notes.clone();
        let Some(digest) = digest else {
            return Err(SyncError::Nothing(
                "there is no index to push: run `brok index` first (partitions without a saved index are left out)"
                    .into(),
            )
            .into());
        };
        let index = index_info(&captured.partitions)?;
        let relation = classify(
            head.as_ref().map(|h| (h.manifest.generation, h.manifest.digest())).as_ref().map(|(g, d)| (*g, d.as_str())),
            Some(&digest),
            state.as_ref().map(|s| (s.generation, s.digest.as_str())),
        );
        let (files, bytes) = crate::manifest::totals(&captured.partitions);
        let mut transfer = Transfer { files, bytes, ..Transfer::default() };

        match relation {
            Relation::InSync => {
                if !options.dry_run {
                    let generation = head.as_ref().map_or(0, |h| h.manifest.generation);
                    self.record(generation, &digest)?;
                }
                transfer.objects_reused = captured.partitions.iter().flat_map(|p| &p.files).count() as u64;
                transfer.bytes_reused = bytes;
                return Ok(PushReport {
                    outcome: "up-to-date",
                    generation: head.map(|h| h.manifest.generation),
                    parent: None,
                    transfer,
                    warnings,
                });
            }
            Relation::RemoteAhead | Relation::Diverged | Relation::Unrelated if !options.force => {
                let (what, generation) =
                    head.as_ref().map_or(("", 0), |h| (relation_phrase(relation), h.manifest.generation));
                return Err(SyncError::Conflict(format!(
                    "not pushing: {what} (remote generation {generation}). {} Nothing was uploaded or changed.",
                    relation.advice()
                ))
                .into());
            }
            _ => {}
        }

        let remote_objects = self.list("objects/sha256").await?;
        let mut plan = push_transfer(&captured.partitions, &remote_objects);
        plan.files = files;
        plan.bytes = bytes;
        if options.dry_run {
            let generation = self.next_generation(head.as_ref()).await?;
            plan.seconds = started.elapsed().as_secs_f64();
            return Ok(PushReport {
                outcome: "dry-run",
                generation: Some(generation),
                parent: head.as_ref().map(|h| h.manifest.generation),
                transfer: plan,
                warnings,
            });
        }

        // Objects first. Each is complete when it appears under its name, and the
        // manifest that names it comes last: an interrupted push leaves objects
        // nobody references, never a manifest that references a missing one.
        let uploaded = self.upload(captured, &remote_objects).await?;
        let reused = plan.objects_reused;
        let reused_bytes = plan.bytes_reused;
        plan = Transfer {
            objects_transferred: uploaded.0,
            bytes_transferred: uploaded.1,
            objects_reused: reused,
            bytes_reused: reused_bytes,
            ..plan
        };

        self.report("publish", 0, 1, 0, 0);
        let generation = self.next_generation(head.as_ref()).await?;
        let parent = head.as_ref().map(|h| h.manifest.generation);
        let manifest = Manifest {
            protocol: PROTOCOL,
            workspace: self.remote.workspace().to_owned(),
            generation,
            parent,
            created_at: brok_core::memory::now_rfc3339(),
            client: format!("brok {}", env!("CARGO_PKG_VERSION")),
            origin: if options.force && relation != Relation::RemoteEmpty && relation != Relation::LocalAhead {
                "push (forced)".into()
            } else {
                "push".into()
            },
            index,
            partitions: captured.partitions.clone(),
            resources: BTreeMap::from([("index".to_owned(), ResourceInfo { files, bytes })]),
            encryption: Encryption::default(),
            extra: BTreeMap::new(),
        };
        self.publish(&manifest, head.as_ref().map(|h| h.version.clone())).await?;
        self.record(generation, &digest)?;
        self.report("publish", 1, 1, 0, 0);
        plan.seconds = started.elapsed().as_secs_f64();
        Ok(PushReport { outcome: "published", generation: Some(generation), parent, transfer: plan, warnings })
    }

    /// One above everything that was ever written, including snapshots an interrupted push left behind.
    async fn next_generation(&self, head: Option<&Head>) -> Result<u64> {
        let snapshots = self.list("snapshots").await?;
        let highest = snapshots
            .keys()
            .filter_map(|name| name.strip_suffix(".json").and_then(|n| n.parse::<u64>().ok()))
            .max()
            .unwrap_or(0);
        Ok(highest.max(head.map_or(0, |h| h.manifest.generation)) + 1)
    }

    /// Writes the immutable snapshot, then moves the head to it if nobody moved it first.
    async fn publish(&self, manifest: &Manifest, expected: Option<Version>) -> Result<()> {
        manifest.validate(self.remote.workspace())?;
        let bytes = Bytes::from(manifest.to_bytes());
        let concurrent = |what: &str| {
            SyncError::ConcurrentUpdate(format!(
                "{what}: another machine published to {} while this one was working. Nothing was overwritten. Run \
                 `brok sync status`, then `brok sync pull` (or `push --force` to publish on top)",
                self.remote.location()
            ))
        };
        if !self.remote.create(&self.remote.snapshot_key(manifest.generation), bytes.clone()).await? {
            return Err(concurrent(&format!("generation {} already exists", manifest.generation)).into());
        }
        if !self.remote.replace(&self.remote.manifest_key(), bytes, expected).await? {
            return Err(concurrent("the current manifest changed").into());
        }
        // The log is a convenience; the snapshots are the record.
        let event = HistoryEntry {
            generation: manifest.generation,
            parent: manifest.parent,
            created_at: manifest.created_at.clone(),
            origin: manifest.origin.clone(),
            client: manifest.client.clone(),
            files: manifest.totals().0,
            bytes: manifest.totals().1,
            current: false,
        };
        if let Ok(event) = serde_json::to_vec_pretty(&event) {
            let _ = self.remote.create(&self.remote.history_key(manifest.generation), Bytes::from(event)).await;
        }
        Ok(())
    }

    fn record(&self, generation: u64, digest: &str) -> Result<()> {
        State { remote: self.identity(), generation, digest: digest.to_owned(), at: brok_core::memory::now_rfc3339() }
            .save(&self.layout)
    }

    /// Sends the objects the remote lacks. Returns (objects, bytes) sent.
    async fn upload(&self, captured: &Captured, remote: &BTreeMap<String, u64>) -> Result<(u64, u64)> {
        let mut jobs: BTreeMap<&str, (u64, PathBuf)> = BTreeMap::new();
        for partition in &captured.partitions {
            for file in &partition.files {
                match remote.get(&file.sha256) {
                    Some(&size) if size != file.size => {
                        return Err(SyncError::Integrity(format!(
                            "the remote object {} has {size} bytes but should have {}: the bucket holds a damaged object \
                             that brok never overwrites. Remove it by hand (it is named by its checksum) and push again",
                            file.sha256, file.size
                        ))
                        .into());
                    }
                    Some(_) => {}
                    None => {
                        jobs.entry(file.sha256.as_str())
                            .or_insert_with(|| (file.size, captured.partition_dir(partition).join(&file.path)));
                    }
                }
            }
        }
        let total = jobs.len() as u64;
        let bytes_total: u64 = jobs.values().map(|(size, _)| size).sum();
        let done = AtomicU64::new(0);
        let bytes_done = AtomicU64::new(0);
        self.report("upload", 0, total, 0, bytes_total);
        futures::stream::iter(jobs)
            .map(|(hash, (size, path))| {
                let (done, bytes_done) = (&done, &bytes_done);
                async move {
                    self.upload_one(hash, size, &path).await?;
                    let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                    let moved = bytes_done.fetch_add(size, Ordering::Relaxed) + size;
                    self.report("upload", finished, total, moved, bytes_total);
                    Ok::<(), anyhow::Error>(())
                }
            })
            .buffer_unordered(self.concurrency)
            .try_collect::<Vec<()>>()
            .await?;
        Ok((total, bytes_total))
    }

    async fn upload_one(&self, hash: &str, size: u64, path: &std::path::Path) -> Result<()> {
        let key = self.remote.object_key(hash)?;
        let changed = || SyncError::Integrity(format!("{} changed while it was being uploaded", path.display()));
        if size <= SINGLE_PUT_LIMIT {
            let data = tokio::fs::read(path).await.with_context(|| format!("reading {}", path.display()))?;
            if hex::encode(Sha256::digest(&data)) != hash {
                return Err(changed().into());
            }
            // Already there (another machine sent the same content): it is the same object.
            self.remote.create(&key, Bytes::from(data)).await?;
            return Ok(());
        }
        let mut writer =
            object_store::buffered::BufWriter::with_capacity(self.remote.store().clone(), key.clone(), PART_SIZE);
        let mut file = tokio::fs::File::open(path).await.with_context(|| format!("reading {}", path.display()))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 1 << 20];
        loop {
            let read = tokio::io::AsyncReadExt::read(&mut file, &mut buffer).await?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            writer.write_all(&buffer[..read]).await.map_err(|e| SyncError::Remote(format!("sending {key}: {e}")))?;
        }
        if hex::encode(hasher.finalize()) != hash {
            let _ = writer.abort().await;
            return Err(changed().into());
        }
        writer.shutdown().await.map_err(|e| SyncError::Remote(format!("finishing {key}: {e}")))?;
        Ok(())
    }

    // ---- pull and restore -------------------------------------------------------------------------

    /// Downloads the remote head and activates it.
    pub async fn pull(&self, options: PullOptions) -> Result<PullReport> {
        let head = self.head().await?;
        let Some(head) = head else {
            return Err(SyncError::Nothing(format!(
                "{} holds no snapshot of workspace `{}` yet: run `brok sync push` on the machine that has the index",
                self.remote.location(),
                self.remote.workspace()
            ))
            .into());
        };
        let target = head.manifest.clone();
        self.install(target, Some(head), options).await
    }

    /// Makes `generation` the local index.
    pub async fn restore(&self, generation: u64, options: PullOptions) -> Result<PullReport> {
        let target = self.snapshot(generation).await?;
        let head = self.head().await?;
        self.install(target, head, options).await
    }

    async fn install(&self, target: Manifest, head: Option<Head>, options: PullOptions) -> Result<PullReport> {
        let started = Instant::now();
        let warnings = self.check_compat(&target)?;
        let target_digest = target.digest();
        let (files, bytes) = target.totals();

        let view = self.view(false).await?;
        let relation = classify(
            head.as_ref().map(|h| (h.manifest.generation, h.manifest.digest())).as_ref().map(|(g, d)| (*g, d.as_str())),
            view.digest.as_deref(),
            view.state.as_ref().map(|s| (s.generation, s.digest.as_str())),
        );
        let mut transfer = Transfer { files, bytes, ..Transfer::default() };
        let hashes = local_hashes(&view.captured.partitions);

        if view.digest.as_deref() == Some(target_digest.as_str()) {
            if !options.dry_run {
                self.record(target.generation, &target_digest)?;
            }
            transfer.objects_reused = target.objects().len() as u64;
            transfer.bytes_reused = bytes;
            let published = self.maybe_publish(&target, head.as_ref(), &options).await?;
            return Ok(PullReport {
                outcome: if options.dry_run { "dry-run" } else { "up-to-date" },
                generation: target.generation,
                published,
                transfer,
                backup: None,
                warnings,
            });
        }
        let allowed = matches!(relation, Relation::LocalEmpty | Relation::RemoteAhead | Relation::InSync);
        if !allowed && !options.force {
            let local = match relation {
                Relation::LocalAhead => "this machine has changes that were never pushed",
                Relation::Diverged => "this machine and the remote both changed since the last sync",
                _ => "this machine has an index that was never synchronized with this remote",
            };
            return Err(SyncError::Conflict(format!(
                "not replacing the local index: {local}, and a pull would overwrite it. {} Nothing was downloaded or changed.",
                relation.advice()
            ))
            .into());
        }
        // The replaced index is worth keeping when it is not what a snapshot already holds.
        let keep_backup = view.digest.is_some()
            && view.state.as_ref().is_none_or(|state| Some(state.digest.as_str()) != view.digest.as_deref());

        let planned = pull_transfer(&target, &hashes);
        if options.dry_run {
            let published = self.maybe_publish(&target, head.as_ref(), &options).await?;
            transfer = Transfer { files, bytes, seconds: started.elapsed().as_secs_f64(), ..planned };
            return Ok(PullReport {
                outcome: "dry-run",
                generation: target.generation,
                published,
                transfer,
                backup: None,
                warnings,
            });
        }

        // The writers may resume while the snapshot downloads.
        let local_digest = view.digest.clone();
        let local_files = local_file_paths(&view.captured);
        drop(view);
        let (fetched, fetched_bytes) = self.stage(&target, &local_files).await?;

        self.report("verify", 0, 1, 0, 0);
        let staged = self.layout.staging();
        let target_for_check = target.clone();
        blocking(move || verify_staged(&staged, &target_for_check)).await?;
        self.report("verify", 1, 1, 0, 0);

        // Back under the lock: the index must still be what the decision was made on.
        self.report("activate", 0, 1, 0, 0);
        let again = self.view(false).await?;
        if again.digest != local_digest {
            return Err(SyncError::Conflict(
                "the local index changed while the snapshot was downloading, so it was not replaced. The download is kept: \
                 run the same command again"
                    .into(),
            )
            .into());
        }
        let layout = self.layout.clone();
        let state = State {
            remote: self.identity(),
            generation: target.generation,
            digest: target_digest.clone(),
            at: brok_core::memory::now_rfc3339(),
        };
        let generation = target.generation;
        let activated =
            blocking(move || local::activate(&layout, generation, &target_digest, keep_backup, &state)).await?;
        drop(again);
        self.report("activate", 1, 1, 0, 0);

        let published = self.maybe_publish(&target, head.as_ref(), &options).await?;
        // What actually moved: a resumed download has already fetched part of the plan.
        let objects = target.objects();
        let transfer = Transfer {
            files,
            bytes,
            objects_transferred: fetched,
            bytes_transferred: fetched_bytes,
            objects_reused: (objects.len() as u64).saturating_sub(fetched),
            bytes_reused: objects.values().sum::<u64>().saturating_sub(fetched_bytes),
            seconds: started.elapsed().as_secs_f64(),
        };
        Ok(PullReport {
            outcome: "activated",
            generation: target.generation,
            published,
            transfer,
            backup: activated.backup,
            warnings,
        })
    }

    /// `restore --publish`: the restored snapshot becomes the new head.
    async fn maybe_publish(
        &self,
        target: &Manifest,
        head: Option<&Head>,
        options: &PullOptions,
    ) -> Result<Option<u64>> {
        let Some(head) = head.filter(|_| options.publish) else { return Ok(None) };
        if head.manifest.generation == target.generation {
            return Ok(None);
        }
        let generation = self.next_generation(Some(head)).await?;
        if options.dry_run {
            return Ok(Some(generation));
        }
        let mut manifest = target.clone();
        manifest.generation = generation;
        manifest.parent = Some(head.manifest.generation);
        manifest.created_at = brok_core::memory::now_rfc3339();
        manifest.client = format!("brok {}", env!("CARGO_PKG_VERSION"));
        manifest.origin = format!("restore of generation {}", target.generation);
        self.publish(&manifest, Some(head.version.clone())).await?;
        self.record(generation, &target.digest())?;
        Ok(Some(generation))
    }

    /// Fills the staging folder with the files of `target`: reused from a previous attempt
    /// or from the live index when their checksum matches, downloaded otherwise.
    async fn stage(&self, target: &Manifest, local: &BTreeMap<String, PathBuf>) -> Result<(u64, u64)> {
        let staging = self.layout.staging();
        let wanted: BTreeSet<String> =
            target.partitions.iter().flat_map(|p| p.files.iter().map(move |f| local::staged_path(p, f))).collect();
        {
            let layout = self.layout.clone();
            let wanted = wanted.clone();
            blocking(move || local::tidy_staging(&layout, &wanted)).await?;
        }
        // One download per distinct content, then copies for the other names.
        let mut to_fetch: BTreeMap<String, (u64, Vec<PathBuf>)> = BTreeMap::new();
        for partition in &target.partitions {
            for file in &partition.files {
                let destination = staging.join(local::staged_path(partition, file));
                let source = local.get(&file.sha256).cloned();
                let sha = file.sha256.clone();
                let size = file.size;
                let dest = destination.clone();
                let ready = blocking(move || {
                    if dest.is_file() {
                        let (hash, bytes) = local::hash_file(&dest)?;
                        if hash == sha && bytes == size {
                            return Ok(true);
                        }
                        std::fs::remove_file(&dest)?;
                    }
                    if let Some(source) = source {
                        if let Some(parent) = dest.parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        if std::fs::hard_link(&source, &dest).is_err() {
                            std::fs::copy(&source, &dest)?;
                        }
                        let (hash, bytes) = local::hash_file(&dest)?;
                        if hash == sha && bytes == size {
                            return Ok(true);
                        }
                        std::fs::remove_file(&dest)?;
                    }
                    Ok(false)
                })
                .await?;
                if !ready {
                    to_fetch.entry(file.sha256.clone()).or_insert_with(|| (file.size, Vec::new())).1.push(destination);
                }
            }
        }
        let total = to_fetch.len() as u64;
        let bytes_total: u64 = to_fetch.values().map(|(size, _)| size).sum();
        let done = AtomicU64::new(0);
        let bytes_done = AtomicU64::new(0);
        self.report("download", 0, total, 0, bytes_total);
        futures::stream::iter(to_fetch)
            .map(|(hash, (size, destinations))| {
                let (done, bytes_done) = (&done, &bytes_done);
                async move {
                    self.download(&hash, size, &destinations).await?;
                    let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                    let moved = bytes_done.fetch_add(size, Ordering::Relaxed) + size;
                    self.report("download", finished, total, moved, bytes_total);
                    Ok::<(), anyhow::Error>(())
                }
            })
            .buffer_unordered(self.concurrency)
            .try_collect::<Vec<()>>()
            .await?;
        Ok((total, bytes_total))
    }

    /// Fetches one object, checking its size and checksum before it gets its name.
    async fn download(&self, hash: &str, size: u64, destinations: &[PathBuf]) -> Result<()> {
        let key = self.remote.object_key(hash)?;
        let result = match self.remote.store().get(&key).await {
            Ok(result) => result,
            Err(object_store::Error::NotFound { .. }) => {
                return Err(SyncError::Integrity(format!(
                    "the snapshot names object {hash}, which is not in {}: the bucket is incomplete or was cleaned. \
                     The local index was not touched",
                    self.remote.location()
                ))
                .into());
            }
            Err(e) => return Err(self.remote.failed("downloading", &key, e).into()),
        };
        if result.meta.size != size {
            return Err(SyncError::Integrity(format!(
                "object {hash} has {} bytes in the bucket but the manifest says {size}: it is damaged. The local index \
                 was not touched",
                result.meta.size
            ))
            .into());
        }
        let first = &destinations[0];
        if let Some(parent) = first.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let part = first
            .with_file_name(format!("{}.part", first.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()));
        let mut file = tokio::fs::File::create(&part).await.with_context(|| format!("creating {}", part.display()))?;
        let mut hasher = Sha256::new();
        let mut stream = result.into_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| self.remote.failed("downloading", &key, e))?;
            hasher.update(&chunk);
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        file.sync_all().await?;
        drop(file);
        if hex::encode(hasher.finalize()) != hash {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(SyncError::Integrity(format!(
                "object {hash} does not match its checksum: the copy in the bucket is damaged. The local index was not touched"
            ))
            .into());
        }
        tokio::fs::rename(&part, first).await.with_context(|| format!("placing {}", first.display()))?;
        for other in &destinations[1..] {
            if let Some(parent) = other.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            tokio::fs::copy(first, other).await?;
        }
        Ok(())
    }

    // ---- history ----------------------------------------------------------------------------------

    /// The last `limit` generations, newest first.
    pub async fn history(&self, limit: usize) -> Result<Vec<HistoryEntry>> {
        let head = self.head().await?.map(|h| h.manifest.generation);
        let snapshots = self.list("snapshots").await?;
        let mut generations: Vec<u64> =
            snapshots.keys().filter_map(|name| name.strip_suffix(".json").and_then(|n| n.parse().ok())).collect();
        generations.sort_unstable_by(|a, b| b.cmp(a));
        generations.truncate(limit);
        let mut entries = Vec::new();
        for generation in generations {
            let event = self.remote.read(&self.remote.history_key(generation)).await?;
            let mut entry = match event.and_then(|(bytes, _)| serde_json::from_slice::<HistoryEntry>(&bytes).ok()) {
                Some(entry) => entry,
                // No event (an interrupted publish, or a history folder cleaned): the snapshot says it.
                None => {
                    let manifest = self.snapshot(generation).await?;
                    HistoryEntry {
                        generation,
                        parent: manifest.parent,
                        created_at: manifest.created_at.clone(),
                        origin: manifest.origin.clone(),
                        client: manifest.client.clone(),
                        files: manifest.totals().0,
                        bytes: manifest.totals().1,
                        current: false,
                    }
                }
            };
            entry.current = Some(generation) == head;
            entries.push(entry);
        }
        Ok(entries)
    }
}

fn describe_embedding(embedding: Option<&Embedding>) -> String {
    embedding.map_or_else(
        || "no embeddings (text search only)".to_owned(),
        |e| format!("`{}` with {} dimensions", e.model, e.dims),
    )
}

fn relation_phrase(relation: Relation) -> &'static str {
    match relation {
        Relation::RemoteAhead => "the remote has newer content than this machine last synced",
        Relation::Diverged => "this machine and the remote both changed since the last sync",
        _ => "this machine never synchronized with this remote and both hold an index",
    }
}

/// Every local file by content: where to copy it from instead of downloading.
fn local_file_paths(captured: &Captured) -> BTreeMap<String, PathBuf> {
    let mut paths = BTreeMap::new();
    for partition in &captured.partitions {
        for file in &partition.files {
            paths.entry(file.sha256.clone()).or_insert_with(|| captured.partition_dir(partition).join(&file.path));
        }
    }
    paths
}

fn local_hashes(partitions: &[PartitionEntry]) -> BTreeMap<String, u64> {
    partitions.iter().flat_map(|p| &p.files).map(|f| (f.sha256.clone(), f.size)).collect()
}

/// What a push would send: every object of `partitions` the remote does not have.
fn push_transfer(partitions: &[PartitionEntry], remote: &BTreeMap<String, u64>) -> Transfer {
    let mut transfer = Transfer::default();
    let mut seen = BTreeSet::new();
    for file in partitions.iter().flat_map(|p| &p.files) {
        transfer.files += 1;
        transfer.bytes += file.size;
        if !seen.insert(file.sha256.as_str()) {
            continue;
        }
        if remote.contains_key(&file.sha256) {
            transfer.objects_reused += 1;
            transfer.bytes_reused += file.size;
        } else {
            transfer.objects_transferred += 1;
            transfer.bytes_transferred += file.size;
        }
    }
    transfer
}

/// What a pull would fetch: every object of `manifest` this machine does not have.
fn pull_transfer(manifest: &Manifest, local: &BTreeMap<String, u64>) -> Transfer {
    let mut transfer = Transfer::default();
    let (files, bytes) = manifest.totals();
    transfer.files = files;
    transfer.bytes = bytes;
    for (hash, size) in manifest.objects() {
        if local.contains_key(hash) {
            transfer.objects_reused += 1;
            transfer.bytes_reused += size;
        } else {
            transfer.objects_transferred += 1;
            transfer.bytes_transferred += size;
        }
    }
    transfer
}

/// The format and embedding of an index made of `partitions`, which must agree.
fn index_info(partitions: &[PartitionEntry]) -> Result<IndexInfo, SyncError> {
    let embedding = partitions[0].embedding.clone();
    if let Some(other) = partitions.iter().find(|p| p.embedding != embedding) {
        return Err(SyncError::Incompatible(format!(
            "partitions `{}` and `{}` were embedded with different models or dimensions, so the index is not one \
             consistent snapshot: run `brok index --rebuild`",
            partitions[0].id, other.id
        )));
    }
    Ok(IndexInfo { schema_version: partitions.iter().map(|p| p.schema_version).max().unwrap_or(0), embedding })
}

/// Checks the staged files against the manifest: they all exist, nothing else is there,
/// and each partition reads as the index the manifest says it is.
fn verify_staged(staged: &std::path::Path, manifest: &Manifest) -> Result<()> {
    for partition in &manifest.partitions {
        for file in &partition.files {
            let path = staged.join(local::staged_path(partition, file));
            let (hash, size) = local::hash_file(&path).map_err(|_| {
                SyncError::Integrity(format!("{} was not downloaded: run the command again", path.display()))
            })?;
            if hash != file.sha256 || size != file.size || !is_sha256(&hash) {
                return Err(SyncError::Integrity(format!("{} does not match the manifest", path.display())).into());
            }
        }
        let dir = local::partition_dir(staged, partition);
        let stored = stored_partition(&dir)
            .map_err(|e| SyncError::Incompatible(format!("partition `{}`: {e:#}", partition.id)))?;
        if stored.version != partition.schema_version
            || stored.backend != partition.store
            || stored.embedding.map(|e| Embedding { model: e.model, dims: e.dims }) != partition.embedding
        {
            return Err(SyncError::Integrity(format!(
                "partition `{}` does not say what the manifest says about it (format, store or embedding)",
                partition.id
            ))
            .into());
        }
        check_partition(&dir).map_err(|e| SyncError::Integrity(format!("partition `{}`: {e:#}", partition.id)))?;
    }
    Ok(())
}
