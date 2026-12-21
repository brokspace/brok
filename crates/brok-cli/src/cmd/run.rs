//! `brok run`: the orchestrator.
//!
//! Startup order: event bus → operator token for the CLI → index service →
//! shards. Shutdown (Ctrl+C) runs in reverse: `system:shutdown` is broadcast,
//! shards get a grace period, then the bus stops and runtime files are
//! removed.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use brok_bus::{Bus, Grant};
use brok_core::Workspace;
use brok_core::resources::ShardSandbox;
use brok_index::{Access, Index};
use brok_sdk::frame::ShardContext;
use brok_sdk::payload::Shutdown;
use brok_sdk::{BrokClient, ConnectOptions, transport};
use brok_shard::os_sandbox::{self, Setup, Support};
use brok_shard::{LaunchSpec, Registry, SYSTEM_AGENT, SandboxEnv, supervise};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::daemon::INDEX_SERVICE;
use crate::ui;

/// How long the agent may take to subscribe before clients stop waiting for it.
const AGENT_GRACE: Duration = Duration::from_secs(8);

/// Arguments of `brok run`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Do not start any shard (bus and index only).
    #[arg(long)]
    no_shards: bool,
    /// Serve the read-only HTTP endpoint on 127.0.0.1 at this port, as
    /// `runtime.http` in brok.yml does (ADR 0050).
    #[arg(long, value_name = "PORT")]
    http_port: Option<u16>,
}

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let endpoint = workspace.endpoint();
    if transport::is_listening(&endpoint).await {
        bail!("brok is already running for {}", workspace.root().display());
    }

    let bus_shutdown = CancellationToken::new();
    let bus = Bus::start(endpoint.clone(), bus_shutdown.clone()).context("starting the event bus")?;
    let paths = workspace.paths().clone();
    let approved_llm = super::trust::approved_llm(&workspace);
    let base_context = ShardContext {
        workspace_root: workspace.root().to_path_buf(),
        settings: serde_json::Value::Null,
        llm: super::trust::shard_llm_value(&super::trust::without_cli(approved_llm.clone()))?,
        members: brok_core::members::Member::all(&workspace).iter().filter_map(|m| m.info(&workspace)).collect(),
    };

    // CLI access.
    let operator = bus.authenticator().issue(Grant::operator(base_context.clone()));
    write_secret(&paths.operator_token(), operator.expose())?;
    brok_core::fsutil::write_atomic(&paths.pid_file(), std::process::id().to_string().as_bytes())?;

    // Control: `brok stop` and `brok start` readiness checks.
    let stop_requested = CancellationToken::new();
    // An agent waiting for approval is not started, so nothing waits for it.
    super::init::restore_agent(&workspace).await;
    let agent_waits = super::trust::Pending::of(&workspace)?.shards.iter().any(|s| s.manifest.name == SYSTEM_AGENT);
    let expect_agent = !args.no_shards
        && !agent_waits
        && workspace.config().shard_enabled(SYSTEM_AGENT)
        && Registry::new(&paths).get(SYSTEM_AGENT).ok().flatten().is_some_and(|s| s.is_runnable());
    let index_unavailable = Arc::new(AtomicBool::new(false));
    let startup = Startup { since: Instant::now(), index_unavailable: Arc::clone(&index_unavailable), expect_agent };
    start_control_service(&bus, stop_requested.clone(), startup).await;

    // Index service.
    let index_shutdown = CancellationToken::new();
    let mut tasks = JoinSet::new();
    if !start_index_service(&workspace, &bus, &index_shutdown, &mut tasks).await {
        index_unavailable.store(true, Ordering::Relaxed);
    }
    catch_up_links(&workspace);
    catch_up_members(&workspace);
    brok_core::metrics::prune(workspace.paths(), &workspace.config().metrics);

    // Opt-in loopback HTTP endpoint (ADR 0050): off unless brok.yml or the flag asks for it.
    let http_shutdown = CancellationToken::new();
    let mut http = None;
    if let Some(port) = http_port(&workspace, args.http_port) {
        match crate::http_api::serve(workspace.clone(), port, http_shutdown.clone()).await {
            Ok(address) => http = Some(address),
            Err(e) => ui::warn(&format!("HTTP endpoint not started: {e:#}")),
        }
    }

    // Opt-in OTLP export (`runtime.telemetry.otlp`): nothing happens unless the config switches it on.
    let telemetry_shutdown = CancellationToken::new();
    let mut exporter = None;
    let telemetry =
        match brok_shard::telemetry::Settings::from_config(&workspace.config().runtime.telemetry.otlp, |name| {
            std::env::var(name).ok()
        }) {
            Ok(settings) => settings.map(brok_shard::telemetry::Telemetry::new),
            Err(why) => {
                ui::warn(&format!("OTLP export is not started: {why}"));
                None
            }
        };
    if let Some(telemetry) = telemetry.clone() {
        let bus = bus.clone();
        let counters = move || {
            let bus = bus.clone();
            async move {
                let stats = bus.stats().await;
                brok_shard::telemetry::BusCounters {
                    connections: stats.connections as u64,
                    published: stats.published,
                    delivered: stats.delivered,
                    dropped: stats.dropped,
                    denied: stats.denied,
                }
            }
        };
        exporter = Some(tokio::spawn(telemetry.export_loop(counters, telemetry_shutdown.clone())));
    }

    // Shards.
    let shard_shutdown = CancellationToken::new();
    let mut shards = JoinSet::new();
    let mut started = Vec::new();
    if !args.no_shards {
        match super::init::refresh_agent(&workspace).await {
            Ok(Some(version)) => {
                tracing::info!(%version, "updated brok-agent from the one next to brok");
                brok_core::activity::ActivityLog::new(&paths, workspace.config()).record(
                    "installed",
                    SYSTEM_AGENT,
                    serde_json::json!({ "version": version.to_string(), "approval": "comes with brok" }),
                );
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %format!("{e:#}"), "cannot update brok-agent"),
        }
        let pending = super::trust::Pending::of(&workspace)?;
        for line in pending.lines() {
            ui::warn(&ui::printable(&line));
        }
        // What the system can enforce is looked up once, and said once.
        let support = Support::detect();
        let mut said_sandbox = false;
        for shard in Registry::visible(&paths, workspace.config())? {
            let name = shard.manifest.name.clone();
            if !workspace.config().shard_enabled(&name) {
                tracing::info!(shard = %name, "shard disabled in brok.yml");
                continue;
            }
            let Some(executable) = shard.executable() else { continue }; // skill-only shard
            if !executable.is_file() {
                ui::warn(&format!("{name}: executable missing at {}", executable.display()));
                continue;
            }
            if pending.shards.iter().any(|waiting| waiting.dir == shard.dir) {
                continue;
            }
            // The token is issued after the secrets are handed over: the
            // agent's `llm` names the variables they arrive in.
            let mut env = SandboxEnv::new(&shard.manifest, workspace.root(), &endpoint, "");
            env.withhold(pending.keys.iter().map(|used| used.variable.as_str()));
            // So a shard does not wait for a request nobody here answers.
            if !index_unavailable.load(Ordering::Relaxed) {
                env.offer(&[brok_sdk::payload::topics::INDEX_PACK]);
            }
            let activity = brok_core::activity::ActivityLog::new(&paths, workspace.config());
            let audit = brok_core::activity::ActivityLog::always(&paths);
            let given = super::trust::llm_for(&shard, &approved_llm);
            let llm = super::secret::hand_over(&workspace, &shard, &given, &pending.keys, &mut env, &audit);
            let context = ShardContext {
                settings: super::trust::shard_settings(&workspace, &name),
                llm: super::trust::shard_llm_value(llm.as_ref().unwrap_or(&given))?,
                ..base_context.clone()
            };
            let token = bus.authenticator().issue(Grant::for_shard(&shard.manifest, context));
            env.set_token(token.expose());
            let cwd = workspace.root().to_path_buf();
            let mode = workspace.config().shard_sandbox(&name);
            let sandbox = (mode != ShardSandbox::Off).then(|| Setup {
                mode,
                support: support.clone(),
                helper: std::env::current_exe().unwrap_or_else(|_| "brok".into()),
                scratch_root: paths.run.join("shard-tmp"),
                endpoint: endpoint.as_str().to_owned(),
            });
            if let (Some(notice), false) = (os_sandbox::startup_notice(mode, &support), said_sandbox) {
                ui::warn(&notice);
                said_sandbox = true;
            }
            let metrics = brok_core::metrics::Recorder::new(&paths, &workspace.config().metrics);
            let spec = LaunchSpec {
                shard,
                env,
                cwd,
                log_dir: paths.logs.clone(),
                activity,
                sandbox,
                metrics,
                telemetry: telemetry.clone(),
            };
            shards.spawn(supervise(spec, shard_shutdown.clone()));
            started.push(name);
        }
    }

    println!();
    ui::success(&format!("brok is running for {}", workspace.root().display()));
    ui::hint(&format!("bus:    {endpoint}"));
    ui::hint(&format!("shards: {}", if started.is_empty() { "none".to_owned() } else { started.join(", ") }));
    if let Some(address) = http {
        ui::hint(&format!("http:   http://{address} (token: `brok daemon token`)"));
    }
    ui::hint("Press Ctrl+C (or run `brok stop`) to stop.");
    println!();

    tokio::select! {
        signal = tokio::signal::ctrl_c() => signal.context("waiting for Ctrl+C")?,
        () = stop_requested.cancelled() => tracing::info!("stop requested over the bus"),
    }
    println!();
    ui::step("Shutting down…");

    let _ = bus.emit(&Shutdown { reason: "brok run is stopping".into() }).await;
    shard_shutdown.cancel();
    let grace = brok_shard::supervisor::GRACE_PERIOD + std::time::Duration::from_secs(2);
    let _ = tokio::time::timeout(grace, async { while shards.join_next().await.is_some() {} }).await;
    // The last export, with the runs that just ended, before the bus goes away.
    telemetry_shutdown.cancel();
    if let Some(exporter) = exporter {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), exporter).await;
    }
    http_shutdown.cancel();
    index_shutdown.cancel();
    let _ =
        tokio::time::timeout(std::time::Duration::from_secs(5), async { while tasks.join_next().await.is_some() {} })
            .await;
    bus_shutdown.cancel();

    let _ = std::fs::remove_file(paths.operator_token());
    let _ = std::fs::remove_file(paths.pid_file());
    ui::success("Stopped");
    Ok(())
}

/// The port of the HTTP endpoint, when it is switched on.
fn http_port(workspace: &Workspace, flag: Option<u16>) -> Option<u16> {
    let config = &workspace.config().runtime.http;
    flag.or(config.enabled.then_some(config.port))
}

/// What `daemon:status` needs to say which services are still starting.
struct Startup {
    since: Instant,
    index_unavailable: Arc<AtomicBool>,
    expect_agent: bool,
}

impl Startup {
    /// Services that cannot receive requests yet, given who has subscribed.
    fn starting(&self, subscribed: &[String]) -> Vec<String> {
        let missing = |name: &str| !subscribed.iter().any(|s| s == name);
        let mut starting = Vec::new();
        if !self.index_unavailable.load(Ordering::Relaxed) && missing(INDEX_SERVICE) {
            starting.push(INDEX_SERVICE.to_owned());
        }
        // An agent that keeps failing must not hold clients back forever.
        if self.expect_agent && missing(SYSTEM_AGENT) && self.since.elapsed() < AGENT_GRACE {
            starting.push(SYSTEM_AGENT.to_owned());
        }
        starting
    }
}

/// Answers `daemon:status` and turns `daemon:stop` into a graceful shutdown.
async fn start_control_service(bus: &Bus, stop: CancellationToken, startup: Startup) {
    use crate::daemon::{DaemonStatus, DaemonStatusReply, DaemonStop};
    let pattern = |s: &str| brok_sdk::TopicPattern::new(s).expect("valid pattern");
    let grant = Grant::service("brok-daemon", vec![pattern("daemon:*")], vec![pattern("daemon:*")]);
    let token = bus.authenticator().issue(grant);
    let options = ConnectOptions::new("brok-daemon", env!("CARGO_PKG_VERSION"), token.expose());
    let (client, mut inbox) = match BrokClient::connect(bus.endpoint(), options).await {
        Ok(connection) => connection,
        Err(e) => {
            ui::warn(&format!("control service unavailable (`brok stop` will not work): {e:#}"));
            return;
        }
    };
    if let Err(e) = client.subscribe([pattern("daemon:stop"), pattern("daemon:status")]).await {
        ui::warn(&format!("control service cannot subscribe: {e:#}"));
        return;
    }
    let bus = bus.clone();
    tokio::spawn(async move {
        while let Some(event) = inbox.recv().await {
            if event.is::<DaemonStop>() {
                stop.cancel();
            } else if event.is::<DaemonStatus>() {
                let stats = bus.stats().await;
                let ask = brok_sdk::Topic::new(brok_sdk::payload::topics::AGENT_ASK).expect("a valid topic");
                // The operator's own sessions (`brok bus tail`) answer nothing.
                let answers = bus.subscribers(ask).await.iter().any(|identity| identity != "operator");
                let reply = DaemonStatusReply {
                    pid: std::process::id(),
                    starting: startup.starting(&stats.subscribed),
                    identities: stats.identities,
                    answers_asks: Some(answers),
                };
                let _ = client.reply(&event, &reply).await;
            }
        }
    });
}

/// Brings the indexes brok keeps for local links (directories without a
/// Brokspace of their own) up to date, in the background: they are not
/// watched, so changes there are picked up at every start. Git links are
/// only fetched by `brok link sync`.
fn catch_up_links(workspace: &Workspace) {
    let managed: Vec<String> = brok_core::Link::all(workspace)
        .into_iter()
        .filter(|l| {
            l.blocked.is_none()
                && l.kind == brok_core::links::LinkKind::Local
                && l.index() == brok_core::links::LinkIndex::Managed
        })
        .map(|l| l.name)
        .collect();
    if managed.is_empty() {
        return;
    }
    let workspace = workspace.clone();
    tokio::spawn(async move {
        match super::link::sync(&workspace, &managed, false, false).await {
            Ok(results) => {
                for result in results {
                    match result["error"].as_str() {
                        Some(error) => tracing::warn!(link = %result["name"], %error, "linked workspace not indexed"),
                        None => {
                            tracing::info!(link = %result["name"], indexed = %result["files_indexed"], "linked workspace up to date")
                        }
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "cannot update linked workspaces"),
        }
    });
}

/// The same for the Meta Workspace directories without a Brokspace of their
/// own: brok keeps their index, and brings it up to date at every start.
fn catch_up_members(workspace: &Workspace) {
    let managed: Vec<String> = brok_core::members::Member::all(workspace)
        .into_iter()
        .filter(|m| m.blocked.is_none() && !m.is_git() && m.root.is_dir() && m.as_link(workspace.root()).is_some())
        .map(|m| m.id)
        .collect();
    if managed.is_empty() {
        return;
    }
    let workspace = workspace.clone();
    tokio::spawn(async move {
        match super::workspace::sync_members(&workspace, &managed, false, false).await {
            Ok(results) => {
                for result in results {
                    if let Some(error) = result["error"].as_str() {
                        tracing::warn!(member = %result["id"], %error, "member not indexed");
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "cannot index members"),
        }
    });
}

/// Opens the index for writing (falling back to read-only search when the
/// model or the write lock is unavailable) and serves it on the bus. Returns
/// whether the service joined the bus.
async fn start_index_service(
    workspace: &Workspace,
    bus: &Bus,
    shutdown: &CancellationToken,
    tasks: &mut JoinSet<()>,
) -> bool {
    let embedder = match brok_index::load_embedder_for(workspace.config(), &workspace.paths().models) {
        Ok(embedder) => embedder,
        Err(e) => {
            ui::warn(&format!("{e:#}"));
            None
        }
    };
    let takeover = {
        let (workspace, embedder) = (workspace.clone(), embedder.clone());
        brok_index::service::Takeover {
            paths: workspace.paths().clone(),
            reopen: Arc::new(move |access| {
                let (workspace, embedder) = (workspace.clone(), embedder.clone());
                Box::pin(async move { Index::open(&workspace, embedder, access).await })
            }),
        }
    };
    let (index, writable) = match Index::open(workspace, embedder.clone(), Access::ReadWrite).await {
        Ok(index) => (index, true),
        Err(e) => {
            ui::warn(&format!("index is read-only in this session: {e:#}"));
            match Index::open(workspace, embedder, Access::ReadOnly).await {
                Ok(index) => (index, false),
                Err(e) => {
                    ui::error(&format!("index unavailable: {e:#}"));
                    return false;
                }
            }
        }
    };

    let grant = Grant::service(INDEX_SERVICE, brok_index::service::publishes(), brok_index::service::subscribes());
    let token = bus.authenticator().issue(grant);
    let options = ConnectOptions::new(INDEX_SERVICE, env!("CARGO_PKG_VERSION"), token.expose());
    match BrokClient::connect(bus.endpoint(), options).await {
        Ok((client, inbox)) => {
            tasks.spawn(brok_index::service::serve(
                workspace.clone(),
                index,
                writable,
                Some(takeover),
                Some(super::scope::widener(workspace.clone())),
                client,
                inbox,
                shutdown.clone(),
            ));
            true
        }
        Err(e) => {
            ui::error(&format!("index service cannot join the bus: {e:#}"));
            false
        }
    }
}

/// Writes a secret readable only by the current user.
fn write_secret(path: &Path, secret: &str) -> Result<()> {
    brok_core::fsutil::write_atomic(path, secret.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn startup(expect_agent: bool, since: Instant) -> Startup {
        Startup { since, index_unavailable: Arc::default(), expect_agent }
    }

    #[test]
    fn services_are_starting_until_they_subscribe() {
        let startup = startup(true, Instant::now());
        assert_eq!(startup.starting(&[]), [INDEX_SERVICE, SYSTEM_AGENT]);
        assert_eq!(startup.starting(&[INDEX_SERVICE.to_owned()]), [SYSTEM_AGENT]);
        assert!(startup.starting(&[INDEX_SERVICE.to_owned(), SYSTEM_AGENT.to_owned()]).is_empty());
    }

    #[test]
    fn nobody_waits_for_a_service_that_will_not_come() {
        let late = startup(true, Instant::now().checked_sub(AGENT_GRACE).unwrap());
        assert_eq!(late.starting(&[]), [INDEX_SERVICE]);
        late.index_unavailable.store(true, Ordering::Relaxed);
        assert!(late.starting(&[]).is_empty());
        assert_eq!(startup(false, Instant::now()).starting(&[]), [INDEX_SERVICE]);
    }
}
