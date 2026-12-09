//! `brok storage`: what the workspace costs on disk (read only), and `brok gc`:
//! removing what is left over.

use std::path::Path;

use anyhow::{Result, bail};
use brok_index::storage::{Collection, StorageReport, Warning, collect, report, warnings};
use console::style;
use dialoguer::Confirm;
use indicatif::HumanBytes;
use serde::Serialize;

use crate::ui;

/// Arguments of `brok storage`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok gc`.
#[derive(Debug, clap::Args)]
pub struct GcArgs {
    /// Only show what would be removed (the default without --apply or --yes).
    #[arg(long, conflicts_with_all = ["apply", "yes"])]
    dry_run: bool,
    /// Remove it, after asking.
    #[arg(long)]
    apply: bool,
    /// Remove it without asking (for scripts). Implies --apply.
    #[arg(long, short = 'y')]
    yes: bool,
    /// Print JSON: the plan, or with --yes what was removed.
    #[arg(long)]
    json: bool,
}

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let limits = workspace.config().storage.clone();
    let report = tokio::task::spawn_blocking(move || report(&workspace)).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print(&report);
        for warning in warnings(&report, &limits) {
            ui::warn(&warning_text(&warning));
        }
    }
    Ok(())
}

/// What a storage warning says, for `brok storage` and `brok doctor`.
pub fn warning_text(warning: &Warning) -> String {
    let what = match warning.key {
        "warn_above_mb" => "this workspace keeps",
        _ => "`brok gc` can free",
    };
    format!(
        "{what} {}, more than storage.{} ({})",
        HumanBytes(warning.bytes),
        warning.key,
        HumanBytes(warning.limit_bytes)
    )
}

fn print(report: &StorageReport) {
    ui::header(&format!("This workspace: {}", HumanBytes(report.total_bytes)));
    for category in &report.categories {
        println!(
            "  {:<18} {:>11}  {}",
            category.name,
            HumanBytes(category.bytes).to_string(),
            style(&category.path).dim()
        );
    }
    if !report.partitions.is_empty() {
        println!();
        ui::header("Index by partition");
        for p in &report.partitions {
            let vectors = p
                .vector_bytes_estimate
                .map(|bytes| format!(", about {} of vectors", HumanBytes(bytes)))
                .unwrap_or_default();
            let orphaned = if p.orphaned { " (not in the workspace now)" } else { "" };
            println!("  {:<18} {:>11}  {} chunks{orphaned}", p.id, HumanBytes(p.bytes).to_string(), p.chunks);
            ui::hint(&format!(
                "  chunks {}{vectors}; keywords {}; manifest {}",
                HumanBytes(p.store_bytes),
                HumanBytes(p.keyword_bytes),
                HumanBytes(p.manifest_bytes)
            ));
        }
    }
    if let Some(models) = &report.shared_models {
        println!();
        println!("Embedding models shared by all workspaces: {}", HumanBytes(models.bytes));
        ui::hint(&models.path.display().to_string());
    }
    println!();
    if report.reclaimable_bytes == 0 && report.abandoned_workspaces.is_empty() {
        ui::success("Nothing left over");
        return;
    }
    print_plan(report);
    ui::hint("`brok gc` shows what it would remove; `brok gc --apply` removes it.");
}

/// The leftovers and abandoned workspaces of `report`.
fn print_plan(report: &StorageReport) {
    if !report.leftovers.is_empty() {
        ui::header(&format!("Left over: {}", HumanBytes(report.leftover_bytes)));
        for leftover in &report.leftovers {
            println!("  {:>11}  {}", HumanBytes(leftover.bytes).to_string(), leftover.path);
            ui::hint(&format!("  {}", leftover.reason));
        }
    }
    if !report.abandoned_workspaces.is_empty() {
        if !report.leftovers.is_empty() {
            println!();
        }
        let freed: u64 = report.abandoned_workspaces.iter().map(|a| a.reclaimable_bytes).sum();
        ui::header(&format!("Workspaces whose project is gone: {}", HumanBytes(freed)));
        for abandoned in &report.abandoned_workspaces {
            println!("  {:>11}  {}", HumanBytes(abandoned.reclaimable_bytes).to_string(), abandoned.path.display());
            let what = if abandoned.kept.is_empty() {
                "the whole folder".to_owned()
            } else {
                format!("{}; keeps {}", abandoned.removable.join(", "), abandoned.kept.join(", "))
            };
            ui::hint(&format!("  was {}: {what}", abandoned.root.display()));
        }
    }
}

/// The JSON of `brok gc` without --yes.
#[derive(Serialize)]
struct Plan<'a> {
    dry_run: bool,
    reclaimable_bytes: u64,
    leftovers: &'a [brok_index::storage::Leftover],
    abandoned_workspaces: &'a [brok_index::storage::AbandonedWorkspace],
}

pub async fn gc(cwd: &Path, args: GcArgs) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let plan = {
        let workspace = workspace.clone();
        tokio::task::spawn_blocking(move || report(&workspace)).await?
    };
    let apply = (args.apply || args.yes) && !args.dry_run;
    if args.json && !args.yes {
        if apply {
            bail!("--json does not ask: pass --yes to remove, or leave out --apply to see the plan");
        }
        let json = Plan {
            dry_run: true,
            reclaimable_bytes: plan.reclaimable_bytes,
            leftovers: &plan.leftovers,
            abandoned_workspaces: &plan.abandoned_workspaces,
        };
        println!("{}", serde_json::to_string_pretty(&json)?);
        return Ok(());
    }
    let nothing = plan.leftovers.is_empty() && plan.abandoned_workspaces.is_empty();
    if !args.json {
        if nothing {
            ui::success("Nothing to remove");
            return Ok(());
        }
        print_plan(&plan);
        println!();
        if daemon_running(&workspace.paths().pid_file()) {
            ui::note("brok is running in this workspace: its index stays as it is until `brok stop`");
        }
    }
    if !apply {
        println!("Would free {}.", HumanBytes(plan.reclaimable_bytes));
        ui::hint("Nothing was removed. `brok gc --apply` removes it (asks first), `brok gc --yes` does not ask.");
        return Ok(());
    }
    if !args.yes && !nothing {
        if !ui::interactive() {
            bail!("not a terminal, so brok cannot ask: pass --yes to remove it");
        }
        let prompt = format!("Remove it and free {}?", HumanBytes(plan.reclaimable_bytes));
        if !Confirm::new().with_prompt(prompt).default(false).interact()? {
            ui::step("Nothing was removed");
            return Ok(());
        }
    }
    let done = tokio::task::spawn_blocking(move || collect(&workspace, &plan, &daemon_running)).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&done)?);
    } else {
        print_done(&done);
    }
    Ok(())
}

fn print_done(done: &Collection) {
    if !done.skipped.is_empty() {
        ui::header("Kept");
        for skipped in &done.skipped {
            println!("  {:>11}  {}", HumanBytes(skipped.bytes).to_string(), skipped.path);
            ui::hint(&format!("  {}", skipped.why));
        }
        println!();
    }
    ui::success(&format!("Removed {} item(s), freed {}", done.removed.len(), HumanBytes(done.freed_bytes)));
}

/// Whether the brok whose pid is in `pid_file` is running.
fn daemon_running(pid_file: &Path) -> bool {
    std::fs::read_to_string(pid_file)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .is_some_and(crate::daemon::process_alive)
}
