//! Tags are written to disk like the title and body, so secrets in them are
//! masked the same way, whichever door they come in through.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

/// Shaped like a provider token, and plainly not one.
const FAKE: &str = "ghp_notarealtokennotarealtokennotreal";

fn brok(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
    command
        .current_dir(dir)
        .env("BROK_MODELS_DIR", dir.join(".models"))
        .env("BROK_CONFIG_DIR", dir.join(".config"))
        .env("NO_COLOR", "1");
    // `.cargo/config.toml` points the Brokspace home into `target/`.
    if std::env::var_os("BROKSPACE_HOME").is_none() {
        command.env("BROKSPACE_HOME", dir.join(".home"));
    }
    command
}

fn run(dir: &Path, args: &[&str]) -> String {
    let output = brok(dir).args(args).output().expect("brok runs");
    assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn secrets_in_tags_are_masked_on_every_way_in() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    run(ws, &["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"]);

    let assigned = "password=notarealpassword";
    let tags = format!("deploy,{FAKE},{assigned}");
    let said = run(ws, &["memory", "add", "from the CLI", "--scope", "shared", "--tag", &tags, "--json"]);
    assert!(!said.contains("notareal"), "{said}");

    let request = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "brok_memory_save", "arguments": {
            "title": "from MCP", "scope": "shared", "tags": ["deploy", FAKE, format!("  {assigned}  ")]
        }}
    });
    let mut child = brok(ws).arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(format!("{request}\n").as_bytes()).unwrap();
    let answer = String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned();
    assert!(answer.contains("Saved memory"), "{answer}");

    let files: Vec<String> = std::fs::read_dir(ws.join(".brokspace-memory"))
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert_eq!(files.len(), 2);
    for text in &files {
        assert!(!text.contains("notareal"), "{text}");
        assert!(text.contains("[secret]") && text.contains("password=[secret]") && text.contains("deploy"), "{text}");
    }
}
