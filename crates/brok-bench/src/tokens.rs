//! Token scenarios of the token-efficiency suite (brokspace/brok#628, TE-9b;
//! ADR 0046): what a primary coding agent receives when it reads files in
//! full, against what it receives when the read policy routes the read.
//!
//! Five tasks on a synthetic, versioned workspace (scenarios 1-3, 6 and 7 of
//! the suite): a large single file, a source and test pair, a multi-file
//! flow, and two negative controls (a small file, and a debugging read that
//! must stay a full read in the primary context). Each task is asked of
//! `brok context read-policy`; a redirected read becomes `brok pack --focus`,
//! an allowed one stays a full read.
//!
//! Tokens are estimates of the [`StubProvider`] and are marked `estimated`.
//! The stub produces no answer, so output tokens are `null`, never 0; no
//! worker runs (TE-4 is not built), so worker tokens are `null` with
//! `worker_calls: 0`. Quality is the share of a task's known facts
//! (identifiers) present in what the primary model receives. Only counts go
//! into the report: no path, task, prompt or source.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::provider::{Role, StubProvider};

/// Version of the fixture and tasks; bump it when either changes.
pub const FIXTURE_VERSION: u32 = 1;

/// Scenario names, in the order they run.
pub const NAMES: [&str; 5] =
    ["tokens-large-file", "tokens-source-test", "tokens-multi-file", "tokens-small-file", "tokens-debug-control"];

/// Token counts of one scenario. `null` means unknown or not produced, never 0.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Tokens {
    /// Primary input tokens if every file is read in full.
    pub full_primary_input: u64,
    /// Primary input tokens along the route the read policy picked.
    pub routed_primary_input: u64,
    /// Primary output tokens: `null`, the stub produces no answer.
    pub primary_output: Option<u64>,
    /// Worker input tokens: `null` when no worker ran or it reported nothing.
    pub worker_input: Option<u64>,
    /// Worker output tokens, likewise.
    pub worker_output: Option<u64>,
    /// Worker calls made.
    pub worker_calls: u64,
    /// Primary plus worker input of the route; `null` when a part is unknown.
    pub total_input: Option<u64>,
    /// Percent of primary input the route saves over full reads (2 decimals).
    pub primary_saved_percent: f64,
    /// Share of the task's facts in the full read (4 decimals).
    pub full_coverage: f64,
    /// Share of the task's facts along the route (4 decimals).
    pub routed_coverage: f64,
    /// 1 when the read policy redirected the read, 0 when it stayed direct.
    pub redirected: u64,
    /// Counts are stub estimates, not provider-reported.
    pub estimated: bool,
}

/// How the files of a task are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadAs {
    /// A whole-file read.
    Full,
    /// A read for an exact edit or debugging (stays in the primary context).
    Edit,
}

/// One task of the suite.
#[derive(Debug, Clone)]
pub struct Task {
    /// Scenario name.
    pub name: &'static str,
    /// What the user asks.
    pub prompt: &'static str,
    /// Files the agent would read, relative to the workspace.
    pub files: Vec<&'static str>,
    /// Symbols the agent would name in a focused pack.
    pub symbols: Vec<&'static str>,
    /// How the files are read.
    pub read_as: ReadAs,
    /// Identifiers a good answer needs to have seen.
    pub facts: Vec<&'static str>,
}

/// The five tasks, in [`NAMES`] order.
pub fn tasks() -> Vec<Task> {
    vec![
        Task {
            name: NAMES[0],
            prompt: "Explain the purpose of the job scheduler and identify its key public functions.",
            files: vec!["src/engine/scheduler.rs"],
            symbols: vec![],
            read_as: ReadAs::Full,
            facts: vec!["schedule_job", "cancel_job", "drain_queue", "Job scheduler", "PRIORITY_LEVELS"],
        },
        Task {
            name: NAMES[1],
            prompt: "Summarize which invoice functions the tests cover and which cases are missing.",
            files: vec!["src/billing/invoice.rs", "tests/invoice_test.rs"],
            symbols: vec![],
            read_as: ReadAs::Full,
            facts: vec![
                "invoice_total",
                "apply_discount",
                "add_tax",
                "refund_invoice",
                "void_invoice",
                "test_invoice_total",
                "test_apply_discount",
                "test_add_tax",
            ],
        },
        Task {
            name: NAMES[2],
            prompt: "Trace the call chain of placing an order from the API handler to storage and list its side effects.",
            files: vec!["src/api/handler.rs", "src/service/orders.rs", "src/store/db.rs"],
            symbols: vec!["handle_order", "place_order", "persist_order"],
            read_as: ReadAs::Full,
            facts: vec!["handle_order", "place_order", "persist_order", "write_audit_log", "publish_order_event"],
        },
        Task {
            name: NAMES[3],
            prompt: "What does clamp_ratio return for values outside the range?",
            files: vec!["src/util/clamp.rs"],
            symbols: vec![],
            read_as: ReadAs::Full,
            facts: vec!["clamp_ratio", "MIN_RATIO", "MAX_RATIO"],
        },
        Task {
            name: NAMES[4],
            prompt: "cancel_job sometimes leaves a job in the queue; find the bug.",
            files: vec!["src/engine/scheduler.rs"],
            symbols: vec![],
            read_as: ReadAs::Edit,
            facts: vec!["cancel_job", "drain_queue", "schedule_job"],
        },
    ]
}

/// Private helper functions of about 40 lines each, so a file passes the
/// read-policy thresholds (64 KiB or 800 lines) without key content.
fn filler(out: &mut String, module: &str, count: usize) {
    for n in 0..count {
        let _ = writeln!(out, "fn {module}_helper_{n}(input: &[u64]) -> u64 {{");
        for i in 0..36 {
            let _ = writeln!(
                out,
                "    let step_{i} = input.iter().map(|v| v.wrapping_mul({}) ^ {i}).sum::<u64>();",
                n + i + 1
            );
        }
        let _ = writeln!(out, "    step_0 + step_35\n}}\n");
    }
}

/// Writes the token workspace into `root`. Deterministic.
pub fn generate(root: &Path) -> Result<()> {
    let mut files: Vec<(&str, String)> = Vec::new();

    let mut s = String::from("//! Job scheduler: queues jobs and runs them by priority.\n\n");
    s.push_str("pub const PRIORITY_LEVELS: usize = 4;\n\n");
    s.push_str("/// Adds a job to the scheduler queue at its priority.\npub fn schedule_job(queue: &mut Vec<u64>, job: u64) {\n    queue.push(job);\n}\n\n");
    filler(&mut s, "sched", 25);
    s.push_str("/// Removes a job from the scheduler queue.\npub fn cancel_job(queue: &mut Vec<u64>, job: u64) {\n    if let Some(i) = queue.iter().position(|j| *j == job) {\n        queue.remove(i);\n    }\n}\n\n");
    filler(&mut s, "sched_late", 25);
    s.push_str("/// Runs every queued job of the scheduler, highest priority first.\npub fn drain_queue(queue: &mut Vec<u64>) -> usize {\n    let n = queue.len();\n    queue.clear();\n    n\n}\n");
    files.push(("src/engine/scheduler.rs", s));

    let mut s = String::from("//! Invoices: totals, discounts, tax, refunds.\n\n");
    for (i, (name, body)) in [
        ("invoice_total", "lines.iter().sum()"),
        ("apply_discount", "lines.iter().sum::<u64>() * 9 / 10"),
        ("add_tax", "lines.iter().sum::<u64>() * 12 / 10"),
        ("refund_invoice", "0"),
        ("void_invoice", "0"),
    ]
    .into_iter()
    .enumerate()
    {
        let _ = writeln!(s, "/// Invoice operation {name}.\npub fn {name}(lines: &[u64]) -> u64 {{\n    {body}\n}}\n");
        filler(&mut s, &format!("inv{i}"), 5);
    }
    files.push(("src/billing/invoice.rs", s));

    let mut s = String::from("//! Tests of the invoice functions.\n\n");
    for (i, name) in ["invoice_total", "apply_discount", "add_tax"].into_iter().enumerate() {
        let _ = writeln!(s, "#[test]\nfn test_{name}() {{\n    assert!(billing::{name}(&[1, 2]) > 0);\n}}\n");
        filler(&mut s, &format!("case{i}"), 7);
    }
    files.push(("tests/invoice_test.rs", s));

    let mut s = String::from("//! HTTP handlers.\n\n");
    filler(&mut s, "api", 12);
    s.push_str("/// Handles POST /orders: validates and places the order.\npub fn handle_order(body: &[u64]) -> u64 {\n    service::orders::place_order(body)\n}\n\n");
    filler(&mut s, "api_late", 12);
    files.push(("src/api/handler.rs", s));

    let mut s = String::from("//! Order service.\n\n");
    filler(&mut s, "orders", 12);
    s.push_str("/// Places an order: stores it and publishes an event.\npub fn place_order(body: &[u64]) -> u64 {\n    let id = store::db::persist_order(body);\n    publish_order_event(id);\n    id\n}\n\n/// Side effect: sends an order event on the bus.\npub fn publish_order_event(_id: u64) {}\n\n");
    filler(&mut s, "orders_late", 12);
    files.push(("src/service/orders.rs", s));

    let mut s = String::from("//! Storage.\n\n");
    filler(&mut s, "db", 12);
    s.push_str("/// Writes the order row and an audit log entry.\npub fn persist_order(body: &[u64]) -> u64 {\n    write_audit_log(body.len());\n    body.len() as u64\n}\n\n/// Side effect: appends to the audit log.\npub fn write_audit_log(_n: usize) {}\n\n");
    filler(&mut s, "db_late", 12);
    files.push(("src/store/db.rs", s));

    files.push((
        "src/util/clamp.rs",
        "//! Ratios.\n\npub const MIN_RATIO: f64 = 0.0;\npub const MAX_RATIO: f64 = 1.0;\n\n/// Clamps a ratio into [MIN_RATIO, MAX_RATIO].\npub fn clamp_ratio(v: f64) -> f64 {\n    v.clamp(MIN_RATIO, MAX_RATIO)\n}\n".to_owned(),
    ));

    for (rel, text) in files {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("has a parent"))?;
        std::fs::write(path, text)?;
    }
    Ok(())
}

/// Share of `facts` found in `text`, rounded to 4 decimals.
pub fn coverage(facts: &[&str], text: &str) -> f64 {
    if facts.is_empty() {
        return 1.0;
    }
    let found = facts.iter().filter(|f| text.contains(*f)).count();
    round(found as f64 / facts.len() as f64, 4)
}

fn round(v: f64, places: i32) -> f64 {
    let m = 10f64.powi(places);
    (v * m).round() / m
}

/// The prompt a primary model would receive: the task, then the context.
pub fn prompt(task: &str, context: &str) -> String {
    format!("{task}\n\n{context}")
}

/// Token counts of a task, from the full-read context and the routed one.
pub fn measure(task: &Task, full: &str, routed: &str, redirected: bool) -> Tokens {
    let stub = StubProvider::default();
    let full_in = stub.complete(Role::Primary, &prompt(task.prompt, full)).input_tokens;
    let routed_in = stub.complete(Role::Primary, &prompt(task.prompt, routed)).input_tokens;
    let saved = if full_in == 0 { 0.0 } else { round((full_in as f64 - routed_in as f64) * 100.0 / full_in as f64, 2) };
    Tokens {
        full_primary_input: full_in,
        routed_primary_input: routed_in,
        primary_output: None,
        worker_input: None,
        worker_output: None,
        worker_calls: 0,
        // No worker ran, so the route's total is its primary input.
        total_input: Some(routed_in),
        primary_saved_percent: saved,
        full_coverage: coverage(&task.facts, full),
        routed_coverage: coverage(&task.facts, routed),
        redirected: u64::from(redirected),
        estimated: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fixture_is_deterministic_and_sized_for_the_policy() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        generate(a.path()).unwrap();
        generate(b.path()).unwrap();
        for task in tasks() {
            for file in &task.files {
                let x = std::fs::read_to_string(a.path().join(file)).unwrap();
                assert_eq!(x, std::fs::read_to_string(b.path().join(file)).unwrap());
                let large = x.lines().count() > 800 || x.len() > 64 * 1024;
                assert_eq!(large, task.name != "tokens-small-file", "{file}");
            }
            let full: String = task.files.iter().map(|f| std::fs::read_to_string(a.path().join(f)).unwrap()).collect();
            assert!((coverage(&task.facts, &full) - 1.0).abs() < f64::EPSILON, "{}", task.name);
        }
        assert_eq!(tasks().iter().map(|t| t.name).collect::<Vec<_>>(), NAMES);
    }

    #[test]
    fn unknown_usage_is_null_never_zero() {
        let t = measure(&tasks()[0], "aaaaaaaa", "aaaa", true);
        assert_eq!((t.primary_output, t.worker_input, t.worker_output), (None, None, None));
        assert_eq!(t.worker_calls, 0);
        assert!(t.estimated);
        let v = serde_json::to_value(t).unwrap();
        assert!(v["primary_output"].is_null() && v["worker_input"].is_null() && v["worker_output"].is_null());
        assert_eq!(t.total_input, Some(t.routed_primary_input));
        assert!(t.primary_saved_percent > 0.0);
    }

    #[test]
    fn coverage_counts_facts() {
        assert!((coverage(&["a", "b"], "a only") - 0.5).abs() < 1e-9);
        assert!((coverage(&[], "") - 1.0).abs() < 1e-9);
    }
}
