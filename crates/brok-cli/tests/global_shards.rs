//! `brok shard install --global` (brokspace/brok#621): one home per test, so global shards never leak.

use std::path::Path;
use std::process::{Command, Output};

fn brok(dir: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_brok"))
        .args(args)
        .current_dir(dir)
        .env("BROK_MODELS_DIR", dir.join(".models"))
        .env("BROKSPACE_HOME", home)
        .env("BROK_CONFIG_DIR", home.join(".config"))
        .env("NO_COLOR", "1")
        .output()
        .expect("brok runs")
}

fn ok(output: Output) -> String {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn workspace(root: &Path, home: &Path, name: &str) -> std::path::PathBuf {
    let ws = root.join(name);
    std::fs::create_dir_all(&ws).unwrap();
    ok(brok(
        &ws,
        home,
        &["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"],
    ));
    ws
}

fn shard_new(root: &Path, home: &Path, name: &str, kind: &str) -> std::path::PathBuf {
    let dir = root.join(name);
    let args = ["shard", "new", name, kind, "--description", "A test shard", "--dir", dir.to_str().unwrap(), "--json"];
    ok(brok(root, home, &args));
    dir
}

#[test]
fn a_global_skill_shard_is_seen_by_every_workspace_but_an_isolated_one() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, home) = (tmp.path(), &tmp.path().join("home"));
    let a = workspace(root, home, "a");
    let b = workspace(root, home, "b");
    let c = workspace(root, home, "c");
    let shard = shard_new(root, home, "notes-pack", "--skills-only");

    ok(brok(&a, home, &["shard", "install", shard.to_str().unwrap(), "--yes", "--global"]));
    assert!(home.join("shards/notes-pack/shard.json").is_file());
    assert!(home.join("shards/shards.lock").is_file());
    assert!(!a.join(".brokspace/shards/notes-pack").exists());

    for ws in [&a, &b] {
        let list = ok(brok(ws, home, &["shard", "list"]));
        assert!(list.contains("notes-pack") && list.contains("global"), "{list}");
        let json: serde_json::Value = serde_json::from_str(&ok(brok(ws, home, &["shard", "list", "--json"]))).unwrap();
        let entry = json["shards"].as_array().unwrap().iter().find(|s| s["name"] == "notes-pack").cloned().unwrap();
        assert_eq!(entry["scope"], "global", "{json}");
        assert!(ok(brok(ws, home, &["skill", "list"])).contains("notes-pack"));
    }

    // Isolated: never sees global shards.
    let config = c.join(".brokspace/brok.yml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("isolated: true\n{text}")).unwrap();
    assert!(!ok(brok(&c, home, &["shard", "list"])).contains("notes-pack"));

    // Opted out.
    let config = b.join(".brokspace/brok.yml");
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("\nworkspace:\n"), "{text}");
    std::fs::write(&config, text.replacen("\nworkspace:\n", "\nworkspace:\n  global_shards: false\n", 1)).unwrap();
    assert!(!ok(brok(&b, home, &["shard", "list"])).contains("notes-pack"));

    // A workspace shard of the same name wins.
    ok(brok(&a, home, &["shard", "install", shard.to_str().unwrap(), "--yes"]));
    let list = ok(brok(&a, home, &["shard", "list"]));
    let rows: Vec<_> = list.lines().filter(|line| line.starts_with("notes-pack")).collect();
    assert_eq!(rows.len(), 1, "{list}");
    assert!(rows[0].contains(" workspace "), "{list}");

    ok(brok(&a, home, &["shard", "remove", "notes-pack", "--global"]));
    assert!(!home.join("shards/notes-pack").exists());
}

#[test]
fn a_contexts_shard_is_refused_globally_before_anything_is_copied() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, home) = (tmp.path(), &tmp.path().join("home"));
    let ws = workspace(root, home, "ws");
    let shard = shard_new(root, home, "acme-backend", "--contexts-only");
    let refused = brok(&ws, home, &["shard", "install", shard.to_str().unwrap(), "--yes", "--global"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("per workspace only"), "{refused:?}");
    assert!(!home.join("shards/acme-backend").exists());
    assert!(!home.join("shards/.staging").read_dir().is_ok_and(|mut d| d.next().is_some()));
}

#[test]
fn a_global_tool_waits_for_the_approval_of_each_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, home) = (tmp.path(), &tmp.path().join("home"));
    let a = workspace(root, home, "a");
    let b = workspace(root, home, "b");
    // A tool in the global registry, put there as an install would.
    let tool = home.join("shards/tool-x");
    std::fs::create_dir_all(&tool).unwrap();
    let manifest = serde_json::json!({
        "name": "tool-x", "version": "0.1.0", "description": "A global tool", "entrypoint": "tool-x"
    });
    std::fs::write(tool.join("shard.json"), manifest.to_string()).unwrap();
    std::fs::write(tool.join("tool-x"), "").unwrap();
    std::fs::write(tool.join("tool-x.exe"), "").unwrap();

    let said = |ws: &Path, args: &[&str]| {
        let output = brok(ws, home, args);
        String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
    };
    for ws in [&a, &b] {
        assert!(said(ws, &["trust"]).contains("tool-x"), "pending in every workspace");
    }
    ok(brok(&a, home, &["trust", "--yes"]));
    assert!(!said(&a, &["trust"]).contains("tool-x"), "approved in a");
    assert!(said(&b, &["trust"]).contains("tool-x"), "b has not approved it: it does not start there");
}
