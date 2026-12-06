//! `brok llm`: the model catalog and connection check of the configured
//! providers, for people and for the editor extension (`--json`).
//!
//! A provider that only the repository's `brok.yml` names is not contacted
//! until `brok trust` approves it: its server could otherwise receive the API
//! key of `api_key_env`. Keys are read from the environment at the moment of
//! the request, sent only to the provider's own server and never printed.
//! Agent CLIs are not started: brok finds their executable and suggests the
//! model names it knows; their login stays theirs.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use brok_core::Workspace;
use brok_core::config::LlmProvider;
use serde::{Deserialize, Serialize};

use crate::{agent_cli, local_llm, ui};

/// `brok llm` subcommands.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// List the models of each configured provider (or of one).
    Models {
        /// Only this provider of `llm.providers`.
        #[arg(long)]
        provider: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check that each configured provider answers.
    Check {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
}

/// How a provider is reached, as the JSON output names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// An OpenAI-compatible server.
    Api,
    /// An agent CLI.
    Cli,
}

/// Where a model list came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// The provider listed its models.
    Reported,
    /// The provider could not list them: brok's suggestions.
    Suggested,
}

/// One provider in `brok llm models --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Catalog {
    /// Name in `llm.providers`.
    pub id: String,
    /// How it is reached.
    pub kind: Kind,
    /// Whether it is `llm.default`.
    pub default: bool,
    /// The model configured for it.
    pub model: String,
    /// Where `models` came from.
    pub source: Source,
    /// Model names. Any other name may be typed in too.
    pub models: Vec<String>,
    /// Why the provider could not list its models, when it could not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One provider in `brok llm check --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    /// Name in `llm.providers`.
    pub id: String,
    /// How it is reached.
    pub kind: Kind,
    /// Whether it can be used.
    pub ok: bool,
    /// Time the server took to answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    /// What is wrong and what to do.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub async fn run(cwd: &Path, command: Command) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    match command {
        Command::Models { provider, json } => {
            let catalogs = models(&workspace, provider.as_deref()).await?;
            if json {
                println!("{}", serde_json::to_string(&catalogs)?);
                return Ok(());
            }
            for c in &catalogs {
                let marker = if c.default { " (default)" } else { "" };
                ui::step(&format!("{}{marker}: {}", c.id, c.model));
                if let Some(error) = &c.error {
                    ui::warn(error);
                }
                let note = if c.source == Source::Suggested { "suggested" } else { "available" };
                println!("  {note}: {}", if c.models.is_empty() { "-".to_owned() } else { c.models.join(", ") });
            }
            Ok(())
        }
        Command::Check { json } => {
            let checks = check(&workspace).await;
            if json {
                println!("{}", serde_json::to_string(&checks)?);
                return Ok(());
            }
            for c in &checks {
                let latency = c.latency_ms.map(|ms| format!(" ({ms} ms)")).unwrap_or_default();
                match &c.error {
                    None => ui::success(&format!("{}{latency}", c.id)),
                    Some(error) => ui::warn(&format!("{}: {error}", c.id)),
                }
            }
            Ok(())
        }
    }
}

fn kind_of(provider: &LlmProvider) -> Kind {
    if provider.is_cli() { Kind::Cli } else { Kind::Api }
}

/// Why brok will not contact `provider` yet, if it will not.
fn blocked(provider: &LlmProvider, pending: &[String]) -> Option<String> {
    pending
        .contains(&provider.endpoint())
        .then(|| "named by this repository's brok.yml and not approved yet: run `brok trust`".to_owned())
}

fn pending(workspace: &Workspace) -> Vec<String> {
    let approved = crate::cmd::trust::approved_llm(workspace);
    workspace
        .config()
        .llm
        .providers
        .iter()
        .filter(|(name, _)| !approved.providers.contains_key(*name))
        .map(|(_, p)| p.endpoint())
        .collect()
}

/// The model catalog of every provider, or of `only`.
pub async fn models(workspace: &Workspace, only: Option<&str>) -> Result<Vec<Catalog>> {
    let llm = &workspace.config().llm;
    if let Some(name) = only
        && !llm.providers.contains_key(name)
    {
        bail!("no provider `{name}` in llm.providers (brok llm models lists them)");
    }
    let pending = pending(workspace);
    let mut out = Vec::new();
    for (id, provider) in &llm.providers {
        if only.is_some_and(|name| name != id) {
            continue;
        }
        let (reported, error) = match blocked(provider, &pending) {
            Some(error) => (None, Some(error)),
            None if provider.is_cli() => (None, None),
            None => match list(provider).await {
                Ok(models) => (Some(models), None),
                Err(error) => (None, Some(error)),
            },
        };
        let (source, models) = match reported {
            Some(models) => (Source::Reported, models),
            None => (Source::Suggested, suggestions(id, provider)),
        };
        out.push(Catalog {
            id: id.clone(),
            kind: kind_of(provider),
            default: *id == llm.default,
            model: provider.model.clone(),
            source,
            models,
            error,
        });
    }
    Ok(out)
}

/// Model names to offer when the provider cannot list them: the configured
/// one, then the agent CLI's or the hosted provider's known names.
pub fn suggestions(id: &str, provider: &LlmProvider) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut add = |name: &str| {
        if !name.is_empty() && !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    };
    add(&provider.model);
    if provider.is_cli() {
        if let Some(spec) = provider.command.as_deref().and_then(agent_cli::spec) {
            spec.models.iter().for_each(|m| add(m));
        }
    } else {
        let base = provider.base_url.trim_end_matches('/');
        for hosted in local_llm::HOSTED.iter().filter(|h| h.provider == id || h.base_url == base) {
            add(hosted.model);
        }
    }
    names
}

#[derive(Deserialize)]
struct ModelList {
    data: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    id: String,
}

/// `GET {base_url}/models`, with the key of `api_key_env` when there is one.
/// Errors name the cause, never the key.
async fn list(provider: &LlmProvider) -> std::result::Result<Vec<String>, String> {
    let key = match provider.api_key_env.as_deref() {
        Some(var) => match std::env::var(var) {
            Ok(key) if !key.is_empty() => Some(key),
            _ => return Err(format!("set the environment variable {var} (the API key)")),
        },
        None => None,
    };
    let client = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().map_err(|e| e.to_string())?;
    let mut request = client.get(format!("{}/models", provider.base_url.trim_end_matches('/')));
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.map_err(|e| unreachable_message(&provider.base_url, &e))?;
    let status = response.status();
    if !status.is_success() {
        return Err(match status.as_u16() {
            401 | 403 => format!("{} refused the API key (HTTP {})", host(&provider.base_url), status.as_u16()),
            code => format!("{} answered HTTP {code} to the model list", host(&provider.base_url)),
        });
    }
    let list: ModelList = response
        .json()
        .await
        .map_err(|_| format!("{} sent a model list brok cannot read", host(&provider.base_url)))?;
    let mut models: Vec<String> = list.data.into_iter().map(|m| m.id).collect();
    models.sort();
    models.dedup();
    Ok(models)
}

fn host(base_url: &str) -> String {
    reqwest::Url::parse(base_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| u.port().map(|p| format!("{h}:{p}")).unwrap_or_else(|| h.to_owned())))
        .unwrap_or_else(|| base_url.to_owned())
}

fn unreachable_message(base_url: &str, error: &reqwest::Error) -> String {
    let why = if error.is_timeout() { "did not answer in time" } else { "does not answer" };
    if local_llm::is_this_machine(base_url) {
        format!("{} {why}: is the local server running?", host(base_url))
    } else {
        format!("{} {why}", host(base_url))
    }
}

/// One result per configured provider.
pub async fn check(workspace: &Workspace) -> Vec<Check> {
    let pending = pending(workspace);
    let mut out = Vec::new();
    for (id, provider) in &workspace.config().llm.providers {
        let kind = kind_of(provider);
        let result = if let Some(error) = blocked(provider, &pending) {
            Check { id: id.clone(), kind, ok: false, latency_ms: None, error: Some(error) }
        } else if provider.is_cli() {
            let error = agent_cli::executable(provider)
                .and_then(|program| agent_cli::outside_workspace(&program, workspace.root()))
                .err()
                .map(|e| e.to_string());
            Check { id: id.clone(), kind, ok: error.is_none(), latency_ms: None, error }
        } else {
            let started = Instant::now();
            match list(provider).await {
                Ok(models) => {
                    let latency_ms = Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
                    let missing = !models.is_empty()
                        && !provider.model.is_empty()
                        && !local_llm::has_model(&models, &provider.model);
                    let error = missing.then(|| format!("the server has no model `{}`", provider.model));
                    Check { id: id.clone(), kind, ok: error.is_none(), latency_ms, error }
                }
                Err(error) => Check { id: id.clone(), kind, ok: false, latency_ms: None, error: Some(error) },
            }
        };
        out.push(result);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use brok_core::config::ProviderKind;

    #[test]
    fn suggestions_start_with_the_configured_model() {
        let hosted = local_llm::hosted_entry(local_llm::HOSTED.iter().find(|h| h.provider == "openai").unwrap());
        let provider = LlmProvider { model: "my-model".into(), ..hosted };
        assert_eq!(suggestions("openai", &provider), ["my-model", "gpt-4.1-mini"]);
    }

    #[test]
    fn a_cli_suggests_its_known_models() {
        let provider =
            LlmProvider { kind: ProviderKind::Cli, command: Some("claude".into()), ..LlmProvider::openai("", "") };
        assert_eq!(suggestions("claude", &provider), ["sonnet", "opus", "haiku"]);
    }

    #[test]
    fn json_fields_match_the_documented_shape() {
        let check = Check { id: "ollama".into(), kind: Kind::Api, ok: true, latency_ms: Some(3), error: None };
        assert_eq!(serde_json::to_string(&check).unwrap(), r#"{"id":"ollama","kind":"api","ok":true,"latency_ms":3}"#);
    }

    #[test]
    fn host_never_shows_a_path_or_query() {
        assert_eq!(host("https://api.example.com/v1?key=x"), "api.example.com");
        assert_eq!(host("http://localhost:11434/v1"), "localhost:11434");
    }
}
