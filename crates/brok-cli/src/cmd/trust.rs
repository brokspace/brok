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
    /// The Obsidian vault brok does not write to, or read when it is outside
    /// the project.
    pub vault: Option<String>,
    /// Whether the vault itself was approved and only its settings changed.
    pub vault_changed: bool,
    /// The review of changed files by a model that `brok.yml` turns on for
    /// brok-agent (its settings as JSON), which is not started.
    pub review: Option<String>,
    /// MCP integrations of `brok.yml` not approved here as they are now: brok does not write them into the agents'
    /// MCP files, and `brok integration exec` does not start them.
    pub integrations: Vec<String>,
}

impl Pending {
    /// Reads it. Without a configuration directory nothing can be agreed to.
    pub fn of(workspace: &Workspace) -> Result<Self> {
        let trust = Trust::user();
        // Global tools too: each workspace approves them for itself, like an install.
        let shards = Registry::visible(workspace.paths(), workspace.config())?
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
        let vault = brok_core::memory::unapproved_vault(workspace.paths(), workspace.config());
        let review = pending_review(workspace);
        let (_, integrations) = crate::cmd::integration::split_approved(workspace)?;
        Ok(Self {
            integrations,
            shards,
            keys,
            servers: pending_servers(workspace),
            folders: pending_folders(workspace),
            vault_changed: vault.is_some()
                && brok_core::memory::vault_pending(workspace.paths(), workspace.config())
                    .is_some_and(|pending| pending.settings_changed),
            vault,
            review,
        })
    }

    /// Whether there is nothing to agree to.
    pub fn is_empty(&self) -> bool {
        self.shards.is_empty()
            && self.keys.is_empty()
            && self.servers.is_empty()
            && self.folders.is_empty()
            && self.vault.is_none()
            && self.review.is_none()
            && self.integrations.is_empty()
    }

    /// One line per thing waiting.
    pub fn lines(&self) -> Vec<String> {
        let shards = self.shards.iter().map(|shard| {
            format!("shard `{}` is not started: you have not approved it on this machine", shard.manifest.name)
        });
        let private = self.folders.iter().filter(|(asked, _)| asked.starts_with(PRIVATE));
        let shards = shards.chain(private.map(|(what, folder)| {
            format!("brok does not write {what} into the repository: you have not approved {folder} on this machine")
        }));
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
            .filter(|(asked, _)| !asked.starts_with(PRIVATE))
            .map(|(asked, source)| format!("{asked} is not read: you have not approved {source} on this machine"));
        let vault = self.vault.iter().map(|source| {
            if self.vault_changed {
                format!("the Obsidian vault {source} gives no results: its settings in brok.yml changed since you approved them")
            } else {
                format!("the Obsidian vault waits for your approval: {source} is not approved on this machine")
            }
        });
        let review = self.review.iter().map(|_| {
            "the review of your changed files by a model is off: brok.yml turns it on, which sends them to the model, \
             and you have not approved it on this machine"
                .to_owned()
        });
        let integrations = self.integrations.iter().map(|name| {
            format!(
                "the MCP integration `{name}` is not given to your coding agents: you have not approved it on this \
                 machine as brok.yml describes it"
            )
        });
        shards.chain(keys).chain(servers).chain(folders).chain(vault).chain(review).chain(integrations).collect()
    }
}

fn pending_servers(workspace: &Workspace) -> Vec<String> {
    let trust = Trust::user().unwrap_or_else(|| Trust::at(Path::new("")));
    trust.pending_servers(workspace.root(), &workspace.config().llm, UserConfig::load().llm.as_ref())
}

/// The pre-indexation review that `brok.yml` turns on for brok-agent, when the
/// user has not agreed to it: it sends every changed file that matches to a
/// model, the one `provider` names or the default, which may be a hosted one or an
/// agent CLI that runs with the user's login.
fn pending_review(workspace: &Workspace) -> Option<String> {
    let scope = brok_core::trust::review_scope(&workspace.config().shard_settings(SYSTEM_AGENT))?;
    let agreed = Trust::user().is_some_and(|trust| trust.review(workspace.root(), &scope));
    (!agreed).then_some(scope)
}

/// The settings `name` receives: those of `brok.yml`, except that brok-agent's
/// review of changed files stays off until the user agrees to it.
pub fn shard_settings(workspace: &Workspace, name: &str) -> serde_json::Value {
    let mut settings = workspace.config().shard_settings(name);
    if name == SYSTEM_AGENT && pending_review(workspace).is_some() {
        settings["review"]["enabled"] = serde_json::Value::Bool(false);
    }
    settings
}

/// Starts the name of an entry of [`Pending::folders`] that is about writing
/// private data into the project, not reading a folder.
const PRIVATE: &str = "your ";

fn pending_folders(workspace: &Workspace) -> Vec<(String, String)> {
    let private = brok_core::state::unapproved_private(workspace.paths());
    let private = private.into_iter().map(|(what, folder)| (format!("{PRIVATE}{what}"), folder));
    let links = Link::all(workspace).into_iter().filter_map(|l| Some((format!("link `{}`", l.name), l.blocked?)));
    let links = private.chain(links);
    let members = Member::all(workspace).into_iter().filter_map(|m| Some((format!("member `{}`", m.id), m.blocked?)));
    links.chain(members).collect()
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
        ui::warn(&ui::printable(&line));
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
    let (private, folders): (Vec<_>, Vec<_>) =
        pending.folders.iter().cloned().partition(|(asked, _)| asked.starts_with(PRIVATE));
    let pending = Pending { folders, ..pending };
    for (what, folder) in &private {
        println!("\n  keep {} in {}", style(what).cyan().bold(), style(folder).bold());
        println!("    it is inside this repository: git commits what is there with it");
    }
    for shard in &pending.shards {
        println!("\n  run the shard {} {}", style(&shard.manifest.name).cyan().bold(), shard.manifest.version);
        println!("  from {}", ui::printable(&shard.dir.display().to_string()));
        for line in shard.capability_report() {
            println!("    {}", ui::printable(&line));
        }
        let mode = workspace.config().shard_sandbox(&shard.manifest.name);
        let status = brok_shard::os_sandbox::assess(&shard.manifest, mode, &brok_shard::os_sandbox::Support::detect());
        for line in status.lines() {
            println!("    {}", ui::printable(&line));
        }
        if !shard.secrets.is_empty() {
            let secrets = ui::printable(&shard.secrets.join(", "));
            println!("    secrets:         {secrets} (consent, not protection)");
        }
    }
    for used in &pending.keys {
        let (variable, url) = (ui::printable(&used.variable), ui::printable(&used.base_url));
        println!("\n  send your {} to {}", style(variable).cyan().bold(), style(url).bold());
    }
    for url in &pending.servers {
        match url.strip_prefix("cli:") {
            Some(command) => println!(
                "\n  run the agent CLI {} with your questions and what brok read",
                style(ui::printable(command)).cyan().bold()
            ),
            None => println!("\n  send your questions, with what brok read, to {}", style(ui::printable(url)).bold()),
        }
    }
    for (asked, source) in &pending.folders {
        println!("\n  read {} ({})", style(ui::printable(source)).bold(), ui::printable(asked));
    }
    if let Some(source) = &pending.vault {
        let obsidian = &workspace.config().memory.obsidian;
        let can = if obsidian.read_only { "read" } else { "read and write notes in" };
        println!("\n  {can} {} (the Obsidian vault)", style(ui::printable(source)).bold());
        if !workspace.paths().contains(Path::new(source)) {
            // What brok.yml asks for now: a change of these asks again.
            let reads = match obsidian.search {
                brok_core::config::ObsidianSearch::Vault => "every note of the vault".to_owned(),
                brok_core::config::ObsidianSearch::Folder => {
                    format!("the folder `{}`", ui::printable(&obsidian.folder))
                }
            };
            if obsidian.read_only {
                println!("    reads {reads}; writes nothing");
            } else {
                println!("    reads {reads}; writes notes in the folder `{}`", ui::printable(&obsidian.folder));
            }
            if !obsidian.exclude.is_empty() {
                println!("    leaves out: {}", ui::printable(&obsidian.exclude.join(", ")));
            }
        }
        if workspace.paths().contains(Path::new(source)) {
            println!("    it is inside this repository: memories saved or exported there can be committed with it");
        }
    }
    if let Some(scope) = &pending.review {
        let review = serde_json::from_str::<serde_json::Value>(scope).unwrap_or_default();
        let list = |key: &str| {
            let items: Vec<&str> = review[key].as_array().into_iter().flatten().filter_map(|v| v.as_str()).collect();
            ui::printable(&items.join(", "))
        };
        let provider = review["provider"].as_str().unwrap_or("your default model");
        println!(
            "\n  send your changed files that match {} (not {}) to {} before they are indexed",
            style(list("include")).bold(),
            list("exclude"),
            style(ui::printable(provider)).cyan().bold()
        );
        println!(
            "    up to {} KiB of each; known token formats are masked, which is no guarantee",
            review["max_file_kb"]
        );
    }
    for name in &pending.integrations {
        let Some(entry) = workspace.config().integrations.get(name) else { continue };
        let target = match (&entry.url, &entry.command) {
            (Some(url), _) => format!("which sends what your agent gives it to {}", ui::printable(url)),
            (_, Some(command)) => {
                format!("which runs {} {} as you", ui::printable(command), ui::printable(&entry.args.join(" ")))
            }
            _ => String::new(),
        };
        println!(
            "\n  give your coding agents the MCP integration {} {target}",
            style(ui::printable(name)).cyan().bold()
        );
        for (variable, reference) in &entry.env {
            println!(
                "    with {} from {} (consent, not protection)",
                ui::printable(variable),
                ui::printable(reference)
            );
        }
        if let Some(token) = &entry.token {
            println!("    with your {} as a bearer token", ui::printable(token));
        }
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
    for (_, folder) in &private {
        trust.allow_folder(workspace.root(), folder)?;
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
    for source in pending.folders.iter().map(|(_, source)| source).chain(&pending.vault) {
        trust.allow_folder(workspace.root(), source)?;
    }
    if let Some(scope) = &pending.review {
        trust.allow_review(workspace.root(), scope)?;
    }
    if let Some(source) = &pending.vault {
        // With the settings it asks for, so a later change of them asks again.
        for scope in brok_core::memory::vault_scopes(Path::new(source), workspace.config()) {
            trust.allow_folder(workspace.root(), &scope)?;
        }
    }
    if !pending.integrations.is_empty() {
        let lock = brok_core::integrations::Lock::load(&workspace.paths().brokspace)?;
        for name in &pending.integrations {
            if let Some(entry) = workspace.config().integrations.get(name) {
                let digest = brok_core::integrations::approval_digest(entry, lock.integrations.get(name));
                trust.allow_integration(workspace.root(), name, &digest)?;
            }
        }
        ui::hint("brok setup agents    # write the approved integrations into your agents' MCP files");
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
            runtime: Vec::new(),
            global: false,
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
