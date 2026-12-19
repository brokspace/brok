//! `brok integration`: MCP integrations for every coding agent, from the Hub's vetted reference registry or added by
//! hand (ADR 0047).
//!
//! `brok.yml` (`integrations:`) is the single source of truth and `.brokspace/integrations.lock` pins what was
//! approved; `brok setup agents` writes both into each agent's MCP file. Nothing here ever writes a credential: only
//! names of variables and secrets.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use brok_core::Workspace;
use brok_core::integrations::{
    IntegrationEntry, IntegrationSource, Lock, Locked, Transport, ValueRef, approval_digest, digest,
};
use brok_core::trust::Trust;
use console::style;
use serde::Deserialize;

use crate::cmd::shard_hub::HubFlags;
use crate::integrations::{self as agents, Agent};
use crate::ui;

/// `brok integration` subcommands.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Add an MCP integration from the Hub's vetted registry (by name), or an unlisted one by hand with `--url` or
    /// `--command`. Shows what it asks for and needs your approval, then writes it into `brok.yml`, the lockfile and
    /// every coding agent's MCP file.
    Add(AddArgs),
    /// The integrations of this workspace and whether you approved them here.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove an integration from `brok.yml`, the lockfile and the agents' MCP files.
    #[command(alias = "rm")]
    Remove {
        /// Its name.
        name: String,
    },
    /// Start a stdio integration (what agents run): checks the approval, resolves `env` from your environment and the
    /// secret store, then runs the server.
    #[command(hide = true)]
    Exec {
        /// Its name.
        name: String,
    },
}

/// Arguments of `brok integration add`.
#[derive(Debug, clap::Args)]
pub struct AddArgs {
    /// The integration's name (its registry name, or the name to give one added by hand).
    pub name: String,
    /// Add an unlisted remote MCP server at this https:// address.
    #[arg(long, conflicts_with = "command")]
    pub url: Option<String>,
    /// With `--url`: the transport.
    #[arg(long, value_enum, default_value = "streamable-http", requires = "url")]
    pub transport: RemoteTransport,
    /// Add an unlisted local (stdio) MCP server: the program to start. Its arguments follow `--`.
    #[arg(long)]
    pub command: Option<String>,
    /// Arguments of `--command`.
    #[arg(last = true, requires = "command")]
    pub args: Vec<String>,
    /// For a remote server: the environment variable holding the token, sent as `Authorization: Bearer`.
    #[arg(long, value_name = "VAR")]
    pub token_env: Option<String>,
    /// For a stdio server: `VAR=env:NAME` or `VAR=secret:name` (repeatable). Names only, never values.
    #[arg(long = "env", value_name = "VAR=REF")]
    pub env: Vec<String>,
    /// The agents to write it into (default: the ones detected).
    #[arg(short, long, value_enum)]
    pub agent: Vec<Agent>,
    /// Approve without asking (for CI, in a repository you control).
    #[arg(short, long)]
    pub yes: bool,
    /// Read the registry from this file instead of the Hub.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["url", "command"])]
    pub registry: Option<std::path::PathBuf>,
    #[command(flatten)]
    pub hub: HubFlags,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum RemoteTransport {
    StreamableHttp,
    Sse,
}

pub async fn run(cwd: &Path, command: Command) -> Result<()> {
    match command {
        Command::Add(args) => add(cwd, args).await,
        Command::List { json } => list(cwd, json),
        Command::Remove { name } => remove(cwd, &name),
        Command::Exec { name } => exec(cwd, &name),
    }
}

// ---------------------------------------------------------------- registry --

/// One entry of the registry: the public part of a Hub `integration.json` (Hub ADR 0035).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryEntry {
    pub name: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub description: String,
    pub version: String,
    #[serde(default)]
    pub repository: String,
    #[serde(default)]
    pub publisher: Option<Publisher>,
    pub endpoint: Endpoint,
    pub auth: Auth,
    #[serde(default)]
    pub tools: Vec<Tool>,
    /// The Hub's capability digest (Hub ADR 0036), when the registry carries it.
    #[serde(default)]
    pub capability_digest: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Publisher {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
pub struct Endpoint {
    pub transport: String,
    pub url: String,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Auth {
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_server: Option<String>,
    #[serde(default)]
    pub scopes: Vec<Scope>,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
pub struct Scope {
    pub name: String,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub read_only: bool,
}

impl RegistryEntry {
    /// What a user grants: endpoint, auth method and server, scope names and tools (name and read-only flag), order
    /// independent. The Hub's digest when the registry carries one.
    pub fn capabilities(&self) -> String {
        if let Some(digest) = self.capability_digest.as_deref().filter(|d| !d.is_empty()) {
            return digest.to_owned();
        }
        let scopes: BTreeSet<&str> = self.auth.scopes.iter().map(|s| s.name.as_str()).collect();
        let tools: BTreeMap<&str, bool> = self.tools.iter().map(|t| (t.name.as_str(), t.read_only)).collect();
        digest(&(&self.endpoint, &self.auth.method, &self.auth.authorization_server, scopes, tools))
    }

    fn transport(&self) -> Result<Transport> {
        match self.endpoint.transport.as_str() {
            "streamable-http" => Ok(Transport::StreamableHttp),
            "sse" => Ok(Transport::Sse),
            other => bail!("the registry entry `{}` has a transport brok does not know: {other}", self.name),
        }
    }
}

/// Parses the registry document. Entries brok cannot read are skipped, never trusted.
pub fn parse_registry(document: &serde_json::Value) -> Result<Vec<RegistryEntry>> {
    if document.get("schemaVersion").and_then(serde_json::Value::as_u64) != Some(1) {
        bail!("the integration registry has a schemaVersion this brok does not know: update brok");
    }
    let entries = document.get("integrations").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
    Ok(entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value::<RegistryEntry>(entry).ok())
        .filter(|entry| brok_core::integrations::is_name(&entry.name))
        .filter(|entry| brok_core::integrations::is_endpoint(&entry.endpoint.url))
        .collect())
}

async fn registry(args: &AddArgs) -> Result<Vec<RegistryEntry>> {
    let document: serde_json::Value = match &args.registry {
        Some(file) => {
            let text = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
            serde_json::from_str(&text).with_context(|| format!("{} is not JSON", file.display()))?
        }
        None => {
            let target = crate::cmd::shard_hub::target(&args.hub);
            let hub = brok_shard::hub::Hub::new(Some(&target.url))?;
            hub.integration_registry().await.with_context(|| {
                format!("cannot read the integration registry of the Hub at {}; nothing was changed", target.url)
            })?
        }
    };
    parse_registry(&document)
}

// --------------------------------------------------------------------- add --

async fn add(cwd: &Path, args: AddArgs) -> Result<()> {
    let mut workspace = super::workspace(cwd)?;
    let root = workspace.root().to_path_buf();
    let name = args.name.clone();
    if !brok_core::integrations::is_name(&name) {
        bail!(
            "`{name}` is not an integration name: 2 to 39 lower case letters, digits and single dashes, not `brokspace`"
        );
    }
    let mut lock = Lock::load(&workspace.paths().brokspace)?;
    let (entry, locked, found) = if args.url.is_some() || args.command.is_some() {
        let (entry, locked) = manual(&args)?;
        (entry, locked, None)
    } else {
        if args.token_env.is_none() && !args.env.is_empty() {
            bail!("--env is for an integration added by hand with --command");
        }
        let entries = registry(&args).await?;
        let Some(found) = entries.into_iter().find(|e| e.name == name) else {
            bail!(
                "`{name}` is not in the vetted integration registry. Propose it on the Hub repository (issue form \
                 \"Integration registry entry\"), or add it by hand with --url or --command"
            );
        };
        let (entry, locked) = from_registry(&found, args.token_env.as_deref())?;
        (entry, locked, Some(found))
    };

    let mut config = workspace.config().clone();
    config.integrations.insert(name.clone(), entry.clone());
    config.validate().map_err(|e| anyhow::anyhow!("{e}"))?;

    // A server of that name that brok did not write stays the user's.
    if !lock.integrations.contains_key(&name)
        && let Some(server) = agents::declared_servers(&root).into_iter().find(|s| s.name == name)
    {
        bail!(
            "{} already declares an MCP server named `{name}` that brok did not write: pick another name or remove it",
            server.source
        );
    }

    show(&name, &entry, found.as_ref(), lock.integrations.get(&name));
    if !args.yes {
        if !ui::interactive() {
            bail!("not a terminal: pass --yes to approve the integration listed above");
        }
        let agreed = dialoguer::Confirm::new().with_prompt("Approve it?").default(false).interact()?;
        if !agreed {
            bail!("nothing was changed");
        }
    }

    workspace.save_config(config)?;
    lock.integrations.insert(name.clone(), locked);
    lock.save(&workspace.paths().brokspace)?;
    let trust = Trust::user().context("no configuration directory to record the approval in")?;
    trust.allow_integration(&root, &name, &approval_digest(&entry, lock.integrations.get(&name)))?;
    ui::success(&format!("{name} added to brok.yml and {}", brok_core::integrations::LOCK_FILE));

    let picked = if args.agent.is_empty() { agents::detect(&root) } else { args.agent.clone() };
    write_agents(&workspace, &picked)?;
    if let Some(found) = &found
        && found.auth.method == "oauth2"
    {
        ui::hint("This integration signs in with OAuth: your agent asks you to sign in the first time it connects.");
    }
    Ok(())
}

fn manual(args: &AddArgs) -> Result<(IntegrationEntry, Locked)> {
    let mut entry = IntegrationEntry { source: IntegrationSource::Manual, ..Default::default() };
    if let Some(url) = &args.url {
        if !args.env.is_empty() {
            bail!("--env is for a stdio server (--command); a remote one takes --token-env");
        }
        entry.transport = match args.transport {
            RemoteTransport::StreamableHttp => Transport::StreamableHttp,
            RemoteTransport::Sse => Transport::Sse,
        };
        entry.url = Some(url.clone());
        entry.token = args.token_env.as_ref().map(|v| format!("env:{v}"));
    } else {
        if args.token_env.is_some() {
            bail!("--token-env is for a remote server (--url); a stdio one takes --env VAR=env:NAME");
        }
        entry.transport = Transport::Stdio;
        entry.command = args.command.clone();
        entry.args = args.args.clone();
        for pair in &args.env {
            let Some((variable, reference)) = pair.split_once('=') else {
                bail!("--env takes VAR=env:NAME or VAR=secret:name, not `{pair}`");
            };
            if ValueRef::parse(reference).is_none() {
                bail!(
                    "--env {variable}= must be env:NAME or secret:name: brok.yml never holds a value (store one with \
                     `brok secret set`)"
                );
            }
            entry.env.insert(variable.to_owned(), reference.to_owned());
        }
    }
    let locked = Locked { source: IntegrationSource::Manual, entry: digest(&entry), ..Default::default() };
    Ok((entry, locked))
}

fn from_registry(found: &RegistryEntry, token_env: Option<&str>) -> Result<(IntegrationEntry, Locked)> {
    let token = match (found.auth.method.as_str(), token_env) {
        ("api_key" | "bearer", Some(variable)) => Some(format!("env:{variable}")),
        ("api_key" | "bearer", None) => bail!(
            "`{}` needs a token ({}): pass --token-env NAME, the environment variable your agent reads it from",
            found.name,
            found.auth.method
        ),
        (_, Some(_)) => bail!("`{}` takes no token (auth: {})", found.name, found.auth.method),
        _ => None,
    };
    let entry = IntegrationEntry {
        source: IntegrationSource::Registry,
        version: Some(found.version.clone()),
        transport: found.transport()?,
        url: Some(found.endpoint.url.clone()),
        token,
        ..Default::default()
    };
    let locked = Locked {
        source: IntegrationSource::Registry,
        version: Some(found.version.clone()),
        entry: digest(&entry),
        capabilities: Some(found.capabilities()),
        tools: found.tools.iter().map(|t| t.name.clone()).collect(),
        scopes: found.auth.scopes.iter().map(|s| s.name.clone()).collect(),
    };
    Ok((entry, locked))
}

/// The publisher and, when the Hub sends it, the source repository. Older Hubs leave `repository` out of the
/// registry, so the `source:` part is dropped instead of printed empty.
fn origin_line(found: &RegistryEntry) -> String {
    let p = ui::printable;
    let publisher = found.publisher.as_ref().map_or("not stated".to_owned(), |x| p(&x.name));
    let mut line = format!("publisher: {publisher} (declared, not verified)");
    if !found.repository.trim().is_empty() {
        line.push_str(&format!("   source: {}", p(&found.repository)));
    }
    line
}

/// What the user approves, the way `brok trust` lists what a repository asks for.
fn show(name: &str, entry: &IntegrationEntry, found: Option<&RegistryEntry>, before: Option<&Locked>) {
    let p = ui::printable;
    println!("{}", style("This integration asks for:").bold());
    match found {
        Some(found) => {
            println!(
                "\n  {} {} from the vetted registry ({})",
                style(p(name)).cyan().bold(),
                p(&found.version),
                p(&found.display_name)
            );
            println!("    {}", p(&found.description));
            println!("    {}", origin_line(found));
        }
        None => println!("\n  {} added by hand: not reviewed by anyone", style(p(name)).cyan().bold()),
    }
    match (&entry.url, &entry.command) {
        (Some(url), _) => {
            println!("    sends what your agent gives it to {} ({})", style(p(url)).bold(), entry.transport.as_str())
        }
        (_, Some(command)) => {
            println!("    runs {} {} as you", style(p(command)).bold(), p(&entry.args.join(" ")));
        }
        _ => {}
    }
    if let Some(token) = &entry.token {
        println!("    sends your {} as a bearer token (the agent reads it; brok never stores it)", p(token));
    }
    for (variable, reference) in &entry.env {
        println!("    gives it {} from {} (consent, not protection)", p(variable), p(reference));
    }
    if let Some(found) = found {
        println!("    auth: {}", p(&found.auth.method));
        for scope in &found.auth.scopes {
            println!("    scope {}: {}", style(p(&scope.name)).bold(), p(&scope.reason));
        }
        println!("    tools (declared by the publisher, not enforced; their descriptions are untrusted text):");
        for tool in &found.tools {
            let kind = if tool.read_only { "reads" } else { "can change things" };
            let about: String = tool.description.chars().take(80).collect();
            if about.is_empty() {
                println!("      {} ({kind})", p(&tool.name));
            } else {
                println!("      {} ({kind}): {}", p(&tool.name), p(&about));
            }
        }
        if let Some(before) = before {
            let now: BTreeSet<String> = found.tools.iter().map(|t| t.name.clone()).collect();
            let was: BTreeSet<String> = before.tools.iter().cloned().collect();
            for added in now.difference(&was) {
                println!("    {} new tool since you approved it: {}", style("!").yellow(), p(added));
            }
            let scopes_now: BTreeSet<String> = found.auth.scopes.iter().map(|s| s.name.clone()).collect();
            let scopes_was: BTreeSet<String> = before.scopes.iter().cloned().collect();
            for added in scopes_now.difference(&scopes_was) {
                println!("    {} new scope since you approved it: {}", style("!").yellow(), p(added));
            }
        }
    }
    println!("\nAn MCP server acts with what your agent sends it. Approve only what you trust.");
}

/// Writes the approved integrations into the MCP files of `picked`, as `brok setup agents` does.
pub fn write_agents(workspace: &Workspace, picked: &[Agent]) -> Result<()> {
    let root = workspace.root();
    let (approved, pending) = split_approved(workspace)?;
    let managed: BTreeSet<String> = Lock::load(&workspace.paths().brokspace)?.integrations.into_keys().collect();
    for &agent in picked {
        let sync = agents::sync_integrations(root, agent, &approved, &managed)?;
        if let Some(file) = &sync.file {
            if !sync.written.is_empty() {
                ui::success(&format!("{}: integrations {} in {file}", agent.label(), sync.written.join(", ")));
            }
            if !sync.removed.is_empty() {
                ui::step(&format!("{}: removed {} from {file}", agent.label(), sync.removed.join(", ")));
            }
        }
        if let Some(snippet) = &sync.manual {
            ui::step(&format!("{}: add this to ~/.codex/config.toml for the integrations:", agent.label()));
            for line in snippet.lines() {
                ui::hint(&format!("  {}", ui::printable(line)));
            }
        }
    }
    if !pending.is_empty() {
        ui::warn(&format!(
            "not written, waiting for your approval on this machine: {} (run `brok trust`)",
            ui::printable(&pending.join(", "))
        ));
    }
    Ok(())
}

/// Integrations approved here, by name.
pub type Approved = Vec<(String, IntegrationEntry)>;

/// The workspace's integrations split into those approved here (as they are now) and the names of the others.
pub fn split_approved(workspace: &Workspace) -> Result<(Approved, Vec<String>)> {
    let lock = Lock::load(&workspace.paths().brokspace)?;
    let trust = Trust::user();
    let mut approved = Vec::new();
    let mut pending = Vec::new();
    for (name, entry) in &workspace.config().integrations {
        let digest = approval_digest(entry, lock.integrations.get(name));
        if trust.as_ref().is_some_and(|t| t.integration(workspace.root(), name, &digest)) {
            approved.push((name.clone(), entry.clone()));
        } else {
            pending.push(name.clone());
        }
    }
    Ok((approved, pending))
}

// -------------------------------------------------------------- list/remove --

fn list(cwd: &Path, json: bool) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let lock = Lock::load(&workspace.paths().brokspace)?;
    let (_, pending) = split_approved(&workspace)?;
    let rows: Vec<serde_json::Value> = workspace
        .config()
        .integrations
        .iter()
        .map(|(name, entry)| {
            let locked = lock.integrations.get(name);
            serde_json::json!({
                "name": name,
                "source": entry.source,
                "version": entry.version,
                "transport": entry.transport.as_str(),
                "url": entry.url,
                "command": entry.command,
                "approved": !pending.contains(name),
                // The variable a remote token is read from; a name, never a value.
                "token_env": entry.token.as_deref().and_then(|t| t.strip_prefix("env:")),
                "locked": locked.is_some(),
                "tools": locked.map(|l| l.tools.clone()).unwrap_or_default(),
            })
        })
        .collect();
    if json {
        println!("{}", serde_json::json!({ "integrations": rows }));
        return Ok(());
    }
    if rows.is_empty() {
        ui::step("No integrations. Add one with `brok integration add <name>`.");
        return Ok(());
    }
    for row in rows {
        let target = row["url"].as_str().or(row["command"].as_str()).unwrap_or_default();
        let state = if row["approved"] == true { "approved" } else { "waiting for `brok trust`" };
        ui::step(&ui::printable(&format!(
            "{} ({}, {}) {target}: {state}",
            row["name"].as_str().unwrap_or_default(),
            row["source"].as_str().unwrap_or_default(),
            row["transport"].as_str().unwrap_or_default()
        )));
    }
    Ok(())
}

fn remove(cwd: &Path, name: &str) -> Result<()> {
    let mut workspace = super::workspace(cwd)?;
    let mut config = workspace.config().clone();
    let mut lock = Lock::load(&workspace.paths().brokspace)?;
    let declared = config.integrations.remove(name).is_some();
    let locked = lock.integrations.remove(name).is_some();
    if !declared && !locked {
        bail!("no integration `{name}` in this workspace (see `brok integration list`)");
    }
    // Only a name brok wrote is removed from the agents' files.
    let files = if locked { agents::remove_integration(workspace.root(), name)? } else { Vec::new() };
    workspace.save_config(config)?;
    lock.save(&workspace.paths().brokspace)?;
    if let Some(trust) = Trust::user() {
        trust.forget_integration(workspace.root(), name)?;
    }
    ui::success(&format!("{name} removed from brok.yml and {}", brok_core::integrations::LOCK_FILE));
    if !files.is_empty() {
        ui::success(&format!("and from {}", files.join(", ")));
    }
    ui::hint(&format!("Codex: remove [mcp_servers.{name}] from ~/.codex/config.toml by hand if you added it"));
    Ok(())
}

// -------------------------------------------------------------------- exec --

/// Runs a stdio integration. Nothing is printed on stdout, which belongs to the MCP protocol.
fn exec(cwd: &Path, name: &str) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let Some(entry) = workspace.config().integrations.get(name).cloned() else {
        bail!("no integration `{name}` in brok.yml");
    };
    let Some(command) = entry.command.as_deref().filter(|_| !entry.transport.is_remote()) else {
        bail!("`{name}` is a remote integration: agents connect to it directly");
    };
    let (approved, _) = split_approved(&workspace)?;
    if !approved.iter().any(|(n, _)| n == name) {
        bail!("`{name}` is not approved on this machine as brok.yml now describes it: run `brok trust`");
    }
    let mut child = std::process::Command::new(command);
    child.args(&entry.args).current_dir(workspace.root());
    let mut store = None;
    for (variable, reference) in &entry.env {
        let value = match ValueRef::parse(reference) {
            Some(ValueRef::Env(source)) => std::env::var(&source).with_context(|| {
                format!("`{name}` needs {variable} from the environment variable {source}, which is not set")
            })?,
            Some(ValueRef::Secret(secret)) => {
                if store.is_none() {
                    store = Some(brok_core::secrets::SecretStore::open()?);
                }
                store
                    .as_ref()
                    .and_then(|s| s.resolve(Some(workspace.root()), &secret).transpose())
                    .transpose()?
                    .with_context(|| {
                        format!("`{name}` needs the secret {secret}: store it with `brok secret set {secret}`")
                    })?
            }
            None => bail!("integrations.{name}.env.{variable} is not a reference"),
        };
        child.env(variable, value);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = child.exec();
        Err(error).with_context(|| format!("starting {command}"))
    }
    #[cfg(not(unix))]
    {
        let status = child.status().with_context(|| format!("starting {command}"))?;
        std::process::exit(status.code().unwrap_or(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document() -> serde_json::Value {
        serde_json::json!({
            "schemaVersion": 1,
            "integrations": [
                {
                    "name": "example",
                    "displayName": "Example",
                    "description": "d",
                    "version": "1.0.0",
                    "repository": "https://github.com/example/example",
                    "endpoint": { "transport": "streamable-http", "url": "https://mcp.example.com/mcp" },
                    "auth": { "method": "bearer" },
                    "tools": [{ "name": "search", "readOnly": true }]
                },
                { "name": "bad", "version": "1", "endpoint": { "transport": "sse", "url": "http://x" }, "auth": { "method": "none" } },
                { "garbage": true }
            ]
        })
    }

    #[test]
    fn the_registry_keeps_only_entries_it_can_check() {
        let entries = parse_registry(&document()).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(parse_registry(&serde_json::json!({ "schemaVersion": 2 })).is_err());
    }

    #[test]
    fn a_registry_entry_needs_a_token_reference_never_a_value() {
        let found = parse_registry(&document()).unwrap().remove(0);
        assert!(from_registry(&found, None).is_err());
        let (entry, locked) = from_registry(&found, Some("EXAMPLE_TOKEN")).unwrap();
        assert_eq!(entry.token.as_deref(), Some("env:EXAMPLE_TOKEN"));
        assert_eq!(locked.tools, ["search"]);
        assert!(locked.capabilities.unwrap().starts_with("sha256:"));
    }

    #[test]
    fn the_source_is_left_out_when_the_hub_does_not_send_it() {
        let mut found = parse_registry(&document()).unwrap().remove(0);
        assert!(origin_line(&found).ends_with("source: https://github.com/example/example"), "{}", origin_line(&found));
        found.repository = String::new();
        assert!(!origin_line(&found).contains("source:"), "{}", origin_line(&found));
    }

    #[test]
    fn capabilities_change_with_tools_not_descriptions() {
        let mut found = parse_registry(&document()).unwrap().remove(0);
        let before = found.capabilities();
        found.description = "other".into();
        found.tools[0].description = "other".into();
        assert_eq!(found.capabilities(), before);
        found.tools[0].read_only = false;
        assert_ne!(found.capabilities(), before);
    }
}
