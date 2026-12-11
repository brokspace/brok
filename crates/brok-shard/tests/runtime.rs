//! A shard that a `runtime` runs: installed, approved and started, on every
//! system, with no Python or Node.
//!
//! This program is its own runtime. Started as `<this program> --as-runtime
//! <file> <args>` it stands for an interpreter: it records what it was given in
//! `<file>.ran` and exits, so the test sees exactly what brok started. The
//! other mode runs the tests (`harness = false`: libtest would refuse the flag).

use std::ffi::OsString;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use brok_core::WorkspacePaths;
use brok_core::activity::ActivityLog;
use brok_core::trust::Trust;
use brok_sdk::ShardManifest;
use brok_sdk::transport::Endpoint;
use brok_shard::{
    Consent, InstallMethod, InstallOptions, InstallSource, InstalledShard, LaunchSpec, Registry, SandboxEnv, install,
    supervise,
};
use tokio_util::sync::CancellationToken;

const AS_RUNTIME: &str = "--as-runtime";

/// A test: it gets the Tokio runtime to run its async body on.
type Test = fn(&tokio::runtime::Runtime);

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == AS_RUNTIME) {
        std::process::exit(act_as_runtime(&args[1..]));
    }

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a tokio runtime");
    let tests: [(&str, Test); 5] = [
        ("a_script_installs_without_an_exe_and_the_approval_names_the_runtime", |rt| rt.block_on(installs_a_script())),
        ("a_build_artifact_is_copied_as_written", |rt| rt.block_on(builds_a_script())),
        ("a_change_of_runtime_needs_a_new_approval", |rt| rt.block_on(runtime_is_pinned_by_the_approval())),
        ("the_runtime_runs_the_installed_file_with_the_args", |rt| rt.block_on(runs_through_the_runtime())),
        ("a_missing_runtime_stops_the_shard_with_a_reason", |rt| rt.block_on(a_missing_runtime_is_reported())),
    ];
    let mut failed = 0;
    for (name, test) in tests {
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| test(&runtime)));
        println!("test {name} ... {}", if outcome.is_ok() { "ok" } else { "FAILED" });
        failed += usize::from(outcome.is_err());
    }
    println!("\n{} passed; {failed} failed", tests.len() - failed);
    std::process::exit(i32::from(failed > 0));
}

/// What a runtime does here: `--as-runtime <file> <args...>` writes the file's
/// path, the arguments, the working directory and the shard name to
/// `<file>.ran`; `--as-runtime --write <file>` is a build that writes `<file>`.
fn act_as_runtime(args: &[OsString]) -> i32 {
    if args.first().is_some_and(|arg| arg == "--write") {
        let Some(file) = args.get(1) else { return 2 };
        return i32::from(std::fs::write(file, "built\n").is_err());
    }
    let Some(file) = args.first() else { return 2 };
    let mut lines = vec![file.to_string_lossy().into_owned()];
    lines.extend(args[1..].iter().map(|arg| format!("arg:{}", arg.to_string_lossy())));
    lines.push(format!("cwd:{}", std::env::current_dir().unwrap_or_default().display()));
    lines.push(format!("shard:{}", std::env::var("BROK_SHARD_NAME").unwrap_or_default()));
    let mut ran = file.clone();
    ran.push(".ran");
    i32::from(std::fs::write(ran, lines.join("\n")).is_err())
}

/// The name this program is started by on `PATH`: no extension, so the same
/// `runtime` works on every system.
fn runtime_name() -> String {
    let exe = std::env::current_exe().unwrap();
    exe.file_stem().unwrap().to_string_lossy().into_owned()
}

/// The folder the runtime is in, as the `PATH` a shard is given.
fn runtime_path() -> OsString {
    std::env::join_paths([std::env::current_exe().unwrap().parent().unwrap()]).unwrap()
}

/// A shard that `runtime` runs. Its entrypoint has no extension, as a shell
/// script has, which is what Windows would turn into `.exe`.
fn make_shard(dir: &Path, runtime: &[&str], extra: serde_json::Value) {
    let mut manifest = serde_json::json!({
        "name": "demo-shard",
        "version": "0.1.0",
        "entrypoint": "bin/demo",
        "runtime": runtime,
        "args": ["--fast", "two"],
        "subscribes_to": ["file:changed"],
    });
    for (key, value) in extra.as_object().into_iter().flatten() {
        manifest[key] = value.clone();
    }
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(dir.join("shard.json"), manifest.to_string()).unwrap();
}

/// Approves, and keeps the text it was shown.
#[derive(Default)]
struct Shown(Mutex<Vec<String>>);

impl Consent for Shown {
    fn approve(&self, _: &ShardManifest, report: &[String]) -> bool {
        *self.0.lock().unwrap() = report.to_vec();
        true
    }
}

async fn install_from(src: &Path, ws: &Path, shown: &Shown) -> brok_shard::InstallOutcome {
    let registry = Registry::new(&WorkspacePaths::new(ws));
    let source = InstallSource::Local(src.to_path_buf());
    install(&registry, source, InstallOptions::default(), shown, &|_| {}).await.unwrap()
}

async fn installs_a_script() {
    let (ws, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    make_shard(src.path(), &["python3"], serde_json::json!({}));
    std::fs::write(src.path().join("bin/demo"), b"print('demo')\n").unwrap();

    let shown = Shown::default();
    let outcome = install_from(src.path(), ws.path(), &shown).await;
    assert_eq!(outcome.method, InstallMethod::Prebuilt);
    let shard = outcome.shard;
    assert_eq!(shard.runtime, ["python3"]);
    // The file is where the manifest says, on every system: no `.exe`.
    assert_eq!(shard.executable(), Some(shard.dir.join("bin/demo")));
    assert!(shard.is_runnable());
    assert_eq!(std::fs::read(shard.dir.join("bin/demo")).unwrap(), b"print('demo')\n");

    // What the user approves names the runtime.
    let report = shown.0.lock().unwrap().join("\n");
    assert!(report.contains("runs with:       python3 <entrypoint> (no shell)"), "{report}");
    assert!(shard.capability_report().iter().any(|line| line.contains("runs with:       python3")));
    // The lock and the registry remember it: the next start reads it again.
    let listed = Registry::new(&WorkspacePaths::new(ws.path())).get("demo-shard").unwrap().unwrap();
    assert_eq!(listed.runtime, ["python3"]);
    assert!(listed.is_runnable());

    // A manifest without one is a program, as it always was: this one has no
    // file with the `.exe` that Windows adds, so it is not even installable there.
    let (ws, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    make_shard(src.path(), &[], serde_json::json!({}));
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(src.path().join("shard.json")).unwrap()).unwrap();
    manifest["runtime"] = "native".into();
    std::fs::write(src.path().join("shard.json"), manifest.to_string()).unwrap();
    let name = if cfg!(windows) { "bin/demo.exe" } else { "bin/demo" };
    std::fs::write(src.path().join(name), b"program").unwrap();
    let outcome = install_from(src.path(), ws.path(), &Shown::default()).await;
    assert!(outcome.shard.runtime.is_empty());
    assert_eq!(outcome.shard.executable(), Some(outcome.shard.dir.join(name)));
}

async fn builds_a_script() {
    let (ws, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let build = serde_json::json!({
        // `build.command` is a program and its arguments, run in the repository.
        "build": { "command": [std::env::current_exe().unwrap(), AS_RUNTIME, "--write", "dist/demo"], "artifact": "dist/demo" }
    });
    make_shard(src.path(), &["node"], build);
    std::fs::create_dir_all(src.path().join("dist")).unwrap();

    let outcome = install_from(src.path(), ws.path(), &Shown::default()).await;
    assert_eq!(outcome.method, InstallMethod::Build);
    // `dist/demo` has no extension, and a runtime reads it as it is.
    assert_eq!(std::fs::read_to_string(outcome.shard.dir.join("bin/demo")).unwrap(), "built\n");
    assert!(outcome.shard.is_runnable());
}

async fn runtime_is_pinned_by_the_approval() {
    let (ws, src, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    make_shard(src.path(), &["python3"], serde_json::json!({}));
    std::fs::write(src.path().join("bin/demo"), b"print('demo')\n").unwrap();
    let shard = install_from(src.path(), ws.path(), &Shown::default()).await.shard;
    let program = shard.executable().unwrap();

    let trust = Trust::at(home.path().join("trust.json"));
    assert!(!trust.shard(ws.path(), "demo-shard", &shard.dir, &program));
    trust.allow_shard(ws.path(), "demo-shard", &shard.dir, &program).unwrap();
    assert!(trust.shard(ws.path(), "demo-shard", &shard.dir, &program));

    // The runtime is in `shard.json`, which the approval covers: a shard that
    // later asks for another interpreter, or other flags, is asked about again.
    let manifest = shard.dir.join("shard.json");
    let original = std::fs::read_to_string(&manifest).unwrap();
    for changed in [r#"["python"]"#, r#"["python3","-u"]"#, r#"["bash"]"#, r#""native""#] {
        let edited = original.replace(r#"["python3"]"#, changed);
        assert_ne!(edited, original);
        std::fs::write(&manifest, edited).unwrap();
        assert!(!trust.shard(ws.path(), "demo-shard", &shard.dir, &program), "{changed} was not asked about");
    }
    std::fs::write(&manifest, original).unwrap();
    assert!(trust.shard(ws.path(), "demo-shard", &shard.dir, &program), "back as approved");
}

/// A shard installed with `runtime`, started the way `brok run` does, with
/// this program as the runtime (on `path`) and the output left in `log_dir`.
async fn run_shard(runtime: &str, path: OsString) -> (tempfile::TempDir, InstalledShard) {
    let (ws, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    make_shard(src.path(), &[runtime, AS_RUNTIME], serde_json::json!({}));
    std::fs::write(src.path().join("bin/demo"), b"a script").unwrap();
    let shard = install_from(src.path(), ws.path(), &Shown::default()).await.shard;

    // Windows calls it `Path`: the shard's must be the only one.
    let is_path = |name: &OsString| name.to_string_lossy().eq_ignore_ascii_case("PATH");
    let mut source: Vec<(OsString, OsString)> = std::env::vars_os().filter(|(name, _)| !is_path(name)).collect();
    source.push(("PATH".into(), path));
    let manifest = &shard.manifest;
    let env = SandboxEnv::from_vars(manifest, ws.path(), &Endpoint::new("unused"), "token", source);
    let log_dir = ws.path().join("logs");
    std::fs::create_dir_all(&log_dir).unwrap();
    let spec = LaunchSpec {
        shard: shard.clone(),
        env,
        cwd: ws.path().to_path_buf(),
        log_dir,
        activity: ActivityLog::off(),
        sandbox: None,
        telemetry: None,
        metrics: brok_core::metrics::Recorder::new(
            &brok_core::WorkspacePaths::new(ws.path()),
            &brok_core::config::MetricsConfig::default(),
        ),
    };
    let done = tokio::time::timeout(Duration::from_secs(60), supervise(spec, CancellationToken::new())).await;
    assert!(done.is_ok(), "the shard was not given up on");
    (ws, shard)
}

async fn runs_through_the_runtime() {
    let (ws, shard) = run_shard(&runtime_name(), runtime_path()).await;
    let ran = std::fs::read_to_string(format!("{}.ran", shard.dir.join("bin/demo").display())).unwrap();
    let lines: Vec<&str> = ran.lines().collect();
    // The runtime got the installed file first, then the manifest's `args`.
    assert_eq!(Path::new(lines[0]), shard.dir.join("bin/demo"), "{ran}");
    assert_eq!(lines[1..3], ["arg:--fast", "arg:two"], "{ran}");
    let cwd: PathBuf = lines[3].strip_prefix("cwd:").unwrap().into();
    assert_eq!(cwd.canonicalize().unwrap(), ws.path().canonicalize().unwrap(), "{ran}");
    assert_eq!(lines[4], "shard:demo-shard", "{ran}");

    // One `shard-run` event was recorded locally: names and numbers, nothing the shard printed or was given.
    let events = brok_core::metrics::load(&brok_core::WorkspacePaths::new(ws.path()), 1);
    let runs: Vec<_> = events.iter().filter(|e| e.kind == "shard-run").collect();
    assert_eq!(runs.len(), 1, "{events:?}");
    let run = runs[0];
    assert_eq!(
        (run.text("shard"), run.text("outcome"), run.number("restart")),
        (Some("demo-shard"), Some("exited"), Some(0.0))
    );
    assert_eq!(run.number("exit_code"), Some(0.0));
    assert!(run.ms.is_some());
    for key in run.data.keys() {
        assert!(brok_shard::usage::EVENT_FIELDS.contains(&key.as_str()), "{key} is not a listed field");
    }
    assert!(!serde_json::to_string(run).unwrap().contains("a script"));
}

async fn a_missing_runtime_is_reported() {
    // The runtime is on no `PATH` the shard has: nothing starts, and the shard is given up on.
    let (_ws, shard) = run_shard(&runtime_name(), std::env::join_paths([Path::new("")]).unwrap()).await;
    assert!(!shard.dir.join("bin/demo.ran").exists());
    // The reason is what the user is told when the shard is installed or started.
    let err = brok_shard::launch::launch(&shard.manifest, &shard.runtime, &shard.dir, Some(std::ffi::OsStr::new("")))
        .unwrap_err();
    assert!(format!("{err:#}").contains("not on PATH"), "{err:#}");
}
