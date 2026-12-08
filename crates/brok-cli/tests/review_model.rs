//! `brok review --report --with-model` end to end, against a stub agent:
//! the real `brok run`, bus and `agent:ask`, with this test program standing
//! in for brok-agent. No model, no network.
//!
//! This file has its own `main` (`harness = false`): run with `--manifest`
//! it prints a shard manifest, and run by `brok run` with `--stub-agent` it
//! answers `agent:ask` from files in the workspace (`.stub/answer`,
//! `.stub/mode`) and writes every request it gets to `.stub/asks.jsonl`, so
//! a test sees exactly what would have gone to a model. `brok init` installs
//! it as brok-agent because a copy named `brok-agent` is first on `PATH`.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output};
use std::time::{Duration, Instant};

use brok_core::review::{AnalyzerStatus, FindingKind, ProvenanceKind, Report, RunStatus};
use brok_sdk::payload::{AskChunk, AskDone, AskFailed, AskRequest};
use brok_sdk::{BrokClient, TopicPattern};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--manifest") {
        println!("{}", manifest());
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--stub-agent") {
        return stub_agent();
    }
    if args.iter().any(|a| a == "--list") {
        return ExitCode::SUCCESS;
    }
    let tests: [(&str, fn()); 3] = [
        ("provider_needs_with_model_and_must_exist", provider_needs_with_model_and_must_exist),
        ("without_a_workspace_the_model_is_unavailable", without_a_workspace_the_model_is_unavailable),
        ("the_model_review_goes_through_the_agent", the_model_review_goes_through_the_agent),
    ];
    let filters: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let mut failed = 0;
    for (name, test) in tests {
        if !filters.is_empty() && !filters.iter().any(|f| name.contains(f.as_str())) {
            continue;
        }
        let result = std::panic::catch_unwind(test);
        println!("test {name} ... {}", if result.is_ok() { "ok" } else { "FAILED" });
        failed += usize::from(result.is_err());
    }
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

// ---------------------------------------------------------------------------
// The stub agent.

fn manifest() -> String {
    serde_json::json!({
        "name": "brok-agent",
        "version": "0.0.1",
        "description": "A stub agent for brok's tests",
        "license": "MIT OR Apache-2.0",
        "entrypoint": "bin/brok-agent",
        "runtime": "native",
        "args": ["--stub-agent"],
        "subscribes_to": ["agent:ask"],
        "publishes_to": ["agent:ask.*"],
    })
    .to_string()
}

fn stub_agent() -> ExitCode {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
    runtime.block_on(async {
        let Ok((client, mut inbox)) = BrokClient::connect_from_env("brok-agent", "0.0.1").await else {
            return ExitCode::FAILURE;
        };
        let pattern = TopicPattern::new("agent:ask").expect("a valid pattern");
        if client.subscribe([pattern]).await.is_err() {
            return ExitCode::FAILURE;
        }
        let root = std::env::var_os(brok_sdk::env::WORKSPACE).map_or_else(|| PathBuf::from("."), PathBuf::from);
        let stub = root.join(".stub");
        while let Some(event) = inbox.recv().await {
            let Ok(ask) = event.decode::<AskRequest>() else { continue };
            let line = serde_json::to_string(&ask).expect("serializable") + "\n";
            let _ = std::fs::create_dir_all(&stub);
            let mut log = std::fs::read_to_string(stub.join("asks.jsonl")).unwrap_or_default();
            log.push_str(&line);
            let _ = std::fs::write(stub.join("asks.jsonl"), log);
            let mode = std::fs::read_to_string(stub.join("mode")).unwrap_or_default();
            match mode.trim() {
                "silent" => {}
                "fail" => {
                    let _ = client.reply(&event, &AskFailed { message: "the stub model is down".into() }).await;
                }
                _ => {
                    let text = std::fs::read_to_string(stub.join("answer")).unwrap_or_default();
                    let _ = client.reply(&event, &AskChunk { text }).await;
                    let provider = ask.provider.clone().unwrap_or_else(|| "none".into());
                    // Parsed, so new optional brok-sdk fields do not break it.
                    let done: AskDone =
                        serde_json::from_value(serde_json::json!({ "provider": provider, "model": "stub-model" }))
                            .expect("an AskDone");
                    let _ = client.reply(&event, &done).await;
                }
            }
        }
        ExitCode::SUCCESS
    })
}

// ---------------------------------------------------------------------------
// Helpers.

fn brok_in(dir: &Path, path: Option<&Path>, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
    command
        .args(args)
        .current_dir(dir)
        .env("BROK_MODELS_DIR", dir.join(".models"))
        .env("BROKSPACE_HOME", dir.join(".home"))
        .env("BROK_CONFIG_DIR", dir.join(".config"))
        .env("NO_COLOR", "1");
    // Every brok of a test with a stub finds it: `brok start` puts the agent
    // found on PATH back over one it does not know.
    let stub = dir.join("bin");
    if let Some(path) = path.or_else(|| stub.is_dir().then_some(stub.as_path())) {
        let paths = std::env::var_os("PATH").unwrap_or_default();
        let joined =
            std::env::join_paths(std::iter::once(path.to_path_buf()).chain(std::env::split_paths(&paths))).unwrap();
        command.env("PATH", joined);
    }
    command.output().expect("brok runs")
}

fn brok(dir: &Path, args: &[&str]) -> Output {
    brok_in(dir, None, args)
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn write(dir: &Path, path: &str, body: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A repository whose branch `feature` adds an off-by-one, a credential file
/// and a password; `main` is checked out.
fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "core.autocrlf", "false"]);
    write(root, ".gitignore", ".home/\n.config/\n.models/\n.stub/\n.brokspace/\nbin/\n");
    write(root, "src/page.rs", "pub fn page(items: &[u32], n: usize) -> Vec<u32> {\n    items[..n].to_vec()\n}\n");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "base"]);
    // Not `head`: on a case-insensitive file system git reads that as `HEAD`.
    git(root, &["switch", "-q", "-c", "feature"]);
    write(
        root,
        "src/page.rs",
        "pub fn page(items: &[u32], n: usize) -> Vec<u32> {\n    (0..=n.min(items.len())).map(|i| items[i]).collect()\n}\n",
    );
    write(root, ".env", "API_KEY=zebra-never-sent-1234\n");
    write(root, "app/settings.py", "DEBUG = False\npassword = \"hunter2hunter2\"\n");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "feature"]);
    git(root, &["switch", "-q", "main"]);
    dir
}

/// Runs `brok review --report --head feature <args>`: the exit code and the report.
fn review(dir: &Path, args: &[&str]) -> (Option<i32>, Report, String) {
    let mut all = vec!["review", "--report", "--head", "feature"];
    all.extend(args);
    let output = brok(dir, &all);
    let raw = String::from_utf8(output.stdout.clone()).unwrap();
    let report = Report::from_json(&raw).unwrap_or_else(|e| panic!("{e}: {raw}\n{}", stderr(&output)));
    (output.status.code(), report, stderr(&output))
}

fn model(report: &Report) -> &brok_core::review::AnalyzerRun {
    report.analyzers.iter().find(|a| a.id == "model").expect("the model analyzer is listed")
}

// ---------------------------------------------------------------------------
// Tests.

fn provider_needs_with_model_and_must_exist() {
    let dir = repo();
    let output = brok(dir.path(), &["review", "--report", "--head", "feature", "--provider", "ollama"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stderr(&output).contains("add --with-model"));
    let output = brok(dir.path(), &["review", "--report", "--fail-on-hypotheses"]);
    assert_eq!(output.status.code(), Some(2), "needs --with-model");
    let output = brok(dir.path(), &["review", "--with-model"]);
    assert_eq!(output.status.code(), Some(2), "needs --report");
}

fn without_a_workspace_the_model_is_unavailable() {
    let dir = repo();
    let (code, report, _) = review(dir.path(), &["--with-model"]);
    assert_eq!(code, Some(1), "the credential file is an error finding");
    let run = model(&report);
    assert_eq!(run.status, AnalyzerStatus::Unavailable);
    assert!(!run.required);
    assert!(run.message.as_deref().unwrap().contains("brok init"), "{run:?}");
    assert_eq!(report.status, RunStatus::Partial);
    assert!(report.findings.iter().all(|f| f.kind == FindingKind::Observed));
    let (_, plain, _) = review(dir.path(), &[]);
    assert_eq!(plain.findings, report.findings, "the deterministic findings are the same");
}

fn the_model_review_goes_through_the_agent() {
    struct Stop<'a>(&'a Path);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            let _ = brok(self.0, &["stop"]);
        }
    }
    let dir = repo();
    let root = dir.path();
    // The stub, named brok-agent, first on PATH for `brok init`.
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let name = if cfg!(windows) { "brok-agent.exe" } else { "brok-agent" };
    std::fs::copy(std::env::current_exe().unwrap(), bin.join(name)).unwrap();
    let init =
        brok_in(root, Some(&bin), &["init", "--yes", "--skip-model", "--no-llm", "--no-integrations", "--no-index"]);
    let said = format!("{}{}", String::from_utf8_lossy(&init.stdout), stderr(&init));
    assert!(init.status.success() && said.contains("Installed brok-agent"), "{said}");
    for (key, value) in [("embeddings.enabled", "false"), ("review.model.timeout_secs", "3")] {
        assert!(brok(root, &["config", "set", key, value]).status.success());
    }
    let _stop = Stop(root);
    let started = brok(root, &["start"]);
    assert!(started.status.success(), "{}", stderr(&started));
    let stub = root.join(".stub");
    std::fs::create_dir_all(&stub).unwrap();
    let asks = || -> Vec<AskRequest> {
        std::fs::read_to_string(stub.join("asks.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    };

    // A valid answer: one finding at the defect, one at a line outside the
    // diff, one in a file that was not sent, one whose evidence is invented.
    let answer = r#"{"findings": [
      {"rule": "off-by-one", "path": "src/page.rs", "start_line": 2, "end_line": 2, "category": "correctness",
       "severity": "error", "confidence": "high", "title": "Reads one item past the end",
       "explanation": "0..=len includes len.", "evidence": "(0..=n.min(items.len())).map(|i| items[i]).collect()"},
      {"rule": "elsewhere", "path": "src/page.rs", "start_line": 90, "category": "correctness", "severity": "note",
       "title": "Outside the diff", "evidence": "pub fn page(items: &[u32], n: usize) -> Vec<u32> {"},
      {"rule": "env", "path": ".env", "severity": "error", "title": "Not sent", "evidence": "API_KEY"},
      {"rule": "made-up", "path": "app/settings.py", "start_line": 1, "severity": "warning", "title": "Invented",
       "evidence": "eval(user_input)"}
    ]}"#;
    std::fs::write(stub.join("answer"), answer).unwrap();
    let (code, report, err) = review(root, &["--with-model"]);
    assert_eq!(code, Some(1), "only the observed credential file fails it: {err}");
    let run = model(&report);
    assert_eq!(run.status, AnalyzerStatus::Ran, "{run:?}");
    assert!(run.message.as_deref().unwrap_or_default().contains("2 finding(s) of the answer rejected"), "{run:?}");
    let hypotheses: Vec<_> = report.findings.iter().filter(|f| f.kind == FindingKind::Hypothesis).collect();
    assert_eq!(hypotheses.len(), 2, "{hypotheses:#?}");
    let found = hypotheses.iter().find(|f| f.rule_id == "model/off-by-one").unwrap();
    assert_eq!(found.location.start_line, Some(2));
    assert_eq!(found.provenance.kind, ProvenanceKind::LocalModel);
    assert_eq!(found.provenance.provider.as_deref(), Some("ollama"));
    assert_eq!(found.provenance.model.as_deref(), Some("stub-model"));
    let moved = hypotheses.iter().find(|f| f.rule_id == "model/elsewhere").unwrap();
    assert!(moved.location_adjusted && moved.location.start_line.is_none());
    assert!(err.contains("Sending to `ollama` (on this machine)") && err.contains(".env (holds credentials)"), "{err}");

    // What the agent received is all that would reach a model.
    let sent = asks();
    assert_eq!(sent.len(), 1);
    let ask = &sent[0];
    assert_eq!(ask.provider.as_deref(), Some("ollama"));
    assert_eq!(ask.context_chunks, Some(0), "no search of the agent's own");
    assert!(ask.skill.is_none() && ask.history.is_empty());
    assert!(!ask.prompt.contains("zebra") && !ask.prompt.contains(".env"), "no credential file");
    assert!(!ask.prompt.contains("hunter2"), "the password is masked");
    assert!(ask.prompt.contains("password = \"[secret]"), "{}", ask.prompt);
    assert!(ask.prompt.contains("    2 +    (0..=n.min(items.len()))"));
    assert!(ask.prompt.chars().count() <= 16_000);
    let raw = serde_json::to_string(&report).unwrap();
    assert!(!raw.contains("zebra") && !raw.contains("hunter2"));

    // Hypotheses fail the run only when asked to.
    let (code, ..) = review(root, &["--with-model", "--fail-on-hypotheses", "--fail-on", "error"]);
    assert_eq!(code, Some(1));

    // A malformed answer: the analyzer failed, everything else stays.
    std::fs::write(stub.join("answer"), "Looks good to me!").unwrap();
    let (_, broken, _) = review(root, &["--with-model"]);
    assert_eq!(model(&broken).status, AnalyzerStatus::Failed);
    assert!(model(&broken).message.as_deref().unwrap().contains("JSON"));
    assert_eq!(broken.status, RunStatus::Partial);
    let observed: Vec<_> = report.findings.iter().filter(|f| f.kind == FindingKind::Observed).cloned().collect();
    assert_eq!(broken.findings, observed);

    // The agent fails.
    std::fs::write(stub.join("mode"), "fail").unwrap();
    let (_, failed, _) = review(root, &["--with-model"]);
    assert_eq!(model(&failed).status, AnalyzerStatus::Failed);
    assert!(model(&failed).message.as_deref().unwrap().contains("the stub model is down"), "{:?}", model(&failed));

    // No answer in time.
    std::fs::write(stub.join("mode"), "silent").unwrap();
    let started = Instant::now();
    let (_, slow, _) = review(root, &["--with-model"]);
    assert!(started.elapsed() < Duration::from_secs(60));
    assert_eq!(model(&slow).status, AnalyzerStatus::Failed);
    assert!(model(&slow).message.as_deref().unwrap().contains("within 3 s"), "{:?}", model(&slow));
    assert_eq!(slow.findings, observed);

    // A hosted provider: only when named, and its findings say so.
    std::fs::write(stub.join("mode"), "").unwrap();
    std::fs::write(stub.join("answer"), answer).unwrap();
    let (_, hosted, err) = review(root, &["--with-model", "--provider", "anthropic"]);
    assert!(err.contains("(a hosted provider)"), "{err}");
    let f = hosted.findings.iter().find(|f| f.kind == FindingKind::Hypothesis).unwrap();
    assert_eq!(f.provenance.kind, ProvenanceKind::HostedModel);
    assert_eq!(f.provenance.provider.as_deref(), Some("anthropic"));
    assert!(brok(root, &["config", "set", "llm.default", "anthropic"]).status.success());
    let before = asks().len();
    let (_, unnamed, _) = review(root, &["--with-model"]);
    assert_eq!(model(&unnamed).status, AnalyzerStatus::Unavailable);
    assert!(model(&unnamed).message.as_deref().unwrap().contains("--provider anthropic"));
    assert_eq!(asks().len(), before, "nothing was sent");
    let output = brok(root, &["review", "--report", "--head", "feature", "--with-model", "--provider", "nope"]);
    assert_eq!(output.status.code(), Some(2), "an unknown provider is a usage error");
}
