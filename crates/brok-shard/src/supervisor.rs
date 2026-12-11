//! Runs shard processes for `brok run`.
//!
//! Each shard gets its own task that spawns the process in its sandbox,
//! forwards its output (prefixed with the shard name, and appended to
//! `.brokspace/logs/<name>.log`), and restarts it with exponential backoff
//! when it crashes. A shard that crashes 5 times within a minute is given
//! up on, so a broken shard never turns into a busy loop.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use brok_core::activity::ActivityLog;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use brok_core::resources::ShardSandbox;

use crate::launch::Launch;
use crate::os_sandbox::{self, Setup, Status};
use crate::registry::InstalledShard;
use crate::sandbox::SandboxEnv;
use crate::telemetry::Telemetry;
use crate::usage;

const MAX_CRASHES: usize = 5;
const CRASH_WINDOW: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Time a shard gets to exit on its own after `system:shutdown`.
pub const GRACE_PERIOD: Duration = Duration::from_secs(3);

/// Everything needed to launch one shard.
pub struct LaunchSpec {
    /// The shard.
    pub shard: InstalledShard,
    /// Its sandboxed environment (includes its session token).
    pub env: SandboxEnv,
    /// Working directory (the workspace root).
    pub cwd: PathBuf,
    /// Directory for log files.
    pub log_dir: PathBuf,
    /// The shard activity log (off unless `debug.shard_log`).
    pub activity: ActivityLog,
    /// Enforce the shard's permissions with the operating system. `None`: not
    /// at all, as before.
    pub sandbox: Option<Setup>,
    /// Where the `shard-run` events go (`Recorder::off()`: nowhere).
    pub metrics: brok_core::metrics::Recorder,
    /// The opt-in OTLP export (`runtime.telemetry.otlp`). `None`: nothing is collected, and the shard is given no
    /// trace context.
    pub telemetry: Option<Telemetry>,
}

/// What a started shard was given: names only, never values.
fn started(spec: &LaunchSpec, pid: Option<u32>, sandbox: &Status) -> Value {
    let manifest = &spec.shard.manifest;
    json!({
        "pid": pid,
        "version": manifest.version.to_string(),
        "runtime": spec.shard.runtime,
        "env": spec.env.names().collect::<Vec<_>>(),
        "subscribes_to": manifest.subscribes_to.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
        "publishes_to": manifest.publishes_to.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
        "network_declared": manifest.permissions.network,
        "sandbox": sandbox,
    })
}

/// What the shard is started with when its permissions are enforced.
struct Confined {
    /// Where the helper says why it could not start the shard.
    report: PathBuf,
}

/// Supervises one shard until `shutdown` is cancelled.
pub async fn supervise(mut spec: LaunchSpec, shutdown: CancellationToken) {
    let name = spec.shard.manifest.name.clone();
    let shard = &spec.shard;
    let launch = match crate::launch::launch(&shard.manifest, &shard.runtime, &shard.dir, spec.env.path()) {
        Ok(Some(launch)) => launch,
        Ok(None) => {
            tracing::debug!(shard = %name, "skill-only shard: nothing to run");
            return;
        }
        Err(e) => {
            tracing::error!(shard = %name, error = format!("{e:#}"), "cannot start shard");
            spec.activity.record("start_failed", &name, json!({ "error": format!("{e:#}") }));
            return;
        }
    };
    let (launch, confined, sandbox_status) = match confine(&mut spec, launch) {
        Ok(confinement) => confinement,
        Err(reason) => {
            tracing::error!(shard = %name, error = %reason, "cannot start shard");
            spec.activity.record("start_failed", &name, json!({ "error": reason }));
            return;
        }
    };
    let mut crashes: VecDeque<Instant> = VecDeque::new();
    let mut restart = 0u32;

    loop {
        let mut command = Command::new(&launch.program);
        command
            .args(&launch.args)
            .current_dir(&spec.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Only while the export is on: the shard gets a trace context, and the log lines carry its trace id.
        let trace = spec.telemetry.as_ref().map(|t| t.run_started(&name));
        if let Some(trace) = &trace {
            spec.env.set("TRACEPARENT", trace.context().traceparent());
        }
        let trace_id = trace.as_ref().map(|t| t.context().trace_id().to_owned());
        spec.env.apply(&mut command);
        if let Some(confined) = &confined {
            command.env(os_sandbox::GUARD, &confined.report);
        }

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                tracing::error!(shard = %name, error = %e, path = %launch.program.display(), "cannot start shard");
                spec.activity.record("start_failed", &name, json!({ "error": e.to_string() }));
                return;
            }
        };
        tracing::info!(shard = %name, pid = child.id().unwrap_or_default(), trace_id = trace_id.as_deref(), "shard started");
        let mut start = started(&spec, child.id(), &sandbox_status);
        if let Some(id) = &trace_id {
            start["trace_id"] = json!(id);
        }
        spec.activity.record("started", &name, start);

        let log_path = spec.log_dir.join(format!("{name}.log"));
        if let Some(stdout) = child.stdout.take() {
            tokio::spawn(forward(name.clone(), stdout, log_path.clone()));
        }
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(forward(name.clone(), stderr, log_path));
        }

        let began = Instant::now();
        let mut peaks = usage::Peaks::default();
        let pid = child.id();
        let mut ticker = tokio::time::interval(usage::INTERVAL);
        let status: std::io::Result<ExitStatus> = loop {
            tokio::select! {
                status = child.wait() => break status,
                _ = ticker.tick(), if spec.metrics.is_on() || spec.telemetry.is_some() => {
                    if let Some(sample) = pid.and_then(usage::sample) {
                        peaks.add(sample);
                    }
                }
                () = shutdown.cancelled() => {
                    let outcome = match tokio::time::timeout(GRACE_PERIOD, child.wait()).await {
                        Ok(_) => {
                            tracing::info!(shard = %name, trace_id = trace_id.as_deref(), "shard stopped");
                            spec.activity.record("stopped", &name, json!({}));
                            usage::Outcome::Stopped
                        }
                        Err(_) => {
                            tracing::warn!(shard = %name, trace_id = trace_id.as_deref(), "shard did not exit in time; killing it");
                            spec.activity.record("killed", &name, json!({ "reason": "did not stop in time" }));
                            let _ = child.kill().await;
                            usage::Outcome::Killed
                        }
                    };
                    record_run(&spec, outcome, None, restart, began, &peaks, trace.as_ref());
                    return;
                }
            }
        };
        let outcome = match &status {
            Ok(s) if s.success() => usage::Outcome::Exited,
            _ => usage::Outcome::Crashed,
        };
        record_run(
            &spec,
            outcome,
            status.as_ref().ok().and_then(ExitStatus::code),
            restart,
            began,
            &peaks,
            trace.as_ref(),
        );
        restart += 1;

        if let Ok(status) = &status {
            spec.activity.record("exited", &name, json!({ "code": status.code(), "success": status.success() }));
        }

        // The sandbox helper exits with 126 and says why in its report: the
        // shard never ran, and starting it again would fail the same way.
        if let (Some(confined), Ok(code)) = (&confined, &status) {
            let reason = std::fs::read_to_string(&confined.report).unwrap_or_default();
            if code.code() == Some(126) && !reason.trim().is_empty() {
                let reason = format!("the sandbox did not start it: {}", reason.trim());
                tracing::error!(shard = %name, error = %reason, "cannot start shard");
                spec.activity.record("start_failed", &name, json!({ "error": reason }));
                return;
            }
        }

        match status {
            Ok(status) if status.success() => {
                tracing::info!(shard = %name, trace_id = trace_id.as_deref(), "shard exited");
                return;
            }
            Ok(status) => tracing::warn!(shard = %name, trace_id = trace_id.as_deref(), %status, "shard crashed"),
            Err(e) => tracing::warn!(shard = %name, trace_id = trace_id.as_deref(), error = %e, "lost track of shard"),
        }

        let now = Instant::now();
        crashes.push_back(now);
        while crashes.front().is_some_and(|t| now.duration_since(*t) > CRASH_WINDOW) {
            crashes.pop_front();
        }
        if crashes.len() >= MAX_CRASHES {
            tracing::error!(shard = %name, "shard keeps crashing; giving up (see the shard log: `brok logs`, or <state>/logs/{name}.log)");
            spec.activity.record("gave_up", &name, json!({ "crashes": crashes.len() }));
            return;
        }
        let backoff = Duration::from_secs(1 << (crashes.len() - 1)).min(MAX_BACKOFF);
        tracing::info!(shard = %name, trace_id = trace_id.as_deref(), seconds = backoff.as_secs(), "restarting shard");
        tokio::select! {
            () = tokio::time::sleep(backoff) => {}
            () = shutdown.cancelled() => return,
        }
    }
}

/// One `shard-run` metrics event: names and numbers, never output (see [`usage`]).
fn record_run(
    spec: &LaunchSpec,
    outcome: usage::Outcome,
    code: Option<i32>,
    restart: u32,
    began: Instant,
    peaks: &usage::Peaks,
    trace: Option<&crate::telemetry::RunTrace>,
) {
    let manifest = &spec.shard.manifest;
    let event = usage::event(&manifest.name, &manifest.version.to_string(), outcome, code, restart, peaks);
    if let (Some(telemetry), Some(trace)) = (&spec.telemetry, trace) {
        telemetry.run_ended(&manifest.name, trace, outcome, &event, began.elapsed());
    }
    spec.metrics.record("shard-run", Some(began.elapsed()), event);
}

/// Decides how the shard starts: wrapped in its sandbox, as it is, or not at
/// all. Gives its environment a temporary folder of its own when it is
/// confined.
fn confine(spec: &mut LaunchSpec, launch: Launch) -> Result<(Launch, Option<Confined>, Status), String> {
    let manifest = &spec.shard.manifest;
    let Some(setup) = spec.sandbox.clone() else {
        let status =
            os_sandbox::assess(manifest, ShardSandbox::Off, &os_sandbox::Support::Missing { reason: String::new() });
        return Ok((launch, None, status));
    };
    let status = os_sandbox::assess(manifest, setup.mode, &setup.support);
    os_sandbox::may_start(setup.mode, &status)?;
    if setup.mode == ShardSandbox::Off || status.mechanism.is_none() {
        tracing::debug!(shard = %manifest.name, status = %status.headline(), "shard permissions are not enforced by the system");
        return Ok((launch, None, status));
    }

    let name = &manifest.name;
    let scratch = setup.scratch_root.join(name);
    let runtime = (!spec.shard.runtime.is_empty()).then_some(launch.program.as_path());
    let extra_read: Vec<PathBuf> = ["SSL_CERT_FILE", "SSL_CERT_DIR"]
        .into_iter()
        .filter_map(|variable| spec.env.get(variable))
        .map(PathBuf::from)
        .collect();
    let plan = os_sandbox::build_policy(&os_sandbox::Inputs {
        manifest,
        shard_dir: &spec.shard.dir,
        workspace_root: &spec.cwd,
        endpoint: &setup.endpoint,
        scratch: &scratch,
        runtime,
        path: spec.env.path(),
        extra_read,
        home: dirs::home_dir(),
    });
    for note in &plan.notes {
        tracing::warn!(shard = %name, "sandbox: {note}");
    }
    // Temporary files go where the shard may write them.
    spec.env.set("TMPDIR", scratch.as_os_str());
    std::fs::create_dir_all(&spec.log_dir).map_err(|e| format!("cannot create {}: {e}", spec.log_dir.display()))?;
    let report = spec.log_dir.join(format!("{name}.sandbox"));
    let wrapped = os_sandbox::wrap(&launch, &setup.helper, &report, &plan.policy);
    tracing::info!(shard = %name, sandbox = %status.headline(), "shard permissions enforced by the system");
    Ok((wrapped, Some(Confined { report }), status))
}

async fn forward(shard: String, stream: impl AsyncRead + Unpin, log_path: PathBuf) {
    let mut log = brok_core::fsutil::open_append(&log_path).ok().map(tokio::fs::File::from_std);
    let mut lines = BufReader::new(stream).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(file) = log.as_mut() {
            let _ = file.write_all(format!("{line}\n").as_bytes()).await;
        }
        tracing::info!(target: "shard", "[{shard}] {line}");
    }
}
