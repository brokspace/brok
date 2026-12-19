//! `brok ask --json --events v1 --allow-writes` end to end (brok#690): the
//! real `brok run` and bus, with this test program standing in for
//! brok-agent. No model, no network.
//!
//! This file has its own `main` (`harness = false`): run with `--manifest`
//! it prints a shard manifest, and run by `brok run` with `--stub-agent` it
//! answers `agent:ask` with a request to run a tool on `agent:ask.tool`
//! (from `.stub/tool`), waits for brok's decision on `brok:ask.approval`,
//! writes it to `.stub/approvals.jsonl` and then answers with that decision
//! as text. `brok init` installs it as brok-agent because a copy named
//! `brok-agent` is first on `PATH`.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};
use std::time::Duration;

use brok_sdk::payload::{AskChunk, AskDone, AskRequest};
use brok_sdk::{BrokClient, Event, Topic, TopicPattern};
use serde_json::{Value, json};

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
    let tests: [(&str, fn()); 1] =
        [("a_tool_request_round_trips_through_the_bus", a_tool_request_round_trips_through_the_bus)];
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
    json!({
        "name": "brok-agent",
        "version": "0.0.1",
        "description": "A stub agent for brok's tests",
        "license": "MIT",
        "entrypoint": "bin/brok-agent",
        "runtime": "native",
        "args": ["--stub-agent"],
        "subscribes_to": ["agent:ask", "brok:ask.approval"],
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
        let patterns = ["agent:ask", "brok:ask.approval"].map(|p| TopicPattern::new(p).expect("a valid pattern"));
        if client.subscribe(patterns).await.is_err() {
            return ExitCode::FAILURE;
        }
        let root = std::env::var_os(brok_sdk::env::WORKSPACE).map_or_else(|| PathBuf::from("."), PathBuf::from);
        let stub = root.join(".stub");
        while let Some(event) = inbox.recv().await {
            let Ok(ask) = event.decode::<AskRequest>() else { continue };
            // One tool request per line of `.stub/tool`, each answered before the next.
            let tools = std::fs::read_to_string(stub.join("tool")).unwrap_or_default();
            let mut decisions = Vec::new();
            for tool in tools.lines().filter(|l| !l.trim().is_empty()) {
                let tool: Value = serde_json::from_str(tool).expect("a tool request");
                let reply = Event::new(Topic::new("agent:ask.tool").expect("a topic"), tool).in_reply_to(&event);
                if client.publish(reply).await.is_err() {
                    return ExitCode::FAILURE;
                }
                let decision = loop {
                    match tokio::time::timeout(Duration::from_secs(30), inbox.recv()).await {
                        Ok(Some(e)) if e.topic.as_str() == "brok:ask.approval" => break e.payload,
                        Ok(Some(_)) => {}
                        _ => break json!({ "decision": "none" }),
                    }
                };
                let mut log = std::fs::read_to_string(stub.join("approvals.jsonl")).unwrap_or_default();
                log.push_str(&format!("{decision}\n"));
                let _ = std::fs::write(stub.join("approvals.jsonl"), log);
                decisions.push(decision["decision"].as_str().unwrap_or_default().to_owned());
            }
            let _ = client.reply(&event, &AskChunk { text: decisions.join(",") }).await;
            let provider = ask.provider.clone().unwrap_or_else(|| "none".into());
            let done: AskDone =
                serde_json::from_value(json!({ "provider": provider, "model": "stub-model" })).expect("an AskDone");
            let _ = client.reply(&event, &done).await;
        }
        ExitCode::SUCCESS
    })
}

// ---------------------------------------------------------------------------
// Helpers.

fn command(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
    command
        .args(args)
        .current_dir(dir)
        .env("BROK_MODELS_DIR", dir.join(".models"))
        .env("BROKSPACE_HOME", dir.join(".home"))
        .env("BROK_CONFIG_DIR", dir.join(".config"))
        .env("NO_COLOR", "1");
    let stub = dir.join("bin");
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let joined = std::env::join_paths(std::iter::once(stub).chain(std::env::split_paths(&paths))).unwrap();
    command.env("PATH", joined);
    command
}

fn brok(dir: &Path, args: &[&str]) -> Output {
    command(dir, args).output().expect("brok runs")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Runs `brok ask` and answers every `approval_required` with `answer(id)`;
/// `None` closes stdin. Returns the events printed and whether it succeeded.
fn ask(dir: &Path, args: &[&str], answer: impl Fn(&str) -> Option<String>) -> (Vec<Value>, bool, String) {
    let mut all = vec!["ask", "--json", "--events", "v1"];
    all.extend(args);
    all.push("change the greeting");
    let mut child = command(dir, &all)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("brok runs");
    let mut stdin = child.stdin.take();
    let mut events = Vec::new();
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let event: Value = serde_json::from_str(&line.unwrap()).expect("one JSON event a line");
        if event["type"] == "approval_required" {
            match answer(event["id"].as_str().unwrap()) {
                Some(line) => {
                    let pipe = stdin.as_mut().unwrap();
                    writeln!(pipe, "{line}").unwrap();
                    pipe.flush().unwrap();
                }
                None => drop(stdin.take()),
            }
        }
        events.push(event);
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    (events, output.status.success(), stderr(&output))
}

fn of_type<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["type"] == kind).collect()
}

fn approval(id: &str, decision: &str) -> String {
    json!({ "type": "approval", "id": id, "decision": decision }).to_string()
}

// ---------------------------------------------------------------------------
// Tests.

fn a_tool_request_round_trips_through_the_bus() {
    struct Stop<'a>(&'a Path);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            let _ = brok(self.0, &["stop"]);
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let name = if cfg!(windows) { "brok-agent.exe" } else { "brok-agent" };
    std::fs::copy(std::env::current_exe().unwrap(), bin.join(name)).unwrap();
    let init = brok(root, &["init", "--yes", "--skip-model", "--no-llm", "--no-integrations", "--no-index"]);
    let said = format!("{}{}", String::from_utf8_lossy(&init.stdout), stderr(&init));
    assert!(init.status.success() && said.contains("Installed brok-agent"), "{said}");
    assert!(brok(root, &["config", "set", "embeddings.enabled", "false"]).status.success());
    let _stop = Stop(root);
    let started = brok(root, &["start"]);
    assert!(started.status.success(), "{}", stderr(&started));
    let stub = root.join(".stub");
    std::fs::create_dir_all(&stub).unwrap();
    let secret = "sk-abcdefghijklmnopqrstuvwxyz123456";
    let tool = |id: &str, path: &str| {
        json!({
            "id": id, "name": "edit_file", "input_summary": format!("api_key={secret}"),
            "writes": [{ "path": path, "change": "modify", "diff": "-hi\n+hello" }],
        })
        .to_string()
    };
    let set_tools = |tools: &[String]| std::fs::write(stub.join("tool"), tools.join("\n")).unwrap();
    let take_approvals = || -> Vec<Value> {
        let raw = std::fs::read_to_string(stub.join("approvals.jsonl")).unwrap_or_default();
        let _ = std::fs::remove_file(stub.join("approvals.jsonl"));
        raw.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    };

    // Approved: the agent's request reaches brok over the bus, brok asks on
    // stdin, and the decision goes back to the agent on brok:ask.approval.
    set_tools(&[tool("t1", "src/greet.rs")]);
    let (events, ok, err) = ask(root, &["--allow-writes"], |id| Some(approval(id, "approve")));
    assert!(ok, "{err}\n{events:#?}");
    let shape: Vec<&str> =
        events.iter().map(|e| e["type"].as_str().unwrap()).filter(|t| !["step", "run"].contains(t)).collect();
    assert_eq!(shape, ["tool", "approval_required", "approval_resolved", "chunk", "done"], "{events:#?}");
    let tool_event = of_type(&events, "tool")[0];
    assert_eq!(tool_event["writes"][0]["path"], "src/greet.rs");
    assert_eq!(of_type(&events, "approval_required")[0]["preview"], "-hi\n+hello");
    assert_eq!(of_type(&events, "approval_resolved")[0]["decision"], "approve");
    assert!(!json!(events).to_string().contains(secret), "masked");
    assert_eq!(take_approvals(), [json!({ "id": "t1", "decision": "approve" })]);
    assert_eq!(of_type(&events, "chunk")[0]["text"], "approve", "the agent went on after the decision");

    // Rejected by the user, then the same id again: final, not asked twice.
    set_tools(&[tool("t2", "a.txt"), tool("t2", "a.txt")]);
    let (events, ok, err) = ask(root, &["--allow-writes"], |id| Some(approval(id, "reject")));
    assert!(ok, "{err}");
    assert_eq!(of_type(&events, "approval_required").len(), 1);
    assert_eq!(
        take_approvals(),
        [
            json!({ "id": "t2", "decision": "reject", "reason": "rejected" }),
            json!({ "id": "t2", "decision": "reject", "reason": "already_decided" }),
        ]
    );

    // A wrong id, then end of input.
    set_tools(&[tool("t3", "a.txt"), tool("t4", "b.txt")]);
    let (_, ok, err) = ask(root, &["--allow-writes"], |id| (id == "t3").then(|| approval("other", "approve")));
    assert!(ok, "{err}");
    let reasons: Vec<Value> = take_approvals().iter().map(|a| a["reason"].clone()).collect();
    assert_eq!(reasons, [json!("wrong_id"), json!("end_of_input")]);

    // Outside the workspace: rejected without asking.
    set_tools(&[tool("t5", "../etc/passwd")]);
    let (events, ok, err) = ask(root, &["--allow-writes"], |_| panic!("not asked"));
    assert!(ok, "{err}");
    assert!(of_type(&events, "tool").is_empty() && of_type(&events, "approval_required").is_empty());
    assert_eq!(take_approvals()[0]["reason"], "outside_workspace");

    // Without --allow-writes: shown, rejected, never asked.
    set_tools(&[tool("t6", "a.txt")]);
    let (events, ok, err) = ask(root, &[], |_| panic!("not asked"));
    assert!(ok, "{err}");
    assert_eq!(of_type(&events, "tool").len(), 1);
    assert_eq!(of_type(&events, "approval_resolved")[0]["reason"], "writes_disabled");
    assert_eq!(take_approvals()[0]["reason"], "writes_disabled");
}
