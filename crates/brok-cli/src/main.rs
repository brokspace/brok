//! `brok`: the Brokspace command line.

mod agent_cli;
mod approvals;
mod cmd;
mod daemon;
mod http_api;
mod integrations;
mod local_llm;
mod metrics;
mod readiness;
mod run_events;
mod skill_export;
mod ui;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

/// Local-first knowledge index and event-driven agents for your workspace.
#[derive(Debug, Parser)]
#[command(name = "brok", version, about, long_about = None, propagate_version = true)]
struct Cli {
    /// Run as if brok was started in this directory.
    #[arg(short = 'C', long, global = true, value_name = "DIR")]
    dir: Option<PathBuf>,

    /// More logging (-v info, -vv debug, -vvv trace). RUST_LOG overrides.
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,

    /// Only print errors.
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    quiet: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Set up Brokspace here: workspace, agent, search model, local LLM, index, coding agents.
    Init(cmd::init::Args),
    /// Index the workspace (incremental; only changed files are processed).
    Index(cmd::index::Args),
    /// Hybrid (BM25 + semantic) search over the index.
    Search(cmd::search::Args),
    /// A Context Pack for a task: code, decisions, conventions, risks and recent changes, within a size limit.
    Pack(cmd::pack::Args),
    /// Advice for coding agents on taking context: `read-policy` says whether to read a file in full (advisory).
    Context(cmd::context::Args),
    /// How the project evolved: decisions, knowledge and the commits and pull requests behind them, newest first.
    Timeline(cmd::timeline::Args),
    /// What has no recorded knowledge: hints you turn on, dismiss, save or turn into memories.
    Insights(cmd::insights::Args),
    /// Ask a question about the workspace (starts brok in the background if needed).
    Ask(cmd::ask::Args),
    /// Chat about the workspace, with follow-up questions.
    Chat(cmd::chat::Args),
    /// Code review of your changes (uncommitted, staged or a branch): by your LLM, or a deterministic report with --report.
    Review(cmd::git_assist::ReviewArgs),
    /// Approve what this repository's files ask of your machine: shards to run, keys to send.
    Trust(cmd::trust::Args),
    /// Run the project's checks from brok.yml, after you approve them.
    Verify(cmd::verify::Args),
    /// Hand a task's plan (or a read-only question) to a coding agent through brok-agent; nothing is changed.
    Work(cmd::work::Args),
    /// Write a commit message for the staged changes, then commit.
    Commit(cmd::git_assist::CommitArgs),
    /// Start brok in the background (bus, live indexing, agent).
    Start,
    /// Stop the background brok.
    Stop,
    /// Restart the background brok (e.g. after changing brok.yml).
    Restart,
    /// Show the background brok's log.
    Logs(cmd::service::LogsArgs),
    /// Settings of the background brok for editors (`brok daemon token`).
    #[command(subcommand)]
    Daemon(cmd::daemon::Command),
    /// Run brok in the foreground (bus, index service, shards); `brok start` runs it in the background.
    Run(cmd::run::Args),
    /// Suggest Quick Skills and shards for this workspace, from local files only (installs nothing).
    Recommend(cmd::recommend::Args),
    /// Show workspace, index, daemon and shard status.
    Status(cmd::status::Args),
    /// Configure the local LLM, coding agent integrations or index mirroring.
    Setup(cmd::setup::Args),
    /// Read and change brok.yml (`brok config get search`, `brok config set search.limit 12`).
    #[command(subcommand)]
    Config(cmd::config::Command),
    /// Keep this workspace apart: no global memories or Obsidian vault here.
    Isolate(cmd::isolate::Args),
    /// Level (guided, copilot, autonomous): how much agents explain, ask and do on their own.
    #[command(subcommand)]
    Level(cmd::level::Command),
    /// Deprecated alias of `brok level` (brok 0.21.0); to be removed.
    #[command(subcommand, hide = true)]
    Mode(cmd::level::Command),
    /// Secrets such as API keys, kept in the OS keyring for this workspace or all of them.
    #[command(subcommand)]
    Secret(cmd::secret::Command),
    /// MCP integrations for every coding agent: from the Hub's vetted registry, or added by hand.
    #[command(subcommand)]
    Integration(cmd::integration::Command),
    /// What Brokspace remembers between sessions: decisions, facts, notes, chat sessions.
    #[command(subcommand)]
    Memory(cmd::memory::Command),
    /// Workspaces this one depends on (other services, libraries): searched with it.
    #[command(subcommand)]
    Link(cmd::link::Command),
    /// Meta Workspace: register independent repositories as members and relate them (opt-in).
    #[command(subcommand)]
    Workspace(cmd::workspace::Command),
    /// Local metrics: how searches, answers and indexing perform, and what failed.
    Stats(cmd::stats::Args),
    /// Tokens the model providers reported for answers, per model and per day (local metrics; counts only).
    Usage(cmd::usage::Args),
    /// Move this workspace's machine-local state (index, memory, logs, ...) out of the project into ~/.brokspace.
    Migrate(cmd::migrate::Args),
    /// Share the index through S3, Cloudflare R2 or MinIO: push, pull, status, plan, history, restore (manual).
    #[command(subcommand)]
    Sync(cmd::sync::Command),
    /// The optional vector server that holds a search copy of the index: connect, test, sync, purge (opt-in).
    #[command(subcommand)]
    Store(cmd::store::Command),
    /// Disk used by this workspace, per kind of data, and what is left over (read only).
    Storage(cmd::storage::Args),
    /// Remove what brok can make again and nothing uses: old index files, temporary files, unfinished downloads,
    /// state of deleted projects (shows the plan; --apply removes).
    Gc(cmd::storage::GcArgs),
    /// Report a bug: gathers diagnostics (secrets masked), lets you review them, opens a prefilled issue.
    Bug(cmd::bug::Args),
    /// Check the installation and explain how to fix what is missing.
    Doctor(cmd::doctor::Args),
    /// Upgrade brok and brok-agent to the latest release and show what changed.
    Upgrade(cmd::upgrade::Args),
    /// Agent skills: list, run on the local LLM, create, export to coding agents.
    #[command(subcommand)]
    Skill(cmd::skill::Command),
    /// Serve the Brokspace tools to coding agents over MCP (stdio).
    Mcp(cmd::mcp::Args),
    /// Print shell completions (bash, zsh, fish, powershell, elvish).
    Completions {
        /// Target shell.
        shell: clap_complete::Shell,
    },
    /// Pocket Contexts: create, check, build and preview curated micro-contexts (ADR 0045).
    #[command(subcommand)]
    Pocket(cmd::pocket::Command),
    /// Manage shards.
    #[command(subcommand)]
    Shard(cmd::shard::Command),
    /// Your account on the Shard Hub: sign in with an access token, who you are, whether the Hub answers.
    #[command(
        subcommand,
        after_help = "Aliases of `brok shard`: `brok hub search | info | install (add) | update | verify | publish | submit | versions` run the command of the same name."
    )]
    Hub(cmd::hub::Command),
    /// Manage the local embedding model.
    #[command(subcommand)]
    Model(cmd::model::Command),
    /// List the models of the configured LLM providers and check that they answer.
    #[command(subcommand)]
    Llm(cmd::llm::Command),
    /// Inspect and drive the event bus (debugging and shard development).
    #[command(subcommand)]
    Bus(cmd::bus::Command),
}

/// Whether a panic message is the standard library giving up on a closed
/// pipe (`brok search | head`).
fn is_closed_pipe(message: &str) -> bool {
    (message.starts_with("failed printing to stdout") || message.starts_with("failed printing to stderr"))
        && message.contains("Broken pipe")
}

/// `println!` panics when the reader goes away, which is routine for a CLI
/// (`| head`, `| less`, `| jq -e`). Exit quietly like `grep` and `git log`
/// do; every other panic keeps its message.
fn quiet_on_closed_pipe() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message =
            payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied());
        if message.is_some_and(is_closed_pipe) {
            std::process::exit(0);
        }
        default(info);
    }));
}

/// `brok hub search | info | install | add | update | verify | publish | submit | versions` are aliases of the `brok shard`
/// commands of the same name (`add` of `install`), kept as one implementation: the arguments are rewritten before
/// parsing, so flags, help, exit codes and output are exactly those of `brok shard`. Only the first words are read, so
/// a global flag before the command still works.
fn hub_aliases(args: impl Iterator<Item = std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    let mut args: Vec<_> = args.collect();
    let Some(at) = args.iter().skip(1).position(|a| a == "hub").map(|i| i + 1) else { return args };
    // `hub` must be the command: nothing but flags before it.
    if !args[1..at].iter().all(|a| a.to_str().is_some_and(|s| s.starts_with('-'))) {
        return args;
    }
    let target = match args.get(at + 1).and_then(|a| a.to_str()) {
        Some(word @ ("search" | "info" | "install" | "update" | "verify" | "publish" | "submit" | "versions")) => {
            word.to_owned()
        }
        Some("add") => "install".to_owned(),
        _ => return args,
    };
    args[at] = "shard".into();
    args[at + 1] = target.into();
    args
}

fn main() -> ExitCode {
    // A confined step of `brok verify` is brok started again. Before anything
    // else: it must not touch the workspace, and it limits this thread.
    let mut raw = std::env::args_os().skip(1);
    match raw.next() {
        Some(arg) if arg == brok_shard::confine::STEP_COMMAND => return brok_shard::confine::step_main(raw.collect()),
        // Likewise a shard started in its sandbox (ADR 0030).
        Some(arg) if arg == brok_shard::os_sandbox::COMMAND => return brok_shard::os_sandbox::main(raw.collect()),
        _ => {}
    }
    quiet_on_closed_pipe();
    // Before parsing: `brok --version` exits inside `parse`.
    cmd::upgrade::remove_leftovers();
    let cli = Cli::parse_from(hub_aliases(std::env::args_os()));
    init_tracing(&cli);

    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => {
            ui::error(&format!("cannot start the async runtime: {e}"));
            return ExitCode::FAILURE;
        }
    };
    let command = command_name(&cli.command);
    match runtime.block_on(run(cli)) {
        Ok(code) => code,
        Err(e) => {
            if e.downcast_ref::<cmd::Reported>().is_some() {
                return ExitCode::FAILURE;
            }
            let message = format!("{e:#}");
            metrics::recorder().record_error(command, &message);
            ui::error(&message);
            // The same code as clap's own usage errors.
            if e.downcast_ref::<cmd::UsageError>().is_some() { ExitCode::from(2) } else { ExitCode::FAILURE }
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let cwd = match cli.dir {
        Some(dir) => dir,
        None => std::env::current_dir()?,
    };
    // A review report writes nothing but the report, and `review baseline` nothing but the
    // baseline: no state moved, no .gitignore repaired, no metrics.
    let read_only = matches!(&cli.command, Command::Review(args) if args.is_read_only())
        || matches!(cli.command, Command::Context(_));
    // A workspace of an older brok moves its state out of the project before anything uses it.
    if !read_only && !matches!(cli.command, Command::Migrate(_) | Command::Completions { .. }) {
        cmd::migrate::auto(&cwd);
    }
    if !read_only {
        metrics::init(&cwd);
    }
    let done = match cli.command {
        // Its exit code says how the checks went.
        Command::Verify(args) => return cmd::verify::run(&cwd, args).await,
        Command::Init(args) => cmd::init::run(&cwd, args).await,
        Command::Index(args) => cmd::index::run(&cwd, args).await,
        Command::Search(args) => cmd::search::run(&cwd, args).await,
        Command::Context(args) => cmd::context::run(&cwd, args),
        Command::Pack(args) => cmd::pack::run(&cwd, args).await,
        Command::Timeline(args) => cmd::timeline::run(&cwd, args),
        Command::Insights(args) => cmd::insights::run(&cwd, args).await,
        Command::Ask(args) => cmd::ask::run(&cwd, args).await,
        Command::Work(args) => cmd::work::run(&cwd, args).await,
        Command::Chat(args) => cmd::chat::run(&cwd, args).await,
        // Its exit code says what the review found.
        Command::Review(args) => return cmd::git_assist::review(&cwd, args).await,
        Command::Commit(args) => cmd::git_assist::commit(&cwd, args).await,
        Command::Start => cmd::service::start(&cwd).await,
        Command::Stop => cmd::service::stop(&cwd).await,
        Command::Restart => cmd::service::restart(&cwd).await,
        Command::Logs(args) => cmd::service::logs(&cwd, args).await,
        Command::Run(args) => cmd::run::run(&cwd, args).await,
        Command::Daemon(command) => cmd::daemon::run(&cwd, command),
        Command::Recommend(args) => cmd::recommend::run(&cwd, &args),
        Command::Status(args) => cmd::status::run(&cwd, args).await,
        Command::Setup(args) => cmd::setup::run(&cwd, args).await,
        Command::Config(command) => cmd::config::run(&cwd, command).await,
        Command::Isolate(args) => cmd::isolate::run(&cwd, &args),
        Command::Level(command) => cmd::level::run(&cwd, command),
        Command::Mode(command) => {
            eprintln!("{}", cmd::level::deprecation("brok mode", "brok level"));
            cmd::level::run(&cwd, command)
        }
        Command::Trust(args) => cmd::trust::run(&cwd, &args),
        Command::Secret(command) => cmd::secret::run(&cwd, command),
        Command::Integration(command) => cmd::integration::run(&cwd, command).await,
        Command::Memory(command) => cmd::memory::run(&cwd, command).await,
        Command::Link(command) => cmd::link::run(&cwd, command).await,
        Command::Workspace(command) => cmd::workspace::run(&cwd, command).await,
        Command::Stats(args) => cmd::stats::run(&cwd, args).await,
        Command::Usage(args) => cmd::usage::run(&cwd, args).await,
        Command::Migrate(args) => cmd::migrate::run(&cwd, args).await,
        Command::Sync(command) => cmd::sync::run(&cwd, command).await,
        Command::Store(command) => cmd::store::run(&cwd, command).await,
        Command::Storage(args) => cmd::storage::run(&cwd, args).await,
        Command::Gc(args) => cmd::storage::gc(&cwd, args).await,
        Command::Bug(args) => cmd::bug::run(&cwd, args).await,
        Command::Doctor(args) => cmd::doctor::run(&cwd, args).await,
        Command::Upgrade(args) => cmd::upgrade::run(&cwd, args).await,
        Command::Skill(command) => cmd::skill::run(&cwd, command).await,
        Command::Mcp(args) => cmd::mcp::run(&cwd, args).await,
        Command::Completions { shell } => {
            use clap::CommandFactory;
            let mut script = Vec::new();
            clap_complete::generate(shell, &mut Cli::command(), "brok", &mut script);
            // A closed pipe (`brok completions bash | head`) is not an error.
            let _ = std::io::Write::write_all(&mut std::io::stdout(), &script);
            Ok(())
        }
        Command::Pocket(command) => cmd::pocket::run(&cwd, command),
        Command::Shard(command) => {
            // Boxed: its future is large, and inline it would grow the stack of every command (Windows has 1 MiB).
            Box::pin(cmd::shard::run(&cwd, command)).await
        }
        // Its exit code says whether you are signed in and the Hub answers.
        Command::Hub(command) => return cmd::hub::run(command).await,
        Command::Model(command) => cmd::model::run(&cwd, command).await,
        Command::Llm(command) => cmd::llm::run(&cwd, command).await,
        Command::Bus(command) => cmd::bus::run(&cwd, command).await,
    };
    done.map(|()| ExitCode::SUCCESS)
}

/// The subcommand's name, for metrics and reports.
fn command_name(command: &Command) -> &'static str {
    match command {
        Command::Init(_) => "init",
        Command::Index(_) => "index",
        Command::Search(_) => "search",
        Command::Context(_) => "context",
        Command::Pack(_) => "pack",
        Command::Timeline(_) => "timeline",
        Command::Insights(_) => "insights",
        Command::Ask(_) => "ask",
        Command::Work(_) => "work",
        Command::Chat(_) => "chat",
        Command::Review(_) => "review",
        Command::Commit(_) => "commit",
        Command::Verify(_) => "verify",
        Command::Trust(_) => "trust",
        Command::Start => "start",
        Command::Stop => "stop",
        Command::Restart => "restart",
        Command::Logs(_) => "logs",
        Command::Run(_) => "run",
        Command::Daemon(_) => "daemon",
        Command::Recommend(_) => "recommend",
        Command::Status(_) => "status",
        Command::Setup(_) => "setup",
        Command::Config(_) => "config",
        Command::Isolate(_) => "isolate",
        Command::Level(_) => "level",
        Command::Mode(_) => "mode",
        Command::Secret(_) => "secret",
        Command::Integration(_) => "integration",
        Command::Memory(_) => "memory",
        Command::Link(_) => "link",
        Command::Workspace(_) => "workspace",
        Command::Stats(_) => "stats",
        Command::Usage(_) => "usage",
        Command::Migrate(_) => "migrate",
        Command::Sync(_) => "sync",
        Command::Store(_) => "store",
        Command::Storage(_) => "storage",
        Command::Gc(_) => "gc",
        Command::Bug(_) => "bug",
        Command::Doctor(_) => "doctor",
        Command::Upgrade(_) => "upgrade",
        Command::Skill(_) => "skill",
        Command::Mcp(_) => "mcp",
        Command::Completions { .. } => "completions",
        Command::Pocket(_) => "pocket",
        Command::Shard(_) => "shard",
        Command::Hub(_) => "hub",
        Command::Model(_) => "model",
        Command::Llm(_) => "llm",
        Command::Bus(_) => "bus",
    }
}

fn init_tracing(cli: &Cli) {
    // `brok run` is a long-running service: show what it does by default.
    let base = match (&cli.command, cli.quiet, cli.verbose) {
        (_, true, _) => "error",
        (Command::Run(_), false, 0) => "info",
        (_, false, 0) => "warn",
        (_, false, 1) => "info",
        (_, false, 2) => "debug",
        _ => "trace",
    };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        // Dependencies stay quiet unless asked for explicitly.
        EnvFilter::new(format!("warn,brok={base},brok_cli={base},brok_core={base},brok_bus={base},brok_index={base},brok_shard={base},brok_skills={base},brok_sdk={base},shard=info"))
    });
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_target(false)
        .init();
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        super::Cli::command().debug_assert();
    }
}

#[cfg(test)]
mod pipe_tests {
    use super::is_closed_pipe;

    #[test]
    fn only_a_closed_pipe_is_quiet() {
        assert!(is_closed_pipe("failed printing to stdout: Broken pipe (os error 32)"));
        assert!(is_closed_pipe("failed printing to stderr: Broken pipe (os error 32)"));
        assert!(!is_closed_pipe("failed printing to stdout: No space left on device (os error 28)"));
        assert!(!is_closed_pipe("index out of bounds: the len is 1 but the index is 5"));
    }
}

#[cfg(test)]
mod alias_tests {
    use super::hub_aliases;

    fn rewritten(args: &[&str]) -> Vec<String> {
        hub_aliases(args.iter().map(std::ffi::OsString::from))
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn hub_catalog_commands_become_shard_commands() {
        assert_eq!(rewritten(&["brok", "hub", "search", "x"]), ["brok", "shard", "search", "x"]);
        assert_eq!(rewritten(&["brok", "hub", "add", "a/b"]), ["brok", "shard", "install", "a/b"]);
        assert_eq!(rewritten(&["brok", "-v", "hub", "versions", "a/b"]), ["brok", "-v", "shard", "versions", "a/b"]);
        assert_eq!(
            rewritten(&["brok", "hub", "submit", "https://github.com/o/r"]),
            ["brok", "shard", "submit", "https://github.com/o/r"]
        );
    }

    #[test]
    fn everything_else_is_left_alone() {
        for args in [
            &["brok", "hub", "login"][..],
            &["brok", "hub"],
            &["brok", "hub", "--help"],
            &["brok", "shard", "search", "hub", "search"],
            &["brok", "ask", "hub", "search"],
        ] {
            assert_eq!(rewritten(args), args);
        }
    }
}
