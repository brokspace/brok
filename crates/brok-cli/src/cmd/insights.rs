//! `brok insights`: knowledge coverage and discovery hints
//! ([`brok_index::insights`]).
//!
//! They are off until the user turns them on, and what the user decides is kept
//! in their configuration directory ([`brok_core::insights`]), never in
//! `brok.yml`: `enable`, `disable`, `set`, `dismiss`, `save` and `convert` are
//! commands of a person, with no MCP tool.
//!
//! Titles and paths were written by others, so everything printed goes through
//! [`ui::printable`], and what is said about an insight is indented under it.

use std::path::Path;

use anyhow::{Context as _, Result, bail};
use brok_core::insights::{InsightStore, Saved, Thresholds};
use brok_core::memory::{Kind, NewMemory, Scope, now_rfc3339};
use brok_core::{MemoryDirs, Workspace};
use brok_index::{Conversion, Insight, InsightRequest, Insights};
use clap::Subcommand;
use console::style;
use serde_json::json;

use super::memory::print_json;
use crate::ui;

/// Arguments of `brok insights`. Without a subcommand it lists.
#[derive(Debug, clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    filter: Filter,
}

#[derive(Debug, clap::Args)]
struct Filter {
    /// Only about this file or folder, from the workspace root.
    #[arg(short, long, value_name = "PATH")]
    scope: Option<String>,
    /// Only these (repeatable or comma separated): uncovered-module, decision-without-evidence, shared-symbol or frequently-retrieved.
    #[arg(short, long = "kind", value_name = "KIND", value_delimiter = ',')]
    kinds: Vec<String>,
    /// At most this many of each kind (default 10).
    #[arg(short = 'n', long)]
    limit: Option<usize>,
    /// Also list the dismissed ones.
    #[arg(long)]
    dismissed: bool,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Turn insights on: from then on, brok counts which knowledge items it returns.
    Enable {
        /// For every workspace of yours, not only this one.
        #[arg(long)]
        user: bool,
    },
    /// Turn insights off and delete what was counted.
    Disable {
        /// Everywhere, also where you turned them on.
        #[arg(long)]
        user: bool,
    },
    /// Whether insights are on here, and with which thresholds.
    Status {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Change a threshold of this workspace, or the paths nothing is said about.
    Set {
        /// min-symbols, min-kib, min-changes, min-retrievals (0 turns one off), days, or exclude.
        name: String,
        /// A number, or for `exclude` paths separated by commas. Leave it out for the default.
        value: Option<String>,
    },
    /// Stop listing an insight.
    Dismiss {
        /// As listed.
        id: String,
        /// List it again.
        #[arg(long)]
        undo: bool,
        /// Do not ask (required without a terminal).
        #[arg(short, long)]
        yes: bool,
    },
    /// Keep an insight: it is listed first, also when it is no longer found.
    Save {
        /// As listed.
        id: String,
        /// Stop keeping it.
        #[arg(long)]
        undo: bool,
    },
    /// Write a knowledge item from an insight, in your words, after you accept it.
    Convert(ConvertArgs),
}

#[derive(Debug, clap::Args)]
struct ConvertArgs {
    /// As listed.
    id: String,
    /// What you state (asked for in a terminal).
    #[arg(long)]
    title: Option<String>,
    /// The details (Markdown).
    #[arg(short, long)]
    body: Option<String>,
    /// decision, fact or note (default: fact for a guide, note about a decision without evidence, decision otherwise).
    #[arg(short, long)]
    kind: Option<Kind>,
    /// Labels (repeat or separate with commas), such as constraint.
    #[arg(short, long = "tag", value_delimiter = ',')]
    tags: Vec<String>,
    /// Save it in .brokspace-memory/, for your team, instead of privately.
    #[arg(long)]
    shared: bool,
    /// Do not ask (required without a terminal).
    #[arg(short, long)]
    yes: bool,
    /// Print the memory as JSON (with --yes).
    #[arg(long, requires = "yes")]
    json: bool,
}

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let Some(command) = args.command else { return list(&workspace, args.filter).await };
    let store = InsightStore::user().context("cannot locate your configuration directory (set BROK_CONFIG_DIR)")?;
    let root = workspace.root();
    match command {
        Command::Enable { user } => {
            store.switch(root, true, user)?;
            let where_ = if user { "in every workspace" } else { "in this workspace" };
            ui::success(&format!("Insights are on {where_}, for you on this machine"));
            ui::hint("from now on brok counts which memories and decisions its searches and packs return:");
            ui::hint("the day and a hash of the item, never a query, a prompt or text. `brok insights disable`");
            ui::hint("deletes the counts. See them with `brok insights`");
            if user && !store.settings(root).0 {
                ui::warn("they stay off in this workspace, where you turned them off: `brok insights enable`");
            }
            if !workspace.config().metrics.enabled {
                ui::note("nothing is counted here: metrics.enabled is false in brok.yml");
            }
            Ok(())
        }
        Command::Disable { user } => {
            store.switch(root, false, user)?;
            let where_ = if user { "everywhere" } else { "in this workspace" };
            ui::success(&format!("Insights are off {where_}, and what was counted there is deleted"));
            Ok(())
        }
        Command::Status { json } => status(&workspace, &store, json),
        Command::Set { name, value } => {
            // Checked on a copy first: a refused value changes nothing.
            let mut settings = store.settings(root).1;
            settings.set(&name, value.as_deref()).map_err(anyhow::Error::msg)?;
            store.update(root, |kept| {
                kept.thresholds = settings.thresholds;
                kept.exclude.clone_from(&settings.exclude);
            })?;
            ui::success(&format!("{} updated for this workspace", ui::printable(&name)));
            Ok(())
        }
        Command::Dismiss { id, undo, yes } => dismiss(&workspace, &store, &id, undo, yes).await,
        Command::Save { id, undo } => {
            if undo {
                let mut found = false;
                store.update(root, |kept| found = kept.saved.remove(&id).is_some())?;
                if !found {
                    bail!("`{id}` was not saved");
                }
                ui::success("No longer kept");
                return Ok(());
            }
            let insight = find(&workspace, &id).await?;
            let saved = Saved { kind: insight.kind.clone(), subject: insight.subject.clone(), at: now_rfc3339() };
            store.update(root, |kept| kept.save(&id, saved))?;
            ui::success(&format!("Saved: {}", ui::printable(&insight.title)));
            Ok(())
        }
        Command::Convert(args) => convert(&workspace, &store, args).await,
    }
}

async fn list(workspace: &Workspace, filter: Filter) -> Result<()> {
    let request =
        InsightRequest { scope: filter.scope, kinds: filter.kinds, limit: filter.limit, dismissed: filter.dismissed };
    let found = brok_index::insights(workspace, &request).await.map_err(anyhow::Error::msg)?;
    if filter.json {
        return print_json(&found);
    }
    print(&found);
    Ok(())
}

fn print(found: &Insights) {
    if !found.enabled {
        ui::step("insights are off: `brok insights enable` turns them on for you");
        ui::hint("they say which important modules have no decision, which decisions point at nothing,");
        ui::hint("and what could become a guide. Turned on, brok counts what it returns, never what you ask");
        return;
    }
    for insight in &found.insights {
        print_one(insight);
    }
    for note in &found.notes {
        ui::note(note);
    }
    if found.insights.is_empty() {
        ui::success("No insights");
        return;
    }
    if found.total > found.insights.len() {
        ui::hint(&format!("{} of {} shown (--limit)", found.insights.len(), found.total));
    }
    ui::hint("brok insights dismiss <id>, save <id> or convert <id> --title \"...\"");
}

fn print_one(insight: &Insight) {
    let mut marks = Vec::new();
    if insight.saved {
        marks.push("saved");
    }
    if insight.dismissed {
        marks.push("dismissed");
    }
    let marks = if marks.is_empty() { String::new() } else { format!(" [{}]", marks.join(", ")) };
    println!(
        "{} {} {}{}",
        style(ui::printable(&insight.id)).dim(),
        style(ui::printable(&insight.title)).bold(),
        style(ui::printable(&format!("({})", insight.kind))).dim(),
        style(marks).yellow()
    );
    for line in &insight.evidence {
        println!("    {}", style(ui::printable(line)).dim());
    }
}

fn status(workspace: &Workspace, store: &InsightStore, json: bool) -> Result<()> {
    let (enabled, settings) = store.settings(workspace.root());
    let counting = enabled && settings.thresholds.min_retrievals > 0 && workspace.config().metrics.enabled;
    if json {
        return print_json(&json!({
            "enabled": enabled,
            "counting": counting,
            "thresholds": settings.thresholds,
            "exclude": settings.exclude,
        }));
    }
    ui::step(if enabled { "insights: on" } else { "insights: off (`brok insights enable`)" });
    ui::step(if counting { "retrieval counts: recorded" } else { "retrieval counts: not recorded" });
    let t: Thresholds = settings.thresholds;
    for (name, value) in
        Thresholds::NAMES.iter().zip([t.min_symbols, t.min_kib, t.min_changes, t.min_retrievals, t.days])
    {
        ui::hint(&format!("{name}: {value}"));
    }
    let excluded = if settings.exclude.is_empty() { "none".to_owned() } else { settings.exclude.join(", ") };
    ui::hint(&ui::printable(&format!("exclude: {excluded}")));
    Ok(())
}

/// The insight with `id`, dismissed or not.
async fn find(workspace: &Workspace, id: &str) -> Result<Insight> {
    let request = InsightRequest { limit: Some(usize::MAX), dismissed: true, ..InsightRequest::default() };
    let found = brok_index::insights(workspace, &request).await.map_err(anyhow::Error::msg)?;
    if !found.enabled {
        bail!("insights are off: `brok insights enable` turns them on");
    }
    found
        .insights
        .into_iter()
        .find(|insight| insight.id == id)
        .with_context(|| format!("no insight `{}` (see `brok insights`)", ui::printable(id)))
}

fn accept(prompt: &str, yes: bool, otherwise: &str) -> Result<()> {
    if yes {
        return Ok(());
    }
    if !ui::interactive() {
        bail!("not a terminal: pass --yes to accept what is shown above");
    }
    if !dialoguer::Confirm::new().with_prompt(prompt).default(false).interact()? {
        bail!("{otherwise}");
    }
    Ok(())
}

async fn dismiss(workspace: &Workspace, store: &InsightStore, id: &str, undo: bool, yes: bool) -> Result<()> {
    if undo {
        let mut found = false;
        store.update(workspace.root(), |kept| found = kept.dismissed.remove(id).is_some())?;
        if !found {
            bail!("`{}` was not dismissed", ui::printable(id));
        }
        ui::success("It is listed again");
        return Ok(());
    }
    let insight = find(workspace, id).await?;
    print_one(&insight);
    accept("Dismiss?", yes, "nothing was dismissed")?;
    store.update(workspace.root(), |kept| {
        kept.saved.remove(id);
        kept.dismiss(id, &now_rfc3339());
    })?;
    ui::success("Dismissed for you, on this machine");
    Ok(())
}

async fn convert(workspace: &Workspace, store: &InsightStore, args: ConvertArgs) -> Result<()> {
    if !workspace.config().memory.enabled {
        bail!("memory is off in this workspace (memory.enabled in brok.yml)");
    }
    if matches!(args.kind, Some(Kind::Session | Kind::Link)) {
        bail!("an item written from an insight is a decision, a fact, a note or a handoff");
    }
    let insight = find(workspace, &args.id).await?;
    if !args.json {
        print_one(&insight);
        println!();
    }
    let title = match args.title {
        Some(title) => title,
        None if ui::interactive() => {
            dialoguer::Input::<String>::new().with_prompt("What do you state? (one line)").interact_text()?
        }
        None => bail!("pass --title: the item says what you state, not what brok found"),
    };
    if title.trim().is_empty() {
        bail!("the title is empty");
    }
    let scope = if args.shared { Scope::Shared } else { Scope::Private };
    let given = Conversion { title, body: args.body.unwrap_or_default(), kind: args.kind, tags: args.tags, scope };
    let draft = brok_index::insight_draft(workspace, &insight, given).map_err(anyhow::Error::msg)?;
    if !args.json {
        print_draft(&draft, scope);
    }
    accept("Save it?", args.yes, "nothing was saved")?;
    let dirs = MemoryDirs::of(workspace.paths(), workspace.config());
    let mut memory = dirs.save(scope, NewMemory { source: Some("cli".into()), ..draft })?;
    // What it was written from is not said again.
    if let Err(e) = store.update(workspace.root(), |kept| {
        kept.saved.remove(&args.id);
        kept.dismiss(&args.id, &now_rfc3339());
    }) {
        ui::warn(&format!("the item was saved, but the insight is still listed: {e}"));
    }
    brok_index::check_memories(workspace, [&mut memory]);
    if args.json {
        return print_json(&memory);
    }
    let title = ui::printable(&memory.title);
    ui::success(&format!("Remembered `{title}` ({}, {})", memory.kind.as_str(), memory.scope.as_str()));
    ui::hint(&ui::printable(&memory.path.display().to_string()));
    if memory.scope == Scope::Shared {
        ui::hint("shared memories are files in .brokspace-memory/: commit them to share them");
    }
    Ok(())
}

/// Everything that would be written.
fn print_draft(draft: &NewMemory, scope: Scope) {
    println!("{}", style("It would save this memory:").bold());
    let kind = draft.kind.unwrap_or(Kind::Note).as_str();
    let mut lines = vec![format!("title: {}", draft.title), format!("kind: {kind}, scope: {}", scope.as_str())];
    if !draft.tags.is_empty() {
        lines.push(format!("tags: {}", draft.tags.join(", ")));
    }
    lines.extend(
        draft.evidence.iter().flatten().map(|link| format!("evidence: {}", link.split(" @").next().unwrap_or(link))),
    );
    lines.extend(draft.relates_to.iter().flatten().map(|reference| format!("related: {reference}")));
    for line in lines {
        println!("  {}", ui::printable(&line));
    }
    for line in ui::printable_block(&draft.body).lines() {
        println!("  | {line}");
    }
}
