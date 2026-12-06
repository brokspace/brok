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
    }
    Ok(())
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
