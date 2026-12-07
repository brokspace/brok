//! `brok trust`: agreeing to what a repository's files ask of this machine.

use std::path::Path;

use anyhow::{Context, Result, bail};
use brok_core::config::LlmConfig;
use brok_core::members::Member;
use brok_core::trust::{KeyUse, Trust};
use brok_core::user::UserConfig;
use brok_core::{Link, Workspace};
use brok_shard::{InstalledShard, Registry, SYSTEM_AGENT};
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

/// The first brok-agent that runs agent CLIs itself.
const AGENT_RUNS_CLIS: semver::Version = semver::Version::new(0, 10, 0);

/// `llm` as `shard` receives it, from the `approved` providers. brok-agent,
/// which runs agent CLIs, gets them all; any other shard, and an older agent,
/// gets them without the CLIs, since it expects every provider to have a
/// `base_url`.
pub fn llm_for(shard: &InstalledShard, approved: &LlmConfig) -> LlmConfig {
    if shard.manifest.name == SYSTEM_AGENT && shard.manifest.version >= AGENT_RUNS_CLIS {
        approved.clone()
    } else {
        without_cli(approved.clone())
    }
}

/// `llm` as the JSON a shard receives. `fallback` stays one name, the first,
/// so a shard built before the chain still reads the section; with more than
/// one, `fallback_chain` carries them all, in order.
pub fn shard_llm_value(llm: &LlmConfig) -> serde_json::Result<serde_json::Value> {
    let mut value = serde_json::to_value(llm)?;
    if llm.fallback.len() > 1 {
        value["fallback"] = serde_json::json!(llm.fallback[0]);
        value["fallback_chain"] = serde_json::json!(llm.fallback);
    }
    Ok(value)
}

/// `llm` without its agent CLIs, and without names that pointed at them: a
/// `default` that named one becomes the first fallback, `ollama` or the first
/// provider left (empty when none is), and such roles and fallbacks are
/// dropped, so a shard never asks for a provider it was not given.
pub fn without_cli(mut llm: LlmConfig) -> LlmConfig {
    llm.providers.retain(|_, provider| !provider.is_cli());
    let known = |name: &str| llm.providers.contains_key(name);
    llm.fallback.retain(|name| known(name));
    llm.roles.retain(|_, name| known(name));
    if !known(&llm.default) {
        llm.default = llm
            .fallback
            .first()
            .cloned()
            .or_else(|| known("ollama").then(|| "ollama".to_owned()))
            .or_else(|| llm.providers.keys().next().cloned())
            .unwrap_or_default();
    }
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

/// Records a shard the user just installed, or one brok installed itself,
/// with the secrets its manifest asks for: the user saw them listed when
/// agreeing.
pub fn approve_shard(root: &Path, shard: &InstalledShard) -> Result<()> {
    let Some(program) = shard.executable().filter(|program| program.is_file()) else { return Ok(()) };
    let trust = Trust::user().context("no configuration directory to record the approval in")?;
    trust.allow_shard(root, &shard.manifest.name, &shard.dir, &program)?;
    for secret in &shard.secrets {
        trust.allow_secret(root, &shard.manifest.name, secret)?;
    }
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
        if !shard.secrets.is_empty() {
            println!("    secrets:         {} (consent, not protection)", shard.secrets.join(", "));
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

#[cfg(test)]
mod cli_tests {
    use super::*;
    use brok_core::config::{LlmProvider, ProviderKind};
    use std::collections::BTreeMap;

    #[test]
    fn only_a_brok_agent_that_runs_agent_clis_gets_them() {
        let cli = LlmProvider {
            kind: ProviderKind::Cli,
            command: Some("claude".into()),
            ..LlmProvider::openai("", "sonnet")
        };
        let llm = LlmConfig {
            default: "claude".into(),
            providers: BTreeMap::from([
                ("claude".into(), cli),
                ("lm".into(), LlmProvider::openai("http://localhost:1234/v1", "m")),
            ]),
            fallback: Vec::new(),
            roles: BTreeMap::from([("shard:acme".into(), "claude".into())]),
        };
        let given = llm_for(&installed(SYSTEM_AGENT, "0.10.0"), &llm);
        assert_eq!(given, llm, "default and shard role included");
        for other in [installed(SYSTEM_AGENT, "0.9.0"), installed("acme", "1.0.0")] {
            let given = llm_for(&other, &llm);
            assert_eq!(given.providers.keys().collect::<Vec<_>>(), ["lm"], "{}", other.manifest.name);
            assert!(given.roles.is_empty() && given.default == "lm");
        }
    }

    fn installed(name: &str, version: &str) -> InstalledShard {
        let json = serde_json::json!({ "name": name, "version": version, "entrypoint": "bin/x" });
        InstalledShard {
            manifest: brok_sdk::ShardManifest::from_json(&json.to_string()).unwrap(),
            dir: std::path::PathBuf::new(),
            lock: None,
            secrets: Vec::new(),
        }
    }

    #[test]
    fn shards_never_get_names_of_agent_clis() {
        let cli = LlmProvider {
            kind: ProviderKind::Cli,
            command: Some("claude".into()),
            ..LlmProvider::openai("", "sonnet")
        };
        let local = LlmProvider::openai("http://localhost:1234/v1", "m");
        let llm = LlmConfig {
            default: "claude".into(),
            providers: BTreeMap::from([("claude".into(), cli), ("lm".into(), local)]),
            fallback: vec!["claude".into()],
            roles: BTreeMap::from([("reviewer".into(), "claude".into()), ("planner".into(), "lm".into())]),
        };
        let shard = without_cli(llm.clone());
        assert_eq!(shard.default, "lm");
        assert!(shard.fallback.is_empty());
        assert_eq!(shard.roles, BTreeMap::from([("planner".into(), "lm".into())]));
        assert!(!shard.providers.contains_key("claude"));

        // A chain keeps its other entries, in order.
        let mut chained = llm.clone();
        chained.providers.insert("other".into(), LlmProvider::openai("http://localhost:1/v1", "m"));
        chained.fallback = vec!["other".into(), "claude".into(), "lm".into()];
        let shard = without_cli(chained);
        assert_eq!(shard.fallback, ["other", "lm"]);
        assert_eq!(shard.default, "other");
        let sent = shard_llm_value(&shard).unwrap();
        assert_eq!(sent["fallback"], "other", "one name, as shards built before the chain expect");
        assert_eq!(sent["fallback_chain"], serde_json::json!(["other", "lm"]));
        let mut single = shard;
        single.fallback.truncate(1);
        let sent = shard_llm_value(&single).unwrap();
        assert_eq!(sent["fallback"], "other");
        assert!(sent.get("fallback_chain").is_none());

        let mut only_cli = llm;
        only_cli.providers.remove("lm");
        let shard = without_cli(only_cli);
        assert!(shard.providers.is_empty() && shard.default.is_empty() && shard.roles.is_empty());
    }
}
