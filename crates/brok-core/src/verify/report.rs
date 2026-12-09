//! The result of a run as one document, for scripts and CI
//! (`brok verify --json`). Later changes only add fields; anything else
//! raises [`SCHEMA_VERSION`].

use serde::Serialize;

use crate::validation::ValidationProfile;
use crate::verify::{Confinement, Outcome, Scope, StepResult, StepStatus};

/// Version of the document's shape.
pub const SCHEMA_VERSION: u32 = 1;

/// A run of a validation profile.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// [`SCHEMA_VERSION`].
    pub schema_version: u32,
    /// Profile that was run.
    pub profile: String,
    /// `all`, or what selected the steps: `changed` or `staged`.
    pub scope: &'static str,
    /// The overall result.
    pub result: Outcome,
    /// Whether the commands were allowed to run. True when none needed to.
    pub approved: bool,
    /// With `staged`: files on disk differ from what is staged.
    pub unstaged_changes: bool,
    /// Every step of the profile, in order.
    pub steps: Vec<ReportStep>,
}

/// One step of a [`Report`].
#[derive(Debug, Clone, Serialize)]
pub struct ReportStep {
    /// Name of the step.
    pub name: String,
    /// The program and its arguments, as configured.
    pub command: Vec<String>,
    /// Whether the overall result depends on it.
    pub required: bool,
    /// What happened.
    pub status: StepStatus,
    /// Exit code, when it ended by itself.
    pub exit_code: Option<i32>,
    /// Whether the time limit ended it.
    pub timed_out: bool,
    /// How long it ran, in milliseconds.
    pub duration_ms: u64,
    /// The end of what it printed, secrets masked; or why it could not start.
    pub output: String,
    /// What was limited. Only for a WebAssembly module, or when confinement
    /// was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confinement: Option<Confinement>,
}

impl Report {
    /// The report of `results`, one per step of `profile`, in order.
    pub fn new(
        name: &str,
        profile: &ValidationProfile,
        scope: Option<Scope>,
        approved: bool,
        unstaged_changes: bool,
        results: Vec<StepResult>,
    ) -> Self {
        let result = Outcome::of(&results);
        let steps = profile
            .steps
            .iter()
            .zip(results)
            .map(|(step, done)| ReportStep {
                name: done.name,
                command: std::iter::once(&step.command).chain(&step.args).cloned().collect(),
                required: done.required,
                status: done.status,
                exit_code: done.exit_code,
                timed_out: done.timed_out,
                duration_ms: u64::try_from(done.duration.as_millis()).unwrap_or(u64::MAX),
                output: done.output,
                confinement: done.confinement,
            })
            .collect();
        Self {
            schema_version: SCHEMA_VERSION,
            profile: name.to_owned(),
            scope: match scope {
                None => "all",
                Some(Scope::Changed) => "changed",
                Some(Scope::Staged) => "staged",
            },
            result,
            approved,
            unstaged_changes,
            steps,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::validation::ValidationStep;

    #[test]
    fn the_document_keeps_its_shape() {
        let step = |name: &str| ValidationStep {
            name: name.into(),
            command: "cargo".into(),
            args: vec!["test".into()],
            paths: Vec::new(),
            timeout_secs: 60,
            required: true,
        };
        let profile = ValidationProfile { steps: vec![step("tests"), step("docs")], confine: None };
        let failed = StepResult {
            status: StepStatus::Failed,
            exit_code: Some(101),
            duration: Duration::from_millis(1500),
            output: "boom".into(),
            ..StepResult::not_run(&profile.steps[0])
        };
        let results = vec![failed, StepResult::skipped(&profile.steps[1])];
        let report = Report::new("default", &profile, Some(Scope::Changed), true, false, results);
        assert_eq!(
            serde_json::to_value(report).unwrap(),
            serde_json::json!({
                "schema_version": 1,
                "profile": "default",
                "scope": "changed",
                "result": "failed",
                "approved": true,
                "unstaged_changes": false,
                "steps": [
                    {"name": "tests", "command": ["cargo", "test"], "required": true, "status": "failed",
                     "exit_code": 101, "timed_out": false, "duration_ms": 1500, "output": "boom"},
                    {"name": "docs", "command": ["cargo", "test"], "required": true, "status": "skipped",
                     "exit_code": null, "timed_out": false, "duration_ms": 0, "output": ""}
                ]
            })
        );
    }

    #[test]
    fn statuses_and_outcomes_are_written_in_snake_case() {
        for (status, text) in [(StepStatus::NotRun, "not_run"), (StepStatus::Unavailable, "unavailable")] {
            assert_eq!(serde_json::to_value(status).unwrap(), text);
        }
        assert_eq!(serde_json::to_value(Outcome::Incomplete).unwrap(), "incomplete");
    }
}
