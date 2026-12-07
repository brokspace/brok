//! Running one step: no shell, a time limit that ends the whole process
//! tree, and the end of its output with secrets masked.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use process_wrap::std::{ChildWrapper, CommandWrap};
use serde::Serialize;

use crate::validation::ValidationStep;
use crate::verify::Confinement;

/// How much of the end of a step's output is kept.
const OUTPUT_LIMIT: usize = 16 * 1024;
const POLL: Duration = Duration::from_millis(20);
/// A process the step left running may hold its output open: wait this long
/// for the rest of it, then go on.
const DRAIN: Duration = Duration::from_secs(2);

/// What happened to a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// Exit code 0.
    Passed,
    /// Another exit code, or the time limit.
    Failed,
    /// No changed path matches it.
    Skipped,
    /// The program cannot be started.
    Unavailable,
    /// Not approved, or interrupted.
    NotRun,
}

/// A step and its result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepResult {
    /// Name of the step.
    pub name: String,
    /// Whether the overall result depends on it.
    pub required: bool,
    /// What happened.
    pub status: StepStatus,
    /// Exit code, when it ended by itself.
    pub exit_code: Option<i32>,
    /// Whether the time limit ended it.
    pub timed_out: bool,
    /// How long it ran.
    pub duration: Duration,
    /// The end of what it printed, secrets masked; or why it could not start.
    pub output: String,
    /// What was limited, when it is worth saying.
    pub confinement: Option<Confinement>,
    /// Not run because the confinement asked for could not be applied.
    pub refused: bool,
}

/// A program that confines a step and then runs it. It is started in the
/// step's place, with `args`, then the step's program and its arguments.
#[derive(Debug, Clone)]
pub struct Wrapper {
    /// The program to start.
    pub program: PathBuf,
    /// Its own arguments, before the step's.
    pub args: Vec<OsString>,
    /// Variables added to its environment.
    pub env: Vec<(OsString, OsString)>,
    /// A file it writes the reason to when it could not start the step. The
    /// step is then `unavailable`.
    pub setup_error: PathBuf,
}

impl StepResult {
    /// A step that no changed path matches.
    pub fn skipped(step: &ValidationStep) -> Self {
        Self { status: StepStatus::Skipped, ..Self::not_run(step) }
    }

    /// A step that did not run.
    pub fn not_run(step: &ValidationStep) -> Self {
        Self {
            name: step.name.clone(),
            required: step.required,
            status: StepStatus::NotRun,
            exit_code: None,
            timed_out: false,
            duration: Duration::ZERO,
            output: String::new(),
            confinement: None,
            refused: false,
        }
    }
}

/// Runs `step` in `root` and waits for it. Setting `cancel` ends it. The
/// caller must have the user's approval.
pub fn run_step(root: &Path, step: &ValidationStep, cancel: &AtomicBool) -> StepResult {
    run_step_with(root, step, None, cancel)
}

/// As [`run_step`], started by `wrapper` when there is one. A WebAssembly
/// module needs one: without it the step is `unavailable`.
pub fn run_step_with(root: &Path, step: &ValidationStep, wrapper: Option<&Wrapper>, cancel: &AtomicBool) -> StepResult {
    let mut result = StepResult::not_run(step);
    if cancel.load(Ordering::Relaxed) {
        return result;
    }
    let started = Instant::now();
    let mut child = match spawn(root, step, wrapper) {
        Ok(child) => child,
        Err(reason) => {
            result.status = StepStatus::Unavailable;
            result.output = reason;
            return result;
        }
    };

    let tail = Arc::new(Mutex::new(Vec::new()));
    let (done, drained) = mpsc::channel();
    let mut readers = 0;
    if let Some(stdout) = child.stdout().take() {
        collect(stdout, tail.clone(), done.clone());
        readers += 1;
    }
    if let Some(stderr) = child.stderr().take() {
        collect(stderr, tail.clone(), done);
        readers += 1;
    }

    let limit = Duration::from_secs(step.timeout_secs);
    // The program itself is watched, not what it started: a server it leaves
    // behind does not keep the step open.
    let ended: Option<ExitStatus> = loop {
        match child.inner_mut().try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if cancel.load(Ordering::Relaxed) => break None,
            Ok(None) if started.elapsed() >= limit => {
                result.timed_out = true;
                break None;
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(_) => break None,
        }
    };
    if ended.is_none() {
        // The whole process group, or job on Windows.
        let _ = child.start_kill();
        let _ = child.inner_mut().wait();
    }
    result.duration = started.elapsed();

    let setup = wrapper.and_then(|wrapper| std::fs::read(&wrapper.setup_error).ok()).unwrap_or_default();
    if !setup.is_empty() {
        result.status = StepStatus::Unavailable;
        result.output = crate::memory::mask_secrets(&String::from_utf8_lossy(&setup));
        return result;
    }

    let deadline = Instant::now() + DRAIN;
    for _ in 0..readers {
        if drained.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_err() {
            break;
        }
    }
    let bytes = tail.lock().map(|tail| tail.clone()).unwrap_or_default();
    result.output = crate::memory::mask_secrets(&String::from_utf8_lossy(&bytes));

    result.exit_code = ended.and_then(|status| status.code());
    result.status = match ended {
        Some(status) if status.success() => StepStatus::Passed,
        Some(_) => StepStatus::Failed,
        None if result.timed_out => StepStatus::Failed,
        None => StepStatus::NotRun,
    };
    result
}

fn spawn(root: &Path, step: &ValidationStep, wrapper: Option<&Wrapper>) -> Result<Box<dyn ChildWrapper>, String> {
    // A module is a file of its own, never looked up on `PATH`.
    let program = if step.is_wasm() {
        Some(root.join(&step.command)).filter(|path| path.is_file())
    } else {
        find_program(root, &step.command)
    };
    let program = program.ok_or_else(|| format!("`{}` was not found", step.command))?;
    let mut command = match wrapper {
        Some(wrapper) => {
            let mut command = Command::new(&wrapper.program);
            command.args(&wrapper.args).arg(program).envs(wrapper.env.iter().map(|(key, value)| (key, value)));
            command
        }
        None if step.is_wasm() => {
            return Err(format!("`{}` is a WebAssembly module and there is no runtime for it", step.command));
        }
        None => Command::new(program),
    };
    command.args(&step.args).current_dir(root).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut wrapped = CommandWrap::from(command);
    #[cfg(unix)]
    wrapped.wrap(process_wrap::std::ProcessGroup::leader());
    #[cfg(windows)]
    wrapped.wrap(process_wrap::std::JobObject);
    wrapped.spawn().map_err(|e| format!("cannot start `{}`: {e}", step.command))
}

/// Keeps the last [`OUTPUT_LIMIT`] bytes read from `source`.
fn collect(mut source: impl Read + Send + 'static, tail: Arc<Mutex<Vec<u8>>>, done: mpsc::Sender<()>) {
    std::thread::spawn(move || {
        let mut buffer = [0; 8192];
        while let Ok(read @ 1..) = source.read(&mut buffer) {
            let Ok(mut tail) = tail.lock() else { break };
            tail.extend_from_slice(&buffer[..read]);
            let excess = tail.len().saturating_sub(OUTPUT_LIMIT);
            tail.drain(..excess);
        }
        let _ = done.send(());
    });
}

/// A command with a folder in it is a file, relative to the workspace.
#[cfg(not(windows))]
fn find_program(root: &Path, command: &str) -> Option<PathBuf> {
    if command.contains('/') {
        let path = root.join(command);
        return path.is_file().then_some(path);
    }
    // A bare name is looked up on `PATH` when it starts.
    Some(PathBuf::from(command))
}

/// Windows finds only `.exe` files by itself, and tools such as `npm` are
/// `.cmd` files. Only absolute `PATH` entries are searched, so a repository
/// cannot stand in for a program by containing a file of its name.
#[cfg(windows)]
fn find_program(root: &Path, command: &str) -> Option<PathBuf> {
    let with_extensions = |base: PathBuf| {
        if base.extension().is_some() && base.is_file() {
            return Some(base);
        }
        ["exe", "cmd", "bat", "com"].iter().find_map(|extension| {
            let mut name = base.clone().into_os_string();
            name.push(".");
            name.push(extension);
            Some(PathBuf::from(name)).filter(|path| path.is_file())
        })
    };
    if command.contains(['/', '\\']) {
        return with_extensions(root.join(command));
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).filter(|dir| dir.is_absolute()).find_map(|dir| with_extensions(dir.join(command)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A step running a script in the platform's shell, in a temporary
    /// workspace.
    fn script(root: &Path, body: &str, timeout_secs: u64) -> ValidationStep {
        let (command, args) = if cfg!(windows) {
            std::fs::write(root.join("step.cmd"), format!("@echo off\r\n{body}\r\n")).unwrap();
            ("./step.cmd", Vec::new())
        } else {
            std::fs::write(root.join("step.sh"), body).unwrap();
            ("sh", vec!["step.sh".to_owned()])
        };
        ValidationStep {
            name: "step".into(),
            command: command.into(),
            args,
            paths: Vec::new(),
            timeout_secs,
            required: true,
        }
    }

    fn run(root: &Path, step: &ValidationStep) -> StepResult {
        run_step(root, step, &AtomicBool::new(false))
    }

    #[test]
    fn exit_codes_and_output_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let passed = run(dir.path(), &script(dir.path(), "echo all good", 30));
        assert_eq!((passed.status, passed.exit_code), (StepStatus::Passed, Some(0)), "{}", passed.output);
        assert!(passed.output.contains("all good"));

        let body = if cfg!(windows) { "echo broken 1>&2\r\nexit /b 7" } else { "echo broken >&2; exit 7" };
        let failed = run(dir.path(), &script(dir.path(), body, 30));
        assert_eq!((failed.status, failed.exit_code), (StepStatus::Failed, Some(7)));
        assert!(failed.output.contains("broken"), "{}", failed.output);
    }

    #[test]
    fn only_the_end_of_long_output_is_kept_and_secrets_are_masked() {
        let dir = tempfile::tempdir().unwrap();
        let body = if cfg!(windows) {
            "for /l %%i in (1,1,3000) do @echo line %%i of the output\r\necho api_key=abcdefghijklmnop1234"
        } else {
            "i=0; while [ $i -lt 3000 ]; do i=$((i+1)); echo line $i of the output; done; echo api_key=abcdefghijklmnop1234"
        };
        let result = run(dir.path(), &script(dir.path(), body, 120));
        assert!(result.output.len() <= OUTPUT_LIMIT + 16);
        assert!(result.output.contains("line 3000 ") && !result.output.contains("line 1 of"));
        assert!(!result.output.contains("abcdefghijklmnop1234"), "{}", result.output);
    }

    #[test]
    fn a_missing_program_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        for command in ["brok-no-such-program", "./no/such/script"] {
            let mut step = script(dir.path(), "echo", 30);
            step.command = command.into();
            let result = run(dir.path(), &step);
            assert_eq!(result.status, StepStatus::Unavailable, "{command}: {}", result.output);
            assert!(result.output.contains(command));
        }
    }

    /// A script that starts a child which writes `marker` a few seconds
    /// later, and then does not end.
    fn tree(root: &Path, timeout_secs: u64) -> ValidationStep {
        let body = if cfg!(windows) {
            std::fs::write(root.join("child.cmd"), "@ping -n 5 127.0.0.1 >nul\r\n@echo x> marker\r\n").unwrap();
            "start /b cmd /c child.cmd\r\nping -n 60 127.0.0.1 >nul"
        } else {
            "(sleep 4; echo x > marker) &\nsleep 60"
        };
        script(root, body, timeout_secs)
    }

    #[test]
    fn the_time_limit_ends_what_the_step_started_too() {
        let dir = tempfile::tempdir().unwrap();
        let result = run(dir.path(), &tree(dir.path(), 1));
        assert_eq!(result.status, StepStatus::Failed);
        assert!(result.timed_out);
        assert!(result.duration < Duration::from_secs(30));
        std::thread::sleep(Duration::from_secs(7));
        assert!(!dir.path().join("marker").exists(), "the child outlived the step");
    }

    #[test]
    fn cancelling_ends_the_step_as_not_run() {
        let dir = tempfile::tempdir().unwrap();
        let step = tree(dir.path(), 60);
        let cancel = Arc::new(AtomicBool::new(false));
        let setter = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            setter.store(true, Ordering::Relaxed);
        });
        let result = run_step(dir.path(), &step, &cancel);
        assert_eq!((result.status, result.timed_out), (StepStatus::NotRun, false));
        assert!(result.duration < Duration::from_secs(30));
    }

    #[test]
    fn a_module_is_never_started_as_a_program() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("check.wasm"), "#!/bin/sh\necho ran natively\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(dir.path().join("check.wasm"), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut step = script(dir.path(), "echo", 30);
        for command in ["./check.wasm", "check.wasm"] {
            step.command = command.into();
            let result = run(dir.path(), &step);
            assert_eq!(result.status, StepStatus::Unavailable, "{}", result.output);
            assert!(result.output.contains("WebAssembly"), "{}", result.output);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_process_left_running_does_not_keep_the_step_open() {
        let dir = tempfile::tempdir().unwrap();
        let result = run(dir.path(), &script(dir.path(), "sleep 20 &\necho started", 60));
        assert_eq!(result.status, StepStatus::Passed);
        assert!(result.output.contains("started"));
        assert!(result.duration < Duration::from_secs(10));
    }
}
