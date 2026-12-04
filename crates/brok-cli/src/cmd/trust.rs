//! `brok trust`: agreeing to what a repository's files ask of this machine.

use std::path::Path;

use anyhow::{Context, Result, bail};
use brok_core::Workspace;
use brok_core::trust::{KeyUse, Trust};
use brok_core::user::UserConfig;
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
        Ok(Self { shards, keys })
    }

    /// Whether there is nothing to agree to.
    pub fn is_empty(&self) -> bool {
        self.shards.is_empty() && self.keys.is_empty()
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
        shards.chain(keys).collect()
    }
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
    println!("\nA shard is a program that runs as you. Approve only what you trust.");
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
    ui::success("Approved. Run `brok restart` to apply it.");
    Ok(())
}
