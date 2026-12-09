//! `brok workspace`: the Meta Workspace (ADR 0014). Register independent
//! repositories as members of this workspace, relate them, and see their
//! state. Opt-in: a workspace without members behaves as before, and members
//! are never written to.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use brok_core::Workspace;
use brok_core::members::{self, Member, MemberState, Registration, RelationKind, Relationship};
use brok_core::provider::default_source_control;
use clap::Subcommand;
use console::style;
use serde_json::json;

use crate::ui;

/// `brok workspace` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Register a repository (a directory on this machine) as a member.
    Add(AddArgs),
    /// List the members and their relationships.
    List(JsonArgs),
    /// Show each member's state: repository, changes, whether it has its own Brokspace.
    Status(JsonArgs),
    /// Clone or pull the git members, and index them and the directories without a Brokspace.
    Sync(SyncArgs),
    /// Unregister a member (a directory is never touched; the clone and index of a git member are removed).
    Remove(RemoveArgs),
    /// Record that one member relates to another (`brok workspace relate web consumes_api api`).
    Relate(RelateArgs),
    /// Remove a recorded relationship.
    Unrelate(RelateArgs),
    /// List repositories next to this workspace (or in a directory) that are not members yet.
    Discover(DiscoverArgs),
    /// Write a handover document: repositories, shared memories, skills and shards.
    Export(super::export::Args),
}

/// Arguments of `brok workspace add`.
#[derive(Debug, clap::Args)]
pub struct AddArgs {
    /// A directory on this machine (absolute or relative to this workspace)
    /// or a git URL, which brok clones read only and indexes itself.
    target: String,
    /// Branch of a git URL (the remote's default when absent).
    #[arg(long)]
    branch: Option<String>,
    /// Only write brok.yml; clone and index later with `brok workspace sync`.
    #[arg(long)]
    no_fetch: bool,
    /// Member id (default: the directory name, as lowercase kebab-case).
    #[arg(long)]
    id: Option<String>,
    /// Display name.
    #[arg(long)]
    name: Option<String>,
    /// What it is and how it relates to the rest (helps the LLM).
    #[arg(short, long)]
    description: Option<String>,
    /// Print JSON.
    #[arg(long)]
    json: bool,
    /// In an isolated workspace: add it without asking.
    #[arg(short, long)]
    yes: bool,
}

/// Arguments of `brok workspace sync`.
#[derive(Debug, clap::Args)]
pub struct SyncArgs {
    /// Member ids (default: every git member).
    ids: Vec<String>,
    /// Drop the indexes brok keeps for them and build them again.
    #[arg(long)]
    rebuild: bool,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// `--json` only.
#[derive(Debug, clap::Args)]
pub struct JsonArgs {
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok workspace remove`.
#[derive(Debug, clap::Args)]
pub struct RemoveArgs {
    /// Member id.
    id: String,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok workspace relate` and `unrelate`.
#[derive(Debug, clap::Args)]
pub struct RelateArgs {
    /// Source member id.
    from: String,
    /// depends_on, consumes_api, publishes_api, uses_library, deploys_with, tests or shares_contract_with.
    kind: String,
    /// Target member id.
    to: String,
}

/// Arguments of `brok workspace discover`.
#[derive(Debug, clap::Args)]
pub struct DiscoverArgs {
    /// Directory to look in (default: the parent of this workspace).
    dir: Option<PathBuf>,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

pub async fn run(cwd: &Path, command: Command) -> Result<()> {
    let mut workspace = super::workspace(cwd)?;
    match command {
        Command::Add(args) => add(&mut workspace, args).await,
        Command::Sync(args) => sync(&workspace, &args).await,
        Command::List(args) => list(&workspace, args.json),
        Command::Status(args) => status(&workspace, args.json),
        Command::Remove(args) => remove(&mut workspace, &args),
        Command::Relate(args) => relate(&mut workspace, &args, true),
        Command::Unrelate(args) => relate(&mut workspace, &args, false),
        Command::Discover(args) => discover(&workspace, &args),
        Command::Export(args) => super::export::run(&workspace, &args),
    }
}

async fn add(workspace: &mut Workspace, args: AddArgs) -> Result<()> {
    let mut config = workspace.config().clone();
    let description = args.description.filter(|d| !d.trim().is_empty());
    let name = args.name.filter(|n| !n.trim().is_empty());
    let is_git = members::looks_like_git_url(&args.target) && !workspace.root().join(&args.target).is_dir();
    if args.branch.is_some() && !is_git {
        bail!("--branch only applies to a git URL");
    }
    let registration = if is_git {
        members::register_git(
            &mut config.workspace.members,
            &args.target,
            args.branch,
            args.id.as_deref(),
            name,
            description,
        )?
    } else {
        members::register(
            workspace.root(),
            &mut config.workspace.members,
            Path::new(&args.target),
            args.id.as_deref(),
            name,
            description,
        )?
    };
    let (id, changed) = match &registration {
        Registration::Added { id } => (id.clone(), true),
        Registration::Existing { id } => (id.clone(), false),
    };
    // Only touch brok.yml when something changed, so repeating the command is a true no-op.
    if changed {
        super::outside::confirm(workspace, &args.target, args.yes, args.json)?;
        config.validate()?;
        workspace.save_config(config)?;
        // Adding it is the user's own approval to read it.
        if let Some(source) = Member::all(workspace).into_iter().find(|m| m.id == id).and_then(|m| m.blocked) {
            super::trust::approve_folder(workspace, &source)?;
        }
    }
    let mut synced = None;
    let managed = Member::all(workspace).iter().any(|m| m.id == id && m.as_link(workspace.root()).is_some());
    if managed && changed && !args.no_fetch {
        // Clone and index now, like `brok link add`; a failure leaves the registration in place.
        let results = sync_members(workspace, std::slice::from_ref(&id), false, !args.json).await?;
        synced = results.into_iter().next();
    }
    if args.json {
        println!("{}", json!({ "id": id, "added": changed, "sync": synced }));
    } else if changed {
        ui::success(&format!("Registered `{id}`"));
        if managed && args.no_fetch {
            ui::hint(&format!("brok workspace sync {id}   (index it)"));
        }
    } else {
        ui::step(&format!("`{id}` is already a member"));
    }
    Ok(())
}

/// Clones or pulls the `git` members and indexes them and the directories
/// without a Brokspace of their own (all, or the ids given). Nothing is
/// written in a member: clones and indexes are in `members/<id>/` of the workspace state.
pub(crate) async fn sync_members(
    workspace: &Workspace,
    ids: &[String],
    rebuild: bool,
    verbose: bool,
) -> Result<Vec<serde_json::Value>> {
    let all = Member::all(workspace);
    for id in ids {
        match all.iter().find(|m| &m.id == id) {
            None => bail!("no member `{id}` (see `brok workspace list`)"),
            Some(m) if m.is_workspace() => {
                bail!("`{id}` has a Brokspace of its own: run `brok index` in {}", m.root.display())
            }
            Some(m) if m.as_link(workspace.root()).is_none() => {
                bail!("`{id}` is inside this workspace: `brok index` already covers it")
            }
            Some(_) => {}
        }
    }
    let mut results = Vec::new();
    // A directory that is gone is reported when asked for, not on every sync.
    for member in all.iter().filter(|m| ids.contains(&m.id) || (ids.is_empty() && (m.is_git() || m.root.is_dir()))) {
        let Some(link) = member.as_link(workspace.root()) else { continue };
        let value = match super::link::sync_one(workspace, &link, "brok workspace sync", rebuild, verbose).await {
            Ok(mut value) => {
                value["id"] = json!(member.id);
                value
            }
            Err(e) => {
                if verbose {
                    ui::warn(&format!("{}: {e:#}", member.id));
                }
                json!({ "id": member.id, "error": format!("{e:#}") })
            }
        };
        results.push(value);
    }
    Ok(results)
}

async fn sync(workspace: &Workspace, args: &SyncArgs) -> Result<()> {
    let results = sync_members(workspace, &args.ids, args.rebuild, !args.json).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&results)?);
    } else if results.is_empty() {
        ui::step("no members for brok to index: those with a Brokspace of their own are indexed by it");
    }
    if results.iter().any(|r| r.get("error").is_some()) {
        bail!("some members could not be synced");
    }
    Ok(())
}

fn remove(workspace: &mut Workspace, args: &RemoveArgs) -> Result<()> {
    let mut config = workspace.config().clone();
    let Some(removed) = config.workspace.members.remove(&args.id) else {
        bail!("no member `{}` (see `brok workspace list`)", args.id);
    };
    config.workspace.relationships.retain(|r| r.from != args.id && r.to != args.id);
    workspace.save_config(config)?;
    // Only what brok made, `members/<id>/` of the workspace state. A member's own directory is never touched.
    let dir = Member::managed_dir(workspace.root(), &args.id);
    let mut had_state = dir.is_dir();
    if had_state && let Err(e) = brok_core::fsutil::not_out_of_project(workspace.root(), &dir) {
        ui::warn(&e.to_string());
        had_state = false;
    }
    if had_state {
        std::fs::remove_dir_all(&dir).map_err(|e| anyhow::anyhow!("cannot remove {}: {e}", dir.display()))?;
    }
    if args.json {
        println!("{}", json!({ "removed": args.id }));
    } else {
        let note = match (removed.git.is_some(), had_state) {
            (true, _) => "its clone and index were removed",
            (false, true) => "the index brok kept for it was removed; its directory was not touched",
            (false, false) => "its directory was not touched",
        };
        ui::success(&format!("Unregistered `{}` ({note})", args.id));
    }
    Ok(())
}

fn relate(workspace: &mut Workspace, args: &RelateArgs, add: bool) -> Result<()> {
    let Some(kind) = RelationKind::parse(&args.kind) else {
        bail!(
            "unknown relationship `{}` (depends_on, consumes_api, publishes_api, uses_library, deploys_with, tests, shares_contract_with)",
            args.kind
        );
    };
    let edge = Relationship { from: args.from.clone(), kind, to: args.to.clone() };
    let mut config = workspace.config().clone();
    let exists = config.workspace.relationships.contains(&edge);
    if add {
        if exists {
            ui::step("already recorded");
            return Ok(());
        }
        config.workspace.relationships.push(edge);
        config.workspace.relationships.sort();
        config.validate()?; // unknown members, self edges
        workspace.save_config(config)?;
        ui::success(&format!("{} {} {}", args.from, args.kind, args.to));
    } else {
        if !exists {
            bail!("no such relationship");
        }
        config.workspace.relationships.retain(|r| *r != edge);
        workspace.save_config(config)?;
        ui::success("Removed");
    }
    Ok(())
}

fn list(workspace: &Workspace, json: bool) -> Result<()> {
    let config = &workspace.config().workspace;
    if json {
        let members: Vec<_> = Member::all(workspace)
            .iter()
            .map(|m| json!({ "id": m.id, "name": m.name, "path": m.config.path, "git": m.config.git, "branch": m.config.branch, "root": m.root, "description": m.config.description }))
            .collect();
        let relationships: Vec<_> = config
            .relationships
            .iter()
            .map(|r| json!({ "from": r.from, "kind": r.kind.as_str(), "to": r.to }))
            .collect();
        println!("{}", serde_json::to_string_pretty(&json!({ "members": members, "relationships": relationships }))?);
        return Ok(());
    }
    if config.members.is_empty() {
        ui::step("no members: `brok workspace add <path>` (a workspace without members works as before)");
        return Ok(());
    }
    for member in Member::all(workspace) {
        println!(
            "  {:<20} {}",
            style(ui::printable(&member.id)).bold(),
            ui::printable(member.config.git.as_deref().unwrap_or(&member.config.path))
        );
        if let Some(description) = &member.config.description {
            println!("  {:<20} {}", "", style(ui::printable(description)).dim());
        }
    }
    for edge in &config.relationships {
        println!("  {} {} {}", ui::printable(&edge.from), style(edge.kind.as_str()).cyan(), ui::printable(&edge.to));
    }
    Ok(())
}

fn status(workspace: &Workspace, json: bool) -> Result<()> {
    let provider = default_source_control();
    let mut rows = Vec::new();
    for member in Member::all(workspace) {
        let state = member.state();
        let (changes, head) = if state == MemberState::Repository {
            (
                provider.status(&member.root).ok().map(|c| c.len()),
                provider.head_revision(&member.root).ok().flatten().map(|r| r.0.chars().take(8).collect::<String>()),
            )
        } else {
            (None, None)
        };
        rows.push((member.id.clone(), member.is_workspace(), state, changes, head));
    }
    if json {
        let out: Vec<_> = rows
            .iter()
            .map(|(id, own, state, changes, head)| {
                json!({ "id": id, "state": state, "has_own_brokspace": own, "uncommitted_changes": changes, "head": head })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    if rows.is_empty() {
        ui::step("no members: `brok workspace add <path>`");
    }
    for (id, own, state, changes, head) in rows {
        let label = match state {
            MemberState::Repository => style("repository").green(),
            MemberState::Directory => style("directory").yellow(),
            MemberState::Missing => style("missing").red(),
            MemberState::NotCloned => style("not cloned").yellow(),
            MemberState::NotApproved => style("not approved").yellow(),
        };
        let detail = match (changes, head) {
            (Some(n), Some(h)) => format!("{h}, {n} uncommitted change(s)"),
            (Some(n), None) => format!("no commits, {n} uncommitted change(s)"),
            _ => String::new(),
        };
        let own = if own { "own brokspace" } else { "" };
        println!("  {:<20} {:<10} {:<14} {}", style(ui::printable(&id)).bold(), label, own, ui::printable(&detail));
    }
    Ok(())
}

fn discover(workspace: &Workspace, args: &DiscoverArgs) -> Result<()> {
    let dir = match &args.dir {
        Some(dir) if dir.is_absolute() => dir.clone(),
        Some(dir) => workspace.root().join(dir),
        None => workspace.root().parent().map(Path::to_path_buf).unwrap_or_else(|| workspace.root().to_path_buf()),
    };
    let found = members::discover(workspace.root(), &dir, &workspace.config().workspace.members);
    if args.json {
        let paths: Vec<_> = found.iter().map(|p| p.display().to_string()).collect();
        println!("{}", serde_json::to_string_pretty(&paths)?);
        return Ok(());
    }
    if found.is_empty() {
        ui::step(&format!("no unregistered repositories in {}", ui::printable(&dir.display().to_string())));
    }
    for path in found {
        println!("  {}", ui::printable(&path.display().to_string()));
    }
    Ok(())
}
