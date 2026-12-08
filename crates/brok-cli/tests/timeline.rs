//! The project timeline (`brok timeline`, `brok_timeline`) through the binary:
//! what is in it and what is merged, the filters, the bounds, and what a
//! repository cannot do with it.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const INIT: [&str; 7] = ["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"];
const BASE: &str = "version: 1\nembeddings:\n  enabled: false\nmemory:\n  review_after: 0\n";

struct Setup {
    dir: tempfile::TempDir,
    ws: PathBuf,
}

impl Setup {
    /// A workspace without a repository.
    fn bare() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let setup = Self { dir, ws };
        setup.init(&setup.ws);
        setup
    }

    fn new() -> Self {
        let setup = Self::bare();
        git(&setup.ws, "2026-01-01", &["init", "-q", "-b", "main"]);
        setup
    }

    fn init(&self, at: &Path) {
        let output = self.command(at).args(INIT).stdin(Stdio::null()).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        std::fs::write(at.join(".brokspace/brok.yml"), BASE).unwrap();
    }

    fn command(&self, at: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
        command
            .current_dir(at)
            .env("BROK_MODELS_DIR", self.dir.path().join(".models"))
            .env("BROK_CONFIG_DIR", self.dir.path().join(".config"))
            .env("BROKSPACE_HOME", self.dir.path().join(".home"))
            .env("NO_COLOR", "1");
        command
    }

    fn brok(&self, args: &[&str]) -> Output {
        self.command(&self.ws).args(args).stdin(Stdio::null()).output().expect("brok runs")
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.brok(args);
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// `brok timeline <args> --json`.
    fn timeline(&self, args: &[&str]) -> Value {
        let mut all = vec!["timeline"];
        all.extend(args);
        all.push("--json");
        serde_json::from_str(&self.run(&all)).expect("stdout is one JSON document")
    }

    fn refused(&self, args: &[&str]) -> String {
        let output = self.brok(args);
        assert!(!output.status.success(), "{args:?} succeeded");
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    fn mcp(&self, arguments: Value) -> Value {
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "brok_timeline", "arguments": arguments }
        });
        let mut child = self.command(&self.ws).arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(format!("{request}\n").as_bytes()).unwrap();
        let answer: Value = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
        assert_ne!(answer["result"]["isError"], true, "{answer}");
        serde_json::from_str(answer["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    fn file(&self, path: &str, content: &str) {
        let path = self.ws.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
    }

    /// Commits everything on `date` and returns the whole hash.
    fn commit(&self, date: &str, message: &str) -> String {
        git(&self.ws, date, &["add", "-A"]);
        git(&self.ws, date, &["commit", "-q", "--allow-empty", "--cleanup=verbatim", "-m", message]);
        git(&self.ws, date, &["rev-parse", "HEAD"])
    }

    /// A memory file written by hand: `front` is more front matter.
    fn memory(&self, dir: &Path, id: &str, title: &str, date: &str, front: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let text = format!(
            "---\ntitle: '{title}'\ncreated: {date}T10:00:00Z\nupdated: {date}T10:00:00Z\n{front}---\n\n{title}.\n"
        );
        std::fs::write(dir.join(format!("{id}.md")), text).unwrap();
    }

    fn shared(&self, id: &str, title: &str, date: &str, front: &str) {
        self.memory(&self.ws.join(".brokspace-memory"), id, title, date, front);
    }

    fn private_dir(&self) -> PathBuf {
        let id = std::fs::read_to_string(self.ws.join(".brokspace/id")).unwrap();
        self.dir.path().join(".home/workspaces").join(id.trim()).join("memory")
    }

    fn private(&self, id: &str, title: &str, date: &str, front: &str) {
        self.memory(&self.private_dir(), id, title, date, front);
    }

    fn global(&self, id: &str, title: &str, date: &str, front: &str) {
        self.memory(&self.dir.path().join(".config/memory"), id, title, date, front);
    }
}

/// git with a fixed identity, committing on `date` at noon UTC.
fn git(dir: &Path, date: &str, args: &[&str]) -> String {
    let date = format!("{date}T12:00:00 +0000");
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=Ada Lovelace", "-c", "user.email=ada@example.com", "-c", "commit.gpgsign=false"])
        .args(["-c", "core.autocrlf=false"])
        .args(args)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn entries(timeline: &Value) -> &Vec<Value> {
    timeline["entries"].as_array().expect("entries")
}

fn titles(timeline: &Value) -> Vec<&str> {
    entries(timeline).iter().map(|entry| entry["title"].as_str().unwrap()).collect()
}

fn entry<'t>(timeline: &'t Value, title: &str) -> &'t Value {
    let found: Vec<&Value> = entries(timeline).iter().filter(|entry| entry["title"] == title).collect();
    assert_eq!(found.len(), 1, "{title}: {:?}", titles(timeline));
    found[0]
}

fn refs(entry: &Value) -> Vec<String> {
    entry["sources"].as_array().unwrap().iter().map(|s| s["ref"].as_str().unwrap().to_owned()).collect()
}

fn strings(value: &Value) -> Vec<&str> {
    value.as_array().map(|list| list.iter().map(|v| v.as_str().unwrap()).collect()).unwrap_or_default()
}

fn commit_ref(hash: &str) -> String {
    format!("commit:{}", &hash[..12])
}

/// A project: a record that is proposed, accepted and then replaced, code with
/// a decision about it, pull requests, and commits nobody wrote anything about.
fn project() -> (Setup, Vec<String>) {
    let s = Setup::new();
    s.file("README.md", "# Project\n");
    let start = s.commit("2026-01-05", "chore: start");
    s.file("docs/adr/0001-sessions.md", "# Sessions in memory\r\n\r\n- Status: proposed\r\n- Date: 2026-02-01\r\n");
    let proposed = s.commit("2026-02-01", "docs: propose sessions");
    s.file("docs/adr/0001-sessions.md", "# Sessions in memory\n\n- Status: accepted\n- Date: 2026-02-01\n");
    let accepted = s.commit("2026-02-10", "docs: accept sessions");
    s.file("src/auth.rs", "pub fn verify_token() {}\n");
    let implemented = s.commit("2026-03-01", "feat: expire tokens (#12)");
    s.private(
        "tokens",
        "Tokens expire after an hour",
        "2026-03-02",
        &format!("kind: decision\nbrok_evidence:\n- commit:{}\n- file:src/auth.rs\n", &implemented[..10]),
    );
    s.file("src/auth.rs", "pub fn verify_token() { todo!() }\n");
    let fix = s.commit("2026-03-10", "fix: check the expiry");
    s.file(
        "docs/adr/0001-sessions.md",
        "# Sessions in memory\n\n- Status: superseded by ADR-0002\n- Date: 2026-02-01\n",
    );
    s.file("docs/adr/0002-store.md", "# Sessions in a store\n\n- Status: accepted\n- Date: 2026-04-01\n");
    let replaced = s.commit("2026-04-01", "docs: sessions in a store");
    s.file("README.md", "# Project\n\nMore.\n");
    let unrelated = s.commit("2026-05-01", "docs: readme");
    git(&s.ws, "2026-05-02", &["checkout", "-q", "-b", "side"]);
    s.file("web/page.ts", "export {}\n");
    let side = s.commit("2026-05-02", "feat: a page");
    git(&s.ws, "2026-05-03", &["checkout", "-q", "main"]);
    git(&s.ws, "2026-05-03", &["merge", "-q", "--no-ff", "side", "-m", "Merge pull request #13 from ada/side"]);
    let merge = git(&s.ws, "2026-05-03", &["rev-parse", "HEAD"]);
    (s, vec![start, proposed, accepted, implemented, fix, replaced, unrelated, side, merge])
}

#[test]
fn one_entry_for_what_several_sources_say() {
    let (s, hashes) = project();
    let [start, proposed, accepted, implemented, fix, replaced, unrelated, side, merge] = &hashes[..] else {
        panic!("nine commits")
    };
    let found = s.timeline(&[]);
    assert_eq!(found["schema"], 1);
    assert_eq!(found["history"]["state"], "read");
    assert_eq!(found["history"]["commits"], 9);
    assert_eq!(
        titles(&found),
        [
            "Merge pull request #13",
            "Sessions in a store",
            "fix: check the expiry",
            "Tokens expire after an hour",
            "Sessions in memory",
            "Sessions in memory",
        ]
    );

    // A decision and the commit that implemented it.
    let tokens = entry(&found, "Tokens expire after an hour");
    assert_eq!(refs(tokens), ["private:tokens".to_owned(), commit_ref(implemented)]);
    assert_eq!(tokens["date"], "2026-03-01", "the earliest of its sources");
    assert_eq!(strings(&tokens["kinds"]), ["recorded", "pr", "commit", "decision"]);
    assert_eq!(tokens["pr"], 12);
    assert_eq!(tokens["standing"], "confirmed");
    assert_eq!(tokens["sources"][1]["revision"], implemented.as_str());
    assert_eq!(tokens["sources"][1]["title"], "feat: expire tokens (#12)");

    // A replacement, the commit that added it and marked the old one: one entry.
    let store = entry(&found, "Sessions in a store");
    assert_eq!(refs(store), ["adr:0002-store".to_owned(), "adr:0001-sessions".to_owned(), commit_ref(replaced)]);
    assert_eq!(strings(&store["supersedes"]), ["adr:0001-sessions"]);
    assert_eq!(strings(&store["kinds"]), ["recorded", "superseded", "commit", "decision"]);
    assert_eq!(store["sources"][0]["path"], "docs/adr/0002-store.md");

    // The old record: written with its first commit, accepted later.
    let sessions: Vec<&Value> = entries(&found).iter().filter(|e| e["title"] == "Sessions in memory").collect();
    assert_eq!(sessions[0]["change"], json!({ "from": "proposed", "to": "accepted" }));
    assert_eq!(refs(sessions[0]), ["adr:0001-sessions".to_owned(), commit_ref(accepted)]);
    assert_eq!(sessions[0]["status"], "superseded");
    assert_eq!(refs(sessions[1]), ["adr:0001-sessions".to_owned(), commit_ref(proposed)]);
    assert_eq!(sessions[1]["date"], "2026-02-01");

    // A commit that changes what a decision is about, and a merged pull request.
    let changed = entry(&found, "fix: check the expiry");
    assert_eq!(refs(changed), [commit_ref(fix)]);
    assert_eq!(strings(&changed["about"]), ["private:tokens"]);
    assert_eq!(strings(&changed["files"]), ["src/auth.rs"]);
    let merged = entry(&found, "Merge pull request #13");
    assert_eq!((refs(merged), &merged["pr"]), (vec![commit_ref(merge)], &json!(13)));
    assert_eq!(strings(&merged["files"]), ["web/page.ts"]);

    // Every entry names its sources, and nothing else is in it.
    for entry in entries(&found) {
        assert!(!refs(entry).is_empty(), "{entry}");
    }
    let all = found.to_string();
    for quiet in [start, unrelated, side] {
        assert!(!all.contains(quiet.as_str()), "a commit nothing says anything about");
    }
    // Nobody is named.
    assert!(!all.contains("Ada") && !all.contains("ada"), "{all}");

    // The same from an agent, and in text.
    assert_eq!(s.mcp(json!({})), found);
    let text = s.run(&["timeline"]);
    assert!(text.contains("2026-03-01 Tokens expire after an hour (decision recorded, pr #12)"), "{text}");
    assert!(text.contains("status proposed -> accepted"), "{text}");
    assert!(text.contains("replaces adr:0001-sessions"), "{text}");
    assert!(!text.contains("confirmed"), "{text}");
}

#[test]
fn queried_by_date_path_and_kind() {
    let (s, _) = project();
    let march = s.timeline(&["--since", "2026-03-01", "--until", "2026-03-31"]);
    assert_eq!(titles(&march), ["fix: check the expiry", "Tokens expire after an hour"]);
    assert_eq!((&march["since"], &march["until"]), (&json!("2026-03-01"), &json!("2026-03-31")));
    // The decision was written down on the second, its commit made on the first.
    let second = s.timeline(&["--since", "2026-03-02", "--until", "2026-03-02"]);
    assert_eq!(titles(&second), ["Tokens expire after an hour"]);
    assert_eq!(refs(&entries(&second)[0]), ["private:tokens"]);
    assert_eq!(entries(&second)[0]["date"], "2026-03-02");
    // A commit alone still says what it is about.
    let first = s.timeline(&["--since", "2026-03-01", "--until", "2026-03-01"]);
    assert_eq!(titles(&first), ["feat: expire tokens (#12)"]);
    assert_eq!(strings(&entries(&first)[0]["about"]), ["private:tokens"]);

    let source = s.timeline(&["--path", "src"]);
    assert_eq!(titles(&source), ["fix: check the expiry", "Tokens expire after an hour"]);
    let web = s.timeline(&["--path", "web/page.ts"]);
    assert_eq!(titles(&web), ["Merge pull request #13"]);
    let records = s.timeline(&["--path", "docs/adr", "--path", "web"]);
    assert_eq!(records["total"], 4);
    assert!(titles(&s.timeline(&["--path", "sr"])).is_empty(), "a name, not a prefix");

    let prs = s.timeline(&["--kind", "pr"]);
    assert_eq!(titles(&prs), ["Merge pull request #13", "Tokens expire after an hour"]);
    let some = s.timeline(&["--kind", "status,superseded"]);
    assert_eq!(titles(&some), ["Sessions in a store", "Sessions in memory"]);
    assert_eq!(s.timeline(&["--kind", "decision"])["total"], 4);
    assert_eq!(s.mcp(json!({ "kinds": ["pr"], "since": "2026-05-01" }))["total"], 1);
    assert_eq!(s.mcp(json!({ "paths": ["src"] })), source);

    let one = s.timeline(&["-n", "1"]);
    assert_eq!((entries(&one).len(), &one["total"]), (1, &json!(6)));

    // Bounded: only the newest commits are looked at, and it says so.
    let bounded = s.timeline(&["--max-commits", "2"]);
    assert_eq!(bounded["history"]["truncated"], true);
    assert_eq!(bounded["history"]["commits"], 2);
    assert!(bounded["notes"].to_string().contains("only the newest 2 commits"), "{bounded}");
    // A path asked about reaches further back than the newest commits.
    let quiet = s.timeline(&["--max-commits", "2", "--path", "docs/adr"]);
    assert!(entries(&quiet).iter().any(|e| e["change"]["to"] == "accepted"), "{quiet}");
    // A commit that knowledge names is found however old it is.
    assert!(titles(&bounded).contains(&"Tokens expire after an hour"));
    assert_eq!(refs(entry(&bounded, "Tokens expire after an hour")).len(), 2);

    assert!(s.refused(&["timeline", "--since", "yesterday"]).contains("YYYY-MM-DD"));
    assert!(s.refused(&["timeline", "--since=--output=x"]).contains("YYYY-MM-DD"));
    assert!(s.refused(&["timeline", "--since", "2026-02-01", "--until", "2026-01-01"]).contains("after"));
    assert!(s.refused(&["timeline", "--kind", "session"]).contains("a kind is one of"));
    assert!(s.refused(&["timeline", "--path", "../x"]).contains("inside the workspace"));
    assert!(s.refused(&["timeline", "--max-commits", "0"]).contains("max_commits"));
    assert!(s.refused(&["timeline", "--limit", "100000"]).contains("limit"));
}

#[test]
fn knowledge_by_scope_and_nothing_of_sessions() {
    let s = Setup::new();
    s.file("src/app.rs", "fn main() {}\n");
    s.commit("2026-01-02", "chore: start");
    s.private("chat", "What we said", "2026-02-01", "kind: session\nbrok_evidence:\n- file:src/app.rs\n");
    s.private("note", "A private note", "2026-02-02", "kind: note\nbrok_verified: 2026-03-05T09:00:00Z\n");
    s.shared("fact", "A shared fact", "2026-02-03", "kind: fact\n");
    s.global("elsewhere", "A habit of mine", "2026-02-04", "kind: note\n");
    s.global("here", "About this app", "2026-02-05", "kind: note\nbrok_evidence:\n- file:src/app.rs\n");
    s.global("other", "About another app", "2026-02-06", "kind: note\nbrok_evidence:\n- file:src/other.rs\n");
    s.commit("2026-02-07", "docs: share a fact");

    let found = s.timeline(&[]);
    // The last is the commit that changed what the global memory about this
    // app points at.
    assert_eq!(titles(&found), ["A private note", "About this app", "A shared fact", "A private note", "chore: start"]);
    assert_eq!(strings(&entry(&found, "chore: start")["about"]), ["global:here"], "no session record");
    let verified = &entries(&found)[0];
    assert_eq!(
        (verified["date"].as_str(), strings(&verified["kinds"])),
        (Some("2026-03-05"), vec!["verified", "note"])
    );
    // The commit that added the shared memory is a source of it.
    assert_eq!(refs(entry(&found, "A shared fact")).len(), 2);
    assert_eq!(entry(&found, "A shared fact")["standing"], "repository");
    assert!(!found.to_string().contains("What we said"));

    s.run(&["isolate"]);
    assert_eq!(titles(&s.timeline(&[])), ["A private note", "A shared fact", "A private note"]);

    std::fs::write(s.ws.join(".brokspace/brok.yml"), format!("{BASE}  enabled: false\n")).unwrap();
    let off = s.timeline(&[]);
    assert!(titles(&off).is_empty(), "{off}");
    assert!(off["notes"].to_string().contains("memory is off"), "{off}");
}

#[test]
fn copies_and_a_memory_of_a_record_are_one_entry() {
    let s = Setup::new();
    s.file("docs/adr/0001-store.md", "# Keep it in a store\n\n- Status: accepted\n- Date: 2026-02-01\n");
    s.private(
        "store",
        "We use a store",
        "2026-02-01",
        "kind: decision\nbrok_evidence:\n- doc:docs/adr/0001-store.md\n",
    );
    s.private("copy", "Twice", "2026-02-02", "kind: decision\n");
    s.shared("copy", "Twice", "2026-02-02", "kind: decision\n");
    s.private("later", "Later", "2026-02-03", "kind: decision\nbrok_evidence:\n- doc:docs/adr/0001-store.md\n");
    let found = s.timeline(&[]);
    assert_eq!(titles(&found), ["Later", "Twice", "We use a store"]);
    assert_eq!(refs(entry(&found, "Twice")), ["private:copy", "shared:copy"], "yours gives the entry");
    assert_eq!(refs(entry(&found, "We use a store")), ["private:store", "adr:0001-store"]);
}

#[test]
fn without_a_repository_there_are_no_commits() {
    let s = Setup::bare();
    s.private("a", "A decision", "2026-02-01", "kind: decision\n");
    s.file("docs/adr/0001-x.md", "# No date\n\n- Status: accepted\n");
    let found = s.timeline(&[]);
    assert_eq!(found["history"]["state"], "none");
    assert_eq!(titles(&found), ["A decision"]);
    let notes = found["notes"].to_string();
    assert!(notes.contains("not a git repository"), "{notes}");
    assert!(notes.contains("1 items state no date"), "{notes}");
}

#[test]
fn a_replacement_and_a_confirmation_are_one_entry_with_their_commits() {
    let s = Setup::new();
    s.file("docs/adr/0001-a.md", "# Use a\n\n- Status: accepted\n- Date: 2026-01-02\n");
    s.shared("rule", "A rule", "2026-01-02", "kind: fact\n");
    s.commit("2026-01-02", "docs: use a");
    s.file("docs/adr/0002-b.md", "# Use b\n\n- Status: accepted\n- Date: 2026-02-03\n- Supersedes: ADR-0001\n");
    let added = s.commit("2026-02-03", "docs: use b");
    s.file("docs/adr/0001-a.md", "# Use a\n\n- Status: superseded by ADR-0002\n- Date: 2026-01-02\n");
    let marked = s.commit("2026-02-03", "docs: mark a");
    s.shared("rule", "A rule", "2026-01-02", "kind: fact\nbrok_verified: 2026-03-04T10:00:00Z\n");
    let confirmed = s.commit("2026-03-04", "docs: still true");
    let found = s.timeline(&["--since", "2026-02-01"]);
    assert_eq!(titles(&found), ["A rule", "Use b"]);
    assert_eq!(refs(&entries(&found)[0]), ["shared:rule".to_owned(), commit_ref(&confirmed)]);
    let replacement = refs(&entries(&found)[1]);
    assert!(replacement.contains(&commit_ref(&added)) && replacement.contains(&commit_ref(&marked)), "{found}");
}

#[test]
fn what_a_repository_writes_stays_text() {
    let s = Setup::new();
    s.file("a", "1");
    s.file(".env", "TOKEN=1");
    s.commit("2026-02-01", "feat: \u{1b}[2J\u{202e} token=ghp_abcdefghijklmnopqrstuvwxyz0123456789 (#1)\n");
    s.shared("x", "Title\u{1b}]0;t\u{7} password=hunter2hunter2", "2026-02-02", "kind: fact\n");
    let found = s.timeline(&[]);
    let all = found.to_string();
    for secret in ["ghp_abc", "hunter2", "TOKEN=1"] {
        assert!(!all.contains(secret), "{all}");
    }
    assert!(!all.contains("\".env\""), "a credential file is not named as changed: {all}");
    let text = s.run(&["timeline"]);
    let json = s.run(&["timeline", "--json"]);
    for shown in [&text, &json] {
        assert!(!shown.chars().any(|c| (c.is_control() && c != '\n') || c == '\u{202e}'), "{shown:?}");
    }

    // A commit named as evidence that would be an option is no commit.
    s.private("opt", "An option", "2026-02-03", "kind: fact\nbrok_evidence:\n- commit:--output=leak\n");
    assert_eq!(refs(entry(&s.timeline(&[]), "An option")), ["private:opt"]);
    assert!(!s.ws.join("leak").exists());
}

#[test]
fn a_commit_that_left_the_branch_is_marked() {
    let s = Setup::new();
    s.file("a", "1");
    s.commit("2026-02-01", "chore: start");
    git(&s.ws, "2026-02-02", &["checkout", "-q", "-b", "side"]);
    s.file("b", "1");
    let gone = s.commit("2026-02-02", "feat: squashed later (#4)");
    git(&s.ws, "2026-02-03", &["checkout", "-q", "main"]);
    s.private("d", "Why b", "2026-02-02", &format!("kind: decision\nbrok_evidence:\n- commit:{}\n", &gone[..8]));
    let found = s.timeline(&[]);
    assert_eq!(entry(&found, "Why b")["sources"][1]["off_branch"], true);
    assert!(s.run(&["timeline"]).contains("(not on this branch)"));
}

#[test]
fn a_folder_of_a_repository_and_repositories_in_the_workspace() {
    // The workspace is a folder of a larger repository: only its commits.
    let s = Setup::bare();
    let top = s.dir.path();
    git(top, "2026-01-01", &["init", "-q"]);
    std::fs::write(top.join("outside.txt"), "x").unwrap();
    git(top, "2026-02-01", &["add", "outside.txt"]);
    git(top, "2026-02-01", &["commit", "-q", "-m", "feat: outside (#1)"]);
    s.file("in.txt", "x");
    git(top, "2026-02-02", &["add", "ws/in.txt"]);
    git(top, "2026-02-02", &["commit", "-q", "-m", "feat: inside (#2)"]);
    let found = s.timeline(&[]);
    assert_eq!(titles(&found), ["feat: inside (#2)"]);
    assert_eq!(strings(&entries(&found)[0]["files"]), ["in.txt"]);

    // Repositories nested in the workspace, and none behind a link.
    let nested = s.ws.join("services/api");
    std::fs::create_dir_all(&nested).unwrap();
    git(&nested, "2026-03-01", &["init", "-q"]);
    std::fs::write(nested.join("api.txt"), "x").unwrap();
    git(&nested, "2026-03-01", &["add", "-A"]);
    git(&nested, "2026-03-01", &["commit", "-q", "-m", "feat: api (#3)"]);
    let other = tempfile::tempdir().unwrap();
    let other = other.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, "2026-03-02", &["init", "-q"]);
    git(&other, "2026-03-02", &["commit", "-q", "--allow-empty", "-m", "feat: another project (#4)"]);
    // A `.git` file that points at a repository elsewhere.
    s.file("pointer/.git", &format!("gitdir: {}\n", other.join(".git").display()));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&other, s.ws.join("linked")).unwrap();
        std::fs::create_dir_all(s.ws.join("borrowed")).unwrap();
        std::os::unix::fs::symlink(other.join(".git"), s.ws.join("borrowed/.git")).unwrap();
    }
    let found = s.timeline(&[]);
    assert_eq!(titles(&found), ["feat: api (#3)", "feat: inside (#2)"]);
    assert_eq!(strings(&entries(&found)[0]["files"]), ["services/api/api.txt"]);
    assert_eq!(found["history"]["repositories"], 2);
}
