//! `brok memory`: what Brokspace remembers between sessions.
//!
//! Memories are Markdown files (see `brok_core::memory`): private ones in
//! `.brokspace/memory/`, shared ones in `.brokspace-memory/` (commit it) and
//! global ones in the user configuration directory. Searches (`brok search`,
//! `brok ask`, editor extensions, coding agents over MCP) include them.
//!
//! `brok memory confirm` is how a person accepts what an agent suggested (ADR
//! 0027). `brok memory review` lists what may be out of date, which a person
//! confirms, dismisses (`brok memory dismiss`) or marks (`brok memory mark`).
//! There is no MCP tool for those.
//!
//! Evidence (`--evidence`, `brok memory link`) names the code, commits and
//! documents a memory is about. Reading looks them up (`brok_index`).

use std::io::Read;
use std::path::Path;

use anyhow::{Result, bail};
use brok_core::knowledge::{Evidence, Standing, Status};
use brok_core::memory::{Kind, Memory, NewMemory, Review, Scope};
use brok_core::signals::{Signal, SignalKind};
use brok_core::{MemoryDirs, Workspace};
use clap::Subcommand;
use console::style;
use serde_json::json;

use crate::ui;

/// `brok memory` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Remember something: a decision, a fact, a note.
    Add(AddArgs),
    /// List memories, most recent first.
    List(ListArgs),
    /// Find memories (this workspace's, your global ones and linked workspaces').
    Search(SearchArgs),
    /// Print a memory.
    Show(IdArgs),
    /// Forget a memory (private and global ones are moved to .forgotten/).
    Forget(IdArgs),
    /// Link a memory to code, commits or documents (its evidence).
    Link(LinkArgs),
    /// Accept a memory, such as a suggestion an agent saved, after reading it.
    Confirm(ConfirmArgs),
    /// List the memories that may be out of date, and why.
    Review(ReviewArgs),
    /// Stop reporting what `review` says about a memory, until it changes again.
    Dismiss(DismissArgs),
    /// State that a memory needs review, is stale or superseded, or is active.
    Mark(MarkArgs),
    /// Copy the private and shared memories into your Obsidian vault.
    Export(ExportArgs),
    /// Explore decisions: decision memories and the project's ADR files.
    Decisions(super::decisions::Args),
}

/// Arguments of `brok memory add`.
#[derive(Debug, clap::Args)]
pub struct AddArgs {
    /// One line summary.
    #[arg(required = true, num_args = 1..)]
    title: Vec<String>,
    /// The details (Markdown).
    #[arg(short, long, conflicts_with = "stdin")]
    body: Option<String>,
    /// Read the details from stdin.
    #[arg(long)]
    stdin: bool,
    /// note (the default), decision, fact, session or handoff.
    #[arg(short, long)]
    kind: Option<Kind>,
    /// Labels (repeat or separate with commas).
    #[arg(short, long = "tag", value_delimiter = ',')]
    tags: Vec<String>,
    /// private (this workspace), shared (committed in .brokspace-memory/), global (every workspace) or obsidian (your Obsidian vault, see memory.obsidian).
    #[arg(short, long, default_value = "private")]
    scope: Scope,
    /// Replace the memory with this id instead of adding one.
    #[arg(long)]
    id: Option<String>,
    /// Code, a commit or a document it is about (repeat): `src/auth.rs:10-40`, `symbol:verify_token`, `commit:1a2b3c4`. See `brok memory link`.
    #[arg(short, long = "evidence", value_name = "EVIDENCE")]
    evidence: Vec<String>,
    /// Who writes it (`ide`, `mcp`, ...).
    #[arg(long, default_value = "cli", hide = true)]
    source: String,
    /// Print the memory as JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok memory list`.
#[derive(Debug, clap::Args)]
pub struct ListArgs {
    /// Only this kind.
    #[arg(short, long)]
    kind: Option<Kind>,
    /// Only this scope.
    #[arg(short, long)]
    scope: Option<Scope>,
    /// At most this many.
    #[arg(short = 'n', long)]
    limit: Option<usize>,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok memory search`.
#[derive(Debug, clap::Args)]
pub struct SearchArgs {
    /// What to look for.
    #[arg(required = true, num_args = 1..)]
    query: Vec<String>,
    /// Number of results.
    #[arg(short = 'n', long, default_value_t = 8)]
    limit: usize,
    /// Print JSON (search hits, like `brok search --json`).
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok memory confirm`.
#[derive(Debug, clap::Args)]
pub struct ConfirmArgs {
    /// Memory id (see `brok memory list`).
    id: String,
    /// The scope of the memory, when more than one has this id.
    #[arg(short, long)]
    scope: Option<Scope>,
    /// Also move it to this scope: `global`.
    #[arg(long, value_name = "SCOPE")]
    to: Option<Scope>,
    /// Do not ask (required without a terminal).
    #[arg(short, long)]
    yes: bool,
    /// The client that confirms (`vscode`, ...).
    #[arg(long, default_value = "cli", hide = true)]
    source: String,
    /// Print the memory as JSON (with --yes).
    #[arg(long, requires = "yes")]
    json: bool,
}

/// Arguments of `brok memory review`.
#[derive(Debug, clap::Args)]
pub struct ReviewArgs {
    /// Only this scope.
    #[arg(short, long)]
    scope: Option<Scope>,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok memory dismiss`.
#[derive(Debug, clap::Args)]
pub struct DismissArgs {
    /// Memory id (see `brok memory review`).
    id: String,
    /// The scope of the memory, when more than one has this id.
    #[arg(short, long)]
    scope: Option<Scope>,
    /// Only these signals (repeat): superseded, marked, evidence-unresolved, evidence-changed, commit-not-on-branch or not-verified.
    #[arg(long = "signal", value_name = "SIGNAL", value_delimiter = ',')]
    signals: Vec<SignalKind>,
    /// Report again everything you dismissed about this memory.
    #[arg(long, conflicts_with = "signals")]
    undo: bool,
    /// Do not ask (required without a terminal).
    #[arg(short, long)]
    yes: bool,
}

/// Arguments of `brok memory mark`.
#[derive(Debug, clap::Args)]
pub struct MarkArgs {
    /// Memory id (see `brok memory list`).
    id: String,
    /// needs-review, stale, superseded or active.
    #[arg(value_parser = brok_index::parse_status)]
    status: Status,
    /// The scope of the memory, when more than one has this id.
    #[arg(short, long)]
    scope: Option<Scope>,
    /// Print the memory as JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok memory link`.
#[derive(Debug, clap::Args)]
pub struct LinkArgs {
    /// Memory id (see `brok memory list`).
    id: String,
    /// What it is about: `file:path#L10-40` (or `path:10-40`), `symbol:name` or `symbol:path#name`, `commit:hash`, `pr:url`, `test:path#name`, `doc:path#heading`, `memory:id`. Paths are relative to the workspace root.
    #[arg(required = true, num_args = 1.., value_name = "EVIDENCE")]
    evidence: Vec<String>,
    /// Take these away instead of adding them.
    #[arg(long)]
    remove: bool,
    /// The scope of the memory, when more than one has this id.
    #[arg(short, long)]
    scope: Option<Scope>,
    /// Print the memory as JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok memory export`.
#[derive(Debug, clap::Args)]
pub struct ExportArgs {
    /// Export to the Obsidian vault (`memory.obsidian`), the one destination today.
    #[arg(long, required = true)]
    obsidian: bool,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok memory show` and `forget`.
#[derive(Debug, clap::Args)]
pub struct IdArgs {
    /// Memory id (the file name without `.md`, or the `id` property of a note in your vault).
    id: String,
    /// Look only in this scope.
    #[arg(short, long)]
    scope: Option<Scope>,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

pub async fn run(cwd: &Path, command: Command) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let dirs = MemoryDirs::of(workspace.paths(), workspace.config());
    match command {
        Command::Decisions(args) => super::decisions::run(&workspace, args),
        Command::Add(args) => add(&workspace, &dirs, args),
        Command::List(args) => list(&dirs, &args),
        Command::Link(args) => link(&workspace, &dirs, &args),
        Command::Search(args) => search(&workspace, &args),
        Command::Show(args) => {
            let mut memory = find(&dirs, &args)?;
            brok_index::check_memories(&workspace, [&mut memory]);
            if args.json {
                print_json(&memory)?;
            } else {
                print_memory(&memory);
            }
            Ok(())
        }
        Command::Confirm(args) => {
            refuse_pocket_item(&args.id)?;
            if !workspace.config().memory.enabled {
                bail!("memory is off in this workspace (memory.enabled in brok.yml)");
            }
            confirm(&workspace, &dirs, &args)
        }
        Command::Review(args) => review(&workspace, &args),
        Command::Dismiss(args) => dismiss(&workspace, &dirs, &args),
        Command::Mark(args) => mark(&workspace, &dirs, &args),
        Command::Export(args) => {
            if !workspace.config().memory.enabled {
                bail!("memory is off in this workspace (memory.enabled in brok.yml)");
            }
            let export = dirs.export_to_obsidian()?;
            if args.json {
                print_json(&export)?;
            } else {
                ui::success(&format!(
                    "Exported {} memories to the vault ({} already up to date)",
                    export.written, export.unchanged
                ));
                ui::hint(&ui::printable(&dirs.dir(Scope::Obsidian)?.display().to_string()));
            }
            // On stderr, so `--json` stays one document.
            for kept in &export.kept {
                ui::warn(&format!(
                    "kept {}: the memory is newer, but export did not write this note or it was edited since. \
                     Rename or delete it to export again",
                    ui::printable(&kept.display().to_string())
                ));
            }
            Ok(())
        }
        Command::Forget(args) => {
            refuse_pocket_item(&args.id)?;
            let memory = dirs.forget(&args.id, args.scope)?;
            if args.json {
                let forgotten = json!({ "forgotten": memory.id, "scope": memory.scope });
                println!("{}", ui::printable_json(&forgotten.to_string()));
            } else {
                ui::success(&format!("Forgot `{}` ({})", ui::printable(&memory.title), memory.scope.as_str()));
            }
            Ok(())
        }
    }
}

fn add(workspace: &Workspace, dirs: &MemoryDirs, args: AddArgs) -> Result<()> {
    let config = &workspace.config().memory;
    if !config.enabled {
        bail!("memory is off in this workspace (memory.enabled in brok.yml)");
    }
    if args.kind == Some(Kind::Session) && !config.sessions {
        // Not an error: editors save sessions unless told not to.
        if args.json {
            println!("{}", json!({ "saved": false, "reason": "memory.sessions is off" }));
        } else {
            ui::step("not saved: session memories are off (memory.sessions in brok.yml)");
        }
        return Ok(());
    }
    let body = match (args.body, args.stdin) {
        (Some(body), _) => body,
        (None, true) => {
            let mut text = String::new();
            std::io::stdin().read_to_string(&mut text)?;
            text
        }
        (None, false) => String::new(),
    };
    // Absent keeps what a replaced memory has.
    let evidence = match args.evidence.as_slice() {
        [] => None,
        given => Some(brok_index::prepare_evidence(workspace, args.scope, given).map_err(anyhow::Error::msg)?),
    };
    let mut memory = dirs.save(
        args.scope,
        NewMemory {
            evidence,
            id: args.id,
            title: args.title.join(" "),
            body,
            kind: args.kind,
            tags: args.tags,
            source: Some(args.source),
            ..NewMemory::default()
        },
    )?;
    brok_index::check_memories(workspace, [&mut memory]);
    if args.json {
        print_json(&memory)?;
    } else {
        let title = ui::printable(&memory.title);
        ui::success(&format!("Remembered `{title}` ({}, {})", memory.kind.as_str(), memory.scope.as_str()));
        ui::hint(&ui::printable(&memory.path.display().to_string()));
        for line in evidence_lines(&memory.knowledge.evidence) {
            ui::hint(&line);
        }
        if memory.scope == Scope::Shared {
            ui::hint("shared memories are files in .brokspace-memory/: commit them to share them");
        }
    }
    Ok(())
}

/// One line for each piece of evidence, with what looking it up found.
pub(super) fn evidence_lines(evidence: &[Evidence]) -> Vec<String> {
    evidence.iter().map(|link| ui::printable(&format!("evidence: {}", link.describe()))).collect()
}

fn link(workspace: &Workspace, dirs: &MemoryDirs, args: &LinkArgs) -> Result<()> {
    if !workspace.config().memory.enabled {
        bail!("memory is off in this workspace (memory.enabled in brok.yml)");
    }
    let scope = dirs.one(&args.id, args.scope)?.scope;
    let evidence = if args.remove {
        args.evidence.clone()
    } else {
        brok_index::prepare_evidence(workspace, scope, &args.evidence).map_err(anyhow::Error::msg)?
    };
    let mut memory = dirs.link(&args.id, Some(scope), &evidence, args.remove)?;
    brok_index::check_memories(workspace, [&mut memory]);
    if args.json {
        return print_json(&memory);
    }
    let title = ui::printable(&memory.title);
    let what = if args.remove { "Unlinked evidence from" } else { "Linked evidence to" };
    ui::success(&format!("{what} `{title}` ({})", memory.scope.as_str()));
    ui::hint(&ui::printable(&memory.path.display().to_string()));
    for line in evidence_lines(&memory.knowledge.evidence) {
        ui::hint(&line);
    }
    if memory.scope == Scope::Shared {
        ui::hint("it is a file of the repository: commit the change, so that your team gets it");
    }
    Ok(())
}

fn list(dirs: &MemoryDirs, args: &ListArgs) -> Result<()> {
    let memories: Vec<Memory> = dirs
        .list()
        .into_iter()
        .filter(|m| args.kind.is_none_or(|k| k == m.kind) && args.scope.is_none_or(|s| s == m.scope))
        .take(args.limit.unwrap_or(usize::MAX))
        .collect();
    if args.json {
        return print_json(&memories);
    }
    if memories.is_empty() {
        ui::step("no memories yet: `brok memory add \"...\"`, or ask your coding agent to remember something");
        return Ok(());
    }
    for memory in &memories {
        let cautions = memory.knowledge.cautions().join(", ");
        println!(
            "{} {} {} {}{}",
            style(ui::printable(memory.updated.get(..10).unwrap_or_default())).dim(),
            style(format!("{:<8}", memory.kind.as_str())).magenta(),
            style(ui::printable(&memory.title)).bold(),
            style(ui::printable(&format!("({}, {})", memory.scope.as_str(), memory.id))).dim(),
            if cautions.is_empty() { style(String::new()) } else { style(format!(" [{cautions}]")).yellow() }
        );
    }
    Ok(())
}

fn search(workspace: &Workspace, args: &SearchArgs) -> Result<()> {
    let found = brok_index::search_memories_detailed(workspace, &args.query.join(" "), args.limit.max(1));
    super::scope::count_hits(workspace, found.iter().map(|(hit, _)| (hit, None)));
    // On stderr, so `--json` stays the same array (brokspace/brok#554).
    if let Some(vault) = brok_core::memory::vault_pending(workspace.paths(), workspace.config()) {
        ui::warn(&vault.message());
    }
    if args.json {
        // A hit of the SDK has no standing or status: added here.
        let mut hits = Vec::new();
        for (hit, knowledge) in found {
            let mut value = serde_json::to_value(&hit)?;
            if let Some(pocket) = brok_index::pocket_of_hit(&hit) {
                value["scope"] = json!(brok_index::POCKET_SCOPE);
                value["pocket"] = json!(pocket);
            }
            if let Some(standing) = knowledge.standing {
                value["standing"] = json!(standing);
                value["status"] = json!(knowledge.status);
            }
            if !knowledge.evidence.is_empty() {
                value["evidence"] = json!(knowledge.evidence);
            }
            if !knowledge.signals.is_empty() {
                value["signals"] = json!(knowledge.signals);
            }
            hits.push(value);
        }
        return print_json(&hits);
    }
    if found.is_empty() {
        ui::step("no matching memories");
        return Ok(());
    }
    for (hit, knowledge) in &found {
        println!(
            "{} {} {}",
            style(format!("{:.2}", hit.score)).dim(),
            style(ui::printable(hit.symbol.as_deref().unwrap_or_default())).bold(),
            style(ui::printable(&format!("({})", hit.signature.as_deref().unwrap_or_default()))).dim()
        );
        println!("    {}", style(ui::printable(&hit.path)).cyan());
        for line in evidence_lines(&knowledge.evidence) {
            println!("    {}", style(line).dim());
        }
    }
    Ok(())
}

/// The answer to changing an item of an installed Pocket Context (`pocket:<shard>/<pocket>/<item>`), when `id` is one.
pub(super) fn pocket_item_answer(id: &str) -> Option<String> {
    id.trim().starts_with(brok_index::POCKET_PREFIX).then(|| {
        format!(
            "`{}` is an item of an installed Pocket Context: it is read only here. If you agree with it, copy it \
             with `brok memory add`",
            ui::printable(id.trim())
        )
    })
}

fn refuse_pocket_item(id: &str) -> Result<()> {
    match pocket_item_answer(id) {
        Some(answer) => bail!(answer),
        None => Ok(()),
    }
}

/// `--json`, with what a terminal would act on written as `\uXXXX`.
pub(super) fn print_json<T: serde::Serialize>(value: &T) -> Result<()> {
    println!("{}", ui::printable_json(&serde_json::to_string_pretty(value)?));
    Ok(())
}

fn find(dirs: &MemoryDirs, args: &IdArgs) -> Result<Memory> {
    dirs.find(&args.id, args.scope).ok_or_else(|| anyhow::anyhow!("no memory `{}` (see `brok memory list`)", args.id))
}

fn print_memory(memory: &Memory) {
    // A shared memory is a file of the repository: every part of it is.
    println!("{}", style(ui::printable(&memory.title)).bold());
    println!("{}", style(ui::printable(&meta(memory))).dim());
    print_cautions(memory);
    if !memory.body.is_empty() {
        println!("\n{}", ui::printable_block(&memory.body));
    }
    print_record(memory);
    println!("\n{}", style(ui::printable(&memory.path.display().to_string())).dim());
    for warning in &memory.warnings {
        if memory.knowledge.broken {
            ui::warn(&format!("{warning}. brok does not rewrite this file until it is fixed."));
        } else {
            ui::warn(warning);
        }
    }
}

fn meta(memory: &Memory) -> String {
    let mut meta = vec![memory.kind.as_str().to_owned(), memory.scope.as_str().to_owned(), memory.updated.clone()];
    if !memory.tags.is_empty() {
        meta.push(format!("#{}", memory.tags.join(" #")));
    }
    meta.join(" · ")
}

/// Only what asks for caution: text never says that a memory is confirmed.
fn print_cautions(memory: &Memory) {
    let cautions = memory.knowledge.cautions();
    if !cautions.is_empty() {
        println!("{}", style(cautions.join(", ")).yellow());
    }
}

/// The references of a memory, and what other memories say about it.
fn print_record(memory: &Memory) {
    let knowledge = &memory.knowledge;
    let evidence: Vec<String> = knowledge.evidence.iter().map(Evidence::describe).collect();
    let suggestion = knowledge.standing == Some(Standing::Suggestion);
    let replaces = if suggestion { "proposes to replace" } else { "replaces" };
    let lines = [
        (replaces, &knowledge.supersedes),
        ("superseded by", &knowledge.superseded_by),
        ("replacement proposed by", &knowledge.proposed_by),
        ("related", &knowledge.relates_to),
        ("evidence", &evidence),
    ];
    let mut first = true;
    let mut line = |text: String| {
        if std::mem::take(&mut first) {
            println!();
        }
        println!("{}", style(ui::printable(&text)).dim());
    };
    for (what, references) in lines {
        for reference in references {
            line(format!("{what}: {reference}"));
        }
    }
    if let Some(verified) = &knowledge.verified {
        line(format!("last verified: {verified}"));
    }
    if let Some(verified) = &knowledge.verified_here {
        line(format!("you checked it here: {verified}"));
    }
    for signal in &knowledge.signals {
        line(format!("review: {}", describe(signal)));
    }
}

/// A signal in one line.
fn describe(signal: &Signal) -> String {
    let about = signal.evidence.as_deref().map(|evidence| format!(" ({evidence})")).unwrap_or_default();
    format!("{}{about} [{}]", signal.reason, signal.kind.as_str())
}

fn review(workspace: &Workspace, args: &ReviewArgs) -> Result<()> {
    if !workspace.config().memory.enabled {
        bail!("memory is off in this workspace (memory.enabled in brok.yml)");
    }
    let found = brok_index::needing_review(workspace, args.scope);
    if args.json {
        return print_json(&found);
    }
    for item in &found.items {
        println!(
            "{} {} {}",
            style(format!("{:<12}", item.status.as_str())).yellow(),
            style(ui::printable(&item.title)).bold(),
            style(ui::printable(&format!("({}, {})", item.scope.as_str(), item.id))).dim()
        );
        for signal in &item.signals {
            println!("    {}", ui::printable(&describe(signal)));
        }
    }
    let age = match found.review_after {
        Some(days) => format!("age limit {days} days"),
        None => "age is not checked: memory.review_after is 0".to_owned(),
    };
    if found.items.is_empty() {
        ui::success(&format!("Nothing to review in {} memories ({age})", found.checked));
    } else {
        ui::step(&format!("{} of {} memories to review ({age})", found.items.len(), found.checked));
        ui::hint("brok memory show <id>, then: confirm <id> (it holds), dismiss <id> (stop telling me),");
        ui::hint("mark <id> stale, link <id> <evidence> (--remove), add --id <id> or edit the file");
    }
    if found.not_checked > 0 {
        ui::warn(&format!("{} pieces of evidence were not checked: too many for one run", found.not_checked));
    }
    Ok(())
}

/// Shows what would be dismissed, then asks.
fn dismiss(workspace: &Workspace, dirs: &MemoryDirs, args: &DismissArgs) -> Result<()> {
    if !workspace.config().memory.enabled {
        bail!("memory is off in this workspace (memory.enabled in brok.yml)");
    }
    let mut memory = dirs.one(&args.id, args.scope)?;
    let title = ui::printable(&memory.title);
    if args.undo {
        let restored = brok_index::restore_dismissed(workspace, &memory)?;
        ui::success(&format!("Took back {restored} dismissals of `{title}`"));
        return Ok(());
    }
    brok_index::check_memories(workspace, [&mut memory]);
    let signals: Vec<Signal> = memory
        .knowledge
        .signals
        .iter()
        .filter(|signal| args.signals.is_empty() || args.signals.contains(&signal.kind))
        .cloned()
        .collect();
    if signals.is_empty() {
        bail!("there is nothing to dismiss about `{}` (see `brok memory review`)", args.id);
    }
    println!("{}", style(&title).bold());
    println!("{}", style(ui::printable(&meta(&memory))).dim());
    for signal in &signals {
        println!("  {}", ui::printable(&describe(signal)));
    }
    if !args.yes {
        if !ui::interactive() {
            bail!("not a terminal: pass --yes to dismiss what is shown above");
        }
        if !dialoguer::Confirm::new().with_prompt("Dismiss?").default(false).interact()? {
            bail!("nothing was dismissed");
        }
    }
    brok_index::dismiss_signals(workspace, &memory, &signals)?;
    ui::success(&format!("Dismissed {} for you, on this machine. The file is unchanged", signals.len()));
    if signals.iter().any(|signal| matches!(signal.kind, SignalKind::Superseded | SignalKind::Marked)) {
        ui::hint("searches still mark it: what replaced it, or what its file says, has not changed");
    }
    Ok(())
}

fn mark(workspace: &Workspace, dirs: &MemoryDirs, args: &MarkArgs) -> Result<()> {
    if !workspace.config().memory.enabled {
        bail!("memory is off in this workspace (memory.enabled in brok.yml)");
    }
    let mut memory = dirs.mark(&args.id, args.scope, args.status)?;
    brok_index::check_memories(workspace, [&mut memory]);
    if args.json {
        return print_json(&memory);
    }
    let title = ui::printable(&memory.title);
    ui::success(&format!("Marked `{title}` {} ({})", args.status.as_str(), memory.scope.as_str()));
    ui::hint(&ui::printable(&memory.path.display().to_string()));
    if !memory.knowledge.superseded_by.is_empty() {
        let by = memory.knowledge.superseded_by.join(", ");
        ui::hint(&ui::printable(&format!("it still counts as superseded, by {by}")));
    }
    if memory.scope == Scope::Shared {
        ui::hint("it is a file of the repository: commit the change, so that your team gets it");
    }
    Ok(())
}

/// Shows what would be accepted, then asks.
fn confirm(workspace: &Workspace, dirs: &MemoryDirs, args: &ConfirmArgs) -> Result<()> {
    if args.to.is_some_and(|to| to != Scope::Global) {
        bail!("--to takes `global`");
    }
    let mut review = dirs.review(&args.id, args.scope, args.to.is_some())?;
    let target = if review.to_global { Scope::Global } else { review.memory.scope };
    let findings = brok_index::before_confirm(workspace, &mut review.memory, target);
    review.renew.clone_from(&findings.renew);
    if !args.json {
        print_review(&review);
    }
    if !args.yes {
        if !ui::interactive() {
            bail!("not a terminal: pass --yes to confirm what is shown above");
        }
        if !dialoguer::Confirm::new().with_prompt("Confirm it?").default(false).interact()? {
            bail!("nothing was confirmed");
        }
    }
    let mut memory = dirs.confirm(&review, &args.source)?;
    if let Err(e) = brok_index::after_confirm(workspace, &memory, &findings) {
        ui::warn(&format!("the file was confirmed, but your review of it was not recorded: {e}"));
    }
    brok_index::check_memories(workspace, [&mut memory]);
    if args.json {
        return print_json(&memory);
    }
    ui::success(&format!("Confirmed `{}` ({})", ui::printable(&memory.title), memory.scope.as_str()));
    ui::hint(&ui::printable(&memory.path.display().to_string()));
    if memory.knowledge.standing == Some(Standing::Repository) {
        ui::hint("it is a file of the repository: commit the change, so that your team reviews it");
    }
    Ok(())
}

/// The whole memory, indented so that its text cannot pass for lines of brok,
/// and after it what accepting it does.
fn print_review(review: &Review) {
    let memory = &review.memory;
    println!("{}", style(ui::printable(&memory.title)).bold());
    println!("{}", style(ui::printable(&meta(memory))).dim());
    print_cautions(memory);
    if !memory.body.is_empty() {
        println!();
        for line in ui::printable_block(&memory.body).lines() {
            println!("  | {line}");
        }
    }
    print_record(memory);
    println!("\n{}", style(ui::printable(&memory.path.display().to_string())).dim());
    if review.to_global {
        println!("It moves to your global memories, which every workspace searches.");
    }
    for entry in &review.renew {
        let entry = entry.split(" @").next().unwrap_or(entry);
        println!("{}", ui::printable(&format!("It records what {entry} holds now.")));
    }
    if matches!(memory.knowledge.stated(), Status::NeedsReview | Status::Stale) {
        println!("It will no longer be marked {}.", memory.knowledge.stated().as_str());
    }
    for other in &review.replaces {
        let line = format!("It supersedes `{}` ({}, {})", other.title, other.scope.as_str(), other.id);
        println!("{}", style(ui::printable(&line)).yellow());
    }
}
