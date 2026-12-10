//! The review report: what `brok review --report` writes, for people, CI and
//! the step that publishes results on a pull request
//! ([ADR 0024](https://github.com/brokspace/brok/blob/staging/docs/adr/0024-pr-intelligence-boundaries.md)).
//!
//! One contract for every analyzer, with or without a model. A finding says
//! whether it was observed by a rule or proposed by a model, and where it is.
//! A location must be on the new side of the reviewed diff ([`Diff`]):
//! [`Report::check_locations`] turns a line outside it into a finding about
//! the file and drops a finding about a file the diff does not touch.
//!
//! The deterministic analyzers ([`analyze`]) need only git and files; the
//! Markdown and SARIF outputs ([`to_markdown`], [`to_sarif`]) are mappings of
//! the same report.
//!
//! The optional model analyzer ([`model_request`], [`add_model_review`])
//! builds what is sent to a model through brok-agent and checks what comes
//! back; the caller does the asking.
//!
//! The accepted findings baseline ([`Baseline`], ADR 0031) marks findings a
//! person accepted as suppressed. It is read from the base revision's git
//! objects, never from the reviewed head ([`apply_trusted`]).
//!
//! [`ReviewContext`] is filled by `brok-index` (it needs the index), never
//! by the analyzers here.
//!
//! Later versions only add fields and enum values, and readers keep the ones
//! they do not know ([`Category::Other`] and friends). Anything else raises
//! [`SCHEMA_VERSION`]. The JSON Schema is `docs/pr-intelligence/report.schema.json`.

mod analyze;
mod baseline;
mod diff;
mod model;
mod render;
mod report;

pub use analyze::{
    Checks, MAX_CHANGED_LINES, MAX_FILE_BYTES, Options, Source, analyze, definition_name, is_test as is_test_path,
};

pub use baseline::{
    Applied, BASELINE_ANALYZER, BASELINE_PATH, BASELINE_VERSION, Baseline, BaselineError, Candidate, Entry,
    MAX_BASELINE_BYTES, MAX_ENTRIES, MAX_REASON_CHARS, RULES as BASELINE_RULES, apply_trusted, candidate_id,
};
pub use diff::{ChangeKind, Diff, DiffFile, LineRange};
pub use model::{
    LeftOut, MODEL_ANALYZER, ModelAnswer, ModelLimits, ModelOutcome, ModelRequest, ParsedAnswer, add_model_review,
    model_request, parse_model_answer,
};
pub use render::{to_markdown, to_sarif};
pub use report::{
    AnalyzerRun, AnalyzerStatus, Category, Confidence, ContextBasis, ContextItem, ContextKind, ContextLimits,
    ContextMethod, ContextStatus, Finding, FindingKind, Location, Provenance, ProvenanceKind, Related, RelatedKind,
    Report, ReportError, ReportFile, ReviewContext, RunStatus, SCHEMA_VERSION, Severity, SeverityCounts, Summary,
    Suppression, SuppressionSource, Target, TargetKind, Tool, Verification, VerificationResult, VerificationStep,
};
