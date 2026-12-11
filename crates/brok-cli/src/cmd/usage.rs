//! `brok usage`: the tokens the model providers reported for answers, from the local metrics
//! (`brok_core::metrics`). Counts only: no question, answer, path or file content is ever recorded.
//!
//! Providers report token counts at the end of an answer, and not every provider does (agent CLIs
//! never do). An answer without counts is counted as an answer and adds nothing to the tokens, so
//! a reader can say "not reported" instead of showing a zero.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Result, bail};
use brok_core::memory::rfc3339_at;
use brok_core::metrics::Event;
use console::style;
use serde::Serialize;

use crate::ui;

/// Arguments of `brok usage`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Period, in days.
    #[arg(short, long, default_value_t = 7)]
    days: u32,
    /// Also sum the answers since this moment (RFC 3339, UTC), for example the start of an editor session.
    #[arg(long, value_name = "WHEN")]
    since: Option<String>,
    /// Minutes east of UTC for the per-day totals (an editor passes its own, so days are the user's days).
    #[arg(long, default_value_t = 0, allow_hyphen_values = true, value_name = "MINUTES")]
    utc_offset: i32,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// What `brok usage --json` says: `schema` changes only when a field is removed or changes meaning.
pub const SCHEMA: u32 = 1;

/// Answers kept in `Usage::recent`.
const RECENT: usize = 20;

/// Largest offset accepted: UTC-12 to UTC+14 and a margin.
const MAX_OFFSET_MINUTES: i32 = 15 * 60;

/// Sums of answers.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Totals {
    /// Answers that completed.
    pub answers: usize,
    /// Answers that failed (they used no tokens worth counting).
    pub failed: usize,
    /// Answers whose provider reported token counts: only these add to the tokens.
    pub reported: usize,
    /// Tokens of the prompts, over the answers that reported.
    pub input_tokens: u64,
    /// Tokens the models generated, over the answers that reported.
    pub output_tokens: u64,
    /// Answers given without the code the index found, because the prompt window was full (brokspace/brok-agent#165).
    /// Left out of `--json` when there are none.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub context_dropped: usize,
    /// Estimated tokens of the context those answers lost.
    #[serde(skip_serializing_if = "is_zero")]
    pub context_dropped_tokens: u64,
}

fn is_zero_count(n: &usize) -> bool {
    *n == 0
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Totals {
    fn add(&mut self, event: &Event) {
        if event.flag("ok") == Some(false) {
            self.failed += 1;
            return;
        }
        self.answers += 1;
        if event.flag("context_dropped") == Some(true) {
            self.context_dropped += 1;
            self.context_dropped_tokens = self
                .context_dropped_tokens
                .saturating_add(event.number("context_dropped_tokens").map_or(0, |n| n as u64));
        }
        if let Some((input, output)) = tokens(event) {
            self.reported += 1;
            self.input_tokens = self.input_tokens.saturating_add(input);
            self.output_tokens = self.output_tokens.saturating_add(output);
        }
    }
}

/// One model, as `provider` and `model` of the answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelUsage {
    /// The key in `llm.providers`.
    pub provider: String,
    /// The model name.
    pub model: String,
    /// Completed answers.
    pub answers: usize,
    /// Answers that carried token counts.
    pub reported: usize,
    /// Tokens of the prompts (reported answers only).
    pub input_tokens: u64,
    /// Tokens generated (reported answers only).
    pub output_tokens: u64,
    /// An agent CLI answered: it reports no counts.
    pub cli: bool,
    /// Time of the completed answers, in milliseconds.
    pub ms_total: u64,
}

/// One calendar day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DayUsage {
    /// `YYYY-MM-DD`, in UTC shifted by `--utc-offset`.
    pub day: String,
    /// The sums of that day.
    #[serde(flatten)]
    pub totals: Totals,
    /// The day, per model: what a reader needs to price it.
    pub models: Vec<ModelUsage>,
}

/// One recent answer: counts and names, never text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecentAnswer {
    /// When it ended (RFC 3339, UTC).
    pub at: String,
    /// The provider that answered (absent when it failed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The model that answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The skill that ran, absent for a plain question.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    /// How long it took, in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
    /// Whether it completed.
    pub ok: bool,
    /// Tokens of the prompt, when the provider reported them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    /// Tokens generated, when the provider reported them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
}

/// The answers since `--since`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Since {
    /// The moment asked for.
    pub at: String,
    /// What those answers add up to.
    pub totals: Totals,
    /// The same, per model.
    pub models: Vec<ModelUsage>,
}

/// `brok usage --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Usage {
    /// Shape version.
    pub schema: u32,
    /// Whether metrics are recorded in this workspace (`metrics.enabled`); when not, everything is empty.
    pub enabled: bool,
    /// Period, in days.
    pub days: u32,
    /// The sums of the period.
    pub totals: Totals,
    /// Per model, the most tokens first.
    pub models: Vec<ModelUsage>,
    /// Per day with answers, oldest first.
    pub daily: Vec<DayUsage>,
    /// The latest answers, newest first.
    pub recent: Vec<RecentAnswer>,
    /// The answers since `--since`, when asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<Since>,
}

/// The counts an `answer` event carries, when its provider reported any.
fn tokens(event: &Event) -> Option<(u64, u64)> {
    let count = |key| event.number(key).filter(|n| *n >= 0.0).map(|n| n as u64);
    let (input, output) = (count("input_tokens"), count("output_tokens"));
    (input.is_some() || output.is_some()).then(|| (input.unwrap_or(0), output.unwrap_or(0)))
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Seconds since the epoch of `YYYY-MM-DDTHH:MM:SS` (UTC, what brok records); anything else is `None`.
fn epoch_secs(at: &str) -> Option<i64> {
    let number = |range: std::ops::Range<usize>| at.get(range)?.parse::<i64>().ok();
    let bytes = at.as_bytes();
    if bytes.len() < 19 || bytes[4] != b'-' || bytes[7] != b'-' || !matches!(bytes[10], b'T' | b' ') {
        return None;
    }
    let (month, day) = (number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some(days_from_civil(number(0..4)?, month, day) * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// The day of `at` in the zone `offset_minutes` east of UTC.
fn day_of(at: &str, offset_minutes: i32) -> Option<String> {
    let local = u64::try_from(epoch_secs(at)? + i64::from(offset_minutes) * 60).ok()?;
    Some(rfc3339_at(UNIX_EPOCH + Duration::from_secs(local)).get(..10)?.to_owned())
}

/// Totals and models of a set of answers.
#[derive(Default)]
struct Sum {
    totals: Totals,
    models: BTreeMap<(String, String), ModelUsage>,
}

impl Sum {
    fn add(&mut self, event: &Event) {
        self.totals.add(event);
        if event.flag("ok") == Some(false) {
            return;
        }
        let key =
            (event.text("provider").unwrap_or_default().to_owned(), event.text("model").unwrap_or_default().to_owned());
        if key.0.is_empty() && key.1.is_empty() {
            return;
        }
        let entry = self.models.entry(key.clone()).or_insert_with(|| ModelUsage {
            provider: key.0,
            model: key.1,
            answers: 0,
            reported: 0,
            input_tokens: 0,
            output_tokens: 0,
            cli: false,
            ms_total: 0,
        });
        entry.answers += 1;
        entry.cli |= event.flag("cli") == Some(true);
        entry.ms_total = entry.ms_total.saturating_add(event.ms.unwrap_or(0));
        if let Some((input, output)) = tokens(event) {
            entry.reported += 1;
            entry.input_tokens = entry.input_tokens.saturating_add(input);
            entry.output_tokens = entry.output_tokens.saturating_add(output);
        }
    }

    /// The models, the most tokens first.
    fn models(self) -> (Totals, Vec<ModelUsage>) {
        let mut models: Vec<ModelUsage> = self.models.into_values().collect();
        models.sort_by(|a, b| {
            (b.input_tokens + b.output_tokens)
                .cmp(&(a.input_tokens + a.output_tokens))
                .then_with(|| b.answers.cmp(&a.answers))
                .then_with(|| (&a.provider, &a.model).cmp(&(&b.provider, &b.model)))
        });
        (self.totals, models)
    }
}

/// Answers in the last `days` days that lost their context to a full window, and the tokens that were left out.
pub fn context_dropped(events: &[Event]) -> (usize, u64) {
    let mut totals = Totals::default();
    events.iter().filter(|e| e.kind == "answer").for_each(|e| totals.add(e));
    (totals.context_dropped, totals.context_dropped_tokens)
}

/// Sums up the answers among `events` (oldest first). `since` is an RFC 3339 moment.
pub fn summarize(events: &[Event], days: u32, offset_minutes: i32, since: Option<&str>, enabled: bool) -> Usage {
    let answers: Vec<&Event> = events.iter().filter(|e| e.kind == "answer").collect();
    let (mut all, mut since_sum) = (Sum::default(), Sum::default());
    let mut daily: BTreeMap<String, Sum> = BTreeMap::new();
    let since_secs = since.and_then(epoch_secs);
    for event in &answers {
        all.add(event);
        if let Some(day) = day_of(&event.at, offset_minutes) {
            daily.entry(day).or_default().add(event);
        }
        if since_secs.is_some_and(|from| epoch_secs(&event.at).is_some_and(|at| at >= from)) {
            since_sum.add(event);
        }
    }
    let (totals, models) = all.models();
    let recent = answers
        .iter()
        .rev()
        .take(RECENT)
        .map(|e| {
            let used = tokens(e);
            let ok = e.flag("ok") != Some(false);
            RecentAnswer {
                at: e.at.clone(),
                provider: ok.then(|| e.text("provider").map(str::to_owned)).flatten(),
                model: ok.then(|| e.text("model").map(str::to_owned)).flatten(),
                skill: e.text("skill").map(str::to_owned),
                ms: e.ms,
                ok,
                input_tokens: used.map(|(input, _)| input),
                output_tokens: used.map(|(_, output)| output),
            }
        })
        .collect();
    Usage {
        schema: SCHEMA,
        enabled,
        days,
        totals,
        models,
        daily: daily
            .into_iter()
            .map(|(day, sum)| {
                let (totals, models) = sum.models();
                DayUsage { day, totals, models }
            })
            .collect(),
        recent,
        since: since.map(|at| {
            let (totals, models) = since_sum.models();
            Since { at: at.to_owned(), totals, models }
        }),
    }
}

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    if args.utc_offset.abs() > MAX_OFFSET_MINUTES {
        bail!("--utc-offset is minutes east of UTC, between -{MAX_OFFSET_MINUTES} and {MAX_OFFSET_MINUTES}");
    }
    if let Some(since) = &args.since
        && epoch_secs(since).is_none()
    {
        bail!("--since is a moment such as 2026-12-10T08:00:00Z");
    }
    let workspace = super::workspace(cwd)?;
    // A session can be older than the period: look back as far as either needs.
    let days = args.days.max(1);
    let reach = args.since.as_deref().and_then(epoch_secs).map_or(days, |from| {
        let now = epoch_secs(&brok_core::memory::now_rfc3339()).unwrap_or(from);
        let back = u32::try_from((now - from).max(0) / 86_400 + 2).unwrap_or(u32::MAX);
        back.max(days).min(3_650)
    });
    let enabled = workspace.config().metrics.enabled;
    let events = brok_core::metrics::load(workspace.paths(), reach);
    let in_period: Vec<Event> = {
        let cutoff = epoch_secs(&brok_core::memory::now_rfc3339()).map(|now| now - i64::from(days) * 86_400);
        events
            .iter()
            .filter(|e| cutoff.is_none_or(|cutoff| epoch_secs(&e.at).is_none_or(|at| at >= cutoff)))
            .cloned()
            .collect()
    };
    let mut usage = summarize(&in_period, days, args.utc_offset, args.since.as_deref(), enabled);
    if let Some(since) = &args.since {
        usage.since = summarize(&events, days, args.utc_offset, Some(since), enabled).since;
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&usage)?);
        return Ok(());
    }
    if !enabled {
        ui::warn("metrics are off in this workspace (metrics.enabled in brok.yml)");
    }
    print(&usage);
    Ok(())
}

fn print(usage: &Usage) {
    ui::header(&format!("Tokens, last {} day(s)", usage.days));
    let t = &usage.totals;
    if t.answers == 0 && t.failed == 0 {
        println!("  no answers recorded yet");
        return;
    }
    println!(
        "  {:<9} {} in · {} out · {} of {} answers reported tokens",
        style("total").bold(),
        count(t.input_tokens),
        count(t.output_tokens),
        t.reported,
        t.answers
    );
    if t.context_dropped > 0 {
        println!(
            "  {:<9} {} of {} answers had no workspace context ({} tokens left out): the prompt window was full",
            style("context").bold().yellow(),
            t.context_dropped,
            t.answers,
            count(t.context_dropped_tokens)
        );
    }
    for model in &usage.models {
        let used = if model.reported == 0 {
            "tokens not reported".to_owned()
        } else {
            format!("{} in · {} out", count(model.input_tokens), count(model.output_tokens))
        };
        println!(
            "  {:<9} {}/{} · {} answers · {}",
            "",
            ui::printable(&model.provider),
            ui::printable(&model.model),
            model.answers,
            style(used).dim()
        );
    }
    if let Some(since) = &usage.since {
        println!(
            "  {:<9} {} in · {} out · {} answers",
            style("since").bold(),
            count(since.totals.input_tokens),
            count(since.totals.output_tokens),
            since.totals.answers
        );
    }
}

/// `950`, `1.2k`, `3.4M`.
fn count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}k", n as f64 / 1_000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn answer(at: &str, ms: u64, data: serde_json::Value) -> Event {
        Event {
            at: at.into(),
            kind: "answer".into(),
            ms: Some(ms),
            data: data.as_object().cloned().unwrap_or_default(),
        }
    }

    #[test]
    fn answers_that_lost_their_context_are_counted_and_old_output_is_unchanged() {
        let events = vec![
            answer("2026-12-10T10:00:00Z", 1, json!({ "ok": true, "provider": "p", "model": "m" })),
            answer(
                "2026-12-10T11:00:00Z",
                1,
                json!({ "ok": true, "provider": "p", "model": "m", "context_dropped": true, "context_dropped_tokens": 800, "context_budget_tokens": 0 }),
            ),
            answer(
                "2026-12-10T12:00:00Z",
                1,
                json!({ "ok": true, "provider": "p", "model": "m", "context_dropped": true, "context_dropped_tokens": 200 }),
            ),
        ];
        assert_eq!(context_dropped(&events), (2, 1_000));
        let usage = summarize(&events, 7, 0, None, true);
        assert_eq!((usage.totals.context_dropped, usage.totals.context_dropped_tokens), (2, 1_000));
        let json = serde_json::to_value(&usage).unwrap();
        assert_eq!(json["totals"]["context_dropped"], 2);
        // Nothing was dropped: the fields are not there, so `--json` is what it was.
        let plain = summarize(&events[..1], 7, 0, None, true);
        let json = serde_json::to_value(&plain).unwrap();
        assert!(
            json["totals"].get("context_dropped").is_none() && json["totals"].get("context_dropped_tokens").is_none()
        );
        assert_eq!(context_dropped(&events[..1]), (0, 0));
    }

    #[test]
    fn sums_only_what_providers_reported() {
        let events = vec![
            answer(
                "2026-12-09T10:00:00Z",
                4_000,
                json!({ "ok": true, "provider": "claude", "model": "sonnet", "input_tokens": 1200, "output_tokens": 80 }),
            ),
            answer(
                "2026-12-10T10:00:00Z",
                3_000,
                json!({ "ok": true, "provider": "claude", "model": "sonnet", "input_tokens": 800, "output_tokens": 20 }),
            ),
            answer(
                "2026-12-10T11:00:00Z",
                9_000,
                json!({ "ok": true, "provider": "codex", "model": "cli", "cli": true }),
            ),
            answer("2026-12-10T12:00:00Z", 100, json!({ "ok": false, "input_tokens": 5 })),
            Event { at: "2026-12-10T12:00:00Z".into(), kind: "search".into(), ms: Some(3), data: Default::default() },
        ];
        let usage = summarize(&events, 7, 0, None, true);
        assert_eq!(
            usage.totals,
            Totals { answers: 3, failed: 1, reported: 2, input_tokens: 2000, output_tokens: 100, ..Default::default() },
            "an answer without counts adds nothing, a failed answer is not counted"
        );
        let sonnet = &usage.models[0];
        assert_eq!(
            (sonnet.provider.as_str(), sonnet.answers, sonnet.reported, sonnet.input_tokens),
            ("claude", 2, 2, 2000)
        );
        let cli = usage.models.iter().find(|m| m.provider == "codex").unwrap();
        assert_eq!((cli.answers, cli.reported, cli.cli, cli.ms_total), (1, 0, true, 9_000));
        assert_eq!(usage.daily.iter().map(|d| d.day.as_str()).collect::<Vec<_>>(), ["2026-12-09", "2026-12-10"]);
        assert_eq!(usage.daily[1].totals.input_tokens, 800);
        assert!(!usage.recent[0].ok);
        assert_eq!(usage.recent[0].provider, None, "a failed answer names no model");
        assert_eq!(usage.recent[1].provider.as_deref(), Some("codex"));
        assert_eq!(usage.recent[1].input_tokens, None, "not reported is absent, not 0");
        assert!(usage.since.is_none());
    }

    #[test]
    fn days_follow_the_offset() {
        let events = vec![answer("2026-12-10T01:30:00Z", 1, json!({ "ok": true, "provider": "a", "model": "b" }))];
        assert_eq!(summarize(&events, 7, 0, None, true).daily[0].day, "2026-12-10");
        assert_eq!(
            summarize(&events, 7, -180, None, true).daily[0].day,
            "2026-12-09",
            "01:30 UTC is 22:30 the day before in UTC-3"
        );
        assert_eq!(summarize(&events, 7, 14 * 60, None, true).daily[0].day, "2026-12-10");
    }

    #[test]
    fn since_sums_a_session() {
        let ok = json!({ "ok": true, "provider": "a", "model": "b", "input_tokens": 10, "output_tokens": 1 });
        let events = vec![
            answer("2026-12-10T08:00:00Z", 1, ok.clone()),
            answer("2026-12-10T09:00:00Z", 1, ok.clone()),
            answer("2026-12-10T10:00:00Z", 1, ok),
        ];
        let usage = summarize(&events, 7, 0, Some("2026-12-10T09:00:00Z"), true);
        let since = usage.since.unwrap();
        assert_eq!((since.totals.answers, since.totals.input_tokens), (2, 20));
        assert_eq!(usage.totals.answers, 3);
    }

    #[test]
    fn old_metrics_without_counts_are_answers_without_tokens() {
        let events =
            vec![answer("2026-11-03T10:00:00Z", 5, json!({ "ok": true, "provider": "ollama", "model": "qwen" }))];
        let usage = summarize(&events, 30, 0, None, true);
        assert_eq!((usage.totals.answers, usage.totals.reported, usage.totals.input_tokens), (1, 0, 0));
    }

    #[test]
    fn json_shape() {
        let usage = summarize(&[], 7, 0, None, false);
        let value = serde_json::to_value(&usage).unwrap();
        assert_eq!(value["schema"], 1);
        assert_eq!(value["enabled"], false);
        assert_eq!(value["totals"]["reported"], 0);
        assert!(value.get("since").is_none());
        assert!(value["models"].as_array().unwrap().is_empty());
    }

    #[test]
    fn parses_moments() {
        assert_eq!(epoch_secs("1970-01-02T00:00:01Z"), Some(86_401));
        assert_eq!(epoch_secs("2026-12-10T08:00:00Z"), Some(1_796_889_600));
        assert_eq!(epoch_secs("yesterday"), None);
        assert_eq!(epoch_secs("2026-13-10T08:00:00Z"), None);
        assert_eq!(count(950), "950");
        assert_eq!(count(1_234), "1.2k");
        assert_eq!(count(3_400_000), "3.4M");
    }
}
