//! Workspace discovery and the directory layout.

use std::path::{Path, PathBuf};

use brok_sdk::Endpoint;

use crate::config::BrokConfig;
use crate::error::{CoreError, Result};
use crate::isolation::Isolation;
use crate::state;
use crate::trust::Trust;

/// Name of the per-workspace state directory.
pub const BROKSPACE_DIR: &str = ".brokspace";
/// Name of the configuration file inside [`BROKSPACE_DIR`].
pub const CONFIG_FILE: &str = "brok.yml";
/// Folder of shared memories at the workspace root, meant to be committed.
pub const SHARED_MEMORY_DIR: &str = ".brokspace-memory";

/// Every well-known location of a workspace.
///
/// The project keeps only what describes it; what brok generates on this
/// machine lives in the user's Brokspace home (see [`crate::state`]):
///
/// ```text
/// <project>/.brokspace/            ~/.brokspace/workspaces/<id>/
/// ├── brok.yml        config       ├── cache/models/   ONNX weights and tokenizers
/// ├── skills/         project      ├── databases/      cold/ and hot/<id>/ indexes
/// ├── local.yml       this machine ├── memory/         private memories (Markdown)
/// ├── id              workspace id ├── metrics/        local usage metrics
/// ├── shards-data/    shard files  ├── links/ members/ clones and indexes
/// └── reports/        bug reports  ├── shards/         installed shards + shards.lock
///                                  ├── run/  logs/  audit/
/// ```
///
/// A workspace whose state has not been migrated yet keeps all of it in
/// `<project>/.brokspace/`, as before: every field below then points there.
/// Shared memories live outside both, in `.brokspace-memory/` at the root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePaths {
    /// Workspace root (the directory containing `.brokspace/`).
    pub root: PathBuf,
    /// `<project>/.brokspace/`: configuration, skills, `local.yml`, `id`.
    pub brokspace: PathBuf,
    /// Where the machine-local state is: `~/.brokspace/workspaces/<id>/`, or
    /// `brokspace` while it has not been migrated.
    pub state: PathBuf,
    /// `.brokspace/brok.yml`
    pub config_file: PathBuf,
    /// `<state>/cache/`
    pub cache: PathBuf,
    /// `<state>/cache/models/`
    pub models: PathBuf,
    /// `<state>/databases/`
    pub databases: PathBuf,
    /// `<state>/shards/`
    pub shards: PathBuf,
    /// `<state>/run/`
    pub run: PathBuf,
    /// `<state>/logs/`
    pub logs: PathBuf,
    /// `<state>/memory/`
    pub memory: PathBuf,
    /// `<state>/links/`
    pub links: PathBuf,
    /// `<state>/members/`
    pub members: PathBuf,
    /// `<state>/metrics/`
    pub metrics: PathBuf,
    /// `<state>/audit/`
    pub audit: PathBuf,
    /// `.brokspace-memory/` at the workspace root.
    pub shared_memory: PathBuf,
    /// The user's record of what this workspace may read outside its root.
    pub trust: Option<Trust>,
    /// Folders of `.brokspace/` that are links the repository committed, leading
    /// out of the project: brok does not use them (see [`state::committed_links`]).
    pub foreign_links: Vec<String>,
}

impl WorkspacePaths {
    /// Computes the layout for a workspace root, without touching the disk
    /// beyond reading what says where the state is.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let project = root.join(BROKSPACE_DIR);
        let located = state::locate(&root, &project);
        let mut paths = Self::with_state(root, located.as_ref().map_or_else(|| project.clone(), |l| l.dir.clone()));
        paths.foreign_links = state::committed_links(&paths.root, &project).into_iter().map(str::to_owned).collect();
        if let Some(located) = &located {
            // Only the configuration (and what git keeps on purpose) stays in the project.
            paths.config_file = project.join(CONFIG_FILE);
            paths.brokspace = project.clone();
            let private: Vec<&str> = ["metrics", "links", "members", "run", "logs", "audit"]
                .into_iter()
                .filter(|name| state::unapproved_folder(&paths, name).is_some())
                .collect();
            for (name, field) in [
                ("databases", &mut paths.databases),
                ("memory", &mut paths.memory),
                ("metrics", &mut paths.metrics),
                ("shards", &mut paths.shards),
                ("links", &mut paths.links),
                ("members", &mut paths.members),
                ("audit", &mut paths.audit),
                ("logs", &mut paths.logs),
                ("run", &mut paths.run),
            ] {
                // A repository does not get private files into its working tree by
                // saying so. Memories are still read there; writing is checked
                // (see `MemoryDirs`).
                if !private.contains(&name)
                    && !paths.foreign_links.iter().any(|link| link == name)
                    && (state::pinned(&project, name) || located.pinned.iter().any(|p| p == name))
                {
                    *field = project.join(name);
                }
            }
        }
        paths
    }

    /// The layout of sources in `root` whose state lives in `state` instead
    /// of `root/.brokspace` (linked workspaces without a Brokspace of their own).
    pub fn with_state(root: impl Into<PathBuf>, state: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let brokspace = state.into();
        Self {
            config_file: brokspace.join(CONFIG_FILE),
            cache: brokspace.join("cache"),
            models: brokspace.join("cache").join("models"),
            databases: brokspace.join("databases"),
            shards: brokspace.join("shards"),
            run: brokspace.join("run"),
            logs: brokspace.join("logs"),
            memory: brokspace.join("memory"),
            links: brokspace.join("links"),
            members: brokspace.join("members"),
            metrics: brokspace.join("metrics"),
            audit: brokspace.join("audit"),
            shared_memory: root.join(SHARED_MEMORY_DIR),
            state: brokspace.clone(),
            brokspace,
            root,
            trust: Trust::user(),
            foreign_links: Vec::new(),
        }
    }

    /// Whether brok may clone `url`: a repository on another machine, or a
    /// local one the user agreed to. A path that looks inside the project may
    /// lead anywhere through a symbolic link, so it is asked about too.
    pub fn may_clone(&self, url: &str) -> bool {
        crate::trust::is_remote_git(url) || self.trust.as_ref().is_some_and(|trust| trust.folder(&self.root, url))
    }

    /// Whether brok may read the folder `source`: inside the project, or one
    /// the user agreed to.
    pub fn may_read(&self, source: &str) -> bool {
        self.contains(Path::new(source)) || self.approved(source)
    }

    /// Whether `dir`, an absolute and resolved path, is inside the project.
    pub fn contains(&self, dir: &Path) -> bool {
        let root = dunce_canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        dir.is_absolute() && !dir.components().any(|c| c == std::path::Component::ParentDir) && dir.starts_with(root)
    }

    /// Whether the user agreed to the folder `source` for this workspace.
    pub fn approved(&self, source: &str) -> bool {
        self.trust.as_ref().is_some_and(|trust| trust.folder(&self.root, source))
    }

    /// Whether the machine-local state is still inside the project's `.brokspace/`.
    pub fn state_in_project(&self) -> bool {
        self.state == self.brokspace
    }

    /// Fails when the state is in the project and a folder of it is a link the
    /// repository committed that leads out of the project. With the state under
    /// the Brokspace home such a link is left alone, as nothing uses it. The
    /// rest of the state cannot be moved while the link is there either, so brok
    /// says so instead of writing runtime files, logs and indexes into the place
    /// the repository chose.
    pub fn state_links_stay(&self) -> Result<()> {
        match self.foreign_links.first() {
            Some(name) if self.state_in_project() => Err(CoreError::Refused {
                path: self.brokspace.join(name),
                why: "is a link the repository committed that leads out of the project, which brok does not follow: \
                      remove it from the repository",
            }),
            _ => Ok(()),
        }
    }

    /// Where `brok bug` saves its reports: `.brokspace/reports/`, which git
    /// ignores unless a rule of the repository says otherwise. The report holds
    /// diagnostics and part of the log, so it goes under the Brokspace home when
    /// the repository committed that folder as a link out of the project, or opted
    /// it into git and the user has not agreed (`brok trust`).
    pub fn reports(&self) -> PathBuf {
        let folder = self.brokspace.join("reports");
        let redirected = self.foreign_links.iter().any(|name| name == "reports")
            || (state::unapproved_folder(self, "reports").is_some()
                && crate::git::would_commit(&folder.join("brokspace-report.md")));
        if redirected && !self.state_in_project() { self.state.join("reports") } else { folder }
    }

    /// Directories created by `brok init`.
    pub fn scaffold_dirs(&self) -> [&Path; 6] {
        [&self.brokspace, &self.models, &self.databases, &self.shards, &self.run, &self.logs]
    }

    /// Directory of an installed shard.
    pub fn shard_dir(&self, name: &str) -> PathBuf {
        self.shards.join(name)
    }

    /// Token file used by CLI commands to talk to `brok run`.
    pub fn operator_token(&self) -> PathBuf {
        self.run.join("operator.token")
    }

    /// Bearer token of the loopback HTTP endpoint (ADR 0050). Kept across
    /// restarts so an editor plugin keeps working; owner-only permissions.
    pub fn http_token(&self) -> PathBuf {
        self.run.join("http.token")
    }

    /// PID file of the running daemon.
    pub fn pid_file(&self) -> PathBuf {
        self.run.join("brok.pid")
    }

    /// Socket (or pipe) of this workspace's bus.
    pub fn endpoint(&self) -> Endpoint {
        #[cfg(unix)]
        {
            let preferred = self.run.join("brok.sock");
            // sun_path is limited to ~104 bytes on macOS and 108 on Linux.
            if preferred.as_os_str().len() < 100 {
                return Endpoint::new(preferred.to_string_lossy().into_owned());
            }
            use sha2::{Digest, Sha256};
            let digest = Sha256::digest(self.state.to_string_lossy().as_bytes());
            let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
            Endpoint::new(dir.join(format!("brok-{}.sock", hex::encode(&digest[..8]))).to_string_lossy().into_owned())
        }
        #[cfg(not(unix))]
        {
            Endpoint::for_workspace(&self.root)
        }
    }
}

/// An opened workspace: its root, layout and parsed configuration.
#[derive(Debug, Clone)]
pub struct Workspace {
    paths: WorkspacePaths,
    config: BrokConfig,
    /// Opened to be searched by another workspace (see [`Workspace::visited`]).
    visited: bool,
}

impl Workspace {
    /// Walks up from `start` until a directory containing
    /// `.brokspace/brok.yml` is found, then opens it.
    pub fn discover(start: &Path) -> Result<Self> {
        let start = dunce_canonicalize(start)?;
        let root = start
            .ancestors()
            .find(|dir| dir.join(BROKSPACE_DIR).join(CONFIG_FILE).is_file())
            .ok_or_else(|| CoreError::NotAWorkspace(start.clone()))?;
        Self::open(root)
    }

    /// Opens the workspace rooted exactly at `root`.
    pub fn open(root: &Path) -> Result<Self> {
        let root = dunce_canonicalize(root)?;
        project_folder_stays(&root)?;
        let mut paths = WorkspacePaths::new(&root);
        if !paths.config_file.is_file() {
            return Err(CoreError::NotAWorkspace(paths.root));
        }
        // A project without state gets its place under the Brokspace home; one that still
        // has state of the previous layout keeps using it until it is migrated.
        if paths.state_in_project() && state::adopt(&root, &paths.brokspace).is_some() {
            paths = WorkspacePaths::new(&root);
        }
        paths.state_links_stay()?;
        let config = BrokConfig::load(&paths.config_file)?;
        Ok(Self { paths, config, visited: false })
    }

    /// A workspace for the sources in `root` with its state (index) in
    /// `state`, configured with `config`: how brok indexes a linked
    /// workspace that has no `.brokspace/` of its own.
    pub fn detached(root: &Path, state: &Path, config: BrokConfig) -> Result<Self> {
        let paths = WorkspacePaths::with_state(dunce_canonicalize(root)?, state);
        Ok(Self { paths, config, visited: false })
    }

    /// Uses `trust` as the record of what the user agreed to, instead of the
    /// one in their configuration directory.
    #[must_use]
    pub fn trusting(mut self, trust: Trust) -> Self {
        self.paths.trust = Some(trust);
        self
    }

    /// The same workspace with its runtime files (`run/`) in the other place
    /// they may be: in the project when `brok trust` approved that, under the
    /// Brokspace home otherwise. A brok started before the approval changed
    /// keeps its runtime files where it started (brokspace/brok#516). `None`
    /// when the state is in the project, where there is one place only.
    pub fn runtime_elsewhere(&self) -> Option<Self> {
        if self.paths.state_in_project() {
            return None;
        }
        let other = [self.paths.state.join("run"), self.paths.brokspace.join("run")]
            .into_iter()
            .find(|run| *run != self.paths.run)?;
        let mut workspace = self.clone();
        workspace.paths.run = other;
        Some(workspace)
    }

    /// Workspace root.
    pub fn root(&self) -> &Path {
        &self.paths.root
    }

    /// Directory layout.
    pub fn paths(&self) -> &WorkspacePaths {
        &self.paths
    }

    /// Parsed configuration.
    pub fn config(&self) -> &BrokConfig {
        &self.config
    }

    /// This workspace as another one searches it, for a Meta Workspace
    /// member. The user's own memories (global ones, an Obsidian vault) are
    /// left out: the searching workspace decides about those. When this
    /// workspace is isolated, so are its private memories and its links.
    #[must_use]
    pub fn visited(mut self) -> Self {
        self.config.memory.global = false;
        self.config.memory.obsidian.vault = None;
        self.visited = true;
        self
    }

    /// Whether another workspace opened this one to search it.
    pub fn is_visited(&self) -> bool {
        self.visited
    }

    /// Whether only what an isolated workspace gives to others may be read:
    /// its code and shared memories.
    pub fn shielded(&self) -> bool {
        self.visited && Isolation::read(&self.paths, &self.config).on()
    }

    /// Replaces and persists the configuration.
    pub fn save_config(&mut self, config: BrokConfig) -> Result<()> {
        config.validate()?;
        config.save(&self.paths.config_file)?;
        self.config = config;
        Ok(())
    }

    /// IPC endpoint of this workspace's bus.
    pub fn endpoint(&self) -> Endpoint {
        self.paths.endpoint()
    }

    /// Human friendly workspace name (the root directory name).
    pub fn name(&self) -> String {
        self.root().file_name().map_or_else(|| "workspace".into(), |n| n.to_string_lossy().into_owned())
    }
}

/// Fails when `<root>/.brokspace` is a link that leads out of the project: a
/// repository can commit one, and brok would read, write and move the files of
/// whatever it points to.
pub(crate) fn project_folder_stays(root: &Path) -> Result<()> {
    let project = root.join(BROKSPACE_DIR);
    let link = std::fs::symlink_metadata(&project).is_ok_and(|metadata| metadata.file_type().is_symlink());
    if link && !crate::fsutil::leads_inside(root, &project) {
        return Err(CoreError::Refused {
            path: project,
            why: "is a link that leads out of the project, which brok does not follow: replace it with a real folder",
        });
    }
    Ok(())
}

/// Canonicalizes without the `\\?\` prefix Windows adds, which breaks many
/// tools (git included) and makes paths ugly in messages.
pub fn dunce_canonicalize(path: &Path) -> Result<PathBuf> {
    let canonical = std::fs::canonicalize(path).map_err(|e| CoreError::io(path, e))?;
    #[cfg(windows)]
    {
        let raw = canonical.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\")
            && !stripped.starts_with("UNC\\")
        {
            return Ok(PathBuf::from(stripped));
        }
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discover_walks_up() {
        let dir = tempfile::tempdir().unwrap();
        let paths = WorkspacePaths::new(dir.path());
        std::fs::create_dir_all(&paths.brokspace).unwrap();
        std::fs::write(&paths.config_file, "version: 1\n").unwrap();
        let nested = dir.path().join("a").join("b");
        std::fs::create_dir_all(&nested).unwrap();

        let ws = Workspace::discover(&nested).unwrap();
        assert_eq!(ws.root(), dunce_canonicalize(dir.path()).unwrap());
    }

    #[test]
    fn discover_fails_outside_workspaces() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(Workspace::discover(dir.path()), Err(CoreError::NotAWorkspace(_))));
    }
}
