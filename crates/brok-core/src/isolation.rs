//! Isolated workspaces: nothing of the user's that other workspaces share
//! (global memories, an Obsidian vault) is read or written
//! ([ADR 0020](https://github.com/brokspace/brok/blob/staging/docs/adr/0020-isolated-workspaces.md)).
//!
//! `brok.yml` turns it on for everyone who uses the workspace; the local
//! file, which git ignores, turns it on for this machine without touching
//! the repository. The stricter of the two wins. Both are read each time,
//! so turning it on reaches processes that are already running, and anything
//! that cannot be read counts as isolated.
//!
//! The local file also keeps this machine's level
//! ([`crate::level`]); each setting leaves the other alone.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::BrokConfig;
use crate::error::{CoreError, Result};
use crate::level::Choice;
use crate::workspace::WorkspacePaths;

/// The settings of this machine for one workspace, in `.brokspace/`.
pub const LOCAL_FILE: &str = "local.yml";

const HEADER: &str =
    "# Settings of this machine for this workspace (`brok isolate`, `brok level set`). Not committed.\n";

/// Whether a workspace is isolated, and who says so.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Isolation {
    /// `isolated: true` in `brok.yml`.
    pub by_config: bool,
    /// Turned on for this machine, in the local file.
    pub by_local: bool,
    /// A file that decides this cannot be read.
    pub problem: Option<String>,
}

/// The content of the local file.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalFile {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) isolated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) level: Option<Choice>,
    /// Deprecated 0.21.0 key, read only: folded into `level` when read.
    #[serde(default, skip_serializing)]
    pub(crate) collaboration: Option<crate::level::deprecated::Collaboration>,
}

/// The only key read here: the rest of `brok.yml` is not this module's.
#[derive(Deserialize)]
struct ConfigFile {
    #[serde(default)]
    isolated: bool,
}

impl Isolation {
    /// The isolation of the workspace at `paths`, loaded as `config`.
    pub fn read(paths: &WorkspacePaths, config: &BrokConfig) -> Self {
        let mut isolation = Self { by_config: config.isolated, ..Self::default() };
        match parse::<Option<ConfigFile>>(&paths.config_file) {
            Ok(file) => isolation.by_config |= file.flatten().is_some_and(|file| file.isolated),
            Err(problem) => isolation.problem = Some(problem),
        }
        match parse_local(paths) {
            Ok(file) => isolation.by_local = file.is_some_and(|file| file.isolated),
            Err(problem) => isolation.problem = Some(problem),
        }
        isolation
    }

    /// Whether the workspace is isolated.
    pub fn on(&self) -> bool {
        self.by_config || self.by_local || self.problem.is_some()
    }

    /// Who made it so, for messages.
    pub fn reason(&self) -> String {
        if let Some(problem) = &self.problem {
            return format!("{problem}; treated as isolated");
        }
        match (self.by_config, self.by_local) {
            (true, true) => "brok.yml and this machine".into(),
            (true, false) => "brok.yml".into(),
            (false, true) => "this machine".into(),
            (false, false) => "not isolated".into(),
        }
    }
}

/// Whether the workspace in the directory `root` is isolated, asked by
/// another workspace that links it. A directory without Brokspace files is not.
pub fn of_directory(root: &Path) -> bool {
    Isolation::read(&WorkspacePaths::new(root), &BrokConfig::default()).on()
}

/// What a workspace brings in from other folders, as `link x` and `member y`:
/// still searched when it is isolated, so it is shown.
pub fn brought_in(config: &BrokConfig) -> Vec<String> {
    let links = config.workspace.links.keys().map(|name| format!("link {name}"));
    links.chain(config.workspace.members.keys().map(|id| format!("member {id}"))).collect()
}

/// Path of the local file.
pub fn local_file(paths: &WorkspacePaths) -> PathBuf {
    paths.brokspace.join(LOCAL_FILE)
}

/// Turns isolation on or off for this machine. Turning it off does not
/// override `brok.yml`.
pub fn set_local(paths: &WorkspacePaths, isolated: bool) -> Result<()> {
    let mut file = read_local(paths).unwrap_or_default();
    file.isolated = isolated;
    write_local(paths, &file)
}

/// The local file, or the defaults when there is none. An unreadable file is
/// an error, with the message to show.
pub(crate) fn read_local(paths: &WorkspacePaths) -> std::result::Result<LocalFile, String> {
    parse_local(paths).map(Option::unwrap_or_default)
}

/// A local file that says nothing was not written by brok (it removes the
/// file instead), so it counts as unreadable, as it did before every key
/// became optional.
fn parse_local(paths: &WorkspacePaths) -> std::result::Result<Option<LocalFile>, String> {
    let file = parse::<Option<LocalFile>>(&local_file(paths))?;
    match file {
        Some(None) => Err(format!("{LOCAL_FILE} is empty")),
        Some(Some(mut file)) => {
            if let Some(old) = file.collaboration.take() {
                file.level = file.level.or(Some(old.choice()));
            }
            Ok(Some(file))
        }
        None => Ok(None),
    }
}

/// Writes the local file, or removes it when nothing is set.
pub(crate) fn write_local(paths: &WorkspacePaths, file: &LocalFile) -> Result<()> {
    let path = local_file(paths);
    if !file.isolated && file.level.is_none() {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(CoreError::io(&path, e)),
            _ => Ok(()),
        };
    }
    let yaml = serde_yaml_ng::to_string(file).map_err(|e| CoreError::Config(e.to_string()))?;
    crate::fsutil::write_atomic(&path, format!("{HEADER}{yaml}").as_bytes())?;
    keep_out_of_git(paths);
    Ok(())
}

/// Workspaces created before the local file existed do not ignore it. The
/// rule goes into the repository's own exclude file, which is never
/// committed, so the repository's files stay as they are. Best effort: a
/// committed local file could only turn isolation on.
fn keep_out_of_git(paths: &WorkspacePaths) {
    // Git is asked from the folder that holds `.git`, never from inside
    // `.brokspace/`, where the repository's files could pass for a repository.
    let Ok(state) = crate::workspace::dunce_canonicalize(&paths.brokspace) else { return };
    let Some(top) = crate::git::work_tree(&state) else { return };
    let Ok(prefix) = state.strip_prefix(top) else { return };
    let file: Vec<_> = prefix.iter().chain([LOCAL_FILE.as_ref()]).map(|part| part.to_string_lossy()).collect();
    let file = file.join("/");
    if !crate::git::query(top, &["rev-parse", "--is-inside-work-tree"]).is_ok_and(|out| out == "true")
        || crate::git::query(top, &["check-ignore", "-q", "--", &file]).is_ok()
    {
        return;
    }
    let added = crate::git::query(top, &["rev-parse", "--git-path", "info/exclude"]).and_then(|exclude| {
        let exclude = top.join(exclude);
        let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!("/{file}\n"));
        if let Some(dir) = exclude.parent() {
            std::fs::create_dir_all(dir).map_err(|e| CoreError::io(dir, e))?;
        }
        crate::fsutil::write_atomic(&exclude, text.as_bytes())
    });
    if let Err(error) = added {
        tracing::warn!(%error, "cannot make git ignore .brokspace/{LOCAL_FILE}");
    }
}

/// `None` when there is no file.
fn parse<T: serde::de::DeserializeOwned>(path: &Path) -> std::result::Result<Option<T>, String> {
    let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    match std::fs::read_to_string(path) {
        Ok(text) => serde_yaml_ng::from_str(&text).map(Some).map_err(|e| format!("{name} is invalid: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{name} cannot be read: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::init::{InitOptions, init_workspace};
    use crate::memory::{MemoryDirs, NewMemory, Scope, obsidian_dir, obsidian_vault};

    fn workspace(dir: &Path) -> crate::Workspace {
        init_workspace(dir, InitOptions::default()).unwrap().workspace
    }

    fn read(workspace: &crate::Workspace) -> Isolation {
        Isolation::read(workspace.paths(), workspace.config())
    }

    #[test]
    fn off_unless_asked_and_the_stricter_wins() {
        let dir = tempfile::tempdir().unwrap();
        let mut ws = workspace(dir.path());
        assert_eq!(read(&ws), Isolation::default());
        assert!(!std::fs::read_to_string(&ws.paths().config_file).unwrap().contains("\nisolated:"));

        set_local(ws.paths(), true).unwrap();
        assert!(read(&ws).by_local && read(&ws).on());

        let mut config = ws.config().clone();
        config.isolated = true;
        ws.save_config(config).unwrap();
        set_local(ws.paths(), false).unwrap();
        set_local(ws.paths(), false).unwrap();
        assert!(read(&ws).on(), "this machine cannot turn off what brok.yml turns on");
    }

    #[test]
    fn a_running_process_sees_a_change_and_cannot_read_means_isolated() {
        let dir = tempfile::tempdir().unwrap();
        let ws = workspace(dir.path());
        // `ws` was loaded before both changes.
        let text = std::fs::read_to_string(&ws.paths().config_file).unwrap();
        std::fs::write(&ws.paths().config_file, format!("{text}isolated: true\n")).unwrap();
        assert!(read(&ws).by_config);
        std::fs::write(&ws.paths().config_file, text).unwrap();
        assert!(!read(&ws).on());

        for broken in ["", "isolated: maybe\n", "isolate: true\n", "isolated: [\n"] {
            std::fs::write(local_file(ws.paths()), broken).unwrap();
            let isolation = read(&ws);
            assert!(isolation.on() && isolation.problem.is_some(), "{broken:?}: {isolation:?}");
        }
        std::fs::write(local_file(ws.paths()), "isolated: false\n").unwrap();
        assert!(!read(&ws).on());
    }

    #[test]
    fn user_memories_are_neither_read_nor_written() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("vault")).unwrap();
        let mut ws = workspace(&dir.path().join("ws"));
        let mut config = ws.config().clone();
        config.memory.obsidian.vault = Some("../vault".into());
        config.memory.obsidian.search = crate::config::ObsidianSearch::Vault;
        ws.save_config(config).unwrap();
        let trust = crate::trust::Trust::at(dir.path().join("trust.json"));
        let ws = ws.trusting(trust.clone());
        assert_eq!(obsidian_vault(ws.paths(), ws.config()), None, "outside the project and not approved");
        let vault = crate::links::absolute(ws.root(), "../vault");
        trust.allow_folder(ws.root(), &vault.to_string_lossy()).unwrap();
        assert!(obsidian_dir(ws.paths(), ws.config()).is_some());
        assert_eq!(obsidian_vault(ws.paths(), ws.config()), None, "the whole vault is not what was approved");
        for scope in crate::memory::vault_scopes(&vault, ws.config()) {
            trust.allow_folder(ws.root(), &scope).unwrap();
        }
        assert!(obsidian_dir(ws.paths(), ws.config()).is_some());
        assert!(obsidian_vault(ws.paths(), ws.config()).is_some());

        set_local(ws.paths(), true).unwrap();
        assert_eq!(obsidian_dir(ws.paths(), ws.config()), None);
        assert_eq!(obsidian_vault(ws.paths(), ws.config()), None);
        let dirs = MemoryDirs::of(ws.paths(), ws.config());
        assert_eq!(dirs.all().iter().map(|(scope, _)| *scope).collect::<Vec<_>>(), [Scope::Private, Scope::Shared]);
        for scope in [Scope::Global, Scope::Obsidian] {
            let new = NewMemory {
                id: None,
                title: "x".into(),
                body: String::new(),
                kind: Some(crate::memory::Kind::Note),
                ..NewMemory::default()
            };
            let error = dirs.save(scope, new).unwrap_err().to_string();
            assert!(error.contains("isolated"), "{error}");
        }
        assert!(dirs.export_to_obsidian().unwrap_err().to_string().contains("isolated"));
    }

    #[test]
    fn git_does_not_see_the_local_file_even_in_an_older_workspace() {
        let dir = tempfile::tempdir().unwrap();
        crate::git::run(dir.path(), &["init", "-q"]).unwrap();
        let ws = workspace(&dir.path().join("service"));
        // As written before the local file existed.
        let ignore = ws.paths().brokspace.join(".gitignore");
        let old = std::fs::read_to_string(&ignore).unwrap().replace("/local.yml\n", "");
        std::fs::write(&ignore, &old).unwrap();

        set_local(ws.paths(), true).unwrap();
        set_local(ws.paths(), true).unwrap();
        let status = crate::git::run(dir.path(), &["status", "--porcelain", "--untracked-files=all"]).unwrap();
        assert!(!status.contains("local.yml"), "{status}");
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), old, "the repository's file is untouched");
        let exclude = std::fs::read_to_string(dir.path().join(".git/info/exclude")).unwrap();
        assert_eq!(exclude.matches("/service/.brokspace/local.yml").count(), 1, "{exclude}");
    }
}
