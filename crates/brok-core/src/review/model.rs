//! The model analyzer of `brok review --report --with-model`
//! (brokspace/brok#172, ADR 0024 decisions 4 and 8).
//!
//! brok never calls a model itself: the caller sends [`ModelRequest::prompt`]
//! through brok-agent (`agent:ask`) and hands the answer back as a
//! [`ModelOutcome`]. This module decides what may be sent and checks what
//! comes back:
//!
//! - **What is sent** ([`model_request`]): the diff of the files the
//!   deterministic `files` analyzer read, with every line numbered on the new
//!   side, secret-looking values masked, and private key blocks replaced.
//!   Files that hold credentials, binary, generated and large files are left
//!   out, and so is whatever does not fit the prompt budget. Then the review
//!   context (#170), masked again, until its own budget runs out.
//! - **What comes back** ([`parse_model_answer`]): strict JSON. An answer that
//!   is not that JSON is an error of the analyzer, never a finding. Each
//!   finding needs a path that was sent and evidence quoted from the sent
//!   lines of that file; others are rejected and counted. A finding is always
//!   a `hypothesis` with at most `medium` confidence, its rule id is
//!   `model/<rule>`, and [`Report::check_locations`] fits its lines to the diff.
//! - **What a failure leaves** ([`add_model_review`]): the deterministic
//!   findings, untouched. The analyzer is optional: a model that is missing,
//!   slow or wrong makes the run `partial`, never `incomplete`.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::Value;

use super::analyze::clip;
use super::diff::Diff;
use super::report::{
    AnalyzerRun, AnalyzerStatus, Category, Confidence, Finding, FindingKind, Location, Provenance, ProvenanceKind,
    Report, Severity,
};
use crate::fsutil::is_credential_file;
use crate::memory::mask_secrets;

/// Id of the model analyzer, and the first part of its rule ids.
pub const MODEL_ANALYZER: &str = "model";

/// What masks a value in the text sent to a model.
const MASK: &str = "[secret]";

/// Characters of a title, an explanation and an evidence quote in the report.
const MAX_TITLE_CHARS: usize = 160;
const MAX_EXPLANATION_CHARS: usize = 1_000;
const MAX_EVIDENCE_CHARS: usize = 300;

/// The bounds of what is sent to a model and taken back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelLimits {
    /// The whole prompt, in characters. brok-agent refuses prompts over
    /// 16,000 characters.
    pub max_prompt_chars: usize,
    /// The review context in the prompt, in characters.
    pub max_context_chars: usize,
    /// Findings taken from one answer; the rest are rejected.
    pub max_findings: usize,
}

impl Default for ModelLimits {
    fn default() -> Self {
        Self { max_prompt_chars: 14_000, max_context_chars: 3_000, max_findings: 20 }
    }
}

/// A file of the diff that is not sent, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    /// Its path in the report.
    pub path: String,
    /// Why it is not sent.
    pub reason: String,
}

/// What a model is asked: the prompt and an account of what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRequest {
    /// The text to send through `agent:ask`, nothing else.
    pub prompt: String,
    /// Files whose diff is in the prompt, in the order of the diff.
    pub sent: Vec<String>,
    /// Files of the diff that are not in the prompt.
    pub left_out: Vec<LeftOut>,
    /// The last file sent was cut short by the budget.
    pub truncated: bool,
    /// Secret-looking values and private key lines masked.
    pub masked: usize,
    /// Review context items in the prompt.
    pub context_items: usize,
    /// The text of every line sent, per file: evidence must quote it.
    sent_lines: BTreeMap<String, Vec<String>>,
}

impl ModelRequest {
    /// Whether there is anything to ask about.
    pub fn is_empty(&self) -> bool {
        self.sent.is_empty()
    }
}

/// What became of the request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelOutcome {
    /// The model answered: the text and who answered it.
    Answered(ModelAnswer),
    /// Nothing was sent: there is nothing the model may read.
    Skipped(String),
    /// No model can be asked here (none configured, no agent), and what to do.
    Unavailable(String),
    /// It was asked and did not answer usefully (an error, a timeout).
    Failed(String),
}

/// A model's answer, as brok-agent reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelAnswer {
    /// The whole answer text.
    pub text: String,
    /// The provider's name in `llm.providers`.
    pub provider: String,
    /// The model's name.
    pub model: String,
    /// Whether the provider runs on this machine.
    pub local: bool,
}

/// What [`parse_model_answer`] took from an answer.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedAnswer {
    /// Findings that passed every check, before [`Report::check_locations`].
    pub findings: Vec<Finding>,
    /// Why each other finding of the answer was rejected.
    pub rejected: Vec<String>,
}

/// What to send a model about this change: the diff of the files `report`
/// says were analyzed, numbered and masked, and the report's context, within
/// `limits`. `diff_text` is the `git diff` output `diff` was parsed from.
pub fn model_request(diff_text: &str, diff: &Diff, report: &Report, limits: &ModelLimits) -> ModelRequest {
    let sections = split_files(diff_text);
    let mut request = ModelRequest {
        prompt: String::new(),
        sent: Vec::new(),
        left_out: Vec::new(),
        truncated: false,
        masked: 0,
        context_items: 0,
        sent_lines: BTreeMap::new(),
    };
    // The parser and the split read the same text; if they ever disagree,
    // nothing is sent rather than a file under another file's name.
    if sections.len() != diff.files.len() || report.files.len() != diff.files.len() {
        request.left_out = diff
            .files
            .iter()
            .map(|f| LeftOut { path: f.path.clone(), reason: "the diff could not be split by file".into() })
            .collect();
        return request;
    }

    // Headings, the context's note and the truncation note.
    let fixed = PREAMBLE.len() + INSTRUCTIONS.len() + 400;
    let mut budget = limits.max_prompt_chars.saturating_sub(fixed);
    let mut diff_part = String::new();
    for ((file, entry), section) in diff.files.iter().zip(&report.files).zip(&sections) {
        let leave = |reason: &str| LeftOut { path: file.path.clone(), reason: reason.into() };
        if is_credential_file(&file.path) || file.old_path.as_deref().is_some_and(is_credential_file) {
            request.left_out.push(leave("holds credentials"));
            continue;
        }
        if !entry.analyzed {
            request.left_out.push(leave(entry.reason.as_deref().unwrap_or("not analyzed")));
            continue;
        }
        if file.binary || file.hunks.is_empty() && file.removed.is_empty() {
            request.left_out.push(leave("no text change"));
            continue;
        }
        if budget == 0 {
            request.left_out.push(leave("over the prompt budget"));
            continue;
        }
        let rendered = render_file(section);
        let chars = rendered.text.chars().count();
        let text = if chars <= budget {
            rendered.text
        } else if request.sent.is_empty() {
            // The first file is cut rather than nothing sent at all.
            request.truncated = true;
            cut_at_line(&rendered.text, budget)
        } else {
            request.left_out.push(leave("over the prompt budget"));
            continue;
        };
        budget = budget.saturating_sub(text.chars().count());
        if request.truncated {
            budget = 0;
        }
        request.masked += rendered.masked;
        request.sent.push(file.path.clone());
        request.sent_lines.insert(file.path.clone(), rendered.lines);
        diff_part.push_str(&text);
    }

    let mut context_part = String::new();
    if let Some(context) = &report.context {
        let room = budget.min(limits.max_context_chars);
        for item in context.items.iter().filter(|i| !i.in_diff && !is_credential_file(&i.location.path)) {
            let lines = match (item.location.start_line, item.location.end_line) {
                (Some(start), Some(end)) => format!(":{start}-{end}"),
                (Some(start), None) => format!(":{start}"),
                _ => String::new(),
            };
            let kind = serde_json::to_value(item.kind).ok().and_then(|v| v.as_str().map(str::to_owned));
            let excerpt = mask_secrets(&item.excerpt);
            request.masked += count_masks(&excerpt).saturating_sub(count_masks(&item.excerpt));
            let block = format!(
                "{} of `{}` in {}{lines}:\n```\n{}\n```\n",
                kind.as_deref().unwrap_or("other"),
                item.symbol,
                item.location.path,
                excerpt.trim_end()
            );
            if context_part.chars().count() + block.chars().count() > room {
                break;
            }
            context_part.push_str(&block);
            request.context_items += 1;
        }
    }

    if request.sent.is_empty() {
        return request;
    }
    let mut prompt = String::from(PREAMBLE);
    prompt.push_str("\n\n## Diff\n\n```diff\n");
    prompt.push_str(&diff_part);
    prompt.push_str("```\n");
    if request.truncated {
        prompt.push_str("\nThe diff was cut short to fit; review only what you see.\n");
    }
    if !context_part.is_empty() {
        prompt.push_str(
            "\n## Code around the change\n\nFound by the names of the changed symbols, so some of it may be \
             about another symbol with the same name. Do not report problems in it.\n\n",
        );
        prompt.push_str(&context_part);
    }
    prompt.push('\n');
    prompt.push_str(INSTRUCTIONS);
    request.prompt = prompt;
    request
}

const PREAMBLE: &str = "Review this code change for defects. Each line of the diff starts with its line number in \
the new version of the file (blank for removed lines), then `+` for an added line, `-` for a removed one or a \
space for an unchanged one. Values that looked like secrets are replaced by [secret].";

const INSTRUCTIONS: &str = r#"## Task

Find real defects that the added or changed lines (`+`) bring: wrong results, crashes, off-by-one errors, missing or inverted checks, errors that are ignored, input used unsafely (SQL, shell, paths, HTML), resources not released. Do not report style, naming, formatting, missing tests, missing comments, or secrets: other checks cover those. When you are not sure a defect is real, leave it out. A change without defects gets no findings, and that is a good answer.

Answer with one JSON object and nothing else: no prose, no code fence. Exactly this shape:

{"findings": [{"rule": "off-by-one", "path": "src/page.rs", "start_line": 12, "end_line": 12, "category": "correctness", "severity": "error", "confidence": "medium", "title": "Loop reads one item past the end", "explanation": "The range includes len, so items[len] panics.", "evidence": "for i in 0..=items.len() {"}]}

- rule: a short name for the kind of defect, lowercase words joined by `-`.
- path: the file as written in the diff header (`b/` left off).
- start_line, end_line: line numbers shown in the diff for the lines with the defect.
- category: correctness, security, performance, maintainability or other.
- severity: error (must be fixed), warning (should be fixed) or note.
- confidence: low or medium.
- evidence: the code of the defective line, copied exactly from the diff, without its line number and `+`.

With no defects, answer {"findings": []}."#;

/// One file of a diff, numbered and masked for a model.
struct Rendered {
    text: String,
    /// The text of every content line, for checking evidence.
    lines: Vec<String>,
    masked: usize,
}

/// The `diff --git` sections of `text`, each with its lines.
fn split_files(text: &str) -> Vec<Vec<&str>> {
    let mut sections: Vec<Vec<&str>> = Vec::new();
    for line in text.lines() {
        if line.starts_with("diff --git ") {
            sections.push(vec![line]);
        } else if let Some(section) = sections.last_mut() {
            section.push(line);
        }
    }
    sections
}

fn render_file(section: &[&str]) -> Rendered {
    let mut out = Rendered { text: String::new(), lines: Vec::new(), masked: 0 };
    let mut new_line: Option<u32> = None;
    let mut in_key = false;
    for &line in section {
        if let Some(range) = line.strip_prefix("@@ ") {
            new_line = range
                .split(' ')
                .find_map(|part| part.strip_prefix('+'))
                .and_then(|n| n.split(',').next())
                .and_then(|n| n.parse().ok());
            in_key = false;
            out.text.push_str(&mask_secrets(line));
            out.text.push('\n');
            continue;
        }
        let Some(start) = new_line else {
            // Headers. The blob ids of `index` lines say nothing to a reviewer.
            if !line.starts_with("index ") {
                out.text.push_str(&mask_secrets(line));
                out.text.push('\n');
            }
            continue;
        };
        let (marker, content) = match line.chars().next() {
            Some(c @ ('+' | '-' | ' ')) => (c, &line[1..]),
            Some('\\') => {
                // `\ No newline at end of file`
                out.text.push_str(line);
                out.text.push('\n');
                continue;
            }
            _ => (' ', line),
        };
        let masked = if content.contains("PRIVATE KEY-----") {
            in_key = content.contains("-----BEGIN ") && !content.contains("-----END ");
            out.masked += 1;
            "[secret: private key]".to_owned()
        } else if in_key {
            out.masked += 1;
            MASK.to_owned()
        } else {
            let masked = mask_secrets(content);
            out.masked += count_masks(&masked).saturating_sub(count_masks(content));
            masked
        };
        let number = if marker == '-' {
            "     ".to_owned()
        } else {
            new_line = Some(start + 1);
            format!("{start:>5}")
        };
        out.text.push_str(&format!("{number} {marker}{masked}\n"));
        out.lines.push(masked);
    }
    out
}

fn count_masks(text: &str) -> usize {
    text.matches(MASK).count()
}

/// The longest start of `text` of at most `max` characters that ends at a line end.
fn cut_at_line(text: &str, max: usize) -> String {
    let end = text.char_indices().nth(max).map_or(text.len(), |(at, _)| at);
    let cut = text[..end].rfind('\n').map_or(0, |at| at + 1);
    text[..cut].to_owned()
}

/// The findings of a model's `answer` to `request`, checked against what was
/// sent. `provenance` is put on each.
///
/// # Errors
///
/// When the answer is not the JSON object asked for: the analyzer failed.
pub fn parse_model_answer(
    answer: &str,
    request: &ModelRequest,
    provenance: &Provenance,
    limits: &ModelLimits,
) -> Result<ParsedAnswer, String> {
    let json = json_object(answer)
        .ok_or_else(|| format!("the model did not answer with the JSON asked for (it began: {:?})", preview(answer)))?;
    let value: Value = serde_json::from_str(json)
        .map_err(|e| format!("the model's answer is not valid JSON ({e}); it began: {:?}", preview(answer)))?;
    let Some(items) = value.get("findings").and_then(Value::as_array) else {
        return Err(format!("the model's answer has no `findings` list (it began: {:?})", preview(answer)));
    };
    let mut parsed = ParsedAnswer { findings: Vec::new(), rejected: Vec::new() };
    let mut seen = BTreeSet::new();
    for (i, item) in items.iter().enumerate() {
        if parsed.findings.len() == limits.max_findings {
            parsed.rejected.push(format!("finding {i}: over the limit of {} findings", limits.max_findings));
            continue;
        }
        match finding(item, request, provenance) {
            Ok(f) if seen.insert(f.fingerprint.clone()) => parsed.findings.push(f),
            Ok(_) => parsed.rejected.push(format!("finding {i}: the same as an earlier one")),
            Err(why) => parsed.rejected.push(format!("finding {i}: {why}")),
        }
    }
    Ok(parsed)
}

/// What the model is asked to write for each finding.
#[derive(Deserialize)]
struct Answered {
    #[serde(default)]
    rule: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    start_line: Option<Value>,
    #[serde(default)]
    end_line: Option<Value>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    severity: Option<String>,
    #[serde(default)]
    confidence: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    explanation: Option<String>,
    #[serde(default)]
    evidence: Option<Value>,
}

fn finding(item: &Value, request: &ModelRequest, provenance: &Provenance) -> Result<Finding, String> {
    let answered: Answered = serde_json::from_value(item.clone()).map_err(|e| format!("not a finding ({e})"))?;
    let path = answered.path.as_deref().map(str::trim).unwrap_or_default();
    let path = [path, path.strip_prefix("b/").unwrap_or(path), path.strip_prefix("./").unwrap_or(path)]
        .into_iter()
        .find(|p| request.sent_lines.contains_key(*p))
        .ok_or_else(|| format!("{:?} is not a file that was sent", preview(path)))?;
    let rule = rule_name(answered.rule.as_deref().unwrap_or_default()).ok_or("no rule name")?;
    let severity = match lower(&answered.severity).as_str() {
        "error" | "critical" | "high" | "blocker" => Severity::Error,
        "warning" | "warn" | "medium" | "major" => Severity::Warning,
        "note" | "info" | "low" | "minor" | "suggestion" => Severity::Note,
        other => return Err(format!("unknown severity {:?}", preview(other))),
    };
    // A model's finding is never checked exactly: `high` is for rules.
    let confidence = match lower(&answered.confidence).as_str() {
        "low" => Confidence::Low,
        "" | "medium" | "high" => Confidence::Medium,
        other => return Err(format!("unknown confidence {:?}", preview(other))),
    };
    let category = match lower(&answered.category).as_str() {
        "correctness" | "bug" | "logic" => Category::Correctness,
        "security" => Category::Security,
        "performance" => Category::Performance,
        "maintainability" => Category::Maintainability,
        "testing" => Category::Testing,
        "style" => Category::Style,
        _ => Category::Other,
    };
    let quotes: Vec<String> = match &answered.evidence {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    let lines = &request.sent_lines[path];
    let evidence: Vec<String> = quotes
        .iter()
        .filter(|q| quoted(q, lines))
        .map(|q| clip(&mask_secrets(&one_line(q)), MAX_EVIDENCE_CHARS))
        .collect();
    if evidence.is_empty() {
        return Err(if quotes.iter().all(|q| q.trim().is_empty()) {
            "no evidence".into()
        } else {
            format!("its evidence is not a line of {path} as sent")
        });
    }
    let explanation = text(answered.explanation.as_deref().unwrap_or_default(), MAX_EXPLANATION_CHARS);
    let mut title = text(answered.title.as_deref().unwrap_or_default(), MAX_TITLE_CHARS);
    if title.is_empty() {
        title = text(explanation.split(". ").next().unwrap_or_default(), MAX_TITLE_CHARS);
    }
    if title.is_empty() {
        return Err("no title or explanation".into());
    }
    let (start, end) = (line_number(answered.start_line.as_ref()), line_number(answered.end_line.as_ref()));
    let (start_line, end_line) = match (start, end) {
        (Some(s), Some(e)) if e >= s => (Some(s), Some(e)),
        (Some(s), Some(_) | None) => (Some(s), Some(s)),
        (None, _) => (None, None),
    };
    let rule_id = format!("{MODEL_ANALYZER}/{rule}");
    Ok(Finding {
        fingerprint: Finding::fingerprint_of(&rule_id, path, &evidence),
        rule_id,
        category,
        severity,
        confidence,
        kind: FindingKind::Hypothesis,
        title,
        explanation: if explanation.is_empty() { "The model gave no explanation.".into() } else { explanation },
        remediation: None,
        location: Location { path: path.to_owned(), start_line, end_line },
        location_adjusted: false,
        evidence,
        provenance: provenance.clone(),
        suppression: None,
        related: Vec::new(),
    })
}

/// The JSON object in an answer: the whole text, or the part between the
/// first `{` and the last `}` (small models add a fence or a sentence).
fn json_object(answer: &str) -> Option<&str> {
    let start = answer.find('{')?;
    let end = answer.rfind('}')?;
    (start < end).then(|| &answer[start..=end])
}

fn preview(text: &str) -> String {
    clip(&mask_secrets(&one_line(text.trim())), 80)
}

fn lower(value: &Option<String>) -> String {
    value.as_deref().unwrap_or_default().trim().to_ascii_lowercase()
}

/// `model/<rule>`'s second part: lowercase letters, digits and `-`.
fn rule_name(rule: &str) -> Option<String> {
    let rule = rule.trim().to_ascii_lowercase();
    let rule = rule.strip_prefix("model/").unwrap_or(&rule);
    let mut name = String::new();
    for c in rule.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            name.push(c);
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_end_matches('-');
    (!name.is_empty()).then(|| clip(name, 60).trim_end_matches(['-', '.']).to_owned())
}

fn line_number(value: Option<&Value>) -> Option<u32> {
    match value? {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0),
        Value::String(s) => s.trim().parse().ok().filter(|&n| n > 0),
        _ => None,
    }
}

/// Model text for the report: one line of spaces between words, no control
/// characters, secrets masked, cut to `max` characters.
fn text(value: &str, max: usize) -> String {
    clip(mask_secrets(&one_line(value)).trim(), max)
}

fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()).collect()
}

/// Whether `quote` is text of the sent `lines`: every non-empty line of it,
/// with spaces collapsed, is part of one sent line (a line number or a
/// leading `+` or `-` copied with it is allowed).
fn quoted(quote: &str, lines: &[String]) -> bool {
    let sent: Vec<String> = lines.iter().map(|l| one_line(l)).collect();
    let mut any = false;
    for part in quote.lines().map(one_line).filter(|p| !p.is_empty()) {
        let bare = part.trim_start_matches(|c: char| c.is_ascii_digit()).trim_start();
        let candidates = [part.as_str(), bare, bare.strip_prefix(['+', '-']).unwrap_or(bare).trim_start()];
        let found = candidates
            .iter()
            .filter(|c| c.chars().filter(|c| !c.is_whitespace()).count() >= 3)
            .any(|c| sent.iter().any(|line| line.contains(*c)));
        if !found {
            return false;
        }
        any = true;
    }
    any
}

/// Adds the model analyzer to `report`: its findings when it answered, its
/// status and message either way. The deterministic findings stay as they
/// are; the run is at worst `partial`.
pub fn add_model_review(
    report: &mut Report,
    diff: &Diff,
    request: &ModelRequest,
    outcome: ModelOutcome,
    duration_ms: u64,
    limits: &ModelLimits,
) {
    let (status, message) = match outcome {
        ModelOutcome::Skipped(message) => (AnalyzerStatus::Skipped, Some(message)),
        ModelOutcome::Unavailable(message) => (AnalyzerStatus::Unavailable, Some(message)),
        ModelOutcome::Failed(message) => (AnalyzerStatus::Failed, Some(message)),
        ModelOutcome::Answered(answer) => {
            let provenance = Provenance {
                analyzer: MODEL_ANALYZER.into(),
                kind: if answer.local { ProvenanceKind::LocalModel } else { ProvenanceKind::HostedModel },
                model: Some(name(&answer.model)),
                provider: Some(name(&answer.provider)),
            };
            match parse_model_answer(&answer.text, request, &provenance, limits) {
                Err(message) => (AnalyzerStatus::Failed, Some(message)),
                Ok(parsed) => {
                    let mut notes = Vec::new();
                    let partly = request.left_out.iter().filter(|l| l.reason == "over the prompt budget").count();
                    if request.truncated || partly > 0 {
                        notes.push(format!(
                            "the diff did not fit the prompt: {partly} file(s) not sent{}",
                            if request.truncated { ", and the first one cut short" } else { "" }
                        ));
                    }
                    if !parsed.rejected.is_empty() {
                        notes.push(format!(
                            "{} finding(s) of the answer rejected ({})",
                            parsed.rejected.len(),
                            clip(&parsed.rejected.join("; "), 300)
                        ));
                    }
                    report.findings.extend(parsed.findings);
                    (AnalyzerStatus::Ran, (!notes.is_empty()).then(|| notes.join("; ")))
                }
            }
        }
    };
    report.analyzers.retain(|a| a.id != MODEL_ANALYZER);
    report.analyzers.push(AnalyzerRun {
        id: MODEL_ANALYZER.into(),
        required: false,
        status,
        message: message.map(|m| clip(&mask_secrets(&one_line(&m)), 600)),
        duration_ms,
    });
    report.check_locations(diff);
    report.status = Report::status_of(&report.analyzers, report.files.iter().all(|f| f.analyzed));
}

/// A provider or model name for the report: never a URL or a key.
fn name(value: &str) -> String {
    let value = one_line(value);
    let value = if value.contains("://") { "unnamed".to_owned() } else { mask_secrets(&value) };
    clip(&value, 100)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::{Options, Source, Target, TargetKind, analyze};

    const DIFF: &str = concat!(
        "diff --git a/src/page.rs b/src/page.rs\n",
        "index 1111111..2222222 100644\n",
        "--- a/src/page.rs\n",
        "+++ b/src/page.rs\n",
        "@@ -1,4 +1,5 @@\n",
        " pub fn page(items: &[u32], n: usize) -> Vec<u32> {\n",
        "-    items[..n].to_vec()\n",
        "+    let token = \"hunter2hunter2\";\n",
        "+    (0..=n.min(items.len())).map(|i| items[i]).collect()\n",
        " }\n",
        " \n",
        "diff --git a/.env b/.env\n",
        "new file mode 100644\n",
        "--- /dev/null\n",
        "+++ b/.env\n",
        "@@ -0,0 +1 @@\n",
        "+API_KEY=zebra-credential-value\n",
        "diff --git a/keys/dev.txt b/keys/dev.txt\n",
        "new file mode 100644\n",
        "--- /dev/null\n",
        "+++ b/keys/dev.txt\n",
        "@@ -0,0 +1,3 @@\n",
        "+-----BEGIN RSA PRIVATE KEY-----\n",
        "+MIIBOgIBAAJBAKzebrakeymaterial\n",
        "+-----END RSA PRIVATE KEY-----\n",
    );

    fn report(text: &str) -> (Diff, Report) {
        let diff = Diff::parse(text).unwrap();
        let target = Target { kind: TargetKind::Staged, base: None, head: None, repository: None, pull_request: None };
        // The files are not on disk: only the diff is read.
        let source = Source::WorkingTree(std::env::temp_dir().join("brok-model-review-test-missing"));
        let report = analyze(&diff, &source, target, Options::default());
        (diff, report)
    }

    fn provenance(local: bool) -> Provenance {
        Provenance {
            analyzer: MODEL_ANALYZER.into(),
            kind: if local { ProvenanceKind::LocalModel } else { ProvenanceKind::HostedModel },
            model: Some("m".into()),
            provider: Some("p".into()),
        }
    }

    #[test]
    fn credential_files_and_secrets_are_never_in_the_prompt() {
        let (diff, report) = report(DIFF);
        let request = model_request(DIFF, &diff, &report, &ModelLimits::default());
        assert_eq!(request.sent, ["src/page.rs", "keys/dev.txt"]);
        assert_eq!(request.left_out, [LeftOut { path: ".env".into(), reason: "holds credentials".into() }]);
        for secret in ["zebra", "hunter2", "API_KEY"] {
            assert!(!request.prompt.contains(secret), "{secret} sent:\n{}", request.prompt);
        }
        assert!(request.prompt.contains("[secret: private key]"));
        assert_eq!(request.masked, 4, "the token, and the three lines of the key");
        // Numbered on the new side, removed lines without a number.
        assert!(request.prompt.contains("    1  pub fn page("), "{}", request.prompt);
        assert!(request.prompt.contains("      -    items[..n].to_vec()"));
        assert!(request.prompt.contains("    3 +    (0..=n.min(items.len()))"));
        assert!(!request.prompt.contains("index 1111111"));
        assert!(request.prompt.ends_with(r#"With no defects, answer {"findings": []}."#));
    }

    #[test]
    fn the_budget_bounds_the_prompt() {
        let big: String = (0..2_000).map(|i| format!("+let value_{i} = {i};\n")).collect();
        let text = format!(
            "diff --git a/a.rs b/a.rs\nnew file mode 100644\n--- /dev/null\n+++ b/a.rs\n@@ -0,0 +1,2000 @@\n{big}\
             diff --git a/b.rs b/b.rs\nnew file mode 100644\n--- /dev/null\n+++ b/b.rs\n@@ -0,0 +1 @@\n+fn b() {{}}\n"
        );
        let (diff, report) = report(&text);
        let limits = ModelLimits::default();
        let request = model_request(&text, &diff, &report, &limits);
        assert!(request.prompt.chars().count() <= limits.max_prompt_chars, "{}", request.prompt.len());
        assert!(request.truncated);
        assert_eq!(request.sent, ["a.rs"]);
        assert_eq!(request.left_out, [LeftOut { path: "b.rs".into(), reason: "over the prompt budget".into() }]);
        assert!(request.prompt.contains("cut short"));
    }

    #[test]
    fn a_valid_answer_becomes_hypotheses_fitted_to_the_diff() {
        let (diff, mut report) = report(DIFF);
        let request = model_request(DIFF, &diff, &report, &ModelLimits::default());
        let answer = r#"Here you go:
```json
{"findings": [
 {"rule": "Off by one", "path": "b/src/page.rs", "start_line": 3, "end_line": 3, "category": "correctness",
  "severity": "error", "confidence": "high", "title": "Reads past the end",
  "explanation": "0..=len reads items[len].", "evidence": "3 +    (0..=n.min(items.len())).map(|i| items[i]).collect()"},
 {"rule": "far-away", "path": "src/page.rs", "start_line": 40, "category": "performance", "severity": "note",
  "title": "Somewhere else", "evidence": "pub fn page(items: &[u32], n: usize) -> Vec<u32> {"},
 {"rule": "made-up", "path": "src/page.rs", "start_line": 2, "severity": "warning", "title": "Invented",
  "evidence": "unsafe { transmute(x) }"},
 {"rule": "other-file", "path": "src/other.rs", "start_line": 1, "severity": "error", "title": "Not sent",
  "evidence": "pub fn page"},
 {"rule": "env", "path": ".env", "severity": "error", "title": "Not sent either", "evidence": "API_KEY"},
 {"rule": "no-evidence", "path": "src/page.rs", "start_line": 3, "severity": "error", "title": "Nothing quoted"}
]}
```"#;
        let deterministic = report.findings.clone();
        let outcome = ModelOutcome::Answered(ModelAnswer {
            text: answer.into(),
            provider: "ollama".into(),
            model: "qwen2.5-coder:7b".into(),
            local: true,
        });
        add_model_review(&mut report, &diff, &request, outcome, 5, &ModelLimits::default());
        report.validate().unwrap();
        let model: Vec<&Finding> = report.findings.iter().filter(|f| f.kind == FindingKind::Hypothesis).collect();
        assert_eq!(model.len(), 2, "{model:#?}");
        let found = model.iter().find(|f| f.rule_id == "model/off-by-one").unwrap();
        assert_eq!((found.location.start_line, found.location.end_line), (Some(3), Some(3)));
        assert_eq!(found.confidence, Confidence::Medium, "never high");
        assert_eq!(found.severity, Severity::Error);
        assert_eq!(found.provenance, provenance(true).with_names("qwen2.5-coder:7b", "ollama"));
        let moved = model.iter().find(|f| f.rule_id == "model/far-away").unwrap();
        assert!(moved.location_adjusted && moved.location.start_line.is_none(), "outside the hunk: about the file");
        for f in &deterministic {
            assert!(report.findings.contains(f), "deterministic findings stay");
        }
        let run = report.analyzers.iter().find(|a| a.id == "model").unwrap();
        assert_eq!(run.status, AnalyzerStatus::Ran);
        assert!(!run.required);
        assert!(run.message.as_deref().unwrap().contains("4 finding(s) of the answer rejected"), "{run:?}");
        // A hypothesis never fails the run unless asked to.
        assert_eq!(report.exit_code(Severity::Error), 1, "the credential file still fails it");
    }

    #[test]
    fn a_malformed_answer_fails_the_analyzer_and_keeps_the_rest() {
        let clean = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-fn a() {}\n+fn a() { b() }\n";
        for answer in ["I found no issues.", "{\"issues\": []}", "{\"findings\": [ {\"rule\": "] {
            let (diff, mut report) = report(clean);
            let before = report.findings.clone();
            let request = model_request(clean, &diff, &report, &ModelLimits::default());
            let outcome = ModelOutcome::Answered(ModelAnswer {
                text: answer.into(),
                provider: "hosted".into(),
                model: "m".into(),
                local: false,
            });
            add_model_review(&mut report, &diff, &request, outcome, 1, &ModelLimits::default());
            let run = report.analyzers.iter().find(|a| a.id == "model").unwrap();
            assert_eq!(run.status, AnalyzerStatus::Failed, "{answer}");
            assert_eq!(report.findings, before);
            assert_eq!(report.status, crate::review::RunStatus::Partial, "optional: partial, not incomplete");
            assert_eq!(report.exit_code(Severity::Note), 1, "the tests note");
        }
    }

    #[test]
    fn an_empty_answer_is_a_clean_run_and_hosted_provenance_is_kept() {
        let clean = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-fn a() {}\n+fn a() { b() }\n";
        let (diff, mut report) = report(clean);
        let request = model_request(clean, &diff, &report, &ModelLimits::default());
        let parsed = parse_model_answer(r#"{"findings": []}"#, &request, &provenance(false), &ModelLimits::default());
        assert_eq!(parsed.unwrap().findings, []);
        let text = r#"{"findings":[{"rule":"x","path":"a.rs","start_line":1,"severity":"warning","title":"t","evidence":"fn a() { b() }"}]}"#;
        let outcome = ModelOutcome::Answered(ModelAnswer {
            text: text.into(),
            provider: "https://api.example.com/v1".into(),
            model: "big".into(),
            local: false,
        });
        add_model_review(&mut report, &diff, &request, outcome, 1, &ModelLimits::default());
        let f = report.findings.iter().find(|f| f.kind == FindingKind::Hypothesis).unwrap();
        assert_eq!(f.provenance.kind, ProvenanceKind::HostedModel);
        assert_eq!(f.provenance.provider.as_deref(), Some("unnamed"), "never a URL");
        assert_eq!(report.exit_code(Severity::Warning), 0, "a hypothesis does not fail the run");
        assert_eq!(report.exit_code_with(Severity::Warning, true), 1, "unless asked to");
    }

    #[test]
    fn rule_names_are_made_valid() {
        assert_eq!(rule_name("Off By One").as_deref(), Some("off-by-one"));
        assert_eq!(rule_name("model/sql_injection").as_deref(), Some("sql-injection"));
        assert_eq!(rule_name("  ---  ").as_deref(), None);
    }

    impl Provenance {
        fn with_names(mut self, model: &str, provider: &str) -> Self {
            self.model = Some(model.into());
            self.provider = Some(provider.into());
            self
        }
    }
}
