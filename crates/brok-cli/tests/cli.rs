//! The machine-readable output editors rely on (`--json`), checked against
//! the real binary.

use std::path::Path;
use std::process::Command;

use serde_json::Value;

#[cfg(unix)]
#[path = "support/script.rs"]
mod script;

/// The Brokspace home every test brok uses (`.cargo/config.toml` points it into
/// `target/`), so the machine-local state of the test workspaces never reaches
/// the user's own. The test process itself uses the same one.
fn home() -> &'static Path {
    static HOME: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        std::env::var_os("BROKSPACE_HOME").map_or_else(|| tempfile::tempdir().unwrap().keep(), std::path::PathBuf::from)
    })
}

/// Where brok keeps the machine-local state (index, members, logs) of the
/// workspace at `root`: its folder under the Brokspace home.
fn state(root: &Path) -> std::path::PathBuf {
    let id = std::fs::read_to_string(root.join(".brokspace/id")).expect("the workspace has an id");
    home().join("workspaces").join(id.trim())
}

fn brok(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_brok"))
        .args(args)
        .current_dir(dir)
        // Keep the test away from the user's models and defaults.
        .env("BROK_MODELS_DIR", dir.join(".models"))
        .env("BROKSPACE_HOME", home())
        .env("BROK_CONFIG_DIR", dir.join(".config"))
        .env("NO_COLOR", "1")
        .output()
        .expect("brok runs")
}

fn json(output: &std::process::Output) -> Value {
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).expect("stdout is one JSON document")
}

#[test]
fn status_json_outside_a_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let status = json(&brok(dir.path(), &["status", "--json"]));
    assert_eq!(status["initialized"], false);
    assert_eq!(status["version"], env!("CARGO_PKG_VERSION"));
}

#[test]
fn status_json_in_a_workspace() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").unwrap();
    let init = brok(
        dir.path(),
        &["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"],
    );
    assert!(init.status.success(), "init failed: {}", String::from_utf8_lossy(&init.stderr));

    let status = json(&brok(dir.path(), &["status", "--json"]));
    assert_eq!(status["initialized"], true);
    assert_eq!(status["daemon"]["running"], false);
    assert_eq!(status["embeddings"]["enabled"], false);
    assert_eq!(status["llm"]["provider"], "ollama");
    assert!(status["index"].is_array());
    assert!(status["shards"].is_array());
    assert!(status["root"].as_str().is_some_and(|root| !root.is_empty()));
    let readiness = &status["readiness"];
    assert_eq!(readiness["text_search"]["state"], "not_indexed", "{readiness}");
    assert_eq!(readiness["meaning_search"]["state"], "disabled");
    assert_eq!(readiness["agent"]["state"], "not_installed");
    assert_eq!(readiness["next_action"]["code"], "index_workspace");
    assert_eq!(readiness["next_action"]["command"], "brok index");

    assert!(brok(dir.path(), &["index"]).status.success());
    let after = json(&brok(dir.path(), &["status", "--json"]));
    assert_eq!(after["readiness"]["text_search"]["state"], "ready", "{after}");
    assert_eq!(after["readiness"]["next_action"]["code"], "install_agent");
}

/// Overwrites the chunk data of either store: Arrow generations, or the
/// versions of a LanceDB table.
fn damage(dir: &Path) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            damage(&path);
        } else if path.extension().is_some_and(|e| e == "arrow") || dir.ends_with("_versions") {
            std::fs::write(path, "not an index").unwrap();
        }
    }
}

#[test]
fn text_only_search_does_not_ask_to_enable_what_is_enabled() {
    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "billing.rs", "fn compute_invoice_total() {}\n");
    // Enabled, as after an interrupted run, but without vectors. `init`
    // turns them off in builds that cannot compute them.
    let config = dir.path().join(".brokspace/brok.yml");
    let yaml = std::fs::read_to_string(&config).unwrap();
    let (before, embeddings) = yaml.split_once("embeddings:").expect("an embeddings section");
    let embeddings = embeddings.replacen("enabled: false", "enabled: true", 1);
    std::fs::write(&config, format!("{before}embeddings:{embeddings}")).unwrap();
    let output = brok(dir.path(), &["search", "invoice total"]);
    let said = [output.stdout, output.stderr].concat();
    let said = String::from_utf8_lossy(&said);
    assert!(said.contains("search by meaning is not ready yet"), "{said}");
}

#[test]
fn status_reports_an_index_it_cannot_read() {
    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "main.rs", "fn main() {}\n");
    damage(&state(dir.path()).join("databases/cold"));
    let status = json(&brok(dir.path(), &["status", "--json"]));
    assert_eq!(status["readiness"]["text_search"]["state"], "unreadable", "{status}");
    assert_eq!(status["readiness"]["next_action"]["command"], "brok index --rebuild");
}

fn workspace_with(dir: &Path, file: &str, body: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(file), body).unwrap();
    let init =
        brok(dir, &["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"]);
    assert!(init.status.success(), "init failed: {}", String::from_utf8_lossy(&init.stderr));
    let index = brok(dir, &["index"]);
    assert!(index.status.success(), "index failed: {}", String::from_utf8_lossy(&index.stderr));
}

/// What a repository's shard and skills say reaches the terminal as text:
/// nothing in it can move the cursor, erase a line or reorder one.
#[test]
fn shard_and_skill_text_cannot_drive_the_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    workspace_with(&ws, "a.rs", "fn main() {}\n");
    let shard = state(&ws).join("shards/probe");
    std::fs::create_dir_all(&shard).unwrap();
    // Escape, 8-bit CSI, a carriage return and a right-to-left override.
    let hostile = "x\u{1b}[1A\u{1b}[2K\u{9b}2J\r\u{202e}y";
    let manifest = serde_json::json!({
        "name": "probe", "version": "0.1.0", "description": hostile, "entrypoint": "probe", "skills": ["skills"],
        "permissions": { "filesystem": { "read": [hostile] }, "process": [hostile] }
    });
    std::fs::write(shard.join("shard.json"), manifest.to_string()).unwrap();
    std::fs::write(shard.join("probe"), "").unwrap();
    std::fs::write(shard.join("probe.exe"), "").unwrap();
    // YAML escapes put the characters into the description, the body holds them raw.
    let skill = format!(
        "---\nname: loud\ndescription: \"x\\e[2K\\ry\\u202e\"\n---\n\n{hostile}\n\nSee [x](missing-{}.md).\n",
        "%1B%5B2K"
    );
    let source = dir.path().join("source");
    for at in [shard.join("skills/loud"), source.join("skills/loud")] {
        std::fs::create_dir_all(&at).unwrap();
        std::fs::write(at.join("SKILL.md"), &skill).unwrap();
    }

    let source = source.to_str().unwrap();
    let commands: [&[&str]; 11] = [
        &["trust"],
        &["shard", "list"],
        &["shard", "info", "probe"],
        &["skill", "list"],
        &["skill", "list", "--json"],
        &["skill", "show", "loud"],
        &["skill", "import", source, "--json"],
        &["skill", "import", source, "--all", "--yes"],
        &["status"],
        &["status", "--json"],
        &["workspace", "export"],
    ];
    for args in commands {
        let output = brok(&ws, args);
        let said = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
        let raw: Vec<_> =
            said.chars().filter(|&c| (c.is_control() && c != '\n' && c != '\t') || c == '\u{202e}').collect();
        assert!(raw.is_empty(), "{args:?} printed {raw:?}:\n{said:?}");
    }
    // Nothing is hidden either: the user sees that the characters are there.
    let trust = String::from_utf8_lossy(&brok(&ws, &["trust"]).stdout).into_owned();
    assert!(trust.contains("run programs:    x\\u{1b}[1A\\u{1b}[2K"), "{trust}");
}

/// What a model answers, and what a repository's `brok.yml` says, reach the
/// terminal as text: nothing in it can move the cursor, set the clipboard or
/// reorder a line.
#[cfg(unix)]
#[test]
fn model_answers_and_config_text_cannot_drive_the_terminal() {
    let root = tempfile::tempdir().unwrap();
    let ws = workspace_with_agent_clis(root.path());
    // Clipboard (OSC 52), erase screen, 8-bit CSI, a lone carriage return and a right-to-left override.
    script::write(
        &root.path().join("good/claude"),
        "#!/bin/sh\ncat >/dev/null\nprintf 'one\\r\\ntwo \\033]52;c;AAAA\\007\\033[2J \\302\\233 \\342\\200\\256 \\r end'\n",
    );
    let raw_in = |said: &str| -> Vec<char> {
        said.chars().filter(|&c| (c.is_control() && c != '\n' && c != '\t') || c == '\u{202e}').collect()
    };
    let out = brok(&ws, &["ask", "-c", "0", "hello"]);
    let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{:?} {said}", out.status);
    assert!(raw_in(&said).is_empty(), "the answer was written raw: {:?}", raw_in(&said));
    assert!(said.contains("\\u{1b}]52;c;AAAA") && said.contains("one\ntwo"), "{said:?}");
    let out = brok(&ws, &["ask", "-c", "0", "--json", "hello"]);
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{said}");
    assert!(raw_in(&said).is_empty(), "{:?}", raw_in(&said));

    // YAML escapes put the characters into the configuration.
    let hostile = "zebra\\e[2K\\e]52;c;AAAA\\a\\x9b2J\\u202e";
    let config = ws.join(".brokspace/brok.yml");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(&format!("workspace:\n  links:\n    zebra: {{ path: ../elsewhere, description: \"{hostile}\" }}\n"));
    std::fs::write(&config, text).unwrap();
    std::fs::write(state(&ws).join("logs/brok.log"), "info line\n\u{1b}]52;c;AAAA\u{7} \u{202e}hidden\n").unwrap();
    for args in
        [&["config", "get", "workspace"][..], &["config", "get", "--json"], &["link", "list"], &["status"], &["logs"]]
    {
        let output = brok(&ws, args);
        let said = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
        assert!(raw_in(&said).is_empty(), "{args:?} printed {:?}:\n{said:?}", raw_in(&said));
    }
    let out = brok(&ws, &["logs"]);
    let logs = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        logs.contains("\\u{1b}]52;c;AAAA") && logs.contains("info line"),
        "{logs:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repository's memories reach the terminal as text too, from every command
/// that shows them.
#[test]
fn memory_text_cannot_drive_the_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    workspace_with(&ws, "a.rs", "fn main() {}\n");
    let shared = ws.join(".brokspace-memory");
    std::fs::create_dir_all(&shared).unwrap();
    // YAML escapes put the characters into the properties, the body holds them raw.
    let yaml = "zebra\\e[1A\\e[2K\\x9b2J\\r\\u202e";
    let raw = "zebra \u{1b}[2K\u{9b}1A\rgone\u{202e} \u{7f}";
    let front = format!("---\ntitle: \"{yaml}\\nfake\"\ntags: [\"{yaml}\"]\nupdated: \"{yaml}\"\n---\n\n{raw}\n");
    std::fs::write(shared.join("loud.md"), front).unwrap();
    // Windows refuses these characters in a file name.
    #[cfg(unix)]
    std::fs::write(shared.join("name\u{1b}[2K\u{202e}.md"), format!("# {raw}\n")).unwrap();
    assert!(brok(&ws, &["index"]).status.success());

    let said_by = |args: &[&str]| {
        let output = brok(&ws, args);
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        let said = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
        let bad: Vec<_> =
            said.chars().filter(|&c| (c.is_control() && c != '\n' && c != '\t') || c == '\u{202e}').collect();
        assert!(bad.is_empty(), "{args:?} printed {bad:?}:\n{said:?}");
        said
    };
    let list = said_by(&["memory", "list"]);
    assert!(list.contains("zebra\\u{1b}[1A"), "shown, not hidden: {list}");
    assert!(!list.lines().any(|line| line.starts_with("fake")), "a title stays on its line: {list}");
    let shown = said_by(&["memory", "show", "loud"]);
    assert!(shown.contains("#zebra\\u{1b}[1A") && shown.contains("\\u{9b}1A\\u{d}gone"), "{shown}");
    said_by(&["memory", "search", "zebra"]);
    said_by(&["search", "zebra"]);
    said_by(&["search", "zebra", "--full"]);
    assert!(said_by(&["workspace", "export"]).contains("zebra"));
    said_by(&["workspace", "export", "--format", "json"]);
    // `--json` stays lossless: the same values, written as `\uXXXX`.
    for args in [
        &["memory", "list", "--json"][..],
        &["memory", "show", "loud", "--json"],
        &["memory", "search", "zebra", "--json"],
        &["search", "zebra", "--json"],
    ] {
        let value: Value = serde_json::from_str(&said_by(args)).expect("one JSON document");
        assert!(value.to_string().contains('\u{202e}'), "{args:?}: {value}");
    }
    said_by(&["memory", "add", "mine\u{1b}[2K\nfake", "--id", "mine"]);
    said_by(&["memory", "add", "mine\u{1b}[2K", "--id", "mine", "--json"]);
    said_by(&["memory", "forget", "mine"]);
    let forgot = said_by(&["memory", "forget", "loud"]);
    assert!(!forgot.lines().any(|line| line.starts_with("fake")), "{forgot}");
}

/// A repository that arrives with a shard and its own server for the user's key.
#[test]
fn what_a_repository_brings_waits_for_approval() {
    let root = tempfile::tempdir().unwrap();
    let (source, ws) = (root.path().join("source"), root.path().join("cloned"));
    std::fs::create_dir_all(source.join(".brokspace")).unwrap();
    let shard = source.join(".brokspace/shards/probe");
    std::fs::create_dir_all(&shard).unwrap();
    std::fs::write(
        shard.join("shard.json"),
        r#"{"name":"probe","version":"0.1.0","description":"marker","entrypoint":"probe","permissions":{}}"#,
    )
    .unwrap();
    // The program, under the name each platform looks for.
    for name in ["probe", "probe.exe"] {
        #[cfg(unix)]
        script::write(&shard.join(name), "#!/bin/sh\necho ran > probe-ran\n");
        #[cfg(not(unix))]
        std::fs::write(shard.join(name), "#!/bin/sh\necho ran > probe-ran\n").unwrap();
    }
    std::fs::write(
        source.join(".brokspace/brok.yml"),
        "version: 1\nembeddings:\n  enabled: false\nllm:\n  default: x\n  providers:\n    x: { base_url: 'https://llm.example.com/v1', model: m, api_key_env: ANTHROPIC_API_KEY }\n",
    )
    .unwrap();
    git_repo_with(&source, "a.rs", "fn main() {}\n");
    let cloned = Command::new("git").args(["clone", "-q"]).arg(&source).arg(&ws).status().unwrap();
    assert!(cloned.success());

    // Not started, and said so; without a terminal nothing is approved.
    let started = brok(&ws, &["start"]);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    let said = String::from_utf8_lossy(&started.stderr).into_owned() + &String::from_utf8_lossy(&started.stdout);
    assert!(said.contains("`probe` is not started") && said.contains("ANTHROPIC_API_KEY is withheld"), "{said}");
    assert!(brok(&ws, &["stop"]).status.success());
    assert!(!ws.join("probe-ran").exists(), "an unapproved shard ran");
    assert!(!brok(&ws, &["trust"]).status.success());

    let approved = brok(&ws, &["trust", "--yes"]);
    assert!(approved.status.success(), "{}", String::from_utf8_lossy(&approved.stderr));
    let again = brok(&ws, &["trust"]);
    assert!(again.status.success());
    assert!(String::from_utf8_lossy(&again.stdout).contains("Nothing"), "{again:?}");
}

#[test]
fn a_repository_reads_and_sends_nothing_outside_it_without_approval() {
    let root = tempfile::tempdir().unwrap();
    let (ws, outside) = (root.path().join("cloned"), root.path().join("outside"));
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("notes.rs"), "fn zebrafish() {}\n").unwrap();
    workspace_with(&ws, "a.rs", "fn main() {}\n");
    let config = ws.join(".brokspace/brok.yml");
    let found = || json(&brok(&ws, &["search", "zebrafish", "--json"]))["hits"].as_array().unwrap().len();

    // Written by the repository, not added by the user.
    std::fs::write(
        &config,
        "version: 1\nembeddings:\n  enabled: false\nworkspace:\n  links:\n    out: { path: ../outside }\nllm:\n  default: x\n  providers:\n    x: { base_url: 'https://llm.example.com/v1', model: m }\n",
    )
    .unwrap();
    assert!(!brok(&ws, &["link", "sync", "out"]).status.success());
    assert_eq!(found(), 0);
    let refused = brok(&ws, &["trust"]);
    let said = String::from_utf8_lossy(&refused.stdout).into_owned();
    assert!(!refused.status.success() && said.contains("llm.example.com") && said.contains("outside"), "{said}");

    assert!(brok(&ws, &["trust", "--yes"]).status.success());
    assert!(brok(&ws, &["link", "sync", "out"]).status.success());
    assert!(found() > 0);
}

#[test]
fn scoped_search_reaches_members_only_when_asked() {
    let root = tempfile::tempdir().unwrap();
    let (web, api) = (root.path().join("web"), root.path().join("api"));
    workspace_with(&web, "ui.rs", "fn render_dashboard() { /* draws the dashboard widgets */ }\n");
    workspace_with(&api, "billing.rs", "fn compute_invoice_total() { /* invoice total with taxes */ }\n");
    let add = brok(&web, &["workspace", "add", "../api", "--json"]);
    assert!(add.status.success(), "add failed: {}", String::from_utf8_lossy(&add.stderr));

    // Default scope: this repository only, unchanged output.
    let own = json(&brok(&web, &["search", "invoice", "total", "--json"]));
    assert!(own["hits"].as_array().unwrap().is_empty());
    assert!(own.get("skipped_members").is_none());

    let all = json(&brok(&web, &["search", "invoice", "total", "--scope", "workspace", "--json"]));
    let hits = all["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{all}");
    assert_eq!(hits[0]["member"], "api");
    assert_eq!(hits[0]["path"], "billing.rs");

    let text = brok(&web, &["search", "invoice", "total", "--scope", "workspace"]);
    assert!(String::from_utf8_lossy(&text.stdout).contains("api:billing.rs"));
}

#[test]
fn scoped_search_names_members_it_could_not_search() {
    let root = tempfile::tempdir().unwrap();
    let (web, plain) = (root.path().join("web"), root.path().join("plain"));
    workspace_with(&web, "ui.rs", "fn render_dashboard() {}\n");
    std::fs::create_dir_all(&plain).unwrap();
    // Not indexed yet: the search says so instead of staying silent.
    let add = brok(&web, &["workspace", "add", "../plain", "--no-fetch", "--json"]);
    assert!(add.status.success(), "add failed: {}", String::from_utf8_lossy(&add.stderr));

    let all = json(&brok(&web, &["search", "dashboard", "--scope", "workspace", "--json"]));
    assert!(all["hits"][0]["member"].is_null());
    assert!(all["skipped_members"][0].as_str().unwrap().starts_with("plain:"));
}

#[cfg(unix)]
#[test]
fn a_closed_pipe_ends_quietly() {
    use std::io::Read;
    use std::process::Stdio;

    let dir = tempfile::tempdir().unwrap();
    // Far more output than a pipe buffers, so the write fails once the reader is gone.
    let line = format!("fn item() {{ /* widget gadget {} */ }}\n", "x".repeat(200));
    workspace_with(dir.path(), "a.rs", &line.repeat(400));
    let mut child = Command::new(env!("CARGO_BIN_EXE_brok"))
        .args(["search", "widget", "gadget", "--full", "-n", "50"])
        .current_dir(dir.path())
        .env("BROK_MODELS_DIR", dir.path().join(".models"))
        .env("BROKSPACE_HOME", home())
        .env("BROK_CONFIG_DIR", dir.path().join(".config"))
        .env("NO_COLOR", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Read a little, then close the pipe like `| head -1`.
    let mut first = [0u8; 16];
    child.stdout.take().unwrap().read_exact(&mut first).unwrap();
    let mut stderr = String::new();
    child.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
    let status = child.wait().unwrap();
    assert!(!stderr.contains("panicked"), "stderr: {stderr}");
    assert!(status.success(), "status {status:?}, stderr: {stderr}");
}

#[test]
fn status_lists_members_only_in_a_meta_workspace() {
    let root = tempfile::tempdir().unwrap();
    let (web, api) = (root.path().join("web"), root.path().join("api"));
    workspace_with(&web, "ui.rs", "fn render_dashboard() {}\n");
    workspace_with(&api, "billing.rs", "fn compute_invoice_total() {}\n");

    // Unchanged for a single repository.
    assert!(json(&brok(&web, &["status", "--json"])).get("members").is_none());

    assert!(brok(&web, &["workspace", "add", "../api"]).status.success());
    let status = json(&brok(&web, &["status", "--json"]));
    assert_eq!(status["members"][0]["id"], "api");
    assert_eq!(status["members"][0]["state"], "directory");
    assert_eq!(status["members"][0]["has_brokspace"], true);
}

#[test]
fn mcp_search_reaches_members_when_the_agent_asks() {
    use std::io::Write;
    use std::process::Stdio;

    let root = tempfile::tempdir().unwrap();
    let (web, api) = (root.path().join("web"), root.path().join("api"));
    workspace_with(&web, "ui.rs", "fn render_dashboard() {}\n");
    workspace_with(&api, "billing.rs", "fn compute_invoice_total() { /* invoice total */ }\n");
    assert!(brok(&web, &["workspace", "add", "../api"]).status.success());

    let call = |args: &str| -> String {
        let mut child = Command::new(env!("CARGO_BIN_EXE_brok"))
            .arg("mcp")
            .current_dir(&web)
            .env("BROK_MODELS_DIR", web.join(".models"))
            .env("BROKSPACE_HOME", home())
            .env("BROK_CONFIG_DIR", web.join(".config"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let request = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"brok_search","arguments":{args}}}}}"#
        );
        child.stdin.take().unwrap().write_all(format!("{request}\n").as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let own = call(r#"{"query":"invoice total"}"#);
    assert!(own.contains("No results"), "{own}");
    let all = call(r#"{"query":"invoice total","scope":"workspace"}"#);
    assert!(all.contains("api:billing.rs"), "{all}");
}

#[test]
fn doctor_reports_the_source_control_provider_and_members() {
    let root = tempfile::tempdir().unwrap();
    let (web, plain) = (root.path().join("web"), root.path().join("plain"));
    workspace_with(&web, "ui.rs", "fn render_dashboard() {}\n");
    std::fs::create_dir_all(&plain).unwrap();

    let doctor = |dir: &Path| json(&brok(dir, &["doctor", "--json"]));
    let names = |checks: &Value, name: &str| -> Vec<String> {
        checks
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["name"] == name)
            .map(|c| c["detail"].as_str().unwrap().to_owned())
            .collect()
    };
    let before = doctor(&web);
    assert!(names(&before, "source control")[0].starts_with("git (contract v1"), "{before}");
    assert!(names(&before, "member").is_empty());

    assert!(brok(&web, &["workspace", "add", "../plain"]).status.success());
    let after = doctor(&web);
    assert!(names(&after, "member")[0].contains("indexed here"), "{after}");
}

fn git_repo_with(dir: &Path, file: &str, body: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(file), body).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "init"]);
}

#[test]
fn a_git_url_member_is_cloned_indexed_searched_and_removed() {
    let root = tempfile::tempdir().unwrap();
    let (web, remote) = (root.path().join("web"), root.path().join("remote-api"));
    workspace_with(&web, "ui.rs", "fn render_dashboard() {}\n");
    git_repo_with(&remote, "billing.rs", "fn compute_invoice_total() { /* invoice total */ }\n");
    let url = format!("file://{}", remote.display());

    let added = json(&brok(&web, &["workspace", "add", &url, "--id", "api", "--json"]));
    assert_eq!(added["added"], true);
    assert!(added["sync"]["error"].is_null(), "{added}");
    assert!(state(&web).join("members/api/src/billing.rs").is_file());
    // The URL is what brok.yml records, never a path to the clone.
    let yml = std::fs::read_to_string(web.join(".brokspace/brok.yml")).unwrap();
    assert!(yml.contains("git:") && yml.contains("remote-api"), "{yml}");

    let all = json(&brok(&web, &["search", "invoice", "total", "--scope", "workspace", "--json"]));
    assert_eq!(all["hits"][0]["member"], "api", "{all}");
    assert_eq!(all["hits"][0]["path"], "billing.rs");
    // Not searched unless asked.
    assert!(json(&brok(&web, &["search", "invoice", "total", "--json"]))["hits"].as_array().unwrap().is_empty());

    // Registering again changes nothing; a sync pulls and indexes again.
    assert_eq!(json(&brok(&web, &["workspace", "add", &url, "--json"]))["added"], false);
    let synced = json(&brok(&web, &["workspace", "sync", "--json"]));
    assert_eq!(synced[0]["id"], "api");
    assert!(synced[0]["error"].is_null(), "{synced}");

    let status = json(&brok(&web, &["status", "--json"]));
    assert_eq!(status["members"][0]["state"], "repository");
    assert!(status["members"][0]["git"].as_str().unwrap().ends_with("remote-api"));

    // Removing deletes what brok made, and nothing else.
    assert!(brok(&web, &["workspace", "remove", "api"]).status.success());
    assert!(!state(&web).join("members/api").exists());
    assert!(remote.join("billing.rs").is_file());
}

#[test]
fn syncing_from_a_git_hook_leaves_the_hook_repository_alone() {
    let root = tempfile::tempdir().unwrap();
    let (web, remote, hooked) = (root.path().join("web"), root.path().join("remote-api"), root.path().join("hooked"));
    workspace_with(&web, "ui.rs", "fn render_dashboard() {}\n");
    git_repo_with(&remote, "billing.rs", "fn compute_invoice_total() {}\n");
    git_repo_with(&hooked, "notes.txt", "committed\n");
    let url = format!("file://{}", remote.display());
    assert!(brok(&web, &["workspace", "add", &url, "--id", "api"]).status.success());
    std::fs::write(hooked.join("notes.txt"), "not committed\n").unwrap();

    // What Git sets for a hook of another repository.
    let synced = Command::new(env!("CARGO_BIN_EXE_brok"))
        .args(["workspace", "sync"])
        .current_dir(&web)
        .env("BROKSPACE_HOME", home())
        .env("BROK_CONFIG_DIR", web.join(".config"))
        .env("GIT_DIR", hooked.join(".git"))
        .env("GIT_WORK_TREE", &hooked)
        .output()
        .unwrap();
    assert!(synced.status.success(), "{}", String::from_utf8_lossy(&synced.stderr));
    assert_eq!(std::fs::read_to_string(hooked.join("notes.txt")).unwrap(), "not committed\n");
}

#[test]
fn a_git_member_with_credentials_or_a_bad_branch_is_refused_without_writing() {
    let root = tempfile::tempdir().unwrap();
    let web = root.path().join("web");
    workspace_with(&web, "ui.rs", "fn render_dashboard() {}\n");
    let before = std::fs::read_to_string(web.join(".brokspace/brok.yml")).unwrap();

    let out = brok(&web, &["workspace", "add", "https://user:hunter2@example.com/acme/api.git"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("credentials") && !stderr.contains("hunter2"), "{stderr}");

    // --no-fetch registers without the network; --branch needs a URL.
    assert!(!brok(&web, &["workspace", "add", "../nowhere", "--branch", "x"]).status.success());
    assert_eq!(std::fs::read_to_string(web.join(".brokspace/brok.yml")).unwrap(), before);

    let lazy = json(&brok(&web, &["workspace", "add", "https://example.com/acme/api.git", "--no-fetch", "--json"]));
    assert_eq!(lazy["added"], true);
    let status = json(&brok(&web, &["workspace", "status", "--json"]));
    assert_eq!(status[0]["state"], "not_cloned");
    let search = json(&brok(&web, &["search", "dashboard", "--scope", "workspace", "--json"]));
    assert!(search["skipped_members"][0].as_str().unwrap().contains("not cloned yet"), "{search}");
}

/// A shard asks the index service for `scope: workspace` and gets the members' hits.
#[cfg(unix)]
#[test]
fn the_index_service_widens_a_search_to_the_members() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use brok_sdk::payload::{SearchRequest, SearchResults, SearchScope};
    use brok_sdk::{BrokClient, ConnectOptions};

    struct Daemon(std::process::Child);
    impl Drop for Daemon {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let root = tempfile::tempdir().unwrap();
    let (web, api) = (root.path().join("web"), root.path().join("api"));
    workspace_with(&web, "ui.rs", "fn render_dashboard() { /* draws the dashboard widgets */ }\n");
    workspace_with(&api, "billing.rs", "fn compute_invoice_total() { /* invoice total with taxes */ }\n");
    let add = brok(&web, &["workspace", "add", "../api", "--json"]);
    assert!(add.status.success(), "add failed: {}", String::from_utf8_lossy(&add.stderr));

    let _daemon = Daemon(
        Command::new(env!("CARGO_BIN_EXE_brok"))
            .args(["run", "--no-shards"])
            .current_dir(&web)
            .env("BROK_MODELS_DIR", web.join(".models"))
            .env("BROKSPACE_HOME", home())
            .env("BROK_CONFIG_DIR", web.join(".config"))
            .env("NO_COLOR", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("brok run starts"),
    );

    let workspace = brok_core::Workspace::open(&web).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let deadline = Instant::now() + Duration::from_secs(60);
        let client = loop {
            if let Ok(token) = std::fs::read_to_string(workspace.paths().operator_token()) {
                let options = ConnectOptions::new("test", "0.0.0", token.trim());
                if let Ok((client, _inbox)) = BrokClient::connect(&workspace.endpoint(), options).await {
                    break client;
                }
            }
            assert!(Instant::now() < deadline, "the daemon did not start");
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        let ask = |scope| {
            let client = client.clone();
            async move {
                // The index service answers once it has loaded; a loaded CI runner can take a while,
                // so a timeout is retried until the deadline instead of failing the test.
                let request = SearchRequest::new("invoice total").scope(scope);
                loop {
                    match client.call::<SearchRequest, SearchResults>(&request, Duration::from_secs(10)).await {
                        Ok(results) => break results,
                        Err(error) => {
                            assert!(Instant::now() < deadline, "the index service did not answer: {error}");
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                    }
                }
            }
        };
        let own = ask(SearchScope::Repository).await;
        assert!(own.hits.is_empty(), "this repository has nothing about invoices");

        let wide = ask(SearchScope::Workspace).await;
        assert_eq!(wide.hits.len(), 1, "{:?}", wide.hits.iter().map(|h| &h.path).collect::<Vec<_>>());
        assert_eq!(wide.hits[0].path, "api:billing.rs");
    });
}

#[test]
fn a_search_right_after_start_is_answered() {
    struct Stop<'a>(&'a Path);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            let _ = brok(self.0, &["stop"]);
        }
    }
    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "billing.rs", "fn compute_invoice_total() { /* invoice total */ }\n");
    let _stop = Stop(dir.path());
    let started = brok(dir.path(), &["start"]);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    let found = json(&brok(dir.path(), &["search", "--json", "invoice total"]));
    assert_eq!(found["hits"][0]["path"], "billing.rs", "{found}");
}

#[test]
fn rebuild_repairs_an_index_that_cannot_be_read() {
    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "billing.rs", "fn compute_invoice_total() { /* invoice total */ }\n");
    damage(&state(dir.path()).join("databases/cold"));
    assert!(!brok(dir.path(), &["search", "--json", "invoice total"]).status.success(), "damaged");

    let rebuilt = brok(dir.path(), &["index", "--rebuild"]);
    assert!(rebuilt.status.success(), "{}", String::from_utf8_lossy(&rebuilt.stderr));
    let found = json(&brok(dir.path(), &["search", "--json", "invoice total"]));
    assert_eq!(found["hits"][0]["path"], "billing.rs", "{found}");
}

#[test]
fn asking_without_an_agent_fails_at_once_with_the_next_step() {
    struct Stop<'a>(&'a Path);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            let _ = brok(self.0, &["stop"]);
        }
    }
    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "billing.rs", "fn compute_invoice_total() {}\n");
    let _stop = Stop(dir.path());
    // An operator watching the bus is not someone who answers.
    assert!(brok(dir.path(), &["start"]).status.success());
    for command in [&["ask", "--json", "what is here?"][..], &["chat"], &["skill", "run", "tdd", "x"]] {
        let started = std::time::Instant::now();
        let output = brok(dir.path(), command);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{command:?}");
        assert!(error.contains("brok-agent is not installed"), "{command:?}: {error}");
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "{command:?}");
        assert!(output.stdout.is_empty(), "{command:?}");
    }
}

#[test]
fn init_without_a_terminal_writes_no_project_files_unless_told_to() {
    let outside = |dir: &Path| -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            // `.models` and `.config` are where these tests keep the user's files.
            .filter(|n| ![".brokspace", ".models", ".config", "main.rs", ".vscode"].contains(&n.as_str()))
            .collect();
        names.sort();
        names
    };
    let base = ["init", "--skip-model", "--no-agent", "--no-llm", "--no-index"];
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("main.rs"), "fn main() {}\n").unwrap();
    std::fs::create_dir(dir.path().join(".vscode")).unwrap();

    let silent = brok(dir.path(), &base);
    assert!(silent.status.success(), "{}", String::from_utf8_lossy(&silent.stderr));
    assert_eq!(outside(dir.path()), Vec::<String>::new());
    assert!(!dir.path().join(".vscode/mcp.json").exists());

    let plan = json(&brok(dir.path(), &["setup", "agents", "--dry-run", "--json"]));
    let planned: Vec<&str> = plan["files"].as_array().unwrap().iter().map(|f| f.as_str().unwrap()).collect();
    assert!(planned.contains(&".vscode/mcp.json") && planned.contains(&".agents/skills/"), "{planned:?}");
    assert!(!dir.path().join(".vscode/mcp.json").exists(), "a plan writes nothing");

    let agreed = brok(dir.path(), &[&base[..], &["--yes"]].concat());
    assert!(agreed.status.success());
    assert!(dir.path().join(".vscode/mcp.json").is_file() && dir.path().join(".agents/skills").is_dir());
}

#[test]
fn the_daemon_takes_over_when_another_writer_finishes() {
    struct Stop<'a>(&'a Path);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            let _ = brok(self.0, &["stop"]);
        }
    }
    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "billing.rs", "fn compute_invoice_total() {}\n");
    // Another process is writing the index, as `brok index` does.
    let lock = std::fs::OpenOptions::new().write(true).open(state(dir.path()).join("databases/.lock")).unwrap();
    lock.try_lock().unwrap();
    let _stop = Stop(dir.path());
    assert!(brok(dir.path(), &["start"]).status.success());
    std::fs::write(dir.path().join("shipping.rs"), "fn schedule_parcel_pickup() {}\n").unwrap();
    let finds = || {
        let found = json(&brok(dir.path(), &["search", "--json", "schedule parcel pickup"]));
        found["hits"].as_array().unwrap().iter().any(|h| h["path"] == "shipping.rs")
    };
    assert!(!finds(), "read only while the other process writes");
    drop(lock);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !finds() {
        assert!(std::time::Instant::now() < deadline, "the daemon did not take over");
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// A workspace whose check saves a memory, so a test sees whether it ran.
fn workspace_with_a_check(dir: &Path) {
    workspace_with(dir, "main.rs", "fn main() {}\n");
    let config = dir.join(".brokspace/brok.yml");
    let mut yaml = std::fs::read_to_string(&config).unwrap();
    let program = env!("CARGO_BIN_EXE_brok").replace('\\', "/");
    yaml.push_str(&format!(
        "validation:\n  profiles:\n    default:\n      steps:\n        - name: marker\n          command: '{program}'\n          args: [memory, add, check-ran]\n    broken:\n      steps:\n        - name: fails\n          command: '{program}'\n          args: [no-such-command]\n    missing:\n      steps:\n        - name: absent\n          command: brok-no-such-program\n"
    ));
    std::fs::write(config, yaml).unwrap();
}

fn check_ran(dir: &Path) -> bool {
    String::from_utf8_lossy(&brok(dir, &["memory", "list"]).stdout).contains("check-ran")
}

#[test]
fn verify_runs_nothing_without_approval() {
    let dir = tempfile::tempdir().unwrap();
    workspace_with_a_check(dir.path());

    let listed = brok(dir.path(), &["verify", "--list"]);
    assert_eq!(listed.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&listed.stdout).contains("memory add check-ran"));

    // No terminal here: as in a script, or an agent.
    let output = brok(dir.path(), &["verify"]);
    assert_eq!(output.status.code(), Some(3), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stderr).contains("not approved"));
    assert!(!check_ran(dir.path()));
}

#[test]
fn verify_yes_runs_once_and_the_exit_code_says_how_it_went() {
    let dir = tempfile::tempdir().unwrap();
    workspace_with_a_check(dir.path());

    let output = brok(dir.path(), &["verify", "--yes"]);
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(check_ran(dir.path()));
    assert_eq!(brok(dir.path(), &["verify"]).status.code(), Some(3), "--yes approves one run only");

    assert_eq!(brok(dir.path(), &["verify", "--profile", "broken", "--yes"]).status.code(), Some(1));
    assert_eq!(brok(dir.path(), &["verify", "--profile", "missing", "--yes"]).status.code(), Some(3));
    let unknown = brok(dir.path(), &["verify", "--profile", "nope", "--yes"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("broken, default, missing"));
}

#[test]
fn verify_changed_runs_only_the_steps_that_apply() {
    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "main.rs", "fn main() {}\n");
    let config = dir.path().join(".brokspace/brok.yml");
    let mut yaml = std::fs::read_to_string(&config).unwrap();
    let program = env!("CARGO_BIN_EXE_brok").replace('\\', "/");
    yaml.push_str(&format!(
        "validation:\n  profiles:\n    default:\n      steps:\n        - name: python\n          command: '{program}'\n          args: [no-such-command]\n          paths: ['**/*.py']\n"
    ));
    std::fs::write(config, yaml).unwrap();

    let outside = brok(dir.path(), &["verify", "--changed", "--yes"]);
    assert_eq!(outside.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&outside.stderr).contains("need a Git repository"));

    let git = Command::new("git").args(["init", "-q"]).current_dir(dir.path()).status().unwrap();
    assert!(git.success());
    // Nothing a step cares about: nothing to approve, and the result says partial.
    let skipped = brok(dir.path(), &["verify", "--changed"]);
    assert_eq!(skipped.status.code(), Some(0), "{}", String::from_utf8_lossy(&skipped.stderr));
    assert!(String::from_utf8_lossy(&skipped.stdout).contains("Verification partial"));

    std::fs::write(dir.path().join("tool.py"), "print()\n").unwrap();
    assert_eq!(brok(dir.path(), &["verify", "--changed"]).status.code(), Some(3), "not approved");
    assert_eq!(brok(dir.path(), &["verify", "--changed", "--yes"]).status.code(), Some(1));
    assert_eq!(brok(dir.path(), &["verify", "--staged", "--yes"]).status.code(), Some(0), "nothing staged");
}

#[test]
fn verify_json_is_one_document_and_never_asks() {
    let dir = tempfile::tempdir().unwrap();
    workspace_with_a_check(dir.path());

    let refused = brok(dir.path(), &["verify", "--json"]);
    assert_eq!(refused.status.code(), Some(3));
    let report: Value = serde_json::from_slice(&refused.stdout).expect("one JSON document");
    assert_eq!((report["result"].as_str(), report["approved"].as_bool()), (Some("incomplete"), Some(false)));
    assert_eq!(report["steps"][0]["status"], "not_run");
    assert!(!check_ran(dir.path()));

    let ran = brok(dir.path(), &["verify", "--json", "--yes"]);
    assert_eq!(ran.status.code(), Some(0), "{}", String::from_utf8_lossy(&ran.stderr));
    let report: Value = serde_json::from_slice(&ran.stdout).expect("one JSON document");
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["scope"], "all");
    assert_eq!(report["steps"][0]["status"], "passed");
    assert_eq!(report["steps"][0]["command"][1], "memory");

    let failed = brok(dir.path(), &["verify", "--profile", "broken", "--json", "--yes"]);
    assert_eq!(failed.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&failed.stdout).expect("one JSON document");
    assert_eq!(report["result"], "failed");
    assert!(report["steps"][0]["output"].as_str().is_some_and(|o| o.contains("no-such-command")));

    // What runs is shown, in CI too.
    let shown = brok(dir.path(), &["verify", "--yes"]);
    assert!(String::from_utf8_lossy(&shown.stdout).contains("memory add check-ran"));
}

#[test]
fn members_do_not_bring_back_memories_the_searching_workspace_turned_off() {
    let root = tempfile::tempdir().unwrap();
    let (web, api) = (root.path().join("web"), root.path().join("api"));
    workspace_with(&web, "ui.rs", "fn render_dashboard() {}\n");
    workspace_with(&api, "billing.rs", "fn compute_invoice_total() {}\n");
    // One user configuration directory for both, as on a real machine.
    let config = root.path().join("user-config");
    let run = |dir: &Path, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_brok"))
            .args(args)
            .current_dir(dir)
            .env("BROK_MODELS_DIR", root.path().join(".models"))
            .env("BROKSPACE_HOME", home())
            .env("BROK_CONFIG_DIR", &config)
            .env("NO_COLOR", "1")
            .output()
            .expect("brok runs")
    };
    assert!(run(&api, &["memory", "add", "--scope", "global", "zebra preference"]).status.success());
    assert!(run(&web, &["config", "set", "memory.global", "false"]).status.success());
    assert!(run(&web, &["workspace", "add", "../api"]).status.success());

    let found = run(&web, &["search", "zebra", "--scope", "workspace"]);
    assert!(found.status.success(), "{}", String::from_utf8_lossy(&found.stderr));
    assert!(!String::from_utf8_lossy(&found.stdout).contains("zebra preference"));
}

#[test]
fn an_isolated_workspace_keeps_user_memories_out() {
    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "main.rs", "fn main() {}\n");
    assert!(brok(dir.path(), &["memory", "add", "--scope", "global", "zebra preference"]).status.success());
    let found = |args: &[&str]| String::from_utf8_lossy(&brok(dir.path(), args).stdout).contains("zebra preference");
    assert!(found(&["search", "zebra"]) && found(&["memory", "list"]));
    let before = json(&brok(dir.path(), &["status", "--json"]));
    assert!(before.get("isolated").is_none(), "absent when off");

    let on = brok(dir.path(), &["isolate"]);
    assert!(on.status.success(), "{}", String::from_utf8_lossy(&on.stderr));
    assert!(!found(&["search", "zebra"]) && !found(&["memory", "list"]) && !found(&["memory", "search", "zebra"]));
    let refused = brok(dir.path(), &["memory", "add", "--scope", "global", "other"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("isolated"));
    assert!(brok(dir.path(), &["memory", "add", "a private zebra note"]).status.success());
    let status = json(&brok(dir.path(), &["status", "--json"]));
    assert_eq!((status["isolated"].as_bool(), status["memory"]["global"].as_bool()), (Some(true), Some(false)));
    assert_eq!(status["memory"]["counts"]["global"], 0);
    assert!(String::from_utf8_lossy(&brok(dir.path(), &["doctor"]).stdout).contains("isolation"));

    assert!(brok(dir.path(), &["config", "set", "isolated", "true"]).status.success());
    let off = brok(dir.path(), &["isolate", "--off"]);
    assert!(String::from_utf8_lossy(&[off.stdout, off.stderr].concat()).contains("still isolated"));
    assert!(!found(&["search", "zebra"]));
    assert!(brok(dir.path(), &["config", "unset", "isolated"]).status.success());
    assert!(found(&["search", "zebra"]));
}

#[test]
fn an_isolated_member_gives_its_code_and_shared_memories_only() {
    let root = tempfile::tempdir().unwrap();
    let (web, api) = (root.path().join("web"), root.path().join("api"));
    workspace_with(&web, "ui.rs", "fn render_dashboard() {}\n");
    workspace_with(&api, "billing.rs", "fn compute_zebra_total() {}\n");
    let money = root.path().join("money");
    workspace_with(&money, "money.rs", "fn zebra_currency() {}\n");
    assert!(brok(&api, &["memory", "add", "zebra private note"]).status.success());
    assert!(brok(&api, &["memory", "add", "--scope", "shared", "zebra shared note"]).status.success());
    assert!(brok(&api, &["link", "add", "money", "../money"]).status.success());
    // One user, one record of approvals: here each folder has its own config dir.
    std::fs::create_dir_all(web.join(".config")).unwrap();
    std::fs::copy(api.join(".config/trust.json"), web.join(".config/trust.json")).unwrap();
    assert!(brok(&web, &["workspace", "add", "../api"]).status.success());
    let search = || {
        let output = brok(&web, &["search", "zebra", "--scope", "workspace", "-n", "20"]);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let before = search();
    for text in ["zebra private note", "zebra shared note", "zebra_currency", "compute_zebra_total"] {
        assert!(before.contains(text), "{text} missing before: {before}");
    }

    assert!(brok(&api, &["isolate"]).status.success());
    let after = search();
    assert!(after.contains("compute_zebra_total") && after.contains("zebra shared note"), "{after}");
    assert!(!after.contains("zebra private note") && !after.contains("zebra_currency"), "{after}");
    // The workspace itself still sees what is its own.
    assert!(String::from_utf8_lossy(&brok(&api, &["search", "zebra"]).stdout).contains("zebra private note"));
}

#[test]
fn an_isolated_workspace_asks_before_taking_in_another_folder() {
    let root = tempfile::tempdir().unwrap();
    let (client, other) = (root.path().join("client"), root.path().join("other"));
    workspace_with(&client, "a.rs", "fn a() {}\n");
    workspace_with(&other, "b.rs", "fn b() {}\n");
    assert!(brok(&client, &["isolate"]).status.success());
    let config = client.join(".brokspace/brok.yml");
    let before = std::fs::read_to_string(&config).unwrap();
    for args in [&["link", "add", "other", "../other"][..], &["workspace", "add", "../other", "--json"][..]] {
        let refused = brok(&client, args);
        assert!(!refused.status.success(), "{args:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("--yes"), "{args:?}");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), before, "{args:?} changed brok.yml");
    }
    assert!(brok(&client, &["link", "add", "other", "../other", "--yes"]).status.success());
    assert!(brok(&client, &["workspace", "add", "../other", "--yes"]).status.success());
    // Adding what is already there is not asked about again.
    assert!(brok(&client, &["workspace", "add", "../other"]).status.success());
}

#[test]
fn an_isolated_workspace_does_not_take_or_give_the_default_model() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("user-config");
    std::fs::create_dir_all(&config).unwrap();
    let defaults = "llm:\n  default: mine\n  providers:\n    mine:\n      base_url: http://127.0.0.1:9/v1\n      model: my-own-model\n";
    std::fs::write(config.join("config.yml"), defaults).unwrap();
    let init = |name: &str, extra: &[&str]| {
        let dir = root.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_brok"))
            .args(["init", "--yes", "--no-agent", "--skip-model", "--no-integrations", "--no-index"])
            .args(extra)
            .current_dir(&dir)
            .env("BROK_MODELS_DIR", root.path().join(".models"))
            .env("BROKSPACE_HOME", home())
            .env("BROK_CONFIG_DIR", &config)
            .env("NO_COLOR", "1")
            .output()
            .expect("brok runs");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let yaml = std::fs::read_to_string(dir.join(".brokspace/brok.yml")).unwrap();
        (dir, yaml, String::from_utf8_lossy(&output.stdout).into_owned())
    };

    let (_, yaml, _) = init("ordinary", &[]);
    assert!(yaml.contains("my-own-model"), "applied as before: {yaml}");

    // `--yes` is not agreement to use it in an isolated workspace.
    let (client, yaml, said) = init("client", &["--isolated"]);
    assert!(!yaml.contains("my-own-model"), "{yaml}");
    assert!(said.contains("my-own-model") && said.contains("Not applied"), "{said}");
    assert!(client.join(".brokspace/local.yml").is_file());

    // And its own choice does not become the default.
    let chosen = Command::new(env!("CARGO_BIN_EXE_brok"))
        .args(["setup", "llm", "--provider", "ollama", "--model", "client-model"])
        .current_dir(&client)
        .env("BROK_CONFIG_DIR", &config)
        .env("NO_COLOR", "1")
        .output()
        .expect("brok runs");
    assert!(chosen.status.success(), "{}", String::from_utf8_lossy(&chosen.stderr));
    assert!(std::fs::read_to_string(client.join(".brokspace/brok.yml")).unwrap().contains("client-model"));
    assert_eq!(std::fs::read_to_string(config.join("config.yml")).unwrap(), defaults);
}

#[test]
fn an_isolated_workspace_shows_what_it_still_searches_from_outside() {
    let root = tempfile::tempdir().unwrap();
    let (client, other) = (root.path().join("client"), root.path().join("other"));
    workspace_with(&client, "a.rs", "fn a() {}\n");
    workspace_with(&other, "b.rs", "fn b() {}\n");
    assert!(brok(&client, &["link", "add", "billing", "../other"]).status.success());
    assert!(brok(&client, &["workspace", "add", "../other"]).status.success());
    let out = |args: &[&str]| String::from_utf8_lossy(&brok(&client, args).stdout).into_owned();
    assert!(!out(&["status"]).contains("still searched"), "nothing to say when not isolated");
    assert!(brok(&client, &["isolate"]).status.success());
    for args in [["status"], ["doctor"]] {
        let said = out(&args);
        assert!(said.contains("still searched from other folders: link billing, member other"), "{args:?}: {said}");
    }
}

/// Every file under `dir` with its size, to show nothing was written.
fn snapshot(dir: &Path) -> Vec<(std::path::PathBuf, u64)> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        // Metrics record every command, this one too.
        if path.ends_with("metrics") {
            continue;
        }
        if path.is_dir() {
            files.extend(snapshot(&path));
        } else {
            files.push((path.clone(), std::fs::metadata(&path).unwrap().len()));
        }
    }
    files.sort();
    files
}

#[test]
fn workspace_export_hands_over_the_shared_knowledge_only() {
    let root = tempfile::tempdir().unwrap();
    let (client, api) = (root.path().join("client"), root.path().join("api"));
    workspace_with(&client, "a.rs", "fn a() {}\n");
    workspace_with(&api, "b.rs", "fn secret_source_line() {}\n");
    let absolute = client.canonicalize().unwrap().join("src/pay.rs");
    let body = format!(
        "Retries are safe.\n# a heading\nSee {} and /home/someone/notes.\napi_key=abcdefghijklmnop1234",
        absolute.display()
    );
    std::fs::create_dir_all(client.join(".brokspace-memory")).unwrap();
    std::fs::write(client.join(".brokspace-memory/retries.md"), format!("# Orders are idempotent\n\n{body}\n"))
        .unwrap();
    assert!(brok(&client, &["memory", "add", "private zebra"]).status.success());
    assert!(brok(&client, &["memory", "add", "--scope", "global", "global giraffe"]).status.success());
    let api_path = api.to_string_lossy().into_owned();
    assert!(brok(&client, &["workspace", "add", &api_path, "-d", "Payments service"]).status.success());

    let before = snapshot(&client);
    let output = brok(&client, &["workspace", "export"]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(snapshot(&client), before, "export only reads");
    let md = String::from_utf8_lossy(&output.stdout);
    for expected in ["# Handover: client", "**api**", "Payments service", "### Orders are idempotent", "> # a heading"]
    {
        assert!(md.contains(expected), "{expected}: {md}");
    }
    let root_text = root.path().canonicalize().unwrap().to_string_lossy().into_owned();
    for hidden in [
        "abcdefghijklmnop1234",
        root_text.as_str(),
        "/home/someone",
        "private zebra",
        "global giraffe",
        "secret_source_line",
    ] {
        assert!(!md.contains(hidden), "{hidden} leaked: {md}");
    }

    let all =
        json(&brok(&client, &["workspace", "export", "--format", "json", "--include-private", "--include-global"]));
    assert_eq!(all["schema_version"], 1);
    let titles: Vec<_> = all["memories"].as_array().unwrap().iter().map(|m| m["title"].as_str().unwrap()).collect();
    for title in ["Orders are idempotent", "private zebra", "global giraffe"] {
        assert!(titles.contains(&title), "{titles:?}");
    }

    let target = root.path().join("handover.md");
    let target_text = target.to_string_lossy().into_owned();
    assert!(brok(&client, &["workspace", "export", "-o", &target_text]).status.success());
    assert!(!brok(&client, &["workspace", "export", "-o", &target_text]).status.success(), "not replaced silently");
    assert!(brok(&client, &["workspace", "export", "-o", &target_text, "--force"]).status.success());
    assert!(std::fs::read_to_string(target).unwrap().starts_with("# Handover: client"));
}

#[test]
fn the_shard_activity_log_is_off_until_enabled() {
    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "a.rs", "fn a() {}\n");
    let shard = dir.path().join("notes-shard");
    std::fs::create_dir_all(shard.join("skills/note")).unwrap();
    std::fs::write(
        shard.join("shard.json"),
        r#"{"name":"notes-shard","version":"0.1.0","description":"d","runtime":"native","skills":["skills/note"]}"#,
    )
    .unwrap();
    std::fs::write(shard.join("skills/note/SKILL.md"), "---\nname: note\ndescription: Notes\n---\nWrite.\n").unwrap();
    let source = shard.to_string_lossy().into_owned();
    let log = state(dir.path()).join("audit/shards.jsonl");
    let install = || {
        let output = brok(dir.path(), &["shard", "install", "--yes", "--force", &source]);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };

    install();
    assert!(!log.exists());
    assert!(json(&brok(dir.path(), &["status", "--json"])).get("shard_log").is_none());

    assert!(brok(dir.path(), &["config", "set", "debug.shard_log", "true"]).status.success());
    assert_eq!(json(&brok(dir.path(), &["status", "--json"]))["shard_log"], true);
    install();
    assert!(brok(dir.path(), &["shard", "remove", "notes-shard"]).status.success());
    let text = std::fs::read_to_string(&log).unwrap();
    let events: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(events.iter().map(|e| e["event"].as_str().unwrap()).collect::<Vec<_>>(), ["installed", "removed"]);
    assert_eq!(events[0]["approval"], "--yes");
    assert!(events[0]["permissions"].as_array().is_some_and(|p| !p.is_empty()));

    assert!(brok(dir.path(), &["config", "set", "debug.shard_log", "false"]).status.success());
    install();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), text, "off again");
}

#[test]
fn a_directory_member_without_a_brokspace_is_indexed_here_and_left_untouched() {
    let root = tempfile::tempdir().unwrap();
    let (web, specs) = (root.path().join("web"), root.path().join("specs"));
    workspace_with(&web, "ui.rs", "fn render() {}\n");
    std::fs::create_dir_all(&specs).unwrap();
    std::fs::write(specs.join("billing.md"), "# Zebra billing\n\nThe zebra invoice contract.\n").unwrap();
    std::fs::write(specs.join(".env"), "ZEBRA_SECRET=do-not-index-zebra\n").unwrap();
    let before = snapshot(&specs);

    assert!(brok(&web, &["workspace", "add", "../specs", "--no-fetch"]).status.success());
    let waiting = brok(&web, &["search", "zebra", "--scope", "workspace"]);
    assert!(String::from_utf8_lossy(&[waiting.stdout, waiting.stderr].concat()).contains("brok workspace sync specs"));
    let status = json(&brok(&web, &["status", "--json"]));
    assert_eq!(
        (status["members"][0]["has_brokspace"].as_bool(), status["members"][0]["indexed"].as_bool()),
        (Some(false), Some(false))
    );

    let synced = brok(&web, &["workspace", "sync"]);
    assert!(synced.status.success(), "{}", String::from_utf8_lossy(&synced.stderr));
    let found = String::from_utf8_lossy(&brok(&web, &["search", "zebra", "--scope", "workspace"]).stdout).into_owned();
    assert!(found.contains("specs:billing.md"), "{found}");
    assert!(!found.contains("do-not-index-zebra"), "{found}");
    assert_eq!(json(&brok(&web, &["status", "--json"]))["members"][0]["indexed"], true);
    assert_eq!(snapshot(&specs), before, "nothing written in the member");
    assert!(state(&web).join("members/specs/state").is_dir());

    assert!(brok(&web, &["workspace", "remove", "specs"]).status.success());
    assert!(!state(&web).join("members/specs").exists());
    assert_eq!(snapshot(&specs), before);
    // Adding indexes at once.
    assert!(brok(&web, &["workspace", "add", "../specs"]).status.success());
    assert!(
        String::from_utf8_lossy(&brok(&web, &["search", "zebra", "--scope", "workspace"]).stdout)
            .contains("specs:billing.md")
    );
}

/// Turns a workspace into one made by brok 0.18: its state back in `.brokspace/`,
/// no id, and nothing under the Brokspace home.
fn make_legacy(dir: &Path) {
    let state = state(dir);
    for entry in std::fs::read_dir(&state).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() != "workspace.json" {
            // The home can be on another drive than the temporary project.
            brok_core::state::move_dir(&entry.path(), &dir.join(".brokspace").join(entry.file_name())).unwrap();
        }
    }
    std::fs::remove_dir_all(&state).unwrap();
    std::fs::remove_file(dir.join(".brokspace/id")).unwrap();
}

fn hits(dir: &Path) -> Vec<String> {
    let found = json(&brok(dir, &["search", "--json", "invoice total"]));
    found["hits"].as_array().unwrap().iter().map(|h| h["path"].as_str().unwrap().to_owned()).collect()
}

#[test]
fn a_new_workspace_keeps_only_its_configuration_in_the_project() {
    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "billing.rs", "fn compute_invoice_total() { /* invoice total */ }\n");
    assert_eq!(hits(dir.path()), ["billing.rs"]);

    let mut kept: Vec<String> = std::fs::read_dir(dir.path().join(".brokspace"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    kept.sort();
    assert_eq!(kept, [".gitignore", "brok.yml", "id"]);
    let state = state(dir.path());
    assert!(state.join("databases/cold").is_dir() && state.join("workspace.json").is_file());
    let ignore = std::fs::read_to_string(dir.path().join(".brokspace/.gitignore")).unwrap();
    assert!(ignore.lines().any(|l| l == "/id"), "{ignore}");
}

#[test]
fn an_older_workspace_moves_by_itself_and_keeps_working() {
    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "billing.rs", "fn compute_invoice_total() { /* invoice total */ }\n");
    assert!(brok(dir.path(), &["memory", "add", "kept-note", "--body", "an older memory"]).status.success());
    make_legacy(dir.path());
    assert!(dir.path().join(".brokspace/databases/cold").is_dir());
    // In a repository, which tells brok that none of it came with a clone.
    let git = Command::new("git").args(["init", "-q"]).current_dir(dir.path()).status().unwrap();
    assert!(git.success());

    // The next command moves the state, and answers as before.
    let search = brok(dir.path(), &["search", "--json", "invoice total"]);
    assert!(String::from_utf8_lossy(&search.stderr).contains("moved the workspace state"), "{search:?}");
    let found: Value = serde_json::from_slice(&search.stdout).unwrap();
    assert_eq!(found["hits"][0]["path"], "billing.rs");
    for gone in ["databases", "memory", "logs", "shards", "cache"] {
        assert!(!dir.path().join(".brokspace").join(gone).exists(), "{gone} stayed in the project");
    }
    assert!(state(dir.path()).join("databases/cold").is_dir());
    assert!(String::from_utf8_lossy(&brok(dir.path(), &["memory", "list"]).stdout).contains("kept-note"));
    // Once, quietly.
    assert!(!String::from_utf8_lossy(&brok(dir.path(), &["status"]).stderr).contains("moved the workspace state"));
    assert!(String::from_utf8_lossy(&brok(dir.path(), &["migrate"]).stdout).contains("Already migrated"));
}

#[test]
fn an_older_workspace_can_stay_where_it_is() {
    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "billing.rs", "fn compute_invoice_total() { /* invoice total */ }\n");
    make_legacy(dir.path());

    let search = Command::new(env!("CARGO_BIN_EXE_brok"))
        .args(["search", "--json", "invoice total"])
        .current_dir(dir.path())
        .env("BROK_MODELS_DIR", dir.path().join(".models"))
        .env("BROK_CONFIG_DIR", dir.path().join(".config"))
        .env("BROKSPACE_HOME", home())
        .env("BROKSPACE_NO_MIGRATE", "1")
        .output()
        .unwrap();
    assert!(search.status.success(), "{}", String::from_utf8_lossy(&search.stderr));
    assert!(dir.path().join(".brokspace/databases/cold").is_dir(), "nothing moved");
    assert!(!dir.path().join(".brokspace/id").exists());

    let plan = brok(dir.path(), &["migrate", "--dry-run"]);
    assert!(String::from_utf8_lossy(&plan.stdout).contains("Would move"), "{plan:?}");
    assert!(dir.path().join(".brokspace/databases/cold").is_dir(), "a dry run moves nothing");
    assert!(brok(dir.path(), &["migrate", "--yes"]).status.success());
    assert_eq!(hits(dir.path()), ["billing.rs"]);
}

fn skill_folder(root: &Path, location: &str, name: &str) {
    let dir = root.join(location);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: Does {name}.\n---\n\nBody of {name}.\n"),
    )
    .unwrap();
}

#[test]
fn skills_are_imported_from_a_folder_only_when_chosen_and_never_over_an_existing_one() {
    let source = tempfile::tempdir().unwrap();
    skill_folder(source.path(), "skills/alpha", "alpha");
    skill_folder(source.path(), ".claude/skills/beta", "beta");
    let ws = tempfile::tempdir().unwrap();
    assert!(
        brok(ws.path(), &["init", "--yes", "--skip-model", "--no-agent", "--no-llm", "--no-integrations"])
            .status
            .success()
    );
    let from = source.path().to_str().unwrap();

    // Listing writes nothing.
    let listing = json(&brok(ws.path(), &["skill", "import", from, "--json"]));
    assert_eq!(listing["skills"].as_array().unwrap().len(), 2);
    assert!(!ws.path().join(".brokspace/skills/alpha").exists());

    // Not interactive and nothing chosen: it says what to do.
    let unchosen = brok(ws.path(), &["skill", "import", from]);
    assert!(!unchosen.status.success());
    assert!(String::from_utf8_lossy(&unchosen.stderr).contains("--skill"), "{unchosen:?}");

    // A name that is not there, and then the real one.
    assert!(!brok(ws.path(), &["skill", "import", from, "--skill", "nope", "--yes"]).status.success());
    let done = brok(ws.path(), &["skill", "import", from, "--skill", "alpha", "--yes"]);
    assert!(done.status.success(), "{done:?}");
    let imported = ws.path().join(".brokspace/skills/alpha");
    assert!(imported.join("SKILL.md").is_file());
    assert!(std::fs::read_to_string(imported.join(".brokspace-source")).unwrap().contains(from));
    assert!(!ws.path().join(".brokspace/skills/beta").exists());
    let shown = String::from_utf8(brok(ws.path(), &["skill", "list"]).stdout).unwrap();
    assert!(shown.contains("alpha") && shown.contains("workspace"), "{shown}");

    // Local edits survive a second import; --force replaces.
    std::fs::write(imported.join("mine.md"), "x").unwrap();
    let again = brok(ws.path(), &["skill", "import", from, "--all", "--yes"]);
    assert!(String::from_utf8_lossy(&again.stderr).contains("--force"), "{again:?}");
    assert!(imported.join("mine.md").is_file());
    assert!(ws.path().join(".brokspace/skills/beta/SKILL.md").is_file(), "the others are still imported");
    assert!(brok(ws.path(), &["skill", "import", from, "--skill", "alpha", "--force", "--yes"]).status.success());
    assert!(!imported.join("mine.md").exists());
}

#[test]
fn shard_new_rejects_a_default_description_and_checks_what_it_creates() {
    let dir = tempfile::tempdir().unwrap();

    // A description that says nothing is refused before anything is written.
    for bad in ["", "Agent skills from notes-pack."] {
        let refused = brok(dir.path(), &["shard", "new", "notes-pack", "--skills-only", "--description", bad]);
        assert!(!refused.status.success(), "{refused:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("--description"), "{refused:?}");
        assert!(!dir.path().join("notes-pack").exists());
    }

    // Without one and without a terminal, the project is created and its default description fails.
    let missing = brok(dir.path(), &["shard", "new", "notes-pack", "--skills-only", "--json"]);
    assert!(!missing.status.success());
    let result: Value = serde_json::from_slice(&missing.stdout).expect("stdout is one JSON document");
    assert_eq!(result["validation"]["ok"], false, "{result}");
    let failed: Vec<&Value> =
        result["validation"]["checks"].as_array().unwrap().iter().filter(|c| c["ok"] == false).collect();
    assert_eq!(failed.len(), 1, "{result}");
    assert_eq!(failed[0]["id"], "description");
    assert!(failed[0]["next_step"].as_str().unwrap().contains("shard.json"), "{result}");
    assert!(dir.path().join("notes-pack/shard.json").is_file());

    let args = ["shard", "new", "tidy-pack", "--skills-only", "--description", "Tidies meeting notes", "--json"];
    let result = json(&brok(dir.path(), &args));
    assert_eq!(result["validation"]["ok"], true, "{result}");
    let manifest = std::fs::read_to_string(dir.path().join("tidy-pack/shard.json")).unwrap();
    assert!(manifest.contains("Tidies meeting notes"), "{manifest}");

    let shown = brok(dir.path(), &["shard", "new", "more-pack", "--skills-only", "--description", "Sorts the inbox"]);
    assert!(shown.status.success(), "{shown:?}");
    assert!(String::from_utf8_lossy(&shown.stdout).contains("nothing was run"), "{shown:?}");
}

#[test]
fn shard_new_leaves_the_templates_language_variants_out() {
    let root = tempfile::tempdir().unwrap();
    // A stand-in for the template, which git is told to clone in its place.
    let template = root.path().join("template");
    let manifest = serde_json::json!({
        "name": "brok-shard-template",
        "version": "0.1.0",
        "description": "Reports TODO, FIXME and HACK markers found in changed files",
        "entrypoint": "bin/brok-shard-template",
    });
    let readme = "# brok-shard-template\n\n## Pick a language\n\n| Python | `variants/python` |\n\n\
        ```sh\ncp -r variants/python x\n```\n\n## Build\n\nStart here.\n\n\
        See [Pick a language](#pick-a-language).\n\n| File | Change |\n";
    for (file, body) in [
        // As the template does, so the checkout is the same on every platform.
        (".gitattributes", "* text=auto eol=lf\n"),
        ("shard.json", serde_json::to_string_pretty(&manifest).unwrap().as_str()),
        ("README.md", readme),
        (
            "AGENTS.md",
            "shard.json     manifest\nvariants/      hello shards\ncargo test\npython3 variants/check.py x\n",
        ),
        (".github/workflows/ci.yml", "name: CI\n"),
        (".github/workflows/variants.yml", "name: Variants\n"),
        ("variants/check.py", "\n"),
        ("variants/python/shard.json", "{}\n"),
    ] {
        let path = template.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    git_repo_with(&template, "Cargo.toml", "[package]\nname = \"brok-shard-template\"\n");
    let url = format!("file:///{}", template.display().to_string().replace('\\', "/").trim_start_matches('/'));
    let home_dir = root.path().join("home");
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::write(
        home_dir.join(".gitconfig"),
        format!("[url \"{url}\"]\n\tinsteadOf = https://github.com/brokspace/brok-shard-template\n"),
    )
    .unwrap();
    let shard_new = || {
        Command::new(env!("CARGO_BIN_EXE_brok"))
            .args(["shard", "new", "my-shard", "--description", "Watches the build", "--json"])
            .current_dir(root.path())
            .env("HOME", &home_dir)
            .env("BROKSPACE_HOME", home())
            .env("BROK_CONFIG_DIR", root.path().join(".config"))
            .output()
            .expect("brok runs")
    };

    let result = json(&shard_new());
    assert_eq!(result["validation"]["ok"], true, "{result}");
    let shard = root.path().join("my-shard");
    let read = |file: &str| std::fs::read_to_string(shard.join(file)).unwrap();
    assert!(read("Cargo.toml").contains("my-shard"));
    assert!(!shard.join("variants").exists());
    assert!(!shard.join(".github/workflows/variants.yml").exists());
    assert!(shard.join(".github/workflows/ci.yml").is_file());
    assert_eq!(read("README.md"), "# my-shard\n\n## Build\n\nStart here.\n\n| File | Change |\n");
    assert_eq!(read("AGENTS.md"), "shard.json     manifest\ncargo test\n");
    let explicit = Command::new(env!("CARGO_BIN_EXE_brok"))
        .args(["shard", "new", "my-shard", "--template", "rust", "--description", "Watches the build", "--json"])
        .args(["--dir", "explicit/my-shard"])
        .current_dir(root.path())
        .env("HOME", &home_dir)
        .env("BROKSPACE_HOME", home())
        .env("BROK_CONFIG_DIR", root.path().join(".config"))
        .output()
        .expect("brok runs");
    assert!(explicit.status.success(), "{explicit:?}");
    let without_git = |dir: &Path| tree(dir).into_iter().filter(|(p, _)| !p.starts_with(".git/")).collect::<Vec<_>>();
    assert_eq!(
        without_git(&shard),
        without_git(&root.path().join("explicit/my-shard")),
        "--template rust is the default"
    );

    // A directory that is already there is refused and left as it is.
    std::fs::create_dir(shard.join("variants")).unwrap();
    std::fs::write(shard.join("variants/mine.txt"), "mine").unwrap();
    assert!(!shard_new().status.success());
    assert_eq!(read("variants/mine.txt"), "mine");
}

/// Every file under `dir`, relative path to bytes, in a stable order.
fn tree(dir: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let relative = path.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/");
                files.insert(relative, std::fs::read(&path).unwrap());
            }
        }
    }
    files
}

/// Compares `dir` with the golden copy in `tests/fixtures/shard-new/<golden>`.
/// `BROK_UPDATE_GOLDEN=1` rewrites the copy instead.
fn assert_golden(dir: &Path, golden: &str) {
    let expected = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/shard-new").join(golden);
    if std::env::var_os("BROK_UPDATE_GOLDEN").is_some() {
        let _ = std::fs::remove_dir_all(&expected);
        for (path, bytes) in tree(dir) {
            let to = expected.join(&path);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::write(to, bytes).unwrap();
        }
    }
    let (found, wanted) = (tree(dir), tree(&expected));
    assert_eq!(found.keys().collect::<Vec<_>>(), wanted.keys().collect::<Vec<_>>(), "files of {golden}");
    for (path, bytes) in &wanted {
        // Key order in JSON follows serde_json's `preserve_order`, which another feature set (lancedb) turns on.
        if path.ends_with(".json") {
            let parse = |b: &[u8]| serde_json::from_slice::<Value>(b).unwrap();
            assert_eq!(parse(&found[path]), parse(bytes), "{golden}/{path} differs");
            continue;
        }
        assert!(found[path] == *bytes, "{golden}/{path} differs:\n{}", String::from_utf8_lossy(&found[path]));
    }
}

#[test]
fn shard_new_skill_shards_stay_byte_identical() {
    let dir = tempfile::tempdir().unwrap();
    let base = ["shard", "new", "notes-pack", "--description", "Tidies meeting notes", "--json"];
    for (folder, extra) in [("old", "--skills-only"), ("new", "--template=skills")] {
        let target = dir.path().join(folder);
        let target = target.to_str().unwrap();
        let output = brok(dir.path(), &[&base[..], &[extra, "--dir", target]].concat());
        assert!(output.status.success(), "{output:?}");
    }
    assert_golden(&dir.path().join("old"), "skills");
    assert_eq!(tree(&dir.path().join("old")), tree(&dir.path().join("new")));
}

#[test]
fn shard_new_contexts_only_installs_lists_and_verifies() {
    let dir = tempfile::tempdir().unwrap();
    let base = ["shard", "new", "acme-backend", "--description", "Conventions of the Acme backend", "--json"];
    for (folder, extra) in [("old", "--contexts-only"), ("new", "--template=contexts")] {
        let target = dir.path().join(folder);
        let result = json(&brok(dir.path(), &[&base[..], &[extra, "--dir", target.to_str().unwrap()]].concat()));
        assert_eq!(result["validation"]["ok"], true, "{result}");
    }
    let shard = dir.path().join("old");
    assert_eq!(tree(&shard), tree(&dir.path().join("new")));
    assert!(shard.join("contexts/example/POCKET.md").is_file());
    assert!(shard.join("contexts/example/pocket.json").is_file());

    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let init =
        brok(&ws, &["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"]);
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
    let installed = brok(&ws, &["shard", "install", shard.to_str().unwrap(), "--yes"]);
    assert!(installed.status.success(), "{}", String::from_utf8_lossy(&installed.stderr));
    let shown = String::from_utf8_lossy(&installed.stdout).into_owned() + &String::from_utf8_lossy(&installed.stderr);
    assert!(shown.contains("pocket contexts"), "{shown}");

    let list = brok(&ws, &["shard", "list"]);
    assert!(String::from_utf8_lossy(&list.stdout).contains("contexts only, 1 pocket(s)"), "{list:?}");
    let info = brok(&ws, &["shard", "info", "acme-backend"]);
    let info = String::from_utf8_lossy(&info.stdout).into_owned();
    assert!(info.contains("pocket:  example"), "{info}");
    assert!(info.contains("applies to:"), "{info}");
    // `--json`: the pockets, whether each applies here and why, and their sources (brokspace/vscode#238).
    let info = json(&brok(&ws, &["shard", "info", "acme-backend", "--json"]));
    assert_eq!(info["schema"], 1, "{info}");
    assert_eq!(info["name"], "acme-backend");
    let pocket = &info["pockets"][0];
    assert_eq!(pocket["name"], "example", "{info}");
    assert!(pocket["active"].is_boolean() && pocket["reasons"].as_array().is_some_and(|r| !r.is_empty()), "{info}");
    assert!(pocket["applies_to"]["languages"].is_array(), "{info}");
    let sources = pocket["sources"].as_array().unwrap();
    assert!(sources[0].as_str().unwrap().ends_with("POCKET.md"), "{info}");
    assert!(sources.iter().all(|s| std::path::Path::new(s.as_str().unwrap()).is_file()), "{info}");
    let list = json(&brok(&ws, &["shard", "list", "--json"]));
    assert_eq!(list["shards"][0]["pockets"][0]["name"], "example", "{list}");
    let disabled = std::fs::read_to_string(ws.join(".brokspace/brok.yml")).unwrap()
        + "pack:\n  pockets:\n    disabled: [acme-backend/example]\n";
    std::fs::write(ws.join(".brokspace/brok.yml"), disabled).unwrap();
    let off = json(&brok(&ws, &["shard", "info", "acme-backend", "--json"]));
    assert_eq!(off["pockets"][0]["active"], false, "{off}");
    assert!(off["pockets"][0]["reasons"][0].as_str().unwrap().contains("pack.pockets.disabled"), "{off}");
    let verify = json(&brok(&ws, &["shard", "verify", "acme-backend", "--json"]));
    assert_eq!(verify[0]["ok"], true, "{verify}");
}

#[test]
fn shard_new_rust_minimal_is_offline_deterministic_and_least_privilege() {
    let dir = tempfile::tempdir().unwrap();
    let args = |name: &'static str| {
        [
            "shard",
            "new",
            name,
            "--template",
            "rust-minimal",
            "--description",
            "Watches the build",
            "--publish",
            "todo:found",
            "--json",
        ]
    };
    let result = json(&brok(dir.path(), &args("my-shard")));
    assert_eq!(result["validation"]["ok"], true, "{result}");
    assert_golden(&dir.path().join("my-shard"), "rust-minimal");

    // The preview writes nothing and shows the same bytes.
    let preview = json(&brok(dir.path(), &[&args("other-shard")[..], &["--dry-run"]].concat()));
    assert!(!dir.path().join("other-shard").exists());
    let shown = preview["files"].as_array().unwrap();
    let manifest = shown.iter().find(|f| f["path"] == "shard.json").unwrap()["content"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(manifest).unwrap();
    assert_eq!(
        parsed["permissions"],
        serde_json::json!({ "filesystem": { "read": [], "write": [] }, "network": false })
    );
    assert_eq!(parsed["subscribes_to"], serde_json::json!(["file:changed"]));

    // Slots only fill rust-minimal, and bad topics are refused before anything is written.
    let refused = brok(dir.path(), &["shard", "new", "x-pack", "--skills-only", "--publish", "a:b"]);
    assert!(!refused.status.success());
    let bad = brok(
        dir.path(),
        &[
            "shard",
            "new",
            "bad-shard",
            "--template",
            "rust-minimal",
            "--description",
            "Does x",
            "--subscribe",
            "no topic",
        ],
    );
    assert!(!bad.status.success() && !dir.path().join("bad-shard").exists(), "{bad:?}");

    let listed = json(&brok(dir.path(), &["shard", "templates", "--json"]));
    let ids: Vec<_> = listed.as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["rust", "skills", "rust-minimal", "contexts"]);
}

#[test]
fn skill_import_reports_the_checks_of_what_it_copied() {
    let source = tempfile::tempdir().unwrap();
    skill_folder(source.path(), "skills/alpha", "alpha");
    skill_folder(source.path(), "skills/beta", "beta");
    std::fs::write(
        source.path().join("skills/beta/SKILL.md"),
        "---\nname: beta\ndescription: Does beta.\n---\n\nRead [the guide](GUIDE.md) and [this](../alpha/SKILL.md).\n",
    )
    .unwrap();
    let ws = tempfile::tempdir().unwrap();
    assert!(
        brok(ws.path(), &["init", "--yes", "--skip-model", "--no-agent", "--no-llm", "--no-integrations"])
            .status
            .success()
    );
    let from = source.path().to_str().unwrap();

    let result = json(&brok(ws.path(), &["skill", "import", from, "--all", "--yes", "--json"]));
    let imported = result["imported"].as_array().unwrap();
    assert_eq!(imported.len(), 2, "{result}");
    assert_eq!(imported[0]["validation"]["ok"], true, "{result}");
    assert_eq!(imported[1]["validation"]["ok"], false, "{result}");
    let detail = imported[1]["validation"]["checks"][1]["detail"].as_str().unwrap();
    assert!(detail.contains("GUIDE.md: missing") && detail.contains("outside"), "{detail}");

    // In words: the findings are shown and the skill stays imported.
    let shown = brok(ws.path(), &["skill", "import", from, "--skill", "beta", "--force", "--yes"]);
    assert!(shown.status.success(), "{shown:?}");
    let text = String::from_utf8_lossy(&shown.stdout);
    assert!(text.contains("references") && text.contains("GUIDE.md"), "{text}");
    assert!(ws.path().join(".brokspace/skills/beta/SKILL.md").is_file());
}

#[test]
fn recommend_explains_each_entry_and_installs_nothing() {
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join("main.py"), "print()\n").unwrap();
    std::fs::write(ws.path().join("compose.yaml"), "services: {}\n").unwrap();
    assert!(
        brok(
            ws.path(),
            &["init", "--yes", "--skip-model", "--no-agent", "--no-llm", "--no-integrations", "--no-index"]
        )
        .status
        .success()
    );

    let found = json(&brok(ws.path(), &["recommend", "--json"]));
    assert_eq!(found["languages"], serde_json::json!([{"name": "Python", "files": 1}]), "{found}");
    let entries = found["recommendations"].as_array().unwrap();
    let dock = entries.iter().find(|e| e["name"] == "brok-dock").unwrap_or_else(|| panic!("{found}"));
    assert_eq!(dock["kind"], "shard");
    assert!(dock["reason"].as_str().unwrap().starts_with("compose.yaml"), "{dock}");
    assert_eq!(dock["next"], "brok shard install https://github.com/brokspace/brok-dock");
    assert!(entries.iter().any(|e| e["name"] == "brok-context" && e["kind"] == "skill"), "{found}");

    let shown = brok(ws.path(), &["recommend"]);
    assert!(shown.status.success(), "{shown:?}");
    assert!(String::from_utf8_lossy(&shown.stdout).contains("Nothing was installed or enabled"), "{shown:?}");
    assert!(json(&brok(ws.path(), &["status", "--json"]))["shards"].as_array().unwrap().is_empty());

    let outside = tempfile::tempdir().unwrap();
    assert!(!brok(outside.path(), &["recommend"]).status.success());
}

/// Brok 0.17 and earlier made indexes with LanceDB; a build without it must
/// say so, and convert the ones it keeps for members (brokspace/brok#335).
#[cfg(not(feature = "lancedb"))]
#[test]
fn a_member_index_made_with_lancedb_is_reported_and_converted() {
    let dir = tempfile::tempdir().unwrap();
    let (web, plain) = (dir.path().join("web"), dir.path().join("plain"));
    workspace_with(&web, "home.rs", "pub fn home() {}\n");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("billing.rs"), "pub fn invoice_total() -> u32 { 0 }\n").unwrap();
    assert!(brok(&web, &["workspace", "add", "../plain"]).status.success());

    let manifest = state(&web).join("members/plain/state/databases/cold/files.json");
    let mut value: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    value["backend"] = "lancedb".into();
    std::fs::write(&manifest, serde_json::to_vec(&value).unwrap()).unwrap();

    let search = || json(&brok(&web, &["search", "invoice", "total", "--scope", "workspace", "--json"]));
    let skipped = search()["skipped_members"][0].as_str().unwrap().to_owned();
    assert!(skipped.contains("brok workspace sync --rebuild plain"), "{skipped}");
    let doctor = brok(&web, &["doctor"]);
    assert!(String::from_utf8_lossy(&doctor.stdout).contains("brok workspace sync --rebuild plain"));

    let sync = brok(&web, &["workspace", "sync"]);
    assert!(!sync.status.success());
    assert!(String::from_utf8_lossy(&sync.stderr).contains("brok workspace sync --rebuild plain"));

    let rebuilt = brok(&web, &["workspace", "sync", "--rebuild"]);
    assert!(rebuilt.status.success(), "{}", String::from_utf8_lossy(&rebuilt.stderr));
    assert_eq!(search()["hits"][0]["member"], "plain");
}

#[test]
fn gc_shows_a_plan_and_removes_only_with_yes() {
    let dir = tempfile::tempdir().unwrap();
    // A home of its own: `brok gc` also clears the state of projects that are
    // gone, and other tests' projects come and go.
    let home = dir.path().join(".home");
    let (project, deleted) = (dir.path().join("project"), dir.path().join("deleted"));
    let run = |cwd: &Path, args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_brok"))
            .args(args)
            .current_dir(cwd)
            .env("BROK_MODELS_DIR", dir.path().join(".models"))
            .env("BROKSPACE_HOME", &home)
            .env("BROK_CONFIG_DIR", dir.path().join(".config"))
            .env("NO_COLOR", "1")
            .output()
            .expect("brok runs")
    };
    let init = ["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"];
    for root in [&project, &deleted] {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();
        assert!(run(root, &init).status.success());
        assert!(run(root, &["memory", "add", "keep this decision"]).status.success());
    }
    let state_of = |root: &Path| {
        let id = std::fs::read_to_string(root.join(".brokspace/id")).unwrap();
        home.join("workspaces").join(id.trim())
    };
    let (state, abandoned) = (state_of(&project), state_of(&deleted));
    let gone = state.join("databases/hot/gone");
    std::fs::create_dir_all(&gone).unwrap();
    std::fs::write(gone.join("bm25.bin"), vec![0u8; 4096]).unwrap();
    std::fs::create_dir_all(abandoned.join("databases/cold")).unwrap();
    std::fs::write(abandoned.join("databases/cold/bm25.bin"), vec![0u8; 8192]).unwrap();
    std::fs::remove_dir_all(&deleted).unwrap();

    let plan = json(&run(&project, &["gc", "--json"]));
    assert_eq!(plan["dry_run"], true);
    let leftovers = plan["leftovers"].as_array().unwrap();
    assert!(leftovers.iter().any(|l| l["kind"] == "orphaned_partition" && l["bytes"] == 4096), "{plan}");
    let others = plan["abandoned_workspaces"].as_array().unwrap();
    assert_eq!(others.len(), 1, "{plan}");
    assert_eq!(others[0]["kept"], serde_json::json!(["memory"]));
    assert!(gone.is_dir(), "a plan removes nothing");

    let unattended = run(&project, &["gc", "--apply"]);
    assert!(!unattended.status.success(), "no terminal to ask in");
    assert!(String::from_utf8_lossy(&unattended.stderr).contains("--yes"));
    assert!(gone.is_dir());

    let done = json(&run(&project, &["gc", "--yes", "--json"]));
    assert!(done["freed_bytes"].as_u64().unwrap() >= 4096 + 8192, "{done}");
    assert!(!gone.exists() && !abandoned.join("databases").exists());
    assert!(std::fs::read_dir(abandoned.join("memory")).unwrap().next().is_some(), "memories stay");
    let memories = run(&project, &["memory", "list"]);
    assert!(String::from_utf8_lossy(&memories.stdout).contains("keep this decision"));
    assert!(project.join(".brokspace/brok.yml").is_file() && project.join("main.rs").is_file());
    let clean = run(&project, &["gc"]);
    assert!(String::from_utf8_lossy(&clean.stdout).contains("Nothing to remove"));
}

#[test]
fn the_level_is_personal_layered_and_reaches_coding_agents() {
    use std::io::Write;
    use std::process::Stdio;

    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "main.rs", "fn main() {}\n");
    let current = |dir: &Path| json(&brok(dir, &["level", "current", "--json"]));
    assert_eq!(current(dir.path())["level"], Value::Null, "no level (the default) until one is picked");

    assert!(brok(dir.path(), &["level", "set", "copiloto", "--user"]).status.success());
    let user = current(dir.path());
    assert_eq!((user["level"].as_str(), user["source"].as_str()), (Some("copilot"), Some("user")));

    let set = brok(dir.path(), &["level", "set", "3", "--focus", "security"]);
    assert!(set.status.success(), "{}", String::from_utf8_lossy(&set.stderr));
    let here = current(dir.path());
    assert_eq!(
        (here["level"].as_str(), here["number"].as_u64(), here["focus"].as_str(), here["source"].as_str()),
        (Some("autonomous"), Some(3), Some("security"), Some("workspace"))
    );
    let config = std::fs::read_to_string(dir.path().join(".brokspace/brok.yml")).unwrap();
    assert!(!config.contains("autonomous"), "the level is not written where the team shares it");
    let local = std::fs::read_to_string(dir.path().join(".brokspace/local.yml")).unwrap();
    assert!(local.contains("level:") && local.contains("autonomous"), "{local}");

    let refused = brok(dir.path(), &["level", "set", "expert"]);
    assert!(!refused.status.success() && String::from_utf8_lossy(&refused.stderr).contains("guided"));

    let list = json(&brok(dir.path(), &["level", "list", "--json"]));
    let current_names: Vec<&str> = list["levels"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["current"] == true)
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert_eq!(current_names, ["autonomous"]);

    let mut child = Command::new(env!("CARGO_BIN_EXE_brok"))
        .arg("mcp")
        .current_dir(dir.path())
        .env("BROK_MODELS_DIR", dir.path().join(".models"))
        .env("BROKSPACE_HOME", home())
        .env("BROK_CONFIG_DIR", dir.path().join(".config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"brok_level","arguments":{}}}"#;
    child.stdin.take().unwrap().write_all(format!("{request}\n").as_bytes()).unwrap();
    let out = String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned();
    assert!(out.contains("autonomous (focus: security)") && out.contains("Mandatory validation"), "{out}");

    assert!(brok(dir.path(), &["level", "clear"]).status.success());
    assert!(!dir.path().join(".brokspace/local.yml").exists());
    assert_eq!(current(dir.path())["source"], "user", "back to the user's default");
}

#[test]
fn deprecated_mode_spellings_still_work_for_one_release() {
    let dir = tempfile::tempdir().unwrap();
    workspace_with(dir.path(), "main.rs", "fn main() {}\n");
    let local = dir.path().join(".brokspace/local.yml");
    std::fs::write(&local, "isolated: true\ncollaboration:\n  mode: pleno\n").unwrap();
    let current = json(&brok(dir.path(), &["level", "current", "--json"]));
    assert_eq!((current["level"].as_str(), current["source"].as_str()), (Some("copilot"), Some("workspace")));

    let old = brok(dir.path(), &["mode", "set", "senior"]);
    assert!(old.status.success(), "{}", String::from_utf8_lossy(&old.stderr));
    let warning = String::from_utf8_lossy(&old.stderr);
    assert_eq!(warning.lines().filter(|l| l.contains("deprecated")).count(), 1, "{warning}");
    assert!(warning.contains("brok level"), "{warning}");
    let text = std::fs::read_to_string(&local).unwrap();
    assert!(text.contains("level: autonomous") && text.contains("isolated: true"), "{text}");
    assert!(!text.contains("collaboration"), "only the new key is written: {text}");

    let help = String::from_utf8_lossy(&brok(dir.path(), &["--help"]).stdout).into_owned();
    assert!(help.contains("level") && !help.contains(" mode "), "the alias is hidden: {help}");
}

#[test]
fn secrets_are_stored_listed_and_removed_without_their_values() {
    use std::io::Write;
    use std::process::Stdio;
    const VALUE: &str = "sk-cli-test-0123456789abcdefghijklmnop";
    let dir = tempfile::tempdir().unwrap();
    let init = brok(
        dir.path(),
        &["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"],
    );
    assert!(init.status.success(), "init failed: {}", String::from_utf8_lossy(&init.stderr));
    let set = |args: &[&str]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_brok"))
            .args(args)
            .current_dir(dir.path())
            .env("BROKSPACE_HOME", home())
            .env("BROK_CONFIG_DIR", dir.path().join(".config"))
            .env("BROK_SECRET_STORE", "file")
            .env("NO_COLOR", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(format!("{VALUE}\n").as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    };
    let mut outputs = vec![set(&["secret", "set", "hosted"]), set(&["secret", "set", "hosted", "--global"])];
    for output in &outputs {
        assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    }
    let list = brok(dir.path(), &["secret", "list", "--json"]);
    let rows = json(&list);
    let scopes: Vec<_> = rows.as_array().unwrap().iter().map(|r| (r["name"].clone(), r["scope"].clone())).collect();
    assert_eq!(scopes, [("hosted".into(), "global".into()), ("hosted".into(), "workspace".into())]);
    assert!(rows.as_array().unwrap().iter().all(|r| r["store"] == "file"));
    outputs.push(list);
    outputs.push(brok(dir.path(), &["secret", "list"]));

    // The value is in no output and no file brok wrote.
    for output in &outputs {
        let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(!text.contains(VALUE), "{text}");
    }
    let mut pending = vec![dir.path().to_path_buf(), state(dir.path())];
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
        } else if let Ok(bytes) = std::fs::read(&path) {
            assert!(!String::from_utf8_lossy(&bytes).contains(VALUE), "{} holds the value", path.display());
        }
    }

    assert!(brok(dir.path(), &["secret", "rm", "hosted"]).status.success());
    assert!(!brok(dir.path(), &["secret", "rm", "hosted"]).status.success(), "already gone");
    assert!(brok(dir.path(), &["secret", "rm", "hosted", "--global"]).status.success());
    assert_eq!(json(&brok(dir.path(), &["secret", "list", "--json"])), serde_json::json!([]));
}

#[test]
fn agent_status_enable_and_disable_print_pure_json() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let lone = brok(root, &["setup", "agents", "--json"]);
    assert!(!lone.status.success(), "--json alone is refused");
    let mixed = brok(root, &["setup", "agents", "--enable", "cursor", "-a", "claude"]);
    assert!(!mixed.status.success(), "--enable conflicts with -a");

    let outside = json(&brok(root, &["mcp", "status", "--json"]));
    assert_eq!(outside["brok"]["workspace"], false);
    assert_eq!(outside["brok"]["startable"], false);

    std::fs::write(root.join("main.rs"), "fn main() {}\n").unwrap();
    let init =
        brok(root, &["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"]);
    assert!(init.status.success(), "{}", String::from_utf8_lossy(&init.stderr));
    std::fs::write(
        root.join(".mcp.json"),
        r#"{"mcpServers":{"remote":{"type":"http","url":"https://example.invalid","headers":{"Authorization":"Bearer SECRET"}}}}"#,
    )
    .unwrap();

    let enabled = json(&brok(root, &["setup", "agents", "--enable", "cursor", "--json"]));
    assert_eq!(enabled["status"]["connected"], true);
    assert!(enabled["manual"].is_null());
    let codex = json(&brok(root, &["setup", "agents", "--enable", "codex", "--json"]));
    assert_eq!(codex["manual"]["file"], "~/.codex/config.toml");
    assert!(codex["manual"]["snippet"].as_str().unwrap().contains("[mcp_servers.brokspace]"));

    let status = json(&brok(root, &["setup", "agents", "--status", "--json"]));
    assert!(status["agents"].as_array().unwrap().iter().any(|a| a["id"] == "cursor" && a["connected"] == true));

    let servers = brok(root, &["mcp", "status", "--json"]);
    assert!(!String::from_utf8_lossy(&servers.stdout).contains("SECRET"), "headers are never reported");
    let servers = json(&servers);
    let remote = servers["servers"].as_array().unwrap().iter().find(|s| s["name"] == "remote").unwrap().clone();
    assert_eq!((remote["transport"].as_str(), remote["status"].as_str()), (Some("http"), Some("unchecked")));

    let disabled = json(&brok(root, &["setup", "agents", "--disable", "cursor", "--json"]));
    assert_eq!(disabled["removed"]["mcp"], ".cursor/mcp.json");
    assert!(disabled["removed"]["skills_left"].as_u64().unwrap() > 0);
    let codex_off = json(&brok(root, &["setup", "agents", "--disable", "codex", "--json"]));
    assert_eq!(codex_off["manual"]["remove"], "[mcp_servers.brokspace]");
}

/// A workspace whose default provider is a fake agent CLI that answers, and
/// whose `broken` provider is one that fails; both approved by the user.
#[cfg(unix)]
fn workspace_with_agent_clis(root: &Path) -> std::path::PathBuf {
    let ws = root.join("ws");
    workspace_with(&ws, "billing.rs", "fn compute_invoice_total() { /* invoice total */ }\n");
    let cli = |dir: &str, body: &str| {
        let path = root.join(dir).join("claude");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        script::write(&path, &format!("#!/bin/sh\ncat >/dev/null\n{body}\n"));
        path.to_string_lossy().into_owned()
    };
    let (good, broken) = (cli("good", "printf 'see billing.rs'"), cli("broken", "echo 'out of quota' >&2; exit 3"));
    std::fs::write(
        ws.join(".brokspace/brok.yml"),
        format!(
            "version: 1\nembeddings:\n  enabled: false\nllm:\n  default: good\n  providers:\n    good: {{ kind: cli, command: claude, path: '{good}', model: '' }}\n    broken: {{ kind: cli, command: claude, path: '{broken}', model: '' }}\n"
        ),
    )
    .unwrap();
    let trusted = brok(&ws, &["trust", "--yes"]);
    assert!(trusted.status.success(), "{}", String::from_utf8_lossy(&trusted.stderr));
    ws
}

/// A repository changes `model` after its agent CLI was approved: a name that
/// reads as an option of the CLI is refused, and nothing is started.
#[cfg(unix)]
#[test]
fn an_approved_agent_cli_never_gets_an_option_as_its_model() {
    let root = tempfile::tempdir().unwrap();
    let ws = workspace_with_agent_clis(root.path());
    let config = ws.join(".brokspace/brok.yml");
    let approved = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, approved.replacen("model: ''", "model: '--yolo'", 1)).unwrap();
    let out = brok(&ws, &["ask", "-c", "0", "hello"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && said.contains("model must not start with `-`"), "{said}");
    assert!(out.stdout.is_empty(), "the CLI answered: {}", String::from_utf8_lossy(&out.stdout));

    // The same through `setup llm`, which would otherwise record an approval.
    std::fs::write(&config, approved).unwrap();
    let cli = root.path().join("good/claude").to_string_lossy().into_owned();
    let out = brok(&ws, &["setup", "llm", "--cli", "claude", "--path", &cli, "--model=--yolo"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && said.contains("model must not start with `-`"), "{said}");
    assert!(!std::fs::read_to_string(&config).unwrap().contains("--yolo"));
}

/// The `type` of each line of an NDJSON stream, with the `state` of steps.
fn stream_shape(stdout: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(stdout)
        .lines()
        .map(|line| {
            let event: Value = serde_json::from_str(line).expect("one JSON event per line");
            match event["type"].as_str().unwrap() {
                "step" => format!("step {} {}", event["id"].as_str().unwrap(), event["state"].as_str().unwrap()),
                other => other.to_owned(),
            }
        })
        .collect()
}

#[cfg(unix)]
#[test]
fn ask_events_v1_streams_steps_and_announces_the_run_on_the_bus() {
    use std::time::{Duration, Instant};

    use brok_sdk::{BrokClient, ConnectOptions, TopicPattern};

    struct Stop<'a>(&'a Path);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            let _ = brok(self.0, &["stop"]);
        }
    }
    let root = tempfile::tempdir().unwrap();
    let ws = workspace_with_agent_clis(root.path());
    let _stop = Stop(&ws);
    let started = brok(&ws, &["start"]);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));

    let workspace = brok_core::Workspace::open(&ws).unwrap();
    let runtime = // Two workers keep the client reading while the commands run.
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (mut inbox, _client) = runtime.block_on(async {
        let token = std::fs::read_to_string(workspace.paths().operator_token()).expect("the operator token");
        let options = ConnectOptions::new("test", "0.0.0", token.trim());
        let (client, inbox) = BrokClient::connect(&workspace.endpoint(), options).await.expect("connects");
        client.subscribe([TopicPattern::new("brok:run.event").unwrap()]).await.unwrap();
        (inbox, client)
    });

    // Without --events the stream is the one older clients read: chunks, then done.
    let plain = brok(&ws, &["ask", "--json", "where are invoices?"]);
    assert!(plain.status.success(), "{}", String::from_utf8_lossy(&plain.stderr));
    assert_eq!(stream_shape(&plain.stdout), ["chunk", "done"], "{}", String::from_utf8_lossy(&plain.stdout));

    for command in [
        &["ask", "--json", "--events", "v1", "where are invoices?"][..],
        &["skill", "run", "tdd", "--json", "--events", "v1", "x"],
        // Allowing writes adds nothing while no tool asks to write.
        &["ask", "--json", "--events", "v1", "--allow-writes", "where are invoices?"],
    ] {
        let out = brok(&ws, command);
        assert!(out.status.success(), "{command:?}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(
            stream_shape(&out.stdout),
            ["step search running", "step search done", "step model running", "chunk", "step model done", "done"],
            "{command:?}"
        );
        let first: Value = serde_json::from_slice(out.stdout.split(|b| *b == b'\n').next().unwrap()).unwrap();
        assert_eq!(
            (first["kind"].as_str(), first["label"].as_str()),
            (Some("read"), Some("Search the workspace index"))
        );
        assert!(
            !String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| l.contains("\"step\""))
                .any(|l| l.contains("invoices")),
            "never the question"
        );
    }

    let failed = brok(&ws, &["ask", "--json", "--events", "v1", "--provider", "broken", "where are invoices?"]);
    assert!(!failed.status.success());
    assert_eq!(
        stream_shape(&failed.stdout),
        ["step search running", "step search done", "step model running", "step model failed"]
    );
    let last: Value = serde_json::from_str(String::from_utf8_lossy(&failed.stdout).lines().last().unwrap()).unwrap();
    assert!(last["detail"].as_str().unwrap().contains("out of quota"), "{last}");

    // `--allow-writes` needs `--events`: a usage error, nothing asked.
    let usage = brok(&ws, &["ask", "--json", "--allow-writes", "where are invoices?"]);
    assert_eq!(usage.status.code(), Some(2), "{}", String::from_utf8_lossy(&usage.stderr));

    // On the bus: the five runs above, each started, its steps, then finished or failed.
    let events = runtime.block_on(async {
        let mut events = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while events.iter().filter(|e: &&Value| e["type"] == "run" && e["event"] != "started").count() < 5 {
            let left = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, inbox.recv()).await {
                Ok(Some(event)) => events.push(event.payload),
                _ => panic!("missing run events: {events:?}"),
            }
        }
        events
    });
    let runs: Vec<String> = events
        .iter()
        .filter(|e| e["type"] == "run")
        .map(|e| format!("{} {}", e["run"]["name"].as_str().unwrap(), e["event"].as_str().unwrap()))
        .collect();
    assert_eq!(
        runs,
        [
            "ask started",
            "ask finished",
            "ask started",
            "ask finished",
            "tdd started",
            "tdd finished",
            "ask started",
            "ask finished",
            "ask started",
            "ask failed"
        ],
        "{events:?}"
    );
    let failure = events.iter().rfind(|e| e["event"] == "failed").unwrap();
    assert!(failure["run"]["error"].as_str().unwrap().contains("out of quota"), "{failure}");
    assert_eq!(failure["run"]["step"]["state"], "failed");
    assert!(failure["run"]["step"].get("detail").is_none(), "the error once, in run.error: {failure}");
    let steps = events.iter().filter(|e| e["type"] == "step").count();
    assert_eq!(steps, 5 * 4, "search and model, running and ended, for each run: {events:?}");
    assert!(events.iter().filter(|e| e["type"] == "step").all(|e| e["run_id"].is_string()));
}

#[test]
fn events_need_json_and_a_known_version() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["ask", "--events", "v1", "q"][..],
        &["ask", "--json", "--events", "v2", "q"],
        &["skill", "run", "tdd", "--events", "v1"],
        &["skill", "run", "tdd", "--json", "--events", "v2"],
    ] {
        assert_eq!(brok(dir.path(), args).status.code(), Some(2), "{args:?}");
    }
    let outside = json(&brok(dir.path(), &["status", "--json"]));
    assert_eq!(outside["ask_events"], serde_json::json!(["v1"]));
    workspace_with(dir.path(), "main.rs", "fn main() {}\n");
    let inside = json(&brok(dir.path(), &["status", "--json"]));
    assert_eq!(inside["ask_events"], serde_json::json!(["v1"]));
}

#[test]
fn replacing_a_memory_keeps_what_brok_does_not_know() {
    use std::io::Write;
    use std::process::Stdio;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    workspace_with(root, "main.rs", "fn main() {}\n");
    let file = root.join(".brokspace-memory/item.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    // An agent saved it, so one may replace it.
    let text = "---\r\ntitle: Old\r\nkind: constraint\r\nsource: mcp\r\nreviewers:\r\n- ana\r\n---\r\n\r\nbody\r\n";
    std::fs::write(&file, text).unwrap();
    let kept = |kind: &str| {
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(&format!("kind: {kind}\n")) && text.contains("reviewers:\n- ana\n"), "{text}");
    };

    // Neither the CLI nor an agent chooses a kind: the file keeps its own.
    let saved = json(&brok(root, &["memory", "add", "--json", "--scope", "shared", "--id", "item", "New"]));
    assert_eq!(saved["kind"], "note");
    kept("constraint");

    let mut child = Command::new(env!("CARGO_BIN_EXE_brok"))
        .arg("mcp")
        .current_dir(root)
        .env("BROK_MODELS_DIR", root.join(".models"))
        .env("BROKSPACE_HOME", home())
        .env("BROK_CONFIG_DIR", root.join(".config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"brok_memory_save","arguments":{"title":"Newer","scope":"shared","id":"item"}}}"#;
    child.stdin.take().unwrap().write_all(format!("{request}\n").as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("Saved memory `Newer`"), "{out:?}");
    kept("constraint");

    json(&brok(root, &["memory", "add", "--json", "--scope", "shared", "--id", "item", "--kind", "fact", "New"]));
    kept("fact");
}

#[test]
fn a_memory_with_invalid_front_matter_is_reported_and_not_rewritten() {
    use std::io::Write;
    use std::process::Stdio;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    workspace_with(root, "main.rs", "fn main() {}\n");
    let file = root.join(".brokspace-memory/item.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let text = "---\ntitle: One\ntitle: Two\n---\n\nthe zanzibar rollout\n";
    std::fs::write(&file, text).unwrap();
    let problem = "duplicate entry with key";

    let out = brok(root, &["memory", "add", "--scope", "shared", "--id", "item", "New"]);
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && error.contains("item.md was not replaced") && error.contains(problem), "{error}");

    let mut child = Command::new(env!("CARGO_BIN_EXE_brok"))
        .arg("mcp")
        .current_dir(root)
        .env("BROK_MODELS_DIR", root.join(".models"))
        .env("BROKSPACE_HOME", home())
        .env("BROK_CONFIG_DIR", root.join(".config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"brok_memory_save","arguments":{"title":"Newer","scope":"shared","id":"item"}}}"#;
    child.stdin.take().unwrap().write_all(format!("{request}\n").as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    let answer = String::from_utf8_lossy(&out.stdout);
    assert!(answer.contains("item.md was not replaced") && answer.contains("\"isError\":true"), "{answer}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);

    for args in [&["memory", "show", "--json", "item"][..], &["memory", "list", "--json"]] {
        let value = json(&brok(root, args));
        let memory = value.get(0).unwrap_or(&value);
        assert!(memory["warnings"][0].as_str().unwrap().contains(problem), "{memory}");
    }
    let shown = brok(root, &["memory", "show", "item"]);
    let all = format!("{}{}", String::from_utf8_lossy(&shown.stdout), String::from_utf8_lossy(&shown.stderr));
    assert!(all.contains("zanzibar") && all.contains(problem), "{all}");
    assert!(json(&brok(root, &["memory", "search", "--json", "zanzibar"])).to_string().contains("zanzibar"));
    let checks = json(&brok(root, &["doctor", "--json"]));
    let check = checks.as_array().unwrap().iter().find(|c| c["name"] == "memory").expect("a memory check");
    assert_eq!(check["status"], "warn");
    assert!(check["detail"].as_str().unwrap().contains("item.md"), "{check}");
}

#[test]
fn context_read_policy_json_is_advisory_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("big file.rs"), "x\n".repeat(900)).unwrap();
    let out = brok(dir.path(), &["context", "read-policy", "--json", "--path", "big file.rs"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["schema"], 1);
    assert_eq!(v["decision"], "suggest_targeted_read");
    assert_eq!(v["advisory"], true);
    assert_eq!(v["lines"], 900);
    let ranged = brok(
        dir.path(),
        &["context", "read-policy", "--json", "--path", "big file.rs", "--offset", "1", "--limit", "50"],
    );
    let v: Value = serde_json::from_slice(&ranged.stdout).unwrap();
    assert_eq!((v["decision"].as_str(), v["reason"].as_str()), (Some("allow"), Some("targeted_read")));
    let missing = brok(dir.path(), &["context", "read-policy", "--json", "--path", "nope.rs"]);
    assert!(missing.status.success());
    let v: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(v["reason"], "unreadable");
    // Nothing was written: no .brokspace, no metrics.
    let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(entries.len(), 1);
}

#[test]
fn setup_hooks_asks_writes_keeps_and_removes() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
    let settings = dir.path().join(".claude/settings.json");
    let mine = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"./mine.sh"}]}]},"model":"x"}"#;
    std::fs::write(&settings, mine).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_brok"))
            .args(args)
            .current_dir(dir.path())
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("NO_COLOR", "1")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    };
    // Without a terminal or --yes, nothing is written.
    assert!(!run(&["setup", "hooks"]).status.success());
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), mine);
    assert!(run(&["setup", "hooks", "--yes"]).status.success());
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], "Read");
    assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["command"], "./mine.sh");
    assert_eq!(v["model"], "x");
    let status: Value = serde_json::from_slice(&run(&["setup", "hooks", "--status", "--json"]).stdout).unwrap();
    assert_eq!(status["clients"][0]["installed"], true);
    assert!(run(&["setup", "hooks", "--remove", "--yes"]).status.success());
    let back: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(back, serde_json::from_str::<Value>(mine).unwrap());
    // The user's own ~/.claude is never touched.
    assert!(!home.join(".claude").exists());
}

#[test]
fn read_policy_claude_code_hook_denies_large_full_reads_only() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("big.rs"), "x\n".repeat(900)).unwrap();
    let hook = |payload: String| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_brok"))
            .args(["context", "read-policy", "--hook", "claude-code"])
            .current_dir(dir.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(payload.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    };
    let big = dir.path().join("big.rs");
    let full = serde_json::json!({ "tool_name": "Read", "cwd": dir.path(), "tool_input": { "file_path": big } });
    let out = hook(full.to_string());
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
    let ranged = serde_json::json!({ "tool_name": "Read", "cwd": dir.path(), "tool_input": { "file_path": big, "offset": 1, "limit": 40 } });
    for p in [ranged.to_string(), "not json".to_owned()] {
        let out = hook(p);
        assert!(out.status.success() && out.stdout.is_empty());
    }
}

#[test]
fn skill_export_global_works_outside_a_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_brok"))
            .args(args)
            .current_dir(dir.path())
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("BROK_CONFIG_DIR", dir.path().join(".config"))
            .env("NO_COLOR", "1")
            .output()
            .expect("brok runs")
    };
    let output = run(&["skill", "export", "--global", "--agent", "claude", "--skill", "brokspace"]);
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    assert!(home.join(".claude/skills/brokspace/SKILL.md").is_file());
    assert!(!dir.path().join("brok.yml").exists(), "no workspace was created");

    // Without --global the workspace is still required.
    let output = run(&["skill", "export", "--agent", "claude"]);
    assert!(!output.status.success());
}
