//! `brok shard search | info | install | update | verify | publish` on the command line, against a mock Shard Hub on
//! this machine. The client and the checks are tested in `brok-shard`; this is what a person sees and the exit codes.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn brok(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
    command
        .current_dir(dir)
        .env("BROK_MODELS_DIR", dir.join(".models"))
        .env("BROK_CONFIG_DIR", dir.join(".config"))
        .env("NO_COLOR", "1")
        .env("BROK_SECRET_STORE", "file")
        .env_remove("BROK_HUB_REPORT_INSTALLS")
        .env_remove("BROK_HUB_URL")
        .env_remove("BROK_HUB_TOKEN");
    if std::env::var_os("BROKSPACE_HOME").is_none() {
        command.env("BROKSPACE_HOME", dir.join(".home"));
    }
    command
}

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let output = brok(dir.path())
        .args(["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    dir
}

fn text(output: &Output) -> (String, String) {
    (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
}

fn program() -> &'static str {
    if cfg!(windows) { "bin/demo.exe" } else { "bin/demo" }
}

fn artifact() -> Vec<u8> {
    let manifest = json!({
        "name": "demo-shard", "version": "1.0.0", "entrypoint": "bin/demo",
        "permissions": { "filesystem": { "read": ["src/"] } },
        "subscribes_to": ["file:changed"], "publishes_to": ["demo:found"]
    })
    .to_string();
    let mut builder = tar::Builder::new(Vec::new());
    for (path, content) in [("shard.json", manifest.as_bytes()), (program(), b"#!/bin/sh\necho demo\n".as_slice())] {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder.append_data(&mut header, format!("package/{path}"), content).unwrap();
    }
    let raw = builder.into_inner().unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut gz, &raw).unwrap();
    gz.finish().unwrap()
}

/// A Hub on this machine. `decision` and `moderation` are what it says about version 1.0.0; requests are logged.
/// The decision `deny+warn` is a quarantined version whose evidence is also missing (two reasons).
struct Hub {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

fn hub(decision: &'static str, version_moderation: &'static str) -> Hub {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let requests: Arc<Mutex<Vec<String>>> = Arc::default();
    let (log, base) = (requests.clone(), origin.clone());
    let bytes = artifact();
    let digest = format!("sha256:{}", hex::encode(Sha256::digest(&bytes)));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (log, base, bytes, digest) = (log.clone(), base.clone(), bytes.clone(), digest.clone());
            std::thread::spawn(move || {
                let head = read_request(&mut stream);
                let target = head.split(' ').nth(1).unwrap_or("/").to_owned();
                log.lock().unwrap().push(target.clone());
                let body = head.split_once("\r\n\r\n").map(|(_, body)| body.to_owned()).unwrap_or_default();
                if !body.is_empty() {
                    log.lock().unwrap().push(format!("BODY {body}"));
                }
                let path = target.split('?').next().unwrap();
                let (status, body): (u16, Vec<u8>) = if path == "/artifact" {
                    (200, bytes)
                } else if path == "/api/v1/packages" {
                    let page = json!({ "items": [{
                        "namespace": "acme", "name": "demo-shard", "displayName": "Demo", "description": "A demo \u{1b}[31mshard",
                        "contentTypes": ["shard"], "latestVersion": "1.0.0",
                        "trust": { "unverified": true, "quarantined": false, "blocked": false, "signals": [] }
                    }], "nextCursor": null });
                    (200, page.to_string().into_bytes())
                } else if path == "/api/v1/packages/acme/demo-shard" {
                    let detail = json!({
                        "namespace": "acme", "name": "demo-shard", "displayName": "Demo", "description": "A demo shard",
                        "contentTypes": ["shard"], "latestVersion": "1.0.0", "license": "MIT",
                        "trust": { "unverified": true, "quarantined": false, "blocked": false, "signals": [] },
                        "versions": [{ "version": "1.1.0", "publishedAt": "2026-12-10T09:00:00Z", "tags": ["latest"], "moderation": "quarantined" }, { "version": "1.0.0", "publishedAt": "2026-12-01T09:00:00Z", "digest": digest }]
                    });
                    (200, detail.to_string().into_bytes())
                } else if path.starts_with("/api/v1/packages/acme/demo-shard/versions/") && path.ends_with("/install") {
                    let info = json!({
                        "namespace": "acme", "name": "demo-shard", "version": "1.0.0", "digest": digest,
                        "packageModeration": "active", "versionModeration": version_moderation,
                        "sources": [{ "provider": "github_releases", "externalId": "acme/demo-shard", "ref": format!("{base}/artifact"), "digest": digest }],
                        "evidence": { "verdict": "passed", "analyzedDigest": digest, "policyPassed": true, "checkerVersion": "0.1.0", "rulesetVersion": "1.0.0", "signatureVerified": false, "provenanceVerified": false },
                        "policy": { "ruleset": { "id": "hub-policy", "version": "1.0.0" }, "decision": if decision == "deny+warn" { "deny" } else { decision }, "tier": "community",
                            "reasons": if decision == "allow" { json!([]) }
                                else if decision == "deny+warn" { json!([{ "code": "quarantined", "severity": "deny", "message": "Quarantined pending review." }, { "code": "no_analysis", "severity": "warn", "message": "No analysis." }]) }
                                else if decision == "deny" && version_moderation == "quarantined" { json!([{ "code": "quarantined", "severity": "deny", "message": "Quarantined pending review." }]) }
                                else { json!([{ "code": "no_analysis", "severity": "warn", "message": "No analysis." }]) } },
                        "installCommand": "brok shard install acme/demo-shard"
                    });
                    (200, info.to_string().into_bytes())
                } else if path == "/api/v1/packages/acme/demo-shard/versions/1.0.0/installs"
                    && head.starts_with("POST ")
                {
                    let report = json!({ "counted": true, "receipt": RECEIPT, "receiptExpiresAt": "2027-06-01T00:00:00Z",
                        "stats": { "installs": 1, "upvotes": 0, "downvotes": 0 } });
                    (200, report.to_string().into_bytes())
                } else if path == "/api/v1/packages/acme/demo-shard/versions/1.0.0/vote" && head.starts_with("PUT ") {
                    if body.contains(RECEIPT) && body.contains("\"up\"") {
                        (
                            200,
                            json!({ "vote": "up", "stats": { "installs": 1, "upvotes": 1, "downvotes": 0 } })
                                .to_string()
                                .into_bytes(),
                        )
                    } else {
                        (
                            401,
                            json!({ "error": { "code": "unauthorized", "message": "bad receipt" } })
                                .to_string()
                                .into_bytes(),
                        )
                    }
                } else {
                    (
                        404,
                        json!({ "error": { "code": "not_found", "message": "no such thing", "requestId": "r1" } })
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
    Hub { url: format!("{origin}/api/v1"), requests }
}

#[test]
fn search_and_info_show_the_hub_without_trusting_its_text() {
    let hub = hub("allow", "active");
    let dir = tempfile::tempdir().unwrap();
    let out =
        brok(dir.path()).args(["shard", "search", "demo", "--type", "shard", "--hub", &hub.url]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("acme/demo-shard") && stdout.contains("unverified"), "{stdout}");
    assert!(!stdout.contains('\u{1b}'), "terminal escapes from the Hub are shown escaped: {stdout:?}");
    assert!(hub.requests.lock().unwrap().iter().any(|r| r.contains("q=demo") && r.contains("type=shard")));

    let json_out = brok(dir.path()).args(["shard", "search", "--json", "--hub", &hub.url]).output().unwrap();
    let parsed: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(parsed["items"][0]["name"], "demo-shard");

    let out = brok(dir.path()).args(["shard", "info", "acme/demo-shard", "--hub", &hub.url]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    for needle in [
        "verdict:     allow",
        "hub-policy",
        "signature not verified",
        "acme (not verified, not trusted, not official)",
        "not a claim that the package is safe",
    ] {
        assert!(stdout.contains(needle), "{needle}: {stdout}");
    }
}

#[test]
fn install_then_verify_then_a_changed_file_fails_verify() {
    let hub = hub("allow", "active");
    let dir = workspace();
    // A terminal is needed to approve, or --yes.
    let out = brok(dir.path()).args(["shard", "install", "acme/demo-shard", "--hub", &hub.url]).output().unwrap();
    assert!(!out.status.success());
    assert!(text(&out).1.contains("--yes"), "{:?}", text(&out));
    assert!(
        hub.requests.lock().unwrap().iter().all(|r| r != "/artifact"),
        "nothing is downloaded when there is no way to approve"
    );

    let out =
        brok(dir.path()).args(["shard", "install", "acme/demo-shard", "--yes", "--hub", &hub.url]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Installed demo-shard 1.0.0"), "{stdout}");

    let info = text(&brok(dir.path()).args(["shard", "info", "demo-shard"]).output().unwrap()).0;
    for needle in
        ["hub:     acme/demo-shard", "artifact sha256:", "tree:    tree-v1:sha256:", "verdict: allow", "sandbox: "]
    {
        assert!(info.contains(needle), "{needle}: {info}");
    }
    // `binary:` is `<shards>/demo-shard/bin/demo`: the lock is in `<shards>`.
    let binary = info.lines().find_map(|l| l.strip_prefix("binary:  ")).expect("binary line");
    let installed = Path::new(binary).parent().unwrap().parent().unwrap().to_path_buf();
    let lock: Value =
        serde_json::from_slice(&std::fs::read(installed.parent().unwrap().join("shards.lock")).unwrap()).unwrap();
    assert_eq!(lock["version"], 2);
    assert_eq!(lock["shards"]["demo-shard"]["hub"]["verdict"]["decision"], "allow");

    let out = brok(dir.path()).args(["shard", "verify", "demo-shard"]).output().unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    let out = brok(dir.path())
        .args(["shard", "verify", "demo-shard", "--online", "--hub", &hub.url, "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    assert_eq!(serde_json::from_slice::<Value>(&out.stdout).unwrap()[0]["ok"], true);

    std::fs::write(installed.join(program()), b"changed").unwrap();
    let out = brok(dir.path()).args(["shard", "verify", "demo-shard"]).output().unwrap();
    assert!(!out.status.success());
    assert!(text(&out).0.contains("does not match the SHA-256"), "{:?}", text(&out));

    // Nothing to update: the Hub has no newer version.
    let out = brok(dir.path()).args(["shard", "update", "--check", "--hub", &hub.url]).output().unwrap();
    assert!(text(&out).0.contains("up to date"), "{:?}", text(&out));
}

#[test]
fn a_package_the_hub_denies_or_a_blocked_version_is_refused_with_every_flag() {
    for (decision, moderation) in [("deny", "active"), ("allow", "blocked"), ("allow", "quarantined")] {
        let hub = hub(decision, moderation);
        let dir = workspace();
        let args = [
            "shard",
            "install",
            "acme/demo-shard",
            "--yes",
            "--allow-unverified",
            "--allow-build",
            "--force",
            "--accept-permission-changes",
            "--hub",
        ];
        let out = brok(dir.path()).args(args).arg(&hub.url).output().unwrap();
        assert!(!out.status.success(), "{decision} {moderation}");
        assert!(hub.requests.lock().unwrap().iter().all(|r| r != "/artifact"), "{decision} {moderation}: downloaded");
        let listed = text(&brok(dir.path()).args(["shard", "list"]).output().unwrap()).0;
        assert!(listed.contains("No shards installed"), "{listed}");
    }
}

#[test]
fn a_quarantined_version_needs_the_flag_and_it_opens_nothing_else() {
    // The Hub's real answer for a quarantined version: `deny`, for that one reason.
    let hub = hub("deny", "quarantined");
    let dir = workspace();
    let downloaded = || hub.requests.lock().unwrap().iter().any(|r| r == "/artifact");

    // Without the flag, even with every other: refused before any download, with what to do and where to read.
    let out = brok(dir.path())
        .args(["shard", "install", "acme/demo-shard", "--yes", "--allow-unverified", "--force", "--hub", &hub.url])
        .output()
        .unwrap();
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    for needle in ["quarantined", "--allow-quarantined", "docs/shards.md#quarantined-packages", "Nothing was installed"]
    {
        assert!(stderr.contains(needle), "{needle}: {stderr}");
    }
    assert!(!downloaded());

    // The flag without `--yes` needs a terminal, as every install does, and downloads nothing.
    let out = brok(dir.path())
        .args(["shard", "install", "acme/demo-shard", "--allow-quarantined", "--hub", &hub.url])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out).1.contains("not a terminal"), "{:?}", text(&out));
    assert!(!downloaded());

    // `info` says it too, and does not offer the plain command.
    let out = brok(dir.path()).args(["shard", "info", "acme/demo-shard", "--hub", &hub.url]).output().unwrap();
    let (stdout, _) = text(&out);
    assert!(stdout.contains("QUARANTINED") && stdout.contains("--allow-quarantined"), "{stdout}");
    assert!(!stdout.contains("install: brok shard install"), "{stdout}");

    // `--yes` and the flag together: the person wrote both words.
    let out = brok(dir.path())
        .args(["shard", "install", "acme/demo-shard", "--yes", "--allow-quarantined", "--hub", &hub.url])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Installed demo-shard 1.0.0"), "{stdout}");

    let info = text(&brok(dir.path()).args(["shard", "info", "demo-shard"]).output().unwrap()).0;
    assert!(info.contains("verdict: deny") && info.contains("acknowledged at 20"), "{info}");
    assert!(info.contains("--allow-quarantined"), "{info}");
    let binary = info.lines().find_map(|l| l.strip_prefix("binary:  ")).expect("binary line");
    let shards = Path::new(binary).parent().unwrap().parent().unwrap().parent().unwrap().to_path_buf();
    let lock: Value = serde_json::from_slice(&std::fs::read(shards.join("shards.lock")).unwrap()).unwrap();
    let verdict = &lock["shards"]["demo-shard"]["hub"]["verdict"];
    assert_eq!(verdict["decision"], "deny");
    assert_eq!(verdict["reasons"], json!(["quarantined"]));
    assert!(verdict["quarantined_acknowledged"].as_str().is_some_and(|at| at.ends_with('Z')), "{verdict}");

    // Offline, `verify` notes it; online, it is a problem while the Hub still lists it as quarantined.
    let out = brok(dir.path()).args(["shard", "verify", "demo-shard"]).output().unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    assert!(text(&out).0.contains("installed while the Hub listed it as quarantined"), "{:?}", text(&out));
    let out = brok(dir.path()).args(["shard", "verify", "demo-shard", "--online", "--hub", &hub.url]).output().unwrap();
    assert!(!out.status.success());
    assert!(text(&out).0.contains("the Hub lists this version as quarantined"), "{:?}", text(&out));
}

/// The Hub's answer for a quarantined version whose evidence is also missing: `deny` for `quarantined` and a `warn`.
fn quarantined_and_warned() -> Hub {
    hub("deny+warn", "quarantined")
}

#[test]
fn scripts_name_exactly_the_flags_a_quarantined_version_with_warnings_needs() {
    let hub = quarantined_and_warned();
    let dir = workspace();
    let downloaded = || hub.requests.lock().unwrap().iter().any(|r| r == "/artifact");
    let both = "brok shard install acme/demo-shard@1.0.0 --yes --allow-quarantined --allow-unverified";

    // Nothing given: the refusal shows the quarantine and the warning, and the one line to copy.
    let out =
        brok(dir.path()).args(["shard", "install", "acme/demo-shard", "--yes", "--hub", &hub.url]).output().unwrap();
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("quarantined") && stderr.contains("(no_analysis)"), "{stderr}");
    assert!(stderr.lines().any(|l| l.trim() == both), "{stderr}");
    assert!(!downloaded());

    // The quarantine flag alone is a separate approval from the warnings: the same line, nothing installed.
    let out = brok(dir.path())
        .args(["shard", "install", "acme/demo-shard", "--yes", "--allow-quarantined", "--hub", &hub.url])
        .output()
        .unwrap();
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.lines().any(|l| l.trim() == both), "{stderr}");
    assert!(!downloaded());

    // Without a terminal and without `--yes`, nothing is asked and nothing is installed.
    let out = brok(dir.path())
        .args(["shard", "install", "acme/demo-shard", "--allow-quarantined", "--hub", &hub.url])
        .output()
        .unwrap();
    assert!(!out.status.success() && text(&out).1.contains("not a terminal"), "{:?}", text(&out));

    // Both flags written out: installed, and the lock records both acknowledgements.
    let out = brok(dir.path())
        .args(["shard", "install", "acme/demo-shard", "--yes", "--allow-quarantined", "--allow-unverified"])
        .args(["--hub", &hub.url])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    let info = text(&brok(dir.path()).args(["shard", "info", "demo-shard"]).output().unwrap()).0;
    assert!(
        info.contains("warnings accepted together with the quarantine") && info.contains("acknowledged at 20"),
        "{info}"
    );
}

/// Answers a person gives at a terminal, driven through a pseudo terminal by Python's `pty` module: `(waits for,
/// types)` pairs, then the rest of the output and the exit code. `None` when there is no `python3`.
#[cfg(target_os = "linux")]
fn at_a_terminal(dir: &Path, answers: &[(&str, &str)], args: &[&str]) -> Option<(String, i32)> {
    const DRIVER: &str = r#"
import fcntl, json, os, pty, re, select, struct, sys, termios, time
steps, argv = json.loads(sys.argv[1]), sys.argv[2:]
try:
    pid, fd = pty.fork()
except OSError:
    sys.exit(77)
if pid == 0:
    fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 60, 220, 0, 0))
    os.execv(argv[0], argv)
buf, pos, deadline = b"", 0, time.time() + 90
def pump():
    global buf
    if time.time() > deadline:
        raise SystemExit("timeout; transcript so far:\n" + buf.decode(errors="replace"))
    ready, _, _ = select.select([fd], [], [], 1)
    if not ready:
        return True
    try:
        data = os.read(fd, 65536)
    except OSError:
        return False
    if not data:
        return False
    buf += data
    return True
for expect, send in steps:
    needle = expect.encode()
    while needle not in buf[pos:]:
        if not pump():
            raise SystemExit("ended before %r; transcript:\n%s" % (expect, buf.decode(errors="replace")))
    pos = buf.index(needle, pos) + len(needle)
    time.sleep(0.2)
    os.write(fd, send.encode())
while pump():
    pass
_, status = os.waitpid(pid, 0)
out = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", buf.decode(errors="replace")).replace("\r", "")
print(out)
print("EXIT:%d" % os.waitstatus_to_exitcode(status))
"#;
    let mut command = Command::new("python3");
    command.current_dir(dir).arg("-I").arg("-c").arg(DRIVER).arg(serde_json::to_string(answers).unwrap());
    command.arg(env!("CARGO_BIN_EXE_brok")).args(args);
    for (key, value) in brok(dir).get_envs() {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
    // No `python3`: skipped.
    let Ok(out) = command.output() else { return None };
    if out.status.code() == Some(77) {
        // No usable pseudo terminal here (a sandbox, a minimal container): the tests of `brok-shard` cover the flow.
        eprintln!("skipped: no pseudo terminal");
        return None;
    }
    assert!(
        out.status.success(),
        "the terminal driver failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let transcript = String::from_utf8_lossy(&out.stdout).into_owned();
    let (body, code) = transcript.trim_end().rsplit_once("EXIT:")?;
    Some((body.to_owned(), code.trim().parse().ok()?))
}

#[cfg(target_os = "linux")]
#[test]
fn a_terminal_gets_one_guided_confirmation_for_the_quarantine_and_its_warnings() {
    let hub = quarantined_and_warned();
    let dir = workspace();
    let downloaded = || hub.requests.lock().unwrap().iter().any(|r| r == "/artifact");
    let args = ["shard", "install", "acme/demo-shard@1.0.0", "--allow-quarantined", "--hub", hub.url.as_str()];

    // A wrong answer cancels, and nothing is installed.
    let Some((transcript, code)) = at_a_terminal(dir.path(), &[("anything else cancels", "no\r")], &args) else {
        return;
    };
    assert_ne!(code, 0, "{transcript}");
    assert!(transcript.contains("QUARANTINED") && transcript.contains("(no_analysis)"), "{transcript}");
    assert!(text(&brok(dir.path()).args(["shard", "list"]).output().unwrap()).0.contains("No shards installed"));

    // The package name is typed once and covers both; the capability question follows. No --allow-unverified.
    let answers = [("anything else cancels", "acme/demo-shard\r"), ("Grant these capabilities and install?", "y\r")];
    let (transcript, code) = at_a_terminal(dir.path(), &answers, &args).expect("a terminal worked a moment ago");
    assert_eq!(code, 0, "{transcript}");
    // One block with the explanation and the warnings together, then ONE question that says what it covers.
    let quarantine = transcript.find("QUARANTINED: the Hub's moderators").expect("the explanation");
    let warning = transcript.find("no_analysis").expect("the warning");
    let question = transcript
        .find("Type acme/demo-shard to acknowledge the quarantine and the warnings above")
        .expect("the question");
    assert!(quarantine < warning && warning < question, "{transcript}");
    // (The terminal echoes and redraws the line, so the question is not counted; the other wording must be absent.)
    assert!(!transcript.contains("to install it anyway"), "{transcript}");
    assert!(!transcript.contains("Type acme/demo-shard to acknowledge the quarantine and the warnings above and continue, anything else cancels: acme/demo-shard\nType"), "{transcript}");
    assert!(!transcript.contains("--allow-unverified"), "no second flag to discover: {transcript}");
    assert!(transcript.contains("Installed demo-shard 1.0.0"), "{transcript}");
    assert!(downloaded());

    let info = text(&brok(dir.path()).args(["shard", "info", "demo-shard"]).output().unwrap()).0;
    assert!(
        info.contains("warnings accepted together with the quarantine") && info.contains("acknowledged at 20"),
        "{info}"
    );
    let binary = info.lines().find_map(|l| l.strip_prefix("binary:  ")).expect("binary line");
    let shards = Path::new(binary).parent().unwrap().parent().unwrap().parent().unwrap().to_path_buf();
    let lock: Value = serde_json::from_slice(&std::fs::read(shards.join("shards.lock")).unwrap()).unwrap();
    let verdict = &lock["shards"]["demo-shard"]["hub"]["verdict"];
    assert_eq!(verdict["accepted_unverified"], json!(true), "{verdict}");
    assert!(verdict["quarantined_acknowledged"].as_str().is_some(), "{verdict}");
    assert_eq!(verdict["reasons"], json!(["quarantined", "no_analysis"]));
}

#[cfg(target_os = "linux")]
#[test]
fn a_terminal_without_the_flag_is_told_what_to_run_and_never_asked_to_type() {
    let hub = quarantined_and_warned();
    let dir = workspace();
    let args = ["shard", "install", "acme/demo-shard", "--hub", hub.url.as_str()];
    let Some((transcript, code)) = at_a_terminal(dir.path(), &[], &args) else { return };
    assert_eq!(code, 1, "{transcript}");
    assert!(
        transcript.lines().any(|l| l.trim() == "brok shard install acme/demo-shard@1.0.0 --allow-quarantined"),
        "{transcript}"
    );
    assert!(!transcript.contains("Type acme/demo-shard"), "{transcript}");
    assert!(hub.requests.lock().unwrap().iter().all(|r| r != "/artifact"));
}

#[test]
fn the_quarantine_flag_does_not_open_a_blocked_version_or_another_deny_and_is_only_for_the_hub() {
    for (decision, moderation) in [("deny", "active"), ("allow", "blocked")] {
        let hub = hub(decision, moderation);
        let dir = workspace();
        let out = brok(dir.path())
            .args(["shard", "install", "acme/demo-shard", "--yes", "--allow-quarantined", "--allow-unverified"])
            .args(["--hub", &hub.url])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{decision} {moderation}");
        assert!(hub.requests.lock().unwrap().iter().all(|r| r != "/artifact"), "{decision} {moderation}");
    }
    let dir = workspace();
    std::fs::create_dir_all(dir.path().join("local")).unwrap();
    let out = brok(dir.path()).args(["shard", "install", "./local", "--allow-quarantined", "--yes"]).output().unwrap();
    assert!(!out.status.success());
    assert!(text(&out).1.contains("packages of the Shard Hub"), "{:?}", text(&out));
    // `update` has no such flag.
    let out = brok(dir.path()).args(["shard", "update", "--allow-quarantined"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{:?}", text(&out));
}

#[test]
fn a_warn_verdict_is_installed_only_with_the_flag() {
    let hub = hub("warn", "active");
    let dir = workspace();
    let out =
        brok(dir.path()).args(["shard", "install", "acme/demo-shard", "--yes", "--hub", &hub.url]).output().unwrap();
    assert!(!out.status.success());
    assert!(text(&out).1.contains("--allow-unverified"), "{:?}", text(&out));
    let out = brok(dir.path())
        .args(["shard", "install", "acme/demo-shard", "--yes", "--allow-unverified", "--hub", &hub.url])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    let info = text(&brok(dir.path()).args(["shard", "info", "demo-shard"]).output().unwrap()).0;
    assert!(info.contains("installed with --allow-unverified"), "{info}");
}

#[test]
fn hub_flags_do_not_apply_to_other_sources() {
    let dir = workspace();
    std::fs::create_dir_all(dir.path().join("local")).unwrap();
    let out = brok(dir.path()).args(["shard", "install", "./local", "--allow-build", "--yes"]).output().unwrap();
    assert!(!out.status.success());
    assert!(text(&out).1.contains("packages of the Shard Hub"), "{:?}", text(&out));
    let out =
        brok(dir.path()).args(["shard", "install", "./local", "--require-attestation", "--yes"]).output().unwrap();
    assert!(!out.status.success());
    assert!(text(&out).1.contains("packages of the Shard Hub"), "{:?}", text(&out));
}

#[test]
fn publish_dry_run_sends_nothing_and_needs_no_token_but_a_real_publish_does() {
    let hub = hub("allow", "active");
    let dir = tempfile::tempdir().unwrap();
    let shard = dir.path().join("my-shard");
    std::fs::create_dir_all(&shard).unwrap();
    std::fs::write(
        shard.join("shard.json"),
        json!({ "name": "my-shard", "version": "0.1.0", "description": "Does a thing", "license": "MIT", "entrypoint": "bin/my-shard" }).to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(shard.join("bin")).unwrap();
    std::fs::write(shard.join("bin/my-shard"), b"x").unwrap();
    let args = ["shard", "publish", "my-shard", "--namespace", "acme", "--source", "github:acme/my-shard", "--hub"];

    let out = brok(dir.path()).args(args).arg(&hub.url).arg("--dry-run").output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("github_releases") && stdout.contains("nothing was sent"), "{stdout}");
    assert!(hub.requests.lock().unwrap().is_empty());

    let out = brok(dir.path()).args(args).arg(&hub.url).arg("--yes").output().unwrap();
    assert!(!out.status.success());
    assert!(text(&out).1.contains("BROK_HUB_TOKEN"), "{:?}", text(&out));
    assert!(hub.requests.lock().unwrap().is_empty(), "no token, no request");

    let bad = brok(dir.path())
        .args(["shard", "publish", "my-shard", "--namespace", "acme", "--source", "ftp:x", "--dry-run"])
        .output()
        .unwrap();
    assert!(!bad.status.success());
}

/// A Hub that takes first publishes: `validate` answers with `checks`, `publish` creates. `fail` makes the release
/// check fail. Every request line and body is logged.
fn wizard_hub(fail: bool) -> Hub {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let requests: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let head = read_request(&mut stream);
            let line = head.lines().next().unwrap_or("").to_owned();
            let body = head.split_once("\r\n\r\n").map(|(_, b)| b.to_owned()).unwrap_or_default();
            log.lock().unwrap().push(format!("{line} BODY {body}"));
            let (status, answer) = if line.starts_with("POST /api/v1/publishers/acme/packages/validate ") {
                let release = if fail {
                    json!({ "id": "release", "status": "fail", "code": "release_not_found", "params": { "tag": "v0.1.0" } })
                } else {
                    json!({ "id": "release", "status": "pass", "code": "ok" })
                };
                (
                    200,
                    json!({ "ok": !fail, "digest": if fail { Value::Null } else { json!("sha256:abc") }, "platforms": [], "warnings": [],
                    "checks": [{ "id": "name", "status": "pass", "code": "ok" }, { "id": "categories", "status": "warn", "code": "category_suggested", "params": { "slug": "linting" } }, release] }),
                )
            } else if line.starts_with("POST /api/v1/publishers/acme/packages/publish ") {
                (
                    201,
                    json!({ "namespace": "acme", "name": "my-shard", "version": "0.1.0", "digest": "sha256:abc", "warnings": [] }),
                )
            } else {
                (404, json!({ "error": { "code": "not_found", "message": "Package not found" } }))
            };
            let answer = answer.to_string();
            let _ = stream.write_all(
                format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}", answer.len())
                    .as_bytes(),
            );
        }
    });
    Hub { url: format!("{origin}/api/v1"), requests }
}

fn my_shard(dir: &Path) {
    let shard = dir.join("my-shard");
    std::fs::create_dir_all(shard.join("bin")).unwrap();
    std::fs::write(
        shard.join("shard.json"),
        json!({ "name": "my-shard", "version": "0.1.0", "description": "Does a thing", "license": "MIT", "entrypoint": "bin/my-shard" }).to_string(),
    )
    .unwrap();
    std::fs::write(shard.join("bin/my-shard"), b"x").unwrap();
}

#[test]
fn publish_new_validates_then_needs_the_terms_then_creates_the_package() {
    let dir = tempfile::tempdir().unwrap();
    my_shard(dir.path());
    let hub = wizard_hub(false);
    let publish = |extra: &[&str]| {
        brok(dir.path())
            .args(["shard", "publish", "my-shard", "--namespace", "acme", "--source", "github:acme/my-shard", "--hub"])
            .arg(&hub.url)
            .args(extra)
            .env("BROK_HUB_TOKEN", "bhub_test")
            .output()
            .unwrap()
    };

    // Without --new, a package the Hub does not know gets the hint.
    let out = publish(&["--yes"]);
    assert!(!out.status.success());
    assert!(text(&out).1.contains("--new"), "{:?}", text(&out));

    // --dry-run --new only validates, and prints each check in words.
    hub.requests.lock().unwrap().clear();
    let out = publish(&["--new", "--dry-run", "--type", "skill", "--category", "linting", "--license", "Apache-2.0"]);
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    for needle in [
        "Name: passed",
        "Categories: warning, category suggested (slug linting)",
        "Release: passed",
        "nothing was created",
    ] {
        assert!(stdout.contains(needle), "{needle}: {stdout}");
    }
    let log = hub.requests.lock().unwrap().clone();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].starts_with("POST /api/v1/publishers/acme/packages/validate "), "{log:?}");
    let body: Value = serde_json::from_str(log[0].split_once(" BODY ").unwrap().1).unwrap();
    assert_eq!(body["contentTypes"], json!(["skill"]));
    assert_eq!(body["license"], "Apache-2.0");
    assert_eq!(body["categories"], json!(["linting"]));
    assert_eq!(body["source"]["externalId"], "acme/my-shard");
    assert_eq!(body["version"], "0.1.0");
    assert!(body.get("acknowledgements").is_none());

    // --yes alone does not accept the terms.
    hub.requests.lock().unwrap().clear();
    let out = publish(&["--new", "--yes"]);
    assert!(!out.status.success());
    assert!(text(&out).1.contains("--accept-terms"), "{:?}", text(&out));
    assert!(hub.requests.lock().unwrap().iter().all(|r| !r.contains("/packages/publish ")));

    // --accept-terms --yes creates it, after validating, with the three acknowledgements and the warning reviewed.
    hub.requests.lock().unwrap().clear();
    let out = publish(&["--new", "--yes", "--accept-terms"]);
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Created acme/my-shard and published 0.1.0") || stderr.contains("Created acme/my-shard"),
        "{stdout}{stderr}"
    );
    let log = hub.requests.lock().unwrap().clone();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(log[1].starts_with("POST /api/v1/publishers/acme/packages/publish "), "{log:?}");
    let body: Value = serde_json::from_str(log[1].split_once(" BODY ").unwrap().1).unwrap();
    assert_eq!(body["acknowledgements"], json!({ "alpha": true, "immutable": true, "rights": true }));
    assert_eq!(body["reviewedWarnings"], true);
    assert_eq!(body["license"], "MIT");
}

#[test]
fn publish_new_stops_when_a_check_fails() {
    let dir = tempfile::tempdir().unwrap();
    my_shard(dir.path());
    let hub = wizard_hub(true);
    let out = brok(dir.path())
        .args([
            "shard",
            "publish",
            "my-shard",
            "--namespace",
            "acme",
            "--source",
            "github:acme/my-shard",
            "--new",
            "--yes",
            "--accept-terms",
            "--hub",
        ])
        .arg(&hub.url)
        .env("BROK_HUB_TOKEN", "bhub_test")
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(!out.status.success());
    assert!(stdout.contains("Release: FAILED, release not found (tag v0.1.0)"), "{stdout}");
    assert!(stderr.contains("nothing was created"), "{stderr}");
    assert!(hub.requests.lock().unwrap().iter().all(|r| !r.contains("/packages/publish ")));
}

#[test]
fn versions_lists_every_version_and_hub_commands_are_aliases_of_shard() {
    let hub = hub("allow", "active");
    let dir = tempfile::tempdir().unwrap();
    let out = brok(dir.path()).args(["shard", "versions", "acme/demo-shard", "--hub", &hub.url]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stdout.contains("1.1.0")
            && stdout.contains("2026-12-10")
            && stdout.contains("[latest]")
            && stdout.contains("(quarantined)"),
        "{stdout}"
    );
    assert!(stdout.find("1.1.0").unwrap() < stdout.find("1.0.0").unwrap(), "newest first: {stdout}");

    let json_out =
        brok(dir.path()).args(["shard", "versions", "acme/demo-shard", "--json", "--hub", &hub.url]).output().unwrap();
    let parsed: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!((parsed["schema"].as_i64(), parsed["versions"][1]["version"].as_str()), (Some(1), Some("1.0.0")));

    // A version is not part of the question.
    let bad =
        brok(dir.path()).args(["shard", "versions", "acme/demo-shard@1.0.0", "--hub", &hub.url]).output().unwrap();
    assert!(!bad.status.success() && text(&bad).1.contains("without a version"), "{:?}", text(&bad));

    // The same through `brok hub`, byte for byte.
    for (alias, canonical) in [
        (
            vec!["hub", "versions", "acme/demo-shard", "--hub", &hub.url],
            vec!["shard", "versions", "acme/demo-shard", "--hub", &hub.url],
        ),
        (
            vec!["hub", "info", "acme/demo-shard", "--hub", &hub.url],
            vec!["shard", "info", "acme/demo-shard", "--hub", &hub.url],
        ),
        (
            vec!["hub", "search", "demo", "--json", "--hub", &hub.url],
            vec!["shard", "search", "demo", "--json", "--hub", &hub.url],
        ),
    ] {
        let a = brok(dir.path()).args(&alias).output().unwrap();
        let c = brok(dir.path()).args(&canonical).output().unwrap();
        assert!(a.status.success() && a.stdout == c.stdout, "{alias:?}");
    }

    // `add` is `install`.
    let ws = workspace();
    let out = brok(ws.path()).args(["hub", "add", "acme/demo-shard", "--yes", "--hub", &hub.url]).output().unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    let list = brok(ws.path()).args(["shard", "list"]).output().unwrap();
    assert!(text(&list).0.contains("demo-shard"), "{:?}", text(&list));

    // `brok hub login` and the rest are not rewritten.
    let status = brok(dir.path()).args(["hub", "status", "--hub", &hub.url]).output().unwrap();
    assert!(text(&status).0.contains("Hub:"), "{:?}", text(&status));
}

#[test]
fn expect_digest_pins_the_version_in_a_terminal_too() {
    let hub = hub("allow", "active");
    let digest = format!("sha256:{}", hex::encode(Sha256::digest(artifact())));
    let dir = workspace();

    // Another digest: refused before the download, exit 1, both digests named.
    let wrong = format!("sha256:{}", "0".repeat(64));
    let out = brok(dir.path())
        .args(["shard", "install", "acme/demo-shard@1.0.0", "--yes", "--expect-digest", &wrong, "--hub", &hub.url])
        .output()
        .unwrap();
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(&wrong) && stderr.contains(&digest), "{stderr}");
    assert!(hub.requests.lock().unwrap().iter().all(|r| r != "/artifact"), "downloaded");
    assert!(text(&brok(dir.path()).args(["shard", "list"]).output().unwrap()).0.contains("No shards installed"));

    // The right one installs and says so; `hub add` takes it too.
    let out = brok(dir.path())
        .args(["hub", "add", "acme/demo-shard@1.0.0", "--yes", "--expect-digest", &digest, "--hub", &hub.url])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Installed demo-shard 1.0.0"), "{stdout}");
}

#[test]
fn a_pinned_install_is_recorded_as_pinned_in_the_activity_log() {
    let hub = hub("allow", "active");
    let digest = format!("sha256:{}", hex::encode(Sha256::digest(artifact())));
    let dir = workspace();
    let out = brok(dir.path()).args(["config", "set", "debug.shard_log", "true"]).output().unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    let out = brok(dir.path())
        .args(["shard", "install", "acme/demo-shard@1.0.0", "--yes", "--expect-digest", &digest, "--hub", &hub.url])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    // The machine-local state of the workspace: under the Brokspace home the tests share (or the one `brok()` set).
    let home = std::env::var_os("BROKSPACE_HOME").map_or_else(|| dir.path().join(".home"), Into::into);
    let id = std::fs::read_to_string(dir.path().join(".brokspace/id")).unwrap();
    let log = home.join("workspaces").join(id.trim()).join("audit/shards.jsonl");
    let line = std::fs::read_to_string(log).unwrap();
    let event: Value = serde_json::from_str(line.lines().next().unwrap()).unwrap();
    assert_eq!((event["event"].as_str(), event["hub"]["pinned"].as_bool()), (Some("installed"), Some(true)), "{event}");
}

#[test]
fn expect_digest_misuse_is_a_usage_error_with_exit_code_2() {
    let hub = hub("allow", "active");
    let dir = workspace();
    std::fs::create_dir_all(dir.path().join("local")).unwrap();
    let good = format!("sha256:{}", "a".repeat(64));
    let upper = format!("sha256:{}", "A".repeat(64));
    let short = format!("sha256:{}", "a".repeat(63));
    let wrong_prefix = format!("sha512:{}", "a".repeat(64));
    for args in [
        vec!["acme/demo-shard", good.as_str()],
        vec!["acme/demo-shard@latest", good.as_str()],
        vec!["./local", good.as_str()],
        vec!["https://github.com/acme/demo-shard", good.as_str()],
        vec!["acme/demo-shard@1.0.0", upper.as_str()],
        vec!["acme/demo-shard@1.0.0", short.as_str()],
        vec!["acme/demo-shard@1.0.0", wrong_prefix.as_str()],
    ] {
        let out = brok(dir.path())
            .args(["shard", "install", args[0], "--yes", "--expect-digest", args[1], "--hub", &hub.url])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {:?}", text(&out));
        assert!(out.stdout.is_empty(), "{args:?}");
    }
    assert!(hub.requests.lock().unwrap().is_empty(), "no request for a usage error");
}

// ----- Pocket Context (`context`, ADR 0045) -----

/// The folder `brok shard new --contexts-only` makes, as a release artifact (`package/...`).
fn context_artifact(dir: &Path) -> Vec<u8> {
    let made = brok(dir).args(["shard", "new", "acme-context", "--contexts-only"]).output().unwrap();
    assert!(made.status.success(), "{:?}", text(&made));
    let mut builder = tar::Builder::new(Vec::new());
    builder.append_dir_all("package", dir.join("acme-context")).unwrap();
    let raw = builder.into_inner().unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut gz, &raw).unwrap();
    gz.finish().unwrap()
}

/// A Hub that lists a `context` package next to one of a type this brok does not know.
fn context_hub(bytes: Vec<u8>) -> Hub {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let requests: Arc<Mutex<Vec<String>>> = Arc::default();
    let (log, base) = (requests.clone(), origin.clone());
    let digest = format!("sha256:{}", hex::encode(Sha256::digest(&bytes)));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (log, base, bytes, digest) = (log.clone(), base.clone(), bytes.clone(), digest.clone());
            std::thread::spawn(move || {
                let head = read_request(&mut stream);
                let target = head.split(' ').nth(1).unwrap_or("/").to_owned();
                log.lock().unwrap().push(target.clone());
                let path = target.split('?').next().unwrap();
                let trust = json!({ "unverified": true, "quarantined": false, "blocked": false, "signals": [] });
                let (status, body): (u16, Vec<u8>) = if path == "/artifact" {
                    (200, bytes)
                } else if path == "/api/v1/packages" {
                    let page = json!({ "items": [
                        { "namespace": "acme", "name": "acme-context", "description": "Acme conventions",
                          "contentTypes": ["context"], "latestVersion": "0.1.0", "trust": trust },
                        { "namespace": "acme", "name": "later", "contentTypes": ["hologram"], "latestVersion": "1.0.0", "trust": trust }
                    ], "nextCursor": null });
                    (200, page.to_string().into_bytes())
                } else if path == "/api/v1/packages/acme/acme-context" {
                    let detail = json!({
                        "namespace": "acme", "name": "acme-context", "description": "Acme conventions",
                        "contentTypes": ["context"], "latestVersion": "0.1.0", "trust": trust,
                        "versions": [{ "version": "0.1.0", "digest": digest }],
                        "latest": { "pockets": [{ "name": "acme-context", "topics": ["rest"], "items": 2, "tokens": 120, "budgetTokens": 1200 }] }
                    });
                    (200, detail.to_string().into_bytes())
                } else if path.starts_with("/api/v1/packages/acme/acme-context/versions/") && path.ends_with("/install")
                {
                    let info = json!({
                        "namespace": "acme", "name": "acme-context", "version": "0.1.0", "digest": digest,
                        "packageModeration": "active", "versionModeration": "active",
                        "sources": [{ "provider": "github_releases", "externalId": "acme/acme-context", "ref": format!("{base}/artifact"), "digest": digest }],
                        "evidence": { "verdict": "passed", "analyzedDigest": digest, "policyPassed": true, "checkerVersion": "0.4.0", "rulesetVersion": "1.1.0", "signatureVerified": false, "provenanceVerified": false },
                        "policy": { "ruleset": { "id": "hub-policy", "version": "1.1.0" }, "decision": "allow", "tier": "community", "reasons": [] },
                        "installCommand": "brok shard install acme/acme-context"
                    });
                    (200, info.to_string().into_bytes())
                } else {
                    (
                        404,
                        json!({ "error": { "code": "not_found", "message": "no such thing", "requestId": "r1" } })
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
    Hub { url: format!("{origin}/api/v1"), requests }
}

#[test]
fn a_context_package_is_searched_shown_installed_and_published_as_context() {
    let source = tempfile::tempdir().unwrap();
    let hub = context_hub(context_artifact(source.path()));
    let dir = workspace();

    let out =
        brok(dir.path()).args(["shard", "search", "acme", "--type", "context", "--hub", &hub.url]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(hub.requests.lock().unwrap().iter().any(|r| r.contains("type=context")));
    assert!(stdout.contains("acme/acme-context") && stdout.contains("[context]"), "{stdout}");
    // A type from a newer Hub is shown as it was sent, not refused.
    assert!(stdout.contains("acme/later") && stdout.contains("[hologram]"), "{stdout}");

    let out = brok(dir.path()).args(["shard", "info", "acme/acme-context", "--hub", &hub.url]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stdout.contains("pocket:") && stdout.contains("budget 1200") && stdout.contains("topics: rest"),
        "{stdout}"
    );

    let out =
        brok(dir.path()).args(["shard", "install", "acme/acme-context", "--yes", "--hub", &hub.url]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}{stderr}");
    let out = brok(dir.path()).args(["shard", "list"]).output().unwrap();
    assert!(text(&out).0.contains("contexts only"), "{:?}", text(&out));

    let out = brok(source.path())
        .args(["shard", "publish", "acme-context", "--namespace", "acme", "--source", "github:acme/acme-context"])
        .args(["--dry-run", "--hub", &hub.url])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("type:        context (Pocket Context)") && stdout.contains("pocket:"), "{stdout}");
}

#[test]
fn a_pocket_that_fails_its_checks_is_not_published() {
    let source = tempfile::tempdir().unwrap();
    let made = brok(source.path()).args(["shard", "new", "acme-context", "--contexts-only"]).output().unwrap();
    assert!(made.status.success(), "{:?}", text(&made));
    let pocket =
        std::fs::read_dir(source.path().join("acme-context/contexts")).unwrap().next().unwrap().unwrap().path();
    std::fs::write(
        pocket.join("items/too-long.md"),
        format!("---\ntitle: Too long\nkind: note\n---\n{}\n", "x".repeat(9000)),
    )
    .unwrap();
    let out = brok(source.path())
        .args(["shard", "publish", "acme-context", "--namespace", "acme", "--source", "github:acme/acme-context"])
        .args(["--dry-run", "--hub", "http://127.0.0.1:9/api/v1"])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(!out.status.success(), "{stdout}");
    assert!(stderr.contains("brok pocket check"), "{stderr}");
}

/// The receipt the mock Hub returns for an install report.
const RECEIPT: &str = "bhr1.cGF5bG9hZA.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// An install from the Hub is reported with the client kind only, the receipt stays out of `shards.lock`, and it
/// allows a vote (brokspace/brok#600, Hub ADR 0025).
#[test]
fn an_install_is_reported_and_its_receipt_allows_one_vote() {
    let hub = hub("allow", "active");
    let dir = workspace();
    let out =
        brok(dir.path()).args(["shard", "install", "acme/demo-shard", "--yes", "--hub", &hub.url]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("brok shard vote acme/demo-shard@1.0.0"), "{stdout}");
    let requests = hub.requests.lock().unwrap().clone();
    let at = requests.iter().position(|r| r == "/api/v1/packages/acme/demo-shard/versions/1.0.0/installs");
    let at = at.unwrap_or_else(|| panic!("not reported: {requests:?}"));
    if let Some(body) = requests.get(at + 1).and_then(|r| r.strip_prefix("BODY ")) {
        assert_eq!(serde_json::from_str::<Value>(body).unwrap(), json!({ "client": "cli" }), "nothing else is sent");
    }
    // Only the secret store (under the configuration directory) keeps it: not shards.lock, not the activity log.
    let leaked = files_with(dir.path())
        .into_iter()
        .filter(|(path, text)| !path.starts_with(dir.path().join(".config")) && text.contains(RECEIPT));
    assert_eq!(leaked.map(|(path, _)| path).collect::<Vec<_>>(), Vec::<std::path::PathBuf>::new());

    let out = brok(dir.path())
        .args(["shard", "vote", "acme/demo-shard@1.0.0", "up", "--json", "--hub", &hub.url])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    let voted: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((voted["vote"].as_str(), voted["stats"]["upvotes"].as_u64()), (Some("up"), Some(1)));

    let out = brok(dir.path()).args(["shard", "vote", "acme/demo-shard", "up", "--hub", &hub.url]).output().unwrap();
    assert!(!out.status.success() && text(&out).1.contains("exact version"), "{:?}", text(&out));
    let out = brok(dir.path()).args(["shard", "vote", "acme/other@1.0.0", "up", "--hub", &hub.url]).output().unwrap();
    assert!(!out.status.success() && text(&out).1.contains("no voting receipt"), "{:?}", text(&out));
}

/// No report with the opt-out (environment or `brok.yml`), nor to a Hub that `brok.yml` names.
#[test]
fn no_report_when_turned_off_or_to_a_hub_from_brok_yml() {
    let hub = hub("allow", "active");
    let reported = || hub.requests.lock().unwrap().iter().filter(|r| r.ends_with("/installs")).count();
    let dir = workspace();
    let out = brok(dir.path())
        .args(["shard", "install", "acme/demo-shard", "--yes", "--hub", &hub.url])
        .env("BROK_HUB_REPORT_INSTALLS", "0")
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    assert_eq!(reported(), 0);

    let dir = workspace();
    let set = brok(dir.path()).args(["config", "set", "hub.report_installs", "false"]).output().unwrap();
    assert!(set.status.success(), "{:?}", text(&set));
    let out =
        brok(dir.path()).args(["shard", "install", "acme/demo-shard", "--yes", "--hub", &hub.url]).output().unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    assert_eq!(reported(), 0);

    let dir = workspace();
    let set = brok(dir.path()).args(["config", "set", "hub.url", &hub.url]).output().unwrap();
    assert!(set.status.success(), "{:?}", text(&set));
    let out = brok(dir.path()).args(["shard", "install", "acme/demo-shard", "--yes"]).output().unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    assert_eq!(reported(), 0, "reported to a Hub that brok.yml chose");
}

/// `brok hub reports off` is the person's own switch, for every workspace: it wins over `brok.yml`, and any off
/// (environment, user, `brok.yml`) wins over an on (brokspace/brok#600).
#[test]
fn the_user_setting_turns_reports_off_and_any_off_wins() {
    let hub = hub("allow", "active");
    let reported = || hub.requests.lock().unwrap().iter().filter(|r| r.ends_with("/installs")).count();
    let dir = workspace();
    let status = |dir: &Path, env: Option<&str>| {
        let mut command = brok(dir);
        command.args(["hub", "reports", "--json"]);
        if let Some(value) = env {
            command.env("BROK_HUB_REPORT_INSTALLS", value);
        }
        let out = command.output().unwrap();
        assert!(out.status.success(), "{:?}", text(&out));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(status(dir.path(), None), json!({ "schema": 1, "reports": true, "offBy": null }));

    let off = brok(dir.path()).args(["hub", "reports", "off"]).output().unwrap();
    assert!(off.status.success(), "{:?}", text(&off));
    let set = brok(dir.path()).args(["config", "set", "hub.report_installs", "true"]).output().unwrap();
    assert!(set.status.success(), "{:?}", text(&set));
    assert_eq!(status(dir.path(), None)["offBy"], "user");
    let out =
        brok(dir.path()).args(["shard", "install", "acme/demo-shard", "--yes", "--hub", &hub.url]).output().unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    assert_eq!(reported(), 0, "brok.yml cannot turn on what the user turned off");
    let config = std::fs::read_to_string(dir.path().join(".config").join("config.yml")).unwrap();
    assert!(config.contains("report_installs: false"), "{config}");

    let on = brok(dir.path()).args(["hub", "reports", "on"]).output().unwrap();
    assert!(on.status.success(), "{:?}", text(&on));
    assert_eq!(status(dir.path(), Some("0"))["offBy"], "env");
    assert_eq!(status(dir.path(), None)["reports"], true);
    let set = brok(dir.path()).args(["config", "set", "hub.report_installs", "false"]).output().unwrap();
    assert!(set.status.success(), "{:?}", text(&set));
    let on = brok(dir.path()).args(["hub", "reports", "on"]).output().unwrap();
    assert!(on.status.success() && text(&on).1.contains("any off wins"), "{:?}", text(&on));
    assert_eq!(status(dir.path(), None)["offBy"], "brok.yml");
}

/// Every file under `dir`, with its text (lossy).
fn files_with(dir: &Path) -> Vec<(std::path::PathBuf, String)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_with(&path));
        } else {
            let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default()).into_owned();
            found.push((path, text));
        }
    }
    found
}

/// One request, its headers and its body (`content-length`): the whole of it is read before the answer, or the client
/// may see the connection reset while it still sends the body.
fn read_request(stream: &mut std::net::TcpStream) -> String {
    let mut data = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let n = stream.read(&mut buffer).unwrap_or(0);
        data.extend_from_slice(&buffer[..n]);
        let text = String::from_utf8_lossy(&data).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0))
                })
                .unwrap_or(0usize);
            if body.len() >= length {
                return text;
            }
        }
        if n == 0 {
            return text;
        }
    }
}
