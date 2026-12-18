//! `brok setup hooks`: the opt-in Claude Code read-policy hook (ADR 0046,
//! brokspace/brok#627).
//!
//! Adds one `PreToolUse` hook on the `Read` tool to the project's
//! `.claude/settings.json` (or `.claude/settings.local.json` with `--local`).
//! The hook runs `brok context read-policy --hook claude-code`, so every
//! decision stays in Rust. Nothing is written without a confirmation or
//! `--yes`; other hooks and settings are kept; `--remove` takes out only what
//! brok added. Other clients get advisory routing (skills and MCP) only.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use dialoguer::Confirm;
use serde_json::{Value, json};

use crate::ui;

/// The command the hook runs. Also how brok recognises its own entry.
///
/// `|| true` keeps it fail-open: Claude Code treats exit code 2 as "block",
/// and an older or broken `brok` (usage error, crash) must never block a read.
pub const HOOK_COMMAND: &str = "brok context read-policy --hook claude-code || true";
const MATCHER: &str = "Read";
const TIMEOUT_SECS: u64 = 10;

/// Arguments of `brok setup hooks`.
#[derive(Debug, Default, clap::Args)]
pub struct Args {
    /// Write without asking.
    #[arg(short, long)]
    pub yes: bool,
    /// Remove the hook brok added (nothing else).
    #[arg(long, conflicts_with = "status")]
    pub remove: bool,
    /// Use `.claude/settings.local.json` (not committed) instead of `.claude/settings.json`.
    #[arg(long)]
    pub local: bool,
    /// Show what would change and write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Report, per client, whether the read policy is enforced or advisory.
    #[arg(long)]
    pub status: bool,
    /// Print JSON.
    #[arg(long)]
    pub json: bool,
}

/// What a client supports.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ClientSupport {
    pub id: &'static str,
    pub name: &'static str,
    /// `enforced` (a hook can deny the read) or `advisory` (skills and MCP guidance).
    pub capability: &'static str,
    /// For an enforcing client, whether the brok hook is installed here.
    pub installed: Option<bool>,
}

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    let root = brok_core::Workspace::discover(cwd).map_or_else(|_| cwd.to_path_buf(), |w| w.root().to_path_buf());
    let file = settings_path(&root, args.local);
    if args.status {
        let clients = status(&root);
        if args.json {
            println!("{}", json!({ "clients": clients }));
        } else {
            for c in clients {
                let state = match c.installed {
                    Some(true) => ", hook installed",
                    Some(false) => ", hook not installed (`brok setup hooks`)",
                    None => " (skills and MCP guidance)",
                };
                ui::step(&format!("{}: {}{state}", c.name, c.capability));
            }
        }
        return Ok(());
    }
    let before = read_settings(&file)?;
    let after = if args.remove { remove_hook(before.clone()) } else { add_hook(before.clone())? };
    let changed = after != before;
    let action = if args.remove { "remove" } else { "add" };
    let shown = brok_core::fsutil::to_workspace_relative(&root, &file).unwrap_or_else(|| file.display().to_string());
    if !changed || args.dry_run {
        if args.json {
            println!("{}", json!({ "file": shown, "action": action, "changed": false, "would_change": changed }));
        } else if !changed {
            ui::step(&format!("Nothing to {action}: {shown} is already as it should be."));
        } else {
            ui::step(&format!("Would {action} the brok read-policy hook (PreToolUse on Read) in {shown}."));
        }
        return Ok(());
    }
    if !args.yes {
        if !ui::interactive() {
            bail!(
                "{shown} is not changed without confirmation; run `brok setup hooks{} --yes`",
                if args.remove { " --remove" } else { "" }
            );
        }
        let prompt = if args.remove {
            format!("Remove the brok read-policy hook from {shown}?")
        } else {
            format!(
                "Add a Claude Code hook to {shown} that denies full reads of large files (over 64 KiB or 800 lines) and suggests a targeted read? Your other hooks are kept."
            )
        };
        if !Confirm::new().with_prompt(prompt).default(false).interact()? {
            ui::step("Nothing changed.");
            return Ok(());
        }
    }
    write_settings(&file, &after)?;
    if args.json {
        println!("{}", json!({ "file": shown, "action": action, "changed": true }));
    } else if args.remove {
        ui::success(&format!("Removed the brok read-policy hook from {shown}"));
    } else {
        ui::success(&format!("Claude Code read-policy hook added to {shown}"));
        ui::hint("Undo with `brok setup hooks --remove`; turn it off for a session with BROK_READ_POLICY=off.");
        if !crate::integrations::on_path("brok") {
            ui::warn("`brok` is not on PATH, so the hook cannot run yet (it then lets every read through)");
        }
    }
    Ok(())
}

/// The Claude Code settings file brok edits.
pub fn settings_path(root: &Path, local: bool) -> PathBuf {
    root.join(".claude").join(if local { "settings.local.json" } else { "settings.json" })
}

/// Per client: enforced or advisory, and whether the hook is installed.
pub fn status(root: &Path) -> Vec<ClientSupport> {
    let installed = [false, true]
        .iter()
        .any(|local| read_settings(&settings_path(root, *local)).map(|v| has_hook(&v)).unwrap_or(false));
    vec![
        ClientSupport { id: "claude", name: "Claude Code", capability: "enforced", installed: Some(installed) },
        ClientSupport { id: "cursor", name: "Cursor", capability: "advisory", installed: None },
        ClientSupport { id: "vscode", name: "VS Code", capability: "advisory", installed: None },
        ClientSupport { id: "codex", name: "Codex", capability: "advisory", installed: None },
    ]
}

fn read_settings(path: &Path) -> Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(text) if !text.trim().is_empty() => serde_json::from_str(&text)
            .with_context(|| format!("{} is not valid JSON; fix it first, brok does not rewrite it", path.display())),
        _ => Ok(json!({})),
    }
}

fn write_settings(path: &Path, value: &Value) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    brok_core::fsutil::write_atomic(path, format!("{}\n", serde_json::to_string_pretty(value)?).as_bytes())?;
    Ok(())
}

fn is_brok_handler(h: &Value) -> bool {
    h.get("command").and_then(Value::as_str) == Some(HOOK_COMMAND)
}

fn has_hook(settings: &Value) -> bool {
    settings["hooks"]["PreToolUse"].as_array().is_some_and(|groups| {
        groups.iter().any(|g| g["hooks"].as_array().is_some_and(|hs| hs.iter().any(is_brok_handler)))
    })
}

/// Adds the hook, keeping everything else. Idempotent.
pub fn add_hook(mut settings: Value) -> Result<Value> {
    if has_hook(&settings) {
        return Ok(settings);
    }
    let Some(obj) = settings.as_object_mut() else { bail!("Claude Code settings must be a JSON object") };
    let hooks = obj.entry("hooks").or_insert_with(|| json!({}));
    let Some(hooks) = hooks.as_object_mut() else { bail!("`hooks` in Claude Code settings must be an object") };
    let pre = hooks.entry("PreToolUse").or_insert_with(|| json!([]));
    let Some(pre) = pre.as_array_mut() else { bail!("`hooks.PreToolUse` in Claude Code settings must be an array") };
    pre.push(json!({
        "matcher": MATCHER,
        "hooks": [{ "type": "command", "command": HOOK_COMMAND, "timeout": TIMEOUT_SECS }]
    }));
    Ok(settings)
}

/// Removes only brok's handler, and groups or maps it leaves empty. Idempotent.
pub fn remove_hook(mut settings: Value) -> Value {
    if !has_hook(&settings) {
        return settings;
    }
    let hooks = &mut settings["hooks"];
    if let Some(pre) = hooks["PreToolUse"].as_array_mut() {
        for group in pre.iter_mut() {
            if let Some(hs) = group["hooks"].as_array_mut() {
                hs.retain(|h| !is_brok_handler(h));
            }
        }
        pre.retain(|g| g["hooks"].as_array().is_none_or(|hs| !hs.is_empty()));
        if pre.is_empty() {
            hooks.as_object_mut().map(|o| o.remove("PreToolUse"));
        }
    }
    if hooks.as_object().is_some_and(serde_json::Map::is_empty) {
        settings.as_object_mut().map(|o| o.remove("hooks"));
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_settings() -> Value {
        json!({
            "permissions": { "allow": ["Bash(ls)"] },
            "hooks": {
                "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "./mine.sh" }] }],
                "Stop": [{ "hooks": [{ "type": "command", "command": "say done" }] }]
            }
        })
    }

    #[test]
    fn add_is_idempotent_and_keeps_user_hooks() {
        let once = add_hook(user_settings()).unwrap();
        let twice = add_hook(once.clone()).unwrap();
        assert_eq!(once, twice);
        let pre = once["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2);
        assert_eq!(pre[0]["matcher"], "Bash");
        assert_eq!(pre[1]["matcher"], "Read");
        assert_eq!(pre[1]["hooks"][0]["type"], "command");
        assert_eq!(pre[1]["hooks"][0]["command"], HOOK_COMMAND);
        assert_eq!(once["hooks"]["Stop"], user_settings()["hooks"]["Stop"]);
        assert_eq!(once["permissions"], user_settings()["permissions"]);
    }

    #[test]
    fn remove_restores_exactly() {
        assert_eq!(remove_hook(add_hook(user_settings()).unwrap()), user_settings());
        assert_eq!(remove_hook(add_hook(json!({})).unwrap()), json!({}));
        assert_eq!(remove_hook(user_settings()), user_settings());
        // A brok handler the user grouped with their own: only brok's goes.
        let mixed = json!({ "hooks": { "PreToolUse": [{ "matcher": "Read", "hooks": [
            { "type": "command", "command": "./mine.sh" },
            { "type": "command", "command": HOOK_COMMAND }
        ]}]}});
        assert_eq!(
            remove_hook(mixed),
            json!({ "hooks": { "PreToolUse": [{ "matcher": "Read", "hooks": [{ "type": "command", "command": "./mine.sh" }]}]}})
        );
    }

    #[test]
    fn refuses_odd_shapes() {
        assert!(add_hook(json!([])).is_err());
        assert!(add_hook(json!({ "hooks": [] })).is_err());
        assert!(add_hook(json!({ "hooks": { "PreToolUse": {} } })).is_err());
    }

    #[test]
    fn status_and_files_stay_in_the_project() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(status(dir.path())[0].installed, Some(false));
        let file = settings_path(dir.path(), true);
        assert!(file.starts_with(dir.path()));
        write_settings(&file, &add_hook(json!({})).unwrap()).unwrap();
        assert_eq!(status(dir.path())[0].installed, Some(true));
        assert!(status(dir.path())[1..].iter().all(|c| c.capability == "advisory"));
        std::fs::write(settings_path(dir.path(), false), "{ not json").unwrap();
        assert!(read_settings(&settings_path(dir.path(), false)).is_err());
    }
}
