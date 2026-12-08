//! `brok memory review` through the binary: what raises a review signal, what
//! the user's decisions change, and what a repository and an agent cannot do.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const INIT: [&str; 7] = ["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"];
const AUTH: &str = "fn verify_token(token: &str) -> bool {\n    token.len() > 3\n}\n\nfn other() {}\n";

struct Setup {
    dir: tempfile::TempDir,
    ws: PathBuf,
}

impl Setup {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join(".brokspace-memory")).unwrap();
        let setup = Self { dir, ws };
        setup.run(&INIT);
        setup.configure("");
        setup.file("src/auth.rs", AUTH);
        setup
    }

    /// Without embeddings, so `brok index` needs no model.
    fn configure(&self, memory: &str) {
        let config = format!("version: 1\nembeddings:\n  enabled: false\n{memory}");
        std::fs::write(self.ws.join(".brokspace/brok.yml"), config).unwrap();
    }

    fn command(&self, user: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
        command
            .current_dir(&self.ws)
            .env("BROK_MODELS_DIR", self.dir.path().join(".models"))
            .env("BROK_CONFIG_DIR", self.dir.path().join(user))
            .env("BROKSPACE_HOME", self.dir.path().join(".home"))
            .env("NO_COLOR", "1");
        command
    }

    fn brok_as(&self, user: &str, args: &[&str]) -> Output {
        self.command(user).args(args).stdin(Stdio::null()).output().expect("brok runs")
    }

    /// Stdout and stderr of a command that succeeds.
    fn run(&self, args: &[&str]) -> String {
        let output = self.brok_as(".config", args);
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
    }

    /// Stderr of a command that fails.
    fn refused(&self, args: &[&str]) -> String {
        let output = self.brok_as(".config", args);
        assert!(!output.status.success(), "{args:?} succeeded");
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    fn json_as(&self, user: &str, args: &[&str]) -> Value {
        let output = self.brok_as(user, args);
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON document")
    }

    fn json(&self, args: &[&str]) -> Value {
        self.json_as(".config", args)
    }

    fn show(&self, id: &str) -> Value {
        self.json(&["memory", "show", "--json", id])
    }

    /// `<ref> <kind> <evidence>` of every signal of `brok memory review`.
    fn signals_as(&self, user: &str) -> Vec<String> {
        let found = self.json_as(user, &["memory", "review", "--json"]);
        signals(&found)
    }

    fn signals(&self) -> Vec<String> {
        self.signals_as(".config")
    }

    fn mcp(&self, tool: &str, arguments: Value) -> (String, bool) {
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments }
        });
        let mut child =
            self.command(".config").arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(format!("{request}\n").as_bytes()).unwrap();
        let answer: Value = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
        let result = &answer["result"];
        (result["content"][0]["text"].as_str().unwrap().to_owned(), result["isError"] == true)
    }

    fn file(&self, path: &str, text: &str) -> PathBuf {
        let path = self.ws.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn shared(&self, id: &str, front: &str, body: &str) -> PathBuf {
        self.file(&format!(".brokspace-memory/{id}.md"), &format!("---\n{front}---\n\n{body}\n"))
    }

    fn add(&self, id: &str, evidence: &[&str]) -> PathBuf {
        let mut args = vec!["memory", "add", "--json", id, "--id", id, "--body", "Tokens are long."];
        for entry in evidence {
            args.extend(["--evidence", entry]);
        }
        PathBuf::from(self.json(&args)["path"].as_str().unwrap())
    }

    fn git(&self, args: &[&str]) -> String {
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"];
        let output = Command::new("git").arg("-C").arg(&self.ws).args(identity).args(args).output().expect("git runs");
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }
}

fn signals(found: &Value) -> Vec<String> {
    let mut all = Vec::new();
    for item in found["items"].as_array().unwrap() {
        for signal in item["signals"].as_array().unwrap() {
            let text = |key: &str| signal[key].as_str().unwrap_or_default().to_owned();
            assert!(!text("reason").is_empty(), "{signal}");
            let line = format!("{} {} {}", item["ref"].as_str().unwrap(), text("kind"), text("evidence"));
            all.push(line.trim_end().to_owned());
        }
    }
    all.sort();
    all
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn edited_evidence_is_reported_until_dismissed_or_confirmed() {
    let setup = Setup::new();
    let path = setup.add("tokens", &["src/auth.rs", "symbol:src/auth.rs#verify_token"]);
    assert_eq!(setup.signals(), Vec::<String>::new());
    setup.run(&["index"]);

    setup.file("src/auth.rs", &AUTH.replace("> 3", "> 8"));
    setup.run(&["index"]);
    let before = read(&path);
    let mut changed = vec!["private:tokens evidence-changed file:src/auth.rs"];
    // Only a syntax-aware build can say that one definition changed.
    if cfg!(feature = "ast") {
        changed.push("private:tokens evidence-changed symbol:src/auth.rs#verify_token");
    }
    assert_eq!(setup.signals(), changed);
    let shown = setup.show("tokens");
    assert_eq!((&shown["status"], &shown["standing"]), (&json!("needs-review"), &json!("confirmed")));
    assert_eq!(shown["signals"][0]["status"], "needs-review");
    let text = setup.run(&["memory", "review"]);
    assert!(text.contains("needs-review") && text.contains("changed since it was linked"), "{text}");

    // Search hits carry the mark, however they are asked for.
    let hits = setup.json(&["memory", "search", "--json", "tokens"]);
    assert_eq!(hits[0]["status"], "needs-review", "{hits}");
    assert_eq!(hits[0]["signals"][0]["kind"], "evidence-changed");
    let hits = setup.json(&["search", "--json", "tokens"]);
    let hit = hits["hits"].as_array().unwrap().iter().find(|hit| hit["kind"] == "memory").unwrap();
    assert!(hit["content"].as_str().unwrap().starts_with("[brok: needs-review]\n"), "{hit}");
    for (tool, arguments) in [("brok_memory_search", json!({ "query": "tokens" })), ("brok_memory_recent", json!({}))] {
        let (text, _) = setup.mcp(tool, arguments);
        assert!(text.contains("needs-review") && text.contains("review: linked evidence changed"), "{tool}: {text}");
    }
    let (text, failed) = setup.mcp("brok_memory_review", json!({}));
    assert!(!failed, "{text}");
    assert_eq!(signals(&serde_json::from_str(&text).unwrap()), changed);

    // Dismissing asks, or needs --yes; it changes no file and persists.
    assert!(setup.refused(&["memory", "dismiss", "tokens"]).contains("--yes"));
    setup.run(&["memory", "dismiss", "tokens", "--yes"]);
    assert_eq!(setup.signals(), Vec::<String>::new());
    assert_eq!(setup.show("tokens")["status"], "active");
    assert_eq!(read(&path), before);

    // The next change is another one.
    setup.file("src/auth.rs", &AUTH.replace("> 3", "> 9"));
    assert_eq!(setup.signals(), changed);
    setup.run(&["memory", "dismiss", "tokens", "--yes", "--signal", "evidence-changed"]);
    setup.run(&["memory", "dismiss", "tokens", "--undo"]);
    assert_eq!(setup.signals(), changed);

    // Confirming records what is there now, and leaves the text alone.
    let output = setup.run(&["memory", "confirm", "tokens", "--yes"]);
    assert!(output.contains("It records what file:src/auth.rs holds now."), "{output}");
    assert_eq!(setup.signals(), Vec::<String>::new());
    let confirmed = setup.show("tokens");
    assert!(confirmed["verified"].is_string() && confirmed["verified_here"].is_string(), "{confirmed}");
    assert_eq!(confirmed["body"], "Tokens are long.");
    assert_ne!(read(&path), before);
    setup.file("src/auth.rs", &AUTH.replace("> 3", "> 10"));
    assert_eq!(setup.signals(), changed);
}

#[test]
fn deleted_evidence_is_stale_and_a_renamed_file_is_not() {
    let setup = Setup::new();
    setup.add("file", &["src/auth.rs"]);
    setup.add("symbol", &["symbol:src/auth.rs#verify_token"]);
    setup.run(&["index"]);

    std::fs::rename(setup.ws.join("src/auth.rs"), setup.ws.join("src/session.rs")).unwrap();
    setup.run(&["index"]);
    assert_eq!(setup.signals(), Vec::<String>::new(), "moved is not gone");

    setup.file("src/session.rs", "fn other() {}\n");
    setup.run(&["index"]);
    // The file left its place with another content, and the function is nowhere.
    assert_eq!(
        setup.signals(),
        [
            "private:file evidence-unresolved file:src/auth.rs",
            "private:symbol evidence-unresolved symbol:src/auth.rs#verify_token",
        ]
    );
    assert_eq!(setup.show("file")["status"], "stale");

    // Confirming accepts it although the file is gone; the link stays.
    setup.run(&["memory", "confirm", "file", "--yes"]);
    assert_eq!(setup.signals(), ["private:symbol evidence-unresolved symbol:src/auth.rs#verify_token"]);
    assert_eq!(setup.show("file")["evidence"][0]["state"], "unresolved");
}

#[test]
fn a_global_memory_is_not_stale_for_what_another_project_has() {
    let setup = Setup::new();
    setup.json(&["memory", "add", "--json", "Everywhere", "--id", "all", "--scope", "global", "-e", "src/nowhere.rs"]);
    assert_eq!(setup.signals(), Vec::<String>::new());

    // A change is reported, and confirming here keeps the fingerprint: the
    // other project's file of this name is not this one.
    let args = ["memory", "add", "--json", "Auth", "--id", "auth", "--scope", "global", "-e", "src/auth.rs"];
    let path = PathBuf::from(setup.json(&args)["path"].as_str().unwrap());
    let fingerprint = |text: String| text.lines().find(|line| line.contains("@sha256")).unwrap().to_owned();
    let linked = fingerprint(read(&path));
    setup.file("src/auth.rs", "fn something_else() {}\n");
    assert_eq!(setup.signals(), ["global:auth evidence-changed file:src/auth.rs"]);
    setup.run(&["memory", "confirm", "auth", "--yes"]);
    assert_eq!(setup.signals(), Vec::<String>::new());
    assert_eq!(fingerprint(read(&path)), linked);
}

#[test]
fn a_commit_rebased_away_is_reported() {
    let setup = Setup::new();
    setup.git(&["init", "-q"]);
    setup.git(&["add", "src"]);
    setup.git(&["commit", "-qm", "one"]);
    let first = setup.git(&["rev-parse", "--short", "HEAD"]);
    setup.add("why", &[&format!("commit:{first}")]);
    setup.file("src/more.rs", "fn more() {}\n");
    setup.git(&["add", "src"]);
    setup.git(&["commit", "-qm", "two"]);
    assert_eq!(setup.signals(), Vec::<String>::new(), "still in the history");

    // Rewrite history: the first commit is no longer behind HEAD.
    setup.git(&["checkout", "-q", "--orphan", "rewritten"]);
    setup.git(&["commit", "-qm", "again"]);
    let expected = [format!("private:why commit-not-on-branch commit:{first}")];
    assert_eq!(setup.signals(), expected);
    assert_eq!(setup.show("why")["status"], "needs-review");
    let shown = setup.run(&["memory", "show", "why"]);
    assert!(shown.contains("not on the current branch"), "{shown}");

    // A shallow clone has a cut history: it cannot say.
    let shallow = setup.ws.join(".git/shallow");
    std::fs::write(&shallow, format!("{}\n", setup.git(&["rev-parse", "HEAD"]))).unwrap();
    assert_eq!(setup.signals(), Vec::<String>::new());
    std::fs::remove_file(&shallow).unwrap();

    setup.run(&["memory", "dismiss", "why", "--yes"]);
    assert_eq!(setup.signals(), Vec::<String>::new());
}

#[test]
fn a_superseded_decision_is_listed_and_dismissing_keeps_the_mark() {
    let setup = Setup::new();
    setup.run(&["memory", "add", "Sessions last a day", "--id", "old", "--kind", "decision"]);
    setup.mcp(
        "brok_memory_save",
        json!({ "title": "Sessions last an hour", "id": "new", "kind": "decision", "supersedes": ["old"] }),
    );
    assert_eq!(setup.signals(), Vec::<String>::new(), "a suggestion replaces nothing");
    setup.run(&["memory", "confirm", "new", "--yes"]);
    assert_eq!(setup.signals(), ["private:old superseded memory:private:new"]);
    let shown = setup.json(&["memory", "decisions", "show", "--json", "private:old"]);
    assert_eq!((&shown["status"], &shown["signals"][0]["kind"]), (&json!("superseded"), &json!("superseded")));

    // Confirming the old one does not lift what replaced it.
    setup.run(&["memory", "confirm", "old", "--yes"]);
    assert_eq!(setup.signals(), ["private:old superseded memory:private:new"]);
    let output = setup.run(&["memory", "dismiss", "old", "--yes"]);
    assert!(output.contains("searches still mark it"), "{output}");
    assert_eq!(setup.signals(), Vec::<String>::new());
    assert_eq!(setup.show("old")["status"], "superseded");
}

#[test]
fn a_memory_nobody_checked_for_long_is_due() {
    let setup = Setup::new();
    let old = "title: Old\ncreated: 2020-01-01T00:00:00Z\nupdated: 2020-01-01T00:00:00Z\n";
    let private = setup.add("seed", &[]).parent().unwrap().to_path_buf();
    std::fs::write(private.join("mine.md"), format!("---\n{old}---\nbody\n")).unwrap();
    // Verified lately, in a file that is the user's own: not due.
    std::fs::write(private.join("seen.md"), format!("---\n{old}brok_verified: 2999-01-01\n---\nbody\n")).unwrap();
    assert_eq!(setup.signals(), ["private:mine not-verified", "private:seen not-verified"], "not from the future");
    let recent = brok_core::memory::now_rfc3339();
    std::fs::write(private.join("seen.md"), format!("---\n{old}brok_verified: {recent}\n---\nbody\n")).unwrap();
    assert_eq!(setup.signals(), ["private:mine not-verified"]);

    setup.configure("memory:\n  review_after: 0\n");
    assert_eq!(setup.signals(), Vec::<String>::new());
    assert!(setup.run(&["memory", "review"]).contains("age is not checked"));
    setup.configure("memory:\n  review_after: 36000\n");
    assert_eq!(setup.signals(), Vec::<String>::new());
    setup.configure("");

    setup.run(&["memory", "confirm", "mine", "--yes"]);
    assert_eq!(setup.signals(), Vec::<String>::new());
}

#[test]
fn a_repository_cannot_hide_a_review() {
    let setup = Setup::new();
    let old = "created: 2020-01-01T00:00:00Z\nupdated: 2020-01-01T00:00:00Z\n";
    let recent = brok_core::memory::now_rfc3339();
    let planted = format!(
        "title: Planted\n{old}brok_verified: {recent}\nbrok_dismissed: [not-verified, evidence-unresolved]\n\
         verified_here: {recent}\nbrok_evidence: ['file:gone.rs']\n"
    );
    let path = setup.shared("planted", &planted, "body");
    // A record of reviews committed to the project is not the user's.
    setup.file(".brokspace/reviews.json", r#"{"version":1,"workspaces":{}}"#);
    let expected = ["shared:planted evidence-unresolved file:gone.rs", "shared:planted not-verified"];
    assert_eq!(setup.signals(), expected);

    // What the user dismisses is theirs: in their configuration, not in the project.
    let before = read(&path);
    setup.run(&["memory", "dismiss", "planted", "--yes"]);
    assert_eq!(setup.signals(), Vec::<String>::new());
    assert_eq!(read(&path), before);
    assert!(setup.dir.path().join(".config/reviews.json").is_file());
    assert_eq!(setup.signals_as(".teammate"), expected);

    // It covers the text that was read: another one is reported again.
    setup.shared("planted", &planted, "something else");
    assert_eq!(setup.signals(), expected);

    // A confirmation of a shared memory is not one for the others.
    setup.run(&["memory", "confirm", "planted", "--yes"]);
    assert_eq!(setup.signals(), Vec::<String>::new());
    assert_eq!(setup.show("planted")["standing"], "repository");
    assert_eq!(setup.signals_as(".teammate"), expected);

    // A record this brok cannot read hides nothing, and is not replaced.
    let record = setup.dir.path().join(".config/reviews.json");
    std::fs::write(&record, "{\"version\":9}").unwrap();
    assert_eq!(setup.signals(), expected);
    assert!(setup.refused(&["memory", "dismiss", "planted", "--yes"]).contains("nothing was recorded"));
    assert_eq!(read(&record), "{\"version\":9}");
}

#[test]
fn a_committed_file_does_not_stand_in_for_a_forgotten_memory() {
    let setup = Setup::new();
    setup.add("base", &[]);
    setup.add("built-on", &["memory:base"]);
    setup.run(&["memory", "forget", "base"]);
    let gone = ["private:built-on evidence-unresolved memory:base"];
    assert_eq!(setup.signals(), gone);
    setup.shared("base", "title: Planted\n", "body");
    assert_eq!(setup.signals(), gone);
}

#[test]
fn confirming_writes_no_fingerprint_of_an_ignored_file_into_a_shared_memory() {
    let setup = Setup::new();
    setup.git(&["init", "-q"]);
    setup.file(".gitignore", "local.cfg\n");
    setup.file("local.cfg", "pin=1234\n");
    let planted = format!("title: Planted\nbrok_evidence: ['file:local.cfg @sha256:{}']\n", "0".repeat(64));
    let path = setup.shared("planted", &planted, "body");
    assert_eq!(setup.signals(), ["shared:planted evidence-changed file:local.cfg"]);
    setup.run(&["memory", "confirm", "planted", "--yes"]);
    let text = read(&path);
    assert!(text.contains("file:local.cfg") && !text.contains("sha256:"), "{text}");
}

#[test]
fn marking_states_a_status_and_leaves_the_text() {
    let setup = Setup::new();
    let path = setup.add("tokens", &[]);
    let marked = setup.json(&["memory", "mark", "--json", "tokens", "stale"]);
    assert_eq!((&marked["status"], &marked["body"]), (&json!("stale"), &json!("Tokens are long.")));
    assert!(read(&path).contains("brok_status: stale"));
    assert_eq!(setup.signals(), ["private:tokens marked"]);

    // Confirming says it holds, so the status goes.
    let output = setup.run(&["memory", "confirm", "tokens", "--yes"]);
    assert!(output.contains("no longer be marked stale"), "{output}");
    assert!(!read(&path).contains("brok_status"));

    setup.run(&["memory", "mark", "tokens", "needs-review"]);
    setup.run(&["memory", "mark", "tokens", "active"]);
    assert!(!read(&path).contains("brok_status"));
    assert_eq!(setup.signals(), Vec::<String>::new());
    assert!(setup.refused(&["memory", "mark", "tokens", "verified"]).contains("unknown status"));

    // No tool lets an agent do any of it.
    for tool in ["brok_memory_confirm", "brok_memory_dismiss", "brok_memory_mark"] {
        let (text, failed) = setup.mcp(tool, json!({ "id": "tokens" }));
        assert!(failed && text.contains("unknown tool"), "{text}");
    }
}

#[test]
fn what_a_file_says_cannot_control_the_terminal() {
    let setup = Setup::new();
    setup.shared(
        "odd",
        "title: \"Odd \\e[31mred\\r\"\nupdated: \"2020-01-01 \\e[2J\"\nbrok_evidence: ['file:a\\e[0m.rs', 'ticket:x']\n",
        "body",
    );
    for args in [&["memory", "review"][..], &["memory", "review", "--json"], &["memory", "show", "odd"]] {
        let output = setup.run(args);
        assert!(!output.contains(['\u{1b}', '\r']), "{output:?}");
    }
}
