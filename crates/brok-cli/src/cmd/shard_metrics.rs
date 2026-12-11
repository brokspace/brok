//! `brok shard metrics`: what the shards used while `brok run` supervised them, from the local metrics. Nothing is
//! measured by this command and nothing leaves the machine.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use brok_core::Workspace;
use brok_core::metrics::Event;
use serde_json::{Value, json};

use crate::ui;

#[derive(Default)]
struct Shard {
    runs: u64,
    crashed: u64,
    run_ms: u64,
    longest_ms: u64,
    last_outcome: String,
    last_at: String,
    peak_rss_kb: Option<u64>,
    cpu_ms: Option<u64>,
}

fn summarize(events: &[Event]) -> BTreeMap<String, Shard> {
    let mut shards: BTreeMap<String, Shard> = BTreeMap::new();
    for event in events.iter().filter(|e| e.kind == "shard-run") {
        let Some(name) = event.text("shard") else { continue };
        let s = shards.entry(name.to_owned()).or_default();
        s.runs += 1;
        let outcome = event.text("outcome").unwrap_or("?");
        s.crashed += u64::from(outcome == "crashed");
        let ms = event.ms.unwrap_or(0);
        s.run_ms += ms;
        s.longest_ms = s.longest_ms.max(ms);
        s.last_outcome = outcome.to_owned();
        s.last_at = event.at.clone();
        // Numbers that were not measured stay absent: never shown as zero.
        if let Some(rss) = event.number("peak_rss_kb") {
            s.peak_rss_kb = s.peak_rss_kb.max(Some(rss as u64));
        }
        if let Some(cpu) = event.number("cpu_ms") {
            s.cpu_ms = Some(s.cpu_ms.unwrap_or(0) + cpu as u64);
        }
    }
    shards
}

pub fn run(workspace: &Workspace, days: u32, as_json: bool) -> Result<()> {
    ensure!((1..=365).contains(&days), "--days is between 1 and 365");
    ensure!(
        workspace.config().metrics.enabled,
        "metrics are off (`metrics.enabled: false`): nothing about the shards was recorded"
    );
    let events = brok_core::metrics::load(workspace.paths(), days);
    let shards = summarize(&events);
    if as_json {
        let out: Vec<Value> = shards
            .iter()
            .map(|(name, s)| {
                json!({
                    "shard": name, "runs": s.runs, "crashed": s.crashed, "run_ms": s.run_ms,
                    "longest_run_ms": s.longest_ms, "last_outcome": s.last_outcome, "last_at": s.last_at,
                    "peak_rss_kb": s.peak_rss_kb, "cpu_ms": s.cpu_ms,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&json!({ "schema": 1, "days": days, "shards": out }))?);
        return Ok(());
    }
    if shards.is_empty() {
        println!("No shard runs recorded in the last {days} day(s). Runs are recorded by `brok run`.");
        return Ok(());
    }
    println!(
        "Shard runs in the last {days} day(s), from the local metrics (sampled every 5 s; memory and CPU only on Linux):"
    );
    for (name, s) in &shards {
        let memory = s.peak_rss_kb.map_or("not measured".to_owned(), |kb| format!("{:.1} MiB", kb as f64 / 1024.0));
        let cpu = s.cpu_ms.map_or("not measured".to_owned(), |ms| format!("{:.1} s", ms as f64 / 1000.0));
        println!(
            "  {:<24} {} run(s), {} crashed, longest {:.0} s, last {}; peak memory {memory}, CPU {cpu}",
            ui::printable(name),
            s.runs,
            s.crashed,
            s.longest_ms as f64 / 1000.0,
            ui::printable(&s.last_outcome)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(shard: &str, outcome: &str, ms: u64, extra: Value) -> Event {
        let mut data = serde_json::Map::new();
        data.insert("shard".into(), json!(shard));
        data.insert("outcome".into(), json!(outcome));
        data.extend(extra.as_object().cloned().unwrap_or_default());
        Event { at: "2026-12-10T10:00:00Z".into(), kind: "shard-run".into(), ms: Some(ms), data }
    }

    #[test]
    fn runs_are_added_up_and_unmeasured_numbers_stay_absent() {
        let events = [
            event("a", "crashed", 2000, json!({ "peak_rss_kb": 1024, "cpu_ms": 500 })),
            event("a", "stopped", 8000, json!({ "peak_rss_kb": 4096, "cpu_ms": 1500 })),
            event("b", "exited", 100, json!({})),
        ];
        let s = summarize(&events);
        assert_eq!((s["a"].runs, s["a"].crashed, s["a"].longest_ms), (2, 1, 8000));
        assert_eq!((s["a"].peak_rss_kb, s["a"].cpu_ms), (Some(4096), Some(2000)));
        assert_eq!((s["b"].peak_rss_kb, s["b"].cpu_ms), (None, None));
    }
}
