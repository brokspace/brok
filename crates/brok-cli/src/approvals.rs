//! `tool` and `approval_required` events of an answer (brok#152).
//!
//! An agent that wants to run a tool which changes files says so first, as a
//! reply on [`TOOL_TOPIC`] to the `ask` request: `{id, name, input_summary,
//! writes: [{path, change, diff?}]}`. brok never runs the tool itself; it
//! decides and answers on [`APPROVAL_TOPIC`] with `{id, decision, reason?}`.
//!
//! Writes are off unless the caller asked for them with `--json --events v1
//! --allow-writes`. Then brok prints a `tool` and an `approval_required`
//! event and waits for one line on stdin,
//! `{"type":"approval","id":...,"decision":"approve"|"reject"}`. Anything
//! else (invalid JSON, another id, end of input, no answer within
//! [`APPROVAL_TIMEOUT`]) is a rejection. A decision is final: a second request
//! with the same id is rejected without asking.
//!
//! Paths must be workspace-relative (no absolute path, no `..`): a request
//! that names anything else is rejected without asking. Secrets are masked in
//! the summary and the diff, and the diff is cut to [`MAX_DIFF_CHARS`].

use std::collections::HashSet;
use std::path::{Component, Path};
use std::time::Duration;

use brok_core::memory::mask_secrets;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// Topic of the agent's reply asking to run a tool that writes.
pub const TOOL_TOPIC: &str = "agent:ask.tool";
/// Where brok publishes the decision.
pub const APPROVAL_TOPIC: &str = "brok:ask.approval";
/// How long brok waits for an answer before it rejects.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);
/// Longest diff in an event, in characters.
pub const MAX_DIFF_CHARS: usize = 8_000;
/// Longest summary, name or id in an event, in characters.
const MAX_TEXT_CHARS: usize = 300;
/// Most files one tool request may name.
const MAX_WRITES: usize = 50;

/// What a write does to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Change {
    Create,
    Modify,
    Delete,
}

impl Change {
    fn as_str(self) -> &'static str {
        match self {
            Change::Create => "create",
            Change::Modify => "modify",
            Change::Delete => "delete",
        }
    }
}

/// One file a tool would change.
#[derive(Debug, Clone, Deserialize)]
pub struct FileWrite {
    pub path: String,
    pub change: Change,
    #[serde(default)]
    pub diff: Option<String>,
}

/// What the agent asks to run.
#[derive(Debug, Clone, Deserialize)]
pub struct ToolRequest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub input_summary: String,
    #[serde(default)]
    pub writes: Vec<FileWrite>,
}

/// The answer to a tool request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Approve,
    /// Rejected, with a stable reason code.
    Reject(&'static str),
}

impl Decision {
    /// `{type: "approval_resolved", id, decision, reason?}` for stdout, and
    /// without `type` for the bus.
    pub fn event(&self, id: &str) -> Value {
        match self {
            Decision::Approve => json!({ "id": id, "decision": "approve" }),
            Decision::Reject(reason) => json!({ "id": id, "decision": "reject", "reason": reason }),
        }
    }
}

/// Checks a request and makes it safe to show: masked, bounded, and only
/// workspace-relative paths. `Err` holds the reason it is rejected without
/// asking.
pub fn sanitize(mut request: ToolRequest) -> Result<ToolRequest, &'static str> {
    if request.id.is_empty() || request.id.chars().count() > MAX_TEXT_CHARS {
        return Err("invalid_request");
    }
    if request.writes.is_empty() {
        return Err("no_writes");
    }
    if request.writes.len() > MAX_WRITES {
        return Err("too_many_writes");
    }
    request.name = bounded(&mask_secrets(&request.name), MAX_TEXT_CHARS);
    request.input_summary = bounded(&mask_secrets(&request.input_summary), MAX_TEXT_CHARS);
    for write in &mut request.writes {
        if !workspace_relative(&write.path) {
            return Err("outside_workspace");
        }
        write.path = write.path.replace('\\', "/");
        write.diff = write.diff.as_deref().map(|diff| bounded(&mask_secrets(diff), MAX_DIFF_CHARS));
    }
    Ok(request)
}

/// A relative path that stays inside the folder it is relative to.
fn workspace_relative(path: &str) -> bool {
    let path = path.replace('\\', "/");
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains(':')
        && Path::new(&path).components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

fn bounded(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max).collect();
    cut.push('…');
    cut
}

/// `{type: "tool", id, name, input_summary, writes: [{path, change, diff?}]}`.
pub fn tool_event(request: &ToolRequest) -> Value {
    let writes: Vec<Value> = request
        .writes
        .iter()
        .map(|w| {
            let mut write = json!({ "path": w.path, "change": w.change.as_str() });
            if let Some(diff) = &w.diff {
                write["diff"] = json!(diff);
            }
            write
        })
        .collect();
    json!({ "type": "tool", "id": request.id, "name": request.name, "input_summary": request.input_summary, "writes": writes })
}

/// `{type: "approval_required", id, step_id, summary, preview?}`.
pub fn approval_event(request: &ToolRequest) -> Value {
    let files = request.writes.iter().map(|w| format!("{} {}", w.change.as_str(), w.path)).collect::<Vec<_>>();
    let summary = bounded(&format!("{}: {}", request.name, files.join(", ")), MAX_TEXT_CHARS);
    let preview: Vec<&str> = request.writes.iter().filter_map(|w| w.diff.as_deref()).collect();
    let mut event = json!({ "type": "approval_required", "id": request.id, "step_id": request.id, "summary": summary });
    if !preview.is_empty() {
        event["preview"] = json!(bounded(&preview.join("\n"), MAX_DIFF_CHARS));
    }
    event
}

/// The decision a line on stdin gives for `id`: only an exact approval of
/// that id approves.
pub fn parse_decision(line: &str, id: &str) -> Decision {
    #[derive(Deserialize)]
    struct Answer {
        #[serde(rename = "type")]
        kind: String,
        id: String,
        decision: String,
    }
    match serde_json::from_str::<Answer>(line.trim()) {
        Ok(answer) if answer.kind != "approval" => Decision::Reject("invalid_answer"),
        Ok(answer) if answer.id != id => Decision::Reject("wrong_id"),
        Ok(answer) if answer.decision == "approve" => Decision::Approve,
        Ok(answer) if answer.decision == "reject" => Decision::Reject("rejected"),
        _ => Decision::Reject("invalid_answer"),
    }
}

/// Lines from stdin, read on a thread only once the first approval is asked
/// for, so a run that never asks never touches stdin.
pub struct Approvals {
    allowed: bool,
    lines: Option<mpsc::Receiver<String>>,
    decided: HashSet<String>,
    timeout: Duration,
}

impl Approvals {
    /// `allowed` is `--allow-writes`.
    pub fn new(allowed: bool) -> Self {
        Self { allowed, lines: None, decided: HashSet::new(), timeout: APPROVAL_TIMEOUT }
    }

    #[cfg(test)]
    fn with_lines(lines: mpsc::Receiver<String>, timeout: Duration) -> Self {
        Self { allowed: true, lines: Some(lines), decided: HashSet::new(), timeout }
    }

    /// Whether the user is asked at all.
    pub fn allowed(&self) -> bool {
        self.allowed
    }

    /// First decision for `id`: a second request with an id already decided
    /// is rejected (`already_decided`) without asking.
    pub fn first_time(&mut self, id: &str) -> bool {
        self.decided.insert(id.to_owned())
    }

    /// Waits for the answer on stdin.
    pub async fn ask(&mut self, id: &str) -> Decision {
        let lines = self.lines.get_or_insert_with(stdin_lines);
        match tokio::time::timeout(self.timeout, lines.recv()).await {
            Ok(Some(line)) => parse_decision(&line, id),
            Ok(None) => Decision::Reject("end_of_input"),
            Err(_) => Decision::Reject("timeout"),
        }
    }
}

fn stdin_lines() -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel(4);
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut line = String::new();
        loop {
            line.clear();
            match std::io::BufRead::read_line(&mut stdin.lock(), &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.blocking_send(line.clone()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(path: &str, diff: Option<&str>) -> ToolRequest {
        ToolRequest {
            id: "t1".into(),
            name: "edit_file".into(),
            input_summary: "set api_key=sk-abcdefghijklmnopqrstuvwxyz123456".into(),
            writes: vec![FileWrite { path: path.into(), change: Change::Modify, diff: diff.map(Into::into) }],
        }
    }

    #[test]
    fn paths_must_stay_in_the_workspace() {
        for path in ["/etc/passwd", "../x", "a/../../x", "C:\\x", "", "a\\..\\..\\x"] {
            assert_eq!(sanitize(request(path, None)).unwrap_err(), "outside_workspace", "{path}");
        }
        assert_eq!(sanitize(request("src/./main.rs", None)).unwrap().writes[0].path, "src/./main.rs");
        let mut empty = request("a", None);
        empty.writes.clear();
        assert_eq!(sanitize(empty).unwrap_err(), "no_writes");
    }

    #[test]
    fn secrets_are_masked_and_diffs_bounded() {
        let secret = "sk-abcdefghijklmnopqrstuvwxyz123456";
        let long = format!("+token = \"{secret}\"\n{}", "x".repeat(MAX_DIFF_CHARS * 2));
        let clean = sanitize(request("src/a.rs", Some(&long))).unwrap();
        for event in [tool_event(&clean), approval_event(&clean)] {
            let text = event.to_string();
            assert!(!text.contains(secret), "{text}");
        }
        assert!(clean.writes[0].diff.as_ref().unwrap().chars().count() <= MAX_DIFF_CHARS + 1);
        assert_eq!(tool_event(&clean)["writes"][0]["change"], "modify");
        assert_eq!(approval_event(&clean)["step_id"], "t1");
    }

    #[test]
    fn only_an_exact_approval_approves() {
        assert_eq!(parse_decision(r#"{"type":"approval","id":"t1","decision":"approve"}"#, "t1"), Decision::Approve);
        assert_eq!(
            parse_decision(r#"{"type":"approval","id":"t1","decision":"reject"}"#, "t1"),
            Decision::Reject("rejected")
        );
        assert_eq!(
            parse_decision(r#"{"type":"approval","id":"t2","decision":"approve"}"#, "t1"),
            Decision::Reject("wrong_id")
        );
        for line in [
            "approve",
            "",
            r#"{"type":"x","id":"t1","decision":"approve"}"#,
            r#"{"type":"approval","id":"t1","decision":"yes"}"#,
        ] {
            assert_ne!(parse_decision(line, "t1"), Decision::Approve, "{line}");
        }
    }

    #[tokio::test]
    async fn approve_reject_timeout_and_end_of_input() {
        let (tx, rx) = mpsc::channel(4);
        let mut approvals = Approvals::with_lines(rx, Duration::from_millis(50));
        tx.send(r#"{"type":"approval","id":"a","decision":"approve"}"#.into()).await.unwrap();
        assert_eq!(approvals.ask("a").await, Decision::Approve);
        tx.send(r#"{"type":"approval","id":"b","decision":"reject"}"#.into()).await.unwrap();
        assert_eq!(approvals.ask("b").await, Decision::Reject("rejected"));
        assert_eq!(approvals.ask("c").await, Decision::Reject("timeout"));
        drop(tx);
        assert_eq!(approvals.ask("d").await, Decision::Reject("end_of_input"));
    }

    #[test]
    fn a_decision_is_final() {
        let mut approvals = Approvals::new(true);
        assert!(approvals.first_time("a"));
        assert!(!approvals.first_time("a"));
        assert!(!Approvals::new(false).allowed());
    }
}
