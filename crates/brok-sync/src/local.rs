//! The local side: a consistent copy of the index to upload, a place to stage
//! what is downloaded, and the activation that replaces the index with it.
//!
//! ```text
//! <state>/databases/            the live index (what `brok run` and `brok search` use)
//! <state>/cache/sync/
//! ├── state.json                the generation this machine last pushed or pulled
//! ├── export/                   push: hard links (or copies) of the index, made under its write lock
//! ├── staging/                  pull: the snapshot being downloaded, verified file by file
//! ├── previous/                 activation: what the live index was, until the swap is complete
//! ├── activation.json           activation journal: present only while a swap is in progress
//! └── backup-<time>/            the replaced index, kept when it held changes nobody else has
//! ```
//!
//! Only `databases/cold` and `databases/hot/*` are ever read or written. The
//! write lock `databases/.lock` is never moved, copied or uploaded.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use brok_index::{StoredPartition, check_partition, stored_partition};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::SyncError;
use crate::manifest::{Embedding, FileEntry, PartitionEntry, is_partition_id, is_safe_relative};

const LOCK_NAME: &str = ".lock";

/// Where the index is and where sync keeps its own files.
#[derive(Debug, Clone)]
pub struct Layout {
    /// `<state>/databases`.
    pub databases: PathBuf,
    /// `<state>/cache/sync`.
    pub work: PathBuf,
}

impl Layout {
    fn state_file(&self) -> PathBuf {
        self.work.join("state.json")
    }
    fn journal_file(&self) -> PathBuf {
        self.work.join("activation.json")
    }
    /// Where a pull downloads to.
    pub fn staging(&self) -> PathBuf {
        self.work.join("staging")
    }
    fn export(&self) -> PathBuf {
        self.work.join("export")
    }
    fn previous(&self) -> PathBuf {
        self.work.join("previous")
    }
}

/// What this machine knows about its last synchronization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// Bucket, prefix and workspace the generation is a generation of.
    pub remote: String,
    /// The generation last pushed or pulled.
    pub generation: u64,
    /// The content of the index at that moment (see [`crate::manifest::tree_digest`]).
    pub digest: String,
    /// When (RFC 3339).
    pub at: String,
}

impl State {
    /// The recorded state, `None` when there is none or it cannot be read
    /// (which makes brok cautious, never bold).
    pub fn load(layout: &Layout) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(layout.state_file()).ok()?).ok()
    }

    /// Records the state, atomically.
    pub fn save(&self, layout: &Layout) -> Result<()> {
        brok_core::fsutil::write_atomic(&layout.state_file(), &serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}

/// The index write lock, held for as long as the value lives.
pub struct IndexLock {
    _file: File,
}

/// Takes the write lock of the index: while it is held no brok writes the
/// index, so the files do not change under a copy or a swap.
pub fn lock(layout: &Layout) -> Result<IndexLock, SyncError> {
    brok_index::lock_databases(&layout.databases).map(|file| IndexLock { _file: file }).map_err(|e| {
        let message = format!("{e:#}");
        if message.contains("another brok process") {
            SyncError::Busy(
                "a brok process is writing the index, so it cannot be copied or replaced safely right now: stop \
                 `brok run` (`brok stop`) or wait for `brok index` to finish, then run this again"
                    .into(),
            )
        } else {
            SyncError::Config(format!("cannot lock the index: {message}"))
        }
    })
}

/// A local index described like a snapshot.
#[derive(Debug)]
pub struct Captured {
    /// Its partitions and files, with checksums.
    pub partitions: Vec<PartitionEntry>,
    /// Where the files can be read from (the export, or the live index).
    pub root: PathBuf,
    /// What was left out and why.
    pub notes: Vec<String>,
}

impl Captured {
    /// Folder of a partition's files.
    pub fn partition_dir(&self, partition: &PartitionEntry) -> PathBuf {
        partition_dir(&self.root, partition)
    }
}

/// Folder of `partition` under `root` (`cold` or `hot/<id>`).
pub fn partition_dir(root: &Path, partition: &PartitionEntry) -> PathBuf {
    if partition.tier == "cold" { root.join("cold") } else { root.join("hot").join(&partition.id) }
}

/// Describes the index in `layout.databases`. The caller holds the write lock.
/// With `export`, every file is also linked (or copied) into a folder of its
/// own and hashed there, so what is uploaded is exactly what was described
/// even if a writer starts the moment the lock is released.
///
/// `sources` says where the sources of each partition are, by id, for the manifest.
pub fn capture(layout: &Layout, sources: &BTreeMap<String, String>, export: bool) -> Result<Captured> {
    let root = if export {
        let folder = layout.export();
        brok_core::fsutil::remove_all(&folder)?;
        std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
        folder
    } else {
        layout.databases.clone()
    };
    let mut notes = Vec::new();
    let mut partitions = Vec::new();
    for (tier, id, dir) in partition_dirs(&layout.databases)? {
        if !dir.join("files.json").is_file() {
            notes.push(format!("partition `{id}` has no saved index yet (run `brok index`): left out"));
            continue;
        }
        let stored = stored_partition(&dir).with_context(|| format!("partition `{id}`"))?;
        let mut files = Vec::new();
        collect(&dir, &dir, &mut files)?;
        let target = if tier == "cold" { root.join("cold") } else { root.join("hot").join(&id) };
        let mut entries = Vec::with_capacity(files.len());
        for (relative, source) in files {
            let from = if export {
                let to = target.join(&relative);
                link_or_copy(&source, &to)?;
                to
            } else {
                source
            };
            let (sha256, size) = hash_file(&from)?;
            entries.push(FileEntry { path: relative, sha256, size });
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        let StoredPartition { version, backend, embedding } = stored;
        let partition = PartitionEntry {
            path: sources.get(&id).cloned().unwrap_or_default(),
            id,
            tier: tier.into(),
            store: backend,
            schema_version: version,
            embedding: embedding.map(|e| Embedding { model: e.model, dims: e.dims }),
            files: entries,
        };
        if export {
            check_partition(&partition_dir(&root, &partition))
                .map_err(|e| SyncError::Integrity(format!("the index is incomplete, so it is not synced: {e:#}")))?;
        }
        partitions.push(partition);
    }
    partitions.sort_by(|a, b| (a.tier != "cold", &a.id).cmp(&(b.tier != "cold", &b.id)));
    Ok(Captured { partitions, root, notes })
}

/// `(tier, id, folder)` of every partition folder under `databases`.
fn partition_dirs(databases: &Path) -> Result<Vec<(&'static str, String, PathBuf)>> {
    let mut found = Vec::new();
    let cold = databases.join("cold");
    if cold.is_dir() {
        brok_core::fsutil::refuse_link(&cold)?;
        found.push(("cold", "root".to_owned(), cold));
    }
    let hot = databases.join("hot");
    if hot.is_dir() {
        brok_core::fsutil::refuse_link(&hot)?;
        for (path, is_dir) in brok_core::fsutil::read_dir_without_links(&hot)? {
            let id = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if is_dir && is_partition_id(&id) && id != "root" {
                found.push(("hot", id, path));
            }
        }
    }
    found.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(found)
}

/// Every regular file under `dir`, as (path relative to `base`, absolute path).
fn collect(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    for (path, is_dir) in brok_core::fsutil::read_dir_without_links(dir)? {
        if is_dir {
            collect(base, &path, out)?;
            continue;
        }
        let relative = path.strip_prefix(base).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        let name = relative.rsplit('/').next().unwrap_or(&relative);
        // What a writer was in the middle of (see `write_atomic` and the Arrow store).
        if name.ends_with(".tmp") || name == LOCK_NAME {
            continue;
        }
        if brok_core::fsutil::is_credential_file(&relative) {
            return Err(SyncError::Integrity(format!(
                "`{relative}` looks like a credential file and is never synchronized: remove it from the index folder"
            ))
            .into());
        }
        if !is_safe_relative(&relative) {
            return Err(SyncError::Integrity(format!(
                "`{relative}` has a name that cannot be synchronized safely (letters, digits and . _ - = + @ ~ only)"
            ))
            .into());
        }
        out.push((relative, path));
    }
    Ok(())
}

fn link_or_copy(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    // Every file of the index is written once and then replaced by renaming, never
    // changed in place, so a link keeps the content that was there under the lock.
    if std::fs::hard_link(from, to).is_err() {
        std::fs::copy(from, to).with_context(|| format!("copying {}", from.display()))?;
    }
    Ok(())
}

/// SHA-256 (lowercase hex) and size of a file, read in pieces.
pub fn hash_file(path: &Path) -> Result<(String, u64)> {
    let mut file = File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let read = file.read(&mut buffer).with_context(|| format!("reading {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((hex::encode(hasher.finalize()), size))
}

/// Removes the export once the upload is over (or failed).
pub fn discard_export(layout: &Layout) {
    let _ = brok_core::fsutil::remove_all(&layout.export());
}

/// Removes everything from the staging folder that is not part of `wanted`
/// (paths relative to staging), including half-written `.part` files, and
/// empty folders. A folder from another snapshot is dropped whole.
pub fn tidy_staging(layout: &Layout, wanted: &BTreeSet<String>) -> Result<()> {
    let staging = layout.staging();
    std::fs::create_dir_all(&staging).with_context(|| format!("creating {}", staging.display()))?;
    fn walk(base: &Path, dir: &Path, wanted: &BTreeSet<String>) -> Result<()> {
        for (path, is_dir) in brok_core::fsutil::read_dir_without_links(dir)? {
            if is_dir {
                walk(base, &path, wanted)?;
                if std::fs::read_dir(&path).is_ok_and(|mut entries| entries.next().is_none()) {
                    let _ = std::fs::remove_dir(&path);
                }
            } else {
                let relative = path.strip_prefix(base).unwrap_or(&path).to_string_lossy().replace('\\', "/");
                if !wanted.contains(&relative) {
                    brok_core::fsutil::remove_all(&path)?;
                }
            }
        }
        Ok(())
    }
    // A link planted in the staging folder is not followed: it is removed.
    match walk(&staging, &staging, wanted) {
        Ok(()) => Ok(()),
        Err(_) => {
            brok_core::fsutil::remove_all(&staging)?;
            std::fs::create_dir_all(&staging)?;
            Ok(())
        }
    }
}

/// Where a file of `partition` goes in the staging folder, relative to it.
pub fn staged_path(partition: &PartitionEntry, file: &FileEntry) -> String {
    let base = if partition.tier == "cold" { "cold".to_owned() } else { format!("hot/{}", partition.id) };
    format!("{base}/{}", file.path)
}

/// The journal of an activation in progress.
#[derive(Debug, Serialize, Deserialize)]
struct Journal {
    generation: u64,
    digest: String,
    /// Names the swap moves into `databases/`.
    new_entries: Vec<String>,
    /// Whether the replaced index is kept as a backup when the swap is complete.
    keep_backup: bool,
}

/// What an activation left.
#[derive(Debug, Default)]
pub struct Activated {
    /// Where the replaced index was kept, when it held changes that exist nowhere else.
    pub backup: Option<PathBuf>,
}

fn top_entries(dir: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    if dir.is_dir() {
        for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if name != LOCK_NAME {
                names.push(name);
            }
        }
    }
    names.sort();
    Ok(names)
}

fn move_path(from: &Path, to: &Path) -> Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    if from.is_dir() {
        // A rename, or a copy that only becomes `to` once complete.
        brok_core::state::move_dir(from, to)?;
    } else {
        std::fs::copy(from, to).with_context(|| format!("moving {}", from.display()))?;
        std::fs::remove_file(from)?;
    }
    Ok(())
}

/// Replaces the index with the staged snapshot. The caller holds the write lock.
///
/// The old index is moved aside, not deleted, and the new one moved in; the
/// journal says how to undo it, and `state` is recorded last. Until `state`
/// is on disk the swap counts as not done: [`recover`] puts the old index back.
pub fn activate(layout: &Layout, generation: u64, digest: &str, keep_backup: bool, state: &State) -> Result<Activated> {
    let staging = layout.staging();
    let previous = layout.previous();
    let new_entries = top_entries(&staging)?;
    brok_core::fsutil::remove_all(&previous)?;
    std::fs::create_dir_all(&previous).with_context(|| format!("creating {}", previous.display()))?;
    let journal = Journal { generation, digest: digest.to_owned(), new_entries: new_entries.clone(), keep_backup };
    brok_core::fsutil::write_atomic(&layout.journal_file(), &serde_json::to_vec_pretty(&journal)?)?;

    let swap = || -> Result<()> {
        for name in top_entries(&layout.databases)? {
            move_path(&layout.databases.join(&name), &previous.join(&name))?;
        }
        for name in &new_entries {
            move_path(&staging.join(name), &layout.databases.join(name))?;
        }
        state.save(layout)
    };
    if let Err(error) = swap() {
        // Put the old index back before reporting: the person is left where they were.
        if let Err(again) = roll_back(layout, &journal) {
            return Err(error.context(format!(
                "the swap failed and could not be undone ({again:#}); the previous index is in {}",
                previous.display()
            )));
        }
        return Err(error.context("the snapshot was not activated and the previous index is back in place"));
    }
    Ok(finish(layout, &journal))
}

/// Puts the previous index back: removes what the swap moved in, restores
/// what it moved out, drops the half-finished staging.
fn roll_back(layout: &Layout, journal: &Journal) -> Result<()> {
    let previous = layout.previous();
    let staging = layout.staging();
    for name in &journal.new_entries {
        // An entry that left staging is the new one; one still there is not in `databases` yet,
        // and an entry of that name in `databases` is the old index.
        if !staging.join(name).exists() {
            brok_core::fsutil::remove_all(&layout.databases.join(name))?;
        }
    }
    // What a copy across disks left half done.
    for name in top_entries(&layout.databases)? {
        if name.ends_with(".migrating") {
            brok_core::fsutil::remove_all(&layout.databases.join(&name))?;
        }
    }
    for name in top_entries(&previous)? {
        if name.ends_with(".migrating") {
            brok_core::fsutil::remove_all(&previous.join(&name))?;
            continue;
        }
        let target = layout.databases.join(&name);
        if target.exists() {
            // Never replace a complete entry with what a failed move may have left in `previous`.
            brok_core::fsutil::remove_all(&previous.join(&name))?;
        } else {
            move_path(&previous.join(&name), &target)?;
        }
    }
    brok_core::fsutil::remove_all(&previous)?;
    let _ = std::fs::remove_file(layout.journal_file());
    Ok(())
}

/// The swap is complete: the journal goes, the old index is kept or removed.
fn finish(layout: &Layout, journal: &Journal) -> Activated {
    let _ = std::fs::remove_file(layout.journal_file());
    let previous = layout.previous();
    let mut activated = Activated::default();
    if journal.keep_backup && previous.is_dir() {
        let stamp = brok_core::memory::now_rfc3339().replace(':', "");
        let backup = layout.work.join(format!("backup-{stamp}"));
        if move_path(&previous, &backup).is_ok() {
            activated.backup = Some(backup);
        }
    } else {
        let _ = brok_core::fsutil::remove_all(&previous);
    }
    let _ = brok_core::fsutil::remove_all(&layout.staging());
    activated
}

/// Finishes or undoes an activation that was interrupted (the process was
/// killed, the machine lost power). Returns what it did, `None` when there was nothing to do.
/// The caller holds the write lock.
pub fn recover(layout: &Layout) -> Result<Option<String>> {
    let Ok(bytes) = std::fs::read(layout.journal_file()) else { return Ok(None) };
    let Ok(journal) = serde_json::from_slice::<Journal>(&bytes) else {
        // Not ours, or damaged: leave the index alone and let the person look.
        return Err(SyncError::Integrity(format!(
            "{} is damaged: the index may be half replaced; the previous index, if any, is in {}",
            layout.journal_file().display(),
            layout.previous().display()
        ))
        .into());
    };
    let done = State::load(layout)
        .is_some_and(|state| state.generation == journal.generation && state.digest == journal.digest);
    if done {
        finish(layout, &journal);
        return Ok(Some(format!("finished the interrupted activation of generation {}", journal.generation)));
    }
    roll_back(layout, &journal)?;
    brok_core::fsutil::remove_all(&layout.staging())?;
    Ok(Some(format!(
        "an earlier pull of generation {} was interrupted while replacing the index: the previous index was put back",
        journal.generation
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> (tempfile::TempDir, Layout) {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout { databases: dir.path().join("databases"), work: dir.path().join("cache/sync") };
        std::fs::create_dir_all(layout.databases.join("cold")).unwrap();
        std::fs::write(layout.databases.join("cold/files.json"), "old").unwrap();
        std::fs::write(layout.databases.join(LOCK_NAME), "").unwrap();
        std::fs::create_dir_all(layout.staging().join("cold")).unwrap();
        std::fs::write(layout.staging().join("cold/files.json"), "new").unwrap();
        (dir, layout)
    }

    fn state(generation: u64) -> State {
        State { remote: "r".into(), generation, digest: "d".into(), at: String::new() }
    }

    fn read(layout: &Layout) -> String {
        std::fs::read_to_string(layout.databases.join("cold/files.json")).unwrap()
    }

    fn journal(layout: &Layout, keep_backup: bool) {
        let journal = Journal { generation: 2, digest: "d".into(), new_entries: vec!["cold".into()], keep_backup };
        std::fs::create_dir_all(layout.previous()).unwrap();
        std::fs::write(layout.journal_file(), serde_json::to_vec(&journal).unwrap()).unwrap();
    }

    #[test]
    fn activation_replaces_the_index_and_leaves_the_lock_and_no_trace() {
        let (_dir, layout) = layout();
        let activated = activate(&layout, 2, "d", false, &state(2)).unwrap();
        assert!(activated.backup.is_none());
        assert_eq!(read(&layout), "new");
        assert!(layout.databases.join(LOCK_NAME).is_file(), "the lock file never moves");
        assert!(!layout.previous().exists() && !layout.staging().exists() && !layout.journal_file().exists());
        assert_eq!(State::load(&layout), Some(state(2)));
    }

    #[test]
    fn a_replaced_index_with_changes_is_kept_as_a_backup() {
        let (_dir, layout) = layout();
        let activated = activate(&layout, 2, "d", true, &state(2)).unwrap();
        let backup = activated.backup.unwrap();
        assert_eq!(std::fs::read_to_string(backup.join("cold/files.json")).unwrap(), "old");
        assert_eq!(read(&layout), "new");
    }

    #[test]
    fn a_crash_after_the_old_index_was_moved_aside_puts_it_back() {
        let (_dir, layout) = layout();
        journal(&layout, false);
        std::fs::rename(layout.databases.join("cold"), layout.previous().join("cold")).unwrap();
        // Power lost here: no index in place, the new one still staged.
        let said = recover(&layout).unwrap().unwrap();
        assert!(said.contains("previous index was put back"), "{said}");
        assert_eq!(read(&layout), "old");
        assert!(!layout.staging().exists() && !layout.previous().exists() && !layout.journal_file().exists());
        assert!(recover(&layout).unwrap().is_none(), "nothing left to do");
    }

    #[test]
    fn a_crash_before_the_state_was_recorded_goes_back_too() {
        let (_dir, layout) = layout();
        journal(&layout, false);
        std::fs::rename(layout.databases.join("cold"), layout.previous().join("cold")).unwrap();
        std::fs::rename(layout.staging().join("cold"), layout.databases.join("cold")).unwrap();
        // The new index is in place but the record still says the old generation.
        state(1).save(&layout).unwrap();
        recover(&layout).unwrap().unwrap();
        assert_eq!(read(&layout), "old");
        assert_eq!(State::load(&layout), Some(state(1)));
    }

    #[test]
    fn a_crash_after_the_state_was_recorded_goes_forward() {
        let (_dir, layout) = layout();
        journal(&layout, false);
        std::fs::rename(layout.databases.join("cold"), layout.previous().join("cold")).unwrap();
        std::fs::rename(layout.staging().join("cold"), layout.databases.join("cold")).unwrap();
        state(2).save(&layout).unwrap();
        let said = recover(&layout).unwrap().unwrap();
        assert!(said.contains("finished"), "{said}");
        assert_eq!(read(&layout), "new");
        assert!(!layout.previous().exists() && !layout.journal_file().exists());
    }

    #[test]
    fn a_damaged_journal_touches_nothing() {
        let (_dir, layout) = layout();
        std::fs::create_dir_all(&layout.work).unwrap();
        std::fs::write(layout.journal_file(), "not json").unwrap();
        assert!(recover(&layout).is_err());
        assert_eq!(read(&layout), "old");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_inside_the_index_is_never_followed() {
        let (dir, layout) = layout();
        std::fs::write(layout.databases.join("cold/bm25.bin"), "x").unwrap();
        std::fs::write(
            layout.databases.join("cold/files.json"),
            r#"{"version":4,"backend":"arrow","embedding":null,"files":{}}"#,
        )
        .unwrap();
        let outside = dir.path().join("outside");
        std::fs::write(&outside, "secret").unwrap();
        std::os::unix::fs::symlink(&outside, layout.databases.join("cold/link")).unwrap();
        let error = capture(&layout, &BTreeMap::new(), false).unwrap_err();
        assert!(format!("{error:#}").contains("link"), "{error:#}");
    }

    #[test]
    fn staging_keeps_only_what_the_snapshot_wants() {
        let (_dir, layout) = layout();
        std::fs::write(layout.staging().join("cold/stale.arrow"), "x").unwrap();
        std::fs::write(layout.staging().join("cold/seg.arrow.part"), "half").unwrap();
        std::fs::create_dir_all(layout.staging().join("hot/other")).unwrap();
        std::fs::write(layout.staging().join("hot/other/f"), "x").unwrap();
        tidy_staging(&layout, &BTreeSet::from(["cold/files.json".to_owned()])).unwrap();
        assert!(layout.staging().join("cold/files.json").is_file());
        assert!(!layout.staging().join("cold/stale.arrow").exists());
        assert!(!layout.staging().join("cold/seg.arrow.part").exists());
        assert!(!layout.staging().join("hot").exists(), "empty folders go");
    }
}
