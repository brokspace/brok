//! `pack-recall`: how often `brok pack` finds the files a task touches,
//! replayed from git history (brokspace/brok#71, ported from the evaluation
//! of brok-context-lab).
//!
//! A repository is read at a **split** commit through git objects (no
//! checkout): its tree becomes the workspace that brok indexes, with a
//! history of one commit. Every later commit with one parent is a candidate
//! **task**: its message is the task text, the files it changed that existed
//! at the split are the right answer. Nothing after the split reaches the
//! workspace, so the answer cannot leak into the index (pinned by a test).
//!
//! Only counts and ratios leave this module: no path, message or source text
//! goes into a report.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::fixture::Rng;
use crate::report::Quality;

/// Commits changing more indexable files than this are not tasks
/// (refactors, formatting).
pub const MAX_TASK_FILES: usize = 15;
/// Most tasks of one run.
pub const MAX_TASKS: usize = 100;
/// Token budget of each `brok pack` (its default).
pub const PACK_TOKENS: usize = 6_000;

/// Files that change with almost every commit: they say nothing about a task.
const EVERY_COMMIT: &[&str] = &[
    "changelog.md",
    "cargo.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "poetry.lock",
    "go.sum",
    "uv.lock",
    "gemfile.lock",
    "composer.lock",
];
const SKIP_DIRS: &[&str] = &[
    ".git",
    ".idea",
    ".vscode",
    ".next",
    ".venv",
    "__pycache__",
    "bin",
    "build",
    "coverage",
    "dist",
    "node_modules",
    "obj",
    "out",
    "target",
    "vendor",
    "venv",
    ".brokspace",
];
const BINARY_EXT: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "ico", "webp", "svg", "pdf", "zip", "gz", "tgz", "jar", "war", "class", "so", "dylib",
    "dll", "exe", "woff", "woff2", "ttf", "eot", "mp4", "mp3", "bin", "lock", "min.js", "map", "xlsx", "docx", "pptx",
];

/// Whether a changed file can be part of a task's answer.
pub fn indexable(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    !lower.split('/').any(|part| SKIP_DIRS.contains(&part))
        && !EVERY_COMMIT.contains(&name)
        && !BINARY_EXT.iter().any(|ext| name.ends_with(&format!(".{ext}")))
}

/// A task taken from a commit.
#[derive(Debug, Clone)]
pub struct Task {
    /// The commit message (subject and first paragraph of the body).
    pub text: String,
    /// Changed files that existed at the split.
    pub truth: Vec<String>,
}

/// One commit and the paths it changed.
#[derive(Debug, Clone)]
struct Commit {
    parents: usize,
    subject: String,
    body: String,
    files: Vec<String>,
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .output()
        .context("run git (is it installed?)")?;
    if !out.status.success() {
        bail!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The full hash of the commit `rev` names.
#[cfg(test)]
fn resolve(repo: &Path, rev: &str) -> Result<String> {
    Ok(git(repo, &["rev-parse", "--verify", &format!("{rev}^{{commit}}")])?.trim().to_owned())
}

/// The default split: a quarter of the first-parent history back from
/// `HEAD`, between 1 and 150 commits.
pub fn default_split(repo: &Path) -> Result<String> {
    let chain = git(repo, &["rev-list", "--first-parent", "HEAD"])?;
    let chain: Vec<&str> = chain.lines().collect();
    if chain.len() < 8 {
        bail!("{} has {} commits on its main line: pack-recall needs at least 8", repo.display(), chain.len());
    }
    Ok(chain[(chain.len() / 4).clamp(1, 150)].to_owned())
}

fn log(repo: &Path, range: &str) -> Result<Vec<Commit>> {
    let out = git(
        repo,
        &["log", "--no-merges", "-M", "--name-only", "--max-count=5000", "--format=%x1e%P%x1f%s%x1f%b%x1f", range],
    )?;
    Ok(out
        .split('\x1e')
        .filter_map(|record| {
            let mut parts = record.splitn(4, '\x1f');
            let parents = parts.next()?.split_whitespace().count();
            let subject = parts.next()?.trim().to_owned();
            let body = parts.next()?.trim().to_owned();
            let files = parts.next()?.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect();
            Some(Commit { parents, subject, body, files })
        })
        .collect())
}

/// Paths and blob ids of the regular files of `rev` (no links, no submodules).
fn tree(repo: &Path, rev: &str) -> Result<Vec<(String, String)>> {
    let out = git(repo, &["ls-tree", "-r", "-z", "--full-tree", rev])?;
    Ok(out
        .split('\0')
        .filter_map(|entry| {
            let (meta, path) = entry.split_once('\t')?;
            let fields: Vec<&str> = meta.split_whitespace().collect();
            (fields.len() == 3 && fields[1] == "blob" && fields[0] != "120000")
                .then(|| (path.to_owned(), fields[2].to_owned()))
        })
        .collect())
}

/// Writes the files of `split` under `dest` from git objects and returns
/// their paths. Nothing else of the repository is read.
pub fn snapshot(repo: &Path, split: &str, dest: &Path) -> Result<BTreeSet<String>> {
    let entries = tree(repo, split)?;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("run git cat-file")?;
    let mut stdin = child.stdin.take().context("git's input")?;
    let input: String = entries.iter().map(|(_, id)| format!("{id}\n")).collect();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let mut out = BufReader::new(child.stdout.take().context("git's output")?);
    let mut paths = BTreeSet::new();
    for (path, _) in &entries {
        let mut header = String::new();
        out.read_line(&mut header)?;
        let size = header.split_whitespace().nth(2).and_then(|s| s.parse::<usize>().ok());
        let Some(size) = size else { bail!("git cat-file has no object for {path}") };
        let mut buf = vec![0; size + 1];
        out.read_exact(&mut buf)?;
        buf.pop();
        let target = dest.join(path);
        std::fs::create_dir_all(target.parent().unwrap_or(dest))?;
        std::fs::write(&target, buf).with_context(|| format!("write {}", target.display()))?;
        paths.insert(path.clone());
    }
    writer.join().map_err(|_| anyhow::anyhow!("git cat-file writer panicked"))??;
    child.wait()?;
    Ok(paths)
}

/// Makes `ws` (a [`snapshot`]) a repository whose history is the history of
/// `split` and nothing after it, for engines that read history (ADR 0044):
/// fetching one commit brings its ancestors only.
pub fn with_history(repo: &Path, split: &str, ws: &Path) -> Result<()> {
    // Not canonicalized: git does not take a Windows `\\?\` path as a repository.
    let repo = std::path::absolute(repo).with_context(|| format!("read {}", repo.display()))?;
    git(ws, &["init", "-q", "-b", "main"])?;
    git(ws, &["fetch", "-q", "--no-tags", &repo.to_string_lossy(), split])?;
    git(ws, &["reset", "-q", split])?;
    Ok(())
}

/// Tasks from the commits after `split`, oldest first, with answers limited
/// to `existing` (the files of the split).
pub fn tasks(repo: &Path, split: &str, existing: &BTreeSet<String>) -> Result<Vec<Task>> {
    let mut commits = log(repo, &format!("{split}..HEAD"))?;
    commits.reverse();
    Ok(commits.iter().filter_map(|c| task(c, existing)).take(MAX_TASKS).collect())
}

fn task(commit: &Commit, existing: &BTreeSet<String>) -> Option<Task> {
    let subject = commit.subject.trim();
    let lower = subject.to_lowercase();
    if commit.parents != 1
        || subject.chars().count() < 10
        || lower.starts_with("revert")
        || lower.contains("bump")
        || lower.starts_with("release")
    {
        return None;
    }
    let changed: Vec<&String> = commit.files.iter().filter(|p| indexable(p)).collect();
    let truth: Vec<String> = changed.iter().filter(|p| existing.contains(p.as_str())).map(|p| p.to_string()).collect();
    if changed.len() > MAX_TASK_FILES || truth.is_empty() {
        return None;
    }
    let body: String = commit.body.split("\n\n").next().unwrap_or("").chars().take(300).collect();
    let text = if body.trim().is_empty() { subject.to_owned() } else { format!("{subject}\n{}", body.trim()) };
    Some(Task { text, truth })
}

/// Code files of a `brok pack --json`, in pack order, each once, and the
/// pack's text (what a model would get).
pub fn pack_files(json: &str) -> Result<(Vec<String>, String)> {
    let pack: serde_json::Value =
        serde_json::from_str(json).context("brok pack --json printed something unexpected")?;
    let mut files: Vec<String> = Vec::new();
    for item in pack.get("items").and_then(|i| i.as_array()).into_iter().flatten() {
        if item.get("section").and_then(|s| s.as_str()) != Some("code") {
            continue;
        }
        if let Some(path) = item.get("path").and_then(|p| p.as_str())
            && !files.iter().any(|f| f == path)
        {
            files.push(path.to_owned());
        }
    }
    let text = pack.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_owned();
    Ok((files, text))
}

fn recall(hits: &[String], truth: &[String], k: usize) -> f64 {
    hits.iter().take(k).filter(|h| truth.contains(h)).count() as f64 / truth.len() as f64
}

/// Ranking metrics of `hits` against `truth`, for one task.
pub fn score(hits: &[String], truth: &[String]) -> Quality {
    let first = hits.iter().position(|h| truth.contains(h));
    let dcg: f64 = hits
        .iter()
        .take(10)
        .enumerate()
        .filter(|(_, h)| truth.contains(h))
        .map(|(i, _)| 1.0 / (i as f64 + 2.0).log2())
        .sum();
    let ideal: f64 = (0..truth.len().min(10)).map(|i| 1.0 / (i as f64 + 2.0).log2()).sum();
    Quality {
        tasks: 1,
        recall_5: recall(hits, truth, 5),
        recall_10: recall(hits, truth, 10),
        recall_20: recall(hits, truth, 20),
        precision_10: hits.iter().take(10).filter(|h| truth.contains(h)).count() as f64 / 10.0,
        mrr: first.map_or(0.0, |p| 1.0 / (p as f64 + 1.0)),
        ndcg_10: if ideal > 0.0 { dcg / ideal } else { 0.0 },
        hit_10: if first.is_some_and(|p| p < 10) { 1.0 } else { 0.0 },
        pack_tokens: 0.0,
    }
}

/// The mean of per-task metrics, rounded to 4 decimals so every platform
/// prints the same numbers.
pub fn mean(all: &[Quality]) -> Quality {
    let n = all.len().max(1) as f64;
    let avg = |f: fn(&Quality) -> f64| (all.iter().map(f).sum::<f64>() / n * 10_000.0).round() / 10_000.0;
    Quality {
        tasks: all.len() as u64,
        recall_5: avg(|m| m.recall_5),
        recall_10: avg(|m| m.recall_10),
        recall_20: avg(|m| m.recall_20),
        precision_10: avg(|m| m.precision_10),
        mrr: avg(|m| m.mrr),
        ndcg_10: avg(|m| m.ndcg_10),
        hit_10: avg(|m| m.hit_10),
        pack_tokens: (all.iter().map(|m| m.pack_tokens).sum::<f64>() / n).round(),
    }
}

/// Topics of the synthetic history: a module name and its own words.
const TOPICS: [(&str, [&str; 4]); 10] = [
    ("billing", ["invoice", "tax", "refund", "currency"]),
    ("auth", ["token", "session", "password", "login"]),
    ("search", ["query", "ranking", "snippet", "stemmer"]),
    ("upload", ["chunk", "resume", "checksum", "multipart"]),
    ("notify", ["email", "webhook", "digest", "template"]),
    ("cache", ["eviction", "ttl", "warmup", "bucket"]),
    ("report", ["chart", "export", "csv", "summary"]),
    ("profile", ["avatar", "nickname", "locale", "timezone"]),
    ("schedule", ["cron", "reminder", "calendar", "recurrence"]),
    ("audit", ["trail", "retention", "actor", "redact"]),
];
/// Words every module uses: they blur lexical matches like real code does.
const SHARED: [&str; 8] = ["config", "error", "retry", "request", "handler", "status", "limit", "client"];
const VERBS: [&str; 8] = ["fix", "handle", "support", "validate", "speed up", "log", "rename", "clean up"];
const KINDS: [&str; 4] = ["fix", "feat", "perf", "refactor"];
/// Files of every topic.
const ROLES: [(&str, &str); 4] = [("handler", "rs"), ("model", "py"), ("client", "ts"), ("store", "go")];
/// Commits of the synthetic history; the default split is 30 back.
pub const HISTORY_COMMITS: usize = 120;
/// The commit (0-based) that adds a file after the split, for the leakage test.
pub const LATE_FILE_COMMIT: usize = 95;
/// The file added after the split.
pub const LATE_FILE: &str = "src/billing/ledger.rs";

fn source(topic: &str, words: &[&str; 4], role: &str, ext: &str, rng: &mut Rng) -> String {
    let mut out = String::new();
    for n in 0..6 {
        let word = words[(n + role.len()) % 4];
        let shared = rng.pick(&SHARED);
        let _ = match ext {
            "rs" => writeln!(out, "/// {topic}: {word} {shared}\npub fn {word}_{shared}_{n}() -> u32 {{ {n} }}\n"),
            "py" => {
                writeln!(out, "def {word}_{shared}_{n}():\n    \"\"\"{topic} {word} {shared}\"\"\"\n    return {n}\n")
            }
            "ts" => {
                writeln!(out, "// {topic} {word} {shared}\nexport function {word}_{shared}_{n}() {{ return {n}; }}\n")
            }
            _ => writeln!(out, "// {topic} {word} {shared}\nfunc {word}_{shared}_{n}() int {{ return {n} }}\n"),
        };
    }
    out
}

fn blob(stream: &mut String, path: &str, content: &str) {
    let _ = write!(stream, "M 100644 inline {path}\ndata {}\n{content}\n", content.len());
}

/// Creates the synthetic repository of the `small` fixture in `dir` (a bare
/// repository, made with `git fast-import`): 10 modules of 4 files and
/// [`HISTORY_COMMITS`] commits from a fixed seed, with fixed dates, so its
/// split, tasks and numbers are the same everywhere. Later commits include
/// noise a real history has: a file from another module, vague subjects,
/// version bumps, a revert, and a file added after the split.
pub fn synthetic_repo(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    git(dir, &["init", "-q", "--bare"])?;
    let mut rng = Rng(0x5EED_0F7A_5C20_2026);
    let mut files: Vec<(String, String)> = Vec::new();
    for (topic, words) in TOPICS {
        for (role, ext) in ROLES {
            files.push((format!("src/{topic}/{role}.{ext}"), source(topic, &words, role, ext, &mut rng)));
        }
    }
    let mut stream = String::new();
    for i in 0..HISTORY_COMMITS {
        let t = rng.below(TOPICS.len() as u64) as usize;
        let (topic, words) = TOPICS[t];
        let mut touched: Vec<usize> = Vec::new();
        let message = if i == 0 {
            touched.extend(0..files.len());
            "initial import of the service".to_owned()
        } else if i == LATE_FILE_COMMIT {
            files.push((LATE_FILE.to_owned(), "pub fn ledger_invoice_refund() -> u32 { 0 }\n".to_owned()));
            touched.extend([files.len() - 1, 0]);
            "feat(billing): keep a ledger of invoice refunds".to_owned()
        } else if i > LATE_FILE_COMMIT && i % 7 == 0 {
            touched.push(files.iter().position(|(p, _)| p == LATE_FILE).unwrap_or(0));
            "fix(billing): ledger totals for partial refunds".to_owned()
        } else if i % 17 == 0 {
            touched.push(t * ROLES.len());
            format!("chore: bump version to 0.{i}.0")
        } else if i % 29 == 0 {
            touched.push(t * ROLES.len() + 1);
            format!("Revert \"{topic}: last change\"")
        } else {
            let count = 1 + rng.below(3) as usize;
            for _ in 0..count {
                let f = t * ROLES.len() + rng.below(ROLES.len() as u64) as usize;
                if !touched.contains(&f) {
                    touched.push(f);
                }
            }
            if rng.below(4) == 0 {
                let other = rng.below((TOPICS.len() * ROLES.len()) as u64) as usize;
                if !touched.contains(&other) {
                    touched.push(other);
                }
            }
            let kind = rng.pick(&KINDS);
            let verb = rng.pick(&VERBS);
            let shared = rng.pick(&SHARED);
            if rng.below(5) == 0 {
                format!("{kind}: {verb} the {shared} path")
            } else {
                let word = words[rng.below(4) as usize];
                format!("{kind}({topic}): {verb} {word} {shared}")
            }
        };
        let time = 1_700_000_000 + i * 3_600;
        let _ = write!(
            stream,
            "commit refs/heads/main\ncommitter bench <bench@example.invalid> {time} +0000\ndata {}\n{message}\n",
            message.len()
        );
        for f in touched {
            if i > 0 && !(i == LATE_FILE_COMMIT && files[f].0 == LATE_FILE) {
                let _ = writeln!(files[f].1, "// change {i}");
            }
            let (path, content) = &files[f];
            blob(&mut stream, path, content);
        }
    }
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .context("run git (is it installed?)")?;
    child.stdin.take().context("git's input")?.write_all(stream.as_bytes())?;
    anyhow::ensure!(child.wait()?.success(), "git fast-import failed");
    git(dir, &["symbolic-ref", "HEAD", "refs/heads/main"])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scores_rankings() {
        let truth = vec!["a".to_string(), "b".to_string()];
        let hits: Vec<String> = ["x", "a", "y", "b"].iter().map(|s| s.to_string()).collect();
        let m = score(&hits, &truth);
        assert_eq!((m.recall_5, m.mrr, m.hit_10), (1.0, 0.5, 1.0));
        assert!(m.ndcg_10 > 0.0 && m.ndcg_10 < 1.0);
        assert_eq!(score(&[], &truth).recall_10, 0.0);
        assert_eq!(mean(&[score(&hits, &truth), score(&[], &truth)]).hit_10, 0.5);
    }

    #[test]
    fn lockfiles_and_build_output_are_never_answers() {
        assert!(indexable("src/a.rs"));
        assert!(!indexable("Cargo.lock") && !indexable("CHANGELOG.md") && !indexable("target/x.rs"));
    }

    #[test]
    fn reads_code_files_of_a_pack_once_in_order() {
        let json = r#"{"items":[{"section":"decisions","path":"d.md"},{"section":"code","path":"b.rs"},
            {"section":"code","path":"a.rs"},{"section":"code","path":"b.rs"}],"text":"pack"}"#;
        assert_eq!(pack_files(json).unwrap(), (vec!["b.rs".to_owned(), "a.rs".to_owned()], "pack".to_owned()));
    }

    /// The leakage rule: a file added after the split is in neither the
    /// workspace nor any answer, and the history is fixed.
    #[test]
    fn nothing_after_the_split_leaks() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo.git");
        synthetic_repo(&repo).unwrap();
        let split = default_split(&repo).unwrap();
        let chain = git(&repo, &["rev-list", "--count", &split]).unwrap();
        assert_eq!(chain.trim(), (HISTORY_COMMITS - 30).to_string(), "split 30 commits back");
        assert!(git(&repo, &["log", "--format=%s", &format!("{split}..HEAD")]).unwrap().contains("ledger"));

        let ws = tmp.path().join("ws");
        let files = snapshot(&repo, &split, &ws).unwrap();
        assert_eq!(files.len(), TOPICS.len() * ROLES.len());
        assert!(!files.contains(LATE_FILE) && !ws.join(LATE_FILE).exists());
        assert!(!ws.join(".git").exists(), "no history goes into the workspace");

        let tasks = tasks(&repo, &split, &files).unwrap();
        assert!(tasks.len() >= 15, "{} tasks", tasks.len());
        assert!(tasks.iter().all(|t| !t.truth.iter().any(|p| p == LATE_FILE)));
        assert!(tasks.iter().any(|t| t.text.contains("ledger of invoice refunds")), "kept, without the new file");
        assert!(tasks.iter().all(|t| !t.text.contains("bump") && !t.text.starts_with("Revert")));

        // With its history: the split's commits, none after.
        with_history(&repo, &split, &ws).unwrap();
        assert_eq!(git(&ws, &["rev-list", "--count", "HEAD"]).unwrap().trim(), chain.trim());
        assert!(git(&ws, &["status", "--porcelain"]).unwrap().trim().is_empty(), "the files are the split's");
        assert!(!git(&ws, &["log", "--format=%s"]).unwrap().contains("ledger"));

        // Same seed, same repository: the hashes, and so everything after, match.
        let again = tmp.path().join("again.git");
        synthetic_repo(&again).unwrap();
        assert_eq!(resolve(&repo, "HEAD").unwrap(), resolve(&again, "HEAD").unwrap());
    }
}
