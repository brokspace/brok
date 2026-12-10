//! The report for people (Markdown) and for code scanning tools (SARIF
//! 2.1.0). Both are mappings of the same [`Report`], never a second
//! contract: what they leave out is in the JSON.
//!
//! Every string of a report may come from the reviewed change (file names,
//! evidence, a check's output), so the Markdown escapes it and puts code in
//! fences longer than any run of backticks it holds.

use serde_json::{Value, json};

use super::report::{
    AnalyzerRun, AnalyzerStatus, Confidence, ContextBasis, ContextStatus, Finding, FindingKind, Report, ReviewContext,
    RunStatus, Severity, SuppressionSource, TargetKind, VerificationResult,
};

/// The report as Markdown, for a terminal, a file or a pull request comment.
pub fn to_markdown(report: &Report) -> String {
    let mut out = String::from("# brok review\n\n");
    out.push_str(&format!("- **Reviewed:** {}\n", target(report)));
    out.push_str(&format!("- **Status:** {}\n", status(report.status)));
    let counts = &report.summary.findings;
    out.push_str(&format!(
        "- **Findings:** {} {}, {} {}, {} {}\n",
        counts.error,
        plural(counts.error, "error", "errors"),
        counts.warning,
        plural(counts.warning, "warning", "warnings"),
        counts.note,
        plural(counts.note, "note", "notes"),
    ));
    let quiet = report.findings.iter().filter(|f| f.suppression.is_some()).count();
    if quiet > 0 {
        out.push_str(&format!("- **Accepted:** {quiet} suppressed, kept below and counted nowhere\n"));
    }
    if report.dropped_findings > 0 {
        out.push_str(&format!("- **Left out:** {} about files outside the diff\n", report.dropped_findings));
    }
    out.push('\n');

    if !report.findings.is_empty() {
        out.push_str("## Findings\n\n");
        for finding in &report.findings {
            write_finding(&mut out, finding);
        }
    }

    if let Some(checks) = &report.verification {
        out.push_str(&format!("## Checks: profile {}\n\n", code(&checks.profile)));
        let result = match checks.result {
            VerificationResult::Passed => "passed",
            VerificationResult::Partial => "passed, some steps skipped",
            VerificationResult::Failed => "**failed**",
            VerificationResult::Incomplete => "**incomplete**",
            VerificationResult::Other => "other",
        };
        out.push_str(&format!("Result: {result}{}\n\n", if checks.approved { "" } else { " (not approved)" }));
        out.push_str("| Step | Required | Status |\n|---|---|---|\n");
        for step in &checks.steps {
            let exit = step.exit_code.map(|c| format!(", exit code {c}")).unwrap_or_default();
            let timed_out = if step.timed_out { ", ran out of time" } else { "" };
            out.push_str(&format!(
                "| {} | {} | {}{exit}{timed_out} |\n",
                cell(&step.name),
                yes_no(step.required),
                cell(&step.status)
            ));
        }
        out.push('\n');
        for step in checks.steps.iter().filter(|s| s.status == "failed" && !s.output.trim().is_empty()) {
            out.push_str(&format!("Output of {}:\n\n{}\n", code(&step.name), fenced(step.output.trim_end())));
        }
    }

    if let Some(context) = &report.context {
        write_context(&mut out, context);
    }

    out.push_str("## Analyzers\n\n| Analyzer | Required | Status | Message |\n|---|---|---|---|\n");
    for analyzer in &report.analyzers {
        write_analyzer(&mut out, analyzer);
    }
    out.push('\n');

    if !report.files.is_empty() {
        out.push_str("## Files\n\n| File | Change | Lines | Analyzed | Symbols |\n|---|---|---|---|---|\n");
        for file in &report.files {
            let name = match &file.old_path {
                Some(old) => format!("{} (from {})", code(&file.path), code(old)),
                None => code(&file.path),
            };
            let analyzed = match (&file.analyzed, &file.reason) {
                (true, _) => "yes".to_owned(),
                (false, Some(reason)) => format!("no: {}", cell(reason)),
                (false, None) => "no".to_owned(),
            };
            let symbols = file.symbols.iter().map(|s| code(s)).collect::<Vec<_>>().join(", ");
            out.push_str(&format!(
                "| {name} | {} | +{} -{} | {analyzed} | {symbols} |\n",
                cell(&enum_text(&file.change)),
                file.additions,
                file.deletions
            ));
        }
        out.push('\n');
    }
    out.push_str(&format!(
        "Deterministic review by brok {}: no model, nothing left this machine.\n",
        text(&report.tool.version)
    ));
    out
}

fn write_finding(out: &mut String, finding: &Finding) {
    let place = match (finding.location.start_line, finding.location.end_line) {
        (Some(start), Some(end)) if end != start => format!("{}:{start}-{end}", finding.location.path),
        (Some(start), _) => format!("{}:{start}", finding.location.path),
        _ => finding.location.path.clone(),
    };
    let kind = match finding.kind {
        FindingKind::Observed => "observed",
        FindingKind::Hypothesis => "hypothesis",
    };
    out.push_str(&format!(
        "### {} {}\n\n{} in {}: {} confidence, {kind}.\n\n{}\n\n",
        severity_word(finding.severity),
        text(&finding.title),
        code(&finding.rule_id),
        code(&place),
        confidence_word(finding.confidence),
        text(&finding.explanation)
    ));
    if let Some(suppression) = &finding.suppression {
        let source = match suppression.source {
            SuppressionSource::Config => "brok.yml",
            SuppressionSource::Inline => "a comment in the code",
            SuppressionSource::Baseline => "the baseline",
            SuppressionSource::Other => "elsewhere",
        };
        let reason = suppression.reason.as_deref().map(|r| format!(": {}", text(r))).unwrap_or_default();
        out.push_str(&format!("Suppressed in {source}{reason}.\n\n"));
    }
    out.push_str(&format!("{}\n", fenced(&finding.evidence.join("\n"))));
    if let Some(remediation) = &finding.remediation {
        out.push_str(&format!("**What to do:** {}\n\n", text(remediation)));
    }
}

/// The context as a table, without excerpts: they are in the JSON.
fn write_context(out: &mut String, context: &ReviewContext) {
    let status = match context.status {
        ContextStatus::Complete => "complete",
        ContextStatus::Partial => "**partial**",
        ContextStatus::Unavailable => "**unavailable**",
        ContextStatus::Other => "other",
    };
    let basis = match context.basis {
        ContextBasis::WorkingTree => "the index of the working tree",
        ContextBasis::Base => "the index of the working tree, not the reviewed side",
        ContextBasis::Other => "other",
    };
    out.push_str(&format!(
        "## Context\n\nFrom {basis}: {status}, {} {}{}. References and tests are found by name: approximate.\n\n",
        context.items.len(),
        plural(u32::try_from(context.items.len()).unwrap_or(u32::MAX), "item", "items"),
        if context.omitted > 0 { format!(", {} left out by the limits", context.omitted) } else { String::new() },
    ));
    for note in &context.notes {
        out.push_str(&format!("- {}\n", text(note)));
    }
    if !context.notes.is_empty() {
        out.push('\n');
    }
    if !context.items.is_empty() {
        out.push_str("| Symbol | Kind | Where | In |\n|---|---|---|---|\n");
        for item in &context.items {
            let place = match (item.location.start_line, item.location.end_line) {
                (Some(start), Some(end)) if end != start => format!("{}:{start}-{end}", item.location.path),
                (Some(start), _) => format!("{}:{start}", item.location.path),
                _ => item.location.path.clone(),
            };
            out.push_str(&format!(
                "| {} | {} | {} | {} |\n",
                code(&item.symbol),
                cell(&enum_text(&item.kind)),
                code(&place),
                item.enclosing.as_deref().map(code).unwrap_or_default()
            ));
        }
        out.push('\n');
    }
}

fn write_analyzer(out: &mut String, analyzer: &AnalyzerRun) {
    let status = match analyzer.status {
        AnalyzerStatus::Ran => "ran",
        AnalyzerStatus::Skipped => "skipped: nothing for it",
        AnalyzerStatus::Unavailable => "**unavailable**",
        AnalyzerStatus::Failed => "**failed**",
        AnalyzerStatus::Other => "other",
    };
    out.push_str(&format!(
        "| {} | {} | {status} | {} |\n",
        code(&analyzer.id),
        yes_no(analyzer.required),
        analyzer.message.as_deref().map(cell).unwrap_or_default()
    ));
}

fn target(report: &Report) -> String {
    let short = |id: &Option<String>| id.as_deref().map(|id| code(&id[..id.len().min(12)]));
    let base = short(&report.target.base);
    let head = short(&report.target.head);
    let mut what = match (report.target.kind, base, head) {
        (TargetKind::Range, Some(base), Some(head)) => format!("{base}...{head}"),
        (TargetKind::Staged, Some(base), _) => format!("staged changes on {base}"),
        (TargetKind::Staged, None, _) => "staged changes (no commits yet)".to_owned(),
        (TargetKind::WorkingTree, Some(base), _) => format!("uncommitted changes on {base}"),
        _ => "changes".to_owned(),
    };
    if let Some(repository) = &report.target.repository {
        what.push_str(&format!(" in {}", code(repository)));
    }
    if let Some(number) = report.target.pull_request {
        what.push_str(&format!(", pull request #{number}"));
    }
    what
}

fn status(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Complete => "complete: every analyzer ran on every file",
        RunStatus::Partial => "partial: some files were not analyzed or an optional analyzer did not run",
        RunStatus::Incomplete => {
            "**incomplete**: a required analyzer did not run, so no finding does not mean nothing is wrong"
        }
        RunStatus::Other => "other",
    }
}

fn severity_word(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "Error:",
        Severity::Warning => "Warning:",
        Severity::Note => "Note:",
    }
}

fn confidence_word(confidence: Confidence) -> &'static str {
    match confidence {
        Confidence::High => "high",
        Confidence::Medium => "medium",
        Confidence::Low => "low",
    }
}

fn plural(n: u32, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn enum_text<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

/// `value` as Markdown text: characters that format, link or embed HTML are
/// escaped (with `[` escaped, no link or image can start), line breaks become
/// spaces, and nothing mentions anyone or refers to an issue.
fn text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in unlinked(value).chars() {
        match c {
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|' | '~' | '&' => {
                out.push('\\');
                out.push(c);
            }
            '\n' | '\r' => out.push(' '),
            c if c.is_control() => out.push_str(&c.escape_unicode().to_string()),
            c => out.push(c),
        }
    }
    out
}

/// Invisible, and no line break: GitHub links nothing across it.
const JOINER: char = '\u{2060}';

/// `value` with a [`JOINER`] wherever GitHub would otherwise read a mention, a
/// reference or math, which it does after decoding any escape: after `@`,
/// `#` and `GH-`, before the number of an issue, pull request or discussion
/// URL, and around `$`. The PR review publisher does the same.
fn unlinked(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for (at, c) in value.char_indices() {
        let end = at + c.len_utf8();
        let numbered = |words: &[&str]| {
            value[end..].starts_with(|next: char| next.is_ascii_digit())
                && words.iter().any(|word| {
                    let before = &value.as_bytes()[..end];
                    before.len() >= word.len()
                        && before[before.len() - word.len()..].eq_ignore_ascii_case(word.as_bytes())
                })
        };
        if c == '$' {
            out.push(JOINER);
        }
        out.push(c);
        let breaks = match c {
            '@' | '#' | '$' => true,
            '-' => numbered(&["gh-"]),
            '/' => numbered(&["issues/", "pull/", "discussions/"]),
            _ => false,
        };
        if breaks {
            out.push(JOINER);
        }
    }
    out
}

/// [`text`] for a table cell.
fn cell(value: &str) -> String {
    text(value)
}

/// `value` as inline code: backticks become `'`, since they cannot be escaped
/// inside a code span, and `|` is escaped for tables.
fn code(value: &str) -> String {
    let clean: String = value
        .chars()
        .map(|c| match c {
            '`' => '\'',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    format!("`{}`", clean.replace('|', "\\|"))
}

/// `value` in a fenced block whose fence is longer than any run of backticks
/// in it.
fn fenced(value: &str) -> String {
    let longest = value.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}text\n{value}\n{fence}\n")
}

/// The report as a SARIF 2.1.0 log with one run: rules from the findings'
/// rule ids, results with their locations and fingerprints, and the
/// analyzers that did not run as notifications.
pub fn to_sarif(report: &Report) -> Value {
    let mut rules: Vec<&Finding> = Vec::new();
    for finding in &report.findings {
        if !rules.iter().any(|r| r.rule_id == finding.rule_id) {
            rules.push(finding);
        }
    }
    let rule_values: Vec<Value> = rules
        .iter()
        .map(|f| {
            json!({
                "id": f.rule_id,
                "shortDescription": { "text": f.title },
                "defaultConfiguration": { "level": level(f.severity) },
                "properties": { "category": enum_text(&f.category) },
            })
        })
        .collect();
    let results: Vec<Value> = report
        .findings
        .iter()
        .map(|f| {
            let mut region = serde_json::Map::new();
            if let Some(start) = f.location.start_line {
                region.insert("startLine".into(), json!(start));
                region.insert("endLine".into(), json!(f.location.end_line.unwrap_or(start)));
            }
            let mut physical = json!({ "artifactLocation": { "uri": uri(&f.location.path), "uriBaseId": "SRCROOT" } });
            if !region.is_empty() {
                physical["region"] = Value::Object(region);
            }
            let mut message = f.title.clone();
            if !f.explanation.is_empty() {
                message = format!("{message}. {}", f.explanation);
            }
            let mut result = json!({
                "ruleId": f.rule_id,
                "ruleIndex": rules.iter().position(|r| r.rule_id == f.rule_id).unwrap_or(0),
                "level": level(f.severity),
                "message": { "text": message },
                "locations": [{ "physicalLocation": physical }],
                "partialFingerprints": { "brokFingerprint/v1": f.fingerprint },
                "properties": {
                    "confidence": confidence_word(f.confidence),
                    "kind": if f.kind == FindingKind::Observed { "observed" } else { "hypothesis" },
                    "evidence": f.evidence,
                },
            });
            if let Some(suppression) = &f.suppression {
                let kind = if suppression.source == SuppressionSource::Inline { "inSource" } else { "external" };
                let mut entry = json!({ "kind": kind });
                if let Some(reason) = &suppression.reason {
                    entry["justification"] = json!(reason);
                }
                result["suppressions"] = json!([entry]);
            }
            result
        })
        .collect();
    let mut notifications: Vec<Value> = report
        .analyzers
        .iter()
        .filter(|a| matches!(a.status, AnalyzerStatus::Unavailable | AnalyzerStatus::Failed))
        .map(|a| {
            json!({
                "level": if a.required { "error" } else { "warning" },
                "message": { "text": format!("{} {}: {}", a.id, enum_text(&a.status), a.message.as_deref().unwrap_or("no reason given")) },
                "descriptor": { "id": a.id },
            })
        })
        .collect();
    if let Some(checks) = &report.verification {
        for step in checks.steps.iter().filter(|s| s.status == "failed") {
            notifications.push(json!({
                "level": if step.required { "error" } else { "warning" },
                "message": { "text": format!("check `{}` of profile `{}` failed", step.name, checks.profile) },
                "descriptor": { "id": "verify" },
            }));
        }
    }
    let mut properties = json!({ "status": enum_text(&report.status) });
    for (key, value) in [("base", &report.target.base), ("head", &report.target.head)] {
        if let Some(id) = value {
            properties[key] = json!(id);
        }
    }
    json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": { "driver": {
                "name": report.tool.name,
                "version": report.tool.version,
                "informationUri": "https://github.com/brokspace/brok",
                "rules": rule_values,
            }},
            "invocations": [{
                "executionSuccessful": report.status != RunStatus::Incomplete,
                "toolExecutionNotifications": notifications,
            }],
            "originalUriBaseIds": { "SRCROOT": { "description": { "text": "The root of the reviewed repository." } } },
            "results": results,
            "properties": properties,
        }],
    })
}

fn level(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Note => "note",
    }
}

/// A relative path as a URI reference: every byte outside the unreserved
/// set and `/` percent-encoded.
fn uri(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_cannot_be_broken_out_of() {
        assert_eq!(text("a *b* [c](d) <img>\nx|y"), "a \\*b\\* \\[c\\](d) \\<img\\> x\\|y");
        assert_eq!(code("a`b|c"), "`a'b\\|c`");
        assert!(fenced("x ``` y").starts_with("````text\n"));
        assert!(fenced("plain").starts_with("```text\n"));
    }

    #[test]
    fn markdown_mentions_and_references_nothing() {
        for (value, escaped) in [
            ("@octocat", "@\u{2060}octocat"),
            ("a@example.com", "a@\u{2060}example.com"),
            ("#1 o/r#2", "\\#\u{2060}1 o/r\\#\u{2060}2"),
            ("GH-3 gh-4", "GH-\u{2060}3 gh-\u{2060}4"),
            ("github.com/o/r/Issues/5", "github.com/o/r/Issues/\u{2060}5"),
            ("//x/o/r/pull/6 discussions/7", "//x/o/r/pull/\u{2060}6 discussions/\u{2060}7"),
            ("$x$", "\u{2060}$\u{2060}x\u{2060}$\u{2060}"),
            // Nothing to link: left as it is, non-ASCII included.
            ("é-1 src/2024/a.rs gh-x", "é-1 src/2024/a.rs gh-x"),
        ] {
            assert_eq!(text(value), escaped, "{value}");
        }
    }

    #[test]
    fn a_baseline_suppression_stays_visible_in_every_format() {
        let json =
            include_str!("../../tests/fixtures/review/valid/suppressed.json").replace("\"config\"", "\"baseline\"");
        let report = Report::from_json(&json).unwrap();
        let markdown = to_markdown(&report);
        assert!(markdown.contains("- **Accepted:** 1 suppressed"), "{markdown}");
        assert!(markdown.contains("Suppressed in the baseline: test fixture."), "{markdown}");
        let sarif = to_sarif(&report);
        let results = sarif["runs"][0]["results"].as_array().unwrap();
        assert_eq!(results.len(), report.findings.len(), "suppressed findings are results too");
        let quiet: Vec<_> = results.iter().filter(|r| r.get("suppressions").is_some()).collect();
        assert_eq!(quiet.len(), 1);
        assert_eq!(quiet[0]["suppressions"][0]["kind"], "external");
        assert_eq!(quiet[0]["suppressions"][0]["justification"], "test fixture");
    }

    #[test]
    fn uris_are_percent_encoded() {
        assert_eq!(uri("src/a b/café.rs"), "src/a%20b/caf%C3%A9.rs");
        assert_eq!(uri("dir/file-1_2.~x"), "dir/file-1_2.~x");
    }
}
