//! `brok sync`: share the index through S3, Cloudflare R2 or MinIO.
//!
//! Manual only: nothing here runs unless the person types it. The protocol and
//! its safety rules are in `brok-sync` and ADR 0030; this file is the
//! command line: reading `brok.yml`, progress, output, exit codes.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use brok_core::Workspace;
use brok_core::config::SyncBackend;
use brok_sync::manifest::Embedding;
use brok_sync::{
    Engine, Expected, HistoryEntry, Layout, PlanReport, Progress, PullOptions, PullReport, PushOptions, PushReport,
    Relation, StatusReport, Target, Transfer, connect, kind_of,
};
use console::style;
use indicatif::{HumanBytes, ProgressBar};
use serde::Serialize;

use crate::ui;

/// Subcommands of `brok sync`.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Upload the local index as the next generation (refuses to overwrite newer remote content).
    Push(PushArgs),
    /// Download the remote index and activate it once every file is verified.
    Pull(PullArgs),
    /// How the local index and the remote one relate (changes nothing).
    Status(ReadArgs),
    /// Status plus what a push and a pull would each transfer (changes nothing).
    Plan(ReadArgs),
    /// The generations published to the bucket, newest first.
    History(HistoryArgs),
    /// Make an earlier generation the local index (and with --publish, the remote head).
    Restore(RestoreArgs),
}

/// Arguments of `brok sync push`.
#[derive(Debug, clap::Args)]
pub struct PushArgs {
    /// Show what would be uploaded, upload nothing.
    #[arg(long)]
    dry_run: bool,
    /// Publish even when the remote has newer content or this machine never synced (the new head replaces it).
    #[arg(long)]
    force: bool,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok sync pull`.
#[derive(Debug, clap::Args)]
pub struct PullArgs {
    /// Show what would be downloaded, change nothing.
    #[arg(long)]
    dry_run: bool,
    /// Replace a local index that has changes nobody else has (it is kept as a backup).
    #[arg(long)]
    force: bool,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok sync status` and `plan`.
#[derive(Debug, clap::Args)]
pub struct ReadArgs {
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok sync history`.
#[derive(Debug, clap::Args)]
pub struct HistoryArgs {
    /// How many generations to list.
    #[arg(long, default_value_t = 20)]
    limit: usize,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok sync restore`.
#[derive(Debug, clap::Args)]
pub struct RestoreArgs {
    /// The generation to restore (see `brok sync history`).
    generation: u64,
    /// Also publish it as the new remote head (a new generation; the history is kept).
    #[arg(long)]
    publish: bool,
    /// Show what would happen, change nothing.
    #[arg(long)]
    dry_run: bool,
    /// Replace a local index that has changes nobody else has (it is kept as a backup).
    #[arg(long)]
    force: bool,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

pub async fn run(cwd: &Path, command: Command) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let json = match &command {
        Command::Push(a) => a.json,
        Command::Pull(a) => a.json,
        Command::Status(a) | Command::Plan(a) => a.json,
        Command::History(a) => a.json,
        Command::Restore(a) => a.json,
    };
    match execute(&workspace, command, json).await {
        Ok(()) => Ok(()),
        Err(error) => {
            if json {
                // Scripts read stdout; the message also goes to stderr through the usual path.
                let body = serde_json::json!({ "ok": false, "error": { "kind": kind_of(&error), "message": format!("{error:#}") } });
                println!("{}", serde_json::to_string_pretty(&body)?);
            }
            Err(error)
        }
    }
}

async fn execute(workspace: &Workspace, command: Command, json: bool) -> Result<()> {
    let (engine, warnings) = engine(workspace, json)?;
    if !json {
        for warning in &warnings {
            ui::warn(warning);
        }
    }
    match command {
        Command::Push(args) => {
            let report = engine.push(PushOptions { dry_run: args.dry_run, force: args.force }).await?;
            finish_progress();
            output(json, &report, || print_push(&report))
        }
        Command::Pull(args) => {
            let report = engine.pull(PullOptions { dry_run: args.dry_run, force: args.force, publish: false }).await?;
            finish_progress();
            output(json, &report, || print_pull(&report, "pull"))
        }
        Command::Restore(args) => {
            let options = PullOptions { dry_run: args.dry_run, force: args.force, publish: args.publish };
            let report = engine.restore(args.generation, options).await?;
            finish_progress();
            output(json, &report, || print_pull(&report, "restore"))
        }
        Command::Status(_) => {
            let report = engine.status().await?;
            output(json, &report, || print_status(&report))
        }
        Command::Plan(_) => {
            let report = engine.plan().await?;
            output(json, &report, || print_plan(&report))
        }
        Command::History(args) => {
            let entries = engine.history(args.limit.clamp(1, 1000)).await?;
            output(json, &entries, || print_history(&entries))
        }
    }
}

fn output<T: Serialize>(json: bool, report: &T, human: impl FnOnce()) -> Result<()> {
    if json {
        let mut value = serde_json::to_value(report)?;
        if let Some(object) = value.as_object_mut() {
            object.insert("ok".into(), true.into());
        } else {
            value = serde_json::json!({ "ok": true, "entries": value });
        }
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        human();
    }
    Ok(())
}

/// Reads `brok.yml` and the environment, and connects. Credentials are read here and
/// handed to the client; they are never printed.
fn engine(workspace: &Workspace, json: bool) -> Result<(Engine, Vec<String>)> {
    let config = workspace.config();
    let paths = workspace.paths();
    match config.sync.backend {
        SyncBackend::None => bail!("no sync target is configured: run `brok setup sync --backend s3|r2|minio`"),
        SyncBackend::GitLfs => bail!(
            "sync.backend is git-lfs: the index travels with git, there is nothing for `brok sync` to do. \
             For object storage run `brok setup sync --backend s3|r2|minio`"
        ),
        _ => {}
    }
    let Some(remote) = config.sync.remote.as_ref() else {
        bail!("sync.remote is missing in brok.yml: run `brok setup sync`")
    };
    let name = match &remote.workspace {
        Some(name) => name.clone(),
        None => brok_core::state::read_id(&paths.brokspace).ok_or_else(|| {
            anyhow::anyhow!("this workspace has no id yet: run `brok init`, or set sync.remote.workspace in brok.yml")
        })?,
    };
    let connection = connect(&Target { backend: config.sync.backend, remote, workspace: name }, &|variable| {
        std::env::var(variable).ok()
    })?;
    let layout = Layout { databases: paths.databases.clone(), work: paths.cache.join("sync") };
    let expected = Expected {
        embedding: config
            .embeddings
            .enabled
            .then(|| Embedding { model: config.embeddings.model.clone(), dims: config.embeddings.dimensions }),
        store: config.index.store,
    };
    let sources: BTreeMap<String, String> =
        brok_core::PartitionMap::discover(workspace.root(), config.workspace.submodules)
            .iter()
            .map(|partition| (partition.id.clone(), partition.path.clone()))
            .collect();
    let mut engine = Engine::new(connection.remote, layout, expected, sources);
    if !json {
        engine = engine.with_progress(progress());
    }
    Ok((engine, connection.warnings))
}

static BAR: Mutex<Option<(String, ProgressBar)>> = Mutex::new(None);

/// Progress on stderr: a bar on a terminal, a line per phase otherwise.
fn progress() -> Arc<dyn Fn(&Progress) + Send + Sync> {
    Arc::new(|progress: &Progress| {
        let mut slot = BAR.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let changed = slot.as_ref().is_none_or(|(phase, _)| phase != progress.phase);
        if changed {
            if let Some((_, bar)) = slot.take() {
                bar.finish_and_clear();
            }
            let label = match progress.phase {
                "upload" => "Uploading",
                "download" => "Downloading",
                "verify" => "Verifying",
                "publish" => "Publishing",
                "activate" => "Activating",
                other => other,
            };
            if progress.total == 0
                && progress.phase != "verify"
                && progress.phase != "publish"
                && progress.phase != "activate"
            {
                return;
            }
            if matches!(progress.phase, "upload" | "download") && ui::interactive() {
                let bar = ui::bytes(Some(progress.bytes_total), format!("{label} {} files", progress.total));
                *slot = Some((progress.phase.to_owned(), bar));
            } else {
                if matches!(progress.phase, "upload" | "download") {
                    ui::note(&format!("{label} {} objects ({})", progress.total, HumanBytes(progress.bytes_total)));
                } else {
                    ui::note(&format!("{label}..."));
                }
                *slot = Some((progress.phase.to_owned(), ProgressBar::hidden()));
            }
        }
        if let Some((_, bar)) = slot.as_ref() {
            bar.set_length(progress.bytes_total);
            bar.set_position(progress.bytes_done);
        }
    })
}

fn finish_progress() {
    if let Some((_, bar)) = BAR.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
        bar.finish_and_clear();
    }
}

fn transfer_line(transfer: &Transfer, verb_new: &str) -> String {
    format!(
        "{} {} objects ({}), {} already there ({}), {:.1}s",
        verb_new,
        transfer.objects_transferred,
        HumanBytes(transfer.bytes_transferred),
        transfer.objects_reused,
        HumanBytes(transfer.bytes_reused),
        transfer.seconds
    )
}

fn print_push(report: &PushReport) {
    for warning in &report.warnings {
        ui::warn(warning);
    }
    let generation = report.generation.map_or_else(|| "?".to_owned(), |g| g.to_string());
    match report.outcome {
        "up-to-date" => ui::success(&format!("Already up to date with generation {generation}")),
        "dry-run" => {
            ui::step(&format!("Dry run: would publish generation {generation}"));
            ui::hint(&transfer_line(&report.transfer, "would send"));
        }
        _ => {
            ui::success(&format!("Published generation {generation}"));
            ui::hint(&transfer_line(&report.transfer, "sent"));
        }
    }
}

fn print_pull(report: &PullReport, what: &str) {
    for warning in &report.warnings {
        ui::warn(warning);
    }
    match report.outcome {
        "up-to-date" => ui::success(&format!("The local index already is generation {}", report.generation)),
        "dry-run" => {
            ui::step(&format!("Dry run: would activate generation {}", report.generation));
            ui::hint(&transfer_line(&report.transfer, "would download"));
        }
        _ => {
            ui::success(&format!("Activated generation {} ({what})", report.generation));
            ui::hint(&transfer_line(&report.transfer, "downloaded"));
        }
    }
    if let Some(published) = report.published {
        ui::success(&format!("Published it as generation {published}"));
    }
    if let Some(backup) = &report.backup {
        ui::note(&format!(
            "The index this replaced had changes that exist nowhere else; it is kept in {}",
            backup.display()
        ));
    }
}

fn print_status(report: &StatusReport) {
    ui::header(&format!(
        "Sync with {} (workspace {})",
        ui::printable(&report.remote),
        ui::printable(&report.workspace)
    ));
    match report.remote_generation {
        Some(generation) => println!(
            "  remote   generation {generation}, {} files, {} ({}, {})",
            report.remote_files.unwrap_or_default(),
            HumanBytes(report.remote_bytes.unwrap_or_default()),
            ui::printable(report.remote_created_at.as_deref().unwrap_or("?")),
            ui::printable(report.remote_origin.as_deref().unwrap_or("?")),
        ),
        None => println!("  remote   nothing published yet"),
    }
    match report.local_files {
        Some(files) => println!(
            "  local    {} partitions, {files} files, {}; last synced generation: {}",
            report.local_partitions.unwrap_or_default(),
            HumanBytes(report.local_bytes.unwrap_or_default()),
            report.last_synced_generation.map_or_else(|| "none".to_owned(), |g| g.to_string())
        ),
        None => println!("  local    not read (a brok is writing the index)"),
    }
    let relation = format!("{:?}", report.relation);
    let colored = match report.relation {
        Relation::InSync => style(relation).green(),
        Relation::Diverged | Relation::Unrelated => style(relation).red(),
        _ => style(relation).yellow(),
    };
    println!("  state    {colored}");
    ui::hint(&report.advice);
    for warning in &report.warnings {
        ui::warn(warning);
    }
}

fn print_plan(report: &PlanReport) {
    print_status(&report.status);
    for (name, direction) in [("push", &report.push), ("pull", &report.pull)] {
        println!();
        let mark = if direction.allowed { style("ok").green() } else { style("refused").red() };
        println!("  {name}: {mark}: {}", ui::printable(&direction.note));
        if let Some(transfer) = &direction.transfer {
            ui::hint(&format!(
                "{} objects ({}) would move, {} ({}) are already there",
                transfer.objects_transferred,
                HumanBytes(transfer.bytes_transferred),
                transfer.objects_reused,
                HumanBytes(transfer.bytes_reused)
            ));
        }
    }
}

fn print_history(entries: &[HistoryEntry]) {
    if entries.is_empty() {
        ui::step("Nothing was published yet");
        return;
    }
    for entry in entries {
        let current = if entry.current { " (current)" } else { "" };
        println!(
            "  {:>5}{}  {}  {} files, {}  {}  [{}]",
            entry.generation,
            current,
            ui::printable(&entry.created_at),
            entry.files,
            HumanBytes(entry.bytes),
            ui::printable(&entry.origin),
            ui::printable(&entry.client)
        );
    }
}
