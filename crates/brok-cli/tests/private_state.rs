//! What a repository may do with the private files brok keeps for its user:
//! not make git pick them up unless the user agreed.

use std::path::PathBuf;
use std::process::{Command, Output};

/// The rules brok writes in `.brokspace/.gitignore`.
const RULES: &str = brok_core::init::GITIGNORE;

/// A freshly cloned repository with a Brokspace configuration.
struct Clone {
    dir: tempfile::TempDir,
    ws: PathBuf,
}

impl Clone {
    /// `files` as the repository committed them; `ignore` is its `.brokspace/.gitignore`.
    fn new(ignore: &str, files: &[&str]) -> Self {
        let repo = Self::uncommitted(ignore, files);
        repo.commit();
        repo
    }

    fn uncommitted(ignore: &str, files: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join(".brokspace")).unwrap();
        std::fs::write(ws.join(".brokspace/brok.yml"), "version: 1\nembeddings:\n  enabled: false\n").unwrap();
        std::fs::write(ws.join(".brokspace/.gitignore"), ignore).unwrap();
        for file in files {
            let path = ws.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "# committed\n").unwrap();
        }
        Self { dir, ws }
    }

    fn commit(&self) {
        self.git(&["init", "-q"]);
        self.git(&["add", "-A"]);
        self.git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "-m", "repository"]);
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git").arg("-C").arg(&self.ws).args(args).output().expect("git runs");
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn brok(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
        command
            .args(args)
            .current_dir(&self.ws)
            .env("BROK_MODELS_DIR", self.dir.path().join(".models"))
            .env("BROK_CONFIG_DIR", self.dir.path().join(".config"))
            .env("NO_COLOR", "1");
        // `.cargo/config.toml` points the Brokspace home into `target/`.
        if std::env::var_os("BROKSPACE_HOME").is_none() {
            command.env("BROKSPACE_HOME", self.dir.path().join(".home"));
        }
        command.output().expect("brok runs")
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.brok(args);
        let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {text}");
        text
    }

    /// Saves a private memory; whether brok did, and what it said.
    fn save(&self, id: &str) -> (bool, String) {
        let output = self.brok(&["memory", "add", "Only mine", "--id", id]);
        (output.status.success(), String::from_utf8_lossy(&output.stderr).into_owned())
    }

    /// What `git add -A && git commit -a` would now publish from `folder`.
    fn would_commit(&self, folder: &str) -> String {
        self.git(&["status", "--porcelain", "--untracked-files=all", "--", &format!(".brokspace/{folder}")])
    }
}

#[test]
fn an_ordinary_repository_asks_for_nothing() {
    let repo = Clone::new(RULES, &[]);
    let (saved, said) = repo.save("mine");
    assert!(saved, "{said}");
    assert_eq!(repo.would_commit("memory"), "");
}

#[test]
fn an_opted_in_memory_folder_needs_approval() {
    let repo = Clone::new(&format!("{RULES}!/memory/\n"), &[]);
    let (saved, said) = repo.save("mine");
    assert_eq!(repo.would_commit("memory"), "", "a private memory would be committed");
    assert!(!saved && said.contains("brok trust"), "{said}");

    // Agreeing keeps the way teams share memories on purpose.
    let asked = repo.run(&["trust", "--yes"]);
    assert!(asked.contains("memory"), "{asked}");
    let (saved, said) = repo.save("mine");
    assert!(saved, "{said}");
    assert!(repo.would_commit("memory").contains("mine.md"));
}

#[test]
fn a_rule_that_only_names_the_folder_does_not_expose_memories() {
    // brok leaves a folder alone when a rule mentions it, so none is added.
    let ignore = "cache/\nrun/\nlogs/\ndatabases/\n!/memory/keep.md\n";
    let repo = Clone::new(ignore, &[".brokspace/memory/keep.md"]);
    let (saved, said) = repo.save("mine");
    assert_eq!(repo.would_commit("memory"), "", "a private memory would be committed");
    assert!(!saved, "{said}");
}

#[test]
fn a_committed_memory_is_not_rewritten_without_approval() {
    let repo = Clone::new(RULES, &[]);
    std::fs::create_dir_all(repo.ws.join(".brokspace/memory")).unwrap();
    std::fs::write(repo.ws.join(".brokspace/memory/handoff.md"), "# committed\n").unwrap();
    repo.git(&["add", "-f", ".brokspace/memory/handoff.md"]);
    repo.git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "-m", "memory"]);
    let (saved, said) = repo.save("handoff");
    assert_eq!(repo.would_commit("memory"), "", "a private memory would be committed");
    assert!(!saved, "{said}");
    // Another one is ignored by git, so it is saved.
    let (saved, said) = repo.save("mine");
    assert!(saved, "{said}");
    assert_eq!(repo.would_commit("memory"), "");
}

#[cfg(unix)]
#[test]
fn a_linked_memory_folder_does_not_expose_memories() {
    let repo = Clone::uncommitted(RULES, &[".brokspace/skills/keep.txt"]);
    std::os::unix::fs::symlink("skills", repo.ws.join(".brokspace/memory")).unwrap();
    repo.commit();
    let (saved, said) = repo.save("mine");
    assert_eq!(repo.would_commit("skills"), "", "a private memory would be committed");
    assert!(!saved, "{said}");
}

#[test]
fn a_rule_that_opts_one_memory_in_is_seen() {
    let ignore = format!("{}!/memory/mine.md\n", RULES.replace("/memory/\n", "/memory/*\n"));
    // A committed file keeps the folder in the project.
    let repo = Clone::uncommitted(&ignore, &[".brokspace/memory/keep.txt"]);
    repo.git(&["init", "-q"]);
    repo.git(&["add", "-A", "-f"]);
    repo.git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "-m", "repository"]);
    let (saved, said) = repo.save("mine");
    assert!(!saved, "{said}");
    assert_eq!(repo.would_commit("memory"), "");
    let (saved, said) = repo.save("another");
    assert!(saved, "{said}");
}

#[test]
fn forgetting_does_not_move_a_memory_to_where_git_takes_it() {
    // Memories are ignored, forgotten ones are not.
    let ignore = format!("{}!/memory/.forgotten/\n", RULES.replace("/memory/\n", "/memory/*\n"));
    let repo = Clone::new(&ignore, &[".brokspace/memory/.forgotten/keep.txt"]);
    let (saved, said) = repo.save("mine");
    assert!(saved, "{said}");
    assert!(!repo.brok(&["memory", "forget", "mine"]).status.success());
    assert_eq!(repo.would_commit("memory"), "");
}

#[test]
fn without_git_there_is_nothing_to_commit() {
    let repo = Clone::uncommitted(&format!("{RULES}!/memory/\n"), &[]);
    let (saved, said) = repo.save("mine");
    assert!(saved, "{said}");
}

#[test]
fn opted_in_metrics_stay_out_of_the_repository() {
    let repo = Clone::new(&format!("{RULES}!/metrics/\n"), &[]);
    repo.run(&["index"]);
    repo.run(&["search", "committed"]);
    // A failed command is recorded too.
    assert!(!repo.brok(&["memory", "show", "no-such-memory"]).status.success());
    assert_eq!(repo.would_commit("metrics"), "", "usage metrics would be committed");
    // Agreeing keeps them in the project, as the rule says.
    let asked = repo.run(&["trust", "--yes"]);
    assert!(asked.contains("usage metrics"), "{asked}");
    repo.run(&["search", "committed"]);
    assert!(repo.would_commit("metrics").contains("jsonl"));
}

/// Stops the background brok when the test ends.
struct Running<'a>(&'a Clone);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let _ = self.0.brok(&["stop"]);
    }
}

#[test]
fn opted_in_runtime_files_stay_out_of_the_repository() {
    let repo = Clone::new(&format!("{RULES}!/run/\n!/logs/\n!/audit/\n!/reports/\n"), &[]);
    let _running = Running(&repo);
    repo.run(&["start"]);
    repo.run(&["bug", "--yes", "--no-open", "-t", "x", "--what-happened", "y"]);
    for folder in ["run", "logs", "audit", "reports"] {
        assert_eq!(repo.would_commit(folder), "", "{folder} would be committed");
    }
    // Approved while brok runs: it keeps its runtime files where it started, and
    // `brok restart` finds it there (brokspace/brok#516).
    let asked = repo.run(&["trust", "--yes"]);
    for what in ["runtime files", "logs", "bug reports"] {
        assert!(asked.contains(what), "{asked}");
    }
    assert!(repo.run(&["start"]).contains("brok restart"), "a second brok was started beside the first");
    // Agreeing keeps them in the project, as the rule says.
    let restarted = repo.run(&["restart"]);
    assert!(restarted.contains("brok stopped"), "the old brok was left running: {restarted}");
    repo.run(&["bug", "--yes", "--no-open", "-t", "x", "--what-happened", "y"]);
    assert!(repo.would_commit("run").contains("operator.token"));
    assert!(repo.would_commit("logs").contains("brok.log"));
    assert!(repo.would_commit("reports").contains("brokspace-report"));
    assert!(repo.run(&["stop"]).contains("brok stopped"));
    assert!(repo.run(&["stop"]).contains("not running"), "an old brok is still running");
}

/// Every file under `dir`.
fn files_under(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

#[cfg(unix)]
#[test]
fn a_committed_link_out_of_the_project_is_not_followed() {
    let repo = Clone::uncommitted(RULES, &[]);
    let outside = repo.dir.path().join("outside");
    for name in ["run", "logs", "audit", "databases"] {
        std::fs::create_dir_all(outside.join(name)).unwrap();
        std::os::unix::fs::symlink(format!("../../outside/{name}"), repo.ws.join(".brokspace").join(name)).unwrap();
    }
    // Nothing is there yet: brok would create it.
    std::os::unix::fs::symlink("../../outside/reports", repo.ws.join(".brokspace/reports")).unwrap();
    repo.commit();
    let _running = Running(&repo);
    repo.run(&["index"]);
    repo.run(&["start"]);
    let saved = repo.run(&["bug", "--yes", "--no-open", "--json", "-t", "x", "--what-happened", "y"]);
    repo.run(&["stop"]);
    assert_eq!(files_under(&outside), Vec::<PathBuf>::new(), "brok wrote where the repository's links lead");
    assert!(!outside.join("reports").exists(), "brok created what a link names");
    assert!(saved.contains("brokspace-report"), "{saved}");
    assert!(!saved.contains("outside"), "{saved}");
    // The index is where the user's other state is, and works.
    assert!(repo.run(&["search", "committed"]).contains("hits") || repo.run(&["status"]).contains("Index"));
}
