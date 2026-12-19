//! `brok work`: hands the read-only part of the `/work` flow (understand,
//! inspect, plan) to a coding agent through brok-agent's agent-execution
//! providers (`agent:exec`, brokspace/brok-agent#28 and #183).
//!
//! Only `plan` (the default) and `read-only` are offered: the agent changes
//! nothing. Implementing the plan stays with the developer, or with `/work`
//! in their own coding agent, where every write is approved. Providers are
//! switched on in the user's own `agent-exec.json` (see brok-agent's
//! `docs/adr/0001-agent-execution-providers.md`); brok never enables one.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use brok_sdk::{Event, Topic};
use clap::Parser;
use serde_json::{Value, json};

use crate::{daemon, ui};

const EXEC: &str = "agent:exec";
const LIST: &str = "agent:exec.list";
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// Extra time on top of the run's own budget, for the reply to arrive.
const SLACK: Duration = Duration::from_secs(30);
const DEFAULT_WALL: u64 = 900;

/// The plan the `/work` skill asks for at step 4, as the task's instruction.
const PLAN_STEPS: &str = "Follow the first four steps of a careful development flow and stop there. \
1. Understand: restate the goal and how we will know it is done. \
2. Inspect: find the modules, symbols and tests involved. \
3. Specify: list the requirements and numbered acceptance criteria, each with how to check it. \
4. Plan: a short plan in ordered slices, with the tests for each and the risks.";

#[derive(Debug, Parser)]
pub struct Args {
    /// The task, in words.
    #[arg(required_unless_present = "providers")]
    pub task: Vec<String>,
    /// The agent-execution provider to use (`brok work --providers` lists them).
    #[arg(long, short = 'p')]
    pub provider: Option<String>,
    /// Only inspect and answer, no plan (`read-only` mode). The default is a plan.
    #[arg(long)]
    pub read_only: bool,
    /// Repository ids to work in: `workspace` (the default) or Meta Workspace members.
    #[arg(long = "repo")]
    pub repositories: Vec<String>,
    /// Installed integrations (`brok integration`) to hand to the agent; their read-only tools only.
    #[arg(long = "connector")]
    pub connectors: Vec<String>,
    /// Accept an agent that is only told which repositories to use (Codex, Gemini CLI, Qwen Code).
    #[arg(long)]
    pub accept_advisory_scope: bool,
    /// Time budget in seconds.
    #[arg(long, default_value_t = DEFAULT_WALL)]
    pub timeout: u64,
    /// Model to ask the agent for.
    #[arg(long)]
    pub model: Option<String>,
    /// List the providers and exit.
    #[arg(long)]
    pub providers: bool,
    /// Print the reply as JSON.
    #[arg(long)]
    pub json: bool,
}

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let (client, _inbox) = daemon::connect_or_start(&workspace).await?;
    let listed = request(&client, LIST, json!({}), LIST_TIMEOUT).await?;
    if args.providers {
        return print_providers(&listed, args.json);
    }
    let available: Vec<&str> = listed["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["state"] == "available")
        .filter_map(|p| p["id"].as_str())
        .collect();
    let provider = match (&args.provider, available.as_slice()) {
        (Some(provider), _) => provider.clone(),
        (None, [only]) => (*only).to_owned(),
        (None, []) => bail!("no agent-execution provider is available: `brok work --providers` says why"),
        (None, _) => bail!("several providers are available ({}): pick one with --provider", available.join(", ")),
    };
    let request_body = payload(&args, &provider);
    if !args.json {
        ui::step(&format!(
            "Handing the task to `{provider}` ({}; it changes nothing)",
            request_body["mode"].as_str().unwrap_or("")
        ));
    }
    let wall = Duration::from_secs(args.timeout);
    let reply = request(&client, EXEC, request_body, wall + SLACK).await?;
    print_result(&reply, args.json)
}

/// The `agent:exec` request. Never `edit`; the connector approval is given
/// only for connectors the developer named on the command line.
fn payload(args: &Args, provider: &str) -> Value {
    let task = args.task.join(" ");
    let (mode, prompt) =
        if args.read_only { ("read-only", task) } else { ("plan", format!("{PLAN_STEPS}\n\nTask: {task}")) };
    let mut body = json!({
        "task_id": format!("work-{}", std::process::id()),
        "provider": provider,
        "prompt": prompt,
        "mode": mode,
        "repositories": args.repositories,
        "accept_advisory_scope": args.accept_advisory_scope,
        "wall_seconds": args.timeout,
    });
    if let Some(model) = &args.model {
        body["model"] = json!(model);
    }
    if !args.connectors.is_empty() {
        body["connectors"] = json!(args.connectors);
        body["approved"] = json!(["connector"]);
    }
    body
}

async fn request(client: &brok_sdk::BrokClient, topic: &str, payload: Value, timeout: Duration) -> Result<Value> {
    let event = Event::new(Topic::new(topic).context("topic")?, payload);
    let mut replies = client.request(event).await?;
    match replies.next_timeout(timeout).await {
        Ok(reply) => Ok(reply.payload),
        Err(brok_sdk::ClientError::Timeout) => bail!(
            "no answer on `{topic}`: brok-agent answers it only when a provider is switched on in your \
             agent-exec.json (see `brok doctor`)"
        ),
        Err(e) => Err(e.into()),
    }
}

fn print_providers(listed: &Value, as_json: bool) -> Result<()> {
    if as_json {
        println!("{}", ui::printable_json(&listed.to_string()));
        return Ok(());
    }
    let providers = listed["providers"].as_array().cloned().unwrap_or_default();
    if providers.is_empty() {
        ui::step("No agent-execution provider is switched on.");
    }
    for p in providers {
        let id = p["id"].as_str().unwrap_or("?");
        let state = p["state"].as_str().unwrap_or("?");
        let detail = p["version"].as_str().or(p["reason"].as_str()).unwrap_or("");
        println!("{}", ui::printable(&format!("{id}\t{state}\t{detail}")));
    }
    Ok(())
}

fn print_result(reply: &Value, as_json: bool) -> Result<()> {
    if as_json {
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{}", ui::printable_json(&reply.to_string()))?;
    } else if let Some(summary) = reply["summary"].as_str().filter(|s| !s.is_empty()) {
        println!("{}", ui::printable_block(summary));
    }
    match reply["status"].as_str() {
        Some("completed") => Ok(()),
        Some(status) => {
            let reason = reply["reason"].as_str().unwrap_or("");
            bail!("the agent run ended `{status}`: {}", ui::printable(reason))
        }
        None => bail!("unexpected reply from brok-agent"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(extra: &[&str]) -> Args {
        Args::parse_from(["work"].iter().chain(extra).chain(["add", "retries"].iter()))
    }

    #[test]
    fn the_default_is_a_plan_and_never_an_edit() {
        let body = payload(&args(&[]), "claude");
        assert_eq!(body["mode"], "plan");
        assert!(body["prompt"].as_str().unwrap().ends_with("Task: add retries"));
        assert!(body.get("approved").is_none() && body.get("connectors").is_none());
        assert_eq!(payload(&args(&["--read-only"]), "claude")["mode"], "read-only");
    }

    #[test]
    fn named_connectors_are_the_only_approval_sent() {
        let body = payload(&args(&["--connector", "tickets", "--repo", "api"]), "claude");
        assert_eq!(body["connectors"], json!(["tickets"]));
        assert_eq!(body["approved"], json!(["connector"]));
        assert_eq!(body["repositories"], json!(["api"]));
    }
}
