//! `brok setup agents`: make coding agents Brokspace-aware.
//!
//! Two things per agent: the built-in (and workspace/shard) skills in the
//! folder the agent reads, and the `brok mcp` server so the agent can call
//! `brok_search` and `brok_status` as tools. The approved MCP integrations of
//! `brok.yml` (`brok integration`) are written next to it.

use std::path::Path;

use anyhow::Result;
use brok_core::Workspace;
use brok_skills::Catalog;
use dialoguer::MultiSelect;

use crate::integrations::{self, Agent, McpSetup};
use crate::ui;

/// Arguments of `brok setup agents`.
#[derive(Debug, Default, clap::Args)]
pub struct Args {
    /// Agents to configure (default: the ones detected).
    #[arg(short, long, value_enum)]
    pub agent: Vec<Agent>,
    /// Do not export skills.
    #[arg(long)]
    pub no_skills: bool,
    /// Do not register the MCP server.
    #[arg(long)]
    pub no_mcp: bool,
    /// Accept the detected agents without asking.
    #[arg(short, long)]
    pub yes: bool,
    /// Only list the files that would be written.
    #[arg(long)]
    pub dry_run: bool,
    /// With `--dry-run`, `--status`, `--enable` or `--disable`, print JSON.
    #[arg(long)]
    pub json: bool,
    /// Report, per agent, whether brok is connected (MCP entry and Quick Skills).
    #[arg(long, conflicts_with_all = ["enable", "disable", "dry_run"])]
    pub status: bool,
    /// Connect one agent (Quick Skills and MCP), without asking. Idempotent.
    #[arg(long, value_enum, value_name = "ID", conflicts_with_all = ["disable", "dry_run", "agent"])]
    pub enable: Option<Agent>,
    /// Disconnect one agent, removing only what brok added. Idempotent.
    #[arg(long, value_enum, value_name = "ID", conflicts_with_all = ["dry_run", "agent"])]
    pub disable: Option<Agent>,
}

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    if args.json && !(args.dry_run || args.status || args.enable.is_some() || args.disable.is_some()) {
        anyhow::bail!("--json goes with --dry-run, --status, --enable or --disable");
    }
    if args.status {
        let root = brok_core::Workspace::discover(cwd).map_or_else(|_| cwd.to_path_buf(), |w| w.root().to_path_buf());
        let agents = integrations::status(&root);
        if args.json {
            println!("{}", serde_json::json!({ "agents": agents }));
        } else {
            for a in agents {
                let state = match a.connected {
                    Some(true) => "connected",
                    Some(false) => "not connected",
                    None => "configured in user settings (not checked)",
                };
                let found = if a.detected { "detected" } else { "not detected" };
                ui::step(&format!("{} ({}): {state}, {found}", a.name, a.id));
            }
        }
        return Ok(());
    }
    if let Some(agent) = args.disable {
        let workspace = crate::cmd::workspace(cwd)?;
        let removed = integrations::disable(workspace.root(), agent)?;
        if args.json {
            let manual = (agent == Agent::Codex)
                .then(|| serde_json::json!({ "file": "~/.codex/config.toml", "remove": "[mcp_servers.brokspace]" }));
            println!("{}", serde_json::json!({ "id": agent.id(), "removed": removed, "manual": manual }));
        } else {
            if let Some(file) = &removed.mcp {
                ui::success(&format!("{}: MCP server removed from {file}", agent.label()));
            }
            if removed.skills > 0 {
                ui::success(&format!("{}: {} Quick Skills removed", agent.label(), removed.skills));
            }
            if removed.skills_left > 0 {
                ui::hint(&format!(
                    "{} Quick Skills stay in .agents/skills/, shared with other agents: run `brok setup agents --disable agents` to remove them",
                    removed.skills_left
                ));
            }
            if removed.mcp.is_none() && removed.skills == 0 {
                ui::step(&format!("{}: nothing brok added was found", agent.label()));
            }
            if agent == Agent::Codex {
                ui::hint(
                    "Codex keeps MCP servers in ~/.codex/config.toml; remove [mcp_servers.brokspace] there by hand",
                );
            }
        }
        return Ok(());
    }
    if let Some(agent) = args.enable {
        let workspace = crate::cmd::workspace(cwd)?;
        let args = Args { agent: vec![agent], yes: true, enable: None, ..args };
        if args.json {
            // Keep stdout pure JSON: write, then report the resulting status.
            let manual = write_quietly(&workspace, &args)?;
            let status = integrations::status(workspace.root()).into_iter().find(|s| s.id == agent.id());
            println!("{}", serde_json::json!({ "id": agent.id(), "status": status, "manual": manual }));
            return Ok(());
        }
        return configure(&workspace, &args);
    }
    if args.dry_run {
        // Also answers before `brok init`, so a setup can ask first.
        let root = brok_core::Workspace::discover(cwd).map_or_else(|_| cwd.to_path_buf(), |w| w.root().to_path_buf());
        let agents = if args.agent.is_empty() { integrations::detect(&root) } else { args.agent.clone() };
        let files = integrations::planned_files(&root, &agents, !args.no_skills, !args.no_mcp);
        if args.json {
            println!("{}", serde_json::json!({ "files": files }));
        } else if files.is_empty() {
            ui::step("Nothing would be written into this project.");
        } else {
            ui::step("Would write into this project:");
            for file in files {
                ui::hint(&format!("  {file}"));
            }
        }
        return Ok(());
    }
    let workspace = crate::cmd::workspace(cwd)?;
    configure(&workspace, &args)
}

/// Writes Quick Skills and the MCP entry for `args.agent` without printing.
/// Returns `{file, snippet}` for an agent whose MCP entry is added by hand.
fn write_quietly(workspace: &Workspace, args: &Args) -> Result<Option<serde_json::Value>> {
    let root = workspace.root();
    let mut manual = None;
    if !args.no_skills {
        let catalog = Catalog::load(workspace);
        let dirs: Vec<_> = args.agent.iter().map(|a| a.skills_dir(root, false)).collect();
        integrations::export_skills(root, &catalog, &dirs)?;
    }
    if !args.no_mcp {
        for agent in &args.agent {
            if let Some(integrations::McpSetup::Manual { file, snippet }) = integrations::configure_mcp(root, *agent)? {
                manual = Some(serde_json::json!({ "file": file, "snippet": snippet }));
            }
        }
        let (approved, _) = crate::cmd::integration::split_approved(workspace)?;
        let managed =
            brok_core::integrations::Lock::load(&workspace.paths().brokspace)?.integrations.into_keys().collect();
        for agent in &args.agent {
            integrations::sync_integrations(root, *agent, &approved, &managed)?;
        }
    }
    Ok(manual)
}

/// The reusable flow, also driven by `brok init`.
pub fn configure(workspace: &Workspace, args: &Args) -> Result<()> {
    let root = workspace.root();
    let agents = if !args.agent.is_empty() {
        args.agent.clone()
    } else if ui::interactive() && !args.yes {
        let detected = integrations::detect(root);
        let labels: Vec<&str> = Agent::ALL.iter().map(|a| a.label()).collect();
        let checked: Vec<bool> = Agent::ALL.iter().map(|a| detected.contains(a)).collect();
        let picked = MultiSelect::new()
            .with_prompt("Connect which coding agents? (space toggles, enter confirms)")
            .items(&labels)
            .defaults(&checked)
            .interact()?;
        picked.into_iter().map(|i| Agent::ALL[i]).collect()
    } else {
        integrations::detect(root)
    };
    if agents.is_empty() {
        ui::step("No agent selected; nothing to do.");
        return Ok(());
    }

    if !args.no_skills {
        let catalog = Catalog::load(workspace);
        let dirs: Vec<_> = agents.iter().map(|a| a.skills_dir(root, false)).collect();
        for (dir, count) in integrations::export_skills(root, &catalog, &dirs)? {
            let shown =
                brok_core::fsutil::to_workspace_relative(root, &dir).unwrap_or_else(|| dir.display().to_string());
            ui::success(&format!("{count} skills in {shown}"));
        }
    }
    if !args.no_mcp {
        for agent in &agents {
            match integrations::configure_mcp(root, *agent)? {
                Some(McpSetup::Written(path)) => {
                    let shown = brok_core::fsutil::to_workspace_relative(root, &path)
                        .unwrap_or_else(|| path.display().to_string());
                    ui::success(&format!("{}: MCP server registered in {shown}", agent.label()));
                }
                Some(McpSetup::Manual { file, snippet }) => {
                    ui::step(&format!("{}: add this to {file} to enable the brok MCP tools:", agent.label()));
                    for line in snippet.lines() {
                        ui::hint(&format!("  {line}"));
                    }
                }
                None => {}
            }
        }
        crate::cmd::integration::write_agents(workspace, &agents)?;
        if !integrations::on_path("brok") {
            ui::warn("`brok` is not on PATH, so agents cannot start `brok mcp` yet; add its folder to PATH");
        }
    }
    ui::step(
        "In your agent, try /ask-brok or ask it to use brok_search. Commit these files to share them with your team.",
    );
    Ok(())
}
