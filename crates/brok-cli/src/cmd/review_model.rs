//! `brok review --report --with-model`: asks a model for findings through
//! brok-agent (`agent:ask`), never a vendor SDK (ADR 0024, decision 4).
//!
//! What is sent and what is taken back is decided in
//! `brok_core::review::model`; this module only picks the provider, asks
//! and waits. The provider is `--provider`, else `llm.roles.reviewer`, else
//! `llm.default`. A provider that does not run on this machine receives the
//! diff only when it was named (`--provider` or the `reviewer` role): the
//! default alone never sends a diff off the machine. Every failure leaves
//! the deterministic report as it is, with the model analyzer `unavailable`
//! or `failed`.

use std::path::Path;
use std::time::{Duration, Instant};

use brok_core::Workspace;
use brok_core::review::{self, Diff, ModelAnswer, ModelLimits, ModelOutcome, ModelRequest, Report};
use brok_core::verify::visible;
use brok_sdk::payload::AskRequest;
use brok_shard::SYSTEM_AGENT;

use super::ask::{self, Output};
use crate::daemon::{self, AgentState};
use crate::ui;

/// Adds the model analyzer to `report`.
pub async fn run(cwd: &Path, provider: Option<&str>, diff_text: &str, diff: &Diff, report: &mut Report) {
    let limits = ModelLimits::default();
    let request = review::model_request(diff_text, diff, report, &limits);
    let started = Instant::now();
    let outcome = ask(cwd, provider, &request).await;
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    review::add_model_review(report, diff, &request, outcome, duration_ms, &limits);
}

async fn ask(cwd: &Path, provider: Option<&str>, request: &ModelRequest) -> ModelOutcome {
    if request.is_empty() {
        let why = if request.left_out.is_empty() {
            "nothing in the diff for a model to read".to_owned()
        } else {
            format!("no file a model may read: {}", left_out(request))
        };
        return ModelOutcome::Skipped(why);
    }
    let Ok(workspace) = Workspace::discover(cwd) else {
        return ModelOutcome::Unavailable(
            "this repository is not in a brok workspace: run `brok init` and `brok setup llm` to review with a model"
                .into(),
        );
    };
    let config = workspace.config();
    let llm = &config.llm;
    let (name, named) = match provider {
        Some(name) => (name.to_owned(), true),
        None => match llm.roles.get("reviewer") {
            Some(name) => (name.clone(), true),
            None => (llm.default.clone(), false),
        },
    };
    let Some(chosen) = llm.providers.get(&name) else {
        return ModelOutcome::Unavailable(format!(
            "the provider `{}` is not in llm.providers: run `brok setup llm`",
            visible(&name)
        ));
    };
    let local = chosen.runs_here();
    if !local && !named {
        return ModelOutcome::Unavailable(format!(
            "the default provider `{}` does not run on this machine, and a diff goes to such a provider only when \
             it is named: pass --provider {0}, or set llm.roles.reviewer",
            visible(&name)
        ));
    }
    if !daemon::is_running(&workspace).await {
        let state = AgentState::of(&workspace);
        if state != AgentState::NotConnected {
            return ModelOutcome::Unavailable(daemon::nobody_answers(state));
        }
    }

    let place = if local { "on this machine" } else { "a hosted provider" };
    let masked =
        if request.masked > 0 { format!(", {} secret-looking value(s) masked", request.masked) } else { String::new() };
    ui::note(&format!(
        "Sending to `{}` ({place}): the diff of {} file(s) and {} context item(s){masked}",
        visible(&name),
        request.sent.len(),
        request.context_items
    ));
    if !request.left_out.is_empty() {
        ui::note(&format!("Not sent: {}", left_out(request)));
    }

    let (client, _inbox) = match daemon::connect_or_start(&workspace).await {
        Ok(connection) => connection,
        Err(e) => return ModelOutcome::Unavailable(format!("{e:#}")),
    };
    // The agent's orchestration would answer with a workflow of several
    // providers by default: one provider, the chosen one, is asked here.
    let orchestration = config.shard_settings(SYSTEM_AGENT)["orchestration"]["enabled"].as_bool() == Some(true);
    let ask = AskRequest {
        prompt: request.prompt.clone(),
        provider: Some(name.clone()),
        // The bounded review context is in the prompt: no search of the agent's own.
        context_chunks: Some(0),
        skill: None,
        history: Vec::new(),
        workflow: orchestration.then(|| "single".to_owned()),
    };
    let timeout = Duration::from_secs(config.review.model.timeout_secs.max(1));
    let spinner = ui::interactive().then(|| ui::spinner("Waiting for the model's review"));
    let answer = tokio::time::timeout(timeout, ask::answer_done(&client, &ask, Output::Silent, &workspace)).await;
    if let Some(spinner) = spinner {
        spinner.finish_and_clear();
    }
    match answer {
        Err(_) => ModelOutcome::Failed(format!(
            "no whole answer from `{}` within {} s (review.model.timeout_secs)",
            visible(&name),
            timeout.as_secs()
        )),
        Ok(Err(e)) => ModelOutcome::Failed(format!("{e:#}")),
        Ok(Ok((text, done))) => {
            // A fallback may have answered instead: describe who did.
            let local = llm.providers.get(&done.provider).is_some_and(|p| p.runs_here());
            ModelOutcome::Answered(ModelAnswer { text, provider: done.provider, model: done.model, local })
        }
    }
}

fn left_out(request: &ModelRequest) -> String {
    request.left_out.iter().map(|l| format!("{} ({})", visible(&l.path), l.reason)).collect::<Vec<_>>().join(", ")
}
