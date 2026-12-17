//! `brok shard submit <github-url>` against a mock Hub on this machine: the anonymous community path (ADR 0043), and
//! that `brok shard publish` and `brok hub status` still behave for authenticated publishers.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

const ID: &str = "abcDEF012345_-abcDEF01";
const TOKEN: &str = "bhub_thisisasecrettokenthatmustneverbesent0";
const REPO: &str = "https://github.com/octocat/hello-world";

fn brok(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
    command
        .current_dir(dir)
        .env("BROK_MODELS_DIR", dir.join(".models"))
        .env("BROK_CONFIG_DIR", dir.join(".config"))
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

/// One answer of the mock: status, extra headers, JSON body.
type Answer = (u16, Vec<(&'static str, String)>, String);

/// A Hub on this machine. `handler(method, path, nth)` decides each answer (`nth` counts the requests so far);
/// every request is logged whole (head and body).
struct Mock {
    api: String,
    origin: String,
    requests: Arc<Mutex<Vec<String>>>,
}

fn mock(handler: impl Fn(&str, &str, usize) -> Answer + Send + Sync + 'static) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let requests: Arc<Mutex<Vec<String>>> = Arc::default();
    let (log, handler) = (requests.clone(), Arc::new(handler));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (log, handler) = (log.clone(), handler.clone());
            std::thread::spawn(move || {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    raw.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        if n == 0 {
                            break;
                        }
                        continue;
                    };
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap_or(0))
                        })
                        .unwrap_or(0usize);
                    if body.len() >= length || n == 0 {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&raw).into_owned();
                let mut words = request.split_whitespace();
                let (method, path) = (words.next().unwrap_or("").to_owned(), words.next().unwrap_or("/").to_owned());
                let nth = {
                    let mut log = log.lock().unwrap();
                    log.push(request);
                    log.len() - 1
                };
                let (status, headers, body) = handler(&method, &path, nth);
                let mut head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
                    body.len()
                );
                for (name, value) in headers {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                head.push_str("\r\n");
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            });
        }
    });
    Mock { api: format!("{origin}/api/v1"), origin, requests }
}

fn record(status: &str, stage: Option<&str>, reason: Option<&str>, created: Option<bool>, action: Value) -> String {
    let mut value = json!({
        "id": ID, "status": status, "stage": stage, "reason": reason, "paused": null,
        "repository": { "fullName": "octocat/hello-world", "url": REPO, "archived": false },
        "topics": ["brokspace-shard"], "detectedType": null,
        "package": if status == "published" { json!({ "namespace": "gh-octocat", "name": "hello-world", "listing": "community" }) } else { Value::Null },
        "detail": {}, "nextAction": action,
        "statusUrl": format!("http://api.invalid/api/v1/community/submissions/{ID}"),
    });
    if let Some(created) = created {
        value["created"] = json!(created);
    }
    value.to_string()
}

fn wait_action() -> Value {
    json!({ "code": "wait", "message": "Wait: the Hub checks the repository in a minute or two.", "commands": [], "docs": null })
}

fn is_post(method: &str, path: &str) -> bool {
    method == "POST" && path == "/api/v1/community/submissions"
}

fn is_get(method: &str, path: &str) -> bool {
    method == "GET" && path == format!("/api/v1/community/submissions/{ID}")
}

fn requests(mock: &Mock) -> Vec<String> {
    mock.requests.lock().unwrap().clone()
}

#[test]
fn a_submission_is_anonymous_even_with_a_token_in_the_environment_and_prints_the_status_page() {
    let hub = mock(|method, path, _| {
        if is_post(method, path) {
            (201, vec![], record("submitted", None, None, Some(true), wait_action()))
        } else {
            (404, vec![], json!({ "error": { "code": "not_found", "message": "no" } }).to_string())
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let out = brok(dir.path())
        .args(["shard", "submit", REPO, "--hub", &hub.api])
        .env("BROK_HUB_TOKEN", TOKEN)
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains(&format!("{}/publish/status/{ID}", hub.origin)), "{stdout}");
    assert!(stdout.contains("queued"), "{stdout}");
    assert!(stdout.contains("Wait: the Hub checks the repository"), "{stdout}");
    assert!(!stdout.contains(TOKEN) && !stderr.contains(TOKEN));

    let sent = requests(&hub);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let request = sent[0].to_ascii_lowercase();
    assert!(request.starts_with("post /api/v1/community/submissions "), "{request}");
    assert!(request.contains(&format!(r#"{{"repository":"{REPO}"}}"#)), "{request}");
    assert!(!request.contains("authorization") && !request.contains(TOKEN) && !request.contains("bearer"), "{request}");
}

#[test]
fn a_hub_named_in_brok_yml_gets_the_same_anonymous_request_and_is_named() {
    let hub = mock(|_, _, _| (201, vec![], record("submitted", None, None, Some(true), wait_action())));
    let dir = tempfile::tempdir().unwrap();
    let init = brok(dir.path())
        .args(["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"])
        .output()
        .unwrap();
    assert!(init.status.success(), "{:?}", text(&init));
    let config = dir.path().join(".brokspace/brok.yml");
    let mut yaml = std::fs::read_to_string(&config).unwrap();
    yaml.push_str(&format!("\nhub:\n  url: {}\n", hub.api));
    std::fs::write(&config, yaml).unwrap();
    let out = brok(dir.path()).args(["shard", "submit", REPO]).env("BROK_HUB_TOKEN", TOKEN).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stderr.contains("from hub.url in brok.yml"), "{stderr}");
    let sent = requests(&hub);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(!sent[0].to_ascii_lowercase().contains("authorization") && !sent[0].contains(TOKEN));
}

#[test]
fn json_output_is_the_hubs_record_with_the_public_status_url() {
    let hub = mock(|_, _, _| (201, vec![], record("submitted", None, None, Some(true), wait_action())));
    let dir = tempfile::tempdir().unwrap();
    let out = brok(dir.path()).args(["shard", "submit", REPO, "--json", "--hub", &hub.api]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    let value: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(value["schema"], 1);
    assert_eq!(value["status_url"], format!("{}/publish/status/{ID}", hub.origin));
    assert_eq!(value["submission"]["status"], "submitted");
    assert_eq!(value["submission"]["nextAction"]["code"], "wait");
    assert_eq!(value["timed_out"], false);
}

#[test]
fn an_address_that_is_not_a_canonical_public_github_repository_is_refused_before_any_request() {
    let hub = mock(|_, _, _| (500, vec![], "{}".into()));
    let dir = tempfile::tempdir().unwrap();
    for (address, code) in [
        ("http://github.com/octocat/hello-world", "url_scheme"),
        ("https://gitlab.com/octocat/hello-world", "url_host"),
        ("https://github.com/octocat", "url_path"),
        ("https://github.com/octocat/hello-world/tree/main", "url_path"),
        ("https://user:pw@github.com/octocat/hello-world", "url_credentials"),
        ("https://github.com/octocat/hello-world?x=1", "url_query"),
        ("git@github.com:octocat/hello-world.git", "url_scheme"),
    ] {
        let out = brok(dir.path()).args(["shard", "submit", address, "--hub", &hub.api]).output().unwrap();
        let (_, stderr) = text(&out);
        assert_eq!(out.status.code(), Some(2), "{address}: {stderr}");
        assert!(stderr.contains(code), "{address}: {stderr}");
    }
    assert!(requests(&hub).is_empty(), "no request for a refused address");
    // `.git` and a trailing slash are accepted and sent in the canonical form.
    let hub = mock(|_, _, _| (201, vec![], record("submitted", None, None, Some(true), wait_action())));
    let out = brok(dir.path())
        .args(["shard", "submit", "https://github.com/octocat/hello-world.git/", "--hub", &hub.api])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    assert!(requests(&hub)[0].contains(&format!(r#""repository":"{REPO}""#)));
}

#[test]
fn dry_run_checks_the_address_sends_nothing_and_never_looks_for_a_credential() {
    let hub = mock(|_, _, _| (500, vec![], "{}".into()));
    let dir = tempfile::tempdir().unwrap();
    let out = brok(dir.path())
        .args(["shard", "submit", REPO, "--dry-run", "--hub", &hub.api])
        .env("BROK_HUB_TOKEN", TOKEN)
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("nothing was sent") && stdout.contains(REPO), "{stdout}");
    assert!(stdout.contains("no account, no token"), "{stdout}");
    assert!(!stdout.contains(TOKEN) && !stderr.contains(TOKEN));
    assert!(requests(&hub).is_empty());

    let out =
        brok(dir.path()).args(["shard", "submit", REPO, "--dry-run", "--json", "--hub", &hub.api]).output().unwrap();
    let value: Value = serde_json::from_str(&text(&out).0).unwrap();
    assert_eq!(value["dry_run"], true);
    assert_eq!(value["request"]["credentials"], "none");
    assert_eq!(value["request"]["body"]["repository"], REPO);
    assert!(requests(&hub).is_empty());

    let out = brok(dir.path()).args(["shard", "submit", "https://example.com/a/b", "--dry-run"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn a_hub_with_the_feature_off_answers_404_and_the_message_points_to_publish() {
    let hub =
        mock(|_, _, _| (404, vec![], json!({ "error": { "code": "not_found", "message": "Not found" } }).to_string()));
    let dir = tempfile::tempdir().unwrap();
    let out = brok(dir.path()).args(["shard", "submit", REPO, "--hub", &hub.api]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(
        stderr.contains("does not take community submissions") && stderr.contains("brok shard publish"),
        "{stderr}"
    );
    assert!(stderr.contains("brok hub login"), "{stderr}");
}

#[test]
fn a_failed_submission_says_why_and_the_exact_next_step_and_exits_1() {
    let action = json!({
        "code": "add_topic", "message": "Add the topic `brokspace-shard` to the repository, then submit it again.",
        "commands": ["gh repo edit octocat/hello-world --add-topic brokspace-shard"], "docs": "/how-to-publish"
    });
    let hub = mock(move |_, _, _| {
        (200, vec![], record("validation_failed", None, Some("not_opted_in"), Some(false), action.clone()))
    });
    let dir = tempfile::tempdir().unwrap();
    let out = brok(dir.path()).args(["shard", "submit", REPO, "--hub", &hub.api]).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(stdout.contains("not listed") && stdout.contains("not_opted_in"), "{stdout}");
    assert!(stdout.contains("no `brokspace-shard` or `brokspace-skill` topic"), "{stdout}");
    assert!(stdout.contains("Add the topic `brokspace-shard`"), "{stdout}");
    assert!(stdout.contains("$ gh repo edit octocat/hello-world --add-topic brokspace-shard"), "{stdout}");
    assert!(stdout.contains(&format!("{}/how-to-publish", hub.origin)), "{stdout}");
    assert!(stdout.contains("already knew"), "{stdout}");
    assert!(stderr.contains("not_opted_in"), "{stderr}");
}

#[test]
fn text_from_the_hub_cannot_repaint_the_terminal() {
    let action = json!({ "code": "wait", "message": "go \u{1b}[31mred\u{1b}[0m", "commands": [], "docs": null });
    let hub = mock(move |_, _, _| (201, vec![], record("submitted", None, None, Some(true), action.clone())));
    let dir = tempfile::tempdir().unwrap();
    let out = brok(dir.path()).args(["shard", "submit", REPO, "--hub", &hub.api]).output().unwrap();
    let (stdout, _) = text(&out);
    assert!(!stdout.contains('\u{1b}'), "{stdout:?}");
}

#[test]
fn api_errors_are_explained_in_words() {
    let dir = tempfile::tempdir().unwrap();
    type Case = (u16, Vec<(&'static str, String)>, &'static str, &'static str);
    let cases: [Case; 4] = [
        (429, vec![("retry-after", "42".into())], "rate_limited", "wait 42 seconds"),
        (503, vec![("retry-after", "30".into())], "submissions_busy", "too many submissions waiting"),
        (502, vec![], "upstream_unavailable", "could not reach GitHub"),
        (413, vec![], "payload_too_large", "too large"),
    ];
    for (status, headers, code, words) in cases {
        let body = json!({ "error": { "code": code, "message": "m" } }).to_string();
        let hub = mock(move |_, _, _| (status, headers.clone(), body.clone()));
        let out = brok(dir.path()).args(["shard", "submit", REPO, "--hub", &hub.api]).output().unwrap();
        let (_, stderr) = text(&out);
        assert_eq!(out.status.code(), Some(1), "{status}: {stderr}");
        assert!(stderr.contains(words), "{status}: {stderr}");
    }
}

#[test]
fn wait_polls_until_the_package_is_listed() {
    let hub = mock(|method, path, _| {
        if is_post(method, path) {
            (201, vec![], record("submitted", None, None, Some(true), wait_action()))
        } else if is_get(method, path) {
            let none =
                json!({ "code": "none", "message": "Nothing to do: it is listed.", "commands": [], "docs": null });
            (200, vec![], record("published", None, None, None, none))
        } else {
            (404, vec![], "{}".into())
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let out = brok(dir.path())
        .args(["shard", "submit", REPO, "--wait", "--hub", &hub.api])
        .env("BROK_HUB_TOKEN", TOKEN)
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("listed as a Community package") && stdout.contains("gh-octocat/hello-world"), "{stdout}");
    assert!(stdout.contains("not verified, trusted or official"), "{stdout}");
    let sent = requests(&hub);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].starts_with(&format!("GET /api/v1/community/submissions/{ID} ")), "{}", sent[1]);
    assert!(sent.iter().all(|r| !r.to_ascii_lowercase().contains("authorization") && !r.contains(TOKEN)));
}

#[test]
fn wait_gives_up_at_the_timeout_and_says_where_to_look() {
    let hub = mock(|method, path, _| {
        let validating = |created| record("validating", Some("checking"), None, created, wait_action());
        if is_post(method, path) { (201, vec![], validating(Some(true))) } else { (200, vec![], validating(None)) }
    });
    let dir = tempfile::tempdir().unwrap();
    let out = brok(dir.path())
        .args(["shard", "submit", REPO, "--wait", "--timeout", "5", "--hub", &hub.api])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(
        stderr.contains("still not finished after 5 seconds") && stderr.contains(&format!("/publish/status/{ID}")),
        "{stderr}"
    );
    let out = brok(dir.path()).args(["shard", "submit", REPO, "--timeout", "9"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "--timeout needs --wait");
}

#[test]
fn hub_status_says_whether_the_hub_takes_submissions() {
    let healthy = |community: bool| {
        mock(move |_, path, _| match path {
            "/api/v1/openapi.json" => {
                (200, vec![], json!({ "openapi": "3.1.0", "info": { "version": "1.4.0" } }).to_string())
            }
            "/api/health" => (200, vec![], json!({ "status": "ok", "version": "0.9.0" }).to_string()),
            p if community && p.starts_with("/api/v1/community/submissions/") => {
                (400, vec![], json!({ "error": { "code": "bad_request", "message": "id" } }).to_string())
            }
            _ => (404, vec![], json!({ "error": { "code": "not_found", "message": "x" } }).to_string()),
        })
    };
    let dir = tempfile::tempdir().unwrap();
    let (on, off) = (healthy(true), healthy(false));

    let out = brok(dir.path()).args(["hub", "status", "--hub", &on.api]).env("BROK_HUB_TOKEN", TOKEN).output().unwrap();
    let (stdout, _) = text(&out);
    assert!(stdout.contains("Community:   available") && stdout.contains("brok shard submit"), "{stdout}");
    let probe = requests(&on).into_iter().find(|r| r.contains("/community/")).expect("the probe");
    assert!(!probe.to_ascii_lowercase().contains("authorization"), "the probe is anonymous: {probe}");

    let out = brok(dir.path()).args(["hub", "status", "--hub", &off.api]).output().unwrap();
    assert!(text(&out).0.contains("Community:   not available on this Hub"), "{:?}", text(&out));
    let out = brok(dir.path()).args(["hub", "status", "--json", "--hub", &off.api]).output().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&text(&out).0).unwrap()["community_submissions"], "unavailable");
    let out = brok(dir.path()).args(["hub", "status", "--json", "--hub", &on.api]).output().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&text(&out).0).unwrap()["community_submissions"], "available");
}

#[test]
fn publish_keeps_working_for_an_authenticated_publisher_and_points_others_to_submit() {
    let hub = mock(|method, path, _| {
        if method == "POST" && path == "/api/v1/packages/acme/my-shard/versions" {
            (201, vec![], json!({ "digest": "sha256:abc", "warnings": [] }).to_string())
        } else {
            (404, vec![], json!({ "error": { "code": "not_found", "message": "no" } }).to_string())
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let shard = dir.path().join("my-shard");
    std::fs::create_dir_all(shard.join("bin")).unwrap();
    std::fs::write(
        shard.join("shard.json"),
        json!({ "name": "my-shard", "version": "0.1.0", "description": "Does a thing", "license": "MIT", "entrypoint": "bin/my-shard" }).to_string(),
    )
    .unwrap();
    std::fs::write(shard.join("bin/my-shard"), b"x").unwrap();
    let args =
        ["shard", "publish", "my-shard", "--namespace", "acme", "--source", "github:acme/my-shard", "--yes", "--hub"];

    // With a token: the same request as before, with the bearer token.
    let out = brok(dir.path()).args(args).arg(&hub.api).env("BROK_HUB_TOKEN", TOKEN).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Published acme/my-shard 0.1.0"), "{stdout}");
    let sent = requests(&hub);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].to_ascii_lowercase().contains(&format!("authorization: bearer {TOKEN}")), "{}", sent[0]);
    assert!(!stdout.contains(TOKEN) && !stderr.contains(TOKEN));

    // Without one: it still fails the same way, and says where the no-account path is.
    let out = brok(dir.path()).args(args).arg(&hub.api).output().unwrap();
    let (stdout, stderr) = text(&out);
    assert!(!out.status.success());
    assert!(stderr.contains("BROK_HUB_TOKEN"), "{stderr}");
    assert!(stdout.contains("brok shard submit"), "{stdout}");
    assert_eq!(requests(&hub).len(), 1, "no token, no request");

    // The dry run stays credential free and mentions both ways.
    let out = brok(dir.path()).args(args).arg(&hub.api).arg("--dry-run").output().unwrap();
    let (stdout, _) = text(&out);
    assert!(
        out.status.success() && stdout.contains("nothing was sent") && stdout.contains("brok shard submit"),
        "{stdout}"
    );
    assert_eq!(requests(&hub).len(), 1);
}

#[test]
fn publish_omits_permissions_a_shard_does_not_declare_and_sends_those_it_does() {
    // Like the Hub: `meta.permissions` may be absent or an object, never null.
    let hub = mock(|method, path, _| {
        if method == "POST" && path == "/api/v1/packages/acme/my-shard/versions" {
            (201, vec![], json!({ "digest": "sha256:abc", "warnings": [] }).to_string())
        } else {
            (404, vec![], json!({ "error": { "code": "not_found", "message": "no" } }).to_string())
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let shard = dir.path().join("my-shard");
    std::fs::create_dir_all(shard.join("skills/hello")).unwrap();
    std::fs::write(
        shard.join("skills/hello/SKILL.md"),
        "---\nname: hello\ndescription: Says hello\n---\n\nSay hello.\n",
    )
    .unwrap();
    let write = |manifest: Value| std::fs::write(shard.join("shard.json"), manifest.to_string()).unwrap();
    write(
        json!({ "name": "my-shard", "version": "0.1.0", "description": "Skills only", "license": "MIT", "skills": ["skills"] }),
    );
    let args =
        ["shard", "publish", "my-shard", "--namespace", "acme", "--source", "github:acme/my-shard", "--yes", "--hub"];
    let body = |raw: &str| -> Value { serde_json::from_str(raw.split_once("\r\n\r\n").unwrap().1).unwrap() };

    let out = brok(dir.path()).args(args).arg(&hub.api).env("BROK_HUB_TOKEN", TOKEN).output().unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    let sent = body(&requests(&hub)[0]);
    assert!(sent["meta"].get("permissions").is_none(), "{sent}");
    assert!(sent["meta"]["manifest"].is_object());

    std::fs::create_dir_all(shard.join("bin")).unwrap();
    std::fs::write(shard.join("bin/my-shard"), b"x").unwrap();
    let permissions = json!({ "filesystem": { "read": ["src/"] } });
    write(json!({ "name": "my-shard", "version": "0.1.1", "description": "A process", "license": "MIT",
        "entrypoint": "bin/my-shard", "permissions": permissions }));
    let out = brok(dir.path()).args(args).arg(&hub.api).env("BROK_HUB_TOKEN", TOKEN).output().unwrap();
    assert!(out.status.success(), "{:?}", text(&out));
    assert_eq!(body(&requests(&hub)[1])["meta"]["permissions"], permissions);
}

#[test]
fn help_says_when_an_account_is_needed() {
    let dir = tempfile::tempdir().unwrap();
    let out = brok(dir.path()).args(["shard", "publish", "--help"]).output().unwrap();
    let (stdout, _) = text(&out);
    assert!(stdout.contains("brok hub login") && stdout.contains("brok shard submit"), "{stdout}");
    let out = brok(dir.path()).args(["shard", "submit", "--help"]).output().unwrap();
    let (stdout, _) = text(&out);
    assert!(stdout.contains("No account") && stdout.contains("--wait") && stdout.contains("--dry-run"), "{stdout}");
    let alias = brok(dir.path()).args(["hub", "submit", "--help"]).output().unwrap();
    assert!(text(&alias).0.contains("--wait"));
}
