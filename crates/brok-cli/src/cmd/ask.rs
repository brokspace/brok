//! `brok ask`

use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use brok_core::Workspace;
use brok_core::config::LlmProvider;
use brok_core::memory::mask_secrets;
use brok_sdk::payload::{
    AskChunk, AskDone, AskFailed, AskRequest, ChatRole, PackUse, SearchRequest, SearchResults, SourceRef,
};
use brok_sdk::{BrokClient, Event};
use console::style;
use serde_json::json;

use crate::run_events::{MODEL_STEP, PACK_STEP, RunChange, RunTracker, SEARCH_STEP, StepKind};
use crate::{daemon, ui};

/// Arguments of `brok ask`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// The question.
    #[arg(required = true, num_args = 1..)]
    prompt: Vec<String>,
    /// LLM provider from `llm.providers` in brok.yml.
    #[arg(short, long)]
    provider: Option<String>,
    /// Number of context chunks to retrieve.
    #[arg(short, long)]
    context: Option<usize>,
    /// Earlier turns of the conversation: a JSON file holding
    /// `[{"role": "user" | "assistant", "content": "..."}]`.
    #[arg(long, value_name = "FILE")]
    history: Option<std::path::PathBuf>,
    /// How to answer: `single` (the default), `review` (a second model checks a
    /// draft) or `panel` (several models answer, one merges). Needs
    /// `orchestration.enabled` in the agent settings.
    #[arg(short, long, value_parser = ["single", "review", "panel"])]
    workflow: Option<String>,
    #[command(flatten)]
    level: super::level::Override,
    /// Stream JSON events, one per line, instead of text (for editors and scripts).
    #[arg(long)]
    json: bool,
    /// With `--json`, also stream `step` events (schema version; only `v1`).
    #[arg(long, value_name = "VERSION", value_parser = [EVENTS_V1], requires = "json")]
    events: Option<String>,
    /// With `--events v1`, let the agent ask to run a tool that writes: brok
    /// prints `tool` and `approval_required` events and waits for the answer
    /// on stdin. Without it, every such request is rejected.
    #[arg(long, requires = "events")]
    allow_writes: bool,
}

/// The only version of the `--events` schema.
pub const EVENTS_V1: &str = "v1";

/// Time to wait for the first answer fragment: a 7B model on a laptop CPU
/// reads a long prompt (a review, a skill) at ~15 tokens/s, so minutes can
/// pass before it writes anything.
const FIRST_TOKEN_TIMEOUT: Duration = Duration::from_secs(600);
/// Time without a new fragment once the answer is streaming.
const IDLE_TIMEOUT: Duration = Duration::from_secs(180);

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let history = match &args.history {
        Some(path) => {
            let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
            serde_json::from_str(&text).with_context(|| format!("{}: expected [{{role, content}}]", path.display()))?
        }
        None => Vec::new(),
    };
    let catalog = brok_skills::Catalog::load(&workspace);
    let skill = super::level::attach(&workspace, &catalog, args.level.choice()?, None)?;
    let (client, _inbox) = daemon::connect_to_ask(&workspace, args.provider.as_deref()).await?;
    let request = AskRequest {
        prompt: args.prompt.join(" "),
        provider: args.provider,
        context_chunks: args.context,
        skill,
        history,
        workflow: args.workflow,
    };
    answer(&client, &request, Output::for_args(args.json, args.events.as_deref(), args.allow_writes), &workspace)
        .await
        .map(drop)
}

/// Where answer fragments go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// Printed as they arrive; sources go to stderr.
    Terminal,
    /// JSON events on stdout, one per line: `{"type":"chunk","text":...}`
    /// while the answer streams, then `{"type":"done","provider":...,
    /// "model":...,"sources":[...]}` (and `"steps"` when a workflow answered,
    /// `"usage"` when the provider reported token counts). Failures exit non-zero, message on stderr.
    Json,
    /// `Json` plus `{"type":"step",...}` events (`--events v1`).
    JsonEvents,
    /// `JsonEvents`, and the agent may ask to write (`--allow-writes`):
    /// `tool` and `approval_required` events, answers on stdin.
    JsonEventsWrites,
    /// Only collected.
    Silent,
}

impl Output {
    /// `Json` when asked for, `Terminal` otherwise.
    pub fn text_or_json(json: bool) -> Self {
        if json { Output::Json } else { Output::Terminal }
    }

    /// Whether `step` events go to stdout.
    pub fn events(self) -> bool {
        matches!(self, Output::JsonEvents | Output::JsonEventsWrites)
    }

    /// From `--json`, `--events` and `--allow-writes`.
    pub fn for_args(json: bool, events: Option<&str>, allow_writes: bool) -> Self {
        match (json, events) {
            (true, Some(_)) if allow_writes => Output::JsonEventsWrites,
            (true, Some(_)) => Output::JsonEvents,
            _ => Output::text_or_json(json),
        }
    }
}

/// Sends `request` to the agent and streams the answer to stdout (sources
/// go to stderr so the answer can be piped). Returns the full answer.
pub async fn stream(client: &BrokClient, request: &AskRequest, workspace: &Workspace) -> Result<String> {
    answer(client, request, Output::Terminal, workspace).await
}

/// Sends `request` and returns the full answer text.
pub async fn answer(
    client: &BrokClient,
    request: &AskRequest,
    output: Output,
    workspace: &Workspace,
) -> Result<String> {
    answer_done(client, request, output, workspace).await.map(|(text, _)| text)
}

/// Sends `request` and returns the full answer text and who answered it.
pub async fn answer_done(
    client: &BrokClient,
    request: &AskRequest,
    output: Output,
    workspace: &Workspace,
) -> Result<(String, AskDone)> {
    let llm = &workspace.config().llm;
    let mut waiting = (output == Output::Terminal && ui::interactive())
        .then(|| ui::spinner("Thinking (a local model on a CPU can take a minute or more)"));
    let started = Instant::now();
    let mut first_token = None;
    let mut dropped = None;
    let asked = request.provider.as_deref().unwrap_or(&llm.default);
    let fallback = (asked, llm.fallback.as_slice());
    let mut tracker = RunTracker::new(client, output, request);
    tracker.run(RunChange::Started, None).await;
    let result = match llm.providers.get(asked).filter(|provider| provider.is_cli()) {
        Some(provider) => {
            answer_with_cli(client, workspace, request, (asked, provider), &mut tracker, &mut waiting, &mut first_token)
                .await
        }
        None => {
            // The agent searches, reads memories and calls the model itself:
            // from here that is one step.
            let step =
                tracker.start(MODEL_STEP, StepKind::Network, &format!("Answer with {asked} (via brok-agent)")).await;
            let result = receive(client, request, output, fallback, &mut waiting, &mut first_token, &mut dropped).await;
            // The agent says with its answer what became of the Context Pack.
            if let Ok((_, AskDone { pack: Some(pack), .. })) = &result {
                let read = tracker.start(PACK_STEP, StepKind::Read, &ui::printable(&pack_line(pack))).await;
                tracker.end(read, None).await;
            }
            tracker.end(step, result.as_ref().err()).await;
            result
        }
    };
    match &result {
        Ok(_) => tracker.run(RunChange::Finished, None).await,
        Err(e) => tracker.run(RunChange::Failed, Some(e)).await,
    }
    if let Some(spinner) = waiting {
        spinner.finish_and_clear();
    }
    // Local metrics (`brok stats`): how long answers take and how often they fail.
    let (provider, model) = match &result {
        Ok((_, done)) => (Some(done.provider.as_str()), Some(done.model.as_str())),
        Err(_) => (None, None),
    };
    let first_token_ms = first_token.map(|at: Instant| u64::try_from((at - started).as_millis()).unwrap_or(u64::MAX));
    let mut data = json!({
        "ok": result.is_ok(), "skill": request.skill.as_ref().map(|s| s.name.as_str()),
        "provider": provider, "model": model, "first_token_ms": first_token_ms, "turns": request.history.len(),
        "workflow": request.workflow, "steps": result.as_ref().map_or(0, |(_, done)| done.steps.len()),
    });
    // What the provider reported, counts only (`brok usage`). Absent when it reported none, and for an agent
    // CLI, which never does: a reader must tell "not reported" from zero.
    if let Ok((_, done)) = &result {
        if let Some(usage) = &done.usage {
            data["input_tokens"] = json!(usage.input_tokens);
            data["output_tokens"] = json!(usage.output_tokens);
        }
        if llm.providers.get(&done.provider).is_some_and(|p| p.is_cli()) {
            data["cli"] = json!(true);
        }
    }
    // The agent found context and had no room for it: counts only, so that `brok usage` and `brok status` can say so.
    if let Some(dropped) = &dropped {
        data["context_dropped"] = json!(true);
        data["context_dropped_tokens"] = json!(dropped.dropped_tokens);
        data["context_budget_tokens"] = json!(dropped.budget_tokens);
    }
    crate::metrics::recorder().record("answer", Some(started.elapsed()), data);
    result
}

async fn receive(
    client: &BrokClient,
    request: &AskRequest,
    output: Output,
    fallback: (&str, &[String]),
    waiting: &mut Option<indicatif::ProgressBar>,
    first_token: &mut Option<Instant>,
    dropped: &mut Option<ContextDropped>,
) -> Result<(String, AskDone)> {
    let mut replies = client.request(Event::from_payload(request)?).await?;
    let mut stdout = std::io::stdout().lock();
    let mut shown = ui::Answer::default();
    let mut text = String::new();
    let mut approvals = crate::approvals::Approvals::new(output == Output::JsonEventsWrites);
    loop {
        let timeout = if text.is_empty() { FIRST_TOKEN_TIMEOUT } else { IDLE_TIMEOUT };
        let reply = match replies.next_timeout(timeout).await {
            Ok(reply) => reply,
            Err(brok_sdk::ClientError::Timeout) if text.is_empty() => bail!(
                "no answer from the agent. Check `brok doctor`: the LLM must be reachable and brok-agent installed"
            ),
            Err(e) => return Err(e.into()),
        };
        if reply.topic.as_str() == crate::approvals::TOOL_TOPIC {
            decide_tool(client, &reply.payload, output, &mut approvals, &mut stdout).await?;
        } else if let Ok(chunk) = reply.decode::<AskChunk>() {
            if let Some(spinner) = waiting.take() {
                spinner.finish_and_clear();
            }
            first_token.get_or_insert_with(Instant::now);
            match output {
                Output::Terminal => stdout.write_all(shown.show(&chunk.text).as_bytes())?,
                Output::Json | Output::JsonEvents | Output::JsonEventsWrites => {
                    let event = json!({ "type": "chunk", "text": chunk.text }).to_string();
                    writeln!(stdout, "{}", ui::printable_json(&event))?
                }
                Output::Silent => {}
            }
            stdout.flush()?;
            text.push_str(&chunk.text);
        } else if let Ok(done) = reply.decode::<AskDone>() {
            *dropped = ContextDropped::read(&reply.payload);
            let replaced = replaced_provider(fallback, &done.provider);
            if output == Output::Terminal {
                write!(stdout, "{}", shown.end())?;
                writeln!(stdout)?;
            }
            // On stderr, so the answer (or a commit message) stays as it is.
            if let Some(asked) = replaced {
                ui::warn(&format!(
                    "Answered by the fallback `{}` ({}): `{asked}` did not answer (out of quota, rate limited, \
                     unreachable or timed out)",
                    done.provider, done.model
                ));
            }
            match output {
                Output::Terminal => {
                    print_pack(&done);
                    print_dropped(dropped.as_ref());
                    print_sources(&done);
                    print_steps(&done);
                    print_usage(&done);
                }
                Output::Json | Output::JsonEvents | Output::JsonEventsWrites => {
                    writeln!(
                        stdout,
                        "{}",
                        ui::printable_json(&done_event(&done, replaced, dropped.as_ref()).to_string())
                    )?;
                    stdout.flush()?;
                }
                Output::Silent => {}
            }
            return Ok((text, done));
        } else if let Ok(failed) = reply.decode::<AskFailed>() {
            bail!("the agent failed: {}", failed.message);
        }
    }
}

/// Answers an agent's request to run a tool that writes (brok#152): rejected
/// unless the caller passed `--allow-writes`, asked on stdin otherwise. The
/// decision goes to the agent on the bus; brok never runs the tool.
async fn decide_tool(
    client: &BrokClient,
    payload: &serde_json::Value,
    output: Output,
    approvals: &mut crate::approvals::Approvals,
    stdout: &mut std::io::StdoutLock<'_>,
) -> Result<()> {
    use crate::approvals::{APPROVAL_TOPIC, Decision, ToolRequest, approval_event, sanitize, tool_event};
    let id = payload.get("id").and_then(|id| id.as_str()).unwrap_or_default().chars().take(300).collect::<String>();
    let request =
        serde_json::from_value::<ToolRequest>(payload.clone()).map_err(|_| "invalid_request").and_then(sanitize);
    let decision = match request {
        Err(reason) => Decision::Reject(reason),
        Ok(_) if !approvals.first_time(&id) => Decision::Reject("already_decided"),
        Ok(request) => {
            if output.events() {
                writeln!(stdout, "{}", ui::printable_json(&tool_event(&request).to_string()))?;
            }
            if approvals.allowed() {
                writeln!(stdout, "{}", ui::printable_json(&approval_event(&request).to_string()))?;
                stdout.flush()?;
                approvals.ask(&id).await
            } else {
                if output == Output::Terminal {
                    ui::warn(&format!(
                        "the agent asked to run `{}`, which writes files: rejected. Writes need \
                         `--json --events v1 --allow-writes`",
                        request.name
                    ));
                }
                Decision::Reject("writes_disabled")
            }
        }
    };
    let event = decision.event(&id);
    if output.events() {
        let mut line = event.clone();
        line["type"] = json!("approval_resolved");
        writeln!(stdout, "{line}")?;
        stdout.flush()?;
    }
    // Best effort: an agent that went away has nothing left to run.
    if let Ok(topic) = brok_sdk::Topic::new(APPROVAL_TOPIC) {
        let _ = client.publish(Event::new(topic, event)).await;
    }
    Ok(())
}

/// Answers with an agent CLI (`kind: cli`) run by brok itself as a
/// subprocess: context comes from the index service, the prompt goes to the
/// CLI on stdin, and its output streams as `chunk` events and ends with
/// `done`, like an answer of the agent.
async fn answer_with_cli(
    client: &BrokClient,
    workspace: &Workspace,
    request: &AskRequest,
    (name, provider): (&str, &LlmProvider),
    tracker: &mut RunTracker<'_>,
    waiting: &mut Option<indicatif::ProgressBar>,
    first_token: &mut Option<Instant>,
) -> Result<(String, AskDone)> {
    let output = tracker.output();
    // Same consent as a model server: a command line that only the
    // repository's brok.yml names is not started.
    let approved = super::trust::approved_llm(workspace);
    if !approved.providers.contains_key(name) {
        bail!(
            "the agent CLI of provider `{name}` ({}) is not used: you have not approved it on this machine. Run `brok trust`",
            provider.endpoint()
        );
    }
    if request.workflow.as_deref().is_some_and(|w| w != "single") {
        bail!("an agent CLI answers alone: workflows need the agent (drop --workflow, or choose another provider)");
    }
    let limit = request.context_chunks.unwrap_or(workspace.config().search.limit);
    let hits = if limit == 0 {
        Vec::new()
    } else {
        let search = SearchRequest::new(request.prompt.clone()).limit(limit);
        let step = tracker.start(SEARCH_STEP, StepKind::Read, "Search the workspace index").await;
        match client.call::<SearchRequest, SearchResults>(&search, Duration::from_secs(60)).await {
            Ok(results) => {
                tracker.end(step, None).await;
                results.hits
            }
            Err(e) => {
                let e = anyhow::Error::from(e);
                tracker.end(step, Some(&e)).await;
                ui::warn(&format!("answering without workspace context: {e}"));
                Vec::new()
            }
        }
    };
    super::scope::count_hits(workspace, hits.iter().map(|hit| (hit, None)));
    let prompt = cli_prompt(request, &hits);
    let sources = hits
        .iter()
        .map(|hit| SourceRef {
            path: hit.path.clone(),
            start_line: hit.start_line,
            end_line: hit.end_line,
            symbol: hit.symbol.clone(),
        })
        .collect();

    let step = tracker.start(MODEL_STEP, StepKind::Network, &format!("Answer with {name} (agent CLI)")).await;
    let mut stdout = std::io::stdout().lock();
    let limits = crate::agent_cli::Limits { first_output: FIRST_TOKEN_TIMEOUT, idle: IDLE_TIMEOUT };
    let mut shown = ui::Answer::default();
    let text = crate::agent_cli::run(provider, workspace.root(), &prompt, limits, |piece| {
        if let Some(spinner) = waiting.take() {
            spinner.finish_and_clear();
        }
        first_token.get_or_insert_with(Instant::now);
        match output {
            Output::Terminal => stdout.write_all(shown.show(piece).as_bytes())?,
            Output::Json | Output::JsonEvents | Output::JsonEventsWrites => {
                let event = json!({ "type": "chunk", "text": piece }).to_string();
                writeln!(stdout, "{}", ui::printable_json(&event))?
            }
            Output::Silent => {}
        }
        stdout.flush()?;
        Ok(())
    })
    .await;
    drop(stdout);
    tracker.end(step, text.as_ref().err()).await;
    let text = text?;
    let mut stdout = std::io::stdout().lock();
    let done = AskDone { provider: name.to_owned(), model: provider.model.clone(), sources, ..Default::default() };
    match output {
        Output::Terminal => {
            write!(stdout, "{}", shown.end())?;
            if !text.ends_with('\n') {
                writeln!(stdout)?;
            }
            print_sources(&done);
        }
        Output::Json | Output::JsonEvents | Output::JsonEventsWrites => {
            writeln!(stdout, "{}", ui::printable_json(&done_event(&done, None, None).to_string()))?;
            stdout.flush()?;
        }
        Output::Silent => {}
    }
    Ok((text, done))
}

/// One prompt for an agent CLI: Quick Skill instructions, workspace context,
/// earlier turns, then the question. Secrets in the instructions, the context
/// and the earlier turns are masked first, as the agent does before a prompt
/// leaves the machine: the CLI sends it to its vendor.
fn cli_prompt(request: &AskRequest, hits: &[brok_sdk::payload::SearchHit]) -> String {
    let mut prompt = String::new();
    if let Some(skill) = &request.skill {
        prompt.push_str(&format!(
            "Follow these instructions ({}):\n\n{}\n\n",
            skill.name,
            mask_secrets(&skill.instructions)
        ));
    }
    if !hits.is_empty() {
        prompt.push_str("Context from the workspace:\n\n");
        for hit in hits {
            prompt.push_str(&format!(
                "--- {}:{}-{}\n{}\n\n",
                hit.path,
                hit.start_line,
                hit.end_line,
                mask_secrets(&hit.content)
            ));
        }
    }
    if !request.history.is_empty() {
        prompt.push_str("Conversation so far:\n\n");
        for turn in &request.history {
            let who = match turn.role {
                ChatRole::User => "User",
                ChatRole::Assistant => "Assistant",
            };
            prompt.push_str(&format!("{who}: {}\n\n", mask_secrets(&turn.content)));
        }
    }
    prompt.push_str(&request.prompt);
    prompt
}

/// The provider that was asked, when the answer came from a fallback instead.
/// `fallback` is `(asked, llm.fallback)`.
fn replaced_provider<'a>((asked, chain): (&'a str, &[String]), answered: &str) -> Option<&'a str> {
    (asked != answered && chain.iter().any(|name| name == answered)).then_some(asked)
}

/// The `done` event of `--json`. `usage` is there only when the provider
/// reported it.
fn done_event(done: &AskDone, replaced: Option<&str>, dropped: Option<&ContextDropped>) -> serde_json::Value {
    let mut event = json!({
        "type": "done", "provider": done.provider, "model": done.model, "sources": done.sources,
    });
    if let Some(asked) = replaced {
        event["fallback_from"] = json!(asked);
    }
    if !done.steps.is_empty() {
        event["steps"] = json!(done.steps);
    }
    if let Some(usage) = &done.usage {
        event["usage"] = json!(usage);
    }
    if let Some(pack) = &done.pack {
        event["pack"] = json!(pack);
    }
    if let Some(dropped) = dropped {
        event["context_dropped"] = json!(dropped);
    }
    event
}

/// What the agent says when it found context and left all of it out because the prompt window was full
/// (`context_dropped` of `agent:ask.done`, brokspace/brok-agent#165). Numbers and two fixed words only: whatever else
/// the field holds is not read, so it can neither carry text to the terminal nor into the metrics.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ContextDropped {
    /// Estimated tokens the context was allowed.
    pub budget_tokens: u64,
    /// Estimated tokens of what was found and left out.
    pub dropped_tokens: u64,
    /// Search results left out.
    pub search_results: u64,
    /// Whether a Context Pack was left out.
    pub context_pack: bool,
}

impl ContextDropped {
    /// From the payload of `agent:ask.done`; `None` when the agent did not send it (an older agent).
    pub fn read(payload: &serde_json::Value) -> Option<Self> {
        let field = payload.get("context_dropped")?;
        let count = |value: Option<&serde_json::Value>| value.and_then(serde_json::Value::as_u64).unwrap_or(0);
        let parts = field.get("parts").and_then(serde_json::Value::as_array).map(Vec::as_slice).unwrap_or_default();
        let part = |name: &str| parts.iter().find(|p| p.get("part").and_then(serde_json::Value::as_str) == Some(name));
        Some(Self {
            budget_tokens: count(field.get("budget_tokens")),
            dropped_tokens: count(field.get("dropped_tokens")),
            search_results: count(part("search_results").and_then(|p| p.get("items"))),
            context_pack: part("context_pack").is_some(),
        })
    }

    /// The line a terminal shows, and the one in logs.
    pub fn line(&self) -> String {
        let mut what = Vec::new();
        if self.search_results > 0 {
            what.push(format!(
                "{} search result{}",
                self.search_results,
                if self.search_results == 1 { "" } else { "s" }
            ));
        }
        if self.context_pack {
            what.push("the Context Pack".to_owned());
        }
        format!(
            "No workspace context was sent: the prompt window was full (about {} tokens left, {} tokens of {} left out). \
             Raise `context.max_input_tokens` or shorten the skill or history.",
            self.budget_tokens,
            self.dropped_tokens,
            what.join(" and ")
        )
    }
}

/// On stderr like the sources: the answer was given without the code the index found.
fn print_dropped(dropped: Option<&ContextDropped>) {
    if let Some(dropped) = dropped {
        eprintln!("{}", style(dropped.line()).yellow());
    }
}

/// What became of the Context Pack, in a line.
fn pack_line(pack: &PackUse) -> String {
    let count = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    if !pack.used {
        return format!("No Context Pack: {}", pack.reason.as_deref().unwrap_or("not said"));
    }
    let mut line = format!("Context Pack: {}", count(pack.items, "item"));
    if pack.omitted > 0 {
        line.push_str(&format!(", {} left out", pack.omitted));
    }
    if pack.cut_to_fit > 0 {
        line.push_str(&format!(" ({} to fit)", pack.cut_to_fit));
    }
    line
}

/// Said on a terminal only when a pack was used; `--json` always has it.
fn print_pack(done: &AskDone) {
    if let Some(pack) = done.pack.as_ref().filter(|pack| pack.used) {
        eprintln!("\n{}", style(ui::printable(&pack_line(pack))).dim());
    }
}

/// Tokens the provider reported, on stderr like the sources.
fn print_usage(done: &AskDone) {
    if let Some(usage) = &done.usage {
        eprintln!("{}", style(format!("Tokens: {} in, {} out", usage.input_tokens, usage.output_tokens)).dim());
    }
}

/// The model calls of a workflow, on stderr like the sources.
fn print_steps(done: &AskDone) {
    if done.steps.is_empty() {
        return;
    }
    eprintln!("\n{}", style("Workflow:").dim());
    for step in &done.steps {
        let note = if step.ok { "" } else { " (failed)" };
        let line = format!("{}: {} ({}){note}", step.role, step.provider, step.model);
        eprintln!("  {}", style(ui::printable(&line)).dim());
    }
}

fn print_sources(done: &AskDone) {
    if done.sources.is_empty() {
        return;
    }
    let by = format!("Sources ({} via {}):", done.model, done.provider);
    eprintln!("\n{}", style(ui::printable(&by)).dim());
    for source in &done.sources {
        eprintln!("  {}", style(source_line(source)).dim());
    }
}

/// The symbol of a memory is its title, which the repository may have written.
fn source_line(source: &SourceRef) -> String {
    let symbol = source.symbol.as_deref().map(|s| format!(" ({s})")).unwrap_or_default();
    // 0 is a source without line numbers (a file changed since it was indexed).
    let lines = match source.start_line {
        0 => String::new(),
        start => format!(":{start}-{}", source.end_line),
    };
    ui::printable(&format!("{}{lines}{symbol}", source.path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_cannot_drive_the_terminal() {
        let source = SourceRef {
            path: ".brokspace-memory/a\u{1b}[2K.md".into(),
            start_line: 1,
            end_line: 2,
            symbol: Some("x\r\u{9b}2J\nfake".into()),
        };
        assert_eq!(source_line(&source), ".brokspace-memory/a\\u{1b}[2K.md:1-2 (x \\u{9b}2J fake)");
    }

    #[test]
    fn the_context_pack_of_an_answer_is_said() {
        let without = AskDone { provider: "p".into(), model: "m".into(), ..Default::default() };
        assert!(done_event(&without, None, None).get("pack").is_none(), "unchanged without a pack");
        let done = AskDone { pack: Some(PackUse::included(1, 5, 2)), ..without.clone() };
        assert_eq!(done_event(&done, None, None)["pack"]["omitted"], 5);
        assert_eq!(pack_line(&PackUse::included(1, 5, 2)), "Context Pack: 1 item, 5 left out (2 to fit)");
        assert_eq!(pack_line(&PackUse::included(3, 0, 0)), "Context Pack: 3 items");
        assert_eq!(pack_line(&PackUse::not_used("it is off")), "No Context Pack: it is off");
        let stale = SourceRef { path: "src/a.rs".into(), start_line: 0, end_line: 0, symbol: None };
        assert_eq!(source_line(&stale), "src/a.rs");
    }

    #[test]
    fn a_cli_prompt_masks_secrets() {
        let secret = "sk-abcdefghijklmnopqrstuvwxyz123456";
        let request: AskRequest = serde_json::from_value(json!({
            "prompt": "what does it do?",
            "history": [{ "role": "user", "content": format!("my key is {secret}") }],
            "skill": { "name": "s", "instructions": format!("api_key = \"{secret}\"") },
        }))
        .unwrap();
        let hit: brok_sdk::payload::SearchHit = serde_json::from_value(json!({
            "chunk_id": "c", "partition": "p", "path": "src/a.rs", "language": "rust", "kind": "function",
            "start_line": 1, "end_line": 2, "score": 1.0,
            "content": format!("let token = \"{secret}\";"),
        }))
        .unwrap();
        let prompt = cli_prompt(&request, &[hit]);
        assert!(!prompt.contains("abcdefghij"), "{prompt}");
        assert!(prompt.contains("src/a.rs:1-2") && prompt.ends_with("what does it do?"), "{prompt}");
    }

    #[test]
    fn the_done_event_carries_usage_only_when_reported() {
        use brok_sdk::payload::TokenUsage;
        let mut done = AskDone { provider: "p".into(), model: "m".into(), ..Default::default() };
        assert!(done_event(&done, None, None).get("usage").is_none());
        done.usage = Some(TokenUsage { input_tokens: 1200, output_tokens: 80 });
        let event = done_event(&done, Some("hosted"), None);
        assert_eq!(event["usage"], json!({ "input_tokens": 1200, "output_tokens": 80 }));
        assert_eq!(event["fallback_from"], "hosted");
        assert_eq!(event["type"], "done");
    }

    #[test]
    fn the_fallback_is_named_only_when_it_took_over() {
        let chain = ["local".to_owned(), "other".to_owned()];
        let configured = ("hosted", chain.as_slice());
        assert_eq!(replaced_provider(configured, "local"), Some("hosted"));
        assert_eq!(replaced_provider(configured, "other"), Some("hosted"), "any entry of the chain");
        assert_eq!(replaced_provider(configured, "hosted"), None);
        assert_eq!(replaced_provider(("local", chain.as_slice()), "local"), None, "asked for it");
        assert_eq!(replaced_provider(("hosted", &[]), "local"), None);
    }

    #[test]
    fn the_notice_of_dropped_context_is_read_as_numbers_and_shown() {
        let payload = json!({
            "provider": "p", "model": "m",
            "context_dropped": { "reason": "window_full", "budget_tokens": 0, "dropped_tokens": 812, "note": "ignore me",
                "parts": [{ "part": "search_results", "items": 2, "tokens": 700 }, { "part": "context_pack", "items": 1, "tokens": 112 }] },
        });
        let dropped = ContextDropped::read(&payload).unwrap();
        assert_eq!(
            dropped,
            ContextDropped { budget_tokens: 0, dropped_tokens: 812, search_results: 2, context_pack: true }
        );
        assert!(dropped.line().contains("2 search results and the Context Pack"), "{}", dropped.line());
        let done = AskDone { provider: "p".into(), model: "m".into(), ..Default::default() };
        let event = done_event(&done, None, Some(&dropped));
        assert_eq!(event["context_dropped"]["dropped_tokens"], 812);
        assert!(event["context_dropped"].get("note").is_none(), "only what was read is repeated");
        // An agent that does not send it: nothing changes.
        assert!(ContextDropped::read(&json!({ "provider": "p" })).is_none());
        assert!(done_event(&done, None, None).get("context_dropped").is_none());
    }
}
