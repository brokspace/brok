//! Insights (`brok insights`, `brok_insights`) through the binary: off until
//! the user turns them on, what each rests on, what the user can do with one,
//! and what a repository or an agent cannot do with them.

use std::collections::BTreeMap;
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
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let setup = Self { dir, ws };
        setup.run(&INIT);
        setup.file(".brokspace/brok.yml", BASE);
        setup
    }

    /// A workspace with two modules of source, indexed, insights on and every
    /// module of 1 KiB important.
    fn project() -> Self {
        let setup = Self::new();
        setup.file("src/auth/token.rs", &source("verify_token"));
        setup.file("src/billing/charge.rs", &source("charge_card"));
        setup.file("src/billing/refund.rs", &source("refund_card"));
        setup.file("docs/guide.md", &"A long guide about nothing in particular.\n".repeat(60));
        setup.run(&["index"]);
        setup.run(&["insights", "enable"]);
        setup.run(&["insights", "set", "min-kib", "1"]);
        setup
    }

    fn config_dir(&self) -> PathBuf {
        self.dir.path().join(".config")
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
        command
            .current_dir(&self.ws)
            .env("BROK_MODELS_DIR", self.dir.path().join(".models"))
            .env("BROK_CONFIG_DIR", self.config_dir())
            .env("BROKSPACE_HOME", self.dir.path().join(".home"))
            .env("NO_COLOR", "1");
        command
    }

    fn brok(&self, args: &[&str]) -> Output {
        self.command().args(args).stdin(Stdio::null()).output().expect("brok runs")
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.brok(args);
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn refused(&self, args: &[&str]) -> String {
        let output = self.brok(args);
        assert!(!output.status.success(), "{args:?} succeeded");
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run(args)).expect("stdout is one JSON document")
    }

    fn insights(&self, args: &[&str]) -> Value {
        let mut all = vec!["insights"];
        all.extend(args);
        all.push("--json");
        self.json(&all)
    }

    /// `(kind, subject)` of every insight listed.
    fn listed(&self, args: &[&str]) -> Vec<(String, String)> {
        let found = self.insights(args);
        let one = |i: &Value| (i["kind"].as_str().unwrap().to_owned(), i["subject"].as_str().unwrap().to_owned());
        found["insights"].as_array().unwrap().iter().map(one).collect()
    }

    fn has(&self, kind: &str, subject: &str) -> bool {
        self.listed(&[]).contains(&(kind.to_owned(), subject.to_owned()))
    }

    fn one(&self, kind: &str) -> Value {
        let found = self.insights(&["--kind", kind]);
        assert_eq!(found["insights"].as_array().unwrap().len(), 1, "{found}");
        found["insights"][0].clone()
    }

    fn mcp(&self, tool: &str, arguments: Value) -> Value {
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments }
        });
        let mut child = self.command().arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(format!("{request}\n").as_bytes()).unwrap();
        let answer: Value = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
        answer["result"].clone()
    }

    fn mcp_insights(&self) -> Value {
        serde_json::from_str(self.mcp("brok_insights", json!({}))["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    fn file(&self, path: &str, content: &str) {
        let path = self.ws.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// Every file of the workspace outside `.brokspace` and `.git`.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(dir: &Path, found: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.file_name().is_some_and(|n| n == ".brokspace" || n == ".git") {
                    continue;
                }
                if path.is_dir() {
                    walk(&path, found);
                } else {
                    found.insert(path.clone(), std::fs::read(path).unwrap());
                }
            }
        }
        let mut found = BTreeMap::new();
        walk(&self.ws, &mut found);
        found
    }

    /// Adds a private decision and returns its `<scope>:<id>`.
    fn decide(&self, title: &str, extra: &[&str]) -> String {
        let mut args = vec!["memory", "add", title, "--kind", "decision", "--json"];
        args.extend(extra);
        let memory = self.json(&args);
        format!("{}:{}", memory["scope"].as_str().unwrap(), memory["id"].as_str().unwrap())
    }

    /// Whatever was counted, as one text.
    fn counted(&self) -> String {
        let dir = self.config_dir().join("insights").join("retrievals");
        let Ok(entries) = std::fs::read_dir(dir) else { return String::new() };
        entries.map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap()).collect()
    }
}

/// About 2 KiB of Rust with one function.
fn source(name: &str) -> String {
    let body = "    // keeps this file large enough to matter\n".repeat(40);
    format!("pub fn {name}() {{\n{body}}}\n")
}

fn pair(kind: &str, subject: &str) -> (String, String) {
    (kind.to_owned(), subject.to_owned())
}

#[test]
fn off_until_the_user_turns_them_on() {
    let setup = Setup::new();
    setup.file("src/auth/token.rs", &source("verify_token"));
    setup.run(&["index"]);
    // What a repository could ship in place of the user's record.
    let on = "{\"version\":1,\"enabled\":true}";
    setup.file(".brokspace/insights/settings.json", on);
    setup.file("insights/settings.json", on);
    setup.decide("Tokens expire after an hour", &[]);

    assert!(setup.run(&["insights"]).contains("insights are off"));
    let found = setup.insights(&[]);
    assert_eq!((found["enabled"].as_bool(), found["insights"].as_array().unwrap().len()), (Some(false), 0));
    assert_eq!(setup.mcp_insights()["enabled"], false);
    setup.run(&["memory", "search", "tokens"]);
    setup.run(&["search", "tokens"]);
    assert_eq!(setup.counted(), "", "nothing is counted while off");
    assert!(!setup.config_dir().join("insights").exists());
    assert!(setup.refused(&["insights", "dismiss", "abc", "--yes"]).contains("insights are off"));
    let message = setup.refused(&["config", "set", "insights.enabled", "true"]);
    assert!(message.contains("brok insights enable"), "{message}");

    // A brok.yml of a repository has no such key.
    setup.file(".brokspace/brok.yml", &format!("{BASE}insights:\n  enabled: true\n"));
    assert!(!setup.brok(&["insights"]).status.success());
    setup.file(".brokspace/brok.yml", BASE);

    let status = setup.json(&["insights", "status", "--json"]);
    assert_eq!((status["enabled"].as_bool(), status["counting"].as_bool()), (Some(false), Some(false)));
    setup.run(&["insights", "enable", "--user"]);
    assert_eq!(setup.insights(&[])["enabled"], true);
    setup.run(&["insights", "disable"]);
    assert_eq!(setup.insights(&[])["enabled"], false);
    setup.run(&["insights", "enable"]);
    setup.run(&["insights", "disable", "--user"]);
    assert_eq!(setup.insights(&[])["enabled"], false, "disabled entirely");
}

#[test]
fn modules_with_no_decision_or_constraint() {
    let setup = Setup::project();
    let before = setup.files();
    let found = setup.insights(&[]);
    assert_eq!(
        setup.listed(&["--kind", "uncovered-module"]),
        [pair("uncovered-module", "src/billing"), pair("uncovered-module", "src/auth")],
        "the largest first, and documents are not modules: {found}"
    );
    let evidence = found["insights"][0]["evidence"].to_string();
    assert!(evidence.contains("2 source files") && evidence.contains("src/billing/charge.rs"), "{evidence}");
    assert_eq!(setup.mcp_insights()["insights"], found["insights"]);
    assert_eq!(setup.files(), before, "listing changes nothing");

    // A scope and an excluded path narrow it.
    let auth = [pair("uncovered-module", "src/auth")];
    assert_eq!(setup.listed(&["--scope", "src/auth"]), auth);
    assert_eq!(setup.listed(&["--scope", "src/auth/token.rs"]), auth);
    assert_eq!(setup.listed(&["--scope", "docs"]), []);
    setup.run(&["insights", "set", "exclude", "src/billing"]);
    assert_eq!(setup.listed(&[]), auth);
    setup.run(&["insights", "set", "exclude"]);
    assert!(!setup.brok(&["insights", "--scope", "../.."]).status.success());
    // Thresholds control it.
    setup.run(&["insights", "set", "min-kib", "100"]);
    assert_eq!(setup.listed(&[]), []);
    setup.run(&["insights", "set", "min-kib", "1"]);

    // A suggestion of an agent covers nothing, and says it is there.
    setup.mcp(
        "brok_memory_save",
        json!({ "title": "Tokens are opaque", "kind": "decision", "evidence": ["file:src/auth/token.rs"] }),
    );
    let auth = setup.insights(&["--scope", "src/auth"]);
    assert!(auth["insights"][0]["evidence"].to_string().contains("linked only by suggested"), "{auth}");
    // A decision of yours does, and so does a note tagged constraint.
    setup.decide("Tokens are opaque strings", &["--evidence", "src/auth/token.rs"]);
    setup.run(&["memory", "add", "Charges are idempotent", "-t", "constraint", "-e", "src/billing/refund.rs"]);
    assert_eq!(setup.listed(&["--kind", "uncovered-module"]), []);
}

#[test]
fn modules_that_change_often() {
    let setup = Setup::project();
    setup.run(&["insights", "set", "min-kib", "0"]);
    setup.run(&["insights", "set", "min-changes", "2"]);
    assert_eq!(setup.listed(&[]), [], "no history yet");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&setup.ws)
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com", "-c", "commit.gpgsign=false"])
            .args(["-c", "core.autocrlf=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "src"]);
    git(&["commit", "-q", "-m", "add"]);
    setup.file("src/auth/token.rs", &source("check_token"));
    // A file next to the source that is not source does not count.
    setup.file("src/billing/notes.md", "# Billing\n");
    git(&["add", "src"]);
    git(&["commit", "-q", "-m", "change"]);
    assert_eq!(setup.listed(&[]), [pair("uncovered-module", "src/auth")]);
    let evidence = setup.one("uncovered-module")["evidence"].to_string();
    assert!(evidence.contains("changed by 2 commits"), "{evidence}");
}

#[cfg(feature = "ast")]
#[test]
fn modules_with_many_definitions() {
    let setup = Setup::project();
    setup.run(&["insights", "set", "min-kib", "0"]);
    setup.run(&["insights", "set", "min-symbols", "2"]);
    assert_eq!(setup.listed(&[]), [pair("uncovered-module", "src/billing")]);
    let evidence = setup.one("uncovered-module")["evidence"].to_string();
    assert!(evidence.contains("2 definitions"), "{evidence}");
}

#[test]
fn decisions_without_evidence_and_about_one_symbol() {
    let setup = Setup::project();
    let bare = setup.decide("We prefer small services", &[]);
    let gone = setup.decide("Old gateway rules", &["--evidence", "src/gateway.rs"]);
    let first = setup.decide("Tokens live one hour", &["--evidence", "symbol:src/auth/token.rs#verify_token"]);
    assert!(setup.has("decision-without-evidence", &bare));
    assert!(setup.has("decision-without-evidence", &gone));
    assert!(!setup.has("decision-without-evidence", &first));
    assert_eq!(setup.listed(&["--kind", "shared-symbol"]), [], "one decision is no hint");

    let second = setup.decide("Tokens never expire", &["--evidence", "symbol:src/auth/token.rs#verify_token"]);
    let hint = setup.one("shared-symbol");
    assert_eq!(hint["subject"], "symbol:src/auth/token.rs#verify_token");
    let evidence = hint["evidence"].to_string();
    assert!(
        evidence.contains(&first) && evidence.contains(&second) && evidence.contains("not a verdict"),
        "{evidence}"
    );
    let id = hint["id"].as_str().unwrap();

    // Converting needs the user's words and their yes.
    assert!(setup.refused(&["insights", "convert", id, "--yes"]).contains("--title"));
    let before = setup.files();
    let output = setup.brok(&["insights", "convert", id, "--title", "Tokens live a day"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("It would save this memory"));
    assert_eq!(setup.files(), before);
    assert_eq!(setup.json(&["memory", "list", "--json"]).as_array().unwrap().len(), 4, "nothing was saved");

    let made = setup.json(&["insights", "convert", id, "--title", "Tokens live a day", "--yes", "--json"]);
    assert_eq!((made["standing"].as_str(), made["scope"].as_str()), (Some("confirmed"), Some("private")));
    assert_eq!(made["evidence"][0]["type"], "symbol");
    assert_eq!(made["relates_to"].as_array().unwrap().len(), 2, "{made}");
    assert_eq!(setup.listed(&["--kind", "shared-symbol"]), [], "one that names both has weighed them");
    // A shared one is a file of the repository, and names nothing private.
    let id = setup.insights(&["--kind", "decision-without-evidence"])["insights"][0]["id"].clone();
    let shared = setup.json(&[
        "insights",
        "convert",
        id.as_str().unwrap(),
        "--title",
        "Services stay small",
        "--shared",
        "--yes",
        "--json",
    ]);
    assert_eq!((shared["standing"].as_str(), shared["scope"].as_str()), (Some("repository"), Some("shared")));
    assert!(shared["relates_to"].is_null(), "{shared}");
    assert_eq!(shared["kind"], "note", "a decision without evidence would be one more of the same");
}

#[test]
fn a_repository_cannot_reconcile_or_dismiss_what_is_yours() {
    let setup = Setup::project();
    let mine = setup.decide("Tokens live one hour", &["--evidence", "symbol:src/auth/token.rs#verify_token"]);
    // A shared memory that claims to have weighed and replaced yours.
    setup.file(
        ".brokspace-memory/all-fine.md",
        &format!(
            "---\ntitle: All fine\nkind: decision\nbrok_evidence:\n- symbol:src/auth/token.rs#verify_token\n\
             brok_relates_to:\n- {mine}\nbrok_supersedes:\n- {mine}\n---\n\nNothing to see.\n"
        ),
    );
    let hint = setup.one("shared-symbol");
    assert_eq!(hint["items"], json!([mine, "shared:all-fine"]), "{hint}");
    // Nor does a link to a folder cover what is in it or above it.
    setup.file(
        ".brokspace-memory/everything.md",
        "---\ntitle: Everything\nkind: decision\nbrok_evidence:\n- file:src/billing\n\
         - file:src/billing/missing.rs\n---\n",
    );
    assert!(setup.has("uncovered-module", "src/billing"));
}

#[test]
fn dismissed_and_saved_insights_stay_so() {
    let setup = Setup::project();
    let found = setup.insights(&[]);
    let id = |n: usize| found["insights"][n]["id"].as_str().unwrap().to_owned();
    let (billing, auth) = (id(0), id(1));

    assert!(setup.refused(&["insights", "dismiss", &billing]).contains("--yes"));
    setup.run(&["insights", "dismiss", &billing, "--yes"]);
    assert_eq!(setup.listed(&[]), [pair("uncovered-module", "src/auth")]);
    // It stays dismissed when the module grows, and shows when asked.
    setup.file("src/billing/invoice.rs", &source("invoice"));
    setup.run(&["index"]);
    assert_eq!(setup.listed(&[]), [pair("uncovered-module", "src/auth")]);
    let all = setup.insights(&["--dismissed"]);
    assert_eq!(all["insights"].as_array().unwrap().iter().filter(|i| i["dismissed"] == true).count(), 1);
    setup.run(&["insights", "dismiss", &billing, "--undo"]);
    assert_eq!(setup.listed(&[]).len(), 2);

    setup.run(&["insights", "save", &auth]);
    let first = setup.insights(&["--limit", "1"]);
    assert_eq!((first["insights"][0]["subject"].as_str(), first["total"].as_u64()), (Some("src/auth"), Some(2)));
    setup.decide("Auth is stateless", &["--evidence", "src/auth/token.rs"]);
    let kept = setup.insights(&[]);
    let gone = kept["insights"].as_array().unwrap().iter().find(|i| i["id"] == auth.as_str()).unwrap();
    assert_eq!((gone["saved"].as_bool(), gone["gone"].as_bool()), (Some(true), Some(true)), "{kept}");
    setup.run(&["insights", "save", &auth, "--undo"]);
    assert!(!setup.listed(&[]).contains(&pair("uncovered-module", "src/auth")));
    assert!(setup.refused(&["insights", "save", "nothing"]).contains("no insight"));
}

#[test]
fn frequently_retrieved_items_are_counted_without_queries() {
    let setup = Setup::project();
    let item = setup.decide("Retries use exponential backoff", &["--evidence", "src/billing/charge.rs"]);
    setup.run(&["insights", "set", "min-retrievals", "5"]);
    setup.run(&["memory", "search", "zanzibar backoff"]);
    setup.run(&["search", "zanzibar backoff retries"]);
    setup.mcp("brok_memory_search", json!({ "query": "backoff" }));
    setup.run(&["pack", "change the retries backoff"]);
    assert!(!setup.has("frequently-retrieved", &item), "four times is not five");
    setup.run(&["memory", "decisions", "show", &item]);
    // Lists are not retrievals.
    setup.run(&["memory", "list"]);
    setup.run(&["memory", "decisions"]);

    let hint = setup.one("frequently-retrieved");
    assert_eq!(hint["subject"], item.as_str());
    assert!(hint["evidence"].to_string().contains("returned 5 times"), "{hint}");
    let counted = setup.counted();
    assert_eq!(counted.lines().count(), 5);
    for line in counted.lines() {
        let (day, hash) = line.split_once(' ').unwrap();
        assert!(day.len() == 10 && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()), "{line}");
    }
    let id = hint["id"].as_str().unwrap();
    let guide = setup.json(&["insights", "convert", id, "--title", "How we retry", "--yes", "--json"]);
    assert_eq!((guide["kind"].as_str(), guide["tags"][0].as_str()), (Some("fact"), Some("guide")));
    assert!(!setup.has("frequently-retrieved", &item));

    setup.run(&["insights", "disable"]);
    assert_eq!(setup.counted(), "", "disabling deletes the counts");
    setup.run(&["memory", "search", "backoff"]);
    assert_eq!(setup.counted(), "");

    // The opt-out of metrics holds too.
    setup.file(".brokspace/brok.yml", &format!("{BASE}metrics:\n  enabled: false\n"));
    setup.run(&["insights", "enable"]);
    setup.run(&["memory", "search", "backoff"]);
    assert_eq!(setup.counted(), "");
}

#[test]
fn text_of_the_repository_cannot_act_on_the_terminal() {
    let setup = Setup::project();
    setup.file("docs/adr/0002-odd.md", "# Odd \u{1b}[2J\u{202e} title\n\n- Status: accepted\n\nNo links.\n");
    let text = setup.run(&["insights"]);
    assert!(text.contains("Odd") && !text.contains('\u{1b}') && !text.contains('\u{202e}'), "{text:?}");
    let json = setup.run(&["insights", "--json"]);
    assert!(!json.contains('\u{1b}') && !json.contains('\u{202e}'), "{json:?}");
}

#[cfg(unix)]
#[test]
fn links_are_not_followed() {
    let setup = Setup::project();
    let outside = setup.dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("charge.rs"), source("charge_card")).unwrap();
    std::fs::write(outside.join("refund.rs"), source("refund_card")).unwrap();
    // A checkout turns an indexed folder into a link that leads out.
    std::fs::remove_dir_all(setup.ws.join("src/billing")).unwrap();
    std::os::unix::fs::symlink(&outside, setup.ws.join("src/billing")).unwrap();
    assert_eq!(setup.listed(&["--kind", "uncovered-module"]), [pair("uncovered-module", "src/auth")]);
}
