//! `brok migrate`: moves a workspace's machine-local state out of the project.
//!
//! Until brok 0.19 everything brok generated lived in `<project>/.brokspace/`.
//! Now the project keeps its configuration there and the rest lives in
//! `~/.brokspace/workspaces/<id>/` (see `brok_core::state`). Every command moves
//! an older workspace by itself the first time it runs and no brok is running
//! in it; this command does it on request, or explains why it has not happened.
//! A folder that is not a git repository moves only on request: nothing there
//! tells the user's own state from files that came with the folder.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use brok_core::{Workspace, state};

use crate::ui;

/// Arguments of `brok migrate`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Show what would move without changing anything.
    #[arg(long)]
    dry_run: bool,
    /// Move the state of a folder that is not a git repository without asking.
    #[arg(long)]
    yes: bool,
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
    if !args.yes && !state::in_repository(workspace.root()) {
        agree(&workspace)?;
    }
    let done = move_state(&workspace).context("cannot move the workspace state")?;
    report(&done);
    Ok(())
}

/// Asks before files of a folder without git become the user's own state.
fn agree(workspace: &Workspace) -> Result<()> {
    let plan = state::migrate(workspace.root(), &workspace.paths().brokspace, true)?;
    if plan.moved.is_empty() {
        return Ok(());
    }
    ui::warn(&format!(
        "This folder is not a git repository. If you downloaded or unpacked it, {} in .brokspace/ came with it \
         and are not yours.",
        plan.moved.join(", ")
    ));
    if !ui::interactive() {
        bail!("not a terminal: pass --yes to move what brok itself wrote there");
    }
    let prompt = "Did brok on this machine write them?";
    if !dialoguer::Confirm::new().with_prompt(prompt).default(false).interact()? {
        bail!("nothing was moved");
    }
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
    if let Some(note) = marked_note(done) {
        ui::note(&note);
    }
}

/// What to say about the memories that moved: they do not count as confirmed.
fn marked_note(done: &state::Migration) -> Option<String> {
    (!done.marked.is_empty()).then(|| {
        format!(
            "Memories moved from the project are marked as coming from it, not as confirmed by you. Read each, and \
             run `brok memory confirm <id>` for those that are yours: {}",
            ui::printable(&done.marked.join(", "))
        )
    })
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
    if !state::in_repository(workspace.root()) {
        eprintln!(
            "brok: kept the workspace state in .brokspace/: this folder is not a git repository, so brok cannot tell \
             whether those files came with it. If they are yours, run `brok migrate`"
        );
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
            if let Some(note) = marked_note(&done) {
                eprintln!("brok: {note}");
            }
        }
        Ok(_) => {}
        Err(e) => eprintln!("brok: kept the workspace state in .brokspace/ ({e:#}); `brok migrate` to retry"),
    }
}
