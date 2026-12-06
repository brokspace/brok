//! Agent CLIs (Claude Code, Codex, Gemini CLI, Qwen Code) as model
//! providers (`kind: cli` in `brok.yml`).
//!
//! brok finds the CLI on `PATH` or at a path the user gives, and runs it as a
//! subprocess with the prompt on stdin. The CLI handles its own login: brok
//! only says which command starts that login and never opens the CLI's
//! credential or configuration files. Whether a CLI is logged in is known
//! only when the CLI itself can say so (`codex login status`); otherwise it
//! is `unknown` until the first answer.
//!
//! The command line is consented to like a model server: one that only a
//! repository's `brok.yml` names waits for `brok trust` (see
//! `brok_core::trust`).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use brok_core::config::LlmProvider;
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

/// What brok knows about one agent CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    /// The `command` of `brok.yml` and the program name.
    pub id: &'static str,
    /// Product name.
    pub name: &'static str,
    /// The command that starts the CLI's own login flow, run in a terminal
    /// (an interactive CLI asks how to sign in on first start).
    pub login: &'static str,
    /// Arguments that ask the CLI whether it is logged in, when it has such a
    /// command (exit 0: logged in).
    login_status: Option<&'static [&'static str]>,
    /// Model names the CLI accepts, as suggestions. Empty: the CLI's default.
    pub models: &'static [&'static str],
}

/// The agent CLIs brok knows how to run (`brok_core::config::AGENT_CLIS`).
pub const SPECS: [Spec; 4] = [
    Spec {
        id: "claude",
        name: "Claude Code",
        login: "claude",
        login_status: None,
        models: &["sonnet", "opus", "haiku"],
    },
    Spec { id: "codex", name: "Codex", login: "codex login", login_status: Some(&["login", "status"]), models: &[] },
    Spec {
        id: "gemini",
        name: "Gemini CLI",
        login: "gemini",
        login_status: None,
        models: &["gemini-2.5-pro", "gemini-2.5-flash"],
    },
    Spec { id: "qwen", name: "Qwen Code", login: "qwen", login_status: None, models: &[] },
];

/// The spec of `id`.
pub fn spec(id: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|spec| spec.id == id)
}

/// Whether the CLI is logged in, as far as the CLI itself says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Login {
    /// The CLI says it is.
    Ok,
    /// The CLI says it is not: run its login command.
    Needed,
    /// The CLI has no way to say; the first answer will tell.
    Unknown,
}

/// An agent CLI found on this machine (`brok setup llm --detect --json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Detected {
    /// `command` for `brok.yml`.
    pub id: String,
    /// Product name.
    pub name: String,
    /// The executable.
    pub path: PathBuf,
    /// First line of `--version`, when it answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Model names to suggest; empty: the CLI's own default.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// Whether it is logged in.
    pub login: Login,
    /// The command that starts its login flow.
    pub login_command: String,
}

/// Time a `--version` or login status call may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// File names under which `program` can be started.
fn executable_names(program: &str) -> Vec<String> {
    if cfg!(windows) {
        // npm installs these CLIs as `.cmd` shims on Windows.
        ["exe", "cmd", "bat", "com"].iter().map(|ext| format!("{program}.{ext}")).collect()
    } else {
        vec![program.to_owned()]
    }
}

/// `program` in one of the `PATH` folders.
pub fn on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let names = executable_names(program);
    std::env::split_paths(&path).find_map(|dir| names.iter().map(|name| dir.join(name)).find(|p| p.is_file()))
}

/// The executable a provider runs: its `path` when given (a file, or a folder
/// holding the CLI), otherwise the command on `PATH`.
pub fn executable(provider: &LlmProvider) -> Result<PathBuf> {
    let command = provider.command.as_deref().context("the provider has no `command`")?;
    if let Some(path) = provider.path.as_deref() {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        if path.is_dir()
            && let Some(found) = executable_names(command).iter().map(|name| path.join(name)).find(|p| p.is_file())
        {
            return Ok(found);
        }
        bail!("{} is not an executable: fix `path`, or remove it to use `{command}` from PATH", path.display());
    }
    on_path(command).with_context(|| {
        format!("`{command}` is not on PATH: install it, or set `path` to its executable (brok setup llm --detect)")
    })
}

/// The agent CLIs on `PATH`, plus the one at `extra` (a file or a folder) when
/// given. Each is asked for its version, and for its login state when it can
/// tell. Nothing else of the CLI is read.
pub async fn detect(extra: Option<&Path>) -> Vec<Detected> {
    let mut found: Vec<(&Spec, PathBuf)> = Vec::new();
    if let Some(extra) = extra {
        for spec in &SPECS {
            let candidate = if extra.is_dir() {
                executable_names(spec.id).iter().map(|name| extra.join(name)).find(|p| p.is_file())
            } else {
                let stem = extra.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
                (extra.is_file() && stem == spec.id).then(|| extra.to_path_buf())
            };
            if let Some(path) = candidate {
                found.push((spec, path));
            }
        }
    }
    for spec in &SPECS {
        if !found.iter().any(|(s, _)| s.id == spec.id)
            && let Some(path) = on_path(spec.id)
        {
            found.push((spec, path));
        }
    }
    let mut detected = Vec::new();
    for (spec, path) in found {
        let version = probe(&path, &["--version"]).await.and_then(|(ok, out)| {
            ok.then(|| out.lines().find(|l| !l.trim().is_empty()).map(|l| l.trim().to_owned())).flatten()
        });
        let login = match spec.login_status {
            Some(args) => match probe(&path, args).await {
                Some((true, _)) => Login::Ok,
                Some((false, _)) => Login::Needed,
                None => Login::Unknown,
            },
            None => Login::Unknown,
        };
        detected.push(Detected {
            id: spec.id.to_owned(),
            name: spec.name.to_owned(),
            path,
            version,
            models: spec.models.iter().map(|m| (*m).to_owned()).collect(),
            login,
            login_command: spec.login.to_owned(),
        });
    }
    detected
}

/// Runs `program args` with no input; `(success, stdout)`, or `None` when it
/// could not start or took too long.
async fn probe(program: &Path, args: &[&str]) -> Option<(bool, String)> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(PROBE_TIMEOUT, command.output()).await.ok()?.ok()?;
    Some((output.status.success(), String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// The arguments brok adds for a non-interactive answer with the prompt on
/// stdin. An empty `model` (or `default`) keeps the CLI's own default.
pub fn arguments(id: &str, model: &str) -> Vec<String> {
    let model = Some(model.trim()).filter(|m| !m.is_empty() && *m != "default");
    let mut args: Vec<String> = match id {
        "claude" => vec!["-p".into(), "--output-format".into(), "text".into()],
        "codex" => vec!["exec".into(), "--skip-git-repo-check".into()],
        _ => Vec::new(),
    };
    if let Some(model) = model {
        args.push(if id == "codex" { "-m" } else { "--model" }.into());
        args.push(model.to_owned());
    }
    if id == "codex" {
        // `-` reads the prompt from stdin.
        args.push("-".into());
    }
    args
}

/// Limits on one answer.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Time to wait for the first output.
    pub first_output: Duration,
    /// Time without new output once it streams.
    pub idle: Duration,
}

/// Runs the provider's CLI in `cwd` with `prompt` on stdin and hands each
/// piece of its output to `on_chunk` as it arrives. Fails, with the end of
/// what the CLI wrote to stderr, when it exits non-zero or goes silent.
pub async fn run(
    provider: &LlmProvider,
    cwd: &Path,
    prompt: &str,
    limits: Limits,
    mut on_chunk: impl FnMut(&str) -> Result<()>,
) -> Result<String> {
    let id = provider.command.as_deref().unwrap_or_default();
    let spec = spec(id).with_context(|| format!("`{id}` is not a known agent CLI"))?;
    let program = executable(provider)?;
    let mut command = Command::new(&program);
    command
        .args(&provider.args)
        .args(arguments(id, &provider.model))
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().with_context(|| format!("cannot start {}", program.display()))?;

    let mut stdin = child.stdin.take().context("no stdin")?;
    let input = prompt.to_owned();
    let writer = tokio::spawn(async move {
        // A CLI that exits early closes the pipe: what it said is the error.
        let _ = stdin.write_all(input.as_bytes()).await;
        let _ = stdin.shutdown().await;
    });
    let mut stderr = child.stderr.take().context("no stderr")?;
    let errors = tokio::spawn(async move {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text).await;
        text
    });

    let mut stdout = child.stdout.take().context("no stdout")?;
    let mut text = String::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let wait = if text.is_empty() { limits.first_output } else { limits.idle };
        let read = match tokio::time::timeout(wait, stdout.read(&mut buffer)).await {
            Ok(read) => read.context("reading the CLI's output")?,
            Err(_) => {
                let _ = child.kill().await;
                bail!("{} wrote nothing for {} s: stopped it", spec.name, wait.as_secs());
            }
        };
        if read == 0 {
            break;
        }
        pending.extend_from_slice(&buffer[..read]);
        // Hand on whole UTF-8 characters only.
        let valid = match std::str::from_utf8(&pending) {
            Ok(_) => pending.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => pending.len(),
        };
        if valid > 0 {
            let piece = String::from_utf8_lossy(&pending[..valid]).into_owned();
            pending.drain(..valid);
            on_chunk(&piece)?;
            text.push_str(&piece);
        }
    }
    if !pending.is_empty() {
        let piece = String::from_utf8_lossy(&pending).into_owned();
        on_chunk(&piece)?;
        text.push_str(&piece);
    }
    let _ = writer.await;
    let status = tokio::time::timeout(limits.idle, child.wait()).await.ok().transpose()?;
    let errors = errors.await.unwrap_or_default();
    match status {
        Some(status) if status.success() => Ok(text),
        Some(status) => {
            let tail: Vec<&str> = errors.lines().filter(|l| !l.trim().is_empty()).collect();
            let tail = tail[tail.len().saturating_sub(5)..].join("\n");
            bail!(
                "{} exited with {status}{}. Not logged in? Run `{}` in a terminal",
                spec.name,
                if tail.is_empty() { String::new() } else { format!(":\n{tail}") },
                spec.login
            )
        }
        None => bail!("{} did not exit after its answer", spec.name),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn provider(command: &str, path: &Path) -> LlmProvider {
        LlmProvider {
            kind: brok_core::config::ProviderKind::Cli,
            command: Some(command.into()),
            path: Some(path.to_string_lossy().into_owned()),
            ..LlmProvider::openai("", "")
        }
    }

    const LIMITS: Limits = Limits { first_output: Duration::from_secs(20), idle: Duration::from_secs(20) };

    #[test]
    fn each_cli_reads_the_prompt_from_stdin() {
        assert_eq!(arguments("claude", "opus"), ["-p", "--output-format", "text", "--model", "opus"]);
        assert_eq!(arguments("codex", ""), ["exec", "--skip-git-repo-check", "-"]);
        assert_eq!(arguments("codex", "o3"), ["exec", "--skip-git-repo-check", "-m", "o3", "-"]);
        assert_eq!(arguments("gemini", "default"), Vec::<String>::new());
    }

    #[tokio::test]
    async fn the_answer_streams_from_the_subprocess() {
        let dir = tempfile::tempdir().unwrap();
        // Echoes its arguments and stdin, as an agent CLI would answer.
        let cli = script(dir.path(), "claude", "echo \"args: $*\"; cat");
        let mut chunks = Vec::new();
        let text = run(&provider("claude", &cli), dir.path(), "hello there", LIMITS, |piece| {
            chunks.push(piece.to_owned());
            Ok(())
        })
        .await
        .unwrap();
        assert!(text.starts_with("args: -p --output-format text\n"), "{text}");
        assert!(text.ends_with("hello there"), "{text}");
        assert_eq!(chunks.concat(), text);
    }

    #[tokio::test]
    async fn a_failing_cli_names_its_login_command() {
        let dir = tempfile::tempdir().unwrap();
        let cli = script(dir.path(), "codex", "echo 'not logged in' >&2; exit 3");
        let error = run(&provider("codex", &cli), dir.path(), "q", LIMITS, |_| Ok(())).await.unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("not logged in") && message.contains("codex login"), "{message}");
    }

    #[tokio::test]
    async fn a_silent_cli_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let cli = script(dir.path(), "gemini", "sleep 30");
        let limits = Limits { first_output: Duration::from_millis(300), idle: Duration::from_millis(300) };
        let error = run(&provider("gemini", &cli), dir.path(), "q", limits, |_| Ok(())).await.unwrap_err();
        assert!(format!("{error:#}").contains("wrote nothing"), "{error:#}");
    }

    #[tokio::test]
    async fn detection_asks_the_cli_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        script(dir.path(), "codex", "case \"$1\" in --version) echo 'codex-cli 1.2.3';; login) exit 1;; esac");
        script(dir.path(), "claude", "echo '2.0.0 (Claude Code)'");
        let found = detect(Some(dir.path())).await;
        let codex = found.iter().find(|d| d.id == "codex").unwrap();
        assert_eq!(codex.version.as_deref(), Some("codex-cli 1.2.3"));
        assert_eq!(codex.login, Login::Needed);
        assert_eq!(codex.login_command, "codex login");
        let claude = found.iter().find(|d| d.id == "claude").unwrap();
        assert_eq!(claude.login, Login::Unknown, "no status command: brok does not look at its files");
        assert_eq!(claude.path, dir.path().join("claude"));
    }

    #[test]
    fn a_missing_cli_says_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let error = executable(&provider("claude", &dir.path().join("nope"))).unwrap_err();
        assert!(format!("{error:#}").contains("fix `path`"), "{error:#}");
    }

    /// The trust model of brok#441: the CLI handles its own login, and no
    /// code of brok names another tool's credential files.
    #[test]
    fn no_code_opens_another_tools_credential_files() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let forbidden = [
            [".credentials", ".json"].concat(),
            ["oauth", "_creds.json"].concat(),
            ["google", "_accounts.json"].concat(),
            [".codex", "/auth"].concat(),
            ["auth", ".json"].concat(),
            [".gemini", "/"].concat(),
            [".qwen", "/"].concat(),
        ];
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n != "target") {
                        stack.push(path);
                    }
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    for name in &forbidden {
                        assert!(!text.contains(name.as_str()), "{} names {name}", path.display());
                    }
                }
            }
        }
    }
}
