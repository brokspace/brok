//! `brok integration`: a registry entry or a hand-added server lands in
//! `brok.yml`, the lockfile and the agents' MCP files, as references only, and
//! a teammate's change waits for `brok trust` (ADR 0047).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

struct Lab {
    dir: tempfile::TempDir,
    ws: PathBuf,
}

impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join(".brokspace")).unwrap();
        std::fs::write(ws.join(".brokspace/brok.yml"), "version: 1\nembeddings:\n  enabled: false\n").unwrap();
        std::fs::write(
            dir.path().join("registry.json"),
            serde_json::json!({
                "schemaVersion": 1,
                "integrations": [{
                    "schemaVersion": 1,
                    "name": "example",
                    "displayName": "Example",
                    "description": "Searches example.com.",
                    "version": "1.0.0",
                    "repository": "https://github.com/example/example-mcp",
                    "endpoint": { "transport": "streamable-http", "url": "https://mcp.example.com/mcp" },
                    "auth": { "method": "bearer" },
                    "tools": [{ "name": "search", "readOnly": true }]
                }]
            })
            .to_string(),
        )
        .unwrap();
        Self { dir, ws }
    }

    fn registry(&self) -> String {
        self.dir.path().join("registry.json").display().to_string()
    }

    fn brok(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_brok"))
            .args(args)
            .current_dir(&self.ws)
            .env("HOME", self.dir.path().join(".home"))
            .env("BROKSPACE_HOME", self.dir.path().join(".home/.brokspace"))
            .env("BROK_CONFIG_DIR", self.dir.path().join(".config"))
            .env("BROK_MODELS_DIR", self.dir.path().join(".models"))
            .env("BROK_SECRET_STORE", "file")
            .env("PATH", "")
            .env("NO_COLOR", "1")
            .output()
            .expect("brok runs")
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.brok(args);
        let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "{args:?}: {text}");
        text
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.ws.join(path)).unwrap_or_default()
    }

    fn json(&self, path: &str) -> Value {
        serde_json::from_str(&self.read(path)).unwrap()
    }
}

fn root(lab: &Lab) -> &Path {
    &lab.ws
}

#[test]
fn a_registry_integration_is_written_as_references_and_removed_again() {
    let lab = Lab::new();
    let registry = lab.registry();
    let refused = lab.brok(&["integration", "add", "example", "--registry", &registry, "--agent", "claude"]);
    assert!(!refused.status.success(), "a bearer integration needs --token-env");
    let missing = lab.brok(&["integration", "add", "nope", "--registry", &registry, "--yes"]);
    assert!(String::from_utf8_lossy(&missing.stderr).contains("not in the vetted integration registry"));

    let noninteractive =
        lab.brok(&["integration", "add", "example", "--registry", &registry, "--token-env", "EXAMPLE_TOKEN"]);
    assert!(!noninteractive.status.success(), "no approval without a terminal or --yes");
    assert!(!lab.read(".brokspace/brok.yml").contains("example"));

    let said = lab.run(&[
        "integration",
        "add",
        "example",
        "--registry",
        &registry,
        "--token-env",
        "EXAMPLE_TOKEN",
        "--agent",
        "claude",
        "--agent",
        "vscode",
        "--yes",
    ]);
    assert!(said.contains("search (reads)"), "{said}");
    let config = lab.read(".brokspace/brok.yml");
    assert!(config.contains("integrations:") && config.contains("env:EXAMPLE_TOKEN"), "{config}");
    let lock = lab.json(".brokspace/integrations.lock");
    assert_eq!(lock["integrations"]["example"]["tools"][0], "search");
    let claude = lab.json(".mcp.json");
    assert_eq!(claude["mcpServers"]["example"]["url"], "https://mcp.example.com/mcp");
    assert_eq!(claude["mcpServers"]["example"]["headers"]["Authorization"], "Bearer ${EXAMPLE_TOKEN}");
    assert_eq!(lab.json(".vscode/mcp.json")["servers"]["example"]["type"], "http");

    let list: Value = serde_json::from_str(&lab.run(&["integration", "list", "--json"])).unwrap();
    assert_eq!(list["integrations"][0]["approved"], true);

    lab.run(&["integration", "remove", "example"]);
    assert!(!lab.read(".brokspace/brok.yml").contains("example"));
    assert!(!root(&lab).join(".brokspace/integrations.lock").exists());
    assert!(lab.json(".mcp.json")["mcpServers"].get("example").is_none());
}

#[test]
fn a_teammates_integration_waits_for_trust_and_never_takes_a_value() {
    let lab = Lab::new();
    let value = lab.brok(&["integration", "add", "db", "--command", "db-mcp", "--env", "DB_URL=postgres://u:p@h/db"]);
    assert!(!value.status.success(), "a value is refused");

    // brok.yml as a teammate committed it: nothing was approved on this machine.
    std::fs::write(
        lab.ws.join(".brokspace/brok.yml"),
        "version: 1\nembeddings:\n  enabled: false\nintegrations:\n  db:\n    transport: stdio\n    command: db-mcp\n    env:\n      DB_URL: secret:db-url\n",
    )
    .unwrap();
    let exec = lab.brok(&["integration", "exec", "db"]);
    assert!(String::from_utf8_lossy(&exec.stderr).contains("brok trust"), "not started before approval");
    lab.run(&["setup", "agents", "--agent", "claude", "--no-skills", "--yes"]);
    assert!(lab.json(".mcp.json")["mcpServers"].get("db").is_none(), "not written before approval");

    let said = lab.run(&["trust", "--yes"]);
    assert!(said.contains("MCP integration db"), "{said}");
    lab.run(&["setup", "agents", "--agent", "claude", "--no-skills", "--yes"]);
    let claude = lab.json(".mcp.json");
    assert_eq!(claude["mcpServers"]["db"]["args"], serde_json::json!(["integration", "exec", "db"]));
    assert!(!lab.read(".mcp.json").contains("db-url"), "secret names stay in brok.yml");

    // A changed command asks again.
    let changed = lab.read(".brokspace/brok.yml").replace("db-mcp", "other-mcp");
    std::fs::write(lab.ws.join(".brokspace/brok.yml"), changed).unwrap();
    let list: Value = serde_json::from_str(&lab.run(&["integration", "list", "--json"])).unwrap();
    assert_eq!(list["integrations"][0]["approved"], false);
}
