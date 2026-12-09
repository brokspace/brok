//! Context Packs over the bus (`index:pack`) end to end: the real `brok run`,
//! bus and index service, with this test program standing in for a shard.
//!
//! This file has its own `main` (`harness = false`): run with `--manifest` it
//! prints a shard manifest, and run by `brok run` with `--stub-agent` it
//! answers `agent:ask` by asking for the pack of the question, writing what
//! came back to `.stub/reply.json`. `brok init` installs it as brok-agent
//! because a copy named `brok-agent` is first on `PATH`; a file `no-pack` next
//! to that copy leaves `index:pack` out of its manifest.

use std::path::PathBuf;
use std::process::{Command, ExitCode, Output};
use std::time::Duration;

use brok_sdk::payload::{AskChunk, AskDone, AskRequest, PackReply, PackRequest, PackUse, topics};
use brok_sdk::{BrokClient, TopicPattern};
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
    let tests: [(&str, fn()); 3] = [
        ("a_shard_gets_the_pack_of_the_workspace_rules", a_shard_gets_the_pack_of_the_workspace_rules),
        ("a_shard_that_did_not_declare_the_topic_is_refused", a_shard_that_did_not_declare_the_topic_is_refused),
        ("the_review_of_changed_files_waits_for_approval", the_review_of_changed_files_waits_for_approval),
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
// The stub shard.

fn manifest() -> String {
    let without = std::env::current_exe().is_ok_and(|exe| exe.with_file_name("no-pack").exists());
    let mut publishes = vec!["agent:ask.*", "index:search"];
    if !without {
        publishes.push("index:pack");
    }
    json!({
        "name": "brok-agent",
        "version": "0.0.1",
        "description": "A stub agent for brok's tests",
        "license": "MIT OR Apache-2.0",
        "entrypoint": "bin/brok-agent",
        "runtime": "native",
        "args": ["--stub-agent"],
        "subscribes_to": ["agent:ask"],
        "publishes_to": publishes,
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
        // What brok handed over as the settings of this shard.
        let _ = std::fs::create_dir_all(root.join(".stub"));
        let _ = std::fs::write(root.join(".stub/settings.json"), client.context().settings.to_string());
        let offered = std::env::var(brok_sdk::env::REQUESTS).unwrap_or_default();
        while let Some(event) = inbox.recv().await {
            let Ok(ask) = event.decode::<AskRequest>() else { continue };
            let mut request = PackRequest::new(ask.prompt.clone());
            // A limit a pack cannot have, to see the error.
            if ask.prompt == "too small" {
                request = request.max_tokens(Some(1));
            }
            let got = client.call::<PackRequest, PackReply>(&request, Duration::from_secs(30)).await;
            let (reply, pack) = match got {
                Ok(reply) => {
                    let pack = reply.pack.as_ref().map_or_else(
                        || PackUse::not_used(reply.error.clone().unwrap_or_default()),
                        |p| PackUse::included(p.items.len(), p.omitted.total, 0),
                    );
                    (serde_json::to_value(&reply).expect("serializable"), pack)
                }
                Err(e) => (json!({ "failed": e.to_string() }), PackUse::not_used(e.to_string())),
            };
            let written = json!({ "offered": offered, "reply": reply });
            let _ = std::fs::create_dir_all(root.join(".stub"));
            let _ = std::fs::write(root.join(".stub/reply.json"), written.to_string());
            let _ = client.reply(&event, &AskChunk { text: "ok".into() }).await;
            // Parsed, so new optional brok-sdk fields do not break it.
            let mut done: AskDone =
                serde_json::from_value(json!({ "provider": "stub", "model": "stub-model" })).expect("an AskDone");
            done.pack = Some(pack);
            let _ = client.reply(&event, &done).await;
        }
        ExitCode::SUCCESS
    })
}

// ---------------------------------------------------------------------------
// Helpers.

struct Setup {
    dir: tempfile::TempDir,
    ws: PathBuf,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = self.brok(&["stop"]);
    }
}

impl Setup {
    /// A workspace with one source file, decisions and the stub as its agent.
    fn new(declares_pack: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let name = if cfg!(windows) { "brok-agent.exe" } else { "brok-agent" };
        std::fs::copy(std::env::current_exe().unwrap(), bin.join(name)).unwrap();
        if !declares_pack {
            std::fs::write(bin.join("no-pack"), "").unwrap();
        }
        let setup = Self { dir, ws };
        std::fs::write(
            setup.ws.join("session.lua"),
            "function refreshSession(token)\n  return expire(token, 3600)\nend\n",
        )
        .unwrap();
        setup.run(&["init", "--yes", "--skip-model", "--no-llm", "--no-integrations", "--no-index"]);
        setup.run(&["config", "set", "embeddings.enabled", "false"]);
        setup
    }

    fn brok(&self, args: &[&str]) -> Output {
        let bin = self.dir.path().join("bin");
        let paths = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&paths))).unwrap();
        Command::new(env!("CARGO_BIN_EXE_brok"))
            .args(args)
            .current_dir(&self.ws)
            .env("PATH", path)
            .env("BROK_MODELS_DIR", self.dir.path().join(".models"))
            .env("BROKSPACE_HOME", self.dir.path().join(".home"))
            .env("BROK_CONFIG_DIR", self.dir.path().join(".config"))
            .env("NO_COLOR", "1")
            .output()
            .expect("brok runs")
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.brok(args);
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn remember(&self, scope: &str, id: &str, title: &str) {
        let body = "Sessions made by refreshSession expire after one hour.";
        self.run(&["memory", "add", "--scope", scope, "--id", id, "--kind", "decision", title, "--body", body]);
    }

    /// Asks, and returns the stream of `--json --events v1` and what the shard got.
    fn ask(&self, question: &str) -> (Vec<Value>, Value) {
        let stream = self.run(&["ask", question, "--json", "--events", "v1"]);
        let events = stream.lines().map(|line| serde_json::from_str(line).expect("a JSON event")).collect();
        let written = std::fs::read_to_string(self.ws.join(".stub/reply.json")).expect("the shard was asked");
        (events, serde_json::from_str(&written).unwrap())
    }
}

fn refs(pack: &Value) -> Vec<&str> {
    pack["items"].as_array().unwrap().iter().map(|item| item["ref"].as_str().unwrap()).collect()
}

// ---------------------------------------------------------------------------
// Tests.

fn a_shard_gets_the_pack_of_the_workspace_rules() {
    let setup = Setup::new(true);
    setup.remember("global", "everywhere", "refreshSession lifetime everywhere");
    setup.remember("private", "mine", "refreshSession lifetime here");
    setup.run(&["index"]);
    setup.run(&["start"]);

    let task = "Make refreshSession expire tokens sooner";
    let (events, got) = setup.ask(task);
    assert_eq!(got["offered"], topics::INDEX_PACK);
    let pack = &got["reply"]["pack"];
    assert_eq!(pack["schema"], 1, "{got}");
    let found = refs(pack);
    assert!(found.contains(&"private:mine") && found.contains(&"global:everywhere"), "{found:?}");
    assert!(found.iter().any(|r| r.starts_with("session.lua:")), "{found:?}");
    // The same document as `brok pack --json`, through the SDK's types and back.
    let local: Value = serde_json::from_str(&setup.run(&["pack", task, "--json"])).unwrap();
    assert_eq!(pack, &local);

    // What the agent reports reaches the stream.
    let done = events.iter().find(|e| e["type"] == "done").expect("a done event");
    assert_eq!(done["pack"]["used"], true, "{done}");
    let step = events.iter().find(|e| e["id"] == "pack" && e["state"] == "done").expect("a pack step");
    assert!(step["label"].as_str().unwrap().starts_with("Context Pack: "), "{step}");

    let (_, got) = setup.ask("too small");
    assert!(got["reply"]["error"].as_str().unwrap().contains("max_tokens"), "{got}");

    // An isolated workspace gives a shard none of your global memories (ADR 0020).
    setup.run(&["isolate"]);
    let (_, got) = setup.ask(task);
    let found = refs(&got["reply"]["pack"]);
    assert!(found.contains(&"private:mine") && !found.contains(&"global:everywhere"), "{found:?}");
}

fn a_shard_that_did_not_declare_the_topic_is_refused() {
    let setup = Setup::new(false);
    setup.remember("private", "mine", "refreshSession lifetime here");
    setup.run(&["start"]);
    let (_, got) = setup.ask("refreshSession lifetime");
    let failed = got["reply"]["failed"].as_str().unwrap_or_default();
    assert!(failed.contains("may not publish to `index:pack`"), "{got}");
}

/// The review sends every changed file that matches to a model. `brok.yml` can turn
/// it on, so the agent is told to keep it off until the user agrees.
fn the_review_of_changed_files_waits_for_approval() {
    let setup = Setup::new(true);
    setup.run(&["config", "set", "shards.brok-agent.settings", "{review: {enabled: true, include: ['**']}}"]);
    let settings = |setup: &Setup| -> Value {
        let _ = std::fs::remove_file(setup.ws.join(".stub/settings.json"));
        setup.run(&["start"]);
        let written = std::fs::read_to_string(setup.ws.join(".stub/settings.json")).expect("the shard connected");
        setup.run(&["stop"]);
        serde_json::from_str(&written).unwrap()
    };

    assert_eq!(settings(&setup)["review"]["enabled"], false, "the review started without asking");
    let said = setup.brok(&["start"]);
    let said = String::from_utf8_lossy(&said.stderr).into_owned() + &String::from_utf8_lossy(&said.stdout);
    assert!(said.contains("review of your changed files"), "{said}");
    setup.run(&["stop"]);
    let asked = setup.run(&["trust", "--yes"]);
    assert!(asked.contains("send your changed files that match **"), "{asked}");
    assert_eq!(settings(&setup)["review"]["enabled"], true);

    // Another set of files is another request.
    setup.run(&["config", "set", "shards.brok-agent.settings.review.include", "['**', '.env']"]);
    assert_eq!(settings(&setup)["review"]["enabled"], false, "a change of what is sent was not asked about");
}
