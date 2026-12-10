//! The review evaluation corpus (brokspace/brok#176): small synthetic changes
//! with the findings a careful reviewer expects, scored against what
//! `brok review --report` finds.
//!
//! Every case is a base and a head, committed to a fresh repository and
//! reviewed as CI does: the base checked out (and indexed, for the context
//! cases), the head read from git objects with `--head`. The score is
//! precision and recall per rule (and per kind of fact: files not analyzed,
//! symbols, context items), never the number of findings. The run fails when
//! a score drops below the thresholds in `corpus.json`, when a case that must
//! not find something does, when a finding points outside the diff, or when a
//! secret of a case shows up in the report.
//!
//! Model findings (`hypothesis`) are scored against the seeded defects of the
//! corpus by [`score_hypotheses`]. No model runs here: the measured run is a
//! manual, ignored test (`with_extra_args`), see
//! `docs/pr-intelligence/evaluation.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Instant;

use brok_core::review::{ContextKind, ContextStatus, Finding, FindingKind, Report};
use serde::{Deserialize, Serialize};

/// Lines a model finding may be off by and still match a seeded defect.
const LINE_TOLERANCE: u32 = 3;

// ---------------------------------------------------------------------------
// The corpus format (version 1).

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Corpus {
    version: u32,
    #[allow(dead_code)]
    note: String,
    /// Minimum scores per rule or fact, written before tuning on the corpus.
    thresholds: BTreeMap<String, Threshold>,
    /// What a model run must reach to be worth a budget (brokspace/brok#172).
    model: ModelCriteria,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Threshold {
    precision: f64,
    recall: f64,
    /// Share of the matched findings at the expected line (rules only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    location: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ModelCriteria {
    #[allow(dead_code)]
    #[serde(default)]
    note: String,
    min_precision: f64,
    min_recall: f64,
    min_location: f64,
    max_clean_case_fp_rate: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    description: String,
    /// Languages of the changed files, `none` for data and docs.
    languages: Vec<String>,
    /// `positive`, `guard`, `known-limit`, `regression`, `defect` and the
    /// analyzer or language it is about.
    #[serde(default)]
    tags: Vec<String>,
    /// Issues or pull requests a regression case guards.
    #[serde(default)]
    refs: Vec<String>,
    /// Where it comes from and under what licence.
    provenance: String,
    base: BTreeMap<String, Content>,
    /// Files of the head that differ from the base; `null` deletes one.
    head: BTreeMap<String, Option<Content>>,
    /// Findings of the base that its committed baseline accepts, made with
    /// `brok review baseline init`, as a maintainer would.
    #[serde(default)]
    baseline: Option<Accept>,
    /// The same for the head: a change that accepts its own findings.
    #[serde(default)]
    head_baseline: Option<Accept>,
    expect: Expect,
}

/// Findings to accept in a baseline, by file and line of the revision it is made from.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Accept {
    accept: Vec<Place>,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Place {
    path: String,
    line: u32,
}

/// The content of a file.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Content {
    /// Lines, each ended by `\n`.
    Lines(Vec<String>),
    /// Exactly this text.
    Text(String),
    /// Bytes, in hex: binary files.
    Hex { hex: String },
    /// `prefix`, then `line` repeated `times`: large files.
    Repeat {
        #[serde(default)]
        prefix: Vec<String>,
        line: String,
        times: usize,
    },
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Expect {
    /// Every observed finding a careful reviewer wants, and no other. Those
    /// accepted by a baseline are in `suppressed` instead.
    #[serde(default)]
    findings: Vec<ExpectedFinding>,
    /// Every finding the base's baseline accepts (`suppression.source: baseline`),
    /// and no other: they must stay in the report and count nowhere.
    #[serde(default)]
    suppressed: Vec<ExpectedFinding>,
    /// What became of the `baseline` analyzer: `ran`, `failed` or `absent` [default].
    #[serde(default)]
    baseline_analyzer: Option<String>,
    /// The exit code of `brok review --report`, when it is part of the case.
    #[serde(default)]
    exit_code: Option<i32>,
    /// Rule id prefixes (`secrets/`, or `*` for any) that must not be found:
    /// a hit fails the run whatever the thresholds.
    #[serde(default)]
    must_not_find: Vec<String>,
    /// Every file that must not be analyzed, and why (a part of `reason`).
    #[serde(default)]
    not_analyzed: Vec<NotAnalyzed>,
    /// The symbols of these files, all of them.
    #[serde(default)]
    symbols: BTreeMap<String, Vec<String>>,
    /// Every context item, by kind and path. Present: the base is indexed.
    #[serde(default)]
    context: Option<Vec<ExpectedItem>>,
    /// Defects a reviewer should point out that no rule can find: what a
    /// model is measured on.
    #[serde(default)]
    hypotheses: Vec<Defect>,
    /// Text that must never appear in the report (besides the fake secrets).
    #[serde(default)]
    never_in_report: Vec<String>,
    /// Why a score is not perfect here: a known false positive or negative.
    #[serde(default)]
    known: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedFinding {
    rule_id: String,
    path: String,
    /// The line on the new side, `null` for a finding about the file.
    line: Option<u32>,
    severity: Option<String>,
    confidence: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NotAnalyzed {
    path: String,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedItem {
    kind: String,
    path: String,
}

/// A seeded defect: what a model finding (`hypothesis`) should point at.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Defect {
    #[allow(dead_code)]
    id: String,
    path: String,
    /// First and last line on the new side; `null` when it is about the file.
    lines: Option<[u32; 2]>,
    category: String,
    #[allow(dead_code)]
    description: String,
}

// ---------------------------------------------------------------------------
// Fake secrets. Built here from pieces so that no file of the repository
// holds a value in a provider's format (secret scanning, push protection).

fn fake(name: &str) -> Option<(String, bool)> {
    // (value, whether it is a secret that must never reach the report)
    let value = match name {
        "github-token" => format!("{}_{}", "ghp", "a1B2c3D4e5".repeat(4)),
        "github-token-other" => format!("{}_{}", "ghp", "Z9y8X7w6V5".repeat(4)),
        "aws-access-key-id" => format!("{}{}", "AK", "IAZ9Y8X7W6V5U4T3S2"),
        "slack-bot-token" => format!("{}-{}", "xoxb", "1029384756-fakefakefake"),
        "stripe-live-key" => format!("{}_{}_{}", "sk", "live", "0Fake1Fake2Fake3Fake4"),
        "jwt" => format!("{}.{}.{}", "eyJhbGciOiJIUzI1NiJ9", "eyJzdWIiOiJmYWtlLXVzZXIifQ", "c2lnbmF0dXJlLWZha2U"),
        "url-credentials" => format!("{}://{}:{}@{}", "postgres", "app", "s3cretPassw0rd", "db.internal:5432/app"),
        "private-key-begin" => return Some((format!("-----{} RSA {}-----", "BEGIN", "PRIVATE KEY"), false)),
        "private-key-end" => return Some((format!("-----{} RSA {}-----", "END", "PRIVATE KEY"), false)),
        "private-key-body" => format!("{}{}", "MIIBOgIBAAJBAK", "FakeKeyMaterialForTestsOnly0123456789abcdef"),
        "private-key-body-other" => format!("{}{}", "MIIBVgIBADANBg", "OtherFakeKeyMaterialOnly9876543210fedcba"),
        _ => return None,
    };
    Some((value, true))
}

/// `text` with `{{fake:NAME}}` replaced, and the secrets it now holds.
fn expand(text: &str, secrets: &mut BTreeSet<String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("{{fake:") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 7..];
        let end = after.find("}}").ok_or_else(|| format!("unclosed {{{{fake: in {text:?}"))?;
        let (value, secret) = fake(&after[..end]).ok_or_else(|| format!("no fake value {:?}", &after[..end]))?;
        if secret {
            secrets.insert(value.clone());
        }
        out.push_str(&value);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

impl Content {
    fn bytes(&self, secrets: &mut BTreeSet<String>) -> Result<Vec<u8>, String> {
        let lines = |lines: &[String], secrets: &mut BTreeSet<String>| -> Result<String, String> {
            let mut out = String::new();
            for line in lines {
                out.push_str(&expand(line, secrets)?);
                out.push('\n');
            }
            Ok(out)
        };
        Ok(match self {
            Self::Lines(l) => lines(l, secrets)?.into_bytes(),
            Self::Text(t) => expand(t, secrets)?.into_bytes(),
            Self::Hex { hex } => (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(hex.get(i..i + 2).unwrap_or("zz"), 16).map_err(|e| e.to_string()))
                .collect::<Result<_, _>>()?,
            Self::Repeat { prefix, line, times } => {
                let mut out = lines(prefix, secrets)?;
                let line = format!("{}\n", expand(line, secrets)?);
                out.push_str(&line.repeat(*times));
                out.into_bytes()
            }
        })
    }
}

fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/review-eval")
}

fn load() -> (Corpus, Vec<Case>) {
    let dir = corpus_dir();
    let corpus: Corpus =
        serde_json::from_str(&std::fs::read_to_string(dir.join("corpus.json")).expect("corpus.json exists"))
            .expect("corpus.json is valid");
    assert_eq!(corpus.version, 1, "this runner reads version 1 of the corpus");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir.join("cases"))
        .expect("the cases folder exists")
        .map(|e| e.expect("a readable entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    paths.sort();
    let cases: Vec<Case> = paths
        .iter()
        .map(|p| {
            let case: Case = serde_json::from_str(&std::fs::read_to_string(p).expect("readable case"))
                .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            assert_eq!(case.id, stem, "{}: the id is the file name", p.display());
            assert!(!case.description.is_empty() && !case.provenance.is_empty() && !case.languages.is_empty());
            assert!(
                !case.tags.iter().any(|t| t == "regression") || !case.refs.is_empty(),
                "{}: a regression case names what it guards in `refs`",
                case.id
            );
            assert!(
                !case.tags.iter().any(|t| t == "known-limit") || case.expect.known.is_some(),
                "{}: a known limit says what it is in `known`",
                case.id
            );
            case
        })
        .collect();
    let mut ids = BTreeSet::new();
    assert!(cases.iter().all(|c| ids.insert(c.id.as_str())), "case ids are unique");
    (corpus, cases)
}

// ---------------------------------------------------------------------------
// Running a case.

fn brok(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_brok"))
        .args(args)
        .current_dir(dir)
        .env("BROK_MODELS_DIR", dir.join(".models"))
        .env("BROKSPACE_HOME", dir.join(".home"))
        .env("BROK_CONFIG_DIR", dir.join(".config"))
        .env("NO_COLOR", "1")
        .output()
        .expect("brok runs")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn ok(out: &Output, what: &str) {
    assert!(out.status.success(), "{what}: {}", String::from_utf8_lossy(&out.stderr));
}

/// The lines of the new side each hunk covers, per path, read from git's
/// hunk headers (not with brok's parser, to check it).
fn hunks(diff: &str) -> BTreeMap<String, Vec<(u32, u32)>> {
    let mut out: BTreeMap<String, Vec<(u32, u32)>> = BTreeMap::new();
    let mut current = None;
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            // `a/<path> b/<path>`: the corpus has no spaces in paths.
            current = rest.split(' ').nth(1).and_then(|b| b.strip_prefix("b/")).map(str::to_owned);
            if let Some(path) = &current {
                out.entry(path.clone()).or_default();
            }
        } else if let (Some(rest), Some(path)) = (line.strip_prefix("@@ -"), &current) {
            let new = rest.split(' ').nth(1).and_then(|n| n.strip_prefix('+')).unwrap_or("0");
            let (start, len) = new.split_once(',').unwrap_or((new, "1"));
            let (start, len): (u32, u32) = (start.parse().unwrap_or(0), len.parse().unwrap_or(0));
            if len > 0 {
                out.entry(path.clone()).or_default().push((start, start + len - 1));
            }
        }
    }
    out
}

/// What a case produced.
struct Run {
    report: Report,
    raw: String,
    hunks: BTreeMap<String, Vec<(u32, u32)>>,
    secrets: BTreeSet<String>,
    duration_ms: u64,
    exit_code: Option<i32>,
    /// The baseline files brok wrote for the case (base and head).
    baselines: Vec<String>,
}

fn run_case(case: &Case, extra: &[String]) -> Run {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    // Same bytes on every platform.
    git(root, &["config", "core.autocrlf", "false"]);
    let mut secrets = BTreeSet::new();
    let write = |path: &str, content: &Content, secrets: &mut BTreeSet<String>| {
        let bytes = content.bytes(secrets).unwrap_or_else(|e| panic!("{}: {path}: {e}", case.id));
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("a file has a folder")).expect("folder created");
        std::fs::write(path, bytes).expect("file written");
    };
    std::fs::write(root.join(".gitignore"), ".home/\n.config/\n.models/\n").expect("written");
    for (path, content) in &case.base {
        write(path, content, &mut secrets);
    }
    let indexed = case.expect.context.is_some();
    // A model is asked through brok-agent: a workspace with the agent, which
    // `brok init` installs from next to brok or from PATH.
    let model = extra.iter().any(|a| a == "--with-model");
    if indexed || model {
        let mut init = vec!["init", "--yes", "--skip-model", "--no-llm", "--no-integrations", "--no-index"];
        if !model {
            init.push("--no-agent");
        }
        ok(&brok(root, &init), "brok init");
        // Keyword search only: no model to download.
        ok(&brok(root, &["config", "set", "embeddings.enabled", "false"]), "brok config set");
        if model {
            // `key=value;key=value`, such as `llm.providers.ollama.model=qwen2.5-coder:14b`.
            for setting in std::env::var("BROK_REVIEW_EVAL_CONFIG").unwrap_or_default().split(';') {
                if let Some((key, value)) = setting.trim().split_once('=') {
                    ok(&brok(root, &["config", "set", key.trim(), value.trim()]), "brok config set");
                }
            }
        }
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "base"]);
    let mut baselines = Vec::new();
    if let Some(accept) = &case.baseline {
        baselines.push(accept_findings(root, &case.id, accept));
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "baseline"]);
    }
    // Not `head`: on a case-insensitive file system git reads that as `HEAD`.
    git(root, &["switch", "-q", "-c", "feature"]);
    for (path, content) in &case.head {
        match content {
            Some(content) => write(path, content, &mut secrets),
            None => std::fs::remove_file(root.join(path)).unwrap_or_else(|e| panic!("{}: {path}: {e}", case.id)),
        }
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "head"]);
    if let Some(accept) = &case.head_baseline {
        baselines.push(accept_findings(root, &case.id, accept));
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "head baseline"]);
    }
    git(root, &["switch", "-q", "main"]);
    if indexed {
        ok(&brok(root, &["index"]), "brok index");
    }
    let diff = git(root, &["diff", "--no-color", "--no-ext-diff", "-M", "main...feature"]);

    let mut args = vec!["review", "--report", "--head", "feature"];
    args.extend(extra.iter().map(String::as_str));
    let started = Instant::now();
    let out = brok(root, &args);
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if model {
        // `--with-model` started brok in the background.
        let _ = brok(root, &["stop"]);
    }
    assert!(
        matches!(out.status.code(), Some(0 | 1)),
        "{}: brok review exited with {:?}: {}",
        case.id,
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = String::from_utf8(out.stdout).expect("the report is UTF-8");
    let report = Report::from_json(&raw).unwrap_or_else(|e| panic!("{}: not a valid report: {e}", case.id));
    Run { report, raw, hunks: hunks(&diff), secrets, duration_ms, exit_code: out.status.code(), baselines }
}

/// Writes the baseline of the checked-out revision that accepts what `accept`
/// names, with `brok review baseline`, and returns the file.
fn accept_findings(root: &Path, id: &str, accept: &Accept) -> String {
    let preview = brok(root, &["review", "baseline", "update", "--rev", "HEAD", "--json"]);
    ok(&preview, "brok review baseline update --json");
    let preview: serde_json::Value = serde_json::from_slice(&preview.stdout).expect("the preview is JSON");
    let mut args: Vec<String> = ["review", "baseline", "update", "--rev", "HEAD", "--yes", "--reason", &accept.reason]
        .map(str::to_owned)
        .to_vec();
    for place in &accept.accept {
        let found = preview["new"]
            .as_array()
            .expect("a list")
            .iter()
            .find(|f| f["path"] == place.path.as_str() && f["line"] == place.line);
        let Some(found) = found else {
            panic!("{id}: no new finding at {}:{} to accept: {preview}", place.path, place.line)
        };
        args.extend(["--accept".to_owned(), found["id"].as_str().expect("an id").to_owned()]);
    }
    ok(&brok(root, &args.iter().map(String::as_str).collect::<Vec<_>>()), "brok review baseline update");
    std::fs::read_to_string(root.join(".brokspace/review-baseline.json")).expect("the baseline was written")
}

// ---------------------------------------------------------------------------
// Scoring.

/// True and false positives and negatives of one rule or fact.
#[derive(Debug, Default, Clone, Copy, Serialize)]
struct Tally {
    tp: u32,
    fp: u32,
    #[serde(rename = "fn")]
    fn_: u32,
    /// Matches at the expected line (rules only).
    located: u32,
}

impl Tally {
    fn precision(&self) -> f64 {
        ratio(self.tp, self.tp + self.fp)
    }
    fn recall(&self) -> f64 {
        ratio(self.tp, self.tp + self.fn_)
    }
    fn location(&self) -> f64 {
        ratio(self.located, self.tp)
    }
}

/// `n / d`, and 1 when there is nothing to count.
fn ratio(n: u32, d: u32) -> f64 {
    if d == 0 { 1.0 } else { f64::from(n) / f64::from(d) }
}

/// Where a model finding points.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pointer {
    path: String,
    lines: Option<(u32, u32)>,
    category: String,
}

impl Pointer {
    fn of(f: &Finding) -> Self {
        let lines = f.location.start_line.map(|s| (s, f.location.end_line.unwrap_or(s)));
        let category = serde_json::to_value(f.category)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "other".into());
        Self { path: f.location.path.clone(), lines, category }
    }
}

/// How the model findings of a case compare with its seeded defects.
#[derive(Debug, Default, Clone, Copy, Serialize, PartialEq, Eq)]
struct HypothesisScore {
    /// Defects found (each once).
    found: u32,
    /// Found at the defect's lines (without the tolerance).
    located: u32,
    /// Found with the expected category.
    same_category: u32,
    /// Defects of the case.
    defects: u32,
    /// Findings about no defect: false positives.
    unrelated: u32,
    /// More findings about a defect already found.
    duplicates: u32,
    /// Findings that say again what an expected rule finding says.
    restated: u32,
}

fn overlaps(a: (u32, u32), b: (u32, u32), tolerance: u32) -> bool {
    a.0 <= b.1.saturating_add(tolerance) && b.0 <= a.1.saturating_add(tolerance)
}

/// Scores model findings (`hypothesis`) against a case's seeded defects.
///
/// A finding matches a defect in the same file when its lines overlap the
/// defect's, give or take [`LINE_TOLERANCE`], or when either is about the
/// whole file (then it is not *located*). Each defect counts once; more
/// findings about it are duplicates, findings that repeat an expected rule
/// finding are restated, and the rest are false positives. The category is
/// reported, not required.
fn score_hypotheses(defects: &[Defect], rules: &[(String, Option<u32>)], found: &[Pointer]) -> HypothesisScore {
    let mut score =
        HypothesisScore { defects: u32::try_from(defects.len()).unwrap_or(u32::MAX), ..HypothesisScore::default() };
    let mut matched = vec![false; defects.len()];
    for f in found {
        let near = |d: &Defect, tolerance| match (d.lines, f.lines) {
            (Some(d), Some(l)) => overlaps((d[0], d[1]), l, tolerance),
            _ => true,
        };
        let candidates: Vec<usize> =
            (0..defects.len()).filter(|&i| defects[i].path == f.path && near(&defects[i], LINE_TOLERANCE)).collect();
        if let Some(&i) = candidates.iter().find(|&&i| !matched[i]) {
            matched[i] = true;
            score.found += 1;
            if f.lines.is_some() && (defects[i].lines.is_none() || near(&defects[i], 0)) {
                score.located += 1;
            }
            if defects[i].category == f.category {
                score.same_category += 1;
            }
        } else if !candidates.is_empty() {
            score.duplicates += 1;
        } else if rules.iter().any(|(path, line)| {
            *path == f.path
                && match (line, f.lines) {
                    (Some(l), Some(r)) => overlaps((*l, *l), r, LINE_TOLERANCE),
                    _ => true,
                }
        }) {
            score.restated += 1;
        } else {
            score.unrelated += 1;
        }
    }
    score
}

/// What every case added up to.
#[derive(Debug, Default, Serialize)]
struct Score {
    rows: BTreeMap<String, Tally>,
    /// Problems that fail the run whatever the thresholds.
    failures: Vec<String>,
    /// Expected findings missed and findings not expected, for the record.
    misses: Vec<String>,
    model: HypothesisScore,
    /// Cases without a seeded defect, and those of them with a model false positive.
    clean_cases: u32,
    clean_cases_with_fp: u32,
    cases: Vec<CaseResult>,
}

#[derive(Debug, Serialize)]
struct CaseResult {
    id: String,
    duration_ms: u64,
    findings: usize,
    context_bytes: u64,
    model: HypothesisScore,
}

fn word<T: Serialize>(value: T) -> String {
    serde_json::to_value(value).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

impl Score {
    fn row(&mut self, name: &str) -> &mut Tally {
        self.rows.entry(name.to_owned()).or_default()
    }

    fn add(&mut self, case: &Case, run: &Run) {
        let id = &case.id;
        let report = &run.report;
        let expect = &case.expect;
        let misses_before = self.misses.len();

        // Nothing of a case's secrets reaches the report.
        for secret in run.secrets.iter().chain(&expect.never_in_report) {
            if run.raw.contains(secret.as_str()) {
                self.failures.push(format!("{id}: a secret of the case is in the report"));
            }
        }

        // Every finding is about a file of the diff, at lines of a hunk.
        for f in &report.findings {
            let Some(hunks) = run.hunks.get(&f.location.path) else {
                self.failures.push(format!("{id}: {} points at {}, not in the diff", f.rule_id, f.location.path));
                continue;
            };
            if let (Some(start), Some(end)) = (f.location.start_line, f.location.end_line)
                && !hunks.iter().any(|&(a, b)| a <= start && end <= b)
            {
                self.failures.push(format!(
                    "{id}: {} at {}:{start}-{end} is outside the hunks of the diff",
                    f.rule_id, f.location.path
                ));
            }
        }

        // What a baseline accepted: still in the report, marked, and counted nowhere.
        let quiet: Vec<&Finding> = report.findings.iter().filter(|f| f.suppression.is_some()).collect();
        let mut used_quiet = vec![false; quiet.len()];
        for e in &expect.suppressed {
            let hit = (0..quiet.len()).find(|&i| {
                !used_quiet[i]
                    && quiet[i].rule_id == e.rule_id
                    && quiet[i].location.path == e.path
                    && quiet[i].location.start_line == e.line
            });
            match hit {
                Some(i) => {
                    used_quiet[i] = true;
                    if quiet[i].suppression.as_ref().map(|s| s.source)
                        != Some(brok_core::review::SuppressionSource::Baseline)
                    {
                        self.failures
                            .push(format!("{id}: {} at {} is not suppressed by the baseline", e.rule_id, e.path));
                    }
                }
                None => self
                    .failures
                    .push(format!("{id}: expected {} at {}:{:?} to be accepted", e.rule_id, e.path, e.line)),
            }
        }
        for (f, _) in quiet.iter().zip(&used_quiet).filter(|(_, used)| !**used) {
            self.failures.push(format!(
                "{id}: {} at {} is suppressed, and the case does not expect it",
                f.rule_id, f.location.path
            ));
        }
        let active = report.findings.len() - quiet.len();
        let counted =
            (report.summary.findings.error + report.summary.findings.warning + report.summary.findings.note) as usize;
        if counted != active {
            self.failures.push(format!("{id}: the summary counts {counted} findings, {active} are not suppressed"));
        }
        let analyzer =
            report.analyzers.iter().find(|a| a.id == "baseline").map_or("absent".to_owned(), |a| word(a.status));
        let wanted = expect.baseline_analyzer.as_deref().unwrap_or("absent");
        if analyzer != wanted {
            self.failures.push(format!("{id}: the baseline analyzer is {analyzer}, expected {wanted}"));
        }
        if let Some(code) = expect.exit_code
            && run.exit_code != Some(code)
        {
            self.failures.push(format!("{id}: brok review exited with {:?}, expected {code}", run.exit_code));
        }
        // A baseline holds no secret, whatever it accepted.
        for baseline in &run.baselines {
            for secret in &run.secrets {
                if baseline.contains(secret.as_str()) {
                    self.failures.push(format!("{id}: a secret of the case is in the baseline file"));
                }
            }
        }

        // Rule findings.
        let observed: Vec<&Finding> =
            report.findings.iter().filter(|f| f.kind == FindingKind::Observed && f.suppression.is_none()).collect();
        let mut used = vec![false; observed.len()];
        for e in &expect.findings {
            let same = |i: usize, line: bool| {
                !used[i]
                    && observed[i].rule_id == e.rule_id
                    && observed[i].location.path == e.path
                    && (!line || observed[i].location.start_line == e.line)
            };
            let hit =
                (0..observed.len()).find(|&i| same(i, true)).or_else(|| (0..observed.len()).find(|&i| same(i, false)));
            let row = self.row(&e.rule_id);
            let Some(i) = hit else {
                row.fn_ += 1;
                self.misses.push(format!("{id}: missed {} at {}:{:?}", e.rule_id, e.path, e.line));
                continue;
            };
            used[i] = true;
            row.tp += 1;
            let f = observed[i];
            if f.location.start_line == e.line {
                row.located += 1;
            } else {
                self.misses.push(format!(
                    "{id}: {} at {}:{:?}, expected line {:?}",
                    e.rule_id, e.path, f.location.start_line, e.line
                ));
            }
            for (what, want, got) in
                [("severity", &e.severity, word(f.severity)), ("confidence", &e.confidence, word(f.confidence))]
            {
                if let Some(want) = want
                    && *want != got
                {
                    self.failures.push(format!("{id}: {} has {what} {got}, expected {want}", e.rule_id));
                }
            }
        }
        for (f, _) in observed.iter().zip(&used).filter(|(_, used)| !**used) {
            self.row(&f.rule_id).fp += 1;
            let line = f.location.start_line;
            if expect.must_not_find.iter().any(|p| p == "*" || f.rule_id.starts_with(p.as_str())) {
                self.failures
                    .push(format!("{id}: must not find {} but found it at {}:{line:?}", f.rule_id, f.location.path));
            } else {
                self.misses.push(format!("{id}: not expected: {} at {}:{line:?}", f.rule_id, f.location.path));
            }
        }

        // Files not analyzed, every file of the diff.
        for file in &report.files {
            let expected = expect.not_analyzed.iter().find(|n| n.path == file.path);
            let reason = file.reason.as_deref().unwrap_or_default();
            match (expected, file.analyzed) {
                (None, true) => {}
                (Some(n), false) if reason.contains(&n.reason) => self.row("files/not-analyzed").tp += 1,
                (Some(n), _) => {
                    self.row("files/not-analyzed").fn_ += 1;
                    self.misses
                        .push(format!("{id}: {} should not be analyzed ({}), reason: {reason:?}", n.path, n.reason));
                    if !file.analyzed {
                        self.row("files/not-analyzed").fp += 1;
                    }
                }
                (None, false) => {
                    self.row("files/not-analyzed").fp += 1;
                    self.misses.push(format!("{id}: {} not analyzed: {reason}", file.path));
                }
            }
        }
        for n in &expect.not_analyzed {
            if !report.files.iter().any(|f| f.path == n.path) {
                self.failures.push(format!("{id}: {} is not in the report", n.path));
            }
        }

        // Symbols of the files listed.
        for (path, want) in &expect.symbols {
            let Some(file) = report.files.iter().find(|f| &f.path == path) else {
                self.failures.push(format!("{id}: {path} is not in the report"));
                continue;
            };
            let got: BTreeSet<&str> = file.symbols.iter().map(String::as_str).collect();
            let want: BTreeSet<&str> = want.iter().map(String::as_str).collect();
            let row = self.row("changes/symbols");
            row.tp += u32::try_from(got.intersection(&want).count()).unwrap_or(0);
            row.fp += u32::try_from(got.difference(&want).count()).unwrap_or(0);
            row.fn_ += u32::try_from(want.difference(&got).count()).unwrap_or(0);
            if got != want {
                self.misses.push(format!("{id}: symbols of {path}: {got:?}, expected {want:?}"));
            }
        }

        // Context items, by kind and path.
        if let Some(want) = &expect.context {
            match &report.context {
                Some(c) if c.status != ContextStatus::Unavailable => {
                    let got: BTreeSet<(String, String)> =
                        c.items.iter().map(|i| (word(i.kind), i.location.path.clone())).collect();
                    let want: BTreeSet<(String, String)> =
                        want.iter().map(|i| (i.kind.clone(), i.path.clone())).collect();
                    for kind in [ContextKind::Definition, ContextKind::Test, ContextKind::Reference] {
                        let kind = word(kind);
                        let row = self.row(&format!("context/{kind}"));
                        for item in want.iter().filter(|i| i.0 == kind) {
                            if got.contains(item) { row.tp += 1 } else { row.fn_ += 1 }
                        }
                        row.fp += u32::try_from(got.iter().filter(|i| i.0 == kind && !want.contains(*i)).count())
                            .unwrap_or(0);
                    }
                    if got != want {
                        self.misses.push(format!("{id}: context {got:?}, expected {want:?}"));
                    }
                }
                other => self.failures.push(format!(
                    "{id}: the base is indexed, yet the context is {:?}",
                    other.as_ref().map(|c| (c.status, &c.notes))
                )),
            }
        }

        // A score below 1 is explained, never hidden.
        if self.misses.len() > misses_before && expect.known.is_none() {
            self.failures.push(format!(
                "{id}: {}; if this is a known limit of a rule, say so in `known`",
                self.misses[misses_before..].join("; ")
            ));
        }

        // Model findings.
        let rules: Vec<(String, Option<u32>)> = expect.findings.iter().map(|e| (e.path.clone(), e.line)).collect();
        let pointers: Vec<Pointer> =
            report.findings.iter().filter(|f| f.kind == FindingKind::Hypothesis).map(Pointer::of).collect();
        let model = score_hypotheses(&expect.hypotheses, &rules, &pointers);
        self.model.found += model.found;
        self.model.located += model.located;
        self.model.same_category += model.same_category;
        self.model.defects += model.defects;
        self.model.unrelated += model.unrelated;
        self.model.duplicates += model.duplicates;
        self.model.restated += model.restated;
        if expect.hypotheses.is_empty() {
            self.clean_cases += 1;
            if model.unrelated > 0 {
                self.clean_cases_with_fp += 1;
            }
        }

        self.cases.push(CaseResult {
            id: id.clone(),
            duration_ms: run.duration_ms,
            findings: report.findings.len(),
            context_bytes: report.context.as_ref().map_or(0, |c| c.bytes),
            model,
        });
    }

    /// Thresholds not met, and rows without a threshold or without a case.
    fn check(&mut self, thresholds: &BTreeMap<String, Threshold>) {
        for name in self.rows.keys() {
            if !thresholds.contains_key(name) {
                self.failures.push(format!("{name} has no threshold in corpus.json: add one, and cases for it"));
            }
        }
        for (name, t) in thresholds {
            let tally = self.rows.get(name).copied().unwrap_or_default();
            if tally.tp + tally.fn_ == 0 {
                self.failures.push(format!("{name}: no case expects it, so its recall is not measured"));
            }
            let below = |got: f64, min: f64| got + 1e-9 < min;
            if below(tally.precision(), t.precision) {
                self.failures.push(format!("{name}: precision {:.3} is below {:.3}", tally.precision(), t.precision));
            }
            if below(tally.recall(), t.recall) {
                self.failures.push(format!("{name}: recall {:.3} is below {:.3}", tally.recall(), t.recall));
            }
            if let Some(min) = t.location
                && below(tally.location(), min)
            {
                self.failures.push(format!("{name}: location accuracy {:.3} is below {min:.3}", tally.location()));
            }
        }
    }

    fn table(&self, thresholds: &BTreeMap<String, Threshold>) -> String {
        let mut out = String::from(
            "| Rule or fact | TP | FP | FN | Precision | Recall | Location | Thresholds (P / R / L) |\n|---|--:|--:|--:|--:|--:|--:|---|\n",
        );
        for (name, t) in &self.rows {
            let th = thresholds.get(name).map_or("none".into(), |th| {
                format!(
                    "{:.2} / {:.2} / {}",
                    th.precision,
                    th.recall,
                    th.location.map_or("-".into(), |l| format!("{l:.2}"))
                )
            });
            let location = if thresholds.get(name).is_some_and(|th| th.location.is_some()) {
                format!("{:.2}", t.location())
            } else {
                "-".into()
            };
            let _ = writeln!(
                out,
                "| `{name}` | {} | {} | {} | {:.2} | {:.2} | {location} | {th} |",
                t.tp,
                t.fp,
                t.fn_,
                t.precision(),
                t.recall()
            );
        }
        let total: u64 = self.cases.iter().map(|c| c.duration_ms).sum();
        let slowest = self.cases.iter().max_by_key(|c| c.duration_ms);
        let context: u64 = self.cases.iter().map(|c| c.context_bytes).max().unwrap_or(0);
        let _ = writeln!(
            out,
            "\n{} cases, `brok review` took {total} ms in all (slowest: {} ms, {}), largest context {context} bytes.",
            self.cases.len(),
            slowest.map_or(0, |c| c.duration_ms),
            slowest.map_or("-", |c| c.id.as_str()),
        );
        out
    }

    fn model_table(&self, criteria: &ModelCriteria) -> String {
        let m = &self.model;
        let precision = ratio(m.found, m.found + m.unrelated);
        let recall = ratio(m.found, m.defects);
        let location = ratio(m.located, m.found);
        let fp_rate =
            if self.clean_cases == 0 { 0.0 } else { f64::from(self.clean_cases_with_fp) / f64::from(self.clean_cases) };
        let verdict = |ok: bool| if ok { "met" } else { "not met" };
        format!(
            "| Model findings | Value | Criterion |\n|---|--:|---|\n\
             | Defects found | {} of {} | |\n\
             | Precision (found / (found + unrelated)) | {precision:.2} | at least {:.2}: {} |\n\
             | Recall | {recall:.2} | at least {:.2}: {} |\n\
             | Location (at the defect's lines) | {location:.2} | at least {:.2}: {} |\n\
             | Clean cases with a false positive | {} of {} ({fp_rate:.2}) | at most {:.2}: {} |\n\
             | Same category | {} | |\n| Duplicates | {} | |\n| Restating a rule finding | {} | |\n",
            m.found,
            m.defects,
            criteria.min_precision,
            verdict(precision + 1e-9 >= criteria.min_precision),
            criteria.min_recall,
            verdict(recall + 1e-9 >= criteria.min_recall),
            criteria.min_location,
            verdict(location + 1e-9 >= criteria.min_location),
            self.clean_cases_with_fp,
            self.clean_cases,
            criteria.max_clean_case_fp_rate,
            verdict(fp_rate <= criteria.max_clean_case_fp_rate + 1e-9),
            m.same_category,
            m.duplicates,
            m.restated,
        )
    }
}

/// Runs the whole corpus with `extra` arguments to `brok review`.
fn evaluate(extra: &[String]) -> (Corpus, Score) {
    let (corpus, cases) = load();
    let mut score = Score::default();
    for case in &cases {
        let run = run_case(case, extra);
        score.add(case, &run);
    }
    score.check(&corpus.thresholds);
    // A rule also needs a case where finding it would be wrong.
    let facts = ["files/", "changes/", "context/"];
    for rule in corpus.thresholds.keys().filter(|k| !facts.iter().any(|f| k.starts_with(f))) {
        let guarded =
            cases.iter().any(|c| c.expect.must_not_find.iter().any(|p| p == "*" || rule.starts_with(p.as_str())));
        if !guarded {
            score.failures.push(format!("{rule}: no case must not find it: add a guard"));
        }
    }
    // Write a scorecard to compare runs, when asked.
    if let Ok(path) = std::env::var("BROK_REVIEW_EVAL_OUT") {
        let card = serde_json::json!({
            "corpus_version": corpus.version,
            "brok_version": env!("CARGO_PKG_VERSION"),
            "args": extra,
            "rows": score.rows.iter().map(|(k, t)| (k.clone(), serde_json::json!({
                "tp": t.tp, "fp": t.fp, "fn": t.fn_, "precision": t.precision(), "recall": t.recall(), "location": t.location(),
            }))).collect::<BTreeMap<_, _>>(),
            "thresholds": corpus.thresholds,
            "model": score.model,
            "model_criteria": corpus.model,
            "clean_cases": score.clean_cases,
            "clean_cases_with_fp": score.clean_cases_with_fp,
            "cases": score.cases,
            "misses": score.misses,
            "failures": score.failures,
        });
        std::fs::write(&path, serde_json::to_string_pretty(&card).expect("serializable") + "\n")
            .unwrap_or_else(|e| panic!("cannot write {path}: {e}"));
    }
    (corpus, score)
}

/// The deterministic review over the corpus: runs in ordinary CI.
#[test]
fn deterministic_review_meets_the_corpus_thresholds() {
    let (corpus, score) = evaluate(&[]);
    let table = score.table(&corpus.thresholds);
    println!("{table}");
    for miss in &score.misses {
        println!("known: {miss}");
    }
    let mut failures = score.failures.clone();
    if score.model.found + score.model.unrelated + score.model.duplicates + score.model.restated > 0 {
        failures.push("the deterministic review produced model findings".into());
    }
    assert!(failures.is_empty(), "{}\n\n{table}", failures.join("\n"));
}

/// A run with more arguments, such as a model (`--with-model`, brokspace/brok#172):
///
/// ```sh
/// BROK_REVIEW_EVAL_ARGS="--with-model" BROK_REVIEW_EVAL_OUT=scorecard.json \
///   cargo test -p brok-cli --test review_eval -- --ignored --nocapture
/// ```
///
/// With `--with-model` every case is a brok workspace with brok-agent (from
/// next to brok or from PATH), and `BROK_REVIEW_EVAL_CONFIG` holds settings
/// for it (`key=value;...`, as `brok config set`). Never in CI: it needs a model. Fails only on what the deterministic run
/// fails on; the model criteria are reported, for the maintainer to judge.
#[test]
#[ignore = "manual: needs BROK_REVIEW_EVAL_ARGS, and a model for --with-model"]
fn with_extra_args() {
    let args: Vec<String> = std::env::var("BROK_REVIEW_EVAL_ARGS")
        .expect("set BROK_REVIEW_EVAL_ARGS to the extra arguments of brok review, such as --with-model")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let (corpus, score) = evaluate(&args);
    let table = score.table(&corpus.thresholds);
    println!("{table}\n{}", score.model_table(&corpus.model));
    for case in score.cases.iter().filter(|c| c.model != HypothesisScore::default()) {
        println!("{}: {:?}, {} ms", case.id, case.model, case.duration_ms);
    }
    assert!(score.failures.is_empty(), "{}\n\n{table}", score.failures.join("\n"));
}

// ---------------------------------------------------------------------------
// The scoring itself, without a model.

fn defect(path: &str, lines: Option<[u32; 2]>) -> Defect {
    Defect { id: "d".into(), path: path.into(), lines, category: "correctness".into(), description: String::new() }
}

fn pointer(path: &str, lines: Option<(u32, u32)>, category: &str) -> Pointer {
    Pointer { path: path.into(), lines, category: category.into() }
}

#[test]
fn model_findings_are_matched_to_defects_by_file_and_lines() {
    let defects = [defect("src/a.rs", Some([10, 12])), defect("src/b.py", None)];
    let rules = [("config.yml".to_owned(), Some(4))];
    let score = score_hypotheses(
        &defects,
        &rules,
        &[
            pointer("src/a.rs", Some((11, 11)), "correctness"), // found, located
            pointer("src/a.rs", Some((14, 15)), "security"),    // same defect again: a duplicate
            pointer("src/b.py", Some((40, 41)), "security"),    // the file-level defect: found
            pointer("src/a.rs", Some((30, 30)), "correctness"), // nowhere near: unrelated
            pointer("config.yml", Some((5, 5)), "security"),    // what a rule said already
            pointer("src/c.rs", None, "correctness"),           // another file: unrelated
        ],
    );
    assert_eq!(
        score,
        HypothesisScore {
            found: 2,
            located: 2,
            same_category: 1,
            defects: 2,
            unrelated: 2,
            duplicates: 1,
            restated: 1
        }
    );
}

#[test]
fn a_finding_near_or_about_the_file_is_found_but_not_located() {
    let defects = [defect("src/a.rs", Some([10, 12])), defect("src/a.rs", Some([40, 40]))];
    let score = score_hypotheses(
        &defects,
        &[],
        &[pointer("src/a.rs", Some((15, 15)), "correctness"), pointer("src/a.rs", None, "correctness")],
    );
    assert_eq!((score.found, score.located, score.unrelated, score.duplicates), (2, 0, 0, 0));
    // No findings: nothing found, nothing wrong.
    assert_eq!(score_hypotheses(&defects, &[], &[]).found, 0);
}

#[test]
fn fake_secrets_are_expanded_and_recorded() {
    let mut secrets = BTreeSet::new();
    let text = expand("a {{fake:github-token}} b {{fake:private-key-begin}}", &mut secrets).unwrap();
    assert!(text.starts_with("a ghp_") && text.contains("PRIVATE KEY-----"));
    assert_eq!(secrets.len(), 1, "the header of a key is not a secret");
    assert!(expand("{{fake:nope}}", &mut secrets).is_err());
    assert!(expand("{{fake:github-token", &mut secrets).is_err());
}

#[test]
fn hunks_are_read_from_git_headers() {
    let diff = "diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -1,2 +1,3 @@\n a\n+b\n c\n@@ -10 +11 @@\n-x\n+y\ndiff --git a/gone.rs b/gone.rs\n--- a/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-z\n";
    let h = hunks(diff);
    assert_eq!(h["x.rs"], [(1, 3), (11, 11)]);
    assert!(h["gone.rs"].is_empty());
}
