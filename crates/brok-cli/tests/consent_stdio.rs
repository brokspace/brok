//! `brok shard install --consent-stdio` (ADR 0041, section 7): the real binary, against a mock Shard Hub on this
//! machine, driven through its stdin and stdout. No network beyond that.
//!
//! The golden files in `tests/fixtures/consent-stdio/` are the events of these runs with the values that depend on the
//! machine replaced by `<...>`; the editor extension's tests read the same files. `UPDATE_GOLDEN=1` rewrites them.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

// ----- the binary -----

fn brok(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
    command
        .current_dir(dir)
        .env("BROK_MODELS_DIR", dir.join(".models"))
        .env("BROK_CONFIG_DIR", dir.join(".config"))
        .env("NO_COLOR", "1")
        .env_remove("BROK_HUB_URL")
        .env_remove("BROK_HUB_TOKEN")
        .env_remove(TIMEOUT_ENV);
    if std::env::var_os("BROKSPACE_HOME").is_none() {
        command.env("BROKSPACE_HOME", dir.join(".home"));
    }
    command
}

const TIMEOUT_ENV: &str = "BROK_CONSENT_STDIO_TIMEOUT_SECS";

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let output = brok(dir.path())
        .args(["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    dir
}

fn text(output: &std::process::Output) -> (String, String) {
    (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
}

/// A running `brok shard install --consent-stdio`.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr: Arc<Mutex<String>>,
    /// Every line of stdout seen so far, parsed.
    seen: Vec<Value>,
}

impl Session {
    fn start(dir: &Path, args: &[&str]) -> Self {
        Self::start_with(dir, args, &[])
    }

    fn start_with(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Self {
        let mut command = brok(dir);
        command.args(["shard", "install"]).args(args).arg("--consent-stdio");
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child =
            command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("starts brok");
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = Arc::new(Mutex::new(String::new()));
        let (mut pipe, sink) = (child.stderr.take().unwrap(), stderr.clone());
        std::thread::spawn(move || {
            let mut buffer = String::new();
            let _ = pipe.read_to_string(&mut buffer);
            *sink.lock().unwrap() = buffer;
        });
        let stdin = child.stdin.take();
        Self { child, stdin, lines, stderr, seen: Vec::new() }
    }

    /// The next event, which must be one line of JSON with an `event`.
    fn next(&mut self) -> Option<Value> {
        let line = self.lines.recv_timeout(Duration::from_secs(60)).ok()?;
        let value: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON ({e}): {line:?}"));
        assert!(value["event"].is_string(), "{line}");
        self.seen.push(value.clone());
        Some(value)
    }

    fn expect(&mut self, event: &str) -> Value {
        let value = self.next().unwrap_or_else(|| panic!("no `{event}` event; stderr: {}", self.stderr()));
        assert_eq!(value["event"], event, "{value}; stderr: {}", self.stderr());
        value
    }

    /// Reads up to and including the `consent` event; `progress` events come before it.
    fn consent(&mut self) -> Value {
        self.expect("start");
        loop {
            let value =
                self.next().unwrap_or_else(|| panic!("no consent; seen {:?}; stderr: {}", self.seen, self.stderr()));
            match value["event"].as_str().unwrap() {
                "progress" => {}
                "consent" => return value,
                other => panic!("`{other}` before consent: {value}"),
            }
        }
    }

    fn send(&mut self, line: &Value) {
        self.send_raw(&format!("{line}\n"));
    }

    fn send_raw(&mut self, text: &str) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        stdin.write_all(text.as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// The events up to the end of the output, and the exit status. The last event is `installed` or `error`.
    fn finish(mut self) -> (Vec<Value>, ExitStatus, String) {
        while self.next().is_some() {}
        let status = self.child.wait().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let stderr = self.stderr();
        (self.seen, status, stderr)
    }

    fn stderr(&self) -> String {
        self.stderr.lock().unwrap().clone()
    }
}

fn decision(consent: &Value, approve: Value, unverified: bool, widened: bool) -> Value {
    json!({
        "event": "decision", "id": consent["id"], "approve": approve,
        "allowUnverified": unverified, "acceptPermissionChanges": widened
    })
}

fn approve(consent: &Value) -> Value {
    decision(consent, json!(true), true, true)
}

/// The terminal event of a run, which must be the last of the output.
fn last(events: &[Value]) -> &Value {
    events.last().expect("some output")
}

fn shard_names(dir: &Path) -> Vec<String> {
    let out = brok(dir).args(["shard", "list"]).output().unwrap();
    text(&out).0.lines().filter(|l| l.contains("demo-shard")).map(str::to_owned).collect()
}

fn staging_is_empty(dir: &Path) -> bool {
    fn staging(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.file_name().is_some_and(|n| n == ".staging") {
                found.push(path);
            } else if path.is_dir() && !path.ends_with("target") && !path.ends_with(".git") {
                staging(&path, found);
            }
        }
    }
    let mut found = Vec::new();
    staging(dir, &mut found);
    found.iter().all(|s| std::fs::read_dir(s).map_or(true, |mut d| d.next().is_none()))
}

// ----- the mock Hub -----

fn program() -> &'static str {
    if cfg!(windows) { "bin/demo.exe" } else { "bin/demo" }
}

/// What the Hub says about one version of `acme/demo-shard`.
#[derive(Clone)]
struct Ver {
    number: &'static str,
    manifest: Value,
    decision: &'static str,
    package_moderation: &'static str,
    version_moderation: &'static str,
    provider: &'static str,
    publisher: Option<(bool, bool)>,
    /// The digest the Hub lists, when it is not the artifact's.
    listed: Option<String>,
    /// The version digest once the caller holds the artifact (`observedDigest` given).
    second_lookup: Option<String>,
    reason_message: &'static str,
    with_program: bool,
}

impl Ver {
    fn new(number: &'static str) -> Self {
        Self {
            number,
            manifest: json!({}),
            decision: "allow",
            package_moderation: "active",
            version_moderation: "active",
            provider: "github_releases",
            publisher: None,
            listed: None,
            second_lookup: None,
            reason_message: "No analysis.",
            with_program: true,
        }
    }

    fn artifact(&self) -> Vec<u8> {
        let mut manifest = json!({
            "name": "demo-shard", "version": self.number, "entrypoint": "bin/demo",
            "description": "Checks things", "repository": "https://github.com/acme/demo-shard",
            "permissions": { "filesystem": { "read": ["src/"] } },
            "subscribes_to": ["file:changed"], "publishes_to": ["demo:found"]
        });
        for (key, value) in self.manifest.as_object().cloned().unwrap_or_default() {
            manifest[key] = value;
        }
        let manifest = manifest.to_string();
        let mut files = vec![("shard.json", manifest.as_bytes().to_vec())];
        if self.with_program {
            files.push((program(), b"#!/bin/sh\necho demo\n".to_vec()));
        }
        let mut builder = tar::Builder::new(Vec::new());
        for (path, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, format!("package/{path}"), content.as_slice()).unwrap();
        }
        let raw = builder.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        Write::write_all(&mut gz, &raw).unwrap();
        gz.finish().unwrap()
    }

    fn digest(&self) -> String {
        format!("sha256:{}", hex::encode(Sha256::digest(self.artifact())))
    }
}

struct Hub {
    /// `http://127.0.0.1:port`
    origin: String,
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Hub {
    fn downloads(&self) -> usize {
        self.requests.lock().unwrap().iter().filter(|r| r.starts_with("/artifact/")).count()
    }

    fn any(&self) -> bool {
        !self.requests.lock().unwrap().is_empty()
    }
}

fn hub(versions: Vec<Ver>) -> Hub {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let requests: Arc<Mutex<Vec<String>>> = Arc::default();
    let (log, base) = (requests.clone(), origin.clone());
    let versions = Arc::new(versions);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (log, base, versions) = (log.clone(), base.clone(), versions.clone());
            std::thread::spawn(move || {
                let mut buffer = [0u8; 8192];
                let n = stream.read(&mut buffer).unwrap_or(0);
                let head = String::from_utf8_lossy(&buffer[..n]).into_owned();
                let target = head.split(' ').nth(1).unwrap_or("/").to_owned();
                log.lock().unwrap().push(target.clone());
                let path = target.split('?').next().unwrap().to_owned();
                let (status, body): (u16, Vec<u8>) = if let Some(number) = path.strip_prefix("/artifact/") {
                    match versions.iter().find(|v| v.number == number) {
                        Some(v) => (200, v.artifact()),
                        None => (404, b"{}".to_vec()),
                    }
                } else if let Some(rest) = path.strip_prefix("/api/v1/packages/acme/demo-shard/versions/") {
                    let wanted = rest.strip_suffix("/install").unwrap_or(rest);
                    let found =
                        if wanted == "latest" { versions.last() } else { versions.iter().find(|v| v.number == wanted) };
                    match found {
                        Some(v) => {
                            let listed = v.listed.clone().unwrap_or_else(|| v.digest());
                            let version_digest = match (&v.second_lookup, target.contains("observedDigest=")) {
                                (Some(moved), true) => moved.clone(),
                                _ => listed.clone(),
                            };
                            let mut info = json!({
                                "namespace": "acme", "name": "demo-shard", "version": v.number, "digest": version_digest,
                                "commitSha": "0123456789abcdef0123456789abcdef01234567", "official": false,
                                "packageModeration": v.package_moderation, "versionModeration": v.version_moderation,
                                "sources": [{
                                    "provider": v.provider, "externalId": "acme/demo-shard",
                                    "ref": format!("{base}/artifact/{}", v.number), "digest": listed, "platform": null
                                }],
                                "evidence": { "verdict": "passed", "analyzedDigest": listed, "checkerVersion": "0.1.0", "rulesetVersion": "1.0.0", "signatureVerified": false, "provenanceVerified": false, "policyPassed": true },
                                "policy": {
                                    "ruleset": { "id": "hub-policy", "version": "1.0.0" },
                                    "decision": v.decision, "tier": "community",
                                    "reasons": if v.decision == "allow" { json!([]) } else { json!([{ "code": "no_analysis", "severity": "warn", "message": v.reason_message }]) }
                                },
                                "installCommand": "brok shard install acme/demo-shard"
                            });
                            if let Some((verified, trusted)) = v.publisher {
                                info["publisher"] = json!({ "verified": verified, "trusted": trusted });
                            }
                            (200, info.to_string().into_bytes())
                        }
                        None => (
                            404,
                            json!({ "error": { "code": "not_found", "message": "no such version", "requestId": "r1" } })
                                .to_string()
                                .into_bytes(),
                        ),
                    }
                } else {
                    (
                        404,
                        json!({ "error": { "code": "not_found", "message": "no", "requestId": "r2" } })
                            .to_string()
                            .into_bytes(),
                    )
                };
                let head =
                    format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });
    Hub { url: format!("{origin}/api/v1"), origin, requests }
}

// ----- the protocol -----

const CODES: [&str; 13] = [
    "digest_mismatch",
    "not_found",
    "moderated",
    "deny",
    "publisher_not_allowed",
    "already_installed",
    "other_source",
    "build_needed",
    "declined",
    "hub_unreachable",
    "hub_not_default",
    "artifact_rejected",
    "failed",
];

fn is_string_or_null(value: &Value) -> bool {
    value.is_string() || value.is_null()
}

/// The field names and types of the `consent` table of the ADR.
fn check_consent_shape(consent: &Value) {
    let object = consent.as_object().expect("an object");
    let keys: Vec<&str> = object.keys().map(String::as_str).collect();
    for key in [
        "event",
        "id",
        "source",
        "shard",
        "hub",
        "publisher",
        "pinned",
        "digests",
        "verdict",
        "evidence",
        "permissions",
        "installed",
        "widened",
        "sandbox",
        "needs",
        "pockets",
        "display",
    ] {
        assert!(keys.contains(&key), "no `{key}` in {consent}");
    }
    let id = consent["id"].as_str().unwrap();
    assert!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{id}");
    assert!(matches!(consent["source"]["kind"].as_str(), Some("hub" | "git" | "path")));
    for key in ["name", "version"] {
        assert!(consent["shard"][key].is_string());
    }
    for key in ["description", "repository"] {
        assert!(is_string_or_null(&consent["shard"][key]), "{key}");
    }
    assert!(consent["pinned"].is_boolean());
    if !consent["hub"].is_null() {
        assert!(consent["hub"]["url"].is_string());
        assert!(matches!(consent["hub"]["urlSource"].as_str(), Some("default" | "flag" | "env")));
        let publisher = &consent["publisher"];
        assert!(publisher["namespace"].is_string());
        for key in ["verified", "trusted", "official", "firstInWorkspace"] {
            assert!(publisher[key].is_boolean(), "{key}");
        }
        for key in ["version", "artifact", "tree"] {
            assert!(
                consent["digests"][key].as_str().is_some_and(|d| d.starts_with("sha256:") || d.starts_with("tree-v1:"))
            );
        }
        let verdict = &consent["verdict"];
        assert!(matches!(verdict["decision"].as_str(), Some("allow" | "warn")));
        assert!(matches!(verdict["hubDecision"].as_str(), Some("allow" | "warn")));
        assert!(is_string_or_null(&verdict["localDecision"]) && verdict["tier"].is_string());
        assert!(is_string_or_null(&verdict["ruleset"]));
        for reason in verdict["reasons"].as_array().unwrap() {
            assert!(reason["code"].is_string() && reason["message"].is_string());
        }
    } else {
        assert!(consent["publisher"].is_null() && consent["digests"].is_null() && consent["verdict"].is_null());
    }
    for item in consent["evidence"].as_array().unwrap() {
        assert!(matches!(item["kind"].as_str(), Some("checker" | "signature" | "provenance")));
        assert!(matches!(item["status"].as_str(), Some("passed" | "failed" | "verified" | "not_verified" | "missing")));
        assert!(is_string_or_null(&item["detail"]));
    }
    for item in consent["permissions"].as_array().unwrap() {
        assert!(item["kind"].is_string() && item["items"].as_array().unwrap().iter().all(Value::is_string));
    }
    assert!(consent["installed"].is_null() || consent["installed"]["version"].is_string());
    assert!(consent["widened"].as_array().unwrap().iter().all(Value::is_string));
    let sandbox = &consent["sandbox"];
    assert!(matches!(
        sandbox["status"].as_str(),
        Some("enforced" | "partially_enforced" | "not_enforced" | "unsupported")
    ));
    assert!(sandbox["system"].is_string() && sandbox["detail"].is_string());
    assert!(
        consent["needs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|n| matches!(n.as_str(), Some("allow_unverified" | "accept_permission_changes")))
    );
    assert!(consent["display"].as_array().unwrap().iter().all(Value::is_string));
}

fn check_terminal_shape(event: &Value) {
    match event["event"].as_str().unwrap() {
        "installed" => {
            assert!(event["name"].is_string() && event["version"].is_string() && event["restartRequired"].is_boolean());
            assert!(is_string_or_null(&event["package"]));
        }
        "error" => {
            assert!(CODES.contains(&event["code"].as_str().unwrap()), "{event}");
            assert!(event["message"].is_string());
        }
        other => panic!("not a terminal event: {other}"),
    }
}

/// The sequence of a run: `start`, `progress`*, at most one `consent`, then exactly one terminal event.
fn check_sequence(events: &[Value]) {
    assert_eq!(events[0]["event"], "start");
    assert_eq!(events[0]["schema"], 1);
    assert_eq!(events[0]["brok"], env!("CARGO_PKG_VERSION"));
    let names: Vec<&str> = events.iter().map(|e| e["event"].as_str().unwrap()).collect();
    assert!(names.iter().filter(|n| **n == "consent").count() <= 1, "{names:?}");
    assert_eq!(names.iter().filter(|n| matches!(**n, "installed" | "error")).count(), 1, "{names:?}");
    assert!(matches!(*names.last().unwrap(), "installed" | "error"), "{names:?}");
    for event in events {
        match event["event"].as_str().unwrap() {
            "progress" => assert!(event["message"].is_string()),
            "consent" => check_consent_shape(event),
            "installed" | "error" => check_terminal_shape(event),
            "start" => {}
            other => panic!("unknown event {other}"),
        }
    }
}

// ----- golden files -----

fn golden(name: &str, value: &Value) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/consent-stdio").join(format!("{name}.json"));
    let text = format!("{}\n", serde_json::to_string_pretty(value).unwrap());
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &text).unwrap();
    }
    let stored = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e} (UPDATE_GOLDEN=1 writes it)", path.display()));
    // Compared as values: the order of the keys depends on the features serde_json is built with.
    let stored: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(&stored, value, "{name}: UPDATE_GOLDEN=1 rewrites {}", path.display());
}

/// The consent event with what depends on the machine or the run replaced.
fn normalized(consent: &Value, hub: &Hub) -> Value {
    let mut text = consent.to_string();
    for (from, to) in [
        (consent["id"].as_str().unwrap(), "<id>"),
        (hub.origin.as_str(), "<hub-origin>"),
        (consent["digests"]["version"].as_str().unwrap_or("<none>"), "<version-digest>"),
        (consent["digests"]["artifact"].as_str().unwrap_or("<none>"), "<artifact-digest>"),
        (consent["digests"]["tree"].as_str().unwrap_or("<none>"), "<tree-hash>"),
    ] {
        text = text.replace(from, to);
    }
    let mut value: Value = serde_json::from_str(&text).unwrap();
    // What the system enforces, and the lines that say it, differ by machine.
    value["sandbox"] = json!({ "status": "<status>", "system": "<system>", "detail": "<detail>" });
    let display: Vec<Value> = value["display"]
        .as_array()
        .unwrap()
        .iter()
        .take_while(|l| !l.as_str().unwrap().contains("os sandbox:"))
        // The staging folder is different on every run.
        .map(|l| {
            if l.as_str().unwrap().starts_with("  will copy:") { json!("  will copy:       <path>") } else { l.clone() }
        })
        .chain([json!("  <sandbox lines>")])
        .collect();
    value["display"] = Value::Array(display);
    value
}

// ----- tests -----

const SOURCE: &str = "acme/demo-shard@1.0.0";

#[test]
fn approving_installs_the_package_and_every_line_is_an_event() {
    let hub = hub(vec![Ver::new("1.0.0")]);
    let dir = workspace();
    let mut session = Session::start(dir.path(), &[SOURCE, "--hub", &hub.url]);
    let consent = session.consent();
    // Nothing is installed before the answer.
    assert!(shard_names(dir.path()).is_empty());
    assert_eq!(consent["source"], json!({ "kind": "hub", "package": "acme/demo-shard", "version": "1.0.0" }));
    assert_eq!(consent["shard"]["name"], "demo-shard");
    assert_eq!(consent["shard"]["description"], "Checks things");
    assert_eq!(consent["hub"], json!({ "url": hub.url, "urlSource": "flag" }));
    assert_eq!(
        consent["publisher"],
        json!({ "namespace": "acme", "verified": false, "trusted": false, "official": false, "firstInWorkspace": true })
    );
    assert_eq!(consent["pinned"], false);
    assert_eq!(consent["verdict"]["decision"], "allow");
    assert_eq!(consent["verdict"]["hubDecision"], "allow");
    assert_eq!(consent["verdict"]["localDecision"], "allow");
    assert_eq!(consent["needs"], json!([]));
    assert_eq!(consent["installed"], Value::Null);
    assert_eq!(consent["widened"], json!([]));
    assert_eq!(consent["digests"]["version"], Ver::new("1.0.0").digest());
    // A flag that is not needed is ignored.
    session.send(&approve(&consent));
    let (events, status, stderr) = session.finish();
    assert!(status.success(), "{stderr}");
    check_sequence(&events);
    let names: Vec<&str> = events.iter().map(|e| e["event"].as_str().unwrap()).collect();
    assert_eq!(names.first(), Some(&"start"));
    assert!(names.contains(&"progress"), "{names:?}");
    let done = last(&events);
    assert_eq!(done["event"], "installed");
    assert_eq!(
        (done["package"].as_str(), done["name"].as_str(), done["version"].as_str()),
        (Some("acme/demo-shard"), Some("demo-shard"), Some("1.0.0"))
    );
    assert_eq!(done["restartRequired"], true);
    assert_eq!(shard_names(dir.path()).len(), 1);
    assert!(staging_is_empty(dir.path()));

    // The version of brok changes with every release.
    golden("start", &json!({ "event": "start", "schema": events[0]["schema"], "brok": "<version>" }));
    golden("consent-allow", &normalized(&consent, &hub));
    golden("decision", &approve(&json!({ "id": "<id>" })));
    golden("installed", done);
}

#[test]
fn a_pinned_install_says_so_and_a_wrong_digest_is_refused_before_anything_else() {
    let hub = hub(vec![Ver::new("1.0.0")]);
    let digest = Ver::new("1.0.0").digest();
    let dir = workspace();
    let flag = format!("--expect-digest={digest}");
    let mut session = Session::start(dir.path(), &[SOURCE, &flag, "--hub", &hub.url]);
    let consent = session.consent();
    assert_eq!(consent["pinned"], true);
    session.send(&approve(&consent));
    let (events, status, _) = session.finish();
    assert!(status.success());
    assert_eq!(last(&events)["event"], "installed");

    let hub = self::hub(vec![Ver::new("1.0.0")]);
    let dir = workspace();
    let wrong = format!("--expect-digest=sha256:{}", "0".repeat(64));
    let session = Session::start(dir.path(), &[SOURCE, &wrong, "--hub", &hub.url]);
    let (events, status, _) = session.finish();
    check_sequence(&events);
    assert_eq!(status.code(), Some(1));
    assert_eq!(last(&events)["code"], "digest_mismatch");
    assert!(events.iter().all(|e| e["event"] != "consent"));
    assert_eq!(hub.downloads(), 0, "nothing downloaded");
    let mut error = last(&events).clone();
    error["message"] = json!(error["message"].as_str().unwrap().replace(&digest, "<version-digest>"));
    golden("error", &error);

    // The digest moves between the two lookups.
    let mut moving = Ver::new("1.0.0");
    moving.second_lookup = Some(format!("sha256:{}", "1".repeat(64)));
    let hub = self::hub(vec![moving]);
    let dir = workspace();
    let flag = format!("--expect-digest={digest}");
    let session = Session::start(dir.path(), &[SOURCE, &flag, "--hub", &hub.url]);
    let (events, status, _) = session.finish();
    check_sequence(&events);
    assert_eq!((status.code(), last(&events)["code"].as_str()), (Some(1), Some("digest_mismatch")));
    assert!(events.iter().all(|e| e["event"] != "consent"));
    assert!(shard_names(dir.path()).is_empty());
    assert!(staging_is_empty(dir.path()));
}

#[test]
fn every_way_of_not_approving_is_declined_and_installs_nothing() {
    let long = format!("{}\n", "x".repeat(5000));
    type Reply = Box<dyn Fn(&mut Session, &Value)>;
    let cases: Vec<(&str, Reply)> = vec![
        ("approve false", Box::new(|s, c| s.send(&decision(c, json!(false), true, true)))),
        ("approve not a boolean", Box::new(|s, c| s.send(&decision(c, json!("true"), true, true)))),
        (
            "wrong id",
            Box::new(|s, _| {
                s.send(&json!({ "event": "decision", "id": "0".repeat(32), "approve": true, "allowUnverified": true, "acceptPermissionChanges": true }));
            }),
        ),
        ("another event", Box::new(|s, c| s.send(&json!({ "event": "other", "id": c["id"], "approve": true })))),
        ("invalid JSON", Box::new(|s, _| s.send_raw("{ not json\n"))),
        ("not an object", Box::new(|s, _| s.send_raw("true\n"))),
        ("an empty line", Box::new(|s, _| s.send_raw("\n"))),
        ("a line that is too long", Box::new(move |s, _| s.send_raw(&long))),
        ("end of input", Box::new(|s, _| s.close_stdin())),
        (
            "a second line",
            Box::new(|s, c| {
                let line = approve(c);
                s.send_raw(&format!("{line}\n{line}\n"));
            }),
        ),
    ];
    for (name, reply) in cases {
        let hub = hub(vec![Ver::new("1.0.0")]);
        let dir = workspace();
        let mut session = Session::start(dir.path(), &[SOURCE, "--hub", &hub.url]);
        let consent = session.consent();
        reply(&mut session, &consent);
        let (events, status, stderr) = session.finish();
        check_sequence(&events);
        assert_eq!((status.code(), last(&events)["code"].as_str()), (Some(1), Some("declined")), "{name}: {stderr}");
        assert!(events.iter().all(|e| e["event"] != "installed"), "{name}");
        assert!(shard_names(dir.path()).is_empty(), "{name}");
        assert!(staging_is_empty(dir.path()), "{name}: the staging folder is removed");
    }
}

#[test]
fn no_answer_within_the_time_is_declined() {
    let hub = hub(vec![Ver::new("1.0.0")]);
    let dir = workspace();
    let mut session = Session::start_with(dir.path(), &[SOURCE, "--hub", &hub.url], &[(TIMEOUT_ENV, "1")]);
    let consent = session.consent();
    assert_eq!(consent["event"], "consent");
    // stdin stays open and nothing is sent.
    let started = std::time::Instant::now();
    let (events, status, _) = session.finish();
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!((status.code(), last(&events)["code"].as_str()), (Some(1), Some("declined")));
    assert!(shard_names(dir.path()).is_empty());
    assert!(staging_is_empty(dir.path()));
}

#[test]
fn a_killed_brok_installs_nothing() {
    let hub = hub(vec![Ver::new("1.0.0")]);
    let dir = workspace();
    let mut session = Session::start(dir.path(), &[SOURCE, "--hub", &hub.url]);
    let _ = session.consent();
    session.child.kill().unwrap();
    session.child.wait().unwrap();
    assert!(shard_names(dir.path()).is_empty());
}

#[test]
fn a_warn_verdict_needs_its_own_approval_and_the_lock_remembers_it() {
    let mut warn = Ver::new("1.0.0");
    warn.decision = "warn";
    let hub = hub(vec![warn]);
    let dir = workspace();
    // Without the flag in the answer: declined.
    let mut session = Session::start(dir.path(), &[SOURCE, "--hub", &hub.url]);
    let consent = session.consent();
    assert_eq!(consent["needs"], json!(["allow_unverified"]));
    assert_eq!(consent["verdict"]["decision"], "warn");
    assert_eq!(consent["verdict"]["reasons"][0]["code"], "no_analysis");
    session.send(&decision(&consent, json!(true), false, true));
    let (events, status, _) = session.finish();
    assert_eq!((status.code(), last(&events)["code"].as_str()), (Some(1), Some("declined")));
    assert!(shard_names(dir.path()).is_empty());

    // With it: installed, and shards.lock says `--allow-unverified` was given.
    let mut session = Session::start(dir.path(), &[SOURCE, "--hub", &hub.url]);
    let consent = session.consent();
    session.send(&decision(&consent, json!(true), true, false));
    let (events, status, stderr) = session.finish();
    assert!(status.success(), "{stderr}");
    assert_eq!(last(&events)["event"], "installed");
    let info = text(&brok(dir.path()).args(["shard", "info", "demo-shard"]).output().unwrap()).0;
    assert!(info.contains("installed with --allow-unverified"), "{info}");
    golden("consent-warn", &normalized(&consent, &hub));
}

#[test]
fn an_update_that_asks_for_more_needs_its_own_approval() {
    let wider = json!({ "permissions": { "filesystem": { "read": ["src/", "secrets/"], "write": ["out/"] }, "network": true } });
    let mut second = Ver::new("1.1.0");
    second.manifest = wider;
    second.decision = "warn";
    let hub = hub(vec![Ver::new("1.0.0"), second]);
    let dir = workspace();
    let mut session = Session::start(dir.path(), &[SOURCE, "--hub", &hub.url]);
    let consent = session.consent();
    session.send(&approve(&consent));
    assert!(session.finish().1.success());

    let update = "acme/demo-shard@1.1.0";
    // Both approvals are needed, in this order; one of them is not enough.
    let mut session = Session::start(dir.path(), &[update, "--hub", &hub.url]);
    let consent = session.consent();
    assert_eq!(consent["needs"], json!(["allow_unverified", "accept_permission_changes"]));
    assert_eq!(consent["installed"], json!({ "version": "1.0.0" }));
    assert_eq!(consent["publisher"]["firstInWorkspace"], false);
    let widened: Vec<&str> = consent["widened"].as_array().unwrap().iter().map(|w| w.as_str().unwrap()).collect();
    assert!(!widened.is_empty() && widened.iter().any(|w| w.contains("secrets/")), "{widened:?}");
    golden("consent-update", &normalized(&consent, &hub));
    session.send(&decision(&consent, json!(true), true, false));
    let (events, status, _) = session.finish();
    assert_eq!((status.code(), last(&events)["code"].as_str()), (Some(1), Some("declined")));
    let info = text(&brok(dir.path()).args(["shard", "info", "demo-shard"]).output().unwrap()).0;
    assert!(info.contains("1.0.0"), "still the old version: {info}");

    let mut session = Session::start(dir.path(), &[update, "--hub", &hub.url]);
    let consent = session.consent();
    session.send(&decision(&consent, json!(true), true, true));
    let (events, status, stderr) = session.finish();
    assert!(status.success(), "{stderr}");
    assert_eq!(last(&events)["version"], "1.1.0");
}

#[test]
fn refusals_that_need_no_person_end_in_an_error_event_without_a_consent_event() {
    fn run(versions: Vec<Ver>, source: &str, extra: &[&str]) -> (Hub, Vec<Value>, ExitStatus, tempfile::TempDir) {
        let hub = hub(versions);
        let dir = workspace();
        let mut args = vec![source, "--hub", hub.url.as_str()];
        args.extend_from_slice(extra);
        let session = Session::start(dir.path(), &args);
        let (events, status, _) = session.finish();
        check_sequence(&events);
        assert_eq!(status.code(), Some(1));
        assert!(events.iter().all(|e| e["event"] != "consent"), "{events:?}");
        assert!(shard_names(dir.path()).is_empty());
        assert!(staging_is_empty(dir.path()));
        (hub, events, status, dir)
    }
    let code = |events: &[Value]| last(events)["code"].as_str().unwrap().to_owned();

    let mut deny = Ver::new("1.0.0");
    deny.decision = "deny";
    let (hub, events, ..) = run(vec![deny], SOURCE, &[]);
    assert_eq!(code(&events), "deny");
    assert_eq!(hub.downloads(), 0);

    for (package, version) in [("suspended", "active"), ("active", "blocked"), ("active", "quarantined")] {
        let mut moderated = Ver::new("1.0.0");
        moderated.package_moderation = package;
        moderated.version_moderation = version;
        let (hub, events, ..) = run(vec![moderated], SOURCE, &[]);
        assert_eq!(code(&events), "moderated", "{package} {version}");
        if version == "quarantined" {
            // The editor cannot carry the acknowledgement: it names the next step, in a terminal (ADR 0042).
            let message = last(&events)["message"].as_str().unwrap().to_owned();
            assert!(message.contains("brok shard install acme/demo-shard@1.0.0 --allow-quarantined"), "{message}");
            assert!(!message.contains("--yes") && message.contains("terminal"), "{message}");
        }
        assert_eq!(hub.downloads(), 0);
    }

    let mut unknown = Ver::new("1.0.0");
    unknown.decision = "maybe";
    let (_, events, ..) = run(vec![unknown], SOURCE, &[]);
    assert_eq!(code(&events), "failed");

    let (_, events, ..) = run(vec![Ver::new("1.0.0")], "acme/demo-shard@9.9.9", &[]);
    assert_eq!(code(&events), "not_found");

    let mut elsewhere = Ver::new("1.0.0");
    elsewhere.provider = "npm";
    let (hub, events, ..) = run(vec![elsewhere], SOURCE, &[]);
    assert_eq!(code(&events), "publisher_not_allowed");
    assert_eq!(hub.downloads(), 0);

    let mut build = Ver::new("1.0.0");
    build.with_program = false;
    build.manifest = json!({ "build": { "command": ["make"], "artifact": "bin/demo" } });
    let (_, events, ..) = run(vec![build], SOURCE, &[]);
    assert_eq!(code(&events), "build_needed");

    let mut swapped = Ver::new("1.0.0");
    swapped.listed = Some(format!("sha256:{}", "2".repeat(64)));
    let (_, events, ..) = run(vec![swapped], SOURCE, &[]);
    assert_eq!(code(&events), "artifact_rejected");

    // A Hub that is not there.
    let dir = workspace();
    let session = Session::start(dir.path(), &[SOURCE, "--hub", "http://127.0.0.1:1/api/v1"]);
    let (events, status, _) = session.finish();
    assert_eq!((status.code(), last(&events)["code"].as_str()), (Some(1), Some("hub_unreachable")));
}

#[test]
fn an_installed_version_or_another_source_is_refused_before_the_consent() {
    let hub = hub(vec![Ver::new("1.0.0")]);
    let dir = workspace();
    let mut session = Session::start(dir.path(), &[SOURCE, "--hub", &hub.url]);
    let consent = session.consent();
    session.send(&approve(&consent));
    assert!(session.finish().1.success());
    let session = Session::start(dir.path(), &[SOURCE, "--hub", &hub.url]);
    let (events, status, _) = session.finish();
    assert_eq!((status.code(), last(&events)["code"].as_str()), (Some(1), Some("already_installed")));
    assert!(events.iter().all(|e| e["event"] != "consent"));

    // The name is a shard from a folder.
    let hub = self::hub(vec![Ver::new("1.0.0")]);
    let dir = workspace();
    let local = dir.path().join("local-demo");
    std::fs::create_dir_all(local.join("skills/note")).unwrap();
    std::fs::write(
        local.join("shard.json"),
        r#"{"name":"demo-shard","version":"0.0.1","description":"d","runtime":"native","skills":["skills/note"]}"#,
    )
    .unwrap();
    std::fs::write(local.join("skills/note/SKILL.md"), "---\nname: note\ndescription: Notes\n---\nWrite.\n").unwrap();
    let out = brok(dir.path()).args(["shard", "install", "--yes", local.to_str().unwrap()]).output().unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    let session = Session::start(dir.path(), &[SOURCE, "--hub", &hub.url]);
    let (events, status, _) = session.finish();
    assert_eq!((status.code(), last(&events)["code"].as_str()), (Some(1), Some("other_source")));
    assert!(events.iter().all(|e| e["event"] != "consent"));
}

#[test]
fn a_hub_chosen_by_the_repository_is_refused_but_the_users_own_choice_is_not() {
    let hub = hub(vec![Ver::new("1.0.0")]);
    let dir = workspace();
    let config = dir.path().join(".brokspace/brok.yml");
    let mut yaml = std::fs::read_to_string(&config).unwrap();
    yaml.push_str(&format!("\nhub:\n  url: {}\n", hub.url));
    std::fs::write(&config, yaml).unwrap();

    // hub.url in brok.yml: refused before any request, with `start` first.
    let session = Session::start(dir.path(), &[SOURCE]);
    let (events, status, _) = session.finish();
    check_sequence(&events);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!((status.code(), last(&events)["code"].as_str()), (Some(1), Some("hub_not_default")));
    assert!(last(&events)["message"].as_str().unwrap().contains("terminal"));
    assert!(!hub.any(), "the Hub was not asked");
    assert!(shard_names(dir.path()).is_empty());

    // The flag and the environment are the person's own: the config does not matter then.
    let mut session = Session::start(dir.path(), &[SOURCE, "--hub", &hub.url]);
    let consent = session.consent();
    assert_eq!(consent["hub"]["urlSource"], "flag");
    session.send(&approve(&consent));
    assert!(session.finish().1.success());

    let other = self::hub(vec![Ver::new("1.0.0")]);
    let dir = workspace();
    let config = dir.path().join(".brokspace/brok.yml");
    let mut yaml = std::fs::read_to_string(&config).unwrap();
    yaml.push_str(&format!("\nhub:\n  url: {}\n", hub.url));
    std::fs::write(&config, yaml).unwrap();
    let mut session = Session::start_with(dir.path(), &[SOURCE], &[("BROK_HUB_URL", other.url.as_str())]);
    let consent = session.consent();
    assert_eq!(consent["hub"], json!({ "url": other.url, "urlSource": "env" }));
    session.send(&decision(&consent, json!(false), false, false));
    assert_eq!(last(&session.finish().0)["code"], "declined");
}

#[test]
fn a_default_or_env_hub_is_named_in_the_consent() {
    let hub = hub(vec![Ver::new("1.0.0")]);
    let dir = workspace();
    let mut session = Session::start_with(dir.path(), &[SOURCE], &[("BROK_HUB_URL", hub.url.as_str())]);
    let consent = session.consent();
    assert_eq!(consent["hub"], json!({ "url": hub.url, "urlSource": "env" }));
    session.send(&decision(&consent, json!(false), false, false));
    assert_eq!(last(&session.finish().0)["code"], "declined");
}

#[test]
fn flags_that_decide_for_the_person_are_usage_errors_with_no_events() {
    let hub = hub(vec![Ver::new("1.0.0")]);
    let dir = workspace();
    for flag in [
        "--yes",
        "-y",
        "--force",
        "--allow-unverified",
        "--allow-quarantined",
        "--allow-build",
        "--accept-permission-changes",
    ] {
        let out = brok(dir.path())
            .args(["shard", "install", SOURCE, "--hub", &hub.url, "--consent-stdio", flag])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{flag}: {:?}", text(&out));
        assert!(out.stdout.is_empty(), "{flag}: nothing on stdout");
    }
    // A pin that does not fit the source.
    let out = brok(dir.path())
        .args([
            "shard",
            "install",
            "acme/demo-shard",
            "--expect-digest",
            &Ver::new("1.0.0").digest(),
            "--consent-stdio",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert!(!hub.any());
}

#[test]
fn text_from_the_package_and_the_hub_loses_control_and_bidirectional_characters() {
    let mut nasty = Ver::new("1.0.0");
    nasty.decision = "warn";
    nasty.reason_message = "ok\u{1b}[31m red \u{202e}gnp.exe\u{2066} \nnext";
    nasty.manifest = json!({
        "description": format!("Does \u{1b}[2J things\u{202e}\r\nnew line\u{7}{}", "d".repeat(6000)),
        "repository": "https://example.com/\u{202e}x",
        "permissions": { "filesystem": { "read": ["src/\u{1b}[8m"] } }
    });
    let hub = hub(vec![nasty]);
    let dir = workspace();
    let mut session = Session::start(dir.path(), &[SOURCE, "--hub", &hub.url]);
    let consent = session.consent();
    let wire = consent.to_string();
    for bad in ['\u{1b}', '\u{202e}', '\u{2066}', '\u{7}', '\r', '\n'] {
        assert!(!wire.contains(bad), "{bad:?} in {wire}");
    }
    // Control characters are only removed: what is left is still there, and long text is cut.
    assert!(consent["shard"]["description"].as_str().unwrap().starts_with("Does [2J thingsnew line"));
    assert_eq!(consent["shard"]["description"].as_str().unwrap().chars().count(), 4096);
    assert_eq!(consent["shard"]["repository"], "https://example.com/x");
    assert_eq!(consent["verdict"]["reasons"][0]["message"], "ok[31m red gnp.exe next");
    for line in consent["display"].as_array().unwrap() {
        assert!(line.as_str().unwrap().chars().count() <= 4096 + 2);
    }
    session.send(&decision(&consent, json!(false), false, false));
    let (events, ..) = session.finish();
    for event in &events {
        assert!(!event.to_string().contains('\u{202e}'));
    }
}

#[test]
fn a_directory_is_installed_the_same_way_with_the_hub_fields_null() {
    let dir = workspace();
    let local = dir.path().join("local-demo");
    std::fs::create_dir_all(local.join("skills/note")).unwrap();
    std::fs::write(
        local.join("shard.json"),
        r#"{"name":"local-demo","version":"0.1.0","description":"A local one","runtime":"native","skills":["skills/note"]}"#,
    )
    .unwrap();
    std::fs::write(local.join("skills/note/SKILL.md"), "---\nname: note\ndescription: Notes\n---\nWrite.\n").unwrap();
    let source = local.to_str().unwrap();
    let mut session = Session::start(dir.path(), &[source]);
    let consent = session.consent();
    check_consent_shape(&consent);
    assert_eq!(consent["source"]["kind"], "path");
    assert!(
        consent["hub"].is_null()
            && consent["publisher"].is_null()
            && consent["digests"].is_null()
            && consent["verdict"].is_null()
    );
    assert_eq!(consent["evidence"], json!([]));
    assert_eq!(consent["needs"], json!([]));
    assert_eq!(consent["sandbox"]["status"], "not_enforced");
    session.send(&approve(&consent));
    let (events, status, stderr) = session.finish();
    assert!(status.success(), "{stderr}");
    check_sequence(&events);
    assert_eq!(last(&events)["name"], "local-demo");
    assert_eq!(last(&events)["restartRequired"], false);
    golden("consent-path", &{
        let mut value = normalized(&consent, &hub(vec![]));
        value["source"]["path"] = json!("<path>");
        value["display"] = json!(["<display>"]);
        value
    });

    // Declining a directory installs nothing either.
    let other = local.parent().unwrap().join("other");
    std::fs::create_dir_all(other.join("skills/note")).unwrap();
    std::fs::write(
        other.join("shard.json"),
        r#"{"name":"other-one","version":"0.1.0","description":"d","runtime":"native","skills":["skills/note"]}"#,
    )
    .unwrap();
    std::fs::write(other.join("skills/note/SKILL.md"), "---\nname: note\ndescription: Notes\n---\nWrite.\n").unwrap();
    let mut session = Session::start(dir.path(), &[other.to_str().unwrap()]);
    let _ = session.consent();
    session.close_stdin();
    let (events, status, _) = session.finish();
    assert_eq!((status.code(), last(&events)["code"].as_str()), (Some(1), Some("declined")));
    assert!(!text(&brok(dir.path()).args(["shard", "list"]).output().unwrap()).0.contains("other-one"));
}

#[test]
fn a_context_shard_carries_its_pockets_in_the_consent() {
    let dir = workspace();
    let made = brok(dir.path())
        .args(["shard", "new", "acme-context", "--contexts-only", "--description", "Acme conventions"])
        .output()
        .unwrap();
    assert!(made.status.success(), "{}", text(&made).1);
    let local = dir.path().join("acme-context");
    let mut session = Session::start(dir.path(), &[local.to_str().unwrap()]);
    let consent = session.consent();
    check_consent_shape(&consent);
    let pockets = consent["pockets"].as_array().unwrap();
    assert!(!pockets.is_empty(), "{consent}");
    for pocket in pockets {
        assert!(pocket["name"].is_string() && pocket["path"].is_string(), "{pocket}");
        assert!(pocket["items"].is_u64() && pocket["tokens"].is_u64() && pocket["budgetTokens"].is_u64());
        assert!(pocket["sourceDigest"].is_string(), "{pocket}");
    }
    assert_eq!(consent["sandbox"]["status"], "not_enforced");
    session.send(&approve(&consent));
    let (events, status, stderr) = session.finish();
    assert!(status.success(), "{stderr}");
    check_sequence(&events);
    golden("consent-context", &{
        let mut value = normalized(&consent, &hub(vec![]));
        value["source"]["path"] = json!("<path>");
        value["pockets"][0]["sourceDigest"] = json!("<digest>");
        value["display"] = json!(["<display>"]);
        value
    });
}

#[test]
fn the_activity_log_records_the_approval_as_consent_stdio() {
    let hub = hub(vec![Ver::new("1.0.0")]);
    let dir = workspace();
    assert!(brok(dir.path()).args(["config", "set", "debug.shard_log", "true"]).output().unwrap().status.success());
    let mut session = Session::start(dir.path(), &[SOURCE, "--hub", &hub.url]);
    let consent = session.consent();
    session.send(&approve(&consent));
    assert!(session.finish().1.success());
    let home = std::env::var_os("BROKSPACE_HOME").map_or_else(|| dir.path().join(".home"), Into::into);
    let id = std::fs::read_to_string(dir.path().join(".brokspace/id")).unwrap();
    let log = home.join("workspaces").join(id.trim()).join("audit/shards.jsonl");
    let line = std::fs::read_to_string(log).unwrap();
    let event: Value = serde_json::from_str(line.lines().next().unwrap()).unwrap();
    assert_eq!(
        (event["event"].as_str(), event["approval"].as_str()),
        (Some("installed"), Some("consent-stdio")),
        "{event}"
    );
}
