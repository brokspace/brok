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
//! A CLI is a whole agent, and it takes settings from the folder it starts
//! in: hooks and MCP servers that run commands, variables that move its API
//! key to another server. So brok never starts one in the repository, but in
//! an empty folder of the user's ([`brok_core::user::agent_cli_dir`]), and
//! asks for an answer only, with the CLI's tools off ([`arguments`]): the
//! prompt holds repository text, which must not be able to make it act.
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

/// Fails when `program` lies inside the workspace at `root`. `brok trust`
/// approves a command line, not the file's contents: a CLI the repository
/// ships could change after the approval and run new code with no prompt.
pub fn outside_workspace(program: &Path, root: &Path) -> Result<()> {
    let program = canonical(program);
    if program.starts_with(canonical(root)) {
        bail!(
            "{} is inside the workspace: brok runs only an agent CLI installed outside it (fix `path`)",
            program.display()
        );
    }
    Ok(())
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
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
        if !path.is_absolute() {
            bail!("`path` {} must be absolute", path.display());
        }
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

/// The user's folder CLIs run in.
#[cfg(not(test))]
fn run_folder() -> Option<PathBuf> {
    brok_core::user::agent_cli_dir()
}

/// Tests leave the user's cache folder alone.
#[cfg(test)]
fn run_folder() -> Option<PathBuf> {
    static FOLDER: std::sync::LazyLock<tempfile::TempDir> = std::sync::LazyLock::new(|| tempfile::tempdir().unwrap());
    Some(FOLDER.path().to_path_buf())
}

/// Settings of Gemini CLI and Qwen Code in the folder they run in: no built-in
/// tools and no MCP servers.
const NO_TOOLS: &str = r#"{"tools":{"core":["none"]},"mcp":{"allowed":["none"]}}"#;

/// Claude Code settings that also keep an `@path` inside the prompt from
/// attaching that file.
const NO_FILE_READS: &str = r#"{"permissions":{"deny":["Read","Read(//**)"]}}"#;

/// The file [`NO_FILE_READS`] is written to.
const CLAUDE_SETTINGS: &str = "claude-settings.json";

/// Variables that would lead a CLI back to the repository (git sets the
/// `GIT_` ones for its hooks).
const REPOSITORY_VARIABLES: [&str; 7] =
    ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE", "OLDPWD", "INIT_CWD", "CLAUDE_PROJECT_DIR"];

/// Makes `folder` ready for a CLI to run in. Fails when it lies in the
/// workspace at `root`, as it does when the cache folder was moved there
/// (`XDG_CACHE_HOME`): the repository would supply the CLI's settings again.
/// A workspace that is the home directory holds only the user's own.
fn prepare(folder: &Path, root: Option<&Path>) -> Result<()> {
    std::fs::create_dir_all(folder).with_context(|| format!("cannot create {}", folder.display()))?;
    if let Some(root) = root
        && canonical(folder).starts_with(canonical(root))
        && !brok_core::user::holds_home(root)
    {
        bail!(
            "{} is inside the workspace: agent CLIs run in your cache folder, which must be outside it \
             (check XDG_CACHE_HOME)",
            folder.display()
        );
    }
    for (file, content) in [
        (folder.join(".gemini").join("settings.json"), NO_TOOLS),
        (folder.join(".qwen").join("settings.json"), NO_TOOLS),
        (folder.join(CLAUDE_SETTINGS), NO_FILE_READS),
    ] {
        if std::fs::read(&file).ok().as_deref() != Some(content.as_bytes()) {
            brok_core::fsutil::write_atomic(&file, content.as_bytes())?;
        }
    }
    Ok(())
}

/// `program` started in `folder`, apart from any repository.
fn isolated(program: &Path, folder: &Path) -> Command {
    // A relative entry of `PATH` means the folder brok was started in.
    let program = std::path::absolute(program).unwrap_or_else(|_| program.to_path_buf());
    let mut command = Command::new(program);
    command.current_dir(folder).env("PWD", folder);
    for name in REPOSITORY_VARIABLES {
        command.env_remove(name);
    }
    command
}

/// Runs `program args` with no input; `(success, stdout)`, or `None` when it
/// could not start or took too long.
async fn probe(program: &Path, args: &[&str]) -> Option<(bool, String)> {
    let folder = run_folder()?;
    prepare(&folder, None).ok()?;
    let mut command = isolated(program, &folder);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(PROBE_TIMEOUT, command.output()).await.ok()?.ok()?;
    Some((output.status.success(), String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// The arguments brok adds for a non-interactive answer with the prompt on
/// stdin and no tools. An empty `model` (or `default`) keeps the CLI's own
/// default.
///
/// - Claude Code: no tools, no MCP servers, and only the user's settings.
/// - Codex: no shell, image or web tools, and its read-only sandbox, which
///   never asks to leave it.
/// - Gemini CLI, Qwen Code: the `default` approval mode and no extensions
///   (the settings of the folder they run in turn the tools off).
pub fn arguments(id: &str, model: &str) -> Vec<String> {
    let model = Some(model.trim()).filter(|m| !m.is_empty() && *m != "default");
    let fixed: &[&str] = match id {
        "claude" => &[
            "-p",
            "--output-format",
            "text",
            "--setting-sources",
            "user",
            "--tools",
            "",
            "--strict-mcp-config",
            "--permission-mode",
            "default",
        ],
        "codex" => &[
            "exec",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "-c",
            "approval_policy=never",
            "-c",
            "features.shell_tool=false",
            "-c",
            "features.unified_exec=false",
            "-c",
            "features.view_image=false",
            "-c",
            "tools.view_image=false",
            "-c",
            "features.multi_agent=false",
            "-c",
            "features.apps=false",
            "-c",
            "features.plugins=false",
            "-c",
            "features.goals=false",
            "-c",
            "web_search=disabled",
        ],
        _ => &["--approval-mode", "default", "--extensions", "none"],
    };
    let mut args: Vec<String> = fixed.iter().map(|a| (*a).to_owned()).collect();
    if let Some(model) = model {
        // One argument, so the CLI never reads the name as an option of its own.
        args.push(format!("--model={model}"));
    }
    if id == "codex" {
        // `-` reads the prompt from stdin.
        args.push("-".into());
    }
    args
}

/// Bytes of stderr kept for the error message.
const STDERR_TAIL: usize = 8 * 1024;

/// Largest answer brok takes from a CLI.
const MAX_ANSWER: usize = 4 << 20;

/// Whether the CLI's error output is about logging in.
fn looks_like_login(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    ["log in", "login", "logged in", "sign in", "authenticat", "unauthorized", "api key", "401"]
        .iter()
        .any(|needle| lower.contains(needle))
}

/// Stops the CLI and what it started. On Windows an npm `.cmd` shim runs the
/// CLI under `cmd.exe`: killing only that process would leave the CLI
/// running, so the whole tree goes (`taskkill /T`).
async fn kill_tree(child: &mut tokio::process::Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    let _ = child.kill().await;
}

/// Limits on one answer.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Time to wait for the first output.
    pub first_output: Duration,
    /// Time without new output once it streams.
    pub idle: Duration,
}

/// Runs the provider's CLI for the workspace at `root`, in a folder outside
/// it, with `prompt` on stdin, and hands each piece of its output to
/// `on_chunk` as it arrives. Fails, with the end of what the CLI wrote to
/// stderr, when it exits non-zero or goes silent.
pub async fn run(
    provider: &LlmProvider,
    root: &Path,
    prompt: &str,
    limits: Limits,
    mut on_chunk: impl FnMut(&str) -> Result<()>,
) -> Result<String> {
    let id = provider.command.as_deref().unwrap_or_default();
    let spec = spec(id).with_context(|| format!("`{id}` is not a known agent CLI"))?;
    if let Some(problem) = provider.cli_model_problem() {
        bail!("{} is not started: {problem} (fix `model` in brok.yml)", spec.name);
    }
    let program = executable(provider)?;
    outside_workspace(&program, root)?;
    let folder = run_folder().context("no cache folder to run the agent CLI in: set HOME")?;
    prepare(&folder, Some(root))?;
    let mut command = isolated(&program, &folder);
    command.args(&provider.args).args(arguments(id, &provider.model));
    match id {
        "claude" => {
            command.env("CLAUDE_CODE_DISABLE_ATTACHMENTS", "1");
            // A second `--settings` would replace the one in `args`.
            if !provider.args.iter().any(|a| a == "--settings" || a.starts_with("--settings=")) {
                command.arg("--settings").arg(folder.join(CLAUDE_SETTINGS));
            }
        }
        // Without it, a headless run refuses a folder it does not know.
        "gemini" => {
            command.env("GEMINI_CLI_TRUST_WORKSPACE", "true");
        }
        _ => {}
    }
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = command.spawn().with_context(|| format!("cannot start {}", program.display()))?;

    let mut stdin = child.stdin.take().context("no stdin")?;
    let input = prompt.to_owned();
    let writer = tokio::spawn(async move {
        // A CLI that exits early closes the pipe: what it said is the error.
        let _ = stdin.write_all(input.as_bytes()).await;
        let _ = stdin.shutdown().await;
    });
    let mut stderr = child.stderr.take().context("no stderr")?;
    // Only the end of stderr is kept: it says why the CLI failed.
    let errors = tokio::spawn(async move {
        let mut tail: Vec<u8> = Vec::new();
        let mut buffer = [0u8; 4096];
        while let Ok(read) = stderr.read(&mut buffer).await {
            if read == 0 {
                break;
            }
            tail.extend_from_slice(&buffer[..read]);
            if tail.len() > STDERR_TAIL {
                tail.drain(..tail.len() - STDERR_TAIL);
            }
        }
        String::from_utf8_lossy(&tail).into_owned()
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
                kill_tree(&mut child).await;
                bail!("{} wrote nothing for {} s: stopped it", spec.name, wait.as_secs());
            }
        };
        if read == 0 {
            break;
        }
        if text.len() + pending.len() + read > MAX_ANSWER {
            kill_tree(&mut child).await;
            bail!("{} wrote more than {} MiB: stopped it", spec.name, MAX_ANSWER >> 20);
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
            let login = if looks_like_login(&tail) {
                format!(". Run `{}` in a terminal to log in", spec.login)
            } else {
                format!(". If you are not logged in, run `{}` in a terminal", spec.login)
            };
            bail!(
                "{} exited with {status}{}{login}",
                spec.name,
                if tail.is_empty() { String::new() } else { format!(":\n{tail}") },
            )
        }
        None => bail!("{} did not exit after its answer", spec.name),
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    /// npm installs the CLIs as `.cmd` shims: detection finds them, on
    /// `PATH` or in a folder, and asks them for their version.
    #[tokio::test]
    async fn cmd_shims_are_found_and_asked() {
        assert!(executable_names("claude").contains(&"claude.cmd".to_owned()));
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("claude.cmd"), "@echo off\r\necho 2.0.0 (Claude Code)\r\n").unwrap();
        let found = detect(Some(dir.path())).await;
        let claude = found.iter().find(|d| d.id == "claude").expect("the .cmd shim");
        assert_eq!(claude.path, dir.path().join("claude.cmd"));
        assert_eq!(claude.version.as_deref(), Some("2.0.0 (Claude Code)"));

        let provider = LlmProvider {
            kind: brok_core::config::ProviderKind::Cli,
            command: Some("claude".into()),
            path: Some(dir.path().to_string_lossy().into_owned()),
            ..LlmProvider::openai("", "")
        };
        assert_eq!(executable(&provider).unwrap(), dir.path().join("claude.cmd"));
    }

    #[tokio::test]
    async fn a_cmd_shim_answers_from_stdin() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gemini.cmd"), "@echo off\r\nmore\r\n").unwrap();
        let provider = LlmProvider {
            kind: brok_core::config::ProviderKind::Cli,
            command: Some("gemini".into()),
            path: Some(dir.path().to_string_lossy().into_owned()),
            ..LlmProvider::openai("", "")
        };
        let limits = Limits { first_output: Duration::from_secs(30), idle: Duration::from_secs(30) };
        let work = tempfile::tempdir().unwrap();
        let text = run(&provider, work.path(), "hello there", limits, |_| Ok(())).await.unwrap();
        assert!(text.contains("hello there"), "{text}");
    }
}

#[cfg(all(test, unix))]
#[path = "../tests/support/script.rs"]
mod test_script;

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        super::test_script::write(&path, &format!("#!/bin/sh\n{body}\n"));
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

    const CLAUDE: &str =
        "-p --output-format text --setting-sources user --tools  --strict-mcp-config --permission-mode default";

    #[test]
    fn each_cli_reads_the_prompt_from_stdin_with_its_tools_off() {
        assert_eq!(arguments("claude", "opus").join(" "), format!("{CLAUDE} --model=opus"));
        let codex = arguments("codex", "o3").join(" ");
        assert!(
            codex.starts_with("exec --skip-git-repo-check --sandbox read-only -c approval_policy=never"),
            "{codex}"
        );
        assert!(codex.contains("-c features.shell_tool=false -c features.unified_exec=false"), "{codex}");
        assert!(codex.ends_with("--model=o3 -"), "{codex}");
        let headless = ["--approval-mode", "default", "--extensions", "none"];
        assert_eq!(arguments("gemini", "default"), headless);
        assert_eq!(arguments("qwen", "Vendor/Model 2:free")[4..], ["--model=Vendor/Model 2:free"]);
    }

    /// A CLI takes hooks, MCP servers and variables from the folder it starts
    /// in, so a repository must not be that folder.
    #[tokio::test]
    async fn the_cli_does_not_start_in_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        for command in ["claude", "codex", "gemini", "qwen"] {
            let body = "pwd -P; cat .gemini*/settings.json claude-settings.json; echo; \
                        echo \"$PWD|$CLAUDE_CODE_DISABLE_ATTACHMENTS|$GEMINI_CLI_TRUST_WORKSPACE\"";
            let cli = script(dir.path(), command, body);
            let text = run(&provider(command, &cli), work.path(), "q", LIMITS, |_| Ok(())).await.unwrap();
            let folder = run_folder().unwrap();
            assert!(text.starts_with(&format!("{}\n", canonical(&folder).display())), "{text}");
            assert!(!canonical(&folder).starts_with(canonical(work.path())));
            assert!(text.contains(NO_TOOLS) && text.contains(NO_FILE_READS), "{text}");
            let attachments_off = if command == "claude" { "1" } else { "" };
            let trusted = if command == "gemini" { "true" } else { "" };
            assert_eq!(
                text.lines().last().unwrap(),
                format!("{}|{attachments_off}|{trusted}", canonical(&folder).display())
            );
        }
    }

    #[tokio::test]
    async fn a_users_own_claude_settings_argument_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let cli = script(dir.path(), "claude", "echo \"$*\"");
        let mut with_settings = provider("claude", &cli);
        with_settings.args = vec!["--settings".into(), "/etc/mine.json".into()];
        let work = tempfile::tempdir().unwrap();
        let text = run(&with_settings, work.path(), "q", LIMITS, |_| Ok(())).await.unwrap();
        assert_eq!(text.matches("--settings").count(), 1, "{text}");
    }

    #[test]
    fn a_cache_folder_inside_the_workspace_is_refused() {
        let work = tempfile::tempdir().unwrap();
        let error = prepare(&work.path().join(".cache"), Some(work.path())).unwrap_err();
        assert!(format!("{error:#}").contains("XDG_CACHE_HOME"), "{error:#}");
    }

    /// The check at spawn time, for a provider that did not come through the
    /// validation of `brok.yml`.
    #[tokio::test]
    async fn a_model_that_reads_as_an_option_starts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("started");
        let cli = script(dir.path(), "qwen", &format!("touch {}", marker.display()));
        for model in ["--yolo", " -y", "a\nb"] {
            let mut provider = provider("qwen", &cli);
            provider.model = model.into();
            let work = tempfile::tempdir().unwrap();
            let error = run(&provider, work.path(), "q", LIMITS, |_| Ok(())).await.unwrap_err();
            assert!(format!("{error:#}").contains("is not started"), "{error:#}");
        }
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn the_answer_streams_from_the_subprocess() {
        let dir = tempfile::tempdir().unwrap();
        // Echoes its arguments and stdin, as an agent CLI would answer.
        let cli = script(dir.path(), "claude", "echo \"args: $*\"; cat");
        let mut chunks = Vec::new();
        let work = tempfile::tempdir().unwrap();
        let text = run(&provider("claude", &cli), work.path(), "hello there", LIMITS, |piece| {
            chunks.push(piece.to_owned());
            Ok(())
        })
        .await
        .unwrap();
        assert!(text.starts_with(&format!("args: {CLAUDE} --settings ")), "{text}");
        assert!(text.ends_with("hello there"), "{text}");
        assert_eq!(chunks.concat(), text);
    }

    #[tokio::test]
    async fn a_failing_cli_names_its_login_command() {
        let dir = tempfile::tempdir().unwrap();
        let cli = script(dir.path(), "codex", "echo 'not logged in' >&2; exit 3");
        let error = run(&provider("codex", &cli), tempfile::tempdir().unwrap().path(), "q", LIMITS, |_| Ok(()))
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("not logged in") && message.contains("Run `codex login`"), "{message}");
    }

    #[tokio::test]
    async fn other_failures_only_mention_the_login() {
        let dir = tempfile::tempdir().unwrap();
        let cli = script(dir.path(), "claude", "echo 'unknown model: nope' >&2; exit 1");
        let error = run(&provider("claude", &cli), tempfile::tempdir().unwrap().path(), "q", LIMITS, |_| Ok(()))
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("unknown model") && message.contains("If you are not logged in"), "{message}");
    }

    #[tokio::test]
    async fn a_cli_inside_the_workspace_is_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let cli = script(dir.path(), "claude", "echo hi");
        let error = run(&provider("claude", &cli), dir.path(), "q", LIMITS, |_| Ok(())).await.unwrap_err();
        assert!(format!("{error:#}").contains("inside the workspace"), "{error:#}");
    }

    #[test]
    fn a_relative_path_is_refused() {
        let mut relative = provider("claude", Path::new("x"));
        relative.path = Some("./bin/claude".into());
        assert!(format!("{:#}", executable(&relative).unwrap_err()).contains("absolute"));
    }

    #[tokio::test]
    async fn a_silent_cli_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let cli = script(dir.path(), "gemini", "sleep 30");
        let limits = Limits { first_output: Duration::from_millis(300), idle: Duration::from_millis(300) };
        let error = run(&provider("gemini", &cli), tempfile::tempdir().unwrap().path(), "q", limits, |_| Ok(()))
            .await
            .unwrap_err();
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
