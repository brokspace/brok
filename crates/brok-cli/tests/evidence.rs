//! Evidence links of memories (ADR 0027), through the binary: writing them,
//! what reading finds when the code moves, and where it never looks.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

/// Shaped like a provider token, and plainly not one.
const FAKE: &str = "ghp_notarealtokennotarealtokennotreal";
const INIT: [&str; 7] = ["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"];
const AUTH: &str = "const LIMIT: u32 = 3;\n\nfn verify_token(token: &str) -> bool {\n    token.len() > 3\n}\n";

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
        setup.init(&setup.ws);
        setup
    }

    /// A workspace without embeddings, so `brok index` needs no model.
    fn init(&self, ws: &Path) {
        std::fs::create_dir_all(ws).unwrap();
        assert!(self.brok_in(ws, &INIT).status.success());
        std::fs::write(ws.join(".brokspace/brok.yml"), "version: 1\nembeddings:\n  enabled: false\n").unwrap();
    }

    fn command(&self, ws: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
        command
            .current_dir(ws)
            .env("BROK_MODELS_DIR", self.dir.path().join(".models"))
            .env("BROK_CONFIG_DIR", self.dir.path().join(".config"))
            .env("BROKSPACE_HOME", self.dir.path().join(".home"))
            .env("NO_COLOR", "1");
        command
    }

    fn brok_in(&self, ws: &Path, args: &[&str]) -> Output {
        self.command(ws).args(args).stdin(Stdio::null()).output().expect("brok runs")
    }

    fn run_in(&self, ws: &Path, args: &[&str]) -> String {
        let output = self.brok_in(ws, args);
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
    }

    fn run(&self, args: &[&str]) -> String {
        self.run_in(&self.ws, args)
    }

    /// Stderr of a command that fails.
    fn refused(&self, args: &[&str]) -> String {
        let output = self.brok_in(&self.ws, args);
        assert!(!output.status.success(), "{args:?} succeeded");
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    fn json_in(&self, ws: &Path, args: &[&str]) -> Value {
        let output = self.brok_in(ws, args);
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON document")
    }

    fn json(&self, args: &[&str]) -> Value {
        self.json_in(&self.ws, args)
    }

    fn evidence(&self, id: &str) -> Vec<Value> {
        self.json(&["memory", "show", "--json", id])["evidence"].as_array().cloned().unwrap_or_default()
    }

    /// One MCP tool call: its text and whether it is an error.
    fn mcp(&self, tool: &str, arguments: Value) -> (String, bool) {
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments }
        });
        let mut child = self.command(&self.ws).arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(format!("{request}\n").as_bytes()).unwrap();
        let answer: Value = serde_json::from_slice(&child.wait_with_output().unwrap().stdout).unwrap();
        let result = &answer["result"];
        (result["content"][0]["text"].as_str().unwrap().to_owned(), result["isError"] == true)
    }

    fn file(&self, path: &str, content: &str) {
        let path = self.ws.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// A shared memory written by hand, as one that came with a clone.
    fn commit(&self, id: &str, evidence: &[&str]) -> PathBuf {
        let folder = self.ws.join(".brokspace-memory");
        std::fs::create_dir_all(&folder).unwrap();
        let list: String = evidence.iter().map(|e| format!("- {}\n", json!(e))).collect();
        let path = folder.join(format!("{id}.md"));
        std::fs::write(
            &path,
            format!("---\ntitle: {id} quokka\nbrok_schema: 1\nbrok_evidence:\n{list}---\n\nquokka\n"),
        )
        .unwrap();
        path
    }
}

fn state(link: &Value) -> &str {
    link["state"].as_str().unwrap_or("-")
}

fn states(evidence: &[Value]) -> Vec<&str> {
    evidence.iter().map(state).collect()
}

#[test]
fn evidence_round_trips_in_every_scope_and_holds_no_content() {
    let setup = Setup::new();
    setup.file("src/auth.rs", AUTH);
    setup.file("docs/tokens.md", "# Tokens\n\n## Expiry rules\n\nOne hour.\n");
    let vault = setup.dir.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    let vault_yaml = vault.to_string_lossy().replace('\\', "/");
    std::fs::write(
        setup.ws.join(".brokspace/brok.yml"),
        format!("version: 1\nembeddings:\n  enabled: false\nmemory:\n  obsidian:\n    vault: '{vault_yaml}'\n"),
    )
    .unwrap();
    setup.run(&["trust", "--yes"]);
    for scope in ["private", "shared", "global", "obsidian"] {
        let id = format!("all-{scope}");
        let other = setup.json(&["memory", "add", "--json", "--scope", scope, "--id", &format!("o-{scope}"), "Other"]);
        assert_eq!(other["scope"], scope);
        let saved = setup.json(&[
            "memory",
            "add",
            "--json",
            "--scope",
            scope,
            "--id",
            &id,
            "Tokens expire",
            "--evidence",
            "src/auth.rs:3-5",
            "--evidence",
            "symbol:src/auth.rs#verify_token",
            "-e",
            "doc:docs/tokens.md#expiry-rules",
            "-e",
            "test:src/auth.rs#verify_token",
            "-e",
            "pr:https://github.com/acme/shop/pull/12",
            "-e",
            "commit:1a2b3c4",
            "-e",
            &format!("memory:o-{scope}"),
        ]);
        let evidence = saved["evidence"].as_array().unwrap();
        assert_eq!(
            states(evidence),
            ["resolved", "resolved", "resolved", "resolved", "-", "unresolved", "resolved"],
            "{scope}: {evidence:#?}"
        );
        assert_eq!(evidence[0]["target"], "src/auth.rs#L3-5");
        assert_eq!((&evidence[0]["start_line"], &evidence[0]["end_line"]), (&json!(3), &json!(5)));
        assert_eq!(evidence[0]["changed"], false);
        assert_eq!(evidence[1]["start_line"], 3, "{scope}");
        assert_eq!(evidence[2]["start_line"], 3, "{scope}: the heading");

        let path = PathBuf::from(saved["path"].as_str().unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("brok_schema: 1") && text.contains("- file:src/auth.rs#L3-5 @sha256:"), "{text}");
        assert!(!text.contains("token.len()") && !text.contains("One hour"), "no content copied: {text}");
        if scope == "obsidian" {
            assert!(text.contains("files:\n- src/auth.rs\n- docs/tokens.md\n"), "{text}");
        }
        // What is read is what was written, and a rewrite without it keeps it.
        let again = setup.json(&["memory", "add", "--json", "--scope", scope, "--id", &id, "Tokens expire soon"]);
        assert_eq!(&again["evidence"], &saved["evidence"], "{scope}");
        let shown = setup.json(&["memory", "show", "--json", "--scope", scope, &id]);
        assert_eq!(&shown["evidence"], &saved["evidence"], "{scope}");
    }
}

#[test]
fn memory_link_adds_and_removes_without_touching_the_text() {
    let setup = Setup::new();
    setup.file("src/auth.rs", AUTH);
    setup.json(&["memory", "add", "--json", "--id", "d", "Decision", "--body", "Why."]);
    let linked = setup.run(&["memory", "link", "d", "src/auth.rs:3-5", "commit:abcd1234"]);
    assert!(linked.contains("evidence: file:src/auth.rs#L3-5 (resolved)"), "{linked}");
    let shown = setup.json(&["memory", "show", "--json", "d"]);
    assert_eq!(
        (&shown["title"], &shown["body"], &shown["standing"]),
        (&json!("Decision"), &json!("Why."), &json!("confirmed"))
    );

    // Linking again renews the fingerprint instead of listing it twice.
    let before = setup.evidence("d")[0]["fingerprint"].clone();
    setup.file("src/auth.rs", &format!("{AUTH}// more\n"));
    assert_eq!(setup.evidence("d")[0]["changed"], true);
    setup.run(&["memory", "link", "d", "src/auth.rs:3-5"]);
    let now = setup.evidence("d");
    assert_eq!(now.len(), 2);
    assert!(now[0]["fingerprint"] != before && now[0]["changed"] == false, "{now:#?}");

    assert!(setup.refused(&["memory", "link", "d", "--remove", "src/nope.rs"]).contains("has no evidence"));
    setup.run(&["memory", "link", "d", "--remove", "src/auth.rs:3-5", "commit:abcd1234"]);
    assert!(setup.evidence("d").is_empty());
    assert!(setup.refused(&["memory", "link", "nothing", "src/auth.rs"]).contains("no memory"));
}

#[test]
fn renamed_moved_and_deleted_are_reported_and_never_removed() {
    let setup = Setup::new();
    setup.file("src/auth.rs", AUTH);
    setup.file("src/gone.rs", "fn going_away() {}\n");
    setup.file("src/old_name.rs", "fn stays_the_same() {\n    1;\n}\n");
    setup.run(&["index"]);
    // A symbol named alone is pinned to the one file that defines it.
    setup.run(&[
        "memory",
        "add",
        "--id",
        "m",
        "Auth",
        "-e",
        "src/old_name.rs",
        "-e",
        "symbol:verify_token",
        "-e",
        "src/gone.rs",
        "-e",
        "symbol:src/gone.rs#going_away",
        "-e",
        "src/auth.rs:1-5",
    ]);
    let linked = setup.evidence("m");
    assert_eq!(linked[1]["target"], "src/auth.rs#verify_token");
    assert_eq!(states(&linked), ["resolved"; 5]);
    let path = PathBuf::from(setup.json(&["memory", "show", "--json", "m"])["path"].as_str().unwrap());
    let written = std::fs::read_to_string(&path).unwrap();

    // Rename a file, move a symbol, delete a file, shorten one.
    std::fs::rename(setup.ws.join("src/old_name.rs"), setup.ws.join("src/new_name.rs")).unwrap();
    setup.file("src/auth.rs", "const LIMIT: u32 = 3;\n");
    setup.file("src/session.rs", &format!("// sessions\n\n{AUTH}"));
    std::fs::remove_file(setup.ws.join("src/gone.rs")).unwrap();

    // Before the index sees the changes nothing is claimed to have moved.
    assert_eq!(states(&setup.evidence("m")), ["unresolved"; 5]);
    setup.run(&["index"]);
    let found = setup.evidence("m");
    assert_eq!(states(&found), ["moved", "moved", "unresolved", "unresolved", "unresolved"], "{found:#?}");
    assert_eq!(found[0]["path"], "src/new_name.rs");
    assert_eq!((&found[1]["path"], &found[1]["start_line"]), (&json!("src/session.rs"), &json!(5)));
    assert_eq!(found[4]["detail"], "the file has 1 lines");

    let text = setup.run(&["memory", "show", "m"]);
    assert!(text.contains("evidence: file:src/old_name.rs (moved to src/new_name.rs)"), "{text}");
    assert!(text.contains("evidence: file:src/gone.rs (unresolved, no such file)"), "{text}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written, "reading changes nothing");
}

#[test]
fn without_an_index_the_working_tree_still_answers() {
    let setup = Setup::new();
    setup.file("src/auth.rs", AUTH);
    setup.run(&[
        "memory",
        "add",
        "--id",
        "m",
        "Auth",
        "-e",
        "src/auth.rs",
        "-e",
        "symbol:src/auth.rs#verify_token",
        "-e",
        "symbol:verify_token",
    ]);
    let found = setup.evidence("m");
    assert_eq!(states(&found), ["resolved", "resolved", "unresolved"], "{found:#?}");
    assert!(found[2]["detail"].as_str().unwrap().contains("brok index"));
    std::fs::rename(setup.ws.join("src/auth.rs"), setup.ws.join("src/other.rs")).unwrap();
    let found = setup.evidence("m");
    assert_eq!(states(&found), ["unresolved"; 3]);
    assert!(found[0]["detail"].as_str().unwrap().contains("brok index"));
}

#[test]
fn paths_outside_the_workspace_are_refused_and_never_read() {
    let setup = Setup::new();
    std::fs::write(setup.dir.path().join("outside.rs"), AUTH).unwrap();
    let absolute = setup.dir.path().join("outside.rs").to_string_lossy().into_owned();
    setup.json(&["memory", "add", "--json", "--id", "m", "M"]);
    for evidence in [
        "../outside.rs",
        absolute.as_str(),
        "file:~/outside.rs",
        "symbol:../outside.rs#verify_token",
        "file:.git/config",
        "doc:.brokspace/brok.yml",
        "commit:--output=x",
        "commit:HEAD",
    ] {
        assert!(setup.refused(&["memory", "add", "No", "-e", evidence]).contains("not usable"), "{evidence}");
        assert!(setup.refused(&["memory", "link", "m", evidence]).contains("not usable"), "{evidence}");
        let (answer, error) = setup.mcp("brok_memory_save", json!({ "title": "No", "evidence": [evidence] }));
        assert!(error, "{evidence}: {answer}");
    }
    assert_eq!(setup.json(&["memory", "list", "--json"]).as_array().unwrap().len(), 1);

    // A committed file says what it likes: it is read, and finds nothing outside.
    setup.commit(
        "theirs",
        &["file:../outside.rs", &format!("file:{absolute}"), "commit:--version", "file:.git/HEAD", "doc:a.md\u{1b}[2J"],
    );
    let found = setup.evidence("theirs");
    assert_eq!(states(&found), ["unresolved", "unresolved"], "the rest is ignored with a warning: {found:#?}");
    assert!(!setup.run(&["memory", "show", "theirs"]).contains('\u{1b}'));
}

#[cfg(unix)]
#[test]
fn links_that_lead_out_of_the_workspace_are_not_followed() {
    let setup = Setup::new();
    let outside = setup.dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.rs"), AUTH).unwrap();
    setup.file("src/real.rs", AUTH);
    std::os::unix::fs::symlink(&outside, setup.ws.join("away")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret.rs"), setup.ws.join("one.rs")).unwrap();
    std::os::unix::fs::symlink("real.rs", setup.ws.join("src/alias.rs")).unwrap();
    setup.commit(
        "theirs",
        &["file:away/secret.rs", "file:away/missing.rs", "symbol:one.rs#verify_token", "file:src/alias.rs"],
    );
    let found = setup.evidence("theirs");
    assert_eq!(states(&found), ["unresolved", "unresolved", "unresolved", "resolved"], "{found:#?}");
    // The same answer whether the file out there exists or not.
    assert_eq!(found[0]["detail"], found[1]["detail"]);
    assert!(setup.refused(&["memory", "add", "No", "-e", "away/secret.rs"]).contains("outside"));
}

#[test]
fn secrets_and_credential_files_stay_out() {
    let setup = Setup::new();
    setup.file(".env", "API_KEY=notarealkey\n");
    let saved = setup.json(&[
        "memory",
        "add",
        "--json",
        "S",
        "-e",
        ".env",
        "-e",
        &format!("pr:https://bob:{FAKE}@example.com/1"),
    ]);
    let evidence = saved["evidence"].as_array().unwrap();
    assert!(evidence[0].get("fingerprint").is_none(), "{evidence:#?}");
    assert!(evidence[0]["detail"].as_str().unwrap().contains("credential"));
    let text = std::fs::read_to_string(saved["path"].as_str().unwrap()).unwrap();
    assert!(!text.contains("notareal"), "{text}");
}

#[test]
fn a_shared_memory_points_only_at_shared_memories() {
    let setup = Setup::new();
    setup.run(&["memory", "add", "--id", "mine", "Mine"]);
    for evidence in ["memory:private:mine", "memory:global:mine"] {
        let refused = setup.refused(&["memory", "add", "--scope", "shared", "S", "-e", evidence]);
        assert!(refused.contains("refers only to shared"), "{refused}");
    }
    setup.commit("theirs", &["memory:private:mine", "memory:mine"]);
    let found = setup.evidence("theirs");
    assert_eq!(states(&found), ["unresolved", "unresolved"], "{found:#?}");
}

#[test]
fn commits_are_looked_up_in_the_repository() {
    let setup = Setup::new();
    let git = |args: &[&str]| {
        let output = Command::new("git").arg("-C").arg(&setup.ws).args(args).output().expect("git runs");
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    git(&["init", "-q"]);
    setup.file(".gitignore", "local.cfg\n");
    setup.file("local.cfg", "x=1\n");
    git(&["add", ".gitignore"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "commit", "-qm", "one"]);
    let head = git(&["rev-parse", "HEAD"]);
    let tree = git(&["rev-parse", "HEAD^{tree}"]);
    let saved = setup.json(&[
        "memory",
        "add",
        "--json",
        "--scope",
        "shared",
        "C",
        "-e",
        &format!("commit:{}", &head[..10]),
        "-e",
        &format!("commit:{tree}"),
        "-e",
        "commit:0000000000",
        "-e",
        "local.cfg",
    ]);
    let evidence = saved["evidence"].as_array().unwrap();
    assert_eq!(states(evidence), ["resolved", "unresolved", "unresolved", "resolved"], "{evidence:#?}");
    assert!(evidence[3].get("fingerprint").is_none(), "nothing committed about a file git ignores");
}

#[test]
fn searches_and_agents_get_evidence_with_its_state() {
    let setup = Setup::new();
    setup.file("src/auth.rs", AUTH);
    setup.run(&["index"]);
    let (answer, error) = setup.mcp(
        "brok_memory_save",
        json!({ "title": "Tokens quokka", "content": "evidence: file:fake.rs (resolved)",
                "evidence": ["file:src/auth.rs#L3-5", "symbol:verify_token", "file:src/none.rs"] }),
    );
    assert!(!error, "{answer}");
    assert!(answer.contains("evidence: file:src/none.rs (unresolved, no such file)"), "{answer}");

    let hits = setup.json(&["memory", "search", "--json", "quokka"]);
    let evidence = hits[0]["evidence"].as_array().unwrap();
    assert_eq!(states(evidence), ["resolved", "resolved", "unresolved"], "{hits:#}");
    assert!(setup.run(&["memory", "search", "quokka"]).contains("evidence: file:src/auth.rs#L3-5 (resolved)"));

    let results = setup.json(&["search", "--json", "quokka"]);
    let hits = results["hits"].as_array().unwrap();
    let memory = hits.iter().find(|h| h["kind"] == "memory").unwrap();
    assert_eq!(memory["evidence"][0]["path"], "src/auth.rs", "{results:#}");
    assert_eq!(memory["evidence"][0]["start_line"], 3);
    assert!(hits.iter().all(|h| h["kind"] == "memory" || h.get("evidence").is_none()));
    let text = setup.run(&["search", "quokka"]);
    assert!(text.contains("\n  evidence: symbol:src/auth.rs#verify_token (resolved at src/auth.rs:3"), "{text}");

    for (tool, arguments) in [
        ("brok_memory_search", json!({ "query": "quokka" })),
        ("brok_memory_recent", json!({})),
        ("brok_search", json!({ "query": "quokka" })),
        ("brok_search", json!({ "query": "quokka", "scope": "workspace" })),
    ] {
        let (answer, error) = setup.mcp(tool, arguments);
        assert!(!error && answer.contains("evidence: file:src/auth.rs#L3-5 (resolved)"), "{tool}: {answer}");
    }
}

#[test]
fn linked_and_isolated_workspaces_keep_their_boundaries() {
    let setup = Setup::new();
    let api = setup.dir.path().join("api");
    setup.init(&api);
    std::fs::create_dir_all(api.join("src")).unwrap();
    std::fs::write(api.join("src/orders.rs"), "fn create_order() {}\n").unwrap();
    setup.file("src/auth.rs", AUTH);
    setup.run(&["memory", "add", "--scope", "global", "--id", "global-one", "Global"]);
    std::fs::create_dir_all(api.join(".brokspace-memory")).unwrap();
    std::fs::write(
        api.join(".brokspace-memory/theirs.md"),
        "---\ntitle: Orders quokka\nbrok_evidence:\n- file:src/orders.rs\n- file:src/auth.rs\n\
         - memory:global:global-one\n---\n\nquokka\n",
    )
    .unwrap();
    setup.run(&["link", "add", "api", "../api"]);
    let check = || {
        let hits = setup.json(&["memory", "search", "--json", "quokka"]);
        let evidence = hits[0]["evidence"].as_array().unwrap().clone();
        // Its own sources only: not this workspace's file or the user's memories.
        assert_eq!(states(&evidence), ["resolved", "unresolved", "unresolved"], "{hits:#}");
        assert_eq!(evidence[0]["path"], "../api/src/orders.rs");
    };
    check();
    setup.run_in(&api, &["isolate"]);
    check();

    // In an isolated workspace the global memories are not there to point at.
    setup.run(&["memory", "add", "--id", "points", "Points", "-e", "memory:global:global-one"]);
    assert_eq!(states(&setup.evidence("points")), ["resolved"]);
    setup.run(&["isolate"]);
    assert_eq!(states(&setup.evidence("points")), ["unresolved"]);
}
