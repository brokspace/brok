//! `brok verify`: runs the checks of a validation profile and says what
//! passed, failed or did not run
//! ([ADR 0019](https://github.com/brokspace/brok/blob/staging/docs/adr/0019-validation-profiles-and-approval.md)).
//!
//! The commands come from `brok.yml`, which comes with the repository:
//! callers run a step only after the user approved its profile
//! ([`Approvals`]).

mod approval;
mod changes;
mod report;
mod run;

pub use approval::{Approvals, fingerprint};
pub(crate) use changes::glob;
pub use changes::{Changes, Scope};
pub use report::{Report, ReportStep, SCHEMA_VERSION};
pub use run::{StepResult, StepStatus, run_step};

use serde::Serialize;

use crate::validation::ValidationStep;

/// The result of a whole profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Every required step passed.
    Passed,
    /// All that applied passed, and some were skipped.
    Partial,
    /// A required step failed.
    Failed,
    /// A required step is unavailable or did not run.
    Incomplete,
}

impl Outcome {
    /// Optional steps never make a run fail or incomplete. A run with a
    /// skipped step is never called passed.
    pub fn of(results: &[StepResult]) -> Self {
        let required = |status: StepStatus| results.iter().any(|r| r.required && r.status == status);
        if required(StepStatus::Failed) {
            Self::Failed
        } else if required(StepStatus::Unavailable) || required(StepStatus::NotRun) {
            Self::Incomplete
        } else if results.iter().any(|r| r.status == StepStatus::Skipped) {
            Self::Partial
        } else {
            Self::Passed
        }
    }

    /// The exit code of `brok verify`. 2 is left to usage errors.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Passed | Self::Partial => 0,
            Self::Failed => 1,
            Self::Incomplete => 3,
        }
    }
}

/// A command as shown to the user who approves it. The text comes from the
/// repository, so characters that could hide or reorder it are escaped.
pub fn display_command(step: &ValidationStep) -> String {
    std::iter::once(&step.command)
        .chain(&step.args)
        .map(|part| {
            let quoted = part.is_empty() || part.contains([' ', '"', '\'']);
            let shown = visible(part);
            if quoted { format!("\"{}\"", shown.replace('"', "\\\"")) } else { shown }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `text` with control, zero-width and direction-changing characters written
/// as escapes.
pub fn visible(text: &str) -> String {
    text.chars()
        .map(|c| {
            let hidden = c.is_control()
                || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
            if hidden { c.escape_unicode().to_string() } else { c.to_string() }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(status: StepStatus, required: bool) -> StepResult {
        StepResult { status, required, ..StepResult::not_run(&step("x", &[])) }
    }

    fn step(command: &str, args: &[&str]) -> ValidationStep {
        ValidationStep {
            name: "step".into(),
            command: command.into(),
            args: args.iter().map(ToString::to_string).collect(),
            paths: Vec::new(),
            timeout_secs: 60,
            required: true,
        }
    }

    #[test]
    fn required_steps_decide_the_outcome() {
        use StepStatus::{Failed, NotRun, Passed, Skipped, Unavailable};
        for (results, expected, code) in [
            (vec![(Passed, true), (Failed, false)], Outcome::Passed, 0),
            (vec![(Passed, true), (Unavailable, false)], Outcome::Passed, 0),
            (vec![(Passed, true), (Skipped, true)], Outcome::Partial, 0),
            (vec![(Passed, true), (Skipped, false)], Outcome::Partial, 0),
            (vec![(NotRun, true), (Failed, true)], Outcome::Failed, 1),
            (vec![(Passed, true), (Unavailable, true)], Outcome::Incomplete, 3),
            (vec![(NotRun, true)], Outcome::Incomplete, 3),
        ] {
            let results: Vec<_> = results.into_iter().map(|(s, r)| result(s, r)).collect();
            assert_eq!(Outcome::of(&results), expected);
            assert_eq!(expected.exit_code(), code);
        }
    }

    #[test]
    fn a_shown_command_hides_nothing() {
        assert_eq!(display_command(&step("cargo", &["test", "two words", ""])), "cargo test \"two words\" \"\"");
        let sneaky = display_command(&step("echo", &["\u{1b}[2Kok\r\n", "a\u{202e}b"]));
        assert!(!sneaky.contains(['\u{1b}', '\r', '\n', '\u{202e}']), "{sneaky}");
        assert!(sneaky.contains("\\u{1b}") && sneaky.contains("\\u{202e}"), "{sneaky}");
    }
}
