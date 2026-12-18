//! Thin wrappers around the `git` executable.
//!
//! Shelling out keeps the binary small and behaves exactly like the user's
//! own git (credentials helpers, LFS, `safe.directory`, ...).

use std::path::Path;
use std::process::{Command, Stdio};

use crate::error::{CoreError, Result};
use crate::provider::{ChangeKind, History, HistoryQuery, Revision, RevisionSummary};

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
    commits_since(top, None, count)
}

/// Like [`recent_commits`], only the commits after `since` (a full commit
/// id, an ancestor of `HEAD`): how a store of history is brought up to date.
/// `None` also when `since` is not a commit id.
pub fn commits_since(top: &Path, since: Option<&str>, count: usize) -> Option<Vec<Commit>> {
    use std::io::Read as _;
    if since.is_some_and(|id| !crate::knowledge::is_commit_hash(id)) {
        return None;
    }
    let exclude = since.map(|id| format!("^{id}"));
    let mut child = checking(top)
        // No transport at all, so that no object can be asked of a remote.
        .env("GIT_ALLOW_PROTOCOL", "")
        .args(["log", "--no-merges", "--no-renames", "--no-show-signature", "--no-ext-diff", "--no-textconv"])
        .args(["--no-notes", "--no-decorate", "-z", "--name-only", "--format=%x00%x00%h%x00%cs%x00%s%x00"])
        .arg(format!("--max-count={count}"))
        .arg("HEAD")
        .args(exclude)
        .arg("--")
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

/// The full id of the commit `HEAD` names in the work tree `top`, `None`
/// without a repository or a commit.
pub fn head_id(top: &Path) -> Option<String> {
    let id = query(top, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).ok()?;
    crate::knowledge::is_commit_hash(&id).then_some(id)
}

/// Whether the commit `ancestor` is in the history of `HEAD` of `top`.
pub fn is_ancestor_of_head(top: &Path, ancestor: &str) -> bool {
    crate::knowledge::is_commit_hash(ancestor) && query(top, &["merge-base", "--is-ancestor", ancestor, "HEAD"]).is_ok()
}

/// Whether the repository of `top` is a shallow clone, with part of its
/// history only.
pub fn is_shallow(top: &Path) -> bool {
    query(top, &["rev-parse", "--is-shallow-repository"]).is_ok_and(|answer| answer.trim() == "true")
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

/// Most of the output of `git log` read by [`history`].
const MAX_HISTORY_BYTES: u64 = 16 * 1024 * 1024;

/// [`crate::provider::SourceControl::history`] for git. git is asked from the
/// folder holding `.git`, runs nothing the repository's configuration names,
/// fetches nothing, and gets no value it could take for an option: revisions
/// are hashes and paths come after `--`, as names.
pub(crate) fn history(root: &Path, query: &HistoryQuery) -> Result<History> {
    let failed = |message: &str| CoreError::Git { args: "log".into(), message: message.to_owned() };
    let real = crate::workspace::dunce_canonicalize(root).map_err(|_| failed("the folder cannot be read"))?;
    let top = work_tree(&real).ok_or_else(|| failed("not a git repository"))?;
    let prefix = real.strip_prefix(top).map_err(|_| failed("not a git repository"))?;
    let prefix = prefix.to_string_lossy().replace('\\', "/");
    let revisions = query.from.iter().chain(&query.to).chain(&query.only);
    if revisions.into_iter().any(|revision| !crate::knowledge::is_commit_hash(&revision.0)) {
        return Err(failed("a revision is the hash of a commit"));
    }
    let shallow =
        answer(top, &["rev-parse", "--is-shallow-repository"], &[]).ok_or_else(|| failed("git did not answer"))?.trim()
            != "false";
    let none = History { shallow, ..History::default() };
    // Without a commit there is no history, which is not an error.
    if query.to.is_none()
        && query.only.is_empty()
        && answer(top, &["rev-parse", "--verify", "-q", "HEAD"], &[]).is_none()
    {
        return Ok(none);
    }
    let mut walked: Vec<String> = Vec::new();
    let mut off_branch = std::collections::HashSet::new();
    if query.only.is_empty() {
        if query.limit == 0 {
            return Ok(none);
        }
        // One more than asked for tells that there are more.
        walked.push(format!("--max-count={}", query.limit.saturating_add(1)));
        walked.extend(query.since.map(|time| format!("--since={}", written_time(time))));
        walked.extend(query.until.map(|time| format!("--until={}", written_time(time))));
        walked.push("--end-of-options".into());
        walked.push(query.to.as_ref().map_or_else(|| "HEAD".into(), |to| to.0.clone()));
        walked.extend(query.from.iter().map(|from| format!("^{}", from.0)));
    } else {
        let hashes: Vec<&str> = query.only.iter().map(|revision| revision.0.as_str()).collect();
        let ids: Vec<String> =
            commit_ids(top, &hashes).ok_or_else(|| failed("git did not answer"))?.into_iter().flatten().collect();
        if ids.is_empty() {
            return Ok(none);
        }
        let known: Vec<&str> = ids.iter().map(String::as_str).collect();
        if let Some(off) = commits_off_branch(top, &known) {
            off_branch.extend(ids.iter().zip(off).filter(|(_, off)| *off == Some(true)).map(|(id, _)| id.clone()));
        }
        walked.push("--no-walk=unsorted".into());
        walked.push("--end-of-options".into());
        walked.extend(ids);
    }
    walked.push("--".into());
    // Names, not patterns: a folder may be called `*`.
    let under = |path: &str| if prefix.is_empty() { path.to_owned() } else { format!("{prefix}/{path}") };
    if query.paths.is_empty() {
        walked.extend((!prefix.is_empty()).then(|| prefix.clone()));
    } else {
        walked.extend(query.paths.iter().map(|path| under(path)));
    }
    // Git before 2.31 cannot say what a merge changed: ask again without.
    let (out, cut) = log(top, &["--diff-merges=first-parent"], &walked)
        .or_else(|| log(top, &[], &walked))
        .ok_or_else(|| failed("git did not answer"))?;
    let mut revisions = parse_history(&out);
    let mut truncated = cut;
    // What was cut in the middle is not listed.
    if cut {
        revisions.pop();
    }
    if query.only.is_empty() && revisions.len() > query.limit {
        revisions.truncate(query.limit);
        truncated = true;
    }
    // Git reads some dates loosely, so the window is checked here too.
    if query.only.is_empty() {
        revisions.retain(|revision| {
            query.since.is_none_or(|since| revision.committed >= since)
                && query.until.is_none_or(|until| revision.committed <= until)
        });
    }
    for revision in &mut revisions {
        // The first commit of a shallow clone only seems to add every file.
        if shallow && revision.parents.is_empty() {
            revision.changes.clear();
        }
        if !prefix.is_empty() {
            revision.changes = std::mem::take(&mut revision.changes)
                .into_iter()
                .filter_map(|(kind, path)| Some((kind, path.strip_prefix(&prefix)?.strip_prefix('/')?.to_owned())))
                .collect();
        }
        revision.off_branch = off_branch.contains(&revision.id.0);
    }
    Ok(History { revisions, truncated, shallow })
}

/// `time`, in seconds since 1970, as git reads it without guessing.
fn written_time(time: i64) -> String {
    let since_1970 = std::time::Duration::from_secs(u64::try_from(time).unwrap_or(0));
    crate::memory::rfc3339_at(std::time::UNIX_EPOCH + since_1970)
}

/// The output of `git log` for [`history`], and whether it was cut.
fn log(top: &Path, options: &[&str], walked: &[String]) -> Option<(String, bool)> {
    use std::io::Read as _;
    let mut child = checking(top)
        .env("GIT_ALLOW_PROTOCOL", "")
        .args(["--literal-pathspecs", "log", "--full-history", "--no-renames", "--no-show-signature"])
        .args(["--no-ext-diff", "--no-textconv", "--no-notes", "--no-decorate", "--no-color", "-z", "--name-status"])
        .arg("--format=%x00%x00%H%x00%ct%x00%P%x00%s%x00")
        .args(options)
        .args(walked)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = Vec::new();
    let read = child.stdout.take()?.take(MAX_HISTORY_BYTES).read_to_end(&mut out);
    let cut = out.len() as u64 >= MAX_HISTORY_BYTES;
    if cut {
        let _ = child.kill();
    }
    let ok = child.wait().ok()?.success();
    (read.is_ok() && (ok || cut)).then(|| (String::from_utf8_lossy(&out).into_owned(), cut))
}

/// Reads what [`log`] asks for, field by field as in [`parse_log`].
fn parse_history(out: &str) -> Vec<RevisionSummary> {
    let mut fields = out.split('\0').peekable();
    let mut revisions = Vec::new();
    loop {
        while fields.next_if_eq(&"").is_some() {}
        // The parents of a first commit are an empty field.
        let (Some(id), Some(committed), Some(parents), Some(summary)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            break;
        };
        while fields.next_if_eq(&"").is_some() {}
        let mut changes = Vec::new();
        // The first status follows the line break that ends the header.
        let mut status = fields.next_if(|field| field.starts_with('\n')).map(|field| &field[1..]);
        while let Some(letter) = status {
            let Some(path) = fields.next_if(|field| !field.is_empty()) else { break };
            let kind = match letter {
                "A" => ChangeKind::Added,
                "M" => ChangeKind::Modified,
                "D" => ChangeKind::Deleted,
                _ => ChangeKind::Other,
            };
            changes.push((kind, path.to_owned()));
            status = fields.next_if(|field| !field.is_empty());
        }
        revisions.push(RevisionSummary {
            id: Revision(id.to_owned()),
            parents: parents.split_whitespace().map(|parent| Revision(parent.to_owned())).collect(),
            committed: committed.parse().unwrap_or_default(),
            summary: summary.to_owned(),
            changes,
            off_branch: false,
        });
    }
    revisions
}

/// [`crate::provider::SourceControl::contents_at`] for git: the files are read
/// from the objects of the repository, never from disk, so no link is followed
/// (a link is the text of its target).
pub(crate) fn contents_at(root: &Path, files: &[(Revision, String)], max_bytes: u64) -> Result<Vec<Option<String>>> {
    let failed = |message: &str| CoreError::Git { args: "cat-file".into(), message: message.to_owned() };
    let real = crate::workspace::dunce_canonicalize(root).map_err(|_| failed("the folder cannot be read"))?;
    let top = work_tree(&real).ok_or_else(|| failed("not a git repository"))?;
    let prefix = real.strip_prefix(top).map_err(|_| failed("not a git repository"))?;
    let prefix = prefix.to_string_lossy().replace('\\', "/");
    let mut found: Vec<Option<String>> = vec![None; files.len()];
    let mut asked = Vec::new();
    let mut names = String::new();
    for (i, (revision, path)) in files.iter().enumerate() {
        // One name per line: a path with a line break cannot be asked for.
        if !crate::knowledge::is_commit_hash(&revision.0) || path.chars().any(char::is_control) {
            continue;
        }
        let slash = if prefix.is_empty() { "" } else { "/" };
        names.push_str(&format!("{}:{prefix}{slash}{path}\n", revision.0));
        asked.push(i);
    }
    if asked.is_empty() {
        return Ok(found);
    }
    // First the sizes, so that nothing large is read.
    let sizes = cat_file(top, "--batch-check", names).ok_or_else(|| failed("git did not answer"))?;
    let mut blobs = String::new();
    let mut wanted = Vec::new();
    for (i, line) in asked.into_iter().zip(String::from_utf8_lossy(&sizes).lines()) {
        let words: Vec<&str> = line.split(' ').collect();
        let [id, "blob", size] = words.as_slice() else { continue };
        if crate::knowledge::is_commit_hash(id) && size.parse::<u64>().is_ok_and(|size| size <= max_bytes) {
            blobs.push_str(&format!("{id}\n"));
            wanted.push(i);
        }
    }
    if wanted.is_empty() {
        return Ok(found);
    }
    let contents = cat_file(top, "--batch", blobs).ok_or_else(|| failed("git did not answer"))?;
    // Each is `<id> blob <size>`, a line break, the bytes and a line break.
    let mut rest = contents.as_slice();
    for i in wanted {
        let Some(end) = rest.iter().position(|b| *b == b'\n') else { break };
        let size = std::str::from_utf8(&rest[..end]).ok().and_then(|line| line.rsplit(' ').next()?.parse().ok());
        let Some(size): Option<usize> = size else { break };
        let Some(bytes) = rest.get(end + 1..end + 1 + size) else { break };
        found[i] = String::from_utf8(bytes.to_vec()).ok();
        rest = rest.get(end + 2 + size..).unwrap_or_default();
    }
    Ok(found)
}

/// The standard output of `git cat-file <mode>` given `input`.
fn cat_file(top: &Path, mode: &str, input: String) -> Option<Vec<u8>> {
    use std::io::Write as _;
    let mut child = checking(top)
        .env("GIT_ALLOW_PROTOCOL", "")
        .args(["cat-file", mode])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Written while the answers are read: either pipe may be small.
    let mut stdin = child.stdin.take()?;
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let output = child.wait_with_output().ok().filter(|output| output.status.success())?;
    writer.join().ok()?.ok()?;
    Some(output.stdout)
}

/// The repositories nested in the workspace at `root` whose history may be
/// read: reached through no link, with a `.git` that is a folder, or a file
/// that points into the workspace or into the repository holding it. One that
/// points anywhere else would show the history of another project.
pub fn nested_for_history(root: &Path, max_depth: usize) -> Vec<String> {
    let Ok(real) = crate::workspace::dunce_canonicalize(root) else { return Vec::new() };
    let own = work_tree(&real).and_then(|top| {
        let common = answer(top, &["rev-parse", "--git-common-dir"], &[])?;
        crate::workspace::dunce_canonicalize(&top.join(common.trim_end_matches(['\r', '\n']))).ok()
    });
    let inside = |dir: &Path| dir.starts_with(&real) || own.as_ref().is_some_and(|own| dir.starts_with(own));
    nested_repositories(&real, max_depth)
        .into_iter()
        .filter(|relative| {
            let dir = real.join(relative);
            let Ok(metadata) = crate::fsutil::metadata_without_links(&real, &dir.join(".git")) else { return false };
            if metadata.is_dir() {
                // A folder of its own says nowhere else holds its history.
                return std::fs::symlink_metadata(dir.join(".git/commondir")).is_err();
            }
            if !metadata.is_file() || metadata.len() > 4096 {
                return false;
            }
            let Ok(text) = std::fs::read_to_string(dir.join(".git")) else { return false };
            let Some(target) = text.strip_prefix("gitdir:").map(str::trim) else { return false };
            // Looking at a path of another machine would connect to it.
            let remote = target.starts_with(r"\\") || target.starts_with("//");
            !remote && crate::workspace::dunce_canonicalize(&dir.join(target)).is_ok_and(|target| inside(&target))
        })
        .collect()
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
    fn lists_the_history_of_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        run(root, &["init", "-q", "-b", "main"]).unwrap();
        let all = HistoryQuery { limit: 20, ..HistoryQuery::default() };
        assert_eq!(history(root, &all).unwrap(), History::default(), "no commit yet");
        let git = |args: &[&str]| {
            let who = ["-c", "user.name=a", "-c", "user.email=a@example.com", "-c", "commit.gpgsign=false"];
            run(root, &[&who[..], args].concat()).unwrap()
        };
        let commit = |file: &str, text: &str, message: &str| {
            std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            std::fs::write(root.join(file), text).unwrap();
            git(&["add", "-A"]);
            git(&["commit", "-q", "-m", message]);
        };
        commit("app/a b.txt", "1", "first");
        git(&["checkout", "-q", "-b", "side"]);
        commit("app/side.txt", "1", "side work");
        git(&["checkout", "-q", "main"]);
        commit("other.txt", "1", "elsewhere");
        git(&["merge", "-q", "--no-ff", "side", "-m", "Merge pull request #5 from someone/side"]);
        commit("app/a b.txt", "2", "change");
        git(&["commit", "-q", "--allow-empty", "-m", "nothing"]);

        let found = history(root, &all).unwrap();
        let said: Vec<(&str, usize, Vec<&str>)> = found
            .revisions
            .iter()
            .map(|r| (r.summary.as_str(), r.parents.len(), r.changes.iter().map(|(_, path)| path.as_str()).collect()))
            .collect();
        assert_eq!(said[0], ("nothing", 1, vec![]));
        assert_eq!(said[1], ("change", 1, vec!["app/a b.txt"]));
        assert_eq!(said[2], ("Merge pull request #5 from someone/side", 2, vec!["app/side.txt"]));
        assert_eq!(said.last(), Some(&("first", 0, vec!["app/a b.txt"])));
        assert!(found.revisions.iter().all(|r| r.id.0.len() >= 40 && r.committed > 0 && !r.off_branch));
        assert!(!found.truncated && !found.shallow);
        let some = history(root, &HistoryQuery { limit: 2, ..HistoryQuery::default() }).unwrap();
        assert!(some.truncated && some.revisions.len() == 2);

        // A folder of the repository: its paths, and only what changed it.
        let app = history(&root.join("app"), &all).unwrap();
        let said: Vec<&str> = app.revisions.iter().map(|r| r.summary.as_str()).collect();
        assert!(said.contains(&"change") && !said.contains(&"elsewhere"), "{said:?}");
        assert_eq!(app.revisions[0].changes, [(ChangeKind::Modified, "a b.txt".to_owned())]);
        let side = history(root, &HistoryQuery { paths: vec!["app/side.txt".into()], ..all.clone() }).unwrap();
        assert!(side.revisions.iter().any(|r| r.summary == "side work"));
        assert!(side.revisions.iter().all(|r| r.summary != "change"));
        // A pattern is a name.
        let star = history(root, &HistoryQuery { paths: vec!["app/*".into()], ..all.clone() }).unwrap();
        assert!(star.revisions.is_empty());

        // A range, a time window, and commits by name.
        let first = found.revisions.last().unwrap().id.clone();
        let head = found.revisions[0].id.clone();
        let range = HistoryQuery { from: Some(first.clone()), to: Some(head), ..all.clone() };
        assert_eq!(history(root, &range).unwrap().revisions.len(), found.revisions.len() - 1);
        let later = HistoryQuery { since: Some(found.revisions[0].committed + 100_000), ..all.clone() };
        assert!(history(root, &later).unwrap().revisions.is_empty());
        let before = HistoryQuery { until: Some(0), ..all.clone() };
        assert!(history(root, &before).unwrap().revisions.is_empty());
        let named = HistoryQuery { only: vec![Revision(first.0[..10].into()), Revision("beefbeef".into())], ..all };
        let named = history(root, &named).unwrap().revisions;
        assert_eq!((named.len(), &named[0].id, named[0].off_branch), (1, &first, false));

        // Nothing but a hash is a revision.
        for bad in ["--output=x", "-n1", "HEAD", "main"] {
            let query = HistoryQuery { to: Some(Revision(bad.into())), limit: 1, ..HistoryQuery::default() };
            assert!(history(root, &query).is_err(), "{bad}");
        }
        assert!(history(&root.join("missing"), &HistoryQuery::default()).is_err());

        // Files as they were.
        let old = |path: &str, max| {
            contents_at(&root.join("app"), &[(first.clone(), path.to_owned())], max).unwrap().remove(0)
        };
        assert_eq!(old("a b.txt", 10).as_deref(), Some("1"));
        assert_eq!(old("a b.txt", 0), None, "too large");
        assert_eq!(old("side.txt", 10), None, "not there yet");
        let both = [(first.clone(), "none".to_owned()), (first.clone(), "app/a b.txt".to_owned())];
        assert_eq!(contents_at(root, &both, 10).unwrap(), [None, Some("1".to_owned())]);

        // A shallow clone says so, and its first commit does not seem to add everything.
        let copy = tempfile::tempdir().unwrap();
        let url = format!("file://{}", root.to_string_lossy().replace('\\', "/"));
        run(copy.path(), &["clone", "-q", "--depth", "1", &url, "."]).unwrap();
        let cut = history(copy.path(), &HistoryQuery { limit: 20, ..HistoryQuery::default() }).unwrap();
        assert!(cut.shallow);
        assert_eq!((cut.revisions.len(), cut.revisions[0].changes.len()), (1, 0));
    }

    #[test]
    fn parses_status_lines() {
        let out = " 1a2b3c libs/core (v1.0.0)\n+4d5e6f libs/ui (heads/main)\n-7a8b9c libs/missing\n 0f0f0f deep/path with space\n";
        assert_eq!(parse_submodule_status(out), vec!["deep/path with space", "libs/core", "libs/ui"]);
    }
}
