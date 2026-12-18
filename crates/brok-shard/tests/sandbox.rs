//! A shard started in its OS sandbox (ADR 0030): what it declares works, and
//! what it does not fails with "permission denied", proved with real processes.
//!
//! This program is the shard. Started as `<this program> --try <operation>...`
//! it performs the operations and prints how each went; `brok __shard` is this
//! program too (`os_sandbox::main`). `harness = false`, as libtest refuses the
//! flags. Tests that need Landlock say why they were skipped where the kernel
//! has none, and fail on a GitHub runner, which has it.

use std::ffi::OsString;
use std::net::{TcpListener, TcpStream};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output};
use std::time::Duration;

use brok_core::activity::ActivityLog;
use brok_core::resources::ShardSandbox;
use brok_sdk::ShardManifest;
use brok_sdk::transport::Endpoint;
use brok_shard::launch::Launch;
use brok_shard::os_sandbox::{self, Inputs, Setup, Support};
use brok_shard::{InstalledShard, LaunchSpec, SandboxEnv, supervise};
use tokio_util::sync::CancellationToken;

const TRY: &str = "--try";
const AS_RUNTIME: &str = "--as-runtime";

type Test = fn(&Landlock);

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args.first() {
        Some(arg) if arg == os_sandbox::COMMAND => return os_sandbox::main(args[1..].to_vec()),
        Some(arg) if arg == TRY => return act(&args[1..]),
        Some(arg) if arg == AS_RUNTIME => return act_as_runtime(&args[1..]),
        _ => {}
    }

    let support = Support::detect();
    let landlock = Landlock { support };
    let tests: [(&str, Test); 7] = [
        ("files_are_limited_to_what_the_manifest_declares", files_are_limited),
        ("a_shard_cannot_run_what_it_may_only_write_or_read", nothing_declared_is_run),
        ("tcp_is_denied_without_network_and_allowed_with_it", tcp),
        ("a_policy_that_cannot_apply_says_why_and_does_not_run_the_shard", failure_is_reported),
        ("the_supervisor_runs_a_shard_in_its_sandbox", supervised),
        ("strict_does_not_start_a_shard_the_system_cannot_limit", strict_refuses),
        ("auto_starts_the_shard_unlimited_where_the_system_cannot", auto_falls_back),
    ];
    let mut failed = 0;
    for (name, test) in tests {
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| test(&landlock)));
        println!("test {name} ... {}", if outcome.is_ok() { "ok" } else { "FAILED" });
        failed += usize::from(outcome.is_err());
    }
    println!("\n{} passed; {failed} failed", tests.len() - failed);
    ExitCode::from(u8::from(failed > 0))
}

struct Landlock {
    support: Support,
}

impl Landlock {
    /// The ABI, or `None` with a message: a test that needs Landlock is skipped
    /// where the kernel has none, but not on a GitHub runner.
    fn need(&self, abi: u8, what: &str) -> Option<u8> {
        match self.support.abi() {
            Some(have) if have >= abi => Some(have),
            have => {
                assert!(
                    std::env::var_os("GITHUB_ACTIONS").is_none() || !cfg!(target_os = "linux"),
                    "a GitHub Linux runner has Landlock ABI {abi}: {have:?} {:?}",
                    self.support
                );
                eprintln!("  skipped ({what}): needs Landlock ABI {abi}, this system has {:?}", self.support);
                None
            }
        }
    }
}

/// `--try <op> <path>...`: prints `<op> <path>: ok` or the kind of error.
fn act(args: &[OsString]) -> ExitCode {
    let mut args = args.iter();
    while let Some(op) = args.next() {
        let Some(target) = args.next() else { return ExitCode::from(2) };
        let path = Path::new(target);
        let op = op.to_string_lossy();
        let result: std::io::Result<()> = match op.as_ref() {
            "read" => std::fs::read(path).map(drop),
            "list" => std::fs::read_dir(path).map(drop),
            "create" => std::fs::write(path, "x"),
            "append" => std::fs::OpenOptions::new().append(true).open(path).map(drop),
            "truncate" => std::fs::OpenOptions::new().write(true).truncate(true).open(path).map(drop),
            "remove" => std::fs::remove_file(path),
            "mkdir" => std::fs::create_dir(path),
            "run" => Command::new(path).spawn().map(drop),
            "connect" => TcpStream::connect(target.to_string_lossy().as_ref()).map(drop),
            _ => return ExitCode::from(2),
        };
        match result {
            Ok(()) => println!("{op} {}: ok", path.display()),
            Err(e) => println!("{op} {}: {:?}", path.display(), e.kind()),
        }
    }
    ExitCode::SUCCESS
}

/// As the runtime of a shard: `--as-runtime <file> <operation>...` is `--try`
/// with the file the runtime was given dropped.
fn act_as_runtime(args: &[OsString]) -> ExitCode {
    let tmp = std::env::var("TMPDIR").unwrap_or_default();
    println!("TMPDIR={tmp}");
    let mut ops: Vec<OsString> = args.iter().skip(1).cloned().collect();
    ops.push("create".into());
    ops.push(Path::new(&tmp).join("scratch.txt").into());
    act(&ops)
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    shard: PathBuf,
    outside: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let (root, shard, outside) = (base.join("ws"), base.join("shard"), base.join("outside"));
        for folder in ["allowed", "out", "other"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::create_dir_all(shard.join("bin")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("allowed/hello.txt"), "hi").unwrap();
        std::fs::write(root.join("out/data.txt"), "data").unwrap();
        std::fs::write(root.join("other/private.txt"), "private").unwrap();
        std::fs::write(root.join("top.txt"), "top").unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        std::fs::write(shard.join("bin/own.txt"), "mine").unwrap();
        Self { _dir: dir, root, shard, outside }
    }

    fn manifest(&self, network: bool) -> ShardManifest {
        let json = serde_json::json!({
            "name": "demo-shard", "version": "0.1.0", "entrypoint": "bin/demo",
            "permissions": { "filesystem": { "read": ["allowed"], "write": ["out"] }, "network": network },
        });
        ShardManifest::from_json(&json.to_string()).unwrap()
    }

    fn policy(&self, manifest: &ShardManifest) -> os_sandbox::Policy {
        // This program is what the sandbox runs, as a runtime is.
        let exe = std::env::current_exe().unwrap();
        let plan = os_sandbox::build_policy(&Inputs {
            manifest,
            shard_dir: &self.shard,
            workspace_root: &self.root,
            endpoint: "/nonexistent/brok.sock",
            scratch: &self.root.parent().unwrap().join("scratch"),
            runtime: Some(&exe),
            path: None,
            extra_read: Vec::new(),
            home: None,
        });
        assert!(plan.notes.is_empty(), "{:?}", plan.notes);
        plan.policy
    }

    /// Runs `--try <ops>` of this program in the sandbox of `policy`.
    fn run(&self, policy: &os_sandbox::Policy, ops: &[&str]) -> (Output, PathBuf) {
        let exe = std::env::current_exe().unwrap();
        let report = self.root.parent().unwrap().join("report");
        let mut args: Vec<OsString> = vec![TRY.into()];
        args.extend(ops.iter().map(OsString::from));
        let launch = Launch { program: exe.clone(), args };
        let wrapped = os_sandbox::wrap(&launch, &exe, &report, policy);
        let output = Command::new(wrapped.program)
            .args(wrapped.args)
            .current_dir(&self.root)
            .env(os_sandbox::GUARD, &report)
            .output()
            .unwrap();
        (output, report)
    }

    fn path(&self, relative: &str) -> String {
        self.root.join(relative).display().to_string()
    }
}

/// The result lines: `read /x: ok`.
fn lines(output: &Output) -> Vec<String> {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).lines().map(str::to_owned).collect()
}

fn assert_outcomes(lines: &[String], expected: &[(&str, &str)]) {
    assert_eq!(lines.len(), expected.len(), "{lines:#?}");
    for (line, (what, outcome)) in lines.iter().zip(expected) {
        assert!(line.starts_with(what) && line.ends_with(&format!(": {outcome}")), "{line} (wanted {what}: {outcome})");
    }
}

fn files_are_limited(landlock: &Landlock) {
    let Some(_) = landlock.need(3, "file limits") else { return };
    let f = Fixture::new();
    let policy = f.policy(&f.manifest(true));
    let (hello, data) = (f.path("allowed/hello.txt"), f.path("out/data.txt"));
    let new_in_out = f.path("out/new.txt");
    let (private, top, new_top) = (f.path("other/private.txt"), f.path("top.txt"), f.path("created.txt"));
    let secret = f.outside.join("secret.txt").display().to_string();
    let outside_new = f.outside.join("planted.txt").display().to_string();
    let own = f.shard.join("bin/own.txt").display().to_string();
    let hello_new = f.path("allowed/planted.txt");
    let (_, listed) = ("", f.path("other"));

    let ops = [
        "read",
        &hello, // declared to read
        "read",
        &data, // a write path is readable
        "read",
        &own, // its own folder
        "read",
        "/usr/bin/env", // system
        "create",
        &new_in_out, // declared to write
        "truncate",
        &data,
        "remove",
        &new_in_out,
        "read",
        &private, // in the workspace, not declared
        "read",
        &top,
        "list",
        &listed,
        "create",
        &new_top,
        "mkdir",
        &f.path("newdir"),
        "read",
        &secret, // outside everything
        "create",
        &outside_new,
        "create",
        &hello_new, // declared to read only
        "truncate",
        &hello,
        "remove",
        &hello,
        "create",
        &own, // its own folder is not writable
    ];
    let (output, _) = f.run(&policy, &ops);
    let denied = "PermissionDenied";
    assert_outcomes(
        &lines(&output),
        &[
            ("read", "ok"),
            ("read", "ok"),
            ("read", "ok"),
            ("read", "ok"),
            ("create", "ok"),
            ("truncate", "ok"),
            ("remove", "ok"),
            ("read", denied),
            ("read", denied),
            ("list", denied),
            ("create", denied),
            ("mkdir", denied),
            ("read", denied),
            ("create", denied),
            ("create", denied),
            ("truncate", denied),
            ("remove", denied),
            ("create", denied),
        ],
    );
    assert!(!f.outside.join("planted.txt").exists() && f.root.join("allowed/hello.txt").exists());
    assert_eq!(std::fs::read_to_string(&hello).unwrap(), "hi", "not truncated");
}

fn nothing_declared_is_run(landlock: &Landlock) {
    let Some(_) = landlock.need(3, "no execute outside the shard's own folder") else { return };
    let f = Fixture::new();
    let exe = std::env::current_exe().unwrap();
    // A program written where the shard may write is not one it may run.
    std::fs::copy(&exe, f.root.join("out/prog")).unwrap();
    std::fs::copy(&exe, f.root.join("allowed/prog")).unwrap();
    let policy = f.policy(&f.manifest(true));
    let ops = ["run", &f.path("out/prog"), "run", &f.path("allowed/prog")];
    let (output, _) = f.run(&policy, &ops);
    assert_outcomes(&lines(&output), &[("run", "PermissionDenied"), ("run", "PermissionDenied")]);
}

fn tcp(landlock: &Landlock) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let f = Fixture::new();
    let connect = ["connect", address.as_str()];
    // With `network: true` TCP is not limited: it works on any kernel with Landlock.
    if landlock.need(3, "connecting under a policy").is_some() {
        let (output, _) = f.run(&f.policy(&f.manifest(true)), &connect);
        assert_outcomes(&lines(&output), &[("connect", "ok")]);
    }
    let Some(_) = landlock.need(4, "TCP limits") else { return };
    let (output, _) = f.run(&f.policy(&f.manifest(false)), &connect);
    assert_outcomes(&lines(&output), &[("connect", "PermissionDenied")]);
}

fn failure_is_reported(landlock: &Landlock) {
    let Some(_) = landlock.need(1, "reporting") else { return };
    let f = Fixture::new();
    let policy = f.policy(&f.manifest(true));
    let exe = std::env::current_exe().unwrap();
    let report = f.root.parent().unwrap().join("report");
    let launch = Launch { program: f.shard.join("no-such-program"), args: Vec::new() };
    let wrapped = os_sandbox::wrap(&launch, &exe, &report, &policy);
    let output = Command::new(wrapped.program).args(wrapped.args).env(os_sandbox::GUARD, &report).output().unwrap();
    assert_eq!(output.status.code(), Some(126), "{output:?}");
    let reason = std::fs::read_to_string(&report).unwrap();
    assert!(reason.contains("cannot start") && reason.contains("no-such-program"), "{reason}");

    // Without the guard it is not a way to run a program.
    let output = Command::new(&exe).args([os_sandbox::COMMAND, "x"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
}

fn runtime_name() -> String {
    std::env::current_exe().unwrap().file_stem().unwrap().to_string_lossy().into_owned()
}

/// Installs the shard by hand (a script run by this program) and supervises it.
/// Returns what the shard printed and the workspace.
fn supervised_run(mode: ShardSandbox, support: Support) -> (String, Fixture) {
    let f = Fixture::new();
    std::fs::write(f.shard.join("shard.json"), f.manifest(false).to_json_pretty()).unwrap();
    std::fs::write(f.shard.join("bin/demo"), "a script").unwrap();
    let manifest = f.manifest(false);
    let shard = InstalledShard {
        manifest: manifest.clone(),
        dir: f.shard.clone(),
        lock: None,
        secrets: Vec::new(),
        runtime: vec![runtime_name(), AS_RUNTIME.to_owned()],
        global: false,
    };
    let path = std::env::join_paths([std::env::current_exe().unwrap().parent().unwrap()]).unwrap();
    let source = [(OsString::from("PATH"), path)];
    let env = SandboxEnv::from_vars(&manifest, &f.root, &Endpoint::new("unused"), "token", source);
    let log_dir = f.root.parent().unwrap().join("logs");
    std::fs::create_dir_all(&log_dir).unwrap();
    let sandbox = Setup {
        mode,
        support,
        helper: std::env::current_exe().unwrap(),
        scratch_root: f.root.parent().unwrap().join("shard-tmp"),
        endpoint: "unused".into(),
    };
    let spec = LaunchSpec {
        shard,
        env,
        cwd: f.root.clone(),
        log_dir: log_dir.clone(),
        activity: ActivityLog::off(),
        sandbox: Some(sandbox),
        metrics: brok_core::metrics::Recorder::off(),
        telemetry: None,
    };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let done = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(60), supervise(spec, CancellationToken::new())).await
    });
    assert!(done.is_ok(), "the shard was not given up on");
    // The output is forwarded by tasks of the runtime, which only run while it
    // is driven: let them finish.
    runtime.block_on(async { tokio::time::sleep(Duration::from_millis(500)).await });
    (std::fs::read_to_string(log_dir.join("demo-shard.log")).unwrap_or_default(), f)
}

/// The operations of the supervised shard: `--as-runtime <file> <ops>` comes
/// from the `args` of the manifest, so they are given by the entrypoint name.
fn supervised(landlock: &Landlock) {
    let Some(_) = landlock.need(3, "a supervised shard") else { return };
    let (log, f) = supervised_run(ShardSandbox::Auto, landlock.support.clone());
    // The runtime wrote only its scratch file; reading is not tried, as it has no
    // operations beyond that, so the scratch folder is the proof it runs at all.
    let tmp = log.lines().find_map(|line| line.strip_prefix("TMPDIR=")).unwrap_or_default().to_owned();
    assert!(tmp.ends_with("shard-tmp/demo-shard"), "TMPDIR was not the shard's own folder: {log}");
    assert!(log.contains("scratch.txt: ok"), "the shard could not write its own folder: {log}");
    assert!(Path::new(&tmp).join("scratch.txt").is_file());
    drop(f);
}

fn strict_refuses(_: &Landlock) {
    let missing = Support::Missing { reason: "kernel 5.4.0 is older than 5.13".into() };
    let (log, f) = supervised_run(ShardSandbox::Strict, missing);
    assert!(log.is_empty(), "the shard ran: {log}");
    assert!(!f.root.parent().unwrap().join("shard-tmp").exists(), "nothing was prepared for it");
}

fn auto_falls_back(_: &Landlock) {
    let missing = Support::Missing { reason: "kernel 5.4.0 is older than 5.13".into() };
    let (log, _f) = supervised_run(ShardSandbox::Auto, missing);
    // It ran as before: with the environment it was given, in no sandbox.
    assert!(log.contains("scratch.txt"), "the shard did not run: {log}");
}
