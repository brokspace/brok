//! `brok migrate`: moves a workspace's machine-local state out of the project.
//!
//! Until brok 0.19 everything brok generated lived in `<project>/.brokspace/`.
//! Now the project keeps its configuration there and the rest lives in
//! `~/.brokspace/workspaces/<id>/` (see `brok_core::state`). Every command moves
//! an older workspace by itself the first time it runs and no brok is running
//! in it; this command does it on request, or explains why it has not happened.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use brok_core::{Workspace, state};

use crate::ui;

/// Arguments of `brok migrate`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Show what would move without changing anything.
    #[arg(long)]
    dry_run: bool,
}

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let paths = workspace.paths();
    if !paths.state_in_project() {
        ui::success(&format!("Already migrated: the state of this workspace is in {}", paths.state.display()));
        return Ok(());
    }
    if args.dry_run {
        let plan = state::migrate(workspace.root(), &paths.brokspace, true)?;
        ui::step(&format!("Would move {} to {}", plan.moved.join(", "), plan.dir.display()));
        keep_notes(&plan);
        return Ok(());
    }
    if running(&workspace) {
        anyhow::bail!("brok is running in this workspace; run `brok stop`, then `brok migrate`");
    }
    let done = move_state(&workspace).context("cannot move the workspace state")?;
    report(&done);
    Ok(())
}

fn keep_notes(plan: &state::Migration) {
    if !plan.kept.is_empty() {
        ui::note(&format!("Staying in .brokspace/ because git keeps them on purpose: {}", plan.kept.join(", ")));
    }
}

fn report(done: &state::Migration) {
    if done.moved.is_empty() {
        ui::success(&format!("Nothing to move; state is in {}", done.dir.display()));
    } else {
        ui::success(&format!("Moved {} to {}", done.moved.join(", "), done.dir.display()));
    }
    keep_notes(done);
}

/// Whether a brok daemon of this workspace is running (with the layout it started with).
fn running(workspace: &Workspace) -> bool {
    std::fs::read_to_string(workspace.paths().pid_file())
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .is_some_and(crate::daemon::process_alive)
}

/// Moves the state, waiting for another brok that is doing the same.
fn move_state(workspace: &Workspace) -> Result<state::Migration> {
    let started = Instant::now();
    loop {
        match state::migrate(workspace.root(), &workspace.paths().brokspace, false) {
            Err(e) if e.to_string().contains("another brok") && started.elapsed() < Duration::from_secs(120) => {
                std::thread::sleep(Duration::from_millis(250));
            }
            other => return Ok(other?),
        }
    }
}

/// Moves an older workspace before a command uses it. Never fails the command:
/// when it cannot move (a brok is running, the home is read only), the
/// workspace keeps working where its state is.
pub fn auto(cwd: &Path) {
    if std::env::var_os(state::NO_MIGRATE_ENV).is_some() {
        return;
    }
    let Ok(workspace) = Workspace::discover(cwd) else { return };
    let project = &workspace.paths().brokspace;
    if !workspace.paths().state_in_project() || state::legacy_entries(project).is_empty() {
        return;
    }
    if running(&workspace) {
        eprintln!(
            "brok: this workspace keeps its state in .brokspace/ while brok is running; `brok stop` then any command \
             moves it to {}",
            state::workspaces_dir().map_or_else(|| "~/.brokspace/workspaces".into(), |d| d.display().to_string())
        );
        return;
    }
    match move_state(&workspace) {
        Ok(done) if !done.moved.is_empty() => {
            eprintln!("brok: moved the workspace state ({}) to {}", done.moved.join(", "), done.dir.display());
        }
        Ok(_) => {}
        Err(e) => eprintln!("brok: kept the workspace state in .brokspace/ ({e:#}); `brok migrate` to retry"),
    }
}
