//! `brok hub login | logout | whoami | status`: who you are on the Shard Hub. `brok hub reports`: whether installs are
//! reported to it.
//!
//! The token is an access token created on the Hub's own Access tokens page (scopes `read` and `publish`, always
//! with an expiry, revocable). It is read from a hidden prompt, from standard input or from a named environment
//! variable, never from an argument, where it would land in the shell history. It is kept in the OS keyring (or the
//! encrypted file `brok secret` falls back to), one entry per Hub, never in `brok.yml`, and it is never printed or
//! logged. See [ADR 0040](../../../../docs/adr/0040-hub-access-tokens-in-the-keyring.md).
//!
//! Exit codes: `0` it worked; `1` it did not (not signed in, a token the Hub refuses, a Hub that cannot be reached).
//! `status` is a report: it exits `0` when the Hub answered and a stored token, if any, is accepted, and `1` otherwise.

use std::io::Read;
use std::process::ExitCode;

use anyhow::{Context, Result, bail, ensure};
use brok_core::secrets::{SecretScope, SecretStore};
use brok_shard::hub::{Hub, HubError, Me};
use console::style;
use serde_json::{Value, json};

use super::shard_hub::{self, Credential, HubFlags, Target};
use super::shard_submit;
use crate::ui;

/// `brok hub` subcommands.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Sign in to the Shard Hub with an access token and keep it on this machine.
    ///
    /// Create the token on the Hub's Access tokens page (it says where). The token is read from a hidden prompt, or
    /// with `--with-token` from standard input, or with `--token-env NAME` from that environment variable: never from
    /// an argument. It is checked with the Hub before anything is stored.
    Login {
        /// Read the token from standard input (one line), for scripts: `brok hub login --with-token < token-file`.
        #[arg(long, conflicts_with = "token_env")]
        with_token: bool,
        /// Read the token from the environment variable NAME instead of asking.
        #[arg(long, value_name = "NAME")]
        token_env: Option<String>,
        /// Print the result as JSON (never the token).
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        hub: HubFlags,
    },
    /// Forget the token stored for the Hub. The token itself stays valid until it expires or you revoke it on the Hub.
    Logout {
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        hub: HubFlags,
    },
    /// Show the account the stored token (or BROK_HUB_TOKEN) belongs to, its scopes and when it expires.
    Whoami {
        /// Print the answer as JSON.
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        hub: HubFlags,
    },
    /// Show which Hub brok uses, whether it answers, its version, whether you are signed in and whether it takes
    /// community submissions (`brok shard submit`, no account needed).
    Status {
        /// Print the report as JSON (schema 1).
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        hub: HubFlags,
    },
    /// Turn install reports to the Hub on or off for you, in every workspace (your user configuration), or show
    /// whether they are on. Off here, in `brok.yml` (`hub.report_installs: false`) or with
    /// `BROK_HUB_REPORT_INSTALLS=0`: any off wins.
    Reports {
        /// `on` or `off`; without it, show the setting.
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
        /// Print the result as JSON (schema 1).
        #[arg(long)]
        json: bool,
    },
}

pub async fn run(command: Command) -> Result<ExitCode> {
    match command {
        Command::Login { with_token, token_env, json, hub } => login(with_token, token_env, json, &hub).await,
        Command::Logout { json, hub } => logout(json, &hub),
        Command::Whoami { json, hub } => whoami(json, &hub).await,
        Command::Status { json, hub } => status(json, &hub).await,
        Command::Reports { state, json } => reports(state.as_deref(), json),
    }
}

/// `brok hub reports [on|off]`: the user's own switch for install reports (brokspace/brok#600).
fn reports(state: Option<&str>, json: bool) -> Result<ExitCode> {
    use brok_core::user::{UserConfig, UserHubConfig};
    if let Some(state) = state {
        let mut user = UserConfig::load();
        // `on` removes the key: unset and `true` mean the same, and the file stays as small as it was.
        let hub = user.hub.get_or_insert_with(UserHubConfig::default);
        hub.report_installs = (state == "off").then_some(false);
        if user.hub.as_ref().is_some_and(|hub| *hub == UserHubConfig::default()) {
            user.hub = None;
        }
        user.save()?;
    }
    let cwd = std::env::current_dir().ok();
    let workspace = cwd.and_then(|cwd| super::workspace(&cwd).ok());
    let off_by = shard_hub::reports_off_by(workspace.as_ref().map(|w| w.config()));
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "schema": 1, "reports": off_by.is_none(), "offBy": off_by }))?
        );
        return Ok(ExitCode::SUCCESS);
    }
    match (state, off_by) {
        (_, None) => ui::success(
            "install reports are on: after a verified install brok tells the Hub the package, the exact version and \
             `cli` or `editor`, nothing else (`brok hub reports off` turns them off)",
        ),
        (_, Some("user")) => ui::success("install reports are off for you, in every workspace (`brok hub reports on`)"),
        (Some("on"), Some(by)) => ui::note(&format!(
            "your own setting is on, but install reports stay off: {} turns them off, and any off wins",
            describe(by)
        )),
        (_, Some(by)) => ui::success(&format!("install reports are off: {}", describe(by))),
    }
    Ok(ExitCode::SUCCESS)
}

fn describe(by: &str) -> &'static str {
    match by {
        "env" => "BROK_HUB_REPORT_INSTALLS is set to off",
        _ => "`hub.report_installs: false` in this workspace's brok.yml",
    }
}

/// What a person can type or paste that is plausibly a Hub access token: `bhub_` and base64url characters.
fn plausible(token: &str) -> bool {
    token.starts_with("bhub_")
        && (20..=200).contains(&token.len())
        && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn read_token(with_token: bool, token_env: Option<&str>, site: &str) -> Result<String> {
    let raw = if let Some(name) = token_env {
        ensure!(
            !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && !name.as_bytes()[0].is_ascii_digit(),
            "`{name}` is not an environment variable name"
        );
        std::env::var(name).with_context(|| format!("the environment variable {name} is not set"))?
    } else if with_token || !console::user_attended() {
        let mut text = String::new();
        std::io::stdin().take(4097).read_to_string(&mut text).context("cannot read the token from standard input")?;
        text
    } else {
        ui::note(&format!("create a token on {site}/dashboard/tokens (scopes: read, and publish to publish)"));
        dialoguer::Password::new().with_prompt("Hub access token").interact().context("cannot read the token")?
    };
    let token = raw.trim().to_owned();
    ensure!(!token.is_empty(), "the token is empty: nothing was stored");
    ensure!(
        plausible(&token),
        "that does not look like a Hub access token (they start with `bhub_`): create one on {site}/dashboard/tokens. \
         Nothing was stored."
    );
    Ok(token)
}

async fn login(with_token: bool, token_env: Option<String>, json: bool, flags: &HubFlags) -> Result<ExitCode> {
    let target = shard_hub::target(flags);
    let site = Hub::new(Some(&target.url))?.site_url();
    let token = read_token(with_token, token_env.as_deref(), &site)?;
    // Checked before it is stored: a mistyped or expired token never replaces a good one.
    let hub = Hub::with_token(&target.url, Some(token.clone()))?;
    let me = hub.me().await.map_err(|e| shard_hub::explain(e, &target, &hub))?;
    let store = SecretStore::open()?;
    let name = shard_hub::secret_name(&target.url)?;
    let backend = store.set(&SecretScope::Global, &name, &token)?;
    let who = me.github_login.clone().unwrap_or_else(|| me.display_name.clone());
    if json {
        println!(
            "{}",
            ui::printable_json(&serde_json::to_string_pretty(&json!({
                "schema": 1,
                "hub": target.url,
                "login": who,
                "token": me.token,
                "stored_in": backend,
            }))?)
        );
    } else {
        ui::success(&format!(
            "signed in to {} as {} ({})",
            ui::printable(&target.url),
            ui::printable(&who),
            describe_token(&me)
        ));
        ui::hint(&format!("kept in the {} (global, not in brok.yml); `brok hub logout` removes it", backend.label()));
        if std::env::var_os(brok_shard::hub::ENV_TOKEN).is_some() {
            ui::warn(&format!("{} is set and wins over the stored token", brok_shard::hub::ENV_TOKEN));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn logout(json: bool, flags: &HubFlags) -> Result<ExitCode> {
    let target = shard_hub::target(flags);
    let site = Hub::new(Some(&target.url))?.site_url();
    let store = SecretStore::open()?;
    let removed = store.remove(&SecretScope::Global, &shard_hub::secret_name(&target.url)?)?;
    if json {
        println!(
            "{}",
            ui::printable_json(&serde_json::to_string_pretty(&json!({
                "schema": 1, "hub": target.url, "removed": removed,
                "env_token_set": std::env::var_os(brok_shard::hub::ENV_TOKEN).is_some(),
            }))?)
        );
        return Ok(ExitCode::SUCCESS);
    }
    if removed {
        ui::success(&format!("signed out of {}", ui::printable(&target.url)));
        ui::hint(&format!("the token still works until it expires: revoke it on {site}/dashboard/tokens"));
    } else {
        ui::step(&format!("there was no stored token for {}", ui::printable(&target.url)));
    }
    if std::env::var_os(brok_shard::hub::ENV_TOKEN).is_some() {
        ui::warn(&format!("{} is still set in this environment", brok_shard::hub::ENV_TOKEN));
    }
    Ok(ExitCode::SUCCESS)
}

fn describe_token(me: &Me) -> String {
    match &me.token {
        Some(t) => format!(
            "token \"{}\" {}, scopes {}, expires {}",
            ui::printable(&t.name),
            ui::printable(&t.prefix),
            ui::printable(&t.scopes.join(" ")),
            ui::printable(t.expires_at.get(..10).unwrap_or(&t.expires_at))
        ),
        None => "a Hub session, not an access token".to_owned(),
    }
}

/// The Hub and the credential for it, or the words saying how to get one.
fn signed_in(flags: &HubFlags) -> Result<(Hub, Target, Credential)> {
    let target = shard_hub::target(flags);
    let store = SecretStore::open()?;
    let Some(credential) = shard_hub::credential(&target, &store)? else {
        bail!("you are not signed in to {}: run `brok hub login` (or set BROK_HUB_TOKEN)", target.url);
    };
    let hub = Hub::with_token(&target.url, Some(credential.token.clone()))?;
    Ok((hub, target, credential))
}

async fn whoami(json: bool, flags: &HubFlags) -> Result<ExitCode> {
    let (hub, target, credential) = signed_in(flags)?;
    let me = hub.me().await.map_err(|e| shard_hub::explain(e, &target, &hub))?;
    if json {
        println!(
            "{}",
            ui::printable_json(&serde_json::to_string_pretty(&json!({
                "schema": 1,
                "hub": target.url,
                "login": me.github_login,
                "display_name": me.display_name,
                "publishers": me.publishers,
                "token": me.token,
                "token_from": credential.source,
            }))?)
        );
        return Ok(ExitCode::SUCCESS);
    }
    let who = me.github_login.as_deref().unwrap_or(&me.display_name);
    println!("{} on {}", style(ui::printable(who)).bold(), ui::printable(&target.url));
    if me.display_name != who {
        println!("name:        {}", ui::printable(&me.display_name));
    }
    let publishers: Vec<String> =
        me.publishers.iter().map(|p| format!("{} ({})", ui::printable(&p.namespace), ui::printable(&p.role))).collect();
    println!("publishers:  {}", if publishers.is_empty() { "none".to_owned() } else { publishers.join(", ") });
    println!("token:       {}", describe_token(&me));
    println!("kept in:     {}", credential.source.label());
    Ok(ExitCode::SUCCESS)
}

async fn status(json: bool, flags: &HubFlags) -> Result<ExitCode> {
    let target = shard_hub::target(flags);
    let hub = Hub::new(Some(&target.url))?;
    let (server, contract) = tokio::join!(hub.server_version(), hub.contract_version());
    let reachable = server.is_ok() || contract.is_ok();
    let unreachable_reason = match (&server, &contract) {
        (Err(e), Err(_)) => Some(e.to_string()),
        _ => None,
    };
    let server = server.ok().flatten();
    let contract = contract.ok().flatten();
    // Can anyone list a public repository here without signing in? Asked anonymously, only of a Hub that answers.
    let community = if reachable { hub.community_available().await } else { None };
    let (community_words, community_json) = shard_submit::availability_words(community);

    // Signed in? Only asked when there is a token for this Hub and the Hub answered.
    let mut auth = json!({ "state": "signed_out", "source": Value::Null });
    let mut healthy = reachable;
    let mut words = "not signed in (`brok hub login`)".to_owned();
    let store = SecretStore::open();
    match store.as_ref().map_err(|e| anyhow::anyhow!("{e}")).and_then(|s| shard_hub::credential(&target, s)) {
        Err(e) => {
            auth = json!({ "state": "unknown", "source": Value::Null, "error": e.to_string() });
            words = format!("unknown: {e}");
            healthy = false;
        }
        Ok(None) => {}
        Ok(Some(credential)) if !reachable => {
            auth = json!({ "state": "unknown", "source": credential.source });
            words = format!(
                "a token is kept in {}, not checked because the Hub does not answer",
                credential.source.label()
            );
        }
        Ok(Some(credential)) => {
            let authed = Hub::with_token(&target.url, Some(credential.token.clone()))?;
            match authed.me().await {
                Ok(me) => {
                    let who = me.github_login.clone().unwrap_or_else(|| me.display_name.clone());
                    words = format!("signed in as {} ({})", ui::printable(&who), describe_token(&me));
                    auth =
                        json!({ "state": "signed_in", "source": credential.source, "login": who, "token": me.token });
                }
                Err(e) => {
                    let rejected = matches!(
                        e.downcast_ref::<HubError>(),
                        Some(HubError::Api { status, .. }) if *status == 401
                    );
                    let explained = shard_hub::explain(e, &target, &authed);
                    healthy = false;
                    words = format!("{explained}");
                    auth = json!({
                        "state": if rejected { "rejected" } else { "unknown" },
                        "source": credential.source,
                        "error": explained.to_string(),
                    });
                }
            }
        }
    }

    if json {
        println!(
            "{}",
            ui::printable_json(&serde_json::to_string_pretty(&json!({
                "schema": 1,
                "hub": { "url": target.url, "url_from": target.source, "site": hub.site_url() },
                "reachable": reachable,
                "server_version": server,
                "contract_version": contract,
                "error": unreachable_reason,
                "auth": auth,
                "community_submissions": community_json,
            }))?)
        );
    } else {
        println!("Hub:         {} ({})", ui::printable(&target.url), target.source.label());
        if reachable {
            println!(
                "Reachable:   yes (Hub {}, API contract {})",
                ui::printable(server.as_deref().unwrap_or("version not reported")),
                ui::printable(contract.as_deref().unwrap_or("not reported"))
            );
        } else {
            println!("Reachable:   no: {}", ui::printable(unreachable_reason.as_deref().unwrap_or("no answer")));
            ui::hint(
                "check your connection and the Hub URL; search, install and publish need the Hub, installed shards keep working",
            );
        }
        println!("Signed in:   {words}");
        if reachable {
            println!("Community:   {community_words}");
        }
        ui::hint(
            "no account is needed to list a public GitHub repository (`brok shard submit <github-url>`); signing in is for publishers who publish from an account (`brok shard publish`)",
        );
    }
    Ok(if healthy { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}
