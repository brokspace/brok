//! `brok setup llm`: zero-config local LLM.
//!
//! Detects the machine's memory, recommends a model size (see
//! `docs/local-llm.md`), finds a running Ollama or LM Studio server, offers
//! to download the recommended model, and records the choice in `brok.yml`.
//! Hosted providers whose key variable is set (`OPENAI_API_KEY`,
//! `ANTHROPIC_API_KEY`, ...) are offered too, by the variable's name only: no
//! key is read into the configuration, printed or logged, and no other tool's
//! credential files are read.

use std::path::Path;

use anyhow::{Context, Result};
use brok_core::Workspace;
use brok_core::config::{BrokConfig, LlmConfig, LlmProvider};
use brok_core::isolation::Isolation;
use dialoguer::{Confirm, Select};

use crate::local_llm::{self, Hosted, Server, Tier};
use crate::ui;

/// Arguments of `brok setup llm`.
#[derive(Debug, Default, clap::Args)]
pub struct Args {
    /// Accept the recommendations without asking.
    #[arg(short, long)]
    pub yes: bool,
    /// With `--yes`: also download the recommended model (`ollama pull`).
    #[arg(long)]
    pub pull: bool,
    /// Use this provider from `llm.providers` (e.g. `ollama`, `lmstudio`, `anthropic`).
    #[arg(long)]
    pub provider: Option<String>,
    /// Use this model name.
    #[arg(long)]
    pub model: Option<String>,
    /// List the agent CLIs (Claude Code, Codex, Gemini CLI, Qwen Code) found on
    /// PATH, or at `--path`, and change nothing.
    #[arg(long)]
    pub detect: bool,
    /// Use an agent CLI as the default model: `claude`, `codex`, `gemini` or
    /// `qwen`. The CLI handles its own login.
    #[arg(long, value_name = "COMMAND", value_parser = brok_core::config::AGENT_CLIS)]
    pub cli: Option<String>,
    /// With `--detect` or `--cli`: the CLI's executable (or its folder) when it
    /// is not on PATH.
    #[arg(long, value_name = "PATH")]
    pub path: Option<std::path::PathBuf>,
    /// With `--detect`: print JSON.
    #[arg(long)]
    pub json: bool,
}

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    if args.detect {
        return detect_clis(args.path.as_deref(), args.json).await;
    }
    let mut workspace = crate::cmd::workspace(cwd)?;
    configure(&mut workspace, &args).await
}

/// The reusable flow, also driven by `brok init`.
pub async fn configure(workspace: &mut Workspace, args: &Args) -> Result<()> {
    let interactive = ui::interactive() && !args.yes;

    if let Some(command) = &args.cli {
        return save_cli(workspace, command, args.path.as_deref(), args.model.as_deref());
    }

    if let Some(provider) = &args.provider {
        let model = args.model.clone();
        save(workspace, provider, None, model.as_deref())?;
        ui::success(&format!("Default LLM: {provider}{}", model.map(|m| format!(" ({m})")).unwrap_or_default()));
        return Ok(());
    }

    let hosted = local_llm::detect_hosted(local_llm::env_set);
    offer_hosted(workspace, &hosted, interactive)?;

    let hardware = local_llm::detect_hardware();
    let tier = local_llm::recommend(hardware);
    ui::step(&format!(
        "This machine ({}) runs {} models comfortably; recommended: {}",
        tier.reason, tier.size, tier.ollama_model
    ));

    let servers = local_llm::probe().await;
    if servers.is_empty() {
        return no_server(workspace, &tier, &hosted, interactive);
    }
    let preferred = local_llm::default_server(&servers).unwrap_or(0);
    let server = if servers.len() > 1 && interactive {
        let labels: Vec<String> =
            servers.iter().map(|s| format!("{} ({} models at {})", s.label, s.models.len(), s.base_url)).collect();
        &servers[Select::new().with_prompt("Which local server?").items(&labels).default(preferred).interact()?]
    } else {
        &servers[preferred]
    };
    ui::success(&format!("Found {} at {} with {} model(s)", server.label, server.base_url, server.models.len()));

    let model = match server.provider {
        "ollama" => choose_ollama_model(server, &tier, interactive, args.pull).await?,
        _ => choose_listed_model(server, interactive)?,
    };
    match &model {
        Some(model) => {
            save(workspace, server.provider, Some(server.base_url), Some(model))?;
            ui::success(&format!("brok ask will use {} via {}", model, server.label));
            if server.provider == "ollama" {
                ui::hint(&format!("Aider can share it: aider --model ollama/{model}"));
            }
        }
        None => {
            save(workspace, server.provider, Some(server.base_url), Some(tier.ollama_model))?;
            ui::warn(&format!("no model available yet; run `ollama pull {}`", tier.ollama_model));
        }
    }
    Ok(())
}

/// `brok setup llm --detect`: the agent CLIs on this machine.
async fn detect_clis(path: Option<&Path>, json: bool) -> Result<()> {
    let found = crate::agent_cli::detect(path).await;
    if json {
        println!("{}", serde_json::to_string(&found)?);
        return Ok(());
    }
    if found.is_empty() {
        ui::warn("no agent CLI found on PATH (Claude Code, Codex, Gemini CLI, Qwen Code)");
        ui::hint("installed elsewhere? brok setup llm --detect --path <its executable>");
        return Ok(());
    }
    for cli in &found {
        let version = cli.version.as_deref().map(|v| format!(" {v}")).unwrap_or_default();
        ui::success(&format!("{}{version} at {}", cli.name, cli.path.display()));
        match cli.login {
            crate::agent_cli::Login::Ok => {}
            crate::agent_cli::Login::Needed => ui::warn(&format!("not logged in: run `{}`", cli.login_command)),
            crate::agent_cli::Login::Unknown => {
                ui::hint(&format!("to log in (once), run `{}` in a terminal", cli.login_command))
            }
        }
        ui::hint(&format!("brok setup llm --cli {}", cli.id));
    }
    Ok(())
}

/// Makes the agent CLI `command` the default provider (named after it).
fn save_cli(workspace: &mut Workspace, command: &str, path: Option<&Path>, model: Option<&str>) -> Result<()> {
    let spec = crate::agent_cli::spec(command).context("not a known agent CLI")?;
    let provider = LlmProvider {
        kind: brok_core::config::ProviderKind::Cli,
        command: Some(command.to_owned()),
        path: path
            .map(|p| std::path::absolute(p).with_context(|| format!("cannot resolve {}", p.display())))
            .transpose()?
            .map(|p| p.to_string_lossy().into_owned()),
        ..LlmProvider::openai("", model.unwrap_or_default())
    };
    let program = crate::agent_cli::executable(&provider)?;
    crate::agent_cli::outside_workspace(&program, workspace.root())?;
    let endpoint = provider.endpoint();
    let mut config = workspace.config().clone();
    config.llm.providers.insert(command.to_owned(), provider);
    config.llm.default = command.to_owned();
    // Nothing is approved for a configuration that cannot be saved.
    config.validate()?;
    // The user chose it here: that is the approval a repository's brok.yml
    // would otherwise need (`brok trust`).
    let trust = brok_core::trust::Trust::user().context("no configuration directory to record the approval in")?;
    trust.allow_server(workspace.root(), &endpoint)?;
    workspace.save_config(config)?;
    ui::success(&format!("brok ask will use {} ({})", spec.name, program.display()));
    ui::hint(&format!("not logged in yet? run `{}` in a terminal: brok never sees your login", spec.login));
    Ok(())
}

async fn choose_ollama_model(server: &Server, tier: &Tier, interactive: bool, pull: bool) -> Result<Option<String>> {
    let recommended = tier.ollama_model;
    if local_llm::has_model(&server.models, recommended) {
        return Ok(Some(recommended.to_owned()));
    }
    let installed = local_llm::pick_installed(&server.models, recommended);
    let download = if interactive {
        let prompt = match &installed {
            Some(model) => format!("Download the recommended {recommended} ({})? (No keeps {model})", size_of(tier)),
            None => format!("Download the recommended {recommended} now ({})?", size_of(tier)),
        };
        Confirm::new().with_prompt(prompt).default(installed.is_none()).interact()?
    } else {
        pull
    };
    if download {
        ui::step(&format!("Running `ollama pull {recommended}`"));
        let status = tokio::process::Command::new("ollama")
            .args(["pull", recommended])
            .status()
            .await
            .context("cannot run `ollama` (is it on PATH?)")?;
        if status.success() {
            return Ok(Some(recommended.to_owned()));
        }
        ui::warn("ollama pull failed; keeping what is installed");
    }
    Ok(installed)
}

fn choose_listed_model(server: &Server, interactive: bool) -> Result<Option<String>> {
    if server.models.is_empty() {
        ui::warn(&format!("{} has no model loaded: download one in the app and load it", server.label));
        return Ok(None);
    }
    if interactive && server.models.len() > 1 {
        let default = server.models.iter().position(|m| m.contains("coder")).unwrap_or(0);
        let index = Select::new().with_prompt("Which model?").items(&server.models).default(default).interact()?;
        return Ok(Some(server.models[index].clone()));
    }
    Ok(local_llm::pick_installed(&server.models, ""))
}

/// No server answered: configure the recommendation and explain the
/// one-time install.
fn no_server(workspace: &mut Workspace, tier: &Tier, hosted: &[Hosted], interactive: bool) -> Result<()> {
    // Local stays the default: a hosted model is used only when chosen.
    if interactive && !hosted.is_empty() {
        let mut labels = vec![format!("Ollama on this machine (install it later; {})", tier.ollama_model)];
        labels.extend(
            hosted.iter().map(|h| format!("{} ({} is set; questions leave this machine)", h.label, h.variable)),
        );
        let index =
            Select::new().with_prompt("No local server found. Which model?").items(&labels).default(0).interact()?;
        if let Some(choice) = index.checked_sub(1).and_then(|i| hosted.get(i)) {
            // An entry the user already has keeps its base URL and model.
            let (url, model) = if workspace.config().llm.providers.contains_key(choice.provider) {
                (None, None)
            } else {
                (Some(choice.base_url), Some(choice.model))
            };
            save(workspace, choice.provider, url, model)?;
            ui::success(&format!(
                "brok ask will use {} via {} (key from {})",
                workspace.config().llm.providers.get(choice.provider).map_or(choice.model, |p| p.model.as_str()),
                choice.label,
                choice.variable
            ));
            return Ok(());
        }
    }
    save(workspace, "ollama", Some("http://localhost:11434/v1"), Some(tier.ollama_model))?;
    if crate::integrations::on_path("ollama") {
        ui::warn("Ollama is installed but not running. Start the Ollama app (or `ollama serve`), then:");
        ui::hint(&format!("ollama pull {}", tier.ollama_model));
    } else {
        ui::warn("No local LLM server found. Install one (one time):");
        for line in local_llm::install_instructions() {
            ui::hint(&line);
        }
        ui::hint(&format!("then: ollama pull {}   (LM Studio: search \"{}\")", tier.ollama_model, tier.lmstudio_hint));
    }
    ui::hint("Run `brok setup llm` again once it is running; search and indexing work without an LLM.");
    Ok(())
}

/// Offers a `brok.yml` entry for each detected hosted provider that has
/// none, with `api_key_env` naming the variable. `brok.yml` is usually
/// committed, so an entry is added only when the user agrees in a terminal;
/// otherwise (`--yes`, no terminal) only hints are printed. The default
/// provider does not change.
fn offer_hosted(workspace: &mut Workspace, hosted: &[Hosted], interactive: bool) -> Result<()> {
    let mut chosen = Vec::new();
    for h in hosted {
        if workspace.config().llm.providers.contains_key(h.provider) {
            ui::hint(&format!("{} is set: `brok ask -p {} \"...\"` uses {}", h.variable, h.provider, h.label));
        } else if interactive
            && Confirm::new()
                .with_prompt(format!(
                    "{} is set. Add {} to brok.yml (shared with the repository; the key itself is never stored)?",
                    h.variable, h.label
                ))
                .default(false)
                .interact()?
        {
            chosen.push(h);
        } else {
            ui::hint(&format!(
                "{} is set: `brok setup llm --provider {}` adds {} to brok.yml",
                h.variable, h.provider, h.label
            ));
        }
    }
    if chosen.is_empty() {
        return Ok(());
    }
    let config = with_hosted(workspace.config().clone(), &chosen);
    workspace.save_config(config)?;
    for h in chosen {
        ui::success(&format!("Added {}: `brok ask -p {} \"...\"` uses it", h.label, h.provider));
    }
    Ok(())
}

/// `config` with an entry for each of `hosted` that has none.
fn with_hosted(mut config: BrokConfig, hosted: &[&Hosted]) -> BrokConfig {
    for h in hosted {
        config.llm.providers.entry(h.provider.to_owned()).or_insert_with(|| local_llm::hosted_entry(h));
    }
    config
}

fn size_of(tier: &Tier) -> &'static str {
    match tier.ollama_model {
        "qwen2.5-coder:14b" => "about 9 GB",
        "qwen2.5-coder:7b" => "about 4.7 GB",
        "qwen2.5-coder:3b" => "about 1.9 GB",
        _ => "about 1 GB",
    }
}

/// Makes `provider` the default, creating or updating its entry.
fn save(workspace: &mut Workspace, provider: &str, base_url: Option<&str>, model: Option<&str>) -> Result<()> {
    let config = with_default(workspace.config().clone(), provider, base_url, model);
    let llm = config.llm.clone();
    workspace.save_config(config)?;
    remember(workspace, provider, llm);
    Ok(())
}

/// `config` with `provider` as the default, its entry created or updated.
fn with_default(mut config: BrokConfig, provider: &str, base_url: Option<&str>, model: Option<&str>) -> BrokConfig {
    let known = local_llm::KNOWN.iter().find(|(name, _, _)| *name == provider).map(|(_, _, url)| *url);
    let hosted = local_llm::HOSTED.iter().find(|h| h.provider == provider);
    let entry = config.llm.providers.entry(provider.to_owned()).or_insert_with(|| match hosted {
        Some(h) => local_llm::hosted_entry(h),
        None => LlmProvider::openai(
            base_url.or(known).unwrap_or("http://localhost:11434/v1"),
            model.unwrap_or("qwen2.5-coder:7b"),
        ),
    });
    if let Some(url) = base_url {
        entry.base_url = url.to_owned();
    }
    if let Some(model) = model {
        entry.model = model.to_owned();
    }
    config.llm.default = provider.to_owned();
    config
}

/// Remembers the choice as the user's default when it may be.
fn remember(workspace: &Workspace, provider: &str, mut llm: LlmConfig) {
    // An isolated workspace's model is its own: it must not become the default
    // of the next one.
    if Isolation::read(workspace.paths(), workspace.config()).on() {
        ui::hint("this workspace is isolated: the choice stays here and is not your default for new workspaces");
        return;
    }

    // A server found on this machine needs no approval; one that only the
    // repository names must not become the user's own by choosing a model.
    let approved = crate::cmd::trust::approved_llm(workspace);
    if !approved.providers.contains_key(provider) {
        crate::cmd::trust::warn_pending(workspace);
        return;
    }
    llm.providers = approved.providers;

    // Remember the choice for every future `brok init`.
    let mut user = brok_core::user::UserConfig::load();
    user.llm = Some(llm);
    match user.save() {
        Ok(path) => tracing::debug!(path = %path.display(), "saved user LLM defaults"),
        Err(e) => tracing::warn!(error = %e, "cannot save user LLM defaults"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosted(provider: &str) -> &'static Hosted {
        local_llm::HOSTED.iter().find(|h| h.provider == provider).unwrap()
    }

    #[test]
    fn a_hosted_provider_is_written_by_variable_name_never_by_key() {
        let config = with_hosted(BrokConfig::default(), &[hosted("openai")]);
        let config = with_default(config, "groq", None, None);
        let yaml = serde_yaml_ng::to_string(&config).unwrap();
        for (name, variable) in [("openai", "OPENAI_API_KEY"), ("groq", "GROQ_API_KEY")] {
            assert_eq!(config.llm.providers[name].api_key_env.as_deref(), Some(variable), "{name}");
        }
        assert_eq!(config.llm.default, "groq");
        assert!(!yaml.contains("sk-"), "{yaml}");
        assert!(!yaml.contains("api_key:"), "{yaml}");
    }

    #[test]
    fn an_existing_entry_keeps_what_the_user_set() {
        let mut config = BrokConfig::default();
        let mut entry = local_llm::hosted_entry(hosted("openai"));
        entry.base_url = "https://proxy.example/v1".to_owned();
        entry.model = "my-model".to_owned();
        config.llm.providers.insert("openai".to_owned(), entry);
        let config = with_default(with_hosted(config, &[hosted("openai")]), "openai", None, None);
        assert_eq!(config.llm.providers["openai"].base_url, "https://proxy.example/v1");
        assert_eq!(config.llm.providers["openai"].model, "my-model");
    }
}
