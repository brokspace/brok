//! What a workspace costs on disk, which of it is left over, and removing
//! what is left over (`brok gc`).
//!
//! [`report`] only reads: it opens no index, takes no lock and deletes
//! nothing. [`collect`] deletes, and only what a report listed as left over:
//! files brok made and can make again (indexes of repositories that left the
//! workspace, replaced chunk store generations, old temporary files,
//! interrupted model downloads, model files the configuration does not use) and
//! the rebuildable folders of a workspace whose project is gone. Memories,
//! configuration, sources, shard data and Obsidian vaults are never candidates.
//!
//! Before deleting anything under `databases/`, [`collect`] takes the index
//! write lock (so it never races `brok index` or a running daemon), measures
//! again under it and removes only what is still left over. Readers that map an
//! old generation keep their mapping on Unix; on Windows such a file cannot be
//! deleted, and it is reported as in use instead.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use brok_core::config::{ModelVariant, StorageConfig};
use brok_core::{PartitionMap, Tier, Workspace, state};
use serde::{Deserialize, Serialize};

use crate::embed::ModelFiles;
use crate::index::LOCK_FILE;
use crate::partition_index::{BM25_FILE, MANIFEST_FILE};
use crate::schema::Precision;
use crate::store::arrow::{CURRENT, file_generation, live_files};

/// A temporary file younger than this may still be being written.
const TEMPORARY_AGE: Duration = Duration::from_secs(60 * 60);

/// Folders directly under the state directory and the category they count as.
/// Anything else there is `other`.
const CATEGORIES: [(&str, &str); 9] = [
    ("databases", "index"),
    ("links", "linked workspaces"),
    ("members", "member clones"),
    ("cache", "model cache"),
    ("memory", "private memory"),
    ("logs", "logs"),
    ("metrics", "metrics"),
    ("shards", "shards"),
    ("shards-data", "shard data"),
];

/// Folders brok fills itself and refills on demand: the only ones removed from
/// the state of a workspace whose project is gone. `memory/` (the person's
/// notes), `audit/` and `members/` (clones that may hold unpushed work) stay.
const REBUILDABLE: [&str; 7] = ["cache", "databases", "logs", "metrics", "run", "links", "shards"];

/// Folders under the state or the project's `.brokspace/` that hold what
/// people or shards wrote: nothing in them is ever left over.
const NOT_OURS: [&str; 4] = ["shards", "shards-data", "skills", "reports"];

/// Disk usage of one kind of data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Category {
    /// What it holds.
    pub name: String,
    /// Where it is, workspace relative.
    pub path: String,
    /// File sizes added up.
    pub bytes: u64,
    /// Number of files.
    pub files: u64,
}

/// Disk usage of one partition's index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PartitionUsage {
    /// Partition id.
    pub id: String,
    /// Its database folder, workspace relative.
    pub path: String,
    /// Everything in that folder.
    pub bytes: u64,
    /// Keyword (BM25) index.
    pub keyword_bytes: u64,
    /// File manifest.
    pub manifest_bytes: u64,
    /// Chunk store: text and vectors together.
    pub store_bytes: u64,
    /// Chunks recorded in the manifest.
    pub chunks: u64,
    /// Estimated size of the vectors inside the store (`chunks` x dimensions
    /// x 2 or 4 bytes); `None` without semantic search.
    pub vector_bytes_estimate: Option<u64>,
    /// No part of the workspace maps to this folder now.
    pub orphaned: bool,
}

/// Why something is left over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LeftoverKind {
    /// The index of a repository that is not part of the workspace now.
    OrphanedPartition,
    /// A chunk store file of a generation that was replaced.
    ReplacedGeneration,
    /// A temporary file older than an hour.
    Temporary,
    /// An embedding model download that stopped more than an hour ago.
    PartialDownload,
    /// A model, or a variant of it, the configuration does not use.
    UnusedModel,
}

/// Space that holds nothing in use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Leftover {
    /// What it is.
    pub kind: LeftoverKind,
    /// Why it looks unused.
    pub reason: String,
    /// Workspace relative path (absolute outside the workspace).
    pub path: String,
    /// Its size.
    pub bytes: u64,
    /// Where it is on disk.
    #[serde(skip)]
    pub absolute: PathBuf,
}

/// The state of a workspace whose project folder is gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AbandonedWorkspace {
    /// The workspace id.
    pub id: String,
    /// Where its project was.
    pub root: PathBuf,
    /// Its state folder, `~/.brokspace/workspaces/<id>/`.
    pub path: PathBuf,
    /// Everything in that folder.
    pub bytes: u64,
    /// What `brok gc` frees.
    pub reclaimable_bytes: u64,
    /// The folders `brok gc` removes; the whole state folder when nothing is kept.
    pub removable: Vec<String>,
    /// What stays because brok cannot make it again (memories, member clones,
    /// an Obsidian vault). Empty: the whole folder goes.
    pub kept: Vec<String>,
}

/// The embedding model folder shared by all workspaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SharedModels {
    /// Absolute path.
    pub path: PathBuf,
    /// Its size.
    pub bytes: u64,
}

/// The storage report of a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StorageReport {
    /// Everything this workspace keeps: `.brokspace/` and the shared memories.
    pub total_bytes: u64,
    /// Per kind of data; empty kinds are left out.
    pub categories: Vec<Category>,
    /// Per partition database.
    pub partitions: Vec<PartitionUsage>,
    /// Models outside the workspace, not part of the total.
    pub shared_models: Option<SharedModels>,
    /// Candidates for cleanup, largest first.
    pub leftovers: Vec<Leftover>,
    /// Sum of the leftovers.
    pub leftover_bytes: u64,
    /// States of other workspaces whose project is gone, largest first. Not
    /// part of the total.
    pub abandoned_workspaces: Vec<AbandonedWorkspace>,
    /// What `brok gc` would free: the leftovers and the rebuildable part of
    /// the abandoned workspaces.
    pub reclaimable_bytes: u64,
}

/// A storage threshold of `brok.yml` that is exceeded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Warning {
    /// The `storage.` key that sets it.
    pub key: &'static str,
    /// What was measured.
    pub bytes: u64,
    /// The threshold, in bytes.
    pub limit_bytes: u64,
}

/// Something `brok gc` removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Removed {
    /// Workspace relative path, or absolute outside the workspace.
    pub path: String,
    /// Space freed.
    pub bytes: u64,
}

/// Something `brok gc` left in place, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    /// Workspace relative path, or absolute outside the workspace.
    pub path: String,
    /// Its size.
    pub bytes: u64,
    /// Why it stays, and what to do about it.
    pub why: String,
}

/// What [`collect`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Collection {
    /// Removed, in the order of the report.
    pub removed: Vec<Removed>,
    /// Kept although listed.
    pub skipped: Vec<Skipped>,
    /// Sum of what was removed.
    pub freed_bytes: u64,
}

/// Where the data shared between workspaces lives.
#[derive(Debug, Clone, Default)]
struct Roots {
    /// `~/.brokspace/workspaces`
    workspaces: Option<PathBuf>,
    /// The shared embedding model cache.
    models: Option<PathBuf>,
}

impl Roots {
    fn of_this_machine() -> Self {
        Self { workspaces: state::workspaces_dir(), models: brok_core::user::models_dir() }
    }
}

#[derive(Debug, Deserialize)]
struct ManifestSummary {
    /// 1 for `Float32` vectors, 2 for `Float16`.
    #[serde(default)]
    version: u32,
    #[serde(default)]
    embedding: Option<Dimensions>,
    #[serde(default)]
    files: BTreeMap<String, Chunks>,
}

#[derive(Debug, Deserialize)]
struct Dimensions {
    dims: u64,
}

#[derive(Debug, Deserialize)]
struct Chunks {
    #[serde(default)]
    chunks: u64,
    /// Waiting for a vector.
    #[serde(default)]
    pending: bool,
}

/// A file below some folder: its path relative to it, and its metadata.
struct Entry {
    path: PathBuf,
    bytes: u64,
    modified: Option<SystemTime>,
}

/// Every file below `dir`. Links are not followed, and what cannot be read
/// (or disappears while we look) is left out.
fn files_below(dir: &Path) -> Vec<Entry> {
    if let Ok(metadata) = fs::symlink_metadata(dir)
        && metadata.is_file()
    {
        return vec![Entry { path: PathBuf::new(), bytes: metadata.len(), modified: metadata.modified().ok() }];
    }
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = fs::read_dir(&current) else { continue };
        for entry in entries.flatten() {
            // `DirEntry::metadata` does not follow symbolic links.
            let Ok(metadata) = entry.metadata() else { continue };
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if metadata.is_file() {
                let Ok(path) = entry.path().strip_prefix(dir).map(Path::to_path_buf) else { continue };
                files.push(Entry { path, bytes: metadata.len(), modified: metadata.modified().ok() });
            }
        }
    }
    files
}

fn size_below(dir: &Path) -> u64 {
    files_below(dir).iter().map(|f| f.bytes).sum()
}

/// Whether an Obsidian vault (a folder holding `.obsidian/`) is in `dir`.
fn holds_vault(dir: &Path) -> bool {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = fs::read_dir(&current) else { continue };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if entry.file_name() == ".obsidian" {
                    return true;
                }
                pending.push(entry.path());
            }
        }
    }
    false
}

/// `path` relative to the workspace with `/` separators.
fn shown(root: &Path, path: &Path) -> String {
    brok_core::fsutil::to_workspace_relative(root, path).unwrap_or_else(|| path.display().to_string())
}

/// A name brok gives the temporary files it renames into place.
fn is_temporary(name: &str) -> bool {
    (name.starts_with('.') && name.ends_with(".tmp")) || name.ends_with(".arrow.tmp")
}

fn older_than(modified: Option<SystemTime>, now: SystemTime, age: Duration) -> bool {
    modified.and_then(|m| now.duration_since(m).ok()).is_some_and(|elapsed| elapsed >= age)
}

/// Measures `workspace`, and finds the abandoned states of other workspaces
/// on this machine.
pub fn report(workspace: &Workspace) -> StorageReport {
    measure(workspace, &Roots::of_this_machine(), SystemTime::now())
}

/// The thresholds of `config` that `report` exceeds.
pub fn warnings(report: &StorageReport, config: &StorageConfig) -> Vec<Warning> {
    const MIB: u64 = 1024 * 1024;
    [
        ("warn_above_mb", config.warn_above_mb, report.total_bytes),
        ("warn_reclaimable_mb", config.warn_reclaimable_mb, report.reclaimable_bytes),
    ]
    .into_iter()
    .filter(|(_, limit, bytes)| *limit > 0 && *bytes > limit.saturating_mul(MIB))
    .map(|(key, limit, bytes)| Warning { key, bytes, limit_bytes: limit.saturating_mul(MIB) })
    .collect()
}

fn measure(workspace: &Workspace, roots: &Roots, now: SystemTime) -> StorageReport {
    let root = workspace.root();
    let paths = workspace.paths();
    // The machine-local state, and what the project's `.brokspace/` still holds
    // (its configuration, and folders git keeps on purpose).
    let mut bases = vec![paths.state.clone()];
    if !paths.state_in_project() {
        bases.push(paths.brokspace.clone());
    }
    let state: Vec<(PathBuf, Entry)> =
        bases.iter().flat_map(|base| files_below(base).into_iter().map(|e| (base.clone(), e))).collect();

    let mut categories: BTreeMap<(&str, PathBuf), (u64, u64)> = BTreeMap::new();
    for (base, entry) in &state {
        let first = entry.path.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned());
        let known = CATEGORIES.iter().find(|(folder, _)| first.as_deref() == Some(*folder));
        let key = match known {
            Some((folder, name)) => (*name, base.join(folder)),
            None => ("other", base.clone()),
        };
        let usage = categories.entry(key).or_default();
        usage.0 += entry.bytes;
        usage.1 += 1;
    }
    for entry in files_below(&paths.shared_memory) {
        let usage = categories.entry(("shared memory", paths.shared_memory.clone())).or_default();
        usage.0 += entry.bytes;
        usage.1 += 1;
    }
    let mut categories: Vec<Category> = categories
        .into_iter()
        .map(|((name, path), (bytes, files))| Category { name: name.into(), path: shown(root, &path), bytes, files })
        .collect();
    categories.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));

    let current = PartitionMap::discover(root, workspace.config().workspace.submodules);
    let known: BTreeSet<PathBuf> = current.iter().map(|p| p.database_dir(paths)).collect();
    let mut folders = vec![("root".to_owned(), paths.databases.join("cold"))];
    if let Some(root_partition) = current.iter().find(|p| p.tier == Tier::Cold) {
        folders[0].0.clone_from(&root_partition.id);
    }
    if let Ok(hot) = fs::read_dir(paths.databases.join("hot")) {
        for entry in hot.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
            folders.push((entry.file_name().to_string_lossy().into_owned(), entry.path()));
        }
    }
    folders.sort();

    let mut leftovers = Vec::new();
    let mut partitions = Vec::new();
    // Folders counted whole: nothing below them is listed again.
    let mut whole = Vec::new();
    for (id, dir) in folders {
        let files = files_below(&dir);
        if files.is_empty() {
            continue;
        }
        let size_of = |name: &str| files.iter().filter(|f| f.path == Path::new(name)).map(|f| f.bytes).sum::<u64>();
        let bytes = files.iter().map(|f| f.bytes).sum();
        let (keyword_bytes, manifest_bytes) = (size_of(BM25_FILE), size_of(MANIFEST_FILE));
        let manifest: Option<ManifestSummary> =
            fs::read(dir.join(MANIFEST_FILE)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let chunks = manifest.as_ref().map_or(0, |m| m.files.values().map(|f| f.chunks).sum());
        let vector_bytes_estimate = manifest.as_ref().and_then(|m| {
            let precision = if m.version >= 2 { Precision::Half } else { Precision::Single };
            let embedded: u64 = m.files.values().filter(|f| !f.pending).map(|f| f.chunks).sum();
            m.embedding.as_ref().map(|e| embedded * e.dims * precision.bytes())
        });
        let orphaned = !known.contains(&dir);
        if orphaned {
            leftovers.push(Leftover {
                kind: LeftoverKind::OrphanedPartition,
                reason: "index of a repository that is not part of the workspace now".into(),
                path: shown(root, &dir),
                bytes,
                absolute: dir.clone(),
            });
            whole.push(dir.clone());
        }
        partitions.push(PartitionUsage {
            id,
            path: shown(root, &dir),
            bytes,
            keyword_bytes,
            manifest_bytes,
            store_bytes: bytes - keyword_bytes - manifest_bytes,
            chunks,
            vector_bytes_estimate,
            orphaned,
        });
    }

    let embeddings = &workspace.config().embeddings;
    for (path, reason) in unused_models(&paths.models, &embeddings.model, embeddings.variant) {
        let bytes = size_below(&path);
        if bytes > 0 {
            let (kind, shown_path) = (LeftoverKind::UnusedModel, shown(root, &path));
            leftovers.push(Leftover { kind, reason: reason.into(), path: shown_path, bytes, absolute: path.clone() });
            whole.push(path);
        }
    }

    let mut live_generations: BTreeMap<PathBuf, Option<(u64, HashSet<String>)>> = BTreeMap::new();
    for (base, entry) in &state {
        let path = base.join(&entry.path);
        if NOT_OURS.iter().any(|folder| entry.path.starts_with(folder)) || whole.iter().any(|dir| path.starts_with(dir))
        {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        let old = older_than(entry.modified, now, TEMPORARY_AGE);
        let found = if is_temporary(name) {
            old.then_some((LeftoverKind::Temporary, "temporary file left behind"))
        } else if name.ends_with(".part") && path.starts_with(&paths.models) {
            old.then_some((LeftoverKind::PartialDownload, "model download that did not finish"))
        } else if let Some(generation) = file_generation(name) {
            let dir = path.parent().unwrap_or(base).to_path_buf();
            let live = live_generations.entry(dir.clone()).or_insert_with(|| {
                let current = fs::read_to_string(dir.join(CURRENT)).ok()?.trim().parse().ok()?;
                Some((current, live_files(&dir)?))
            });
            // A newer generation than the live one is being published.
            live.as_ref()
                .is_some_and(|(current, files): &(u64, _)| generation < *current && !files.contains(name))
                .then_some((LeftoverKind::ReplacedGeneration, "replaced chunk store file"))
        } else {
            None
        };
        if let Some((kind, reason)) = found {
            let (path_shown, bytes) = (shown(root, &path), entry.bytes);
            leftovers.push(Leftover { kind, reason: reason.into(), path: path_shown, bytes, absolute: path });
        }
    }

    let shared_dir = ModelFiles::locate(&paths.models, embeddings)
        .ok()
        .and_then(|files| files.dir.parent().map(Path::to_path_buf))
        .filter(|dir| !dir.starts_with(&paths.state) && !dir.starts_with(&paths.brokspace));
    // The shared cache: only downloads that stopped are left over there, as
    // other workspaces may use any model or variant in it.
    let mut shared_dirs: Vec<PathBuf> = roots.models.iter().chain(shared_dir.iter()).cloned().collect();
    shared_dirs.dedup();
    for dir in shared_dirs.iter().filter(|dir| !dir.starts_with(&paths.state) && !dir.starts_with(&paths.brokspace)) {
        for entry in files_below(dir) {
            let name = entry.path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if name.ends_with(".part") && older_than(entry.modified, now, TEMPORARY_AGE) {
                let path = dir.join(&entry.path);
                leftovers.push(Leftover {
                    kind: LeftoverKind::PartialDownload,
                    reason: "model download that did not finish (shared cache)".into(),
                    path: shown(root, &path),
                    bytes: entry.bytes,
                    absolute: path,
                });
            }
        }
    }
    // What is behind a link out of the project is the user's, not left over.
    leftovers.retain(|l| brok_core::fsutil::not_out_of_project(root, &l.absolute).is_ok());
    leftovers.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));

    let shared_models =
        shared_dir.map(|path| SharedModels { bytes: size_below(&path), path }).filter(|models| models.bytes > 0);

    let abandoned_workspaces = roots.workspaces.as_deref().map(|dir| abandoned(dir, &paths.state)).unwrap_or_default();
    let leftover_bytes = leftovers.iter().map(|l| l.bytes).sum::<u64>();
    StorageReport {
        total_bytes: categories.iter().map(|c| c.bytes).sum(),
        categories,
        partitions,
        shared_models,
        leftover_bytes,
        leftovers,
        reclaimable_bytes: leftover_bytes + abandoned_workspaces.iter().map(|a| a.reclaimable_bytes).sum::<u64>(),
        abandoned_workspaces,
    }
}

/// Models in this workspace's own model folder that its configuration does
/// not use: other models, and the other variant of the configured one.
fn unused_models(models: &Path, model: &str, variant: ModelVariant) -> Vec<(PathBuf, &'static str)> {
    let Ok(entries) = fs::read_dir(models) else { return Vec::new() };
    let unused_variant = match variant {
        ModelVariant::Quantized => "model.onnx",
        ModelVariant::Full => "model_quantized.onnx",
    };
    let mut found = Vec::new();
    for entry in entries.flatten().filter(|e| e.file_type().is_ok_and(|kind| kind.is_dir())) {
        if entry.file_name().to_str() == Some(model) {
            let file = entry.path().join(unused_variant);
            if file.is_file() {
                found.push((file, "model variant the configuration does not use (embeddings.variant)"));
            }
        } else {
            found.push((entry.path(), "model the configuration does not use (embeddings.model)"));
        }
    }
    found
}

/// The states under `workspaces` (other than `current`) whose project is gone.
fn abandoned(workspaces: &Path, current: &Path) -> Vec<AbandonedWorkspace> {
    let mut found: Vec<AbandonedWorkspace> = state::registered(workspaces)
        .into_iter()
        .filter(|r| r.dir != current && state::is_abandoned(&r.registration))
        .map(|r| {
            let (mut bytes, mut reclaimable_bytes) = (0, 0);
            let (mut removable, mut kept) = (Vec::new(), Vec::new());
            for entry in fs::read_dir(&r.dir).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let path = entry.path();
                let files = files_below(&path);
                let size = files.iter().map(|f| f.bytes).sum::<u64>();
                bytes += size;
                if name == state::REGISTRY_FILE {
                    continue;
                }
                if REBUILDABLE.contains(&name.as_str()) && !holds_vault(&path) {
                    reclaimable_bytes += size;
                    removable.push(name);
                } else if !files.is_empty() {
                    kept.push(name);
                }
            }
            if kept.is_empty() {
                reclaimable_bytes = bytes;
            }
            removable.sort();
            kept.sort();
            AbandonedWorkspace {
                id: r.registration.id,
                root: r.registration.root,
                path: r.dir,
                bytes,
                reclaimable_bytes,
                removable,
                kept,
            }
        })
        .filter(|a| a.reclaimable_bytes > 0 || a.kept.is_empty())
        .collect();
    found.sort_by(|a, b| b.reclaimable_bytes.cmp(&a.reclaimable_bytes).then_with(|| a.path.cmp(&b.path)));
    found
}

/// Removes what `plan` (a report shown to the person) lists as left over and
/// is still left over now. `running(pid_file)` says whether the brok whose pid
/// is in that file is alive.
///
/// Nothing under an index is removed without its write lock: while another
/// brok writes it, those entries are skipped with a hint. What cannot be
/// deleted (a file another program has open, on Windows) is skipped too.
pub fn collect(workspace: &Workspace, plan: &StorageReport, running: &dyn Fn(&Path) -> bool) -> Collection {
    collect_in(workspace, plan, &Roots::of_this_machine(), SystemTime::now(), running)
}

fn collect_in(
    workspace: &Workspace,
    plan: &StorageReport,
    roots: &Roots,
    now: SystemTime,
    running: &dyn Fn(&Path) -> bool,
) -> Collection {
    let paths = workspace.paths();
    let mut done = Collection::default();
    let index_touched = plan.leftovers.iter().any(|l| l.absolute.starts_with(&paths.databases));
    // Held until every index entry is gone.
    let lock = if index_touched { lock_index(&paths.databases) } else { Ok(None) };
    // Under the lock: a partition that came back, or a generation that is live
    // again, is no longer left over.
    let fresh = measure(workspace, roots, now);

    for leftover in &plan.leftovers {
        let skip = |why: String| Skipped { path: leftover.path.clone(), bytes: leftover.bytes, why };
        let still = fresh.leftovers.iter().find(|l| l.absolute == leftover.absolute && l.kind == leftover.kind);
        let Some(still) = still else {
            done.skipped.push(skip("changed since it was listed; run `brok gc` again".into()));
            continue;
        };
        if leftover.absolute.starts_with(&paths.databases)
            && let Err(why) = &lock
        {
            done.skipped.push(skip(why.clone()));
            continue;
        }
        match remove(&still.absolute) {
            Ok(()) => {
                done.freed_bytes += still.bytes;
                done.removed.push(Removed { path: still.path.clone(), bytes: still.bytes });
            }
            Err(why) => done.skipped.push(skip(why)),
        }
    }
    drop(lock);

    for planned in &plan.abandoned_workspaces {
        let shown_path = planned.path.display().to_string();
        let skip = |why: &str| Skipped { path: shown_path.clone(), bytes: planned.reclaimable_bytes, why: why.into() };
        let Some(now) = fresh.abandoned_workspaces.iter().find(|a| a.path == planned.path) else {
            done.skipped.push(skip("changed since it was listed; run `brok gc` again"));
            continue;
        };
        if running(&now.path.join("run").join("brok.pid")) {
            done.skipped.push(skip("a brok of that workspace is running; stop it first"));
            continue;
        }
        match lock_index(&now.path.join("databases")) {
            // Released at once: the lock file goes with the folder, and Windows
            // cannot delete a file that is open.
            Ok(lock) => drop(lock),
            Err(why) => {
                done.skipped.push(skip(&why));
                continue;
            }
        }
        let result = if now.kept.is_empty() { remove_state(&now.path) } else { remove_folders(now) };
        match result {
            Ok(()) => {
                done.freed_bytes += now.reclaimable_bytes;
                done.removed.push(Removed { path: shown_path.clone(), bytes: now.reclaimable_bytes });
            }
            Err(why) => done.skipped.push(skip(&why)),
        }
    }
    done
}

/// Takes the index write lock of `databases`, if there is an index.
fn lock_index(databases: &Path) -> Result<Option<File>, String> {
    if !databases.is_dir() {
        return Ok(None);
    }
    let path = databases.join(LOCK_FILE);
    brok_core::fsutil::not_a_link(&path).map_err(|e| format!("{} {e}", path.display()))?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => {
            Err("another brok is writing this index; run `brok stop` (or wait for `brok index`), then `brok gc`".into())
        }
        Err(TryLockError::Error(e)) => Err(format!("cannot lock {}: {e}", path.display())),
    }
}

fn remove(path: &Path) -> Result<(), String> {
    if holds_vault(path) {
        return Err("holds an Obsidian vault, which brok never deletes".into());
    }
    brok_core::fsutil::remove_all(path).map_err(|e| format!("in use or protected ({e}); try again with brok stopped"))
}

/// Removes a whole abandoned state, its `workspace.json` last, so an
/// interrupted run still knows what the folder was.
fn remove_state(dir: &Path) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        if entry.file_name() != state::REGISTRY_FILE {
            remove(&entry.path())?;
        }
    }
    remove(&dir.join(state::REGISTRY_FILE))?;
    remove(dir)
}

fn remove_folders(abandoned: &AbandonedWorkspace) -> Result<(), String> {
    abandoned.removable.iter().try_for_each(|name| remove(&abandoned.path.join(name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, bytes: usize) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![b'x'; bytes]).unwrap();
    }

    fn workspace() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".brokspace/brok.yml", 0);
        fs::write(dir.path().join(".brokspace/brok.yml"), "version: 1\n").unwrap();
        // State already in the project: the layout of brok 0.18, which keeps working.
        fs::create_dir_all(dir.path().join(".brokspace/databases")).unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();
        (dir, workspace)
    }

    /// Measured without looking at the rest of the machine.
    fn measured(workspace: &Workspace) -> StorageReport {
        measure(workspace, &Roots::default(), SystemTime::now())
    }

    /// Every file with its content, to prove nothing changed.
    fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut all: Vec<_> =
            files_below(root).into_iter().map(|f| (f.path.clone(), fs::read(root.join(f.path)).unwrap())).collect();
        all.sort();
        all
    }

    #[test]
    fn adds_up_categories_and_partitions_without_touching_anything() {
        let (dir, workspace) = workspace();
        let root = dir.path();
        let manifest = r#"{"embedding":{"model":"m","dims":768},"files":{"a.rs":{"chunks":2},"b.rs":{"chunks":1}}}"#;
        write(root, ".brokspace/databases/cold/files.json", 0);
        fs::write(root.join(".brokspace/databases/cold/files.json"), manifest).unwrap();
        write(root, ".brokspace/databases/cold/bm25.bin", 100);
        write(root, ".brokspace/databases/cold/chunks.lance/data/part", 900);
        write(root, ".brokspace/logs/brok.log", 50);
        write(root, ".brokspace-memory/decision.md", 30);
        write(root, "src/main.rs", 4_000);
        let before = snapshot(root);

        let report = measure(&workspace, &Roots::default(), SystemTime::now());

        assert_eq!(snapshot(root), before);
        let of = |name: &str| report.categories.iter().find(|c| c.name == name).map(|c| c.bytes);
        assert_eq!(of("index"), Some(manifest.len() as u64 + 1_000));
        assert_eq!((of("logs"), of("shared memory")), (Some(50), Some(30)));
        assert_eq!(report.total_bytes, report.categories.iter().map(|c| c.bytes).sum::<u64>());
        assert!(report.total_bytes < 4_000, "sources are not counted");
        let partition = &report.partitions[0];
        assert_eq!((partition.keyword_bytes, partition.store_bytes, partition.chunks), (100, 900, 3));
        assert_eq!(partition.vector_bytes_estimate, Some(3 * 768 * 4));
        assert!(!partition.orphaned);
        assert!(report.leftovers.is_empty(), "{:?}", report.leftovers);

        let half = manifest.replacen('{', r#"{"version":2,"#, 1);
        fs::write(root.join(".brokspace/databases/cold/files.json"), half).unwrap();
        assert_eq!(measured(&workspace).partitions[0].vector_bytes_estimate, Some(3 * 768 * 2));
    }

    #[test]
    fn counts_the_state_under_the_brokspace_home_and_the_project_apart() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".brokspace")).unwrap();
        fs::write(dir.path().join(".brokspace/brok.yml"), "version: 1\n").unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();
        let paths = workspace.paths();
        assert!(!paths.state_in_project(), "a new workspace keeps its state under the home");
        write(&paths.state, "databases/cold/bm25.bin", 100);
        write(&paths.state, "memory/a.md", 20);
        write(dir.path(), ".brokspace/skills/s/SKILL.md", 5);

        let report = measured(&workspace);
        let of = |name: &str| report.categories.iter().find(|c| c.name == name).map(|c| (c.bytes, c.path.clone()));
        assert_eq!(of("index").map(|i| i.0), Some(100));
        assert_eq!(of("private memory").map(|i| i.0), Some(20));
        assert!(of("index").unwrap().1.contains("databases"));
        assert!(report.categories.iter().any(|c| c.name == "other" && c.bytes >= 5), "the project's own files count");
        assert!(report.leftovers.is_empty(), "{:?}", report.leftovers);
    }

    #[test]
    fn finds_leftovers_and_leaves_live_files_alone() {
        let (dir, workspace) = workspace();
        let root = dir.path();
        write(root, ".brokspace/databases/cold/chunks-00000001.arrow", 10);
        write(root, ".brokspace/databases/cold/chunks-00000002.arrow", 20);
        write(root, ".brokspace/databases/cold/chunks-00000003.arrow", 40);
        fs::write(root.join(".brokspace/databases/cold/CURRENT"), "2").unwrap();
        write(root, ".brokspace/databases/cold/.files.json.99.tmp", 7);
        write(root, ".brokspace/databases/hot/gone/bm25.bin", 300);
        write(root, ".brokspace/databases/hot/gone/.bm25.bin.99.tmp", 5);
        write(root, ".brokspace/shards-data/other/.cache.tmp", 1_000);

        let fresh = measured(&workspace);
        let paths = |report: &StorageReport| report.leftovers.iter().map(|l| l.path.clone()).collect::<Vec<_>>();
        // A temporary file just written may be in use.
        assert_eq!(
            paths(&fresh),
            [".brokspace/databases/hot/gone", ".brokspace/databases/cold/chunks-00000001.arrow",]
        );

        let later = measure(&workspace, &Roots::default(), SystemTime::now() + TEMPORARY_AGE * 2);
        assert_eq!(
            paths(&later),
            [
                ".brokspace/databases/hot/gone",
                ".brokspace/databases/cold/chunks-00000001.arrow",
                ".brokspace/databases/cold/.files.json.99.tmp",
            ]
        );
        assert_eq!(later.leftover_bytes, 305 + 10 + 7);
        assert!(later.partitions.iter().any(|p| p.id == "gone" && p.orphaned));
    }

    #[test]
    #[cfg(unix)]
    fn links_are_not_followed() {
        let (dir, workspace) = workspace();
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "big", 10_000);
        fs::create_dir_all(dir.path().join(".brokspace/logs")).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join(".brokspace/logs/elsewhere")).unwrap();
        assert!(measured(&workspace).total_bytes < 10_000);
    }

    /// Two hours from now: every temporary file and download counts as old.
    fn later() -> SystemTime {
        SystemTime::now() + TEMPORARY_AGE * 2
    }

    fn nobody_runs(_: &Path) -> bool {
        false
    }

    /// The state of a project that was in `root` (now gone), with `files`.
    fn abandoned_state(workspaces: &Path, id: &str, root: &Path, files: &[(&str, usize)]) -> PathBuf {
        let dir = workspaces.join(id);
        fs::create_dir_all(&dir).unwrap();
        let registration = serde_json::json!({ "id": id, "root": root, "created": 0 });
        fs::write(dir.join(state::REGISTRY_FILE), registration.to_string()).unwrap();
        for (path, bytes) in files {
            write(&dir, path, *bytes);
        }
        dir
    }

    /// A workspace whose state holds one of each kind of leftover, and things
    /// that must survive.
    fn littered() -> (tempfile::TempDir, Workspace) {
        let (dir, workspace) = workspace();
        let root = dir.path();
        write(root, ".brokspace/databases/cold/chunks-00000001.arrow", 10);
        write(root, ".brokspace/databases/cold/chunks-00000002.arrow", 20);
        fs::write(root.join(".brokspace/databases/cold/CURRENT"), "2").unwrap();
        write(root, ".brokspace/databases/cold/bm25.bin", 30);
        write(root, ".brokspace/databases/cold/.files.json.99.tmp", 7);
        write(root, ".brokspace/databases/hot/gone/bm25.bin", 300);
        write(root, ".brokspace/memory/decision.md", 40);
        write(root, ".brokspace/memory/.decision.md.12.tmp", 3);
        write(root, ".brokspace/skills/mine/notes.tmp", 9);
        write(root, ".brokspace/shards-data/vault/.obsidian/app.json", 2);
        write(root, ".brokspace/cache/models/nomic-embed-text-v1.5/model_quantized.onnx", 100);
        write(root, ".brokspace/cache/models/nomic-embed-text-v1.5/model.onnx", 400);
        write(root, ".brokspace/cache/models/nomic-embed-text-v1.5/tokenizer.part", 50);
        write(root, ".brokspace/cache/models/older-model/model.onnx", 200);
        write(root, ".brokspace-memory/shared.md", 5);
        write(root, "src/main.rs", 60);
        (dir, workspace)
    }

    #[test]
    fn gc_removes_only_what_is_left_over() {
        let (dir, workspace) = littered();
        let root = dir.path();
        let plan = measure(&workspace, &Roots::default(), later());
        let kinds: BTreeSet<_> = plan.leftovers.iter().map(|l| format!("{:?}", l.kind)).collect();
        assert_eq!(
            kinds.into_iter().collect::<Vec<_>>(),
            ["OrphanedPartition", "PartialDownload", "ReplacedGeneration", "Temporary", "UnusedModel"]
        );
        assert_eq!(plan.leftover_bytes, 300 + 10 + 7 + 3 + 50 + 400 + 200);
        assert_eq!(plan.reclaimable_bytes, plan.leftover_bytes);
        let survivors: Vec<_> = snapshot(root)
            .into_iter()
            // The workspace root is canonical (`/private/var` on macOS), like the leftovers' paths.
            .filter(|(path, _)| !plan.leftovers.iter().any(|l| workspace.root().join(path).starts_with(&l.absolute)))
            .collect();

        let done = collect_in(&workspace, &plan, &Roots::default(), later(), &nobody_runs);

        assert!(done.skipped.is_empty(), "{:?}", done.skipped);
        assert_eq!(done.removed.len(), plan.leftovers.len());
        assert_eq!(done.freed_bytes, plan.leftover_bytes);
        let after: Vec<_> = snapshot(root).into_iter().filter(|(path, _)| !path.ends_with(LOCK_FILE)).collect();
        assert_eq!(after, survivors, "everything else is untouched");
        for kept in [
            ".brokspace/memory/decision.md",
            ".brokspace/skills/mine/notes.tmp",
            ".brokspace/shards-data/vault/.obsidian/app.json",
            ".brokspace/cache/models/nomic-embed-text-v1.5/model_quantized.onnx",
            ".brokspace/databases/cold/chunks-00000002.arrow",
            ".brokspace/brok.yml",
            ".brokspace-memory/shared.md",
            "src/main.rs",
        ] {
            assert!(root.join(kept).is_file(), "{kept} was removed");
        }
        assert!(measure(&workspace, &Roots::default(), later()).leftovers.is_empty());
    }

    #[test]
    fn gc_waits_for_the_index_writer() {
        let (dir, workspace) = littered();
        let plan = measure(&workspace, &Roots::default(), later());
        let writer = lock_index(&workspace.paths().databases).unwrap().expect("the index exists");

        let done = collect_in(&workspace, &plan, &Roots::default(), later(), &nobody_runs);

        let databases = workspace.paths().databases.clone();
        let index_items = plan.leftovers.iter().filter(|l| l.absolute.starts_with(&databases)).count();
        assert_eq!(done.skipped.len(), index_items);
        assert!(done.skipped.iter().all(|s| s.why.contains("brok stop")), "{:?}", done.skipped);
        assert!(dir.path().join(".brokspace/databases/hot/gone/bm25.bin").is_file());
        assert!(!dir.path().join(".brokspace/cache/models/older-model").exists(), "the rest goes");

        drop(writer);
        let again = measure(&workspace, &Roots::default(), later());
        let done = collect_in(&workspace, &again, &Roots::default(), later(), &nobody_runs);
        assert_eq!((done.removed.len(), done.skipped.len()), (index_items, 0));
        assert!(!dir.path().join(".brokspace/databases/hot/gone").exists());
    }

    #[test]
    fn gc_skips_what_changed_since_the_plan() {
        let (dir, workspace) = littered();
        // Listed as old two hours from now, but removed right now: still fresh.
        let plan = measure(&workspace, &Roots::default(), later());
        let done = collect_in(&workspace, &plan, &Roots::default(), SystemTime::now(), &nobody_runs);
        let skipped: Vec<_> = done.skipped.iter().map(|s| s.path.as_str()).collect();
        assert!(skipped.contains(&".brokspace/databases/cold/.files.json.99.tmp"), "{skipped:?}");
        assert!(dir.path().join(".brokspace/databases/cold/.files.json.99.tmp").is_file());
        assert!(done.skipped.iter().all(|s| s.why.contains("changed")));
    }

    #[test]
    fn gc_clears_workspaces_whose_project_is_gone_and_keeps_their_memories() {
        let (_dir, workspace) = workspace();
        let home = tempfile::tempdir().unwrap();
        let workspaces = home.path().join("workspaces");
        let projects = tempfile::tempdir().unwrap();
        let gone = |name: &str| projects.path().join(name);
        let empty = abandoned_state(&workspaces, "aaaaaaaaaaaa", &gone("a"), &[("databases/cold/bm25.bin", 100)]);
        let noted = abandoned_state(
            &workspaces,
            "bbbbbbbbbbbb",
            &gone("b"),
            &[("databases/cold/bm25.bin", 200), ("logs/brok.log", 10), ("memory/note.md", 5)],
        );
        let vault = abandoned_state(&workspaces, "cccccccccccc", &gone("c"), &[("cache/v/.obsidian/x.json", 1)]);
        let running = abandoned_state(&workspaces, "dddddddddddd", &gone("d"), &[("run/brok.pid", 3)]);
        fs::create_dir_all(projects.path().join("e")).unwrap();
        let alive = abandoned_state(&workspaces, "eeeeeeeeeeee", &projects.path().join("e"), &[("databases/x", 9)]);
        let roots = Roots { workspaces: Some(workspaces.clone()), models: None };

        let plan = measure(&workspace, &roots, SystemTime::now());
        let found: Vec<_> = plan.abandoned_workspaces.iter().map(|a| a.id.as_str()).collect();
        // A vault in the state is all there is to `c`: nothing to free there.
        assert_eq!(found, ["bbbbbbbbbbbb", "aaaaaaaaaaaa", "dddddddddddd"]);
        let of = |id: &str| plan.abandoned_workspaces.iter().find(|a| a.id == id).unwrap();
        assert_eq!(
            (of("bbbbbbbbbbbb").reclaimable_bytes, of("bbbbbbbbbbbb").kept.clone()),
            (210, vec!["memory".into()])
        );
        assert!(of("aaaaaaaaaaaa").kept.is_empty());
        assert_eq!(plan.total_bytes, measured(&workspace).total_bytes, "other workspaces are not in the total");

        let pid_of_d = running.join("run").join("brok.pid");
        let done = collect_in(&workspace, &plan, &roots, SystemTime::now(), &|pid| pid == pid_of_d);

        assert!(!empty.exists(), "nothing worth keeping: the whole folder goes");
        assert!(noted.join("memory/note.md").is_file() && noted.join(state::REGISTRY_FILE).is_file());
        assert!(!noted.join("databases").exists() && !noted.join("logs").exists());
        assert!(vault.join("cache/v/.obsidian/x.json").is_file());
        assert!(running.join("run/brok.pid").is_file());
        assert!(alive.join("databases/x").is_file(), "a project that exists is never touched");
        let skipped: Vec<_> = done.skipped.iter().map(|s| s.why.as_str()).collect();
        assert_eq!(skipped, ["a brok of that workspace is running; stop it first"]);
    }

    #[test]
    fn thresholds_warn_only_above_their_limit() {
        let (dir, workspace) = workspace();
        write(dir.path(), ".brokspace/databases/hot/gone/bm25.bin", 3 * 1024 * 1024);
        let report = measured(&workspace);
        let keys = |config: &StorageConfig| warnings(&report, config).into_iter().map(|w| w.key).collect::<Vec<_>>();
        assert!(keys(&StorageConfig::default()).is_empty());
        assert_eq!(
            keys(&StorageConfig { warn_above_mb: 2, warn_reclaimable_mb: 2 }),
            ["warn_above_mb", "warn_reclaimable_mb"]
        );
        assert!(keys(&StorageConfig { warn_above_mb: 0, warn_reclaimable_mb: 4 }).is_empty(), "0 is off");
    }
}
