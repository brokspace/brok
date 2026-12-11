//! `brok store`: the optional vector server that holds a search copy of the
//! index (ADR 0026).
//!
//! `index.store: qdrant` asks for it; `brok store connect` says which server,
//! on this machine, for this workspace. The key is only ever the NAME of an
//! environment variable. Nothing is sent until both are set, and the local index
//! stays complete and is searched whenever the server cannot answer.

use std::io::IsTerminal;
use std::path::Path;

use anyhow::{Context, Result, bail};
use brok_core::Workspace;
use brok_core::config::StoreBackend;
use brok_core::vector_server::{Connection, VectorServers};
use brok_index::qdrant::Client;
use brok_index::{Access, Index};
use clap::Subcommand;
use console::style;
use serde_json::{Value, json};

use super::doctor::{Check, Status};
use crate::ui;

/// What the server receives, said before anything is connected.
const WHAT_IS_SENT: &str = "With `index.store: qdrant` the server receives, for each chunk, its vector, an opaque id and a partition tag, and for each search the query's vector. It never receives file text, paths, symbols or chunk ids. This is not anonymous: vectors can be partly turned back into text, so treat the server as one that holds your source.";

/// `brok store` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Connect this workspace, on this machine, to a Qdrant server (nothing is sent yet).
    Connect(ConnectArgs),
    /// Forget the server of this workspace (what it holds stays there unless --purge).
    Disconnect(DisconnectArgs),
    /// Show the store, the server and its health.
    Status(JsonArgs),
    /// Check the connection the way `brok doctor` does (reachable, key accepted, collection).
    Test(JsonArgs),
    /// Bring the server's copy of the vectors up to date now (embeds nothing).
    Sync(SyncArgs),
    /// Delete this workspace's collection on the server.
    Purge(YesArgs),
}

/// Arguments of `brok store connect`.
#[derive(Debug, clap::Args)]
pub struct ConnectArgs {
    /// Server address: https://host:6333 (http only for localhost).
    url: String,
    /// NAME of the environment variable that holds the API key (never the key itself).
    #[arg(long, value_name = "NAME")]
    api_key_env: Option<String>,
    /// Prefix of the collection name (default `brok`).
    #[arg(long)]
    prefix: Option<String>,
    /// Do not ask (for scripts and editors).
    #[arg(long, short = 'y')]
    yes: bool,
}

/// Arguments of `brok store disconnect`.
#[derive(Debug, clap::Args)]
pub struct DisconnectArgs {
    /// Delete this workspace's collection on the server first.
    #[arg(long)]
    purge: bool,
    /// Do not ask.
    #[arg(long, short = 'y')]
    yes: bool,
}

/// Arguments of `brok store status` and `brok store test`.
#[derive(Debug, clap::Args)]
pub struct JsonArgs {
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

/// Arguments of `brok store sync`.
#[derive(Debug, clap::Args)]
pub struct SyncArgs {
    /// Delete the collection first and send every vector again.
    #[arg(long)]
    reset: bool,
}

/// Arguments of `brok store purge`.
#[derive(Debug, clap::Args)]
pub struct YesArgs {
    /// Do not ask.
    #[arg(long, short = 'y')]
    yes: bool,
}

pub async fn run(cwd: &Path, command: Command) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    match command {
        Command::Connect(args) => connect(&workspace, args).await,
        Command::Disconnect(args) => disconnect(&workspace, args).await,
        Command::Status(args) => {
            let value = describe(&workspace, true).await;
            if args.json {
                println!("{}", ui::printable_json(&serde_json::to_string_pretty(&value)?));
            } else {
                print_status(&value);
            }
            Ok(())
        }
        Command::Test(args) => test(&workspace, args).await,
        Command::Sync(args) => sync(&workspace, args).await,
        Command::Purge(args) => purge(&workspace, args).await,
    }
}

/// The connection of this workspace on this machine, if there is one.
pub fn connection_of(workspace: &Workspace) -> Option<Connection> {
    VectorServers::user()?.get(workspace.root(), brok_core::state::read_id(&workspace.paths().brokspace).as_deref())
}

fn servers() -> Result<VectorServers> {
    VectorServers::user().context("there is no user configuration directory to keep the connection in")
}

fn ask(question: &str, yes: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        bail!("this needs your agreement and there is no terminal to ask in: run it again with --yes");
    }
    Ok(dialoguer::Confirm::new().with_prompt(question).default(false).interact()?)
}

async fn connect(workspace: &Workspace, args: ConnectArgs) -> Result<()> {
    let id = brok_core::state::read_id(&workspace.paths().brokspace);
    // Validate before asking, so a mistake does not cost a question.
    let url = brok_core::vector_server::parse_url(&args.url)?;
    if let Some(name) = &args.api_key_env {
        brok_core::vector_server::check_variable_name(name)?;
    }
    ui::header("Vector server");
    println!("  address:     {}", ui::printable(&url));
    match &args.api_key_env {
        Some(name) => println!("  key:         the variable {name} (its value is read when needed and never stored)"),
        None => println!("  key:         none (the server must not require one)"),
    }
    println!("  workspace:   {}", ui::printable(&workspace.root().display().to_string()));
    println!();
    println!("{}", style(WHAT_IS_SENT).dim());
    if !ask("Connect this workspace to this server?", args.yes)? {
        bail!("not connected");
    }
    let connection = servers()?.connect(
        workspace.root(),
        id.as_deref(),
        &url,
        args.api_key_env.as_deref(),
        args.prefix.as_deref(),
    )?;
    ui::success(&format!("connected; collection {}", connection.collection));
    if let Some(name) = &connection.api_key_env
        && std::env::var_os(name).is_none_or(|v| v.is_empty())
    {
        ui::warn(&format!("the variable {name} is not set in this shell"));
    }
    match Client::new(&connection) {
        Ok(client) => print_health(&client.health().await),
        Err(e) => ui::warn(&format!("{e:#}")),
    }
    if workspace.config().index.store == StoreBackend::Qdrant {
        ui::hint("the next `brok index` (or `brok store sync`) sends the vectors");
    } else {
        ui::hint("nothing is sent until `brok config set index.store qdrant`");
    }
    Ok(())
}

async fn disconnect(workspace: &Workspace, args: DisconnectArgs) -> Result<()> {
    let Some(connection) = connection_of(workspace) else {
        ui::step("this workspace is not connected to a vector server");
        return Ok(());
    };
    if args.purge {
        if !ask(&format!("Delete collection {} on {} first?", connection.collection, connection.url), args.yes)? {
            bail!("not disconnected");
        }
        Client::new(&connection)?.delete_collection().await?;
        forget_state(workspace);
        ui::success("collection deleted");
    }
    servers()?.disconnect(workspace.root())?;
    ui::success("disconnected");
    if !args.purge {
        ui::hint(&format!(
            "what was uploaded stays on the server in collection {} (it is not used)",
            connection.collection
        ));
    }
    Ok(())
}

fn forget_state(workspace: &Workspace) {
    let _ = std::fs::remove_dir_all(workspace.paths().state.join("replica"));
}

async fn purge(workspace: &Workspace, args: YesArgs) -> Result<()> {
    let Some(connection) = connection_of(workspace) else {
        bail!("this workspace is not connected to a vector server");
    };
    if !ask(&format!("Delete collection {} on {}?", connection.collection, connection.url), args.yes)? {
        bail!("nothing deleted");
    }
    Client::new(&connection)?.delete_collection().await?;
    forget_state(workspace);
    ui::success("collection deleted; the local index was not touched");
    Ok(())
}

async fn sync(workspace: &Workspace, args: SyncArgs) -> Result<()> {
    if workspace.config().index.store != StoreBackend::Qdrant {
        bail!("index.store is not `qdrant`: nothing is sent (`brok config set index.store qdrant`)");
    }
    if connection_of(workspace).is_none() {
        bail!("no vector server is connected: `brok store connect <url> --api-key-env NAME`");
    }
    // Whoever writes the index holds this; so does a sync, so two never upload at once.
    let _lock = brok_index::lock_databases(&workspace.paths().databases)
        .context("another brok process is writing the index; try again when it is done")?;
    let mut index = Index::open(workspace, None, Access::ReadOnly).await?;
    let report = index.sync_replicas(args.reset).await?;
    ui::success(&format!("{} vectors uploaded, {} points deleted", report.uploaded, report.deleted));
    Ok(())
}

/// What `brok doctor` and `brok store test` say about the vector server. Empty
/// for a workspace that has none and does not ask for one.
pub async fn checks(workspace: &Workspace) -> Vec<Check> {
    let setting = workspace.config().index.store;
    let connection = connection_of(workspace);
    let check = |status, detail: String, fix: Option<&str>| Check {
        status,
        name: "vector server".to_owned(),
        detail,
        fix: fix.map(str::to_owned),
    };
    let Some(connection) = connection else {
        return if setting == StoreBackend::Qdrant {
            vec![check(
                Status::Warn,
                "index.store is `qdrant` but no server is connected on this machine: brok searches locally and sends nothing"
                    .into(),
                Some("brok store connect <url> --api-key-env NAME"),
            )]
        } else {
            Vec::new()
        };
    };
    let mut out = Vec::new();
    if setting != StoreBackend::Qdrant {
        out.push(check(
            Status::Warn,
            format!(
                "connected to {} but index.store is not `qdrant`, so nothing is sent; what was uploaded earlier is still there",
                ui::printable(&connection.url)
            ),
            Some("brok config set index.store qdrant   (or brok store purge)"),
        ));
        return out;
    }
    let client = match Client::new(&connection) {
        Ok(client) => client,
        Err(e) => {
            out.push(check(Status::Fail, format!("{e:#}"), Some("export the variable, or `brok store connect` again")));
            return out;
        }
    };
    let health = client.health().await;
    if let Some(error) = &health.error {
        let status = if health.reachable { Status::Fail } else { Status::Warn };
        out.push(check(
            status,
            format!(
                "{}: {} (searches use the local index meanwhile)",
                ui::printable(&connection.url),
                ui::printable(error)
            ),
            Some("brok store test"),
        ));
        return out;
    }
    let version = health.version.as_deref().map_or(String::new(), |v| format!(" (Qdrant {})", ui::printable(v)));
    match health.collection_exists {
        Some(true) => out.push(check(
            Status::Ok,
            format!(
                "{}{version} reachable, key accepted, collection {} holds {} points",
                ui::printable(&connection.url),
                connection.collection,
                health.points.unwrap_or(0)
            ),
            None,
        )),
        _ => out.push(check(
            Status::Ok,
            format!(
                "{}{version} reachable, key accepted; collection {} is made by the first upload (`brok index` or `brok store sync`)",
                ui::printable(&connection.url),
                connection.collection
            ),
            None,
        )),
    }
    if let Ok(index) = Index::open(workspace, None, Access::ReadOnly).await {
        let held: usize = index.replica_status().iter().map(|(_, held, _)| held).sum();
        if let (Some(points), true) = (health.points, held > 0)
            && points as usize != held
        {
            out.push(check(
                Status::Warn,
                format!("the server holds {points} points but {held} were acknowledged: it may have lost data"),
                Some("brok store sync --reset"),
            ));
        }
    }
    out
}

async fn test(workspace: &Workspace, args: JsonArgs) -> Result<()> {
    let mut checks = checks(workspace).await;
    if checks.is_empty() {
        checks.push(Check {
            status: Status::Ok,
            name: "vector server".into(),
            detail: "none: the built-in store searches locally and nothing leaves the machine".into(),
            fix: None,
        });
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&checks)?);
        return Ok(());
    }
    for check in &checks {
        match check.status {
            Status::Ok => ui::success(&check.detail),
            Status::Warn => ui::warn(&check.detail),
            Status::Fail => ui::error(&check.detail),
        }
        if let Some(fix) = &check.fix {
            ui::hint(&format!("fix: {fix}"));
        }
    }
    if checks.iter().any(|c| c.status == Status::Fail) {
        bail!("the vector server cannot be used");
    }
    Ok(())
}

/// The store and its server, for `brok status --json` and `brok store status`.
/// `check` asks the server for its health (a network call with short timeouts).
pub async fn describe(workspace: &Workspace, check: bool) -> Value {
    let setting = workspace.config().index.store;
    let connection = connection_of(workspace);
    let mut value = json!({
        "setting": serde_json::to_value(setting).unwrap_or(Value::Null),
        "active": setting == StoreBackend::Qdrant && connection.is_some(),
        "server": Value::Null,
    });
    let Some(connection) = connection else { return value };
    let mut server = json!({
        "kind": "qdrant",
        "url": connection.url,
        "api_key_env": connection.api_key_env,
        "collection": connection.collection,
    });
    if setting == StoreBackend::Qdrant {
        if let Ok(index) = Index::open(workspace, None, Access::ReadOnly).await {
            let status = index.replica_status();
            server["points_acknowledged"] = json!(status.iter().map(|(_, held, _)| held).sum::<usize>());
            server["up_to_date"] = json!(!status.is_empty() && status.iter().all(|(_, _, current)| *current));
        }
        if check {
            server["health"] = match Client::new(&connection) {
                Ok(client) => serde_json::to_value(client.health().await).unwrap_or(Value::Null),
                Err(e) => json!({ "reachable": false, "error": format!("{e:#}") }),
            };
        }
    }
    value["server"] = server;
    value
}

fn print_health(health: &brok_index::qdrant::Health) {
    match &health.error {
        Some(error) => ui::warn(&format!("the server is not usable yet: {}", ui::printable(error))),
        None => ui::success(&format!(
            "the server answers{}",
            health.version.as_deref().map_or(String::new(), |v| format!(" (Qdrant {})", ui::printable(v)))
        )),
    }
}

fn print_status(value: &Value) {
    let setting = value["setting"].as_str().unwrap_or("auto");
    println!("index.store:   {setting}");
    match value["server"].as_object() {
        None => println!("server:        none (nothing leaves this machine)"),
        Some(server) => {
            let text = |key: &str| ui::printable(server.get(key).and_then(Value::as_str).unwrap_or("-"));
            println!("server:        {}", text("url"));
            println!("key variable:  {}", text("api_key_env"));
            println!("collection:    {}", text("collection"));
            if value["active"] == json!(true) {
                println!(
                    "replica:       {} points acknowledged, {}",
                    server.get("points_acknowledged").and_then(Value::as_u64).unwrap_or(0),
                    if server.get("up_to_date") == Some(&json!(true)) {
                        "up to date"
                    } else {
                        "not up to date (searches are local)"
                    }
                );
                if let Some(health) = server.get("health") {
                    match health.get("error").and_then(Value::as_str) {
                        Some(error) => ui::warn(&ui::printable(error)),
                        None => ui::success("reachable"),
                    }
                }
            } else {
                ui::hint("not used: set `index.store: qdrant` to use it");
            }
        }
    }
}
