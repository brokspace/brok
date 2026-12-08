//! Thin wrappers around the `git` executable.
//!
//! Shelling out keeps the binary small and behaves exactly like the user's
//! own git (credentials helpers, LFS, `safe.directory`, ...).

use std::path::Path;
use std::process::{Command, Stdio};

use crate::error::{CoreError, Result};

/// Git does not take a folder that looks like a bare repository for one just
/// because it runs there: a repository can commit such a folder, and git would
/// run the programs its `config` names. Git 2.38 and later.
const NO_BARE_DISCOVERY: [&str; 2] = ["-c", "safe.bareRepository=explicit"];

/// For the checks brok makes by itself: no program of the repository's
/// configuration (a file system monitor) is run to answer them.
const NO_PROGRAMS: [&str; 4] = ["-c", "core.fsmonitor=false", "-c", "core.untrackedCache=false"];

/// Runs `git -C <dir> <args>` and returns trimmed stdout.
pub fn run(dir: &Path, args: &[&str]) -> Result<String> {
    run_raw(dir, args).map(|out| out.trim_end().to_owned())
}

/// Like [`run`] but returns stdout untouched (for `-z` output, where
/// trailing separators are data).
pub(crate) fn run_raw(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(NO_BARE_DISCOVERY)
        .args(args)
        .output()
        .map_err(|e| CoreError::Git { args: args.join(" "), message: format!("cannot run git: {e}") })?;
    if !output.status.success() {
        return Err(CoreError::Git {
            args: args.join(" "),
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Variables that point Git at a repository other than the one asked for. Git
/// sets them for its hooks, so brok can inherit them.
const REPOSITORY_VARIABLES: [&str; 6] =
    ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY", "GIT_NAMESPACE"];

/// Runs git on the clone brok made at `root` and on nothing else: with the
/// repository named, Git does not look for an enclosing one. Commands that
/// change files must go through this.
pub(crate) fn run_in_clone(root: &Path, args: &[&str]) -> Result<String> {
    let mut all = vec!["--git-dir=.git", "--work-tree=."];
    all.extend(args);
    own_repository(root, &all)
}

/// The nearest folder at or above `dir` that holds `.git`: the work tree git
/// is asked from. Never a folder inside it, where committed files can look like
/// a repository of their own (nothing can commit a `.git`).
pub fn work_tree(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|dir| std::fs::symlink_metadata(dir.join(".git")).is_ok())
}

/// Like [`run`] for a check brok makes by itself, about the repository of the
/// work tree `dir` and no other. Fails whenever git does not answer.
pub(crate) fn query(dir: &Path, args: &[&str]) -> Result<String> {
    let all: Vec<&str> = NO_BARE_DISCOVERY.iter().chain(&NO_PROGRAMS).chain(args).copied().collect();
    own_repository(dir, &all).map_err(|e| match e {
        CoreError::Git { message, .. } => CoreError::Git { args: args.join(" "), message },
        other => other,
    })
}

/// Runs `git clone` (the arguments) inside `dir`, unaffected by the caller's
/// repository variables.
pub(crate) fn clone_into(dir: &Path, args: &[&str]) -> Result<String> {
    own_repository(dir, args)
}

fn own_repository(dir: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    for name in REPOSITORY_VARIABLES {
        command.env_remove(name);
    }
    let output = command
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| CoreError::Git { args: args.join(" "), message: format!("cannot run git: {e}") })?;
    if !output.status.success() {
        return Err(CoreError::Git {
            args: args.join(" "),
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim_end().to_owned())
}

/// Whether `git add -A` or `git commit -a` would take the file `path`, written
/// or not: it is in a work tree, and tracked or not ignored. `false` when git
/// cannot tell (no repository, no git).
pub fn would_commit(path: &Path) -> bool {
    let Some(dir) = path.ancestors().skip(1).find(|dir| dir.is_dir()) else { return false };
    // Asked where the file really is: git does not follow a link in a path.
    let (Ok(rest), Ok(real)) = (path.strip_prefix(dir), crate::workspace::dunce_canonicalize(dir)) else {
        return false;
    };
    let Some(top) = work_tree(&real) else { return false };
    let Ok(prefix) = real.strip_prefix(top) else { return false };
    let mut command = Command::new("git");
    for name in REPOSITORY_VARIABLES {
        command.env_remove(name);
    }
    command.arg("-C").arg(top).args(NO_BARE_DISCOVERY).args(NO_PROGRAMS);
    let output = command.args(["check-ignore", "-q", "--"]).arg(prefix.join(rest)).output();
    // 0 is ignored, 1 is not, anything else is no answer.
    output.is_ok_and(|output| output.status.code() == Some(1))
}

/// Which of `hashes` name a commit of the repository holding `dir`, in their
/// order. `None` when there is no repository or git does not answer. Nothing
/// but hexadecimal reaches git, which is asked from the folder holding `.git`,
/// and fetches nothing to answer.
pub fn commits_known(dir: &Path, hashes: &[&str]) -> Option<Vec<bool>> {
    Some(commit_ids(dir, hashes)?.iter().map(Option::is_some).collect())
}

/// For each of `hashes`, whether the commit it names is missing from the
/// history of the current branch (`HEAD`). `None` for one that names no commit
/// here, and for all of them when git cannot tell: no repository, no commit
/// yet, or a shallow clone, whose history is cut. Asked as [`commits_known`] is.
pub fn commits_off_branch(dir: &Path, hashes: &[&str]) -> Option<Vec<Option<bool>>> {
    let ids = commit_ids(dir, hashes)?;
    let top = work_tree(dir)?;
    if answer(top, &["rev-parse", "--is-shallow-repository"], &[])?.trim() != "false" {
        return None;
    }
    let known: Vec<&str> = ids.iter().flatten().map(String::as_str).collect();
    if known.is_empty() {
        return Some(vec![None; hashes.len()]);
    }
    // What those commits reach and HEAD does not. The ids came from git: hexadecimal.
    let mut outside = std::collections::HashSet::new();
    for some in known.chunks(200) {
        let listed = answer(top, &["rev-list"], &[some, &["--not", "HEAD", "--"]].concat())?;
        outside.extend(listed.lines().map(str::to_owned));
    }
    Some(ids.iter().map(|id| id.as_ref().map(|id| outside.contains(id))).collect())
}

/// A commit of the history of the current branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    /// Abbreviated hash.
    pub id: String,
    /// Committer date, `YYYY-MM-DD`.
    pub date: String,
    /// First line of the message, as written: untrusted text.
    pub subject: String,
    /// Paths it changed, relative to the work tree, with `/`.
    pub files: Vec<String>,
}

/// Most of the output of `git log` read by [`recent_commits`].
const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;

/// The last `count` commits of the current branch (merges left out), newest
/// first, of the work tree `top` (see [`work_tree`]). `None` when git does not
/// answer: no repository, no commit yet. Nothing of the repository's
/// configuration is run to answer, and nothing is fetched. A very large answer
/// is cut.
pub fn recent_commits(top: &Path, count: usize) -> Option<Vec<Commit>> {
    use std::io::Read as _;
    let mut child = checking(top)
        // No transport at all, so that no object can be asked of a remote.
        .env("GIT_ALLOW_PROTOCOL", "")
        .args(["log", "--no-merges", "--no-renames", "--no-show-signature", "--no-ext-diff", "--no-textconv"])
        .args(["--no-notes", "--no-decorate", "-z", "--name-only", "--format=%x00%x00%h%x00%cs%x00%s%x00"])
        .arg(format!("--max-count={count}"))
        .args(["HEAD", "--"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = Vec::new();
    let read = child.stdout.take()?.take(MAX_LOG_BYTES).read_to_end(&mut out);
    let cut = out.len() as u64 >= MAX_LOG_BYTES;
    if cut {
        let _ = child.kill();
    }
    let ok = child.wait().ok()?.success();
    (read.is_ok() && (ok || cut)).then(|| parse_log(&String::from_utf8_lossy(&out)))
}

/// Reads what [`recent_commits`] asks for. NUL cannot be in a hash, a date, a
/// message or a path, so nothing a commit says can pass for another one.
fn parse_log(out: &str) -> Vec<Commit> {
    let mut fields = out.split('\0').peekable();
    let mut commits = Vec::new();
    loop {
        while fields.peek() == Some(&"") {
            fields.next();
        }
        let (Some(id), Some(date), Some(subject)) = (fields.next(), fields.next(), fields.next()) else { break };
        let mut files = Vec::new();
        while fields.peek() == Some(&"") {
            fields.next();
        }
        // The first path follows the line break that ends the header.
        if let Some(first) = fields.peek().and_then(|field| field.strip_prefix('\n')) {
            files.push(first.to_owned());
            fields.next();
            files.extend(std::iter::from_fn(|| fields.next_if(|field| !field.is_empty())).map(str::to_owned));
        }
        commits.push(Commit { id: id.to_owned(), date: date.to_owned(), subject: subject.to_owned(), files });
    }
    commits
}

/// The standard output of a check about the repository of the work tree `top`.
fn answer(top: &Path, command: &[&str], args: &[&str]) -> Option<String> {
    let output = checking(top).args(command).args(args).stderr(Stdio::null()).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// git for a check about the repository of the work tree `top` and no other.
fn checking(top: &Path) -> Command {
    let mut command = Command::new("git");
    for name in REPOSITORY_VARIABLES {
        command.env_remove(name);
    }
    command
        .arg("-C")
        .arg(top)
        .args(NO_BARE_DISCOVERY)
        .args(NO_PROGRAMS)
        // A partial clone would otherwise go to its remote for a missing object.
        .env("GIT_NO_LAZY_FETCH", "1");
    command
}

/// The full id of the commit each of `hashes` names, `None` where there is none.
fn commit_ids(dir: &Path, hashes: &[&str]) -> Option<Vec<Option<String>>> {
    use std::io::Write as _;
    if !hashes.iter().all(|hash| crate::knowledge::is_commit_hash(hash)) {
        return None;
    }
    let mut child = checking(work_tree(dir)?)
        .args(["cat-file", "--batch-check"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let asked: String = hashes.iter().map(|hash| format!("{hash}^{{commit}}\n")).collect();
    // Written while the answers are read: either pipe may be small.
    let mut input = child.stdin.take()?;
    let writer = std::thread::spawn(move || input.write_all(asked.as_bytes()));
    let output = child.wait_with_output().ok().filter(|output| output.status.success())?;
    writer.join().ok()?.ok()?;
    let answers = String::from_utf8_lossy(&output.stdout);
    let ids: Vec<Option<String>> = answers
        .lines()
        .map(|line| {
            let mut words = line.split(' ');
            let (id, kind) = (words.next()?, words.next()?);
            (kind == "commit" && crate::knowledge::is_commit_hash(id)).then(|| id.to_owned())
        })
        .collect();
    (ids.len() == hashes.len()).then_some(ids)
}

/// Whether `dir` is inside a git work tree.
pub fn is_repository(dir: &Path) -> bool {
    run(dir, &["rev-parse", "--is-inside-work-tree"]).is_ok_and(|out| out == "true")
}

/// Workspace relative paths (with `/`) of every initialized submodule,
/// recursively. Returns an empty list outside git repositories.
pub fn submodules(root: &Path) -> Vec<String> {
    if !root.join(".gitmodules").is_file() {
        return Vec::new();
    }
    match run(root, &["submodule", "status", "--recursive"]) {
        Ok(out) => parse_submodule_status(&out),
        Err(e) => {
            tracing::warn!(error = %e, "cannot list git submodules; indexing them as plain directories");
            Vec::new()
        }
    }
}

/// Parses `git submodule status` output:
/// `<status><sha> <path>[ (<describe>)]` where status is one of ` -+U`.
fn parse_submodule_status(output: &str) -> Vec<String> {
    let mut paths: Vec<String> = output
        .lines()
        .filter(|line| !line.starts_with('-')) // not initialized: no files on disk
        .filter_map(|line| {
            let rest = line.get(1..)?.trim_start();
            let (_sha, rest) = rest.split_once(' ')?;
            let path = match rest.rfind(" (") {
                Some(idx) if rest.ends_with(')') => &rest[..idx],
                _ => rest,
            };
            Some(path.replace('\\', "/"))
        })
        .collect();
    paths.sort();
    paths
}

/// Directories never searched for nested repositories.
const SKIP_DIRS: &[&str] = &[".git", ".brokspace", "node_modules", "target", "dist", "build", "vendor"];

/// Independent git repositories nested in the workspace (directories below
/// `root` holding a `.git` directory or file), up to `max_depth` levels deep.
/// Covers "a folder of repositories" workspaces; submodules show up too and
/// are deduplicated by the caller. Hidden directories are skipped.
pub fn nested_repositories(root: &Path, max_depth: usize) -> Vec<String> {
    fn visit(root: &Path, dir: &Path, depth: usize, max_depth: usize, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if !path.is_dir() || name.starts_with('.') || SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            if path.join(".git").exists()
                && let Some(rel) = crate::fsutil::to_workspace_relative(root, &path)
            {
                out.push(rel);
            }
            if depth < max_depth {
                visit(root, &path, depth + 1, max_depth, out);
            }
        }
    }
    let mut out = Vec::new();
    visit(root, root, 1, max_depth, &mut out);
    out.sort();
    out
}

/// Runs `git lfs track <pattern>` in `root`.
pub fn lfs_track(root: &Path, pattern: &str) -> Result<()> {
    run(root, &["lfs", "install", "--local"])?;
    run(root, &["lfs", "track", pattern]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_nested_repositories() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for repo in ["api", "libs/ui", "libs/ui/vendor-x", "node_modules/pkg", ".hidden/repo", "a/b/c/d/e/deep"] {
            std::fs::create_dir_all(root.join(repo).join(".git")).unwrap();
        }
        std::fs::create_dir_all(root.join("web")).unwrap();
        std::fs::write(root.join("web/.git"), "gitdir: ../.git/modules/web").unwrap(); // submodule style
        assert_eq!(nested_repositories(root, 4), vec!["api", "libs/ui", "libs/ui/vendor-x", "web"]);
    }

    #[test]
    fn reads_recent_commits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        run(root, &["init", "-q"]).unwrap();
        assert_eq!(recent_commits(root, 10), None, "no commit yet");
        let commit = |message: &str, more: &[&str]| {
            let who = ["-c", "user.name=a", "-c", "user.email=a@example.com", "-c", "commit.gpgsign=false"];
            run(root, &[&who[..], &["commit", "-q", "--cleanup=verbatim", "-m", message], more].concat()).unwrap();
        };
        std::fs::write(root.join("a b.txt"), "1").unwrap();
        std::fs::write(root.join("c.txt"), "1").unwrap();
        run(root, &["add", "-A"]).unwrap();
        commit("first\n\nwith a body", &[]);
        commit("empty one", &["--allow-empty"]);
        std::fs::write(root.join("c.txt"), "2").unwrap();
        run(root, &["add", "-A"]).unwrap();
        commit("third", &[]);
        let found = recent_commits(root, 10).unwrap();
        let said: Vec<(&str, Vec<&str>)> =
            found.iter().map(|c| (c.subject.as_str(), c.files.iter().map(String::as_str).collect())).collect();
        assert_eq!(said, [("third", vec!["c.txt"]), ("empty one", vec![]), ("first", vec!["a b.txt", "c.txt"])]);
        assert!(found.iter().all(|c| c.date.len() == 10 && c.id.len() >= 4));
        assert_eq!(recent_commits(root, 1).unwrap().len(), 1);
    }

    #[test]
    fn parses_status_lines() {
        let out = " 1a2b3c libs/core (v1.0.0)\n+4d5e6f libs/ui (heads/main)\n-7a8b9c libs/missing\n 0f0f0f deep/path with space\n";
        assert_eq!(parse_submodule_status(out), vec!["deep/path with space", "libs/core", "libs/ui"]);
    }
}
