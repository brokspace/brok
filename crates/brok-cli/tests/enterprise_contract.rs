//! A sample of a private module that consumes only public contracts (brokspace/brok#100, ADR 0036).
//!
//! An enterprise module (an audit exporter, a policy gate, a fleet reporter) lives in another repository and cannot see
//! brok's internals. It has the binary, the documented `--json` outputs and the documented files. This test is such a
//! consumer: it starts `brok`, reads only what docs/enterprise-boundary.md lists as a contract, ignores fields it does
//! not know, and imports nothing from a `brok_*` crate. If a contract changes, this fails first.

use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;

fn brok(home: &Path, ws: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_brok"))
        .current_dir(ws)
        .env("BROK_MODELS_DIR", home.join(".models"))
        .env("BROK_CONFIG_DIR", home.join(".config"))
        .env("BROKSPACE_HOME", home.join(".home"))
        .env("NO_COLOR", "1")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("brok runs")
}

fn json(output: &std::process::Output) -> Value {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).expect("stdout is one JSON document")
}

#[test]
fn a_module_that_uses_only_the_documented_outputs_works() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let init = ["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"];
    assert!(brok(dir.path(), &ws, &init).status.success());

    // Contract: `brok usage --json` has `schema: 1`, `enabled`, `totals.answers` and `models` (an array).
    let usage = json(&brok(dir.path(), &ws, &["usage", "--json"]));
    assert_eq!(usage["schema"], 1);
    assert!(usage["enabled"].is_boolean());
    assert!(usage["totals"]["answers"].is_u64());
    assert!(usage["models"].is_array());

    // Contract: a shard made with `brok shard new`, installed from a folder, is reported by `brok shard verify --json`
    // as an array of `{ shard, version, ok, findings: [{ problem, message }] }`.
    let shard = dir.path().join("demo-skills");
    let made = brok(
        dir.path(),
        &ws,
        &[
            "shard",
            "new",
            "demo-skills",
            "--skills-only",
            "--description",
            "Sample skills for the contract test",
            "--dir",
            shard.to_str().unwrap(),
        ],
    );
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    let installed = brok(dir.path(), &ws, &["shard", "install", shard.to_str().unwrap(), "--yes"]);
    assert!(installed.status.success(), "{}", String::from_utf8_lossy(&installed.stderr));
    let verified = json(&brok(dir.path(), &ws, &["shard", "verify", "--json"]));
    let entry = verified
        .as_array()
        .expect("an array")
        .iter()
        .find(|e| e["shard"] == "demo-skills")
        .expect("the installed shard is listed");
    assert!(entry["version"].is_string() && entry["ok"].is_boolean());
    for finding in entry["findings"].as_array().expect("findings") {
        assert!(finding["problem"].is_boolean() && finding["message"].is_string());
    }
}

#[test]
fn this_module_imports_nothing_from_brok_crates() {
    let source = include_str!("enterprise_contract.rs");
    let forbidden = [
        "use brok_",
        "extern crate brok_",
        ["brok", "_core::"].concat().as_str(),
        ["brok", "_shard::"].concat().as_str(),
    ]
    .map(str::to_owned);
    for needle in forbidden {
        // The needles themselves are built in this file: only a real use would match a line start.
        assert!(!source.lines().any(|l| l.trim_start().starts_with(&needle)), "uses {needle}");
    }
}
