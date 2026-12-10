//! `brok usage` through the binary: it adds up what the local metrics say the providers reported,
//! and keeps "not reported" apart from zero.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::Value;

const INIT: [&str; 7] = ["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"];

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
        assert!(setup.brok(&INIT).status.success());
        setup
    }

    fn brok(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_brok"))
            .current_dir(&self.ws)
            .env("BROK_MODELS_DIR", self.dir.path().join(".models"))
            .env("BROK_CONFIG_DIR", self.dir.path().join(".config"))
            .env("BROKSPACE_HOME", self.dir.path().join(".home"))
            .env("NO_COLOR", "1")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("brok runs")
    }

    fn usage(&self, args: &[&str]) -> Value {
        let output = self.brok(&[&["usage", "--json"], args].concat());
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON document")
    }

    /// Writes answers for today into the metrics of the workspace.
    fn record(&self, lines: &[&str]) {
        // The state of a workspace lives under the Brokspace home, or in the project when it was not moved.
        let home = self.dir.path().join(".home/workspaces");
        let state = brok_core::state::registered(&home)
            .into_iter()
            .next()
            .map_or_else(|| self.ws.join(".brokspace"), |found| found.dir);
        let dir = state.join("metrics");
        std::fs::create_dir_all(&dir).unwrap();
        let now = brok_core::memory::now_rfc3339();
        let body: String = lines.iter().map(|line| line.replace("NOW", &now) + "\n").collect();
        std::fs::write(dir.join(format!("{}.jsonl", &now[..7])), body).unwrap();
    }
}

#[test]
fn an_empty_workspace_has_nothing_and_says_so() {
    let setup = Setup::new();
    let usage = setup.usage(&[]);
    assert_eq!(usage["schema"], 1);
    assert_eq!(usage["enabled"], true);
    assert_eq!(usage["totals"]["answers"], 0);
    assert_eq!(usage["models"].as_array().unwrap().len(), 0);
    assert!(usage.get("since").is_none());
}

#[test]
fn tokens_add_up_only_where_the_provider_reported_them() {
    let setup = Setup::new();
    setup.record(&[
        r#"{"at":"NOW","kind":"answer","ms":900,"ok":true,"provider":"claude","model":"sonnet","input_tokens":1000,"output_tokens":50}"#,
        r#"{"at":"NOW","kind":"answer","ms":700,"ok":true,"provider":"claude","model":"sonnet","input_tokens":200,"output_tokens":10}"#,
        r#"{"at":"NOW","kind":"answer","ms":8000,"ok":true,"provider":"codex","model":"cli","cli":true}"#,
        r#"{"at":"NOW","kind":"search","ms":3,"hits":1}"#,
    ]);
    let usage = setup.usage(&["--since", "2000-01-01T00:00:00Z"]);
    assert_eq!(usage["totals"]["answers"], 3);
    assert_eq!(usage["totals"]["reported"], 2);
    assert_eq!(usage["totals"]["input_tokens"], 1200);
    assert_eq!(usage["totals"]["output_tokens"], 60);
    assert_eq!(usage["since"]["totals"]["answers"], 3);
    let models = usage["models"].as_array().unwrap();
    assert_eq!(models[0]["provider"], "claude");
    assert_eq!(models[1]["provider"], "codex");
    assert_eq!(models[1]["reported"], 0);
    assert_eq!(models[1]["cli"], true);
    let recent = usage["recent"].as_array().unwrap();
    assert!(recent[0].get("input_tokens").is_none(), "not reported is absent, not zero: {recent:?}");
    assert_eq!(usage["daily"].as_array().unwrap().len(), 1);
}

#[test]
fn the_text_output_and_bad_arguments() {
    let setup = Setup::new();
    let output = setup.brok(&["usage"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("no answers recorded yet"));
    assert!(!setup.brok(&["usage", "--since", "yesterday"]).status.success());
    assert!(!setup.brok(&["usage", "--utc-offset", "99999"]).status.success());
}

#[test]
fn shard_metrics_reads_the_runs_the_supervisor_recorded_and_says_when_there_are_none() {
    let setup = Setup::new();
    let out = setup.brok(&["shard", "metrics"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("No shard runs recorded"));

    setup.record(&[
        r#"{"at":"NOW","kind":"shard-run","ms":3000,"shard":"demo","version":"1.0.0","outcome":"crashed","exit_code":1,"restart":0,"peak_rss_kb":2048,"cpu_ms":250,"peak_threads":2,"samples":1}"#,
        r#"{"at":"NOW","kind":"shard-run","ms":50,"shard":"quick","version":"1.0.0","outcome":"exited","exit_code":0,"restart":0}"#,
    ]);
    let out = setup.brok(&["shard", "metrics", "--json"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["schema"], 1);
    let shards = parsed["shards"].as_array().unwrap();
    let demo = shards.iter().find(|s| s["shard"] == "demo").unwrap();
    assert_eq!((demo["crashed"].as_u64(), demo["peak_rss_kb"].as_u64()), (Some(1), Some(2048)));
    // Never measured is null, not zero.
    let quick = shards.iter().find(|s| s["shard"] == "quick").unwrap();
    assert!(quick["peak_rss_kb"].is_null() && quick["cpu_ms"].is_null());
    let text = setup.brok(&["shard", "metrics"]);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("1 crashed") && text.contains("not measured"), "{text}");
}
