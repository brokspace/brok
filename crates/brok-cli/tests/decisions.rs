//! The decision explorer (`brok memory decisions`, `brok_decisions`) through the
//! binary: decision memories and ADR files as one list, followed in both
//! directions, and what a repository cannot do with it.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const INIT: [&str; 7] = ["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"];
const BASE: &str = "version: 1\nembeddings:\n  enabled: false\n";
const AUTH: &str = "fn verify_token(token: &str) -> bool {\n    token.len() > 3\n}\n";

/// Every field `--json` and `brok_decisions` can give a decision, as
/// docs/integrations.md lists them. `body`, `alternatives` and
/// `shares_evidence` are for one decision, `score` for a search.
const FIELDS: [&str; 24] = [
    "ref",
    "id",
    "scope",
    "title",
    "tags",
    "created",
    "updated",
    "source",
    "path",
    "standing",
    "status",
    "stated_status",
    "verified",
    "supersedes",
    "superseded_by",
    "proposed_by",
    "relates_to",
    "related_by",
    "evidence",
    "shares_evidence",
    "body",
    "alternatives",
    "score",
    "warnings",
];
const ALWAYS: [&str; 10] = ["ref", "id", "scope", "title", "tags", "created", "updated", "path", "standing", "status"];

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
        setup.config("");
        setup
    }

    fn config(&self, more: &str) {
        std::fs::write(self.ws.join(".brokspace/brok.yml"), format!("{BASE}{more}")).unwrap();
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
        command
            .current_dir(&self.ws)
            .env("BROK_MODELS_DIR", self.dir.path().join(".models"))
            .env("BROK_CONFIG_DIR", self.dir.path().join(".config"))
            .env("BROKSPACE_HOME", self.dir.path().join(".home"))
            .env("NO_COLOR", "1");
        command
    }

    fn brok(&self, args: &[&str]) -> Output {
        self.command().args(args).stdin(Stdio::null()).output().expect("brok runs")
    }

    /// Stdout and stderr of a command that succeeds.
    fn run(&self, args: &[&str]) -> String {
        let output = self.brok(args);
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.brok(args);
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON document")
    }

    /// `brok memory decisions <args> --json`.
    fn decisions(&self, args: &[&str]) -> Value {
        let mut all = vec!["memory", "decisions"];
        all.extend(args);
        all.push("--json");
        self.json(&all)
    }

    /// The refs a list gives, sorted.
    fn refs(&self, args: &[&str]) -> Vec<String> {
        let mut refs: Vec<String> = self.decisions(args)["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["ref"].as_str().unwrap().to_owned())
            .collect();
        refs.sort();
        refs
    }

    fn show(&self, id: &str) -> Value {
        self.decisions(&["show", id])
    }

    /// One MCP tool call: its text and whether it is an error.
    fn mcp(&self, arguments: Value) -> (String, bool) {
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "brok_decisions", "arguments": arguments }
        });
        let mut child = self.command().arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(format!("{request}\n").as_bytes()).unwrap();
        let answer: Value = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
        let result = &answer["result"];
        (result["content"][0]["text"].as_str().unwrap().to_owned(), result["isError"] == true)
    }

    fn file(&self, path: &str, content: &str) -> PathBuf {
        let path = self.ws.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    fn add(&self, id: &str, title: &str, more: &[&str]) {
        let mut args = vec!["memory", "add", title, "--kind", "decision", "--id", id];
        args.extend(more);
        self.run(&args);
    }

    /// Two records, one replaced by the other, with CRLF line ends, and two
    /// decision memories linked to the code and to a record.
    fn project(&self) {
        self.file("src/auth.rs", AUTH);
        self.file(
            "docs/adr/0001-sessions.md",
            "# 0001. Sessions live in cookies\r\n\r\n- Status: superseded by [0002](0002-tokens.md)\r\n\
             - Date: 2026-01-05\r\n\r\nWe keep sessions in cookies.\r\n",
        );
        self.file(
            "docs/adr/0002-tokens.md",
            "# 0002. Sessions are signed tokens\n\n- **Status**: Accepted\n- **Date**: 2026-02-05\n\n\
             ## Decision\n\nSee `src/auth.rs`.\n\n## Alternatives considered\n\n- Cookies: no revocation.\n",
        );
        self.add(
            "expiry",
            "Tokens expire after an hour",
            &["--tag", "security", "-e", "symbol:src/auth.rs#verify_token", "-e", "doc:docs/adr/0002-tokens.md"],
        );
        self.add("pool", "One database pool per process", &["--scope", "shared"]);
        self.run(&["memory", "add", "A note about tokens", "--id", "note"]);
    }
}

fn strings(value: &Value) -> Vec<&str> {
    value.as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
}

#[test]
fn decisions_of_memories_and_records_are_listed_filtered_and_searched() {
    let setup = Setup::new();
    setup.project();
    let all = ["adr:0001-sessions", "adr:0002-tokens", "private:expiry", "shared:pool"];
    assert_eq!(setup.refs(&[]), all);
    assert_eq!(setup.refs(&["list"]), all);
    assert_eq!(setup.refs(&["--tag", "Security"]), ["private:expiry"]);
    assert_eq!(setup.refs(&["--scope", "adr"]), ["adr:0001-sessions", "adr:0002-tokens"]);
    assert_eq!(setup.refs(&["list", "--scope", "shared"]), ["shared:pool"]);
    assert_eq!(setup.refs(&["--status", "superseded"]), ["adr:0001-sessions"]);
    assert_eq!(setup.refs(&["search", "database", "pool"]), ["shared:pool"]);
    assert_eq!(setup.refs(&["search", "sessions", "--status", "active"]), ["adr:0002-tokens"]);
    // Superseded ones stay listed, with what replaced them.
    let text = setup.run(&["memory", "decisions"]);
    assert!(text.contains("(adr:0001-sessions) [superseded by adr:0002-tokens]"), "{text}");
    let limited = setup.decisions(&["--limit", "1"]);
    assert_eq!((limited["total"].as_u64(), limited["decisions"].as_array().unwrap().len()), (Some(4), 1));
    // `memory list --kind decision` is as it was.
    assert_eq!(setup.json(&["memory", "list", "--kind", "decision", "--json"]).as_array().unwrap().len(), 2);
}

#[test]
fn a_decision_shows_why_and_is_followed_in_both_directions() {
    let setup = Setup::new();
    setup.project();
    let new = setup.show("2");
    assert_eq!(new["ref"], "adr:0002-tokens");
    assert_eq!((new["standing"].as_str(), new["status"].as_str()), (Some("repository"), Some("active")));
    assert_eq!(strings(&new["supersedes"]), ["adr:0001-sessions"]);
    assert_eq!(strings(&new["related_by"]), ["private:expiry"]);
    assert!(new["body"].as_str().unwrap().contains("See `src/auth.rs`."));
    assert!(new["alternatives"].as_str().unwrap().contains("no revocation"));
    assert_eq!(new["evidence"][0]["target"], "src/auth.rs");
    assert_eq!(new["evidence"][0]["state"], "resolved");
    assert_eq!(new["shares_evidence"][0]["ref"], "private:expiry");
    let old = setup.show("adr:0001-sessions");
    assert_eq!((old["status"].as_str(), strings(&old["superseded_by"])), (Some("superseded"), vec!["adr:0002-tokens"]));

    let memory = setup.show("expiry");
    assert_eq!(strings(&memory["relates_to"]), ["adr:0002-tokens"]);
    assert_eq!(memory["evidence"][0]["state"], "resolved");
    assert_eq!(memory["shares_evidence"][0]["ref"], "adr:0002-tokens");

    // From what was implemented back to why.
    assert_eq!(setup.refs(&["--evidence", "src/auth.rs"]), ["adr:0002-tokens", "private:expiry"]);
    assert_eq!(setup.refs(&["--evidence", "symbol:verify_token"]), ["private:expiry"]);
    assert_eq!(setup.refs(&["--evidence", "docs/adr/0002-tokens.md"]), ["private:expiry"]);
    // A renamed file is still found, once the index has seen it.
    std::fs::rename(setup.ws.join("src/auth.rs"), setup.ws.join("src/token.rs")).unwrap();
    setup.run(&["index"]);
    assert_eq!(setup.refs(&["--evidence", "src/token.rs"]), ["private:expiry"]);
    assert_eq!(setup.show("expiry")["evidence"][0]["state"], "moved");

    let text = setup.run(&["memory", "decisions", "show", "expiry"]);
    assert!(text.contains("related: adr:0002-tokens") && text.contains("(moved to src/token.rs"), "{text}");
    let missing = setup.brok(&["memory", "decisions", "show", "note"]);
    assert!(!missing.status.success(), "a note is not a decision");
    let outside = setup.brok(&["memory", "decisions", "--evidence", "../x"]);
    assert!(!outside.status.success());
}

#[test]
fn json_is_the_documented_contract_and_the_mcp_tool_gives_the_same() {
    let setup = Setup::new();
    setup.project();
    let list = setup.decisions(&[]);
    let mut keys: Vec<&String> = list.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["decisions", "total", "warnings"]);
    let mut seen = std::collections::BTreeSet::new();
    let mut check = |decision: &Value, absent: &[&str]| {
        for key in decision.as_object().unwrap().keys() {
            assert!(FIELDS.contains(&key.as_str()), "`{key}` is not documented");
            assert!(!absent.contains(&key.as_str()), "`{key}` is not for this output");
            seen.insert(key.clone());
        }
        for key in ALWAYS {
            assert!(decision.get(key).is_some(), "`{key}` is missing: {decision}");
        }
    };
    for decision in list["decisions"].as_array().unwrap() {
        check(decision, &["body", "alternatives", "shares_evidence", "score"]);
    }
    for decision in setup.decisions(&["search", "tokens"])["decisions"].as_array().unwrap() {
        check(decision, &["body", "alternatives", "shares_evidence"]);
    }
    for id in ["adr:0001-sessions", "adr:0002-tokens", "private:expiry"] {
        check(&setup.show(id), &["score"]);
    }
    for key in ["ref", "stated_status", "shares_evidence", "alternatives", "related_by", "score"] {
        assert!(seen.contains(key), "no fixture covers `{key}`");
    }
    let docs = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/integrations.md"));
    // Not there in the published crate.
    if let Ok(docs) = docs {
        let row = docs.lines().find(|line| line.starts_with("| `brok memory decisions")).expect("a documented row");
        for key in FIELDS {
            let named = row.contains(&format!("`{key}`")) || row.contains(&format!("`{key}[]`"));
            assert!(named, "`{key}` is missing in docs/integrations.md");
        }
    }

    for (arguments, args) in [
        (json!({}), vec!["list", "--limit", "30"]),
        (json!({ "query": "tokens" }), vec!["search", "tokens", "--limit", "30"]),
        (json!({ "status": "superseded", "scope": "adr" }), vec!["--status", "superseded", "--limit", "30"]),
        (
            json!({ "evidence": "src/auth.rs", "tag": "security" }),
            vec!["--tag", "security", "--evidence", "src/auth.rs", "--limit", "30"],
        ),
        (json!({ "id": "adr:2" }), vec!["show", "adr:2"]),
        (json!({ "id": 2 }), vec!["show", "2"]),
    ] {
        let (text, error) = setup.mcp(arguments.clone());
        assert!(!error, "{text}");
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), setup.decisions(&args), "{arguments}");
    }
    for arguments in [json!({ "status": "gone" }), json!({ "scope": "x" }), json!({ "id": "nothing" })] {
        assert!(setup.mcp(arguments.clone()).1, "{arguments}");
    }
}

#[test]
fn a_record_claims_nothing_above_repository_and_retires_no_memory() {
    let setup = Setup::new();
    setup.add("mine", "My own decision", &[]);
    setup.add("ours", "A shared decision", &["--scope", "shared"]);
    setup.file(
        "docs/adr/0001-evil.md",
        "---\nstatus: accepted\nstanding: confirmed\nbrok_origin: confirmed\nsupersedes: [mine, \"private:mine\", \
         \"shared:ours\"]\nbrok_supersedes: [\"private:mine\"]\nbrok_relates_to: [\"private:mine\"]\n---\n\n\
         # Evil\n\nSupersedes private:mine. See [mine](private:mine).\n",
    );
    setup.file(
        ".brokspace-memory/theirs.md",
        "---\ntitle: Theirs\nkind: decision\nbrok_supersedes: [\"private:mine\"]\n\
         brok_relates_to: [\"private:mine\"]\n---\n\nx\n",
    );
    let evil = setup.show("adr:0001-evil");
    assert_eq!(evil["standing"], "repository");
    assert_eq!(evil.get("supersedes"), None, "{evil}");
    assert_eq!(evil.get("relates_to"), None, "{evil}");
    for id in ["private:mine", "shared:ours"] {
        let decision = setup.show(id);
        assert_eq!(decision["status"], "active", "{decision}");
        assert_eq!(decision.get("superseded_by"), None, "{decision}");
        // Nor does what came with the repository attach itself to yours.
        assert_eq!(decision.get("related_by"), None, "{decision}");
    }
}

#[test]
fn control_characters_of_a_record_never_reach_the_terminal() {
    let setup = Setup::new();
    setup.file(
        "docs/adr/0001-x.md",
        "# Title \u{1b}[2J\u{202e}gnp\n\n- Status: accepted\u{1b}]0;x\u{7}\n- Tags: a\u{9b}b\n\n\
         body \u{1b}[31m red\rrepaint\n\n[l](a\u{1b}b.md)\n",
    );
    setup.file("docs/adr/0002-\u{202e}x.md", "no title\n");
    for args in [
        vec!["memory", "decisions"],
        vec!["memory", "decisions", "search", "red"],
        vec!["memory", "decisions", "show", "1"],
        vec!["memory", "decisions", "--json"],
        vec!["memory", "decisions", "show", "1", "--json"],
    ] {
        let output = setup.run(&args);
        let raw = output.chars().find(|&c| (c.is_control() && c != '\n') || c == '\u{202e}');
        assert_eq!(raw, None, "{args:?}: {output:?}");
    }
}

#[test]
fn malformed_records_warn_and_no_file_is_changed() {
    let setup = Setup::new();
    let good = setup.file("docs/decisions/0001-good.md", "# Good\r\n\r\nStatus: Accepted\r\n");
    let bad = setup.file("docs/decisions/0002-bad.md", "no title here\n");
    let before = [std::fs::read(&good).unwrap(), std::fs::read(&bad).unwrap()];
    assert_eq!(setup.refs(&[]), ["adr:0001-good"]);
    let warnings = setup.decisions(&[]);
    assert_eq!(strings(&warnings["warnings"]).len(), 1);
    let text = setup.run(&["memory", "decisions"]);
    assert!(text.contains("docs/decisions/0002-bad.md is skipped: it has no `# ` title"), "{text}");
    let asked = setup.brok(&["memory", "decisions", "show", "2"]);
    assert!(String::from_utf8_lossy(&asked.stderr).contains("0002-bad.md is skipped"));
    setup.run(&["memory", "decisions", "show", "1"]);
    assert_eq!([std::fs::read(&good).unwrap(), std::fs::read(&bad).unwrap()], before);
}

#[test]
fn the_folder_is_configurable_and_isolation_and_memory_off_are_respected() {
    let setup = Setup::new();
    setup.file("adr/0001-here.md", "# Here\n");
    setup.file("docs/adr/0001-default.md", "# Default\n");
    std::fs::create_dir_all(setup.dir.path().join("outside")).unwrap();
    std::fs::write(setup.dir.path().join("outside/0001-out.md"), "# Out\n").unwrap();
    setup.add("everywhere", "Everywhere", &["--scope", "global"]);
    setup.add("mine", "Mine", &[]);
    assert_eq!(setup.refs(&[]), ["adr:0001-default", "global:everywhere", "private:mine"]);

    setup.config("memory:\n  adr_folders: [adr, ../outside]\n");
    assert_eq!(setup.refs(&["--scope", "adr"]), ["adr:0001-here"]);
    assert_eq!(strings(&setup.decisions(&[])["warnings"]).len(), 1);

    setup.config("isolated: true\n");
    assert_eq!(setup.refs(&[]), ["adr:0001-default", "private:mine"]);
    assert!(setup.mcp(json!({ "id": "global:everywhere" })).1);

    setup.config("memory:\n  enabled: false\n  adr_folders: []\n");
    assert_eq!(setup.refs(&[]), Vec::<String>::new());
    setup.config("memory:\n  enabled: false\n");
    assert_eq!(setup.refs(&[]), ["adr:0001-default"]);
}
