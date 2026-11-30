//! `brok verify`: the project's checks, run only after the user approved
//! them.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use brok_core::validation::ValidationProfile;
use brok_core::verify::{Approvals, Outcome, StepResult, StepStatus, display_command, run_step, visible};
use console::style;
use dialoguer::Confirm;
use indicatif::HumanDuration;

use crate::ui;

/// Arguments of `brok verify`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Profile from `validation.profiles` in brok.yml.
    #[arg(long, default_value = "default")]
    profile: String,
    /// Show the commands and run nothing.
    #[arg(long, conflicts_with = "yes")]
    list: bool,
    /// Approve the commands for this run only (for CI).
    #[arg(short, long)]
    yes: bool,
}

pub async fn run(cwd: &Path, args: Args) -> Result<ExitCode> {
    let workspace = super::workspace(cwd)?;
    let profiles = &workspace.config().validation.profiles;
    if profiles.is_empty() {
        bail!(
            "no checks to run: describe them in validation.profiles in brok.yml \
             (https://github.com/brokspace/brok/blob/main/docs/configuration.md#validation)"
        );
    }
    let name = visible(&args.profile);
    let Some(profile) = profiles.get(&args.profile) else {
        let known = profiles.keys().map(String::as_str).collect::<Vec<_>>().join(", ");
        bail!("no profile `{name}` in validation.profiles (there is: {known})");
    };

    if args.list {
        list(&name, profile);
        return Ok(ExitCode::SUCCESS);
    }

    let root = workspace.root();
    let approvals = Approvals::user();
    let approved = args.yes
        || approvals.as_ref().is_some_and(|a| a.approved(root, &args.profile, profile))
        || ask(&name, profile, approvals.as_ref(), root, &args.profile)?;

    let results =
        if approved { execute(root, profile).await } else { profile.steps.iter().map(StepResult::not_run).collect() };
    Ok(summarize(&results))
}

fn list(name: &str, profile: &ValidationProfile) {
    ui::header(&format!("Checks of profile `{name}`"));
    for step in &profile.steps {
        let optional = if step.required { "" } else { ", optional" };
        println!("  {}  {}", style(visible(&step.name)).bold(), display_command(step));
        ui::hint(&format!("at most {} s{optional}", step.timeout_secs));
    }
}

/// Shows the commands and asks. Without a terminal nothing is approved.
fn ask(name: &str, profile: &ValidationProfile, approvals: Option<&Approvals>, root: &Path, key: &str) -> Result<bool> {
    list(name, profile);
    if !ui::interactive() {
        ui::warn("these commands are not approved: run `brok verify` in a terminal, or pass --yes (for CI)");
        return Ok(false);
    }
    let yes = Confirm::new()
        .with_prompt("They come from brok.yml in this folder and run with your permissions. Run them?")
        .default(false)
        .interact()?;
    if yes && let Some(approvals) = approvals {
        approvals.approve(root, key, profile).context("saving the approval")?;
        ui::hint("approved until the profile changes");
    }
    Ok(yes)
}

async fn execute(root: &Path, profile: &ValidationProfile) -> Vec<StepResult> {
    let cancel = Arc::new(AtomicBool::new(false));
    // On Unix a step runs in its own process group, which Ctrl+C in the
    // terminal does not reach: end it from here.
    let interrupt = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel.store(true, Ordering::Relaxed);
            }
        })
    };
    let mut results = Vec::new();
    for step in &profile.steps {
        let spinner = ui::spinner(format!("{}: {}", visible(&step.name), display_command(step)));
        let (root, running, flag) = (root.to_path_buf(), step.clone(), cancel.clone());
        let result = tokio::task::spawn_blocking(move || run_step(&root, &running, &flag))
            .await
            .unwrap_or_else(|_| StepResult::not_run(step));
        spinner.finish_and_clear();
        show(&result);
        results.push(result);
    }
    interrupt.abort();
    results
}

fn show(result: &StepResult) {
    let name = visible(&result.name);
    let took = HumanDuration(result.duration);
    let optional = if result.required { "" } else { " (optional)" };
    match result.status {
        StepStatus::Passed => ui::success(&format!("{name}{optional}: passed in {took}")),
        StepStatus::Failed => {
            let why = match (result.timed_out, result.exit_code) {
                (true, _) => "ran out of time".to_owned(),
                (false, Some(code)) => format!("exit code {code}"),
                (false, None) => "ended by a signal".to_owned(),
            };
            println!("{} {name}{optional}: failed ({why}) after {took}", style("✗").red().bold());
            // A closed pipe is not an error.
            let _ = writeln!(std::io::stdout(), "{}", result.output.trim_end());
        }
        StepStatus::Unavailable => ui::warn(&format!("{name}{optional}: unavailable, {}", visible(&result.output))),
        StepStatus::Skipped => ui::step(&format!("{name}{optional}: skipped")),
        StepStatus::NotRun => ui::step(&format!("{name}{optional}: not run")),
    }
}

fn summarize(results: &[StepResult]) -> ExitCode {
    let outcome = Outcome::of(results);
    let count = |status| results.iter().filter(|r| r.status == status).count();
    let counts = format!(
        "{} passed, {} failed, {} unavailable, {} not run",
        count(StepStatus::Passed),
        count(StepStatus::Failed),
        count(StepStatus::Unavailable),
        count(StepStatus::NotRun),
    );
    match outcome {
        Outcome::Passed => ui::success(&format!("Verification passed: {counts}")),
        Outcome::Partial => ui::success(&format!("Verification partial: {counts}")),
        Outcome::Failed => ui::error(&format!("verification failed: {counts}")),
        Outcome::Incomplete => ui::error(&format!("verification incomplete: {counts}")),
    }
    ExitCode::from(outcome.exit_code())
}
