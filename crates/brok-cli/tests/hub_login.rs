//! `brok hub login | logout | whoami | status` against a Hub mock on this machine: what a person sees, the exit
//! codes, and that the token is never an argument, never printed and never in the clear on disk.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

const TOKEN: &str = "bhub_abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG";

fn brok(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
    command
        .current_dir(dir)
        .env("BROK_MODELS_DIR", dir.join(".models"))
        .env("BROK_CONFIG_DIR", dir.join(".config"))
        // The encrypted file, so the test never touches a real keyring.
        .env("BROK_SECRET_STORE", "file")
        .env("NO_COLOR", "1")
        .env_remove("BROK_HUB_URL")
        .env_remove("BROK_HUB_TOKEN");
    if std::env::var_os("BROKSPACE_HOME").is_none() {
        command.env("BROKSPACE_HOME", dir.join(".home"));
    }
    command
}

fn text(output: &Output) -> (String, String) {
    (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
}

/// Runs `args` with `stdin` as standard input.
fn run_with_stdin(command: &mut Command, stdin: &str) -> Output {
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

/// `(path, Authorization header)` of each request.
type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;

struct Hub {
    api: String,
    requests: Seen,
}

/// A Hub that knows one token (`TOKEN`), or none when `accept` is false.
fn hub(accept: bool) -> Hub {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let requests: Seen = Arc::default();
    let log = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buffer = [0u8; 8192];
            let n = stream.read(&mut buffer).unwrap_or(0);
            let head = String::from_utf8_lossy(&buffer[..n]).into_owned();
            let target = head.split(' ').nth(1).unwrap_or("/").to_owned();
            let auth = head
                .lines()
                .find_map(|l| l.to_ascii_lowercase().starts_with("authorization:").then(|| l[14..].trim().to_owned()));
            log.lock().unwrap().push((target.clone(), auth.clone()));
            let (status, body) = match target.as_str() {
                "/api/v1/me" if accept && auth.as_deref() == Some(&format!("Bearer {TOKEN}")) => (
                    200,
                    json!({
                        "githubLogin": "alice", "displayName": "Alice",
                        "publishers": [{ "namespace": "alice", "role": "owner" }, { "namespace": "acme", "role": "member" }],
                        "token": { "name": "laptop", "prefix": "bhub_abcdefgh", "scopes": ["read", "publish"], "expiresAt": "2027-03-01T10:00:00Z" }
                    }),
                ),
                "/api/v1/me" => (
                    401,
                    json!({ "error": { "code": "unauthorized", "message": "Invalid, expired or revoked access token" } }),
                ),
                "/api/v1/openapi.json" => (200, json!({ "openapi": "3.1.0", "info": { "version": "1.4.0" } })),
                "/api/health" => (200, json!({ "status": "ok", "version": "0.9.0" })),
                _ => (404, json!({ "error": { "code": "not_found", "message": "no" } })),
            };
            let body = body.to_string();
            let reason = if status == 200 { "OK" } else { "Error" };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Hub { api: format!("{origin}/api/v1"), requests }
}

fn assert_no_token(output: &Output) {
    let (out, err) = text(output);
    assert!(!out.contains(TOKEN) && !err.contains(TOKEN), "the token was printed:\n{out}\n{err}");
}

#[test]
fn login_checks_the_token_stores_it_encrypted_and_never_prints_it() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(true);

    // A token as an argument is not even a thing.
    let out = brok(dir.path()).args(["hub", "login", TOKEN, "--hub", &hub.api]).output().unwrap();
    assert!(!out.status.success());
    assert!(hub.requests.lock().unwrap().is_empty(), "nothing is sent for a refused command line");

    let out = run_with_stdin(
        brok(dir.path()).args(["hub", "login", "--with-token", "--hub", &hub.api]),
        &format!("{TOKEN}\n"),
    );
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("signed in") && stdout.contains("alice") && stdout.contains("laptop"), "{stdout}");
    assert!(stdout.contains("read publish") && stdout.contains("2027-03-01"), "{stdout}");
    assert_no_token(&out);
    assert_eq!(hub.requests.lock().unwrap()[0].1.as_deref(), Some(format!("Bearer {TOKEN}").as_str()));

    // On disk: an index of names, and the value only inside the encrypted vault (or the keyring).
    for entry in walk(&dir.path().join(".config")) {
        let bytes = std::fs::read(&entry).unwrap_or_default();
        assert!(!String::from_utf8_lossy(&bytes).contains(TOKEN), "{} holds the token in the clear", entry.display());
    }
    let secrets = brok(dir.path()).args(["secret", "list"]).output().unwrap();
    assert!(text(&secrets).0.contains("hub-token.127.0.0.1_"), "{}", text(&secrets).0);
    assert_no_token(&secrets);

    let out = brok(dir.path()).args(["hub", "whoami", "--hub", &hub.api]).output().unwrap();
    let (stdout, _) = text(&out);
    assert!(out.status.success() && stdout.contains("alice") && stdout.contains("acme (member)"), "{stdout}");
    assert_no_token(&out);

    let out = brok(dir.path()).args(["hub", "whoami", "--json", "--hub", &hub.api]).output().unwrap();
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["login"], "alice");
    assert_eq!(json["token"]["scopes"], json!(["read", "publish"]));
    assert_eq!(json["token_from"], "stored");
    assert_no_token(&out);

    let out = brok(dir.path()).args(["hub", "logout", "--hub", &hub.api]).output().unwrap();
    assert!(out.status.success() && text(&out).0.contains("signed out"), "{:?}", text(&out));
    assert!(text(&out).0.contains("revoke it"), "logout says the token still lives: {:?}", text(&out));
    let out = brok(dir.path()).args(["hub", "whoami", "--hub", &hub.api]).output().unwrap();
    assert!(!out.status.success());
    assert!(text(&out).1.contains("not signed in") && text(&out).1.contains("brok hub login"), "{:?}", text(&out));
    let again = brok(dir.path()).args(["hub", "logout", "--hub", &hub.api, "--json"]).output().unwrap();
    assert!(again.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&again.stdout).unwrap()["removed"], false);
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
    }
    out
}

#[test]
fn login_can_read_the_token_from_a_named_variable() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(true);
    let out = brok(dir.path())
        .args(["hub", "login", "--token-env", "MY_HUB_TOKEN", "--hub", &hub.api, "--json"])
        .env("MY_HUB_TOKEN", TOKEN)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((json["login"].as_str(), json["stored_in"].as_str()), (Some("alice"), Some("file")));
    assert_no_token(&out);

    let missing = brok(dir.path())
        .args(["hub", "login", "--token-env", "NOT_SET_ANYWHERE", "--hub", &hub.api])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        !missing.status.success() && text(&missing).1.contains("NOT_SET_ANYWHERE is not set"),
        "{:?}",
        text(&missing)
    );
    let bad_name = brok(dir.path()).args(["hub", "login", "--token-env", "a b", "--hub", &hub.api]).output().unwrap();
    assert!(!bad_name.status.success());
}

#[test]
fn a_token_that_is_wrong_or_refused_is_never_stored() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(false);

    let out =
        run_with_stdin(brok(dir.path()).args(["hub", "login", "--with-token", "--hub", &hub.api]), "not-a-token\n");
    assert!(!out.status.success());
    assert!(text(&out).1.contains("does not look like a Hub access token"), "{:?}", text(&out));
    assert!(hub.requests.lock().unwrap().is_empty(), "a malformed token is not even sent");

    let out = run_with_stdin(
        brok(dir.path()).args(["hub", "login", "--with-token", "--hub", &hub.api]),
        &format!("{TOKEN}\n"),
    );
    assert!(!out.status.success());
    let (_, stderr) = text(&out);
    assert!(stderr.contains("does not accept this token") && stderr.contains("/dashboard/tokens"), "{stderr}");
    assert_no_token(&out);
    let secrets = brok(dir.path()).args(["secret", "list"]).output().unwrap();
    assert!(!text(&secrets).0.contains("hub-token"), "{}", text(&secrets).0);

    let empty = run_with_stdin(brok(dir.path()).args(["hub", "login", "--with-token", "--hub", &hub.api]), "\n");
    assert!(!empty.status.success() && text(&empty).1.contains("empty"));
}

#[test]
fn status_reports_the_hub_and_says_so_when_it_cannot_be_reached() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(true);
    let out = brok(dir.path()).args(["hub", "status", "--hub", &hub.api]).output().unwrap();
    let (stdout, _) = text(&out);
    assert!(out.status.success(), "{stdout}");
    assert!(stdout.contains("Reachable:   yes") && stdout.contains("0.9.0") && stdout.contains("1.4.0"), "{stdout}");
    assert!(stdout.contains("not signed in"), "{stdout}");

    run_with_stdin(brok(dir.path()).args(["hub", "login", "--with-token", "--hub", &hub.api]), &format!("{TOKEN}\n"));
    let out = brok(dir.path()).args(["hub", "status", "--json", "--hub", &hub.api]).output().unwrap();
    assert!(out.status.success());
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["schema"], 1);
    assert_eq!((json["reachable"].as_bool(), json["server_version"].as_str()), (Some(true), Some("0.9.0")));
    assert_eq!(json["contract_version"], "1.4.0");
    assert_eq!((json["auth"]["state"].as_str(), json["auth"]["login"].as_str()), (Some("signed_in"), Some("alice")));
    assert_eq!(json["hub"]["url_from"], "flag");
    assert_no_token(&out);

    // Nothing listens there: the words say what to check, the exit code is 1, and JSON still comes out.
    let closed = "http://127.0.0.1:1/api/v1";
    let out = brok(dir.path()).args(["hub", "status", "--hub", closed]).output().unwrap();
    let (stdout, _) = text(&out);
    assert!(!out.status.success());
    assert!(stdout.contains("Reachable:   no") && stdout.contains("check your connection"), "{stdout}");
    let out = brok(dir.path()).args(["hub", "status", "--json", "--hub", closed]).output().unwrap();
    assert!(!out.status.success());
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["reachable"], false);
    assert_eq!(json["auth"]["state"], "signed_out");
}

#[test]
fn a_hub_named_in_brok_yml_never_gets_the_token_of_the_environment() {
    let dir = tempfile::tempdir().unwrap();
    let init = brok(dir.path())
        .args(["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"])
        .output()
        .unwrap();
    assert!(init.status.success(), "{:?}", text(&init));
    let hub = hub(true);
    let set = brok(dir.path()).args(["config", "set", "hub.url", &hub.api]).output().unwrap();
    assert!(set.status.success(), "{:?}", text(&set));

    // The repository points the Hub somewhere; the environment token must not follow.
    let out = brok(dir.path()).args(["hub", "whoami"]).env("BROK_HUB_TOKEN", TOKEN).output().unwrap();
    assert!(!out.status.success());
    let (_, stderr) = text(&out);
    assert!(stderr.contains("hub.url in brok.yml") && stderr.contains("--hub"), "{stderr}");
    assert!(hub.requests.lock().unwrap().is_empty(), "no request, so no token, reached that Hub");
    assert_no_token(&out);

    // Saying so with --hub is the user's own choice.
    let out =
        brok(dir.path()).args(["hub", "whoami", "--hub", &hub.api]).env("BROK_HUB_TOKEN", TOKEN).output().unwrap();
    assert!(out.status.success(), "{:?}", text(&out));

    // The URL from brok.yml is used for what needs no credential, and says where it came from.
    let status = brok(dir.path()).args(["hub", "status", "--json"]).output().unwrap();
    assert!(status.status.success());
    let json: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(
        (json["hub"]["url"].as_str(), json["hub"]["url_from"].as_str()),
        (Some(hub.api.as_str()), Some("config"))
    );
}

#[test]
fn the_environment_token_wins_and_logout_says_it_is_still_set() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub(true);
    let out = brok(dir.path())
        .args(["hub", "whoami", "--json", "--hub", &hub.api])
        .env("BROK_HUB_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    assert_eq!(serde_json::from_slice::<Value>(&out.stdout).unwrap()["token_from"], "env");
    let out =
        brok(dir.path()).args(["hub", "logout", "--hub", &hub.api]).env("BROK_HUB_TOKEN", TOKEN).output().unwrap();
    assert!(text(&out).1.contains("BROK_HUB_TOKEN is still set"), "{:?}", text(&out));
}
