//! Which steps apply when only changed or staged files are checked.

use std::path::Path;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

use crate::provider::{Change, ProviderError, SourceControl};
use crate::validation::ValidationStep;

/// Which changes select the steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Everything not committed: staged, unstaged and untracked files.
    Changed,
    /// What the next commit holds.
    Staged,
}

/// The changes of a workspace within a [`Scope`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    /// Changed paths, relative to the workspace, with `/`. A rename has both.
    pub paths: Vec<String>,
    /// A whole directory changed (a submodule, a nested repository): what is
    /// inside it is unknown, so every step applies.
    pub directory: bool,
    /// With [`Scope::Staged`]: files also differ from what is staged. Steps
    /// run on the files as they are on disk.
    pub unstaged: bool,
}

impl Changes {
    /// Reads the changes under `root`, which may be a folder of a larger
    /// repository.
    pub fn read(source: &dyn SourceControl, root: &Path, scope: Scope) -> Result<Self, ProviderError> {
        let prefix = source.prefix(root)?;
        Ok(Self::of(&source.status(root)?, &prefix, root, scope))
    }

    fn of(status: &[Change], prefix: &str, root: &Path, scope: Scope) -> Self {
        let mut changes = Self::default();
        for change in status {
            let paths: Vec<&str> = std::iter::once(change.path.as_str())
                .chain(change.previous.as_deref())
                .filter_map(|path| path.strip_prefix(prefix))
                .filter(|path| !path.is_empty())
                .collect();
            if paths.is_empty() {
                continue;
            }
            changes.unstaged |= scope == Scope::Staged && change.unstaged;
            if scope == Scope::Staged && !change.staged {
                continue;
            }
            for path in paths {
                changes.directory |= path.ends_with('/') || root.join(path).is_dir();
                changes.paths.push(path.to_owned());
            }
        }
        changes
    }

    /// Whether `step` applies: it has no `paths`, or one of them matches.
    pub fn select(&self, step: &ValidationStep) -> bool {
        if step.paths.is_empty() || self.directory {
            return true;
        }
        // A pattern that cannot be read never skips a step.
        matcher(&step.paths).is_none_or(|set| self.paths.iter().any(|path| set.is_match(path)))
    }
}

fn matcher(patterns: &[String]) -> Option<GlobSet> {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        set.add(glob(pattern).ok()?);
    }
    set.build().ok()
}

/// A `paths` pattern: `*` stays inside a folder, `**` crosses them.
pub(crate) fn glob(pattern: &str) -> Result<globset::Glob, globset::Error> {
    GlobBuilder::new(pattern).literal_separator(true).build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::GitProvider;

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=t@example.com", "-c", "user.name=t", "-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(root: &Path, scope: Scope) -> Changes {
        let mut changes = Changes::read(&GitProvider::default(), root, scope).unwrap();
        changes.paths.sort();
        changes
    }

    fn step(paths: &[&str]) -> ValidationStep {
        ValidationStep {
            name: "step".into(),
            command: "x".into(),
            args: Vec::new(),
            paths: paths.iter().map(ToString::to_string).collect(),
            timeout_secs: 60,
            required: true,
        }
    }

    #[test]
    fn untracked_staged_renamed_and_deleted_files_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        // Before the first commit.
        write(root, "src/new.rs", "fn new() {}\n");
        assert_eq!(read(root, Scope::Changed).paths, ["src/new.rs"]);
        assert!(read(root, Scope::Staged).paths.is_empty());

        write(root, "old name.rs", "fn one() {}\nfn two() {}\n");
        write(root, "gone.txt", "bye\n");
        write(root, "kept.md", "kept\n");
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "first"]);
        assert_eq!(read(root, Scope::Changed), Changes::default());

        git(root, &["mv", "old name.rs", "moved.rs"]);
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        write(root, "kept.md", "changed\n");
        write(root, "scratch/a.py", "print()\n");
        assert_eq!(
            read(root, Scope::Changed).paths,
            ["gone.txt", "kept.md", "moved.rs", "old name.rs", "scratch/a.py"]
        );
        let staged = read(root, Scope::Staged);
        assert_eq!(staged.paths, ["moved.rs", "old name.rs"]);
        assert!(staged.unstaged);

        git(root, &["add", "-A"]);
        assert!(!read(root, Scope::Staged).unstaged);
    }

    #[test]
    fn a_workspace_inside_a_repository_sees_only_its_own_changes() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        write(dir.path(), "service/api.rs", "x\n");
        write(dir.path(), "other/web.ts", "y\n");
        assert_eq!(read(&dir.path().join("service"), Scope::Changed).paths, ["api.rs"]);
    }

    #[test]
    fn a_changed_repository_inside_selects_every_step() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        write(dir.path(), "lib/code.rs", "x\n");
        git(&dir.path().join("lib"), &["init", "-q"]);
        let changes = read(dir.path(), Scope::Changed);
        assert!(changes.directory, "{changes:?}");
        assert!(changes.select(&step(&["*.py"])));
    }

    #[test]
    fn patterns_select_steps() {
        let changes = Changes { paths: vec!["main.rs".into(), "web/src/app.ts".into()], ..Changes::default() };
        for (patterns, selected) in [
            (&[] as &[&str], true),
            (&["**/*.rs"], true),
            (&["*.rs"], true),
            (&["*.ts"], false),
            (&["web/**"], true),
            (&["web/*"], false),
            (&["docs/**", "main.rs"], true),
            (&["Cargo.toml"], false),
        ] {
            assert_eq!(changes.select(&step(patterns)), selected, "{patterns:?}");
        }
        assert!(!Changes::default().select(&step(&["**"])));
        assert!(Changes::default().select(&step(&[])));
    }

    #[test]
    fn a_directory_that_is_not_a_repository_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Changes::read(&GitProvider::default(), dir.path(), Scope::Changed).is_err());
    }
}
