//! `brok trust`: agreeing to what a repository's files ask of this machine.

use std::path::Path;

use anyhow::{Context, Result, bail};
use brok_core::config::LlmConfig;
use brok_core::members::Member;
use brok_core::trust::{KeyUse, Trust};
use brok_core::user::UserConfig;
use brok_core::{Link, Workspace};
use brok_shard::{InstalledShard, Registry};
use console::style;

use crate::ui;

/// Arguments of `brok trust`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Approve without asking (for CI, in a repository you control).
    #[arg(short, long)]
    yes: bool,
}

/// What this workspace asks for and the user has not agreed to.
#[derive(Debug, Default)]
pub struct Pending {
    /// Shards with a program that brok does not start.
    pub shards: Vec<InstalledShard>,
    /// Keys that shards do not receive.
    pub keys: Vec<KeyUse>,
    /// Model servers that get nothing.
    pub servers: Vec<String>,
    /// Folders outside the project that are not read, with what asks for them.
    pub folders: Vec<(String, String)>,
}

impl Pending {
    /// Reads it. Without a configuration directory nothing can be agreed to.
    pub fn of(workspace: &Workspace) -> Result<Self> {
        let trust = Trust::user();
        let shards = Registry::new(workspace.paths())
            .list()?
            .into_iter()
            .filter(|shard| workspace.config().shard_enabled(&shard.manifest.name))
            .filter(|shard| {
                shard.is_runnable() && !trust.as_ref().is_some_and(|t| approved(t, workspace.root(), shard))
            })
            .collect();
        let llm = &workspace.config().llm;
        let keys = match &trust {
            Some(trust) => trust.pending_keys(workspace.root(), llm, UserConfig::load().llm.as_ref()),
            None => Trust::at(Path::new("")).pending_keys(workspace.root(), llm, None),
        };
        Ok(Self { shards, keys, servers: pending_servers(workspace), folders: pending_folders(workspace) })
    }

    /// Whether there is nothing to agree to.
    pub fn is_empty(&self) -> bool {
        self.shards.is_empty() && self.keys.is_empty() && self.servers.is_empty() && self.folders.is_empty()
    }

    /// One line per thing waiting.
    pub fn lines(&self) -> Vec<String> {
        let shards = self.shards.iter().map(|shard| {
            format!("shard `{}` is not started: you have not approved it on this machine", shard.manifest.name)
        });
        let keys = self.keys.iter().map(|used| {
            format!(
                "{} is withheld: brok.yml sends it to {}, which you have not approved",
                used.variable, used.base_url
            )
        });
        let servers = self.servers.iter().map(|url| match url.strip_prefix("cli:") {
            Some(command) => {
                format!("the agent CLI `{command}` is not started: you have not approved it on this machine")
            }
            None => format!("the model server {url} is not used: you have not approved it on this machine"),
        });
        let folders = self
            .folders
            .iter()
            .map(|(asked, source)| format!("{asked} is not read: you have not approved {source} on this machine"));
        shards.chain(keys).chain(servers).chain(folders).collect()
    }
}

fn pending_servers(workspace: &Workspace) -> Vec<String> {
    let trust = Trust::user().unwrap_or_else(|| Trust::at(Path::new("")));
    trust.pending_servers(workspace.root(), &workspace.config().llm, UserConfig::load().llm.as_ref())
}

fn pending_folders(workspace: &Workspace) -> Vec<(String, String)> {
    let links = Link::all(workspace).into_iter().filter_map(|l| Some((format!("link `{}`", l.name), l.blocked?)));
    let members = Member::all(workspace).into_iter().filter_map(|m| Some((format!("member `{}`", m.id), m.blocked?)));
    let obsidian = &workspace.config().memory.obsidian;
    let vault = obsidian.vault.as_deref().map(str::trim).filter(|v| !v.is_empty()).and_then(|vault| {
        let source = brok_core::links::absolute(workspace.root(), vault).to_string_lossy().into_owned();
        (!workspace.paths().may_read(&source)).then(|| ("the Obsidian vault".to_owned(), source))
    });
    links.chain(members).chain(vault).collect()
}

/// `llm` as shards receive it: without the providers whose server the user has
/// not agreed to.
pub fn approved_llm(workspace: &Workspace) -> LlmConfig {
    let pending = pending_servers(workspace);
    let mut llm = workspace.config().llm.clone();
    llm.providers.retain(|_, provider| !pending.contains(&provider.endpoint()));
    llm
}

/// `llm` as shards receive it: the approved providers, without agent CLIs.
/// brok runs those itself (`brok ask`); an agent that reads `llm` expects
/// every provider to have a `base_url`.
pub fn shard_llm(workspace: &Workspace) -> LlmConfig {
    let mut llm = approved_llm(workspace);
    llm.providers.retain(|_, provider| !provider.is_cli());
    llm
}

/// Records a folder or local repository the user just added themselves.
pub fn approve_folder(workspace: &Workspace, source: &str) -> Result<()> {
    let trust = Trust::user().context("no configuration directory to record the approval in")?;
    trust.allow_folder(workspace.root(), source)?;
    Ok(())
}

/// Says what is waiting for approval, if anything.
pub fn warn_pending(workspace: &Workspace) {
    let Ok(pending) = Pending::of(workspace) else { return };
    for line in pending.lines() {
        ui::warn(&line);
    }
    if !pending.is_empty() {
        ui::hint("brok trust    # see what this repository asks for, and approve it");
    }
}

fn approved(trust: &Trust, root: &Path, shard: &InstalledShard) -> bool {
    shard.executable().is_some_and(|program| trust.shard(root, &shard.manifest.name, &shard.dir, &program))
}

/// Records a shard the user just installed, or one brok installed itself.
pub fn approve_shard(root: &Path, shard: &InstalledShard) -> Result<()> {
    let Some(program) = shard.executable().filter(|program| program.is_file()) else { return Ok(()) };
    let trust = Trust::user().context("no configuration directory to record the approval in")?;
    trust.allow_shard(root, &shard.manifest.name, &shard.dir, &program)?;
    Ok(())
}

pub fn run(cwd: &Path, args: &Args) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let pending = Pending::of(&workspace)?;
    if pending.is_empty() {
        ui::success("Nothing here is waiting for your approval");
        return Ok(());
    }
    let trust = Trust::user().context("no configuration directory to record the approval in")?;
    println!("{}", style("This repository asks for:").bold());
    for shard in &pending.shards {
        println!("\n  run the shard {} {}", style(&shard.manifest.name).cyan().bold(), shard.manifest.version);
        println!("  from {}", shard.dir.display());
        for line in shard.manifest.capability_report() {
            println!("    {line}");
        }
    }
    for used in &pending.keys {
        println!("\n  send your {} to {}", style(&used.variable).cyan().bold(), style(&used.base_url).bold());
    }
    for url in &pending.servers {
        match url.strip_prefix("cli:") {
            Some(command) => println!(
                "\n  run the agent CLI {} with your questions and what brok read",
                style(command).cyan().bold()
            ),
            None => println!("\n  send your questions, with what brok read, to {}", style(url).bold()),
        }
    }
    for (asked, source) in &pending.folders {
        println!("\n  read {} ({asked})", style(source).bold());
    }
    println!("\nA shard or an agent CLI is a program that runs as you. Approve only what you trust.");
    if !args.yes {
        if !ui::interactive() {
            bail!("not a terminal: pass --yes to approve what is listed above");
        }
        let agreed = dialoguer::Confirm::new().with_prompt("Approve all of it?").default(false).interact()?;
        if !agreed {
            bail!("nothing was approved");
        }
    }
    for shard in &pending.shards {
        approve_shard(workspace.root(), shard)?;
    }
    for used in &pending.keys {
        trust.allow_key(workspace.root(), used)?;
    }
    for url in &pending.servers {
        trust.allow_server(workspace.root(), url)?;
    }
    for (_, source) in &pending.folders {
        trust.allow_folder(workspace.root(), source)?;
    }
    ui::success("Approved. Run `brok restart` to apply it.");
    Ok(())
}
