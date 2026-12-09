//! Where a workspace keeps its machine-local state.
//!
//! A project's `.brokspace/` holds only what describes the project: `brok.yml`,
//! `skills/`, `local.yml` and a small `id` file. Everything brok generates on
//! this machine (indexes, caches, memories, metrics, logs, runtime files,
//! installed shards, clones of linked workspaces and members) lives under the
//! user's Brokspace home, next to the state of every other project:
//!
//! ```text
//! ~/.brokspace/                     (`$BROKSPACE_HOME` overrides it)
//! └── workspaces/
//!     └── <id>/                     the id is in <project>/.brokspace/id
//!         ├── workspace.json        which project this is (written last)
//!         ├── cache/  databases/  logs/  memory/  metrics/  run/
//!         └── shards/  links/  members/  audit/
//! ```
//!
//! Nothing changes for a workspace until it is migrated: while its state is
//! still in the project, brok keeps using it there (the previous layout), so an
//! update never loses or hides data. [`migrate`] moves it, and
//! [`adopt`] gives a project without state its place straight away.
//!
//! What is in a project's `.brokspace/` may have come with the project, so
//! [`migrate`] takes nothing for the user's own by where it is: it follows no
//! link out of the folders it moves, it moves only what git says is none of the
//! repository's files, and the memories it moves say that they came from a
//! project folder, which keeps them from counting as confirmed.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::fsutil::write_atomic;
use crate::workspace::WorkspacePaths;

/// Overrides the Brokspace home directory (default `~/.brokspace`).
pub const HOME_ENV: &str = "BROKSPACE_HOME";
/// Set to anything to leave state where it is (no automatic migration).
pub const NO_MIGRATE_ENV: &str = "BROKSPACE_NO_MIGRATE";
/// File of the project's `.brokspace/` holding the workspace id.
pub const ID_FILE: &str = "id";
/// Marker inside a workspace's state directory; written once the state is there.
pub const REGISTRY_FILE: &str = "workspace.json";

/// Folders of the project's `.brokspace/` that are machine-local state.
pub const MOVED: [&str; 10] =
    ["cache", "databases", "logs", "memory", "metrics", "run", "shards", "links", "members", "audit"];

const LOCK_FILE: &str = ".migrating";

/// The Brokspace home: `$BROKSPACE_HOME`, else `~/.brokspace`.
pub fn home() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(dir) = tests::HOME_OF_THIS_TEST.with(|home| home.borrow().clone()) {
        return Some(dir);
    }
    match std::env::var_os(HOME_ENV) {
        Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir)),
        _ => dirs::home_dir().map(|home| home.join(".brokspace")),
    }
}

/// Directory holding one folder per workspace.
pub fn workspaces_dir() -> Option<PathBuf> {
    home().map(|home| home.join("workspaces"))
}

/// What `workspace.json` records about a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registration {
    /// The workspace id.
    pub id: String,
    /// Absolute root of the project this state belongs to.
    pub root: PathBuf,
    /// Seconds since the epoch when the state directory was created.
    pub created: u64,
    /// Folders that stay in the project because git tracks them (a team
    /// committed its shards, say). Recorded when the state was migrated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned: Vec<String>,
}

/// Where a migrated workspace keeps its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    /// `~/.brokspace/workspaces/<id>/`
    pub dir: PathBuf,
    /// Folders that stay in the project.
    pub pinned: Vec<String>,
}

/// A state directory under the home and what its `workspace.json` records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    /// `<workspaces>/<id>/`
    pub dir: PathBuf,
    /// Its `workspace.json`.
    pub registration: Registration,
}

/// Every state directory in `workspaces` whose `workspace.json` can be read
/// and names it. A folder without one is still being created or migrated, and
/// is left out.
pub fn registered(workspaces: &Path) -> Vec<Registered> {
    let Ok(entries) = std::fs::read_dir(workspaces) else { return Vec::new() };
    let mut found: Vec<Registered> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let dir = entry.path();
            let registration = read_registration(&dir)?;
            let named = entry.file_name().to_str() == Some(registration.id.as_str());
            (named && valid_id(&registration.id) && !dir.join(LOCK_FILE).exists())
                .then_some(Registered { dir, registration })
        })
        .collect();
    found.sort_by(|a, b| a.dir.cmp(&b.dir));
    found
}

/// Whether the project a state belongs to is gone: its recorded root does not
/// exist, while the folder that held it does. A root on a disk that is not
/// mounted now (its parent is missing too) does not count.
pub fn is_abandoned(registration: &Registration) -> bool {
    let root = &registration.root;
    root.is_absolute()
        && std::fs::symlink_metadata(root).is_err()
        && root.parent().is_some_and(|parent| parent.as_os_str().len() > 1 && parent.is_dir())
}

/// A new workspace id: a lowercase letter followed by 23 base-36 characters
/// (the shape of a cuid2: random, not guessable, safe in a file name).
pub fn new_id() -> String {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).expect("the OS random number generator is unavailable");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    // The clock only varies the stream; the randomness is what makes it unique.
    let mut id = String::with_capacity(24);
    let letters = b"abcdefghijklmnopqrstuvwxyz";
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    id.push(letters[usize::from(bytes[0] ^ (now as u8)) % letters.len()] as char);
    for byte in &bytes[1..] {
        id.push(digits[usize::from(*byte) % digits.len()] as char);
    }
    id
}

/// Whether `id` is a value brok wrote: letters and digits, so it can never
/// leave the workspaces directory.
fn valid_id(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// The workspace id recorded in `<project>/.brokspace/id`.
pub fn read_id(project: &Path) -> Option<String> {
    let id = std::fs::read_to_string(project.join(ID_FILE)).ok()?.trim().to_owned();
    valid_id(&id).then_some(id)
}

fn read_registration(dir: &Path) -> Option<Registration> {
    serde_json::from_slice(&std::fs::read(dir.join(REGISTRY_FILE)).ok()?).ok()
}

fn write_registration(dir: &Path, registration: &Registration) -> Result<()> {
    let json = serde_json::to_vec_pretty(registration).map_err(|e| CoreError::Config(e.to_string()))?;
    write_atomic(&dir.join(REGISTRY_FILE), &json)
}

/// Whether the project keeps `name` in git on purpose: a `.gitignore` rule that
/// opts the folder in (`!/memory/`), or, for the index, a `.gitignore` that
/// no longer ignores `databases/` (what `brok setup sync` with Git LFS does).
/// Such a folder stays in the project, where git sees it.
pub fn pinned(project: &Path, name: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(project.join(".gitignore")) else { return false };
    let rules: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
    let opted_in = rules.iter().any(|rule| {
        let rule = rule.strip_prefix('!').map(|r| r.trim_start_matches("**/").trim_start_matches('/'));
        rule.is_some_and(|r| r.trim_end_matches("**").trim_end_matches('/') == name)
    });
    if opted_in {
        return true;
    }
    name == "databases"
        && !rules.is_empty()
        && !rules.iter().any(|rule| matches!(*rule, "databases/" | "/databases/" | "/databases" | "databases" | "*"))
        && project.join("databases").is_dir()
}

/// The folders of the project's `.brokspace/` that hold private data, with
/// what they hold. The runtime ones hold the token of the running brok and what
/// it logged, which no one wants in a commit either.
pub(crate) const PRIVATE_STATE: [(&str, &str); 8] = [
    ("memory", "private memories"),
    ("metrics", "usage metrics"),
    ("links", "clones and indexes of linked workspaces"),
    ("members", "clones and indexes of members"),
    ("run", "runtime files (the session token and process id)"),
    ("logs", "logs"),
    ("audit", "audit log"),
    ("reports", "bug reports"),
];

/// The folders of `.brokspace/` that brok uses where the project is, and that a
/// repository can therefore commit as a link.
const IN_PROJECT: [&str; 12] = [
    "cache",
    "databases",
    "logs",
    "memory",
    "metrics",
    "run",
    "shards",
    "links",
    "members",
    "audit",
    "shards-data",
    "reports",
];

/// Whether the link at `path` leads out of the project at `root`: where it
/// goes, or, when nothing is there yet, where its text says.
fn link_leaves(root: &Path, path: &Path) -> bool {
    let Ok(root) = std::fs::canonicalize(root) else { return true };
    if let Ok(real) = std::fs::canonicalize(path) {
        return !real.starts_with(root);
    }
    // Dangling: brok would create what it points to.
    let (Ok(target), Some(parent)) = (std::fs::read_link(path), path.parent()) else { return true };
    let mut at = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    for component in target.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => at.push(part),
            Component::ParentDir => {
                at.pop();
            }
            Component::RootDir | Component::Prefix(_) => at = PathBuf::from(component.as_os_str()),
        }
    }
    !at.starts_with(root)
}

/// The folders of the project's `.brokspace/` that are links leading out of the
/// project and that git tracks: the repository put them there, and what brok
/// writes in them (its runtime files, logs, reports, indexes) would land
/// wherever the repository chose, and what it removes from them would go too.
/// brok does not use such a folder. A link the user made themselves is not
/// tracked (the folder is ignored), so it stays as it is. Nothing is reported
/// when there is no repository or git does not answer, since nothing can then
/// tell the two apart.
pub fn committed_links(root: &Path, project: &Path) -> Vec<&'static str> {
    let leaving: Vec<&'static str> = IN_PROJECT
        .into_iter()
        .filter(|name| {
            let path = project.join(name);
            std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) && link_leaves(root, &path)
        })
        .collect();
    if leaving.is_empty() || crate::git::work_tree(root).is_none() {
        return Vec::new();
    }
    let specs: Vec<String> = leaving.iter().map(|name| format!("{}/{name}", crate::workspace::BROKSPACE_DIR)).collect();
    let mut args = vec!["ls-files", "-s", "-z", "--"];
    args.extend(specs.iter().map(String::as_str));
    let Ok(listed) = crate::git::query(root, &args) else { return Vec::new() };
    leaving
        .into_iter()
        .filter(|name| {
            let tail = format!("\t{}/{name}", crate::workspace::BROKSPACE_DIR);
            listed.split('\0').any(|entry| entry.starts_with("120000 ") && entry.ends_with(&tail))
        })
        .collect()
}

/// The project's own `.brokspace/<name>/`, when the user has not agreed
/// (`brok trust`) to private files being kept there for git to commit. What a
/// repository's `.gitignore` or its committed files say is not that agreement.
pub(crate) fn unapproved_folder(paths: &WorkspacePaths, name: &str) -> Option<PathBuf> {
    let folder = paths.root.join(crate::workspace::BROKSPACE_DIR).join(name);
    let approved = paths.trust.as_ref().is_some_and(|trust| trust.folder(&paths.root, &folder.to_string_lossy()));
    (!approved).then_some(folder)
}

/// The private data the repository wants in its working tree, where git would
/// commit it, that the user has not agreed to: what it is and the folder.
pub fn unapproved_private(paths: &WorkspacePaths) -> Vec<(&'static str, String)> {
    let project = paths.root.join(crate::workspace::BROKSPACE_DIR);
    let located = locate(&paths.root, &project);
    PRIVATE_STATE
        .into_iter()
        .filter_map(|(name, what)| {
            let folder =
                unapproved_folder(paths, name).filter(|_| !paths.foreign_links.iter().any(|link| link == name))?;
            let asked = if name == "memory" {
                paths.memory == folder
                    && (crate::git::would_commit(&folder.join("new-memory.md")) || tracks_any(&paths.root, &folder))
            } else {
                located.as_ref().is_some_and(|l| pinned(&project, name) || l.pinned.iter().any(|p| p == name))
            };
            asked.then(|| (what, folder.to_string_lossy().into_owned()))
        })
        .collect()
}

/// Whether git tracks anything at `path`.
fn tracks_any(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else { return false };
    let relative = relative.to_string_lossy().replace('\\', "/");
    crate::git::work_tree(root).is_some()
        && crate::git::query(root, &["ls-files", "--", &relative]).is_ok_and(|files| !files.is_empty())
}

/// The folders of `project` that still hold state to move, in [`MOVED`] order.
///
/// A link the repository committed is no state: brok does not use it, move it
/// or keep it (see [`committed_links`]).
pub fn legacy_entries(project: &Path) -> Vec<&'static str> {
    let committed = project.parent().map(|root| committed_links(root, project)).unwrap_or_default();
    MOVED
        .into_iter()
        .filter(|name| project.join(name).exists() && !pinned(project, name) && !committed.contains(name))
        .collect()
}

/// The state directory of the workspace at `root`, when its state has been
/// moved there (or was created there). `None` means the project's own
/// `.brokspace/` is still the home of its state.
pub fn locate(root: &Path, project: &Path) -> Option<Located> {
    let id = read_id(project)?;
    let dir = workspaces_dir()?.join(&id);
    let registration = read_registration(&dir)?;
    (registration.id == id && same_path(&registration.root, root))
        .then_some(Located { dir, pinned: registration.pinned })
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || (std::fs::canonicalize(a).ok().zip(std::fs::canonicalize(b).ok())).is_some_and(|(a, b)| a == b)
}

/// What [`prepare`] found out about a project's identity.
struct Identity {
    id: String,
    dir: PathBuf,
}

/// Reads or creates the id of the project and picks the state directory for
/// it. A copied project (same id, other root that still exists) gets an id of
/// its own; a moved one (old root gone) keeps its state and records the new
/// root.
fn prepare(root: &Path, project: &Path) -> Result<Identity> {
    let workspaces = workspaces_dir().ok_or_else(|| CoreError::Config("cannot locate the home directory".into()))?;
    let mut id = read_id(project);
    if let Some(known) = &id
        && let Some(registration) = read_registration(&workspaces.join(known))
        && !same_path(&registration.root, root)
        && registration.root.join(crate::workspace::BROKSPACE_DIR).join(ID_FILE).is_file()
    {
        id = None;
    }
    let id = match id {
        Some(id) => id,
        None => {
            let id = new_id();
            write_atomic(&project.join(ID_FILE), format!("{id}\n").as_bytes())?;
            // The id belongs to this clone: keep it out of git, even in older workspaces.
            let _ = crate::init::protect_private_files(project);
            id
        }
    };
    Ok(Identity { dir: workspaces.join(&id), id })
}

fn register(root: &Path, identity: &Identity, pinned: Vec<String>) -> Result<()> {
    std::fs::create_dir_all(&identity.dir).map_err(|e| CoreError::io(&identity.dir, e))?;
    let created = read_registration(&identity.dir).map_or_else(
        || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
        |r| r.created,
    );
    write_registration(
        &identity.dir,
        &Registration { id: identity.id.clone(), root: root.to_path_buf(), created, pinned },
    )
}

/// Gives a project that has no state yet its place under the home. Does
/// nothing (returns `None`) when the project still holds state of the previous
/// layout (that needs [`migrate`]), when there is no home directory, or when
/// the files cannot be written; brok then keeps using the project's
/// `.brokspace/`.
pub fn adopt(root: &Path, project: &Path) -> Option<PathBuf> {
    if let Some(located) = locate(root, project) {
        return Some(located.dir);
    }
    if !project.is_dir() || !legacy_entries(project).is_empty() {
        return None;
    }
    let identity = prepare(root, project).ok()?;
    register(root, &identity, Vec::new()).ok()?;
    Some(identity.dir)
}

/// What [`migrate`] did, or would do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Migration {
    /// The new state directory.
    pub dir: PathBuf,
    /// Folders moved.
    pub moved: Vec<String>,
    /// Folders left in the project on purpose: git keeps them.
    pub kept: Vec<String>,
    /// Ids of the moved memories that were marked as coming from the project
    /// folder (`brok memory confirm` accepts one).
    pub marked: Vec<String>,
}

/// Whether `root` is in a git repository, which can tell brok which files of
/// `.brokspace/` came with the project. In a folder without one (an unpacked
/// download, say) nothing can, so brok moves nothing out of it unless the user
/// asks (`brok migrate`).
pub fn in_repository(root: &Path) -> bool {
    crate::git::work_tree(root).is_some()
}

fn not_moved(path: &Path, why: &str) -> CoreError {
    CoreError::Config(format!("nothing was moved: {} {why}", path.display()))
}

/// Fails unless `parent` holds a folder of exactly this `name` that is no link.
/// A file system that ignores case also answers to `.Brokspace`, which is not
/// what git was asked about.
fn real_folder(parent: &Path, name: &str) -> Result<()> {
    let path = parent.join(name);
    if !std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(not_moved(&path, "is not a folder (brok does not move through links)"));
    }
    let mut entries = std::fs::read_dir(parent).map_err(|e| CoreError::io(parent, e))?;
    if !entries.any(|entry| entry.is_ok_and(|entry| entry.file_name() == name)) {
        return Err(not_moved(&path, "is on disk under another spelling of its name"));
    }
    Ok(())
}

/// Every file and link under `dir`, without following a link.
fn files_and_links(dir: &Path, found: &mut Vec<(PathBuf, bool)>) -> Result<()> {
    for entry in std::fs::read_dir(dir).map_err(|e| CoreError::io(dir, e))? {
        let entry = entry.map_err(|e| CoreError::io(dir, e))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| CoreError::io(&path, e))?;
        if kind.is_dir() {
            files_and_links(&path, found)?;
        } else if kind.is_file() || kind.is_symlink() {
            found.push((path, kind.is_symlink()));
        }
    }
    Ok(())
}

/// Whether the link at `link`, under `folder`, still leads to the same place
/// under it once the folder is somewhere else.
fn stays_inside(folder: &Path, link: &Path) -> bool {
    let (Ok(target), Ok(below)) = (std::fs::read_link(link), link.strip_prefix(folder)) else { return false };
    let mut depth = below.components().count().saturating_sub(1);
    for component in target.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(_) => depth += 1,
            Component::ParentDir if depth > 0 => depth -= 1,
            _ => return false,
        }
    }
    // And where the system really goes, through the other links on the way.
    std::fs::canonicalize(link)
        .ok()
        .zip(std::fs::canonicalize(folder).ok())
        .is_some_and(|(real, folder)| real.starts_with(folder))
}

/// `path` under `root` as git writes it.
fn as_git_writes(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative.iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// Whether git keeps files of `.brokspace/<name>/`. When it keeps none, it has
/// to name every file there as untracked: a submodule or another spelling of a
/// tracked name would otherwise pass for the user's own. Fails when git does
/// not answer.
fn tracked(root: &Path, name: &str, files: &[(PathBuf, bool)]) -> Result<bool> {
    if !in_repository(root) {
        return Ok(false);
    }
    let folder = format!("{}/{name}", crate::workspace::BROKSPACE_DIR);
    if !crate::git::query(root, &["ls-files", "-z", "--cached", "--", &folder])?.is_empty() {
        return Ok(true);
    }
    // Names as they are on disk, which macOS would otherwise rewrite.
    let others =
        crate::git::query(root, &["-c", "core.precomposeunicode=false", "ls-files", "-z", "--others", "--", &folder])?;
    // A repository inside the folder is named as a whole, with a final `/`.
    let (whole, single): (HashSet<&str>, HashSet<&str>) =
        others.split('\0').filter(|path| !path.is_empty()).partition(|path| path.ends_with('/'));
    for (path, _) in files {
        let written = as_git_writes(root, path);
        let named = single.contains(written.as_str())
            || written.match_indices('/').any(|(end, _)| whole.contains(&written[..=end]));
        if !named {
            return Err(not_moved(path, "is not a file git calls untracked (a submodule, perhaps)"));
        }
    }
    Ok(false)
}

/// Moves the state of the workspace at `root` from `<project>` to the home.
///
/// Safe to repeat and to interrupt: each folder is moved whole (a rename, or a
/// copy to a temporary name that is renamed when complete and only then
/// removed from the project), and `workspace.json`, which makes brok use the
/// new place, is written last. Until then brok keeps reading the project.
/// With `dry_run` nothing is changed.
///
/// It fails, and moves nothing, when `.brokspace/` or one of the folders is a
/// link or holds a link that leads elsewhere, or when git cannot say what is in
/// the repository. The caller decides about a folder that is not
/// [in a repository](in_repository).
pub fn migrate(root: &Path, project: &Path, dry_run: bool) -> Result<Migration> {
    real_folder(root, crate::workspace::BROKSPACE_DIR)?;
    let mut kept: Vec<String> =
        MOVED.into_iter().filter(|n| project.join(n).exists() && pinned(project, n)).map(str::to_owned).collect();
    let mut entries = Vec::new();
    for name in legacy_entries(project) {
        let folder = project.join(name);
        let mut files = Vec::new();
        if std::fs::symlink_metadata(&folder).is_ok_and(|metadata| metadata.is_dir()) {
            files_and_links(&folder, &mut files)?;
        }
        // What git tracks stays: a team that committed its shards or memories shares them that way.
        if tracked(root, name, &files)? {
            kept.push(name.to_owned());
            continue;
        }
        real_folder(project, name)?;
        // brok makes no link among memories, and one could be read as a memory under another name.
        if let Some((link, _)) =
            files.iter().find(|(path, link)| *link && (name == "memory" || !stays_inside(&folder, path)))
        {
            return Err(not_moved(link, "is a link brok does not move: remove it, then `brok migrate`"));
        }
        entries.push(name);
    }
    if dry_run {
        let id = read_id(project);
        let dir = workspaces_dir().zip(id).map(|(w, id)| w.join(id)).unwrap_or_default();
        let moved = entries.iter().map(|s| (*s).to_owned()).collect();
        return Ok(Migration { dir, moved, kept, marked: Vec::new() });
    }
    let identity = prepare(root, project)?;
    std::fs::create_dir_all(&identity.dir).map_err(|e| CoreError::io(&identity.dir, e))?;
    let _lock = Lock::take(&identity.dir)?;
    // Before anything moves: no memory is ever in the home without its mark, and
    // one that cannot be marked leaves the workspace as it was.
    let marked = if entries.contains(&"memory") && !identity.dir.join("memory").exists() {
        crate::memory::mark_from_project(&project.join("memory"))?
    } else {
        Vec::new()
    };
    let mut moved = Vec::new();
    for name in entries {
        let source = project.join(name);
        let target = identity.dir.join(name);
        if name == "run" {
            // Sockets, tokens and pid files of a daemon that is not running.
            remove_path(&source)?;
            continue;
        }
        if target.exists() {
            // A previous run finished this folder and was interrupted before
            // removing the original: the copy is complete, so this is a leftover.
            remove_path(&source)?;
        } else {
            move_dir(&source, &target)?;
        }
        moved.push(name.to_owned());
    }
    register(root, &identity, kept.clone())?;
    Ok(Migration { dir: identity.dir, moved, kept, marked })
}

/// Held while a migration runs, so two commands never move the same folders.
struct Lock(PathBuf);

impl Lock {
    fn take(dir: &Path) -> Result<Self> {
        let path = dir.join(LOCK_FILE);
        for _ in 0..2 {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_none_or(|age| age > std::time::Duration::from_secs(600));
                    if !stale {
                        return Err(CoreError::Config("another brok is moving this workspace's state".into()));
                    }
                    let _ = std::fs::remove_file(&path);
                }
                Err(e) => return Err(CoreError::io(&path, e)),
            }
        }
        Err(CoreError::Config("cannot lock the workspace state for migration".into()))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn remove_path(path: &Path) -> Result<()> {
    let result = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(_) => Ok(()),
    };
    result.map_err(|e| CoreError::io(path, e))
}

/// Moves a folder (and its contents) to `target`: a rename when both are on one disk, else a copy that only
/// becomes `target` once complete.
pub fn move_dir(source: &Path, target: &Path) -> Result<()> {
    if std::fs::rename(source, target).is_ok() {
        return Ok(());
    }
    let partial = target.with_extension("migrating");
    remove_path(&partial)?;
    copy_tree(source, &partial)?;
    std::fs::rename(&partial, target).map_err(|e| CoreError::io(target, e))?;
    remove_path(source)
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).map_err(|e| CoreError::io(to, e))?;
    for entry in std::fs::read_dir(from).map_err(|e| CoreError::io(from, e))? {
        let entry = entry.map_err(|e| CoreError::io(from, e))?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(|e| CoreError::io(&source, e))?;
        if kind.is_dir() {
            copy_tree(&source, &target)?;
        } else if kind.is_symlink() {
            copy_link(&source, &target)?;
        } else {
            std::fs::copy(&source, &target).map_err(|e| CoreError::io(&source, e))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_link(source: &Path, target: &Path) -> Result<()> {
    let destination = std::fs::read_link(source).map_err(|e| CoreError::io(source, e))?;
    std::os::unix::fs::symlink(destination, target).map_err(|e| CoreError::io(target, e))
}

#[cfg(not(unix))]
fn copy_link(source: &Path, target: &Path) -> Result<()> {
    std::fs::copy(source, target).map(|_| ()).map_err(|e| CoreError::io(source, e))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    thread_local! {
        /// Each test runs on its own thread and has a home of its own.
        pub(super) static HOME_OF_THIS_TEST: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    struct Home {
        dir: tempfile::TempDir,
    }

    fn home() -> Home {
        let dir = tempfile::tempdir().unwrap();
        HOME_OF_THIS_TEST.with(|home| *home.borrow_mut() = Some(dir.path().to_path_buf()));
        Home { dir }
    }

    fn project(root: &Path) -> PathBuf {
        let project = root.join(".brokspace");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("brok.yml"), "version: 1\n").unwrap();
        project
    }

    #[test]
    fn ids_are_cuid_shaped_and_unique() {
        let (a, b) = (new_id(), new_id());
        assert_eq!(a.len(), 24);
        assert!(a.as_bytes()[0].is_ascii_lowercase());
        assert!(valid_id(&a) && a != b);
    }

    #[test]
    fn a_project_without_state_is_adopted() {
        let home = home();
        let root = tempfile::tempdir().unwrap();
        let project = project(root.path());
        assert_eq!(locate(root.path(), &project), None);
        let dir = adopt(root.path(), &project).unwrap();
        assert!(dir.starts_with(home.dir.path().join("workspaces")));
        assert_eq!(read_id(&project).unwrap(), dir.file_name().unwrap().to_string_lossy());
        assert_eq!(locate(root.path(), &project).map(|l| l.dir), Some(dir));
    }

    #[test]
    fn a_project_with_state_is_left_alone_until_migrated() {
        let _home = home();
        let root = tempfile::tempdir().unwrap();
        let project = project(root.path());
        std::fs::create_dir_all(project.join("databases/cold")).unwrap();
        std::fs::write(project.join("databases/cold/a"), "index").unwrap();
        assert_eq!(adopt(root.path(), &project), None);
        assert_eq!(locate(root.path(), &project), None);
        assert!(project.join("databases/cold/a").is_file());
    }

    #[test]
    fn migrating_moves_state_and_keeps_the_project_clean() {
        let _home = home();
        let root = tempfile::tempdir().unwrap();
        let project = project(root.path());
        for (dir, file) in [("databases", "x"), ("memory", "m.md"), ("shards", "shards.lock"), ("run", "brok.pid")] {
            std::fs::create_dir_all(project.join(dir)).unwrap();
            std::fs::write(project.join(dir).join(file), dir).unwrap();
        }
        std::fs::create_dir_all(project.join("skills/a")).unwrap();

        let dry = migrate(root.path(), &project, true).unwrap();
        assert_eq!(dry.moved, ["databases", "memory", "run", "shards"]);
        assert!(project.join("databases/x").exists(), "a dry run changes nothing");

        let report = migrate(root.path(), &project, false).unwrap();
        assert_eq!(report.moved, ["databases", "memory", "shards"], "the run folder is discarded, not moved");
        let memory = std::fs::read_to_string(report.dir.join("memory/m.md")).unwrap();
        assert_eq!(memory, "---\nbrok_origin: repository\nbrok_schema: 1\n---\nmemory");
        assert_eq!(report.marked, ["m"]);
        assert_eq!(std::fs::read_to_string(report.dir.join("databases/x")).unwrap(), "databases");
        assert!(!report.dir.join("run").exists() && !project.join("run").exists());
        for gone in ["databases", "memory", "shards"] {
            assert!(!project.join(gone).exists(), "{gone} is still in the project");
        }
        assert!(project.join("skills/a").is_dir() && project.join("brok.yml").is_file());
        assert_eq!(locate(root.path(), &project).map(|l| l.dir), Some(report.dir.clone()));
        assert!(migrate(root.path(), &project, false).unwrap().moved.is_empty(), "repeating does nothing");
    }

    #[test]
    fn an_interrupted_migration_loses_nothing() {
        let _home = home();
        let root = tempfile::tempdir().unwrap();
        let project = project(root.path());
        std::fs::create_dir_all(project.join("memory")).unwrap();
        std::fs::write(project.join("memory/a.md"), "a").unwrap();
        // A previous run copied the folder, then stopped before removing the original.
        let id = new_id();
        std::fs::write(project.join(ID_FILE), &id).unwrap();
        let target = workspaces_dir().unwrap().join(&id).join("memory");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("a.md"), "a").unwrap();
        assert_eq!(locate(root.path(), &project), None, "not registered yet: still the project's");

        let report = migrate(root.path(), &project, false).unwrap();
        assert_eq!(report.moved, ["memory"]);
        assert!(!project.join("memory").exists());
        assert_eq!(std::fs::read_to_string(report.dir.join("memory/a.md")).unwrap(), "a");
    }

    #[test]
    fn folders_git_keeps_on_purpose_stay() {
        let _home = home();
        let root = tempfile::tempdir().unwrap();
        let project = project(root.path());
        std::fs::write(project.join(".gitignore"), "cache/\n/metrics/\n!/memory/\n").unwrap();
        for dir in ["memory", "databases", "metrics"] {
            std::fs::create_dir_all(project.join(dir)).unwrap();
        }
        // `databases/` is not ignored any more: versioned with Git LFS.
        assert!(pinned(&project, "memory") && pinned(&project, "databases") && !pinned(&project, "metrics"));
        let report = migrate(root.path(), &project, false).unwrap();
        assert_eq!(report.moved, ["metrics"]);
        assert_eq!(report.kept, ["databases", "memory"]);
        assert!(project.join("memory").is_dir() && project.join("databases").is_dir());
    }

    #[test]
    fn folders_a_team_committed_stay_where_git_has_them() {
        let _home = home();
        let root = tempfile::tempdir().unwrap();
        crate::git::run(root.path(), &["init", "-q"]).unwrap();
        let project = project(root.path());
        for dir in ["shards", "memory"] {
            std::fs::create_dir_all(project.join(dir)).unwrap();
            std::fs::write(project.join(dir).join("file"), dir).unwrap();
        }
        crate::git::run(root.path(), &["add", "-f", ".brokspace/shards"]).unwrap();

        let report = migrate(root.path(), &project, false).unwrap();
        assert_eq!(
            (report.moved.as_slice(), report.kept.as_slice()),
            (&["memory".to_owned()][..], &["shards".to_owned()][..])
        );
        assert!(project.join("shards/file").is_file() && !project.join("memory").exists());
        let located = locate(root.path(), &project).unwrap();
        assert_eq!(located.pinned, ["shards"]);
        // The paths follow: shards in the project, memory in the home.
        let paths = crate::workspace::WorkspacePaths::new(root.path());
        assert_eq!(paths.shards, project.join("shards"));
        assert!(paths.memory.starts_with(&located.dir));
    }

    #[test]
    fn only_a_folder_of_the_exact_name_is_moved() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("Memory")).unwrap();
        std::fs::write(root.path().join("logs"), "a file").unwrap();
        assert!(real_folder(root.path(), "Memory").is_ok());
        // Not there where case counts, another spelling where it does not.
        for name in ["memory", "logs"] {
            assert!(real_folder(root.path(), name).is_err(), "{name}");
        }
    }

    #[test]
    fn a_copied_project_gets_its_own_state() {
        let _home = home();
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let one = project(first.path());
        let a = adopt(first.path(), &one).unwrap();
        let two = project(second.path());
        std::fs::copy(one.join(ID_FILE), two.join(ID_FILE)).unwrap();
        let b = adopt(second.path(), &two).unwrap();
        assert_ne!(a, b);
        assert_eq!(locate(first.path(), &one).map(|l| l.dir), Some(a));
    }

    #[test]
    fn a_moved_project_keeps_its_state() {
        let _home = home();
        let parent = tempfile::tempdir().unwrap();
        let old = parent.path().join("old");
        std::fs::create_dir_all(&old).unwrap();
        let project_old = project(&old);
        let dir = adopt(&old, &project_old).unwrap();
        std::fs::write(dir.join("marker"), "x").unwrap();
        let new = parent.path().join("new");
        std::fs::rename(&old, &new).unwrap();
        let moved = migrate(&new, &new.join(".brokspace"), false).unwrap();
        assert_eq!(moved.dir, dir);
        assert_eq!(locate(&new, &new.join(".brokspace")).map(|l| l.dir), Some(dir.clone()));
        assert!(dir.join("marker").is_file());
    }

    #[test]
    fn finds_the_states_of_projects_that_are_gone() {
        let home = home();
        let projects = tempfile::tempdir().unwrap();
        let (kept, gone) = (projects.path().join("kept"), projects.path().join("gone"));
        for root in [&kept, &gone] {
            assert!(adopt(root, &project(root)).is_some());
        }
        std::fs::remove_dir_all(&gone).unwrap();
        // Half made: no workspace.json yet.
        std::fs::create_dir_all(home.dir.path().join("workspaces/abcdefghijkl")).unwrap();

        let all = registered(&workspaces_dir().unwrap());
        assert_eq!(all.len(), 2);
        let abandoned: Vec<_> = all.iter().filter(|r| is_abandoned(&r.registration)).collect();
        assert_eq!(abandoned.len(), 1);
        assert_eq!(abandoned[0].registration.root, gone);

        // On a disk that is not there now.
        let unmounted = Registration {
            id: "x".repeat(24),
            root: projects.path().join("no-disk/project"),
            created: 0,
            pinned: Vec::new(),
        };
        assert!(!is_abandoned(&unmounted));
    }
}
