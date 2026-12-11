//! The types of the review report and the checks every reader and writer
//! applies.

use serde::{Deserialize, Serialize};

use super::diff::{ChangeKind, Diff};

/// Version of the report's shape. Fields and enum values may be added
/// without changing it; anything else raises it.
pub const SCHEMA_VERSION: u32 = 1;

/// Why a report or diff was refused.
#[derive(Debug, thiserror::Error)]
pub enum ReportError {
    /// Not JSON, or a required field is missing or of the wrong type.
    #[error("not a review report: {0}")]
    Json(#[from] serde_json::Error),
    /// Written by a newer brok.
    #[error("review report version {0} is newer than this brok understands ({SCHEMA_VERSION}); upgrade brok")]
    Newer(u32),
    /// A value breaks a rule of the contract.
    #[error("invalid review report: {0}")]
    Invalid(String),
    /// `git diff` output that cannot be read.
    #[error("cannot read the diff near: {0}")]
    MalformedDiff(String),
}

/// One review run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Report {
    /// [`SCHEMA_VERSION`] of the brok that wrote it.
    pub schema_version: u32,
    /// What wrote it.
    pub tool: Tool,
    /// What was reviewed.
    pub target: Target,
    /// Whether every analyzer ran.
    pub status: RunStatus,
    /// Counts, for a one-line summary.
    pub summary: Summary,
    /// Every finding, most severe first. Suppressed ones included.
    #[serde(default)]
    pub findings: Vec<Finding>,
    /// Every analyzer that was asked for, and what became of it.
    #[serde(default)]
    pub analyzers: Vec<AnalyzerRun>,
    /// Every file of the diff, and whether it was analyzed.
    #[serde(default)]
    pub files: Vec<ReportFile>,
    /// Findings left out because their file is not in the diff.
    #[serde(default)]
    pub dropped_findings: u32,
    /// The result of the `brok verify` profile asked for with `--verify`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<Verification>,
    /// Code around the change, looked up in the index of the working tree:
    /// definitions of the changed symbols, and places that mention them.
    /// Separate from the findings: it does not change [`Report::status`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ReviewContext>,
}

/// Code around a change, found in the existing index by the names of the
/// changed symbols (brokspace/brok#170). Bounded by [`ContextLimits`], and
/// the same for the same index, diff and limits.
///
/// There is no call graph: references and tests are places whose text
/// mentions a name, so they are approximate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ReviewContext {
    /// Whether it is all the limits allow, from an index that is current.
    pub status: ContextStatus,
    /// What the index holds compared with the reviewed change.
    pub basis: ContextBasis,
    /// Why the context is partial or unavailable, and what it cannot know.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// The changed symbols looked up, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symbols: Vec<String>,
    /// What was found, at most [`ContextLimits::max_items`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ContextItem>,
    /// Items found and left out by the limits.
    #[serde(default)]
    pub omitted: u32,
    /// Files whose index entry is older than the file on disk, or that are
    /// not indexed yet: their lines are left out.
    #[serde(default)]
    pub stale_files: u32,
    /// Bytes of all the excerpts.
    #[serde(default)]
    pub bytes: u64,
    /// The limits it was looked up with.
    pub limits: ContextLimits,
    /// How long it took, in milliseconds.
    #[serde(default)]
    pub duration_ms: u64,
}

/// Whether a [`ReviewContext`] is the whole answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContextStatus {
    /// Everything found is in, and the index is current for every file used.
    Complete,
    /// Something was left out (limits, time) or the index is stale.
    Partial,
    /// No index to look in: no context, which says nothing about the code.
    Unavailable,
    /// A status added by a later version.
    #[serde(other)]
    Other,
}

/// What the index holds compared with the reviewed change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContextBasis {
    /// The index of the working tree, which holds the reviewed changes.
    WorkingTree,
    /// The index of the working tree, which is not the reviewed new side
    /// (`--staged`, `--base`, `--head`; in CI, the base). The changes are in
    /// the diff only, and lines in changed files are left out.
    Base,
    /// A basis added by a later version.
    #[serde(other)]
    Other,
}

/// The limits of a [`ReviewContext`] (`review.context` in `brok.yml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ContextLimits {
    /// Changed symbols looked up.
    pub max_symbols: u32,
    /// Items in all.
    pub max_items: u32,
    /// Items per symbol.
    pub max_items_per_symbol: u32,
    /// Bytes of all the excerpts.
    pub max_bytes: u64,
    /// Time for the whole lookup, in milliseconds.
    pub max_ms: u64,
}

/// One place of a [`ReviewContext`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ContextItem {
    /// What it is to the symbol.
    pub kind: ContextKind,
    /// The changed symbol it is about.
    pub symbol: String,
    /// Where it is. Lines only when they are reliable: the file is indexed
    /// as it is on disk, and that is the reviewed side.
    pub location: Location,
    /// How it was found.
    pub found_by: ContextMethod,
    /// Found by name only: it may be about another symbol with that name.
    pub approximate: bool,
    /// The symbol around it, such as the function that mentions the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enclosing: Option<String>,
    /// The file is in the reviewed diff.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_diff: bool,
    /// The file changed on disk since it was indexed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    /// The indexed text, cut short, secrets masked.
    pub excerpt: String,
}

/// Kinds of [`ContextItem`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContextKind {
    /// Where a symbol with that name is defined.
    Definition,
    /// Code that mentions the name: a likely caller or user.
    Reference,
    /// A test that mentions the name.
    Test,
    /// A kind added by a later version.
    #[serde(other)]
    Other,
}

/// How a [`ContextItem`] was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContextMethod {
    /// The index's syntax-aware chunker named the definition.
    IndexSymbol,
    /// A line of the indexed text looks like its definition.
    DefinitionPattern,
    /// The indexed text mentions the name.
    NameSearch,
    /// A method added by a later version.
    #[serde(other)]
    Other,
}

/// A `brok verify` profile run as part of a review. The steps come from
/// `brok.yml` of the working tree, never from the reviewed head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Verification {
    /// The profile's name in `validation.profiles`.
    pub profile: String,
    /// The overall result, as `brok verify` says it.
    pub result: VerificationResult,
    /// Whether the commands were allowed to run.
    pub approved: bool,
    /// Every step of the profile, in order.
    #[serde(default)]
    pub steps: Vec<VerificationStep>,
}

/// The overall result of a [`Verification`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VerificationResult {
    /// Every required step passed.
    Passed,
    /// All that applied passed, and some were skipped.
    Partial,
    /// A required step failed: the run fails whatever `--fail-on` says.
    Failed,
    /// A required step is unavailable or did not run.
    Incomplete,
    /// A result added by a later version.
    #[serde(other)]
    Other,
}

/// One step of a [`Verification`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct VerificationStep {
    /// Name of the step.
    pub name: String,
    /// Whether the overall result depends on it.
    pub required: bool,
    /// What happened: `passed`, `failed`, `skipped`, `unavailable` or `not_run` (open).
    pub status: String,
    /// Exit code, when it ended by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Whether the time limit ended it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timed_out: bool,
    /// How long it ran, in milliseconds.
    #[serde(default)]
    pub duration_ms: u64,
    /// The end of what it printed, secrets masked; or why it could not start.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
}

/// The program that wrote a report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Tool {
    /// `brok`.
    pub name: String,
    /// Its version.
    pub version: String,
}

/// What a review looked at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Target {
    /// Which changes.
    pub kind: TargetKind,
    /// Full commit id of the base, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Full commit id of the head; absent for changes not committed yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// `owner/name` on the forge, in CI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Pull request number, in CI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<u64>,
}

/// Which changes a review looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    /// Changes not committed yet.
    WorkingTree,
    /// Staged changes.
    Staged,
    /// Commits from `base` to `head`.
    Range,
    /// A kind added by a later version.
    #[serde(other)]
    Other,
}

/// Whether a run is the whole answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Every analyzer ran on every file it applies to.
    Complete,
    /// An optional analyzer did not run, or some files were not analyzed.
    Partial,
    /// A required analyzer did not run: no finding does not mean nothing is wrong.
    Incomplete,
    /// A status added by a later version.
    #[serde(other)]
    Other,
}

/// Counts of a [`Report`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Summary {
    /// Files in the diff.
    pub files: u32,
    /// Findings that are not suppressed, by severity.
    pub findings: SeverityCounts,
    /// The highest severity among those findings. Not a merge decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highest_severity: Option<Severity>,
}

/// Findings per severity.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct SeverityCounts {
    /// [`Severity::Error`].
    pub error: u32,
    /// [`Severity::Warning`].
    pub warning: u32,
    /// [`Severity::Note`].
    pub note: u32,
}

/// One problem or remark about the change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Finding {
    /// Same finding, same value, across runs and line moves: for
    /// deduplicating comments. See [`Finding::fingerprint_of`].
    pub fingerprint: String,
    /// Stable id of the rule, `<analyzer>/<rule>`, for example `brok/credential-file`.
    pub rule_id: String,
    /// What area it is about.
    pub category: Category,
    /// How much it matters if true.
    pub severity: Severity,
    /// How likely it is true.
    pub confidence: Confidence,
    /// Seen by a rule, or proposed by a model.
    pub kind: FindingKind,
    /// One line.
    pub title: String,
    /// Why it matters, in a few sentences.
    pub explanation: String,
    /// What to do about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
    /// Where it is.
    pub location: Location,
    /// The line was outside the diff, so the finding was moved to the file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub location_adjusted: bool,
    /// What it is based on: the matched text (secrets masked), a command's
    /// output, the model's quote of the code. At least one item.
    pub evidence: Vec<String>,
    /// Which analyzer produced it, and how.
    pub provenance: Provenance,
    /// Present when the finding was dismissed; it then counts nowhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suppression: Option<Suppression>,
    /// Symbols, tests and files it relates to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<Related>,
}

/// Area of a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// Wrong behavior.
    Correctness,
    /// Secrets, credentials, unsafe input handling.
    Security,
    /// Missing or failing tests.
    Testing,
    /// Hard to change or understand.
    Maintainability,
    /// Time, memory or I/O.
    Performance,
    /// Formatting and conventions.
    Style,
    /// Results of the project's own checks (`brok verify`).
    Validation,
    /// Anything else, including categories added by a later version.
    #[serde(other)]
    Other,
}

/// How much a finding matters if it is true. The levels are SARIF's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Worth knowing; nothing to fix necessarily.
    Note,
    /// Should be fixed or explained before merging.
    Warning,
    /// Must be fixed: broken, unsafe or leaking a secret.
    Error,
}

/// How likely a finding is true.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// A heuristic: often wrong.
    Low,
    /// Usually right.
    Medium,
    /// Checked exactly, or reproduced.
    High,
}

/// Where a finding comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// A rule matched, or a command failed: the evidence can be checked.
    Observed,
    /// A model proposed it: plausible, not verified.
    Hypothesis,
}

/// A place in the reviewed change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Location {
    /// Relative to the repository, with `/`.
    pub path: String,
    /// First line on the new side; absent when the finding is about the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    /// Last line, included; equals `start_line` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
}

/// Which analyzer produced a finding, and how.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Provenance {
    /// The analyzer's id, as in [`AnalyzerRun::id`].
    pub analyzer: String,
    /// A rule, or a model and where it ran.
    pub kind: ProvenanceKind,
    /// The model, for a model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The provider's name in `llm.providers`, for a model. Never a URL or key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// How an analyzer works.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceKind {
    /// Deterministic code: same input, same result.
    Rule,
    /// A model on this machine or network.
    LocalModel,
    /// A model of a hosted provider.
    HostedModel,
    /// A kind added by a later version.
    #[serde(other)]
    Other,
}

/// Why a finding was dismissed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Suppression {
    /// Where the dismissal is recorded.
    pub source: SuppressionSource,
    /// Why, as written there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Where a dismissal is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SuppressionSource {
    /// `brok.yml` of the base.
    Config,
    /// A comment next to the code.
    Inline,
    /// The accepted findings baseline of the base revision
    /// (`.brokspace/review-baseline.json`, ADR 0031).
    Baseline,
    /// A source added by a later version.
    #[serde(other)]
    Other,
}

/// Something a finding relates to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Related {
    /// What it is.
    pub kind: RelatedKind,
    /// Its name or path.
    pub name: String,
    /// Where it is, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
}

/// Kinds of [`Related`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RelatedKind {
    /// A function, type or other symbol.
    Symbol,
    /// A test.
    Test,
    /// A file.
    File,
    /// A kind added by a later version.
    #[serde(other)]
    Other,
}

/// One analyzer of a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct AnalyzerRun {
    /// Stable id, the first part of its rules' ids.
    pub id: String,
    /// Whether the run is [`RunStatus::Incomplete`] without it.
    pub required: bool,
    /// What became of it.
    pub status: AnalyzerStatus,
    /// Why it did not run, or failed; for one that ran, what it left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// How long it took, in milliseconds.
    #[serde(default)]
    pub duration_ms: u64,
}

/// What became of an analyzer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AnalyzerStatus {
    /// It ran on everything it applies to.
    Ran,
    /// Nothing in the diff is for it.
    Skipped,
    /// It cannot run here (no model configured, program missing, not approved).
    Unavailable,
    /// It started and failed; its findings may be missing.
    Failed,
    /// A status added by a later version.
    #[serde(other)]
    Other,
}

/// One file of the diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ReportFile {
    /// Path on the new side (the old one for a deleted file).
    pub path: String,
    /// Path on the old side, for a rename or copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// How it changed.
    pub change: ChangeKind,
    /// Git showed no text for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub binary: bool,
    /// Whether any analyzer looked at its content.
    pub analyzed: bool,
    /// Why not, when it was not (binary, too large, holds credentials).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Lines added.
    #[serde(default)]
    pub additions: u32,
    /// Lines removed.
    #[serde(default)]
    pub deletions: u32,
    /// Names of definitions the change adds, removes or changes inside, found
    /// by patterns over the diff, not by a parser: a summary, not a list to
    /// rely on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symbols: Vec<String>,
}

impl Finding {
    /// A value that stays the same while the finding does: the rule, the
    /// file and the evidence, not the line: the first 16 bytes, in hex, of
    /// SHA-256 over each part preceded by its length as a little-endian u64.
    pub fn fingerprint_of(rule_id: &str, path: &str, evidence: &[String]) -> String {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        for part in std::iter::once(rule_id).chain(std::iter::once(path)).chain(evidence.iter().map(String::as_str)) {
            hash.update(u64::try_from(part.len()).unwrap_or(u64::MAX).to_le_bytes());
            hash.update(part.as_bytes());
        }
        hex::encode(&hash.finalize()[..16])
    }

    fn counts(&self) -> bool {
        self.suppression.is_none()
    }
}

impl Report {
    /// Reads a report, refusing one from a newer brok or one that breaks the
    /// contract ([`Report::validate`]). Unknown fields are ignored.
    ///
    /// # Errors
    ///
    /// [`ReportError`] says what is wrong.
    pub fn from_json(text: &str) -> Result<Self, ReportError> {
        #[derive(Deserialize)]
        struct Version {
            schema_version: u32,
        }
        let version: Version = serde_json::from_str(text)?;
        if version.schema_version > SCHEMA_VERSION {
            return Err(ReportError::Newer(version.schema_version));
        }
        let report: Self = serde_json::from_str(text)?;
        report.validate()?;
        Ok(report)
    }

    /// Checks the rules serde cannot: versions, paths, lines, evidence and
    /// counts that agree with the findings.
    ///
    /// # Errors
    ///
    /// [`ReportError::Invalid`] with the first rule broken.
    pub fn validate(&self) -> Result<(), ReportError> {
        let invalid = |m: String| Err(ReportError::Invalid(m));
        if self.schema_version == 0 {
            return invalid("schema_version must be 1 or more".into());
        }
        if let Some(bad) = [&self.target.base, &self.target.head].into_iter().flatten().find(|id| !is_commit_id(id)) {
            return invalid(format!("not a full commit id: {bad:?}"));
        }
        for file in &self.files {
            check_path(&file.path)?;
            if let Some(old) = &file.old_path {
                check_path(old)?;
            }
        }
        for (i, finding) in self.findings.iter().enumerate() {
            let at = |m: &str| ReportError::Invalid(format!("finding {i} ({}): {m}", finding.rule_id));
            if !is_rule_id(&finding.rule_id) {
                return Err(at("rule_id must be `<analyzer>/<rule>` in lowercase letters, digits and `-`"));
            }
            if finding.title.trim().is_empty() {
                return Err(at("title is empty"));
            }
            if finding.evidence.iter().all(|e| e.trim().is_empty()) {
                return Err(at("a finding needs evidence"));
            }
            check_location(&finding.location).map_err(|e| at(&e))?;
            let model = matches!(finding.provenance.kind, ProvenanceKind::LocalModel | ProvenanceKind::HostedModel);
            if model && finding.kind != FindingKind::Hypothesis {
                return Err(at("a model's finding is a hypothesis"));
            }
        }
        if let Some(context) = &self.context {
            for (i, item) in context.items.iter().enumerate() {
                check_location(&item.location).map_err(|e| ReportError::Invalid(format!("context item {i}: {e}")))?;
            }
        }
        if self.summary != Summary::of(&self.findings, self.summary.files) {
            return invalid("summary does not match the findings".into());
        }
        Ok(())
    }

    /// Fits findings to `diff`: a line range not inside one hunk becomes a
    /// finding about the file ([`Finding::location_adjusted`]), a finding
    /// about a file the diff does not touch is dropped and counted, and
    /// findings are sorted most severe first. Counts are recomputed.
    pub fn check_locations(&mut self, diff: &Diff) {
        let before = self.findings.len();
        self.findings.retain_mut(|finding| {
            let Some(file) = diff.file(&finding.location.path) else { return false };
            let location = &mut finding.location;
            if let Some(start) = location.start_line {
                let end = location.end_line.unwrap_or(start);
                if file.change == ChangeKind::Deleted || !file.contains(start, end) {
                    location.start_line = None;
                    location.end_line = None;
                    finding.location_adjusted = true;
                }
            }
            true
        });
        self.dropped_findings += u32::try_from(before - self.findings.len()).unwrap_or(u32::MAX);
        self.findings.sort_by(|a, b| {
            (b.severity, b.confidence, &a.location.path, a.location.start_line).cmp(&(
                a.severity,
                a.confidence,
                &b.location.path,
                b.location.start_line,
            ))
        });
        self.summary = Summary::of(&self.findings, self.summary.files);
    }

    /// The exit code of `brok review --report`: 1 when an observed finding
    /// that is not suppressed reaches `fail_on`, or a required verification
    /// step failed; otherwise 3 when the run is [`RunStatus::Incomplete`];
    /// otherwise 0. A model's hypotheses never fail a run. 2 is left to
    /// usage errors.
    pub fn exit_code(&self, fail_on: Severity) -> u8 {
        self.exit_code_with(fail_on, false)
    }

    /// [`Report::exit_code`], where hypotheses that reach `fail_on` fail the
    /// run too when `hypotheses` is true (`--fail-on-hypotheses`).
    pub fn exit_code_with(&self, fail_on: Severity, hypotheses: bool) -> u8 {
        let failing = self
            .findings
            .iter()
            .any(|f| f.counts() && (f.kind == FindingKind::Observed || hypotheses) && f.severity >= fail_on);
        let failed_check = self.verification.as_ref().is_some_and(|v| v.result == VerificationResult::Failed);
        if failing || failed_check {
            1
        } else if self.status == RunStatus::Incomplete {
            3
        } else {
            0
        }
    }

    /// [`RunStatus`] of these analyzers, given whether every file was analyzed.
    pub fn status_of(analyzers: &[AnalyzerRun], every_file_analyzed: bool) -> RunStatus {
        let missing = |a: &&AnalyzerRun| matches!(a.status, AnalyzerStatus::Unavailable | AnalyzerStatus::Failed);
        if analyzers.iter().filter(missing).any(|a| a.required) {
            RunStatus::Incomplete
        } else if analyzers.iter().any(|a| missing(&a)) || !every_file_analyzed {
            RunStatus::Partial
        } else {
            RunStatus::Complete
        }
    }
}

impl Summary {
    /// Counts of the findings that are not suppressed.
    pub fn of(findings: &[Finding], files: u32) -> Self {
        let mut counts = SeverityCounts::default();
        for finding in findings.iter().filter(|f| f.counts()) {
            match finding.severity {
                Severity::Error => counts.error += 1,
                Severity::Warning => counts.warning += 1,
                Severity::Note => counts.note += 1,
            }
        }
        let highest = findings.iter().filter(|f| f.counts()).map(|f| f.severity).max();
        Self { files, findings: counts, highest_severity: highest }
    }
}

fn is_commit_id(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn is_rule_id(id: &str) -> bool {
    let ok = |part: &str| {
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    id.split_once('/').is_some_and(|(analyzer, rule)| ok(analyzer) && ok(rule))
}

/// Relative, with `/`, inside the repository: publishers put these paths in
/// links and comments.
pub(super) fn check_path(path: &str) -> Result<(), ReportError> {
    let bad = path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || path.chars().any(char::is_control)
        || path.as_bytes().get(1) == Some(&b':')
        || path.split('/').any(|part| part.is_empty() || part == "." || part == "..");
    if bad { Err(ReportError::Invalid(format!("not a relative path inside the repository: {path:?}"))) } else { Ok(()) }
}

fn check_location(location: &Location) -> Result<(), String> {
    check_path(&location.path).map_err(|e| e.to_string())?;
    match (location.start_line, location.end_line) {
        (Some(0), _) => Err("lines are counted from 1".into()),
        (Some(start), Some(end)) if end < start => Err("end_line is before start_line".into()),
        (None, Some(_)) => Err("end_line without start_line".into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(rule: &str, path: &str, lines: Option<(u32, u32)>, severity: Severity) -> Finding {
        let evidence = vec!["matched text".to_owned()];
        Finding {
            fingerprint: Finding::fingerprint_of(rule, path, &evidence),
            rule_id: rule.into(),
            category: Category::Security,
            severity,
            confidence: Confidence::High,
            kind: FindingKind::Observed,
            title: "A title".into(),
            explanation: "Why.".into(),
            remediation: None,
            location: Location { path: path.into(), start_line: lines.map(|l| l.0), end_line: lines.map(|l| l.1) },
            location_adjusted: false,
            evidence,
            provenance: Provenance { analyzer: "brok".into(), kind: ProvenanceKind::Rule, model: None, provider: None },
            suppression: None,
            related: Vec::new(),
        }
    }

    fn report(findings: Vec<Finding>) -> Report {
        Report {
            schema_version: SCHEMA_VERSION,
            tool: Tool { name: "brok".into(), version: "0.0.0".into() },
            target: Target {
                kind: TargetKind::WorkingTree,
                base: None,
                head: None,
                repository: None,
                pull_request: None,
            },
            status: RunStatus::Complete,
            summary: Summary::of(&findings, 1),
            findings,
            analyzers: Vec::new(),
            files: Vec::new(),
            dropped_findings: 0,
            verification: None,
            context: None,
        }
    }

    const DIFF: &str = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -10,3 +10,4 @@
 a
+b
 c
 d
diff --git a/gone.rs b/gone.rs
deleted file mode 100644
--- a/gone.rs
+++ /dev/null
@@ -1 +0,0 @@
-x
";

    #[test]
    fn locations_are_fitted_to_the_diff() {
        let mut r = report(vec![
            finding("brok/a", "src/a.rs", Some((11, 11)), Severity::Note),
            finding("brok/b", "src/a.rs", Some((2, 3)), Severity::Error),
            finding("brok/c", "src/other.rs", Some((1, 1)), Severity::Error),
            finding("brok/d", "gone.rs", Some((1, 1)), Severity::Warning),
            finding("brok/e", "src/a.rs", None, Severity::Warning),
        ]);
        r.check_locations(&Diff::parse(DIFF).unwrap());
        let kept: Vec<_> =
            r.findings.iter().map(|f| (f.rule_id.as_str(), f.location.start_line, f.location_adjusted)).collect();
        assert_eq!(
            kept,
            [("brok/b", None, true), ("brok/d", None, true), ("brok/e", None, false), ("brok/a", Some(11), false)]
        );
        assert_eq!(r.dropped_findings, 1);
        assert_eq!(r.summary.findings, SeverityCounts { error: 1, warning: 2, note: 1 });
        assert_eq!(r.summary.highest_severity, Some(Severity::Error));
        r.validate().unwrap();
    }

    #[test]
    fn suppressed_findings_count_nowhere() {
        let mut quiet = finding("brok/a", "src/a.rs", None, Severity::Error);
        quiet.suppression = Some(Suppression { source: SuppressionSource::Config, reason: Some("test data".into()) });
        let summary = Summary::of(&[quiet, finding("brok/b", "src/a.rs", None, Severity::Note)], 1);
        assert_eq!(summary.findings, SeverityCounts { error: 0, warning: 0, note: 1 });
        assert_eq!(summary.highest_severity, Some(Severity::Note));
    }

    #[test]
    fn the_status_says_what_did_not_run() {
        let run = |required, status| AnalyzerRun { id: "x".into(), required, status, message: None, duration_ms: 0 };
        assert_eq!(Report::status_of(&[run(true, AnalyzerStatus::Ran)], true), RunStatus::Complete);
        assert_eq!(Report::status_of(&[run(true, AnalyzerStatus::Skipped)], true), RunStatus::Complete);
        assert_eq!(Report::status_of(&[run(true, AnalyzerStatus::Ran)], false), RunStatus::Partial);
        assert_eq!(Report::status_of(&[run(false, AnalyzerStatus::Unavailable)], true), RunStatus::Partial);
        assert_eq!(
            Report::status_of(&[run(false, AnalyzerStatus::Ran), run(true, AnalyzerStatus::Failed)], true),
            RunStatus::Incomplete
        );
    }

    #[test]
    fn the_exit_code_follows_fail_on_checks_and_status() {
        let mut r = report(vec![finding("brok/a", "src/a.rs", None, Severity::Warning)]);
        assert_eq!(r.exit_code(Severity::Error), 0);
        assert_eq!(r.exit_code(Severity::Warning), 1);
        assert_eq!(r.exit_code(Severity::Note), 1);
        r.status = RunStatus::Incomplete;
        assert_eq!(r.exit_code(Severity::Error), 3);
        assert_eq!(r.exit_code(Severity::Warning), 1, "a finding that fails the run wins");
        r.status = RunStatus::Complete;
        r.verification = Some(Verification {
            profile: "default".into(),
            result: VerificationResult::Failed,
            approved: true,
            steps: Vec::new(),
        });
        assert_eq!(r.exit_code(Severity::Error), 1);
        let mut guess = finding("model/x", "src/a.rs", None, Severity::Error);
        guess.kind = FindingKind::Hypothesis;
        let r = report(vec![guess]);
        assert_eq!(r.exit_code(Severity::Note), 0, "hypotheses never fail a run");
    }

    #[test]
    fn the_fingerprint_ignores_lines() {
        let a = finding("brok/a", "src/a.rs", Some((1, 1)), Severity::Note);
        let b = finding("brok/a", "src/a.rs", Some((9, 9)), Severity::Note);
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(a.fingerprint.len(), 32);
        assert_ne!(a.fingerprint, finding("brok/a", "src/b.rs", None, Severity::Note).fingerprint);
        // Parts are length-prefixed: moving text between them changes the value.
        assert_ne!(Finding::fingerprint_of("a/b", "c", &[]), Finding::fingerprint_of("a/", "bc", &[]));
    }

    #[test]
    fn a_model_finding_must_be_a_hypothesis() {
        let mut f = finding("model/review", "src/a.rs", None, Severity::Warning);
        f.provenance.kind = ProvenanceKind::HostedModel;
        assert!(report(vec![f.clone()]).validate().is_err());
        f.kind = FindingKind::Hypothesis;
        report(vec![f]).validate().unwrap();
    }

    /// The JSON Schema in `docs/` is generated from these types. After
    /// changing them, run `BROK_UPDATE_SCHEMA=1 cargo test -p brok-core review`.
    #[test]
    fn the_published_schema_is_current() {
        // Keys sorted: other crates of the build can turn on schemars'
        // `preserve_order`, which changes only the order.
        fn sorted(value: serde_json::Value) -> serde_json::Value {
            match value {
                serde_json::Value::Object(map) => {
                    let map: std::collections::BTreeMap<_, _> = map.into_iter().map(|(k, v)| (k, sorted(v))).collect();
                    serde_json::Value::Object(map.into_iter().collect())
                }
                serde_json::Value::Array(items) => serde_json::Value::Array(items.into_iter().map(sorted).collect()),
                other => other,
            }
        }
        let schema = sorted(serde_json::to_value(schemars::schema_for!(Report)).unwrap());
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/pr-intelligence/report.schema.json");
        if std::env::var_os("BROK_UPDATE_SCHEMA").is_some() {
            std::fs::write(&path, serde_json::to_string_pretty(&schema).unwrap() + "\n").unwrap();
        }
        let published: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_default()).unwrap_or_default();
        assert!(
            sorted(published) == schema,
            "docs/pr-intelligence/report.schema.json is out of date: run with BROK_UPDATE_SCHEMA=1"
        );
    }
}
