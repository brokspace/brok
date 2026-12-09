//! Run and step events of an answer (brok#152).
//!
//! Every answer a user asks for (`brok ask`, `brok skill run`) is a run: it
//! is announced on the bus as `brok:run.event`, with
//! the shape of brok-agent's `agent:run.event`, so a client follows the
//! answers of the CLI and the named runs of the agent the same way. With
//! `--json --events v1`, the `step` events also go to stdout. Answers brok
//! asks for itself and only collects (`Output::Silent`: commit messages, git
//! help) are not announced.
//!
//! Events carry names, labels, states and durations only: never the
//! question, context or answer. Error text is masked.

use std::io::Write;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use brok_core::memory::mask_secrets;
use brok_sdk::payload::AskRequest;
use brok_sdk::{BrokClient, Event, Topic};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::cmd::ask::Output;

/// Where run and step events of the CLI are published.
pub const RUN_EVENT_TOPIC: &str = "brok:run.event";
/// The step that searches the index.
pub const SEARCH_STEP: &str = "search";
/// The step that says what became of the Context Pack of an answer.
pub const PACK_STEP: &str = "pack";
/// The step that calls the model (through the agent or an agent CLI).
pub const MODEL_STEP: &str = "model";
/// Longest error text in an event, in characters.
const MAX_ERROR_CHARS: usize = 300;

/// What a step does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    /// Reads from the workspace or its index.
    Read,
    /// Talks to a model or another service.
    Network,
}

impl StepKind {
    fn as_str(self) -> &'static str {
        match self {
            StepKind::Read => "read",
            StepKind::Network => "network",
        }
    }
}

/// What happened to a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunChange {
    /// Started.
    Started,
    /// Answered.
    Finished,
    /// Ended with an error.
    Failed,
}

impl RunChange {
    fn event(self) -> &'static str {
        match self {
            RunChange::Started => "started",
            RunChange::Finished => "finished",
            RunChange::Failed => "failed",
        }
    }

    fn state(self) -> &'static str {
        match self {
            RunChange::Started => "running",
            RunChange::Finished => "done",
            RunChange::Failed => "failed",
        }
    }
}

/// A step that started and has not ended yet.
#[must_use = "end the step"]
pub struct OpenStep {
    id: &'static str,
    kind: StepKind,
    label: String,
    started: Instant,
}

/// Publishes the events of one answer.
pub struct RunTracker<'a> {
    client: &'a BrokClient,
    output: Output,
    id: Uuid,
    name: String,
    created_at_ms: u64,
    ended_at_ms: Option<u64>,
    step: Option<Value>,
}

impl<'a> RunTracker<'a> {
    /// A run named after the Quick Skill it follows, or `ask`.
    pub fn new(client: &'a BrokClient, output: Output, request: &AskRequest) -> Self {
        let name = request.skill.as_ref().map_or_else(|| "ask".to_owned(), |skill| skill.name.clone());
        Self { client, output, id: Uuid::new_v4(), name, created_at_ms: now_ms(), ended_at_ms: None, step: None }
    }

    /// Where the answer goes.
    pub fn output(&self) -> Output {
        self.output
    }

    /// Announces a change of the run on the bus.
    pub async fn run(&mut self, change: RunChange, error: Option<&anyhow::Error>) {
        if change != RunChange::Started {
            self.ended_at_ms = Some(now_ms());
        }
        let event = run_event(self, change, error.map(error_text).as_deref());
        self.publish(event).await;
        if change != RunChange::Started && self.output != Output::Silent {
            // `publish` only queues the event, and the command exits right
            // after the answer: one round trip on the same connection sends
            // what is queued before it.
            let flush = crate::daemon::DaemonStatus {};
            let _ = self
                .client
                .call::<_, crate::daemon::DaemonStatusReply>(&flush, std::time::Duration::from_secs(2))
                .await;
        }
    }

    /// Starts a step.
    pub async fn start(&mut self, id: &'static str, kind: StepKind, label: &str) -> OpenStep {
        let step = OpenStep { id, kind, label: label.to_owned(), started: Instant::now() };
        self.emit_step(step_event(&step, "running", None, None)).await;
        step
    }

    /// Ends a step, failed when `error` is set.
    pub async fn end(&mut self, step: OpenStep, error: Option<&anyhow::Error>) {
        let duration = u64::try_from(step.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let state = if error.is_some() { "failed" } else { "done" };
        self.emit_step(step_event(&step, state, Some(duration), error.map(error_text).as_deref())).await;
    }

    async fn emit_step(&mut self, step: Value) {
        if self.output == Output::JsonEvents {
            let mut stdout = std::io::stdout().lock();
            let mut line = step.clone();
            line["type"] = json!("step");
            // A closed stdout ends the answer elsewhere; events are best effort.
            let _ = writeln!(stdout, "{line}").and_then(|()| stdout.flush());
        }
        let mut event = step.clone();
        event["type"] = json!("step");
        event["run_id"] = json!(self.id);
        self.step = Some(step);
        self.publish(event).await;
    }

    async fn publish(&self, payload: Value) {
        if self.output == Output::Silent {
            return;
        }
        // Best effort: no subscriber, or a bus that went away, never fails an answer.
        if let Ok(topic) = Topic::new(RUN_EVENT_TOPIC) {
            let _ = self.client.publish(Event::new(topic, payload)).await;
        }
    }
}

/// `{id, kind, label, state, duration_ms?, detail?}`, without `type`.
fn step_event(step: &OpenStep, state: &str, duration_ms: Option<u64>, detail: Option<&str>) -> Value {
    let mut event = json!({ "id": step.id, "kind": step.kind.as_str(), "label": step.label, "state": state });
    if let Some(ms) = duration_ms {
        event["duration_ms"] = json!(ms);
    }
    if let Some(detail) = detail {
        event["detail"] = json!(detail);
    }
    event
}

/// `{type: "run", event, run: {id, name, state, created_at_ms, started_at_ms, ended_at_ms?, step?, error?}}`.
fn run_event(tracker: &RunTracker<'_>, change: RunChange, error: Option<&str>) -> Value {
    let mut run = json!({
        "id": tracker.id, "name": tracker.name, "state": change.state(),
        "created_at_ms": tracker.created_at_ms, "started_at_ms": tracker.created_at_ms,
    });
    if let Some(ended) = tracker.ended_at_ms {
        run["ended_at_ms"] = json!(ended);
    }
    if let Some(step) = &tracker.step {
        let mut step = step.clone();
        // The error is in `run.error` already.
        if let Some(step) = step.as_object_mut() {
            step.remove("detail");
        }
        run["step"] = step;
    }
    if let Some(error) = error {
        run["error"] = json!(error);
    }
    json!({ "type": "run", "event": change.event(), "run": run })
}

/// The error, masked and cut short.
fn error_text(error: &anyhow::Error) -> String {
    mask_secrets(&format!("{error:#}")).chars().take(MAX_ERROR_CHARS).collect()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(id: &'static str) -> OpenStep {
        OpenStep { id, kind: StepKind::Read, label: "Search the workspace index".into(), started: Instant::now() }
    }

    #[test]
    fn a_step_event_has_the_v1_fields() {
        let running = step_event(&step(SEARCH_STEP), "running", None, None);
        assert_eq!(
            running,
            json!({ "id": "search", "kind": "read", "label": "Search the workspace index", "state": "running" })
        );
        let done = step_event(&step(SEARCH_STEP), "done", Some(12), None);
        assert_eq!(done["duration_ms"], 12);
        assert!(done.get("detail").is_none());
    }

    #[test]
    fn errors_in_events_are_masked_and_bounded() {
        let secret = "sk-abcdefghijklmnopqrstuvwxyz123456";
        let error = anyhow::anyhow!("401 for key {secret}: {}", "x".repeat(1000));
        let text = error_text(&error);
        assert!(!text.contains("abcdefghij"), "{text}");
        assert_eq!(text.chars().count(), MAX_ERROR_CHARS);
        let failed = step_event(&step(MODEL_STEP), "failed", Some(5), Some(&text));
        assert!(!failed.to_string().contains("abcdefghij"));
    }

    #[test]
    fn run_changes_map_to_the_agent_run_states() {
        assert_eq!((RunChange::Started.event(), RunChange::Started.state()), ("started", "running"));
        assert_eq!((RunChange::Finished.event(), RunChange::Finished.state()), ("finished", "done"));
        assert_eq!((RunChange::Failed.event(), RunChange::Failed.state()), ("failed", "failed"));
    }
}
