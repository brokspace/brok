//! `brok secret`: named values such as API keys, kept on this machine.
//!
//! Values are read from a hidden prompt or stdin, never from an argument (it
//! would land in the shell history), and are never printed. Configuration
//! names a secret with `api_key_secret`; see [`brok_core::secrets`] for where
//! values are kept.

use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};
use brok_core::Workspace;
use brok_core::secrets::{SecretScope, SecretStore};
use serde_json::json;

use crate::ui;

/// `brok secret` subcommands.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Store a secret for this workspace (or, with `--global`, for all of them). The value is read
    /// from a hidden prompt, or from stdin when it is not a terminal.
    Set {
        /// Its name, as `api_key_secret` in brok.yml refers to it.
        name: String,
        /// Store it for every workspace instead.
        #[arg(long)]
        global: bool,
    },
    /// The stored secrets: names, scopes and where they are kept, never values.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Delete a secret of this workspace (or, with `--global`, the global one).
    Rm {
        /// Its name.
        name: String,
        /// Delete the global secret instead.
        #[arg(long)]
        global: bool,
    },
    /// Let a program (a shard, or brok-agent) of this workspace receive a secret. This is consent,
    /// not protection: a shard that can read files could still reach the store.
    Grant {
        /// The secret's name.
        name: String,
        /// The shard that receives it, for example `brok-agent`.
        #[arg(long = "to", value_name = "SHARD")]
        program: String,
    },
    /// Take back a grant: one secret, or with `--all` every secret of that program.
    Revoke {
        /// The secret's name (omit with `--all`).
        #[arg(required_unless_present = "all")]
        name: Option<String>,
        /// The shard that loses it.
        #[arg(long = "from", value_name = "SHARD")]
        program: String,
        /// Every secret the program may receive.
        #[arg(long, conflicts_with = "name")]
        all: bool,
    },
    /// Which program of this workspace may receive which secret (names only).
    Grants {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Runs a `brok secret` subcommand.
pub fn run(cwd: &Path, command: Command) -> Result<()> {
    let store = SecretStore::open()?;
    match command {
        Command::Set { name, global } => {
            let scope = scope(cwd, global)?;
            if !brok_core::secrets::valid_name(&name) {
                bail!("`{name}` is not a valid secret name: use 1 to 128 letters, digits, `_`, `-` or `.`");
            }
            let value = read_value(&name)?;
            let backend = store.set(&scope, &name, &value)?;
            ui::success(&format!("stored `{name}` ({scope}) in the {}", backend.label()));
            ui::hint(&format!("refer to it in brok.yml with `api_key_secret: {name}`"));
            ui::hint(&format!("let brok-agent use it: `brok secret grant {name} --to brok-agent`"));
        }
        Command::List { json } => {
            let entries = store.list();
            if json {
                let rows: Vec<_> = entries
                    .iter()
                    .map(|e| {
                        let (scope, root) = match &e.scope {
                            SecretScope::Global => ("global", None),
                            SecretScope::Workspace(root) => ("workspace", Some(root.to_string_lossy())),
                        };
                        json!({ "name": e.name, "scope": scope, "workspace": root, "store": e.backend })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if entries.is_empty() {
                ui::step("no secrets stored");
                ui::hint("store one with `brok secret set <name>`");
            } else {
                let width = entries.iter().map(|e| e.name.len()).max().unwrap_or(0);
                for e in &entries {
                    println!("{:width$}  {}  ({})", e.name, e.scope, e.backend.label());
                }
            }
        }
        Command::Rm { name, global } => {
            let scope = scope(cwd, global)?;
            if store.remove(&scope, &name)? {
                ui::success(&format!("deleted `{name}` ({scope})"));
            } else {
                let other = if global { "" } else { " (a global one needs --global)" };
                bail!("there is no secret `{name}` ({scope}){other}; see `brok secret list`");
            }
        }
        Command::Grant { name, program } => {
            let workspace = in_workspace(cwd)?;
            if !brok_core::secrets::valid_name(&name) {
                bail!("`{name}` is not a valid secret name: use 1 to 128 letters, digits, `_`, `-` or `.`");
            }
            if !brok_sdk::manifest::is_valid_name(&program) {
                bail!("`{program}` is not a shard name; see `brok shard list`");
            }
            let trust = user_trust()?;
            let variable = brok_shard::manifest::secret_variable(&name);
            if let Some(other) = trust.secret_grants(workspace.root()).into_iter().find(|g| {
                g.program == program && g.secret != name && brok_shard::manifest::secret_variable(&g.secret) == variable
            }) {
                bail!(
                    "{program} already may receive `{}`, which reaches it as {variable} too; \
                     revoke it first (`brok secret revoke {} --from {program}`) or rename one of the secrets",
                    other.secret,
                    other.secret
                );
            }
            trust.allow_secret(workspace.root(), &program, &name)?;
            ui::success(&format!("{program} may receive `{name}` in this workspace from its next start"));
            if store.find(Some(workspace.root()), &name).is_none() {
                ui::hint(&format!("`{name}` is not stored yet: `brok secret set {name}`"));
            }
            ui::hint(&format!("{CONSENT}; run `brok restart` to apply it"));
        }
        Command::Revoke { name, program, all } => {
            let workspace = in_workspace(cwd)?;
            let secret = if all { None } else { name.as_deref() };
            let removed = user_trust()?.revoke_secret(workspace.root(), &program, secret)?;
            if removed == 0 {
                bail!("{program} has no such grant in this workspace; see `brok secret grants`");
            }
            ui::success(&format!("revoked {removed} grant(s) of {program}; run `brok restart` to apply it"));
        }
        Command::Grants { json } => {
            let workspace = in_workspace(cwd)?;
            let grants = brok_core::trust::Trust::user().map(|t| t.secret_grants(workspace.root())).unwrap_or_default();
            if json {
                let rows: Vec<_> = grants
                    .iter()
                    .map(|g| {
                        let stored = store.find(Some(workspace.root()), &g.secret).is_some();
                        json!({ "program": g.program, "secret": g.secret, "stored": stored })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if grants.is_empty() {
                ui::step("no program of this workspace may receive a secret");
                ui::hint("grant one with `brok secret grant <name> --to <shard>`");
            } else {
                let width = grants.iter().map(|g| g.program.len()).max().unwrap_or(0);
                for g in &grants {
                    let note =
                        if store.find(Some(workspace.root()), &g.secret).is_some() { "" } else { "  (not stored)" };
                    println!("{:width$}  {}{note}", g.program, g.secret);
                }
                ui::hint(CONSENT);
            }
        }
    }
    Ok(())
}

/// What a grant is, said everywhere one is shown.
const CONSENT: &str = "a grant is consent, not protection: brok hands the value only to that program, \
                       but a shard that can read files could still reach the store until the OS enforces the sandbox";

fn in_workspace(cwd: &Path) -> Result<Workspace> {
    Workspace::discover(cwd).context("not in a Brokspace workspace: grants apply to one workspace, run this inside it")
}

fn user_trust() -> Result<brok_core::trust::Trust> {
    brok_core::trust::Trust::user().context("no configuration directory to record the grant in (set BROK_CONFIG_DIR)")
}

fn scope(cwd: &Path, global: bool) -> Result<SecretScope> {
    if global {
        return Ok(SecretScope::Global);
    }
    let workspace = Workspace::discover(cwd)
        .context("not in a Brokspace workspace: run this inside one, or pass --global for every workspace")?;
    Ok(SecretScope::workspace(workspace.root()))
}

/// The value from a hidden prompt, or the whole of stdin without its final
/// line break.
fn read_value(name: &str) -> Result<String> {
    let value = if console::user_attended() {
        dialoguer::Password::new()
            .with_prompt(format!("value of {name}"))
            .interact()
            .context("cannot read the value")?
    } else {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text).context("cannot read the value from stdin")?;
        text.strip_suffix('\n').map(|t| t.strip_suffix('\r').unwrap_or(t)).unwrap_or(&text).to_owned()
    };
    if value.is_empty() {
        bail!("the value is empty: nothing stored");
    }
    Ok(value)
}

/// Hands `shard` the secrets it asked for and the user granted, in
/// [`brok_shard::manifest::secret_variable`] of each name, and records every
/// read in the activity log (names only, kept even with `debug.shard_log`
/// off). brok-agent also asks for the
/// `api_key_secret` of each provider in `llm` that has no `api_key_env` and
/// whose key use is approved (not in `pending`); for those that arrive, the
/// returned `llm` points `api_key_env` at the variable, so the agent reads
/// it as any other key. `None` for every other shard.
///
/// A grant is consent, not protection: see [`brok_core::trust::SecretGrant`].
pub fn hand_over(
    workspace: &Workspace,
    shard: &brok_shard::InstalledShard,
    llm: &brok_core::config::LlmConfig,
    pending: &[brok_core::trust::KeyUse],
    env: &mut brok_shard::SandboxEnv,
    activity: &brok_core::activity::ActivityLog,
) -> Option<brok_core::config::LlmConfig> {
    let trust = brok_core::trust::Trust::user();
    let store = SecretStore::open().map_err(|e| anyhow::anyhow!("{e}"));
    hand_over_from(trust.as_ref(), store.as_ref(), workspace, shard, llm, pending, env, activity)
}

/// [`hand_over`] with the grants and the store given.
#[allow(clippy::too_many_arguments)]
fn hand_over_from(
    trust: Option<&brok_core::trust::Trust>,
    store: std::result::Result<&SecretStore, &anyhow::Error>,
    workspace: &Workspace,
    shard: &brok_shard::InstalledShard,
    llm: &brok_core::config::LlmConfig,
    pending: &[brok_core::trust::KeyUse],
    env: &mut brok_shard::SandboxEnv,
    activity: &brok_core::activity::ActivityLog,
) -> Option<brok_core::config::LlmConfig> {
    let program = shard.manifest.name.as_str();
    let is_agent = program == brok_shard::SYSTEM_AGENT;
    let mut llm = is_agent.then(|| llm.clone());
    let mut wanted = shard.secrets.clone();
    if let Some(llm) = &llm {
        wanted.extend(llm.providers.values().filter(|p| p.api_key_env.is_none()).filter_map(|p| {
            let name = p.api_key_secret.as_ref()?;
            let used = format!("{}{name}", brok_core::trust::SECRET_PREFIX);
            (!pending.iter().any(|k| k.variable == used && k.base_url == p.base_url)).then(|| name.clone())
        }));
    }
    wanted.sort();
    wanted.dedup();
    if wanted.is_empty() {
        return llm;
    }
    // Two names can map to one variable (`a.b` and `a_b`): the first one in
    // order keeps it and the other is withheld, so a provider never points at
    // a variable that holds another secret's value.
    let mut taken = std::collections::BTreeMap::new();
    for name in &wanted {
        let variable = brok_shard::manifest::secret_variable(name);
        if let Some(first) = taken.get(&variable) {
            ui::warn(&format!(
                "{program} does not get the secret `{name}`: `{first}` already reaches it as {variable}; \
                 rename one of the two secrets"
            ));
            continue;
        }
        if !trust.is_some_and(|t| t.secret(workspace.root(), program, name)) {
            ui::warn(&format!(
                "{program} asks for the secret `{name}`, which you have not granted: \
                 `brok secret grant {name} --to {program}`, then `brok restart`"
            ));
            continue;
        }
        let found = store.map_err(|e| anyhow::anyhow!("{e:#}")).and_then(|store| {
            let scope = store.find(Some(workspace.root()), name);
            let value = store.resolve(Some(workspace.root()), name)?;
            Ok(value.zip(scope))
        });
        match found {
            Ok(Some((value, scope))) => {
                let variable = env.add_secret(name, &value);
                taken.insert(variable.clone(), name.clone());
                activity.record("secret_read", program, json!({ "secret": name, "scope": scope.to_string() }));
                if let Some(llm) = &mut llm {
                    for provider in llm.providers.values_mut() {
                        if provider.api_key_env.is_none() && provider.api_key_secret.as_deref() == Some(name) {
                            provider.api_key_env = Some(variable.clone());
                        }
                    }
                }
            }
            Ok(None) => ui::warn(&format!(
                "{program} may receive the secret `{name}`, but it is not stored: `brok secret set {name}`"
            )),
            Err(e) => ui::warn(&format!("{program} does not get the secret `{name}`: {e:#}")),
        }
    }
    llm
}

#[cfg(test)]
mod tests {
    use super::*;
    use brok_core::config::{LlmConfig, LlmProvider};
    use brok_core::trust::{KeyUse, Trust};
    use brok_sdk::transport::Endpoint;
    use brok_shard::{InstalledShard, SandboxEnv};

    struct Fixture {
        _dir: tempfile::TempDir,
        workspace: Workspace,
        trust: Trust,
        store: SecretStore,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ws");
        std::fs::create_dir_all(root.join(".brokspace")).unwrap();
        std::fs::write(root.join(".brokspace/brok.yml"), "version: 1\n").unwrap();
        let workspace = Workspace::open(&root).unwrap();
        let trust = Trust::at(dir.path().join("trust.json"));
        let store = SecretStore::at(dir.path().join("secrets"), false);
        Fixture { _dir: dir, workspace, trust, store }
    }

    fn shard(name: &str, secrets: &[&str]) -> InstalledShard {
        let json = format!(r#"{{"name":"{name}","version":"0.1.0","entrypoint":"bin/x"}}"#);
        InstalledShard {
            manifest: brok_sdk::ShardManifest::from_json(&json).unwrap(),
            dir: std::path::PathBuf::from("/nowhere"),
            lock: None,
            secrets: secrets.iter().map(|s| (*s).to_owned()).collect(),
            runtime: Vec::new(),
            global: false,
        }
    }

    fn env_of(shard: &InstalledShard) -> SandboxEnv {
        SandboxEnv::from_vars(&shard.manifest, Path::new("/ws"), &Endpoint::new("/ws/brok.sock"), "t", [])
    }

    fn activity(f: &Fixture) -> String {
        let log = brok_core::activity::log_dir(f.workspace.paths()).join("shards.jsonl");
        std::fs::read_to_string(log).unwrap_or_default()
    }

    #[test]
    fn a_shard_gets_a_secret_only_with_a_grant_and_the_audit_names_it() {
        let f = fixture();
        let root = f.workspace.root();
        f.store.set(&SecretScope::workspace(root), "github", "value-never-logged-123").unwrap();
        let log = brok_core::activity::ActivityLog::always(f.workspace.paths());
        let notes = shard("notes", &["github"]);
        let llm = LlmConfig::default();

        let mut env = env_of(&notes);
        hand_over_from(Some(&f.trust), Ok(&f.store), &f.workspace, &notes, &llm, &[], &mut env, &log);
        assert!(!env.names().any(|n| n == "BROK_SECRET_GITHUB"), "no grant, no secret");

        f.trust.allow_secret(root, "other", "github").unwrap();
        let mut env = env_of(&notes);
        hand_over_from(Some(&f.trust), Ok(&f.store), &f.workspace, &notes, &llm, &[], &mut env, &log);
        assert!(!env.names().any(|n| n == "BROK_SECRET_GITHUB"), "another program's grant does not count");

        f.trust.allow_secret(root, "notes", "github").unwrap();
        let mut env = env_of(&notes);
        hand_over_from(Some(&f.trust), Ok(&f.store), &f.workspace, &notes, &llm, &[], &mut env, &log);
        assert!(env.names().any(|n| n == "BROK_SECRET_GITHUB"));

        let audit = activity(&f);
        assert_eq!(audit.lines().count(), 1, "one read, one entry: {audit}");
        assert!(audit.contains("secret_read") && audit.contains("\"github\""), "{audit}");
        assert!(!audit.contains("value-never-logged-123"), "names only: {audit}");
    }

    #[test]
    fn brok_agent_gets_the_key_secret_of_an_approved_provider() {
        let f = fixture();
        let root = f.workspace.root();
        f.store.set(&SecretScope::Global, "hosted", "hosted-key-456789").unwrap();
        let log = brok_core::activity::ActivityLog::always(f.workspace.paths());
        let agent = shard(brok_shard::SYSTEM_AGENT, &[]);
        let mut llm = LlmConfig::default();
        let provider = LlmProvider {
            api_key_secret: Some("hosted".into()),
            ..LlmProvider::openai("https://llm.example.com/v1", "m")
        };
        llm.providers.insert("hosted".into(), provider);

        let mut env = env_of(&agent);
        let given = hand_over_from(Some(&f.trust), Ok(&f.store), &f.workspace, &agent, &llm, &[], &mut env, &log);
        assert_eq!(given.unwrap().providers["hosted"].api_key_env, None, "not granted yet");

        f.trust.allow_secret(root, brok_shard::SYSTEM_AGENT, "hosted").unwrap();
        let pending = [KeyUse { variable: "secret hosted".into(), base_url: "https://llm.example.com/v1".into() }];
        let mut env = env_of(&agent);
        hand_over_from(Some(&f.trust), Ok(&f.store), &f.workspace, &agent, &llm, &pending, &mut env, &log);
        assert!(!env.names().any(|n| n == "BROK_SECRET_HOSTED"), "a key use waiting for approval is withheld");

        let mut env = env_of(&agent);
        let given = hand_over_from(Some(&f.trust), Ok(&f.store), &f.workspace, &agent, &llm, &[], &mut env, &log);
        assert_eq!(given.unwrap().providers["hosted"].api_key_env.as_deref(), Some("BROK_SECRET_HOSTED"));
        assert!(env.names().any(|n| n == "BROK_SECRET_HOSTED"));
    }

    #[test]
    fn two_names_with_one_variable_never_cross_providers() {
        let f = fixture();
        let root = f.workspace.root();
        f.store.set(&SecretScope::Global, "work.key", "first-value-111").unwrap();
        f.store.set(&SecretScope::Global, "work_key", "second-value-222").unwrap();
        let log = brok_core::activity::ActivityLog::always(f.workspace.paths());
        let agent = shard(brok_shard::SYSTEM_AGENT, &[]);
        let mut llm = LlmConfig::default();
        llm.providers.insert(
            "one".into(),
            LlmProvider {
                api_key_secret: Some("work.key".into()),
                ..LlmProvider::openai("https://one.example.com/v1", "m")
            },
        );
        llm.providers.insert(
            "two".into(),
            LlmProvider {
                api_key_secret: Some("work_key".into()),
                ..LlmProvider::openai("https://two.example.com/v1", "m")
            },
        );
        f.trust.allow_secret(root, brok_shard::SYSTEM_AGENT, "work.key").unwrap();
        f.trust.allow_secret(root, brok_shard::SYSTEM_AGENT, "work_key").unwrap();

        let mut env = env_of(&agent);
        let given =
            hand_over_from(Some(&f.trust), Ok(&f.store), &f.workspace, &agent, &llm, &[], &mut env, &log).unwrap();
        assert_eq!(given.providers["one"].api_key_env.as_deref(), Some("BROK_SECRET_WORK_KEY"));
        assert_eq!(given.providers["two"].api_key_env, None, "the second name is withheld");
        let audit = activity(&f);
        assert_eq!(audit.lines().count(), 1, "{audit}");
        assert!(audit.contains("\"work.key\""), "{audit}");
    }
}
