//! `brok context`: advice for coding agents about how to take context.
//!
//! `brok context read-policy` says whether a full read of a file should go
//! ahead or take a targeted path (ADR 0046). Advisory only: it reads metadata,
//! sends nothing and writes nothing, and fails open.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::Result;
use brok_core::Workspace;
use brok_core::read_policy::{self, Decision, ReadMode, ReadRequest, Thresholds};

/// Arguments of `brok context`.
#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Debug, clap::Subcommand)]
enum Sub {
    /// Whether to read a file in full or take a targeted read, search or Context Pack instead (advisory).
    ReadPolicy(ReadPolicyArgs),
}

/// Arguments of `brok context read-policy`.
#[derive(Debug, clap::Args)]
pub struct ReadPolicyArgs {
    /// File to judge, relative to the workspace root or absolute.
    #[arg(long, required_unless_present_any = ["stdin", "hook"])]
    path: Option<String>,
    /// How the client reads it.
    #[arg(long, value_enum, default_value_t = Mode::Full)]
    mode: Mode,
    /// First line of a targeted read.
    #[arg(long)]
    offset: Option<u64>,
    /// Lines of a targeted read.
    #[arg(long)]
    limit: Option<u64>,
    /// Read the request as JSON from standard input: {"path", "mode", "offset", "limit"}.
    #[arg(long, conflicts_with_all = ["path", "offset", "limit"])]
    stdin: bool,
    /// Act as a client hook: read the client's hook payload from standard input and answer in
    /// its format. `claude-code` is a `PreToolUse` hook on `Read` (installed by `brok setup hooks`).
    /// Fails open: anything it cannot judge prints nothing and lets the read go ahead.
    #[arg(long, value_enum, value_name = "CLIENT", conflicts_with_all = ["path", "offset", "limit", "stdin", "json"])]
    hook: Option<HookClient>,
    /// Full reads above this many bytes are redirected.
    #[arg(long, default_value_t = read_policy::DEFAULT_MAX_BYTES)]
    max_bytes: u64,
    /// Full reads above this many lines are redirected.
    #[arg(long, default_value_t = read_policy::DEFAULT_MAX_LINES)]
    max_lines: u64,
    /// Print JSON (schema 1).
    #[arg(long)]
    json: bool,
}

/// Clients whose hook format `--hook` speaks.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum HookClient {
    /// Claude Code `PreToolUse` on the `Read` tool.
    ClaudeCode,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum Mode {
    Full,
    Range,
    Edit,
}

/// Runs `brok context`.
pub fn run(cwd: &Path, args: Args) -> Result<()> {
    match args.command {
        Sub::ReadPolicy(a) => read_policy_cmd(cwd, a),
    }
}

fn read_policy_cmd(cwd: &Path, a: ReadPolicyArgs) -> Result<()> {
    let thresholds = Thresholds { max_bytes: a.max_bytes, max_lines: a.max_lines };
    if let Some(HookClient::ClaudeCode) = a.hook {
        let mut text = String::new();
        // Fail open: unreadable input means no answer, and the read goes ahead.
        if std::io::stdin().read_to_string(&mut text).is_ok()
            && let Some(out) = claude_code_hook(cwd, &text, thresholds, !read_policy::disabled_by_env())
        {
            println!("{out}");
        }
        return Ok(());
    }
    let request = if a.stdin {
        let mut text = String::new();
        // Malformed input fails open: an empty path is judged `allow`.
        let _ = std::io::stdin().read_to_string(&mut text);
        serde_json::from_str(&text).unwrap_or_default()
    } else {
        ReadRequest {
            path: a.path.unwrap_or_default(),
            mode: match a.mode {
                Mode::Full => ReadMode::Full,
                Mode::Range => ReadMode::Range,
                Mode::Edit => ReadMode::Edit,
            },
            offset: a.offset,
            limit: a.limit,
        }
    };
    let root = policy_root(cwd);
    let policy = read_policy::evaluate(&root, &request, thresholds, !read_policy::disabled_by_env());
    if a.json {
        println!("{}", serde_json::to_string_pretty(&policy)?);
    } else {
        let word = match policy.decision {
            Decision::Allow => "allow",
            Decision::SuggestTargetedRead => "suggest targeted read",
            Decision::SuggestBulkRead => "suggest bulk read",
        };
        println!("{word}: {}", policy.message);
        println!("Next: {}", policy.next_action);
    }
    Ok(())
}

/// Paths are judged against the workspace root; outside a workspace, against the directory.
fn policy_root(cwd: &Path) -> PathBuf {
    Workspace::discover(cwd).map_or_else(
        |_| brok_core::workspace::dunce_canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf()),
        |ws| ws.root().to_path_buf(),
    )
}

/// The answer to a Claude Code `PreToolUse` payload, or `None` to let the tool run.
///
/// Only a `Read` of a whole file that the policy redirects is denied; ranged
/// reads (`offset`/`limit`), other tools, small files, missing paths and
/// malformed payloads pass (fail open). The policy itself is
/// [`read_policy::evaluate`]: this only translates formats.
fn claude_code_hook(cwd: &Path, payload: &str, thresholds: Thresholds, enabled: bool) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(payload).ok()?;
    if v.get("tool_name")?.as_str()? != "Read" {
        return None;
    }
    let input = v.get("tool_input")?;
    let path = input.get("file_path")?.as_str()?.to_owned();
    let offset = input.get("offset").and_then(serde_json::Value::as_u64);
    let limit = input.get("limit").and_then(serde_json::Value::as_u64);
    let mode = if offset.is_some() || limit.is_some() { ReadMode::Range } else { ReadMode::Full };
    let base = v.get("cwd").and_then(|c| c.as_str()).map_or_else(|| cwd.to_path_buf(), PathBuf::from);
    let root = policy_root(&base);
    let policy = read_policy::evaluate(&root, &ReadRequest { path, mode, offset, limit }, thresholds, enabled);
    if policy.decision == Decision::Allow {
        return None;
    }
    let reason = format!(
        "brok read policy: {} Next: {} (Read again with offset and limit to go ahead; BROK_READ_POLICY=off turns this off.)",
        policy.message, policy.next_action
    );
    Some(
        serde_json::json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": reason,
            }
        })
        .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("big file é.rs"), "x\n".repeat(2000)).unwrap();
        std::fs::write(dir.path().join("small.rs"), "fn main() {}\n").unwrap();
        dir
    }

    fn payload(dir: &Path, tool: &str, input: serde_json::Value) -> String {
        serde_json::json!({
            "session_id": "s", "hook_event_name": "PreToolUse", "cwd": dir,
            "tool_name": tool, "tool_input": input, "tool_use_id": "t"
        })
        .to_string()
    }

    fn run(dir: &Path, p: &str) -> Option<serde_json::Value> {
        claude_code_hook(dir, p, Thresholds::default(), true).map(|s| serde_json::from_str(&s).unwrap())
    }

    #[test]
    fn denies_only_large_full_reads() {
        let dir = ws();
        let big = dir.path().join("big file é.rs");
        let out = run(dir.path(), &payload(dir.path(), "Read", serde_json::json!({ "file_path": big }))).unwrap();
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
        assert!(out["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap().contains("Next:"));
        // Relative path too.
        assert!(
            run(dir.path(), &payload(dir.path(), "Read", serde_json::json!({ "file_path": "big file é.rs" })))
                .is_some()
        );
    }

    #[test]
    fn passes_targeted_small_missing_and_other_tools() {
        let dir = ws();
        let big = dir.path().join("big file é.rs");
        for input in [
            serde_json::json!({ "file_path": big, "offset": 10, "limit": 50 }),
            serde_json::json!({ "file_path": big, "limit": 50 }),
            serde_json::json!({ "file_path": dir.path().join("small.rs") }),
            serde_json::json!({ "file_path": dir.path().join("missing.rs") }),
            serde_json::json!({ "file_path": dir.path() }),
        ] {
            assert!(run(dir.path(), &payload(dir.path(), "Read", input.clone())).is_none(), "{input}");
        }
        let bash = payload(dir.path(), "Bash", serde_json::json!({ "command": format!("cat '{}'", big.display()) }));
        assert!(run(dir.path(), &bash).is_none());
        let grep = payload(dir.path(), "Grep", serde_json::json!({ "pattern": "x", "path": big }));
        assert!(run(dir.path(), &grep).is_none());
    }

    #[test]
    fn malformed_input_fails_open() {
        let dir = ws();
        for p in [
            "",
            "not json",
            "[]",
            "{}",
            r#"{"tool_name":"Read"}"#,
            r#"{"tool_name":"Read","tool_input":{"file_path":7}}"#,
        ] {
            assert!(run(dir.path(), p).is_none(), "{p}");
        }
    }

    #[test]
    fn opt_out_passes() {
        let dir = ws();
        let p = payload(dir.path(), "Read", serde_json::json!({ "file_path": dir.path().join("big file é.rs") }));
        assert!(claude_code_hook(dir.path(), &p, Thresholds::default(), false).is_none());
    }
}
