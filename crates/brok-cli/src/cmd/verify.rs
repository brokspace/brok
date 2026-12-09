//! `brok verify`: the project's checks, run only after the user approved
//! them.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use brok_core::provider::default_source_control;
use brok_core::validation::{ValidationProfile, ValidationStep};
use brok_core::verify::{
    Access, Approvals, Changes, Mechanism, Outcome, Report, Scope, StepResult, StepStatus, display_command, visible,
};
use brok_shard::confine::Confiner;
use console::style;
use dialoguer::Confirm;
use indicatif::HumanDuration;

use crate::ui;

const NOT_APPROVED: &str = "these commands are not approved: run `brok verify` in a terminal, or pass --yes (for CI)";

/// Arguments of `brok verify`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Profile from `validation.profiles` in brok.yml.
    #[arg(long, default_value = "default")]
    profile: String,
    /// Only the steps whose `paths` match what is not committed.
    #[arg(long, conflicts_with = "staged")]
    changed: bool,
    /// Only the steps whose `paths` match what is staged.
    #[arg(long)]
    staged: bool,
    /// Show the commands and run nothing.
    #[arg(long, conflicts_with = "yes")]
    list: bool,
    /// Approve the commands for this run only (for CI).
    #[arg(short, long)]
    yes: bool,
    /// Print the result as one JSON document. Never asks: unapproved
    /// commands do not run.
    #[arg(long, conflicts_with = "list")]
    json: bool,
    /// Limit what native commands may write, where the system can (Linux
    /// with Landlock); elsewhere they run and the output says `unsupported`.
    /// `.wasm` steps are always sandboxed.
    #[arg(long)]
    confine: bool,
    /// As --confine, and do not run a command that cannot be limited.
    #[arg(long)]
    require_confinement: bool,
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

    let root = workspace.root();
    let scope = match (args.changed, args.staged) {
        (true, _) => Some(Scope::Changed),
        (_, true) => Some(Scope::Staged),
        _ => None,
    };
    let (selected, unstaged) = select(root, profile, scope)?;
    let confiner = Arc::new(confiner(root, profile, args.confine, args.require_confinement)?);

    if args.list {
        list(&name, profile, &selected, &confiner);
        return Ok(ExitCode::SUCCESS);
    }

    // Nothing to run needs no approval.
    let needed = selected.contains(&true);
    let approvals = Approvals::user();
    let remembered = approvals.as_ref().is_some_and(|a| a.approved(root, &args.profile, profile));
    let mut approved = !needed || args.yes || remembered;
    if !approved {
        if args.json {
            ui::warn(NOT_APPROVED);
        } else {
            approved = ask(&name, profile, &selected, &confiner, approvals.as_ref(), root, &args.profile)?;
        }
    } else if needed && !args.json {
        // What is about to run is always shown.
        list(&name, profile, &selected, &confiner);
    }

    let results = if approved {
        execute(profile, &selected, args.json, confiner).await
    } else {
        profile.steps.iter().zip(&selected).map(|(step, &applies)| waiting(step, applies)).collect()
    };
    if !args.json {
        return Ok(summarize(&results));
    }
    let report = Report::new(&args.profile, profile, scope, approved, unstaged, results);
    let code = ExitCode::from(report.result.exit_code());
    // A closed pipe is not an error.
    let _ = writeln!(std::io::stdout(), "{}", serde_json::to_string_pretty(&report)?);
    Ok(code)
}

/// Which steps of the profile apply, in order.
/// The second value: with `--staged`, files on disk differ from what is staged.
fn select(root: &Path, profile: &ValidationProfile, scope: Option<Scope>) -> Result<(Vec<bool>, bool)> {
    let Some(scope) = scope else {
        return Ok((vec![true; profile.steps.len()], false));
    };
    let changes = Changes::read(default_source_control().as_ref(), root, scope)
        .context("--changed and --staged need a Git repository")?;
    if changes.paths.is_empty() {
        let what = if scope == Scope::Staged { "staged" } else { "changed" };
        ui::note(&format!("nothing is {what}: only steps without `paths` apply"));
    }
    if changes.unstaged {
        ui::warn("the checks run on the files as they are on disk, including changes that are not staged");
    }
    Ok((profile.steps.iter().map(|step| changes.select(step)).collect(), changes.unstaged))
}

/// What confines the steps of this run.
pub(crate) fn confiner(root: &Path, profile: &ValidationProfile, confine: bool, require: bool) -> Result<Confiner> {
    let brok = std::env::current_exe().context("finding the brok program")?;
    Ok(Confiner::new(brok, root, profile, confine, require))
}

/// The result of a step that is not going to run.
pub(crate) fn waiting(step: &ValidationStep, applies: bool) -> StepResult {
    if applies { StepResult::not_run(step) } else { StepResult::skipped(step) }
}

fn list(name: &str, profile: &ValidationProfile, selected: &[bool], confiner: &Confiner) {
    ui::header(&format!("Checks of profile `{name}`"));
    for (step, &applies) in profile.steps.iter().zip(selected) {
        let optional = if step.required { "" } else { ", optional" };
        let skipped = if applies { "" } else { ", skipped now: no matching change" };
        println!("  {}  {}", style(visible(&step.name)).bold(), display_command(step));
        ui::hint(&format!("at most {} s{optional}{skipped}", step.timeout_secs));
    }
    for line in confiner.describe(&profile.steps) {
        ui::step(&line);
    }
}

/// Shows the commands and asks. Without a terminal nothing is approved.
fn ask(
    name: &str,
    profile: &ValidationProfile,
    selected: &[bool],
    confiner: &Confiner,
    approvals: Option<&Approvals>,
    root: &Path,
    key: &str,
) -> Result<bool> {
    list(name, profile, selected, confiner);
    if !ui::interactive() {
        ui::warn(NOT_APPROVED);
        return Ok(false);
    }
    let how = if confiner.describe(&profile.steps).is_empty() { "with your permissions" } else { "as described above" };
    let yes = Confirm::new()
        .with_prompt(format!("They come from brok.yml in this folder and run {how}. Run them?"))
        .default(false)
        .interact()?;
    if yes && let Some(approvals) = approvals {
        approvals.approve(root, key, profile).context("saving the approval")?;
        ui::hint("approved until the profile changes");
    }
    Ok(yes)
}

/// Runs the selected steps. `quiet`: nothing but the report goes to stdout.
pub(crate) async fn execute(
    profile: &ValidationProfile,
    selected: &[bool],
    quiet: bool,
    confiner: Arc<Confiner>,
) -> Vec<StepResult> {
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
    for (step, &applies) in profile.steps.iter().zip(selected) {
        if !applies {
            let result = StepResult::skipped(step);
            if !quiet {
                show(&result);
            }
            results.push(result);
            continue;
        }
        let spinner = (!quiet).then(|| ui::spinner(format!("{}: {}", visible(&step.name), display_command(step))));
        let (confining, running, flag) = (confiner.clone(), step.clone(), cancel.clone());
        let result = tokio::task::spawn_blocking(move || confining.run_step(&running, &flag))
            .await
            .unwrap_or_else(|_| StepResult::not_run(step));
        if let Some(spinner) = spinner {
            spinner.finish_and_clear();
            show(&result);
        }
        results.push(result);
    }
    interrupt.abort();
    let unlimited = |r: &StepResult| {
        matches!(r.status, StepStatus::Passed | StepStatus::Failed)
            && r.confinement.is_some_and(|c| c.write == Access::Unsupported)
    };
    if let Some(reason) = confiner.unsupported()
        && results.iter().any(unlimited)
    {
        ui::warn(&format!(
            "write limit unsupported here: {reason}. Commands ran with your permissions \
             (--require-confinement refuses instead)"
        ));
    }
    results
}

fn show(result: &StepResult) {
    let name = visible(&result.name);
    let took = HumanDuration(result.duration);
    let optional = if result.required { "" } else { " (optional)" };
    let limits = match result.confinement.map(|c| (c.mechanism, c.write)) {
        Some((Some(Mechanism::Wasi), _)) => " [sandboxed]",
        Some((Some(Mechanism::Landlock), _)) => " [write limit enforced]",
        Some((None, Access::Unsupported)) => " [write limit unsupported]",
        _ => "",
    };
    match result.status {
        StepStatus::Passed => ui::success(&format!("{name}{optional}: passed in {took}{limits}")),
        StepStatus::Failed => {
            let why = match (result.timed_out, result.exit_code) {
                (true, _) => "ran out of time".to_owned(),
                (false, Some(code)) => format!("exit code {code}"),
                (false, None) => "ended by a signal".to_owned(),
            };
            println!("{} {name}{optional}: failed ({why}) after {took}{limits}", style("✗").red().bold());
            // A closed pipe is not an error.
            let _ = writeln!(std::io::stdout(), "{}", result.output.trim_end());
            if result.confinement.is_some_and(|c| c.mechanism == Some(Mechanism::Landlock)) {
                ui::hint("if a write was denied, the folder can be added to `confine.write` in brok.yml");
            }
        }
        StepStatus::Unavailable => ui::warn(&format!("{name}{optional}: unavailable, {}", visible(&result.output))),
        StepStatus::Skipped => ui::step(&format!("{name}{optional}: skipped")),
        StepStatus::NotRun if result.refused => ui::warn(&format!("{name}{optional}: {}", visible(&result.output))),
        StepStatus::NotRun => ui::step(&format!("{name}{optional}: not run")),
    }
}

fn summarize(results: &[StepResult]) -> ExitCode {
    let outcome = Outcome::of(results);
    let count = |status| results.iter().filter(|r| r.status == status).count();
    let counts = format!(
        "{} passed, {} failed, {} skipped, {} unavailable, {} not run",
        count(StepStatus::Passed),
        count(StepStatus::Failed),
        count(StepStatus::Skipped),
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
