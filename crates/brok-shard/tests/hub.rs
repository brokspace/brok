//! Installing from the Shard Hub against a mock server on this machine: the public HTTP contract the client calls,
//! with an artifact that is a `.tar.gz` or a `.zip`. No network.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use brok_core::WorkspacePaths;
use brok_core::resources::ShardSandbox;
use brok_sdk::ShardManifest;
use brok_shard::hub::{Coordinate, ENV_TOKEN, Hub};
use brok_shard::hub_install::{
    DigestMismatch, HubInstallOptions, PinStage, first_in_workspace, install_from_hub, newer_version, verify_installed,
};
use brok_shard::{AutoApprove, Consent, Registry, ShardSource};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Debug)]
struct Request {
    method: String,
    target: String,
    authorization: Option<String>,
}

type Handler = Arc<dyn Fn(&Request) -> (u16, Vec<u8>) + Send + Sync>;

struct Mock {
    url: String,
    log: Arc<Mutex<Vec<Request>>>,
}

impl Mock {
    async fn start(handler: Handler) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let log: Arc<Mutex<Vec<Request>>> = Arc::default();
        let seen = log.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { return };
                let (handler, seen) = (handler.clone(), seen.clone());
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let (head, mut body) = loop {
                        let n = stream.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..n]);
                        if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                            break (String::from_utf8_lossy(&buffer[..at]).into_owned(), buffer[at + 4..].to_vec());
                        }
                    };
                    let mut lines = head.lines();
                    let mut first = lines.next().unwrap().split(' ');
                    let (method, target) = (first.next().unwrap().to_owned(), first.next().unwrap().to_owned());
                    let headers: HashMap<String, String> = lines
                        .filter_map(|l| l.split_once(':'))
                        .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_owned()))
                        .collect();
                    // Request bodies are read to the end, so that the client is not cut off, and not kept.
                    let length: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                    while body.len() < length {
                        let n = stream.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        body.extend_from_slice(&chunk[..n]);
                    }
                    let request = Request { method, target, authorization: headers.get("authorization").cloned() };
                    seen.lock().unwrap().push(request.clone());
                    let (status, payload) = handler(&request);
                    let head = format!(
                        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&payload).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { url, log }
    }

    fn requests(&self, prefix: &str) -> Vec<Request> {
        self.log.lock().unwrap().iter().filter(|r| r.target.starts_with(prefix)).cloned().collect()
    }
}

fn manifest(name: &str, version: &str, extra: Value) -> Value {
    let mut manifest = json!({
        "name": name,
        "version": version,
        "entrypoint": "bin/demo",
        "permissions": { "filesystem": { "read": ["src/"] } },
        "subscribes_to": ["file:changed"],
        "publishes_to": ["demo:found"]
    });
    for (key, value) in extra.as_object().cloned().unwrap_or_default() {
        manifest[key] = value;
    }
    manifest
}

/// `.tar.gz` of `(path, content)`, all under `prefix`.
fn tarball(prefix: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (path, content) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, format!("{prefix}{path}"), *content).unwrap();
    }
    let raw = builder.into_inner().unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut gz, &raw).unwrap();
    gz.finish().unwrap()
}

fn package(name: &str, version: &str, extra: Value) -> Vec<u8> {
    tarball(
        "package/",
        &[
            ("shard.json", manifest(name, version, extra).to_string().as_bytes()),
            (program(), b"#!/bin/sh\necho demo\n"),
        ],
    )
}

/// Where the program of a shard is in the package: on Windows brok starts `bin/demo.exe`.
fn program() -> &'static str {
    if cfg!(windows) { "bin/demo.exe" } else { "bin/demo" }
}

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// What the Hub says about one version.
#[derive(Clone)]
struct Version {
    number: String,
    artifact: Vec<u8>,
    /// What the Hub lists as the digest (may differ from the artifact, to test refusal).
    listed: Option<String>,
    decision: &'static str,
    package_moderation: &'static str,
    version_moderation: &'static str,
    /// The checker verdict the Hub recorded.
    evidence: &'static str,
    official: bool,
    /// The provider the Hub lists for the artifact.
    provider: &'static str,
    /// What the Hub says about the publisher: `(verified, trusted)`; `None` leaves the field out.
    publisher: Option<(bool, bool)>,
    /// The version digest the Hub lists once the caller holds the artifact (`observedDigest` given), to test a change
    /// between the two lookups.
    second_lookup: Option<String>,
    /// The `(code, severity)` of the policy reasons, when a test needs exact ones (default: none for `allow`, a
    /// `no_analysis` warning otherwise).
    reasons: Option<Vec<(&'static str, &'static str)>>,
}

impl Version {
    fn new(number: &str, artifact: Vec<u8>) -> Self {
        Self {
            number: number.into(),
            artifact,
            listed: None,
            decision: "allow",
            package_moderation: "active",
            version_moderation: "active",
            evidence: "passed",
            official: false,
            provider: "github_releases",
            publisher: None,
            second_lookup: None,
            reasons: None,
        }
    }
}

async fn hub(versions: Vec<Version>) -> Mock {
    let base = Arc::new(Mutex::new(String::new()));
    let url_slot = base.clone();
    let mock = Mock::start(Arc::new(move |request| {
        let path = request.target.split('?').next().unwrap().to_owned();
        if let Some(rest) = path.strip_prefix("/artifact/") {
            return match versions.iter().find(|v| v.number == rest) {
                Some(v) => (200, v.artifact.clone()),
                None => (404, b"{}".to_vec()),
            };
        }
        let Some(rest) = path.strip_prefix("/api/v1/packages/acme/demo-shard/versions/") else {
            return (404, json!({"error": {"code": "not_found", "message": "no such package", "requestId": "r1"}}).to_string().into_bytes());
        };
        let wanted = rest.strip_suffix("/install").unwrap();
        let version = if wanted == "latest" { versions.last() } else { versions.iter().find(|v| v.number == wanted) };
        let Some(v) = version else {
            return (404, json!({"error": {"code": "not_found", "message": "no such version", "requestId": "r2"}}).to_string().into_bytes());
        };
        let listed = v.listed.clone().unwrap_or_else(|| digest(&v.artifact));
        let version_digest = match (&v.second_lookup, request.target.contains("observedDigest=")) {
            (Some(moved), true) => moved.clone(),
            _ => listed.clone(),
        };
        let body = json!({
            "namespace": "acme", "name": "demo-shard", "version": v.number, "digest": version_digest,
            "commitSha": "0123456789abcdef0123456789abcdef01234567", "official": v.official, "packageModeration": v.package_moderation, "versionModeration": v.version_moderation,
            "sources": [{
                "provider": v.provider, "externalId": "acme/demo-shard",
                "ref": format!("{}/artifact/{}", url_slot.lock().unwrap(), v.number),
                "digest": listed, "platform": null, "someFutureField": 1
            }],
            "evidence": { "verdict": v.evidence, "analyzedDigest": listed, "checkerVersion": "0.1.0", "rulesetVersion": "1.0.0", "signatureVerified": false, "provenanceVerified": false, "policyPassed": true },
            "policy": {
                "ruleset": { "id": "hub-policy", "version": "1.0.0" },
                "decision": v.decision, "tier": "community",
                "reasons": match &v.reasons {
                    Some(list) => json!(list.iter().map(|(code, severity)| json!({ "code": code, "severity": severity, "message": format!("{code}.") })).collect::<Vec<_>>()),
                    None if v.decision == "allow" => json!([]),
                    None => json!([{ "code": "no_analysis", "severity": "warn", "message": "No analysis." }]),
                }
            },
            "installCommand": "brok shard install acme/demo-shard"
        });
        let mut body = body;
        if let Some((verified, trusted)) = v.publisher {
            body["publisher"] = json!({ "verified": verified, "trusted": trusted });
        }
        (200, body.to_string().into_bytes())
    }))
    .await;
    *base.lock().unwrap() = mock.url.clone();
    mock
}

fn client(mock: &Mock) -> Hub {
    Hub::with_token(&format!("{}/api/v1", mock.url), None).unwrap()
}

fn workspace() -> (tempfile::TempDir, Registry) {
    let ws = tempfile::tempdir().unwrap();
    let registry = Registry::new(&WorkspacePaths::new(ws.path()));
    (ws, registry)
}

fn coordinate(text: &str) -> Coordinate {
    Coordinate::parse(text).unwrap()
}

fn lock_version(ws: &tempfile::TempDir) -> u64 {
    let path = WorkspacePaths::new(ws.path()).shards.join("shards.lock");
    serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap()["version"].as_u64().unwrap()
}

struct Record(Mutex<Vec<String>>, bool);
impl Consent for Record {
    fn approve(&self, _: &ShardManifest, report: &[String]) -> bool {
        self.0.lock().unwrap().extend(report.iter().cloned());
        self.1
    }
}

const QUIET: &(dyn Fn(&str) + Sync) = &|_| {};

#[tokio::test]
async fn install_checks_everything_shows_the_verdict_and_records_it() {
    let mock = hub(vec![Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})))]).await;
    let (ws, registry) = workspace();
    let consent = Record(Mutex::default(), true);
    let options = HubInstallOptions { sandbox: ShardSandbox::Auto, ..Default::default() };
    let done = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &consent, QUIET)
        .await
        .unwrap();

    let shard = &done.outcome.shard;
    assert!(shard.is_runnable());
    let lock = shard.lock.as_ref().unwrap();
    assert_eq!(
        lock.source,
        ShardSource::Hub { url: format!("{}/api/v1", mock.url), package: "acme/demo-shard".into() }
    );
    let record = lock.hub.as_ref().unwrap();
    assert_eq!(record.verdict.decision, "allow");
    assert!(!record.verdict.accepted_unverified);
    assert_eq!(record.artifact.digest, digest(&package("demo-shard", "1.0.0", json!({}))));
    assert!(
        record.tree_hash.starts_with("tree-v1:sha256:") && record.installed_tree_hash.starts_with("tree-v1:sha256:")
    );
    assert!(record.declared_permissions.iter().any(|l| l.contains("src/")));
    assert!(
        ["declared", "enforced", "not_enforced", "unsupported"].contains(&record.sandbox.status.as_str()),
        "{:?}",
        record.sandbox
    );
    assert_ne!(
        record.sandbox.status, "enforced",
        "a shard that reads and may not write is never fully enforced here: network is not limited"
    );
    assert_eq!(lock_version(&ws), 2);

    // What the user read before approving: the verdict, the evidence, the digest and the permissions.
    let shown = consent.0.lock().unwrap().join("\n");
    for needle in [
        "install verdict: allow",
        "hub-policy 1.0.0",
        "checker 0.1.0",
        "signature not verified",
        "tree-v1:sha256:",
        "read files:      src/",
        "not that the package is safe",
    ] {
        assert!(shown.contains(needle), "{needle} missing in:\n{shown}");
    }
    // The second call to the Hub carried the digest that was computed.
    let asked = mock.requests("/api/v1/packages/acme/demo-shard/versions/1.0.0/install");
    assert!(asked.iter().any(|r| r.target.contains("observedDigest=sha256%3A")), "{asked:?}");
    // No token went anywhere, and the staging folder is gone.
    assert!(mock.log.lock().unwrap().iter().all(|r| r.authorization.is_none()));
    assert!(registry.dir().join(".staging").read_dir().unwrap().next().is_none());
    assert!(verify_installed(shard).iter().all(|f| !f.problem), "{:?}", verify_installed(shard));
}

#[tokio::test]
async fn a_warn_verdict_needs_the_flag_and_is_recorded() {
    let mut version = Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})));
    version.decision = "warn";
    let mock = hub(vec![version]).await;
    let (_ws, registry) = workspace();
    let err = install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        Default::default(),
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("--allow-unverified"), "{err:#}");
    assert!(mock.requests("/artifact/").is_empty(), "nothing is downloaded before the verdict is accepted");
    assert!(registry.list().unwrap().is_empty());

    let consent = Record(Mutex::default(), true);
    let options = HubInstallOptions { allow_unverified: true, ..Default::default() };
    let done = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &consent, QUIET)
        .await
        .unwrap();
    assert!(done.outcome.shard.lock.unwrap().hub.unwrap().verdict.accepted_unverified);
    let shown = consent.0.lock().unwrap().join("\n");
    assert!(shown.contains("warning: this package is NOT verified") && shown.contains("No analysis."), "{shown}");
}

#[tokio::test]
async fn quarantined_blocked_and_denied_are_refused_even_with_every_flag() {
    let cases = [
        ("deny", "active", "active"),
        ("allow", "quarantined", "active"),
        ("allow", "suspended", "active"),
        ("allow", "delisted", "active"),
        ("allow", "active", "quarantined"),
        ("allow", "active", "blocked"),
    ];
    for (decision, package_moderation, version_moderation) in cases {
        let mut version = Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})));
        version.decision = decision;
        version.package_moderation = package_moderation;
        version.version_moderation = version_moderation;
        let mock = hub(vec![version]).await;
        let (_ws, registry) = workspace();
        let options = HubInstallOptions {
            allow_unverified: true,
            force: true,
            allow_build: true,
            allow_widening: true,
            ..Default::default()
        };
        let result =
            install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &AutoApprove, QUIET)
                .await;
        assert!(result.is_err(), "{decision} {package_moderation} {version_moderation}");
        assert!(
            mock.requests("/artifact/").is_empty(),
            "{decision} {package_moderation} {version_moderation}: downloaded"
        );
        assert!(registry.list().unwrap().is_empty());
    }
}

/// A consent step that records the facts it was given and answers as told.
struct Facts {
    seen: Mutex<Vec<(bool, String)>>,
    /// `HubConsent::acknowledges_warnings` of each question.
    covers: Mutex<Vec<bool>>,
    approve: bool,
}

impl Consent for Facts {
    fn approve(&self, _: &ShardManifest, _: &[String]) -> bool {
        self.approve
    }

    fn decide(&self, request: &brok_shard::consent::ConsentRequest<'_>) -> brok_shard::consent::ConsentDecision {
        let hub = request.hub.expect("a Hub install");
        self.seen.lock().unwrap().push((hub.quarantined, request.report.join("\n")));
        self.covers.lock().unwrap().push(hub.acknowledges_warnings);
        brok_shard::consent::ConsentDecision { approve: self.approve, ..Default::default() }
    }
}

fn quarantined_version(reasons: &[(&'static str, &'static str)]) -> Version {
    let mut version = Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})));
    version.decision = "deny";
    version.version_moderation = "quarantined";
    version.reasons = Some(reasons.to_vec());
    version
}

#[tokio::test]
async fn a_quarantined_version_is_refused_without_the_flag_and_says_how_to_go_on() {
    let mock = hub(vec![quarantined_version(&[("quarantined", "deny")])]).await;
    let (_ws, registry) = workspace();
    let options = HubInstallOptions {
        allow_unverified: true,
        force: true,
        allow_build: true,
        allow_widening: true,
        ..Default::default()
    };
    let err = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &AutoApprove, QUIET)
        .await
        .unwrap_err();
    assert_eq!(brok_shard::consent::code_of(&err), brok_shard::consent::RefusalCode::Moderated);
    let words = format!("{err:#}");
    assert!(words.contains("--allow-quarantined") && words.contains("docs/shards.md#quarantined-packages"), "{words}");
    // A script is given the one line with exactly the flags it needs (no warning here, so no --allow-unverified).
    assert!(
        words.lines().any(|l| l.trim() == "brok shard install acme/demo-shard@1.0.0 --yes --allow-quarantined"),
        "{words}"
    );
    assert!(mock.requests("/artifact/").is_empty(), "nothing is downloaded");
    assert!(registry.list().unwrap().is_empty());
}

#[tokio::test]
async fn the_editor_protocol_never_opens_a_quarantine() {
    let mock = hub(vec![quarantined_version(&[("quarantined", "deny")])]).await;
    let (_ws, registry) = workspace();
    let options = HubInstallOptions { allow_quarantined: true, ask_approvals: true, ..Default::default() };
    let err = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &AutoApprove, QUIET)
        .await
        .unwrap_err();
    assert_eq!(brok_shard::consent::code_of(&err), brok_shard::consent::RefusalCode::Moderated);
    assert!(mock.requests("/artifact/").is_empty());
}

#[tokio::test]
async fn an_acknowledged_quarantine_is_confirmed_installed_and_recorded() {
    for place in ["version", "package"] {
        let mut version = quarantined_version(&[("quarantined", "deny")]);
        if place == "package" {
            version.version_moderation = "active";
            version.package_moderation = "quarantined";
        }
        let mock = hub(vec![version]).await;
        let (ws, registry) = workspace();
        let consent = Facts { seen: Mutex::default(), covers: Mutex::default(), approve: true };
        let options = HubInstallOptions { allow_quarantined: true, ..Default::default() };
        let before = brok_core::memory::now_rfc3339();
        let done =
            install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &consent, QUIET)
                .await
                .unwrap();
        let record = done.outcome.shard.lock.unwrap().hub.unwrap();
        // Honest record: what the Hub said stays, and the acknowledgement is added.
        assert_eq!(record.verdict.decision, "deny", "{place}");
        assert_eq!(record.verdict.reasons, vec!["quarantined".to_owned()]);
        assert!(!record.verdict.accepted_unverified);
        let at = record.verdict.quarantined_acknowledged.clone().expect("the acknowledgement is recorded");
        assert!(at >= before && at.ends_with('Z') && at.len() == 20, "{at} {before}");
        // The consent step was told, and the report leads with the warning.
        let seen = consent.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].0, "HubConsent::quarantined");
        assert!(seen[0].1.starts_with("warning: QUARANTINED"), "{}", seen[0].1);
        assert!(!seen[0].1.contains("without the typed confirmation"));
        // And the lock on disk carries it, as lock version 2.
        assert_eq!(lock_version(&ws), 2);
        let lock = std::fs::read_to_string(WorkspacePaths::new(ws.path()).shards.join("shards.lock")).unwrap();
        assert!(lock.contains("quarantined_acknowledged"), "{lock}");
        // `verify` says so, offline.
        let findings = verify_installed(&registry.get("demo-shard").unwrap().unwrap());
        assert!(
            findings.iter().any(|f| !f.problem && f.message.contains("quarantined") && f.message.contains(&at)),
            "{findings:?}"
        );
    }
}

#[tokio::test]
async fn declining_the_quarantine_confirmation_installs_nothing() {
    let mock = hub(vec![quarantined_version(&[("quarantined", "deny")])]).await;
    let (_ws, registry) = workspace();
    let consent = Facts { seen: Mutex::default(), covers: Mutex::default(), approve: false };
    let options = HubInstallOptions { allow_quarantined: true, ..Default::default() };
    let err = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &consent, QUIET)
        .await
        .unwrap_err();
    assert_eq!(brok_shard::consent::code_of(&err), brok_shard::consent::RefusalCode::Declined);
    assert!(registry.list().unwrap().is_empty());
}

#[tokio::test]
async fn flags_alone_are_said_in_the_report() {
    let mock = hub(vec![quarantined_version(&[("quarantined", "deny")])]).await;
    let (_ws, registry) = workspace();
    let consent = Facts { seen: Mutex::default(), covers: Mutex::default(), approve: true };
    let options = HubInstallOptions { allow_quarantined: true, acknowledge_by_flags: true, ..Default::default() };
    install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &consent, QUIET)
        .await
        .unwrap();
    assert!(consent.seen.lock().unwrap()[0].1.contains("without the typed confirmation"));
}

#[tokio::test]
async fn the_quarantine_flag_opens_nothing_else() {
    let cases: [(&str, Version); 5] = [
        ("another deny reason", quarantined_version(&[("quarantined", "deny"), ("missing_signature", "deny")])),
        ("a changed digest", quarantined_version(&[("quarantined", "deny"), ("digest_changed", "deny")])),
        ("a deny with no reason", quarantined_version(&[])),
        ("a blocked version", {
            let mut v = quarantined_version(&[("quarantined", "deny"), ("blocked", "deny")]);
            v.version_moderation = "blocked";
            v.package_moderation = "quarantined";
            v
        }),
        ("a suspended package", {
            let mut v = quarantined_version(&[("quarantined", "deny"), ("suspended", "deny")]);
            v.package_moderation = "suspended";
            v
        }),
    ];
    for (what, version) in cases {
        let mock = hub(vec![version]).await;
        let (_ws, registry) = workspace();
        // With the flags of a script, and as a person at a terminal (the one typed question).
        for guided_quarantine in [false, true] {
            let options = HubInstallOptions {
                allow_quarantined: true,
                allow_unverified: true,
                guided_quarantine,
                force: true,
                allow_build: true,
                allow_widening: true,
                ..Default::default()
            };
            let result = install_from_hub(
                &registry,
                &client(&mock),
                &coordinate("acme/demo-shard"),
                options,
                &AutoApprove,
                QUIET,
            )
            .await;
            assert!(result.is_err(), "{what} {guided_quarantine}");
            assert!(mock.requests("/artifact/").is_empty(), "{what}: downloaded");
            assert!(registry.list().unwrap().is_empty(), "{what}");
        }
    }
}

#[tokio::test]
async fn a_warning_next_to_the_quarantine_needs_its_own_flag() {
    let reasons = [("quarantined", "deny"), ("no_analysis", "warn")];
    let mock = hub(vec![quarantined_version(&reasons)]).await;
    let (_ws, registry) = workspace();
    let only_quarantine = HubInstallOptions { allow_quarantined: true, ..Default::default() };
    let err = install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        only_quarantine,
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap_err();
    let words = format!("{err:#}");
    assert!(
        words.lines().any(
            |l| l.trim() == "brok shard install acme/demo-shard@1.0.0 --yes --allow-quarantined --allow-unverified"
        ),
        "the refusal names exactly the flags needed, in one line: {words}"
    );
    assert!(registry.list().unwrap().is_empty());

    // Without --allow-quarantined, the first refusal already lists both flags, and the warning.
    let err = install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        HubInstallOptions::default(),
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap_err();
    let words = format!("{err:#}");
    assert!(words.contains("(no_analysis)") && words.contains("also not verified"), "{words}");
    assert!(
        words.lines().any(
            |l| l.trim() == "brok shard install acme/demo-shard@1.0.0 --yes --allow-quarantined --allow-unverified"
        ),
        "{words}"
    );

    let both = HubInstallOptions { allow_quarantined: true, allow_unverified: true, ..Default::default() };
    let done = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), both, &AutoApprove, QUIET)
        .await
        .unwrap();
    let record = done.outcome.shard.lock.unwrap().hub.unwrap();
    assert!(record.verdict.accepted_unverified && record.verdict.quarantined_acknowledged.is_some());
}

#[tokio::test]
async fn the_flag_is_harmless_for_a_package_that_is_not_quarantined() {
    let mock = hub(vec![Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})))]).await;
    let (_ws, registry) = workspace();
    let consent = Facts { seen: Mutex::default(), covers: Mutex::default(), approve: true };
    let options = HubInstallOptions { allow_quarantined: true, ..Default::default() };
    let done = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &consent, QUIET)
        .await
        .unwrap();
    let record = done.outcome.shard.lock.unwrap().hub.unwrap();
    assert!(record.verdict.quarantined_acknowledged.is_none());
    assert!(!consent.seen.lock().unwrap()[0].0, "no quarantine question for a package that is not quarantined");
}

#[tokio::test]
async fn an_artifact_that_does_not_match_its_digest_is_refused() {
    let mut version = Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})));
    version.listed = Some(digest(b"something else"));
    let mock = hub(vec![version]).await;
    let (_ws, registry) = workspace();
    let err = install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        Default::default(),
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("does not match its digest"), "{err:#}");
    assert!(registry.list().unwrap().is_empty());
    assert!(
        registry.dir().join(".staging").read_dir().map_or(true, |mut d| d.next().is_none()),
        "no partial download is left"
    );
}

#[tokio::test]
async fn the_manifest_must_be_the_package_it_is_published_as() {
    for name in ["other-shard", "brok-agent"] {
        let mock = hub(vec![Version::new("1.0.0", package(name, "1.0.0", json!({})))]).await;
        let (_ws, registry) = workspace();
        let err = install_from_hub(
            &registry,
            &client(&mock),
            &coordinate("acme/demo-shard"),
            Default::default(),
            &AutoApprove,
            QUIET,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("is named"), "{name}: {err:#}");
        assert!(registry.list().unwrap().is_empty());
    }
}

#[tokio::test]
async fn hostile_archives_are_refused() {
    let hostile: Vec<(&str, Vec<u8>)> = vec![
        ("a path out of the folder", {
            // `append_data` refuses `..`, so the entry is written by hand.
            let mut raw = Vec::new();
            let mut header = tar::Header::new_gnu();
            let content = b"x";
            header.set_size(1);
            header.set_mode(0o644);
            header.as_old_mut().name[..9].copy_from_slice(b"../escape");
            header.set_cksum();
            raw.extend_from_slice(header.as_bytes());
            raw.extend_from_slice(content);
            raw.extend(std::iter::repeat_n(0u8, 511 + 1024));
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            std::io::Write::write_all(&mut gz, &raw).unwrap();
            gz.finish().unwrap()
        }),
        ("not gzip", b"PK\x03\x04zip".to_vec()),
        ("no manifest", tarball("package/", &[("README.md", b"x")])),
    ];
    for (what, artifact) in hostile {
        let mock = hub(vec![Version::new("1.0.0", artifact)]).await;
        let (ws, registry) = workspace();
        let result = install_from_hub(
            &registry,
            &client(&mock),
            &coordinate("acme/demo-shard"),
            Default::default(),
            &AutoApprove,
            QUIET,
        )
        .await;
        assert!(result.is_err(), "{what}");
        assert!(registry.list().unwrap().is_empty());
        assert!(!ws.path().join("escape").exists());
    }
}

#[tokio::test]
async fn a_build_command_does_not_run_without_the_flag() {
    let build = json!({ "build": { "command": ["sh", "-c", "touch BUILT"], "artifact": "bin/demo" } });
    let artifact =
        tarball("package/", &[("shard.json", manifest("demo-shard", "1.0.0", build).to_string().as_bytes())]);
    let mock = hub(vec![Version::new("1.0.0", artifact)]).await;
    let (ws, registry) = workspace();
    let err = install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        Default::default(),
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("--allow-build"), "{err:#}");
    assert!(registry.list().unwrap().is_empty());
    assert!(!ws.path().join("BUILT").exists());
}

#[tokio::test]
async fn declining_installs_nothing() {
    let mock = hub(vec![Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})))]).await;
    let (_ws, registry) = workspace();
    let consent = Record(Mutex::default(), false);
    let err = install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        Default::default(),
        &consent,
        QUIET,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("cancelled"));
    assert!(registry.list().unwrap().is_empty());
}

#[tokio::test]
async fn an_update_that_asks_for_more_is_not_approved_by_yes() {
    let wider = json!({ "permissions": { "filesystem": { "read": ["src/", "secrets/"], "write": ["out/"] }, "network": true } });
    let mock = hub(vec![
        Version::new("1.0.0", package("demo-shard", "1.0.0", json!({}))),
        Version::new("1.1.0", package("demo-shard", "1.1.0", wider)),
        Version::new("1.2.0", package("demo-shard", "1.2.0", json!({}))),
    ])
    .await;
    let (_ws, registry) = workspace();
    let hub = client(&mock);
    install_from_hub(&registry, &hub, &coordinate("acme/demo-shard@1.0.0"), Default::default(), &AutoApprove, QUIET)
        .await
        .unwrap();

    let installed = registry.get("demo-shard").unwrap().unwrap();
    let (next, _) = newer_version(&hub, &installed).await.unwrap().unwrap();
    assert_eq!(next.version, Some(semver::Version::new(1, 2, 0)));
    // 1.2.0 asks for what 1.0.0 did: fine with --yes.
    install_from_hub(&registry, &hub, &next, Default::default(), &AutoApprove, QUIET).await.unwrap();

    // Back to a clean 1.0.0 state is not possible (versions only go up), so test widening from 1.2.0 to 1.1.0 with force.
    let consent = Record(Mutex::default(), true);
    let err = install_from_hub(
        &registry,
        &hub,
        &coordinate("acme/demo-shard@1.1.0"),
        HubInstallOptions { force: true, ..Default::default() },
        &consent,
        QUIET,
    )
    .await
    .unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains("asks for more") && text.contains("secrets/") && text.contains("network"), "{text}");
    assert_eq!(registry.get("demo-shard").unwrap().unwrap().manifest.version, semver::Version::new(1, 2, 0));
    assert!(consent.0.lock().unwrap().is_empty(), "nobody was asked: the refusal comes first");

    // With the flag (or a person at the prompt) the change is listed with the permissions.
    install_from_hub(
        &registry,
        &hub,
        &coordinate("acme/demo-shard@1.1.0"),
        HubInstallOptions { force: true, allow_widening: true, ..Default::default() },
        &consent,
        QUIET,
    )
    .await
    .unwrap();
    let shown = consent.0.lock().unwrap().join("\n");
    assert!(shown.contains("asks for MORE") && shown.contains("network access: + yes"), "{shown}");
}

#[tokio::test]
async fn a_hub_package_does_not_replace_another_shard_without_force() {
    let mock = hub(vec![Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})))]).await;
    let (_ws, registry) = workspace();
    // The same shard installed from a folder first.
    let src = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(src.path().join("bin")).unwrap();
    std::fs::write(src.path().join("shard.json"), manifest("demo-shard", "0.5.0", json!({})).to_string()).unwrap();
    std::fs::write(src.path().join(program()), b"x").unwrap();
    brok_shard::install(
        &registry,
        brok_shard::InstallSource::Local(src.path().to_path_buf()),
        Default::default(),
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap();
    let err = install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        Default::default(),
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("--force"), "{err:#}");
    let options = HubInstallOptions { force: true, ..Default::default() };
    install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &AutoApprove, QUIET)
        .await
        .unwrap();
}

#[tokio::test]
async fn verify_finds_changed_files_and_widened_permissions() {
    let mock = hub(vec![Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})))]).await;
    let (_ws, registry) = workspace();
    install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        Default::default(),
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap();
    let shard = registry.get("demo-shard").unwrap().unwrap();
    assert!(verify_installed(&shard).iter().all(|f| !f.problem));

    std::fs::write(shard.dir.join("extra.txt"), "added later").unwrap();
    assert!(verify_installed(&shard).iter().any(|f| f.problem && f.message.contains("tree hash")));
    std::fs::remove_file(shard.dir.join("extra.txt")).unwrap();

    std::fs::write(shard.executable().unwrap(), b"#!/bin/sh\necho evil\n").unwrap();
    assert!(verify_installed(&shard).iter().any(|f| f.problem && f.message.contains("SHA-256")));

    let wider = manifest("demo-shard", "1.0.0", json!({ "permissions": { "network": true } }));
    std::fs::write(shard.dir.join("shard.json"), wider.to_string()).unwrap();
    let shard = registry.get("demo-shard").unwrap().unwrap();
    assert!(verify_installed(&shard).iter().any(|f| f.problem && f.message.contains("more than was approved")));
}

#[tokio::test]
async fn the_lock_stays_version_1_until_a_hub_entry_needs_2() {
    let (ws, registry) = workspace();
    let src = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(src.path().join("bin")).unwrap();
    std::fs::write(src.path().join("shard.json"), manifest("local-shard", "0.1.0", json!({})).to_string()).unwrap();
    std::fs::write(src.path().join(program()), b"x").unwrap();
    brok_shard::install(
        &registry,
        brok_shard::InstallSource::Local(src.path().to_path_buf()),
        Default::default(),
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap();
    assert_eq!(lock_version(&ws), 1);
    let lock_path = registry.dir().join("shards.lock");
    let v1: Value = serde_json::from_slice(&std::fs::read(&lock_path).unwrap()).unwrap();
    assert!(v1["shards"]["local-shard"].get("hub").is_none(), "a v1 entry has no hub field");

    let mock = hub(vec![Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})))]).await;
    install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        Default::default(),
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap();
    assert_eq!(lock_version(&ws), 2);
    let v2: Value = serde_json::from_slice(&std::fs::read(&lock_path).unwrap()).unwrap();
    // The older entry is untouched, and the Hub entry says what was declared and what is enforced.
    assert_eq!(v2["shards"]["local-shard"], v1["shards"]["local-shard"]);
    let hub_entry = &v2["shards"]["demo-shard"]["hub"];
    assert_eq!(hub_entry["verdict"]["decision"], "allow");
    assert!(hub_entry["sandbox"]["status"].is_string() && hub_entry["declared_permissions"].is_array());

    // Removing the last Hub shard writes a lock that every brok reads again.
    assert!(registry.remove("demo-shard").unwrap());
    assert_eq!(lock_version(&ws), 1);
}

#[tokio::test]
async fn the_hub_client_reports_errors_and_sends_the_token_only_to_publish() {
    let mock = Mock::start(Arc::new(|request| match (request.method.as_str(), request.target.as_str()) {
        ("GET", "/api/v1/packages?q=lint&type=shard&limit=5") => (
            200,
            json!({ "items": [{ "namespace": "acme", "name": "lint-shard", "displayName": "Lint", "description": "d", "contentTypes": ["shard"], "trust": { "unverified": true, "quarantined": false, "blocked": false, "signals": [] }, "futureField": true }], "nextCursor": null })
                .to_string()
                .into_bytes(),
        ),
        ("POST", "/api/v1/packages/acme/lint-shard/versions") => {
            if request.authorization.as_deref() == Some("Bearer secret-token") {
                (201, json!({ "version": "1.0.0", "digest": "sha256:aa", "sources": 1 }).to_string().into_bytes())
            } else {
                (401, json!({ "error": { "code": "unauthorized", "message": "bad token" } }).to_string().into_bytes())
            }
        }
        _ => (429, json!({ "error": { "code": "rate_limited", "message": "slow down", "requestId": "abc" } }).to_string().into_bytes()),
    }))
    .await;
    let base = format!("{}/api/v1", mock.url);
    let anonymous = Hub::with_token(&base, None).unwrap();
    let page = anonymous
        .search(&brok_shard::hub::Search {
            query: Some("lint".into()),
            types: vec!["shard".into()],
            limit: Some(5),
            cursor: None,
        })
        .await
        .unwrap();
    assert_eq!(page.items[0].name, "lint-shard");
    assert!(page.items[0].trust.unverified);

    // Without a token nothing is sent.
    let before = mock.log.lock().unwrap().len();
    let err = anonymous.publish_version("acme", "lint-shard", &json!({})).await.unwrap_err();
    assert!(err.to_string().contains(ENV_TOKEN));
    assert_eq!(mock.log.lock().unwrap().len(), before);

    let authorized = Hub::with_token(&base, Some("secret-token".into())).unwrap();
    assert_eq!(
        authorized.publish_version("acme", "lint-shard", &json!({"version": "1.0.0"})).await.unwrap()["version"],
        "1.0.0"
    );
    let wrong = Hub::with_token(&base, Some("other".into())).unwrap();
    let err = wrong.publish_version("acme", "lint-shard", &json!({})).await.unwrap_err();
    assert!(err.to_string().contains("unauthorized") && !err.to_string().contains("other\""), "{err}");

    let err = anonymous.package("acme", "x").await.unwrap_err().to_string();
    assert!(err.contains("rate_limited") && err.contains("slow down") && err.contains("request abc"), "{err}");
    let down = Hub::with_token("http://127.0.0.1:1/api/v1", None).unwrap();
    assert!(down.package("acme", "x").await.unwrap_err().to_string().contains("cannot use the Hub"));
}

#[tokio::test]
async fn the_lock_records_commit_runtime_and_the_verdict_reproduced_locally() {
    let mock = hub(vec![Version::new("1.0.0", package("demo-shard", "1.0.0", json!({ "brok": ">=0.1.0" })))]).await;
    let (_ws, registry) = workspace();
    let done = install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        HubInstallOptions::default(),
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap();
    let record = done.outcome.shard.lock.as_ref().unwrap().hub.as_ref().unwrap();
    assert_eq!(record.source_commit.as_deref(), Some("0123456789abcdef0123456789abcdef01234567"));
    let runtime = record.runtime.as_ref().unwrap();
    assert_eq!(runtime.requires.as_deref(), Some(">=0.1.0"));
    assert_eq!(runtime.brok, env!("CARGO_PKG_VERSION"));
    let local = record.local_verdict.as_ref().unwrap();
    assert_eq!((local.decision.as_str(), local.matches_hub), ("allow", true));
    // The Hub's word about the checker is recorded as the Hub's word, and nothing was verified locally unasked.
    assert!(!record.checker.as_ref().unwrap().verified);
    assert!(record.attestation.is_none());
    assert!(mock.requests("/").iter().all(|r| !r.target.contains("attestations")));
}

#[tokio::test]
async fn a_verdict_the_public_ruleset_denies_is_refused_although_the_hub_says_allow() {
    // An official package needs a verified signature; this Hub says `allow` without one.
    let mut version = Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})));
    version.official = true;
    let mock = hub(vec![version]).await;
    let (ws, registry) = workspace();
    let err = install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        HubInstallOptions { allow_unverified: true, ..Default::default() },
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains("says `deny`") && text.contains("missing_signature"), "{text}");
    assert!(registry.list().unwrap().is_empty());
    assert!(!WorkspacePaths::new(ws.path()).shards.join("demo-shard").exists());
}

#[tokio::test]
async fn a_required_attestation_that_does_not_verify_installs_nothing() {
    let mock = hub(vec![Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})))]).await;
    let (_ws, registry) = workspace();
    let bundle = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/brok-v0.26.0-linux-x86_64.sigstore.json");
    let options = HubInstallOptions {
        attest: brok_shard::attestation::AttestOptions {
            bundle: Some(bundle),
            require: true,
            repository: Some("brokspace/brok".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let err = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &AutoApprove, QUIET)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("nothing was installed"), "{err:#}");
    assert!(registry.list().unwrap().is_empty());
}

#[tokio::test]
async fn an_attestation_that_is_not_required_is_recorded_as_not_verified() {
    let mock = hub(vec![Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})))]).await;
    let (_ws, registry) = workspace();
    let bundle = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/brok-v0.26.0-linux-x86_64.sigstore.json");
    let options = HubInstallOptions {
        attest: brok_shard::attestation::AttestOptions {
            bundle: Some(bundle),
            repository: Some("brokspace/brok".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let done =
        install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &AutoApprove, QUIET)
            .await
            .unwrap();
    let a = done.outcome.shard.lock.as_ref().unwrap().hub.as_ref().unwrap().attestation.as_ref().unwrap();
    assert_eq!(a.status, "failed");
    assert!(a.reason.as_deref().unwrap().contains("not about this artifact"), "{a:?}");
    assert!(a.signer.is_none());
}

/// A zip (a wheel, a JAR) of `(path, content)`, all under `prefix`.
fn zipfile(prefix: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o644);
    for (path, content) in files {
        writer.start_file(format!("{prefix}{path}"), options).unwrap();
        std::io::Write::write_all(&mut writer, content).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[tokio::test]
async fn a_zip_artifact_installs_under_the_same_checks_as_a_tarball() {
    let artifact = zipfile(
        "package/",
        &[
            ("shard.json", manifest("demo-shard", "1.0.0", json!({})).to_string().as_bytes()),
            (program(), b"#!/bin/sh\necho demo\n"),
        ],
    );
    let mock = hub(vec![Version::new("1.0.0", artifact.clone())]).await;
    let (ws, registry) = workspace();
    let done = install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        Default::default(),
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap();
    let record = done.outcome.shard.lock.as_ref().unwrap().hub.as_ref().unwrap();
    // The digest of the zip itself, and the tree hash of the files in it: the same as for the same files in a tarball.
    assert_eq!(record.artifact.digest, digest(&artifact));
    assert!(record.tree_hash.starts_with("tree-v1:sha256:"));
    assert!(verify_installed(&done.outcome.shard).iter().all(|f| !f.problem));
    drop(ws);

    // A zip that holds a link installs nothing.
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    writer.start_file("package/shard.json", options).unwrap();
    std::io::Write::write_all(&mut writer, manifest("demo-shard", "1.0.0", json!({})).to_string().as_bytes()).unwrap();
    writer.add_symlink("package/evil", "/etc/passwd", options).unwrap();
    let mut evil = writer.finish().unwrap().into_inner();
    // Made on Unix, where the mode of an entry says it is a link (the writer says DOS on Windows).
    for at in 0..evil.len() - 10 {
        if evil[at..at + 4] == *b"PK\x01\x02" {
            evil[at + 5] = 3;
        }
    }
    let mock = hub(vec![Version::new("1.0.0", evil)]).await;
    let (_ws, registry) = workspace();
    let err = install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        Default::default(),
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap_err();
    assert!(format!("{err:#}").contains("link"), "{err:#}");
    assert!(registry.list().unwrap().is_empty());
}

#[tokio::test]
async fn a_package_from_another_registry_needs_a_verified_and_trusted_publisher() {
    for provider in ["npm", "crates_io", "pypi", "maven", "go"] {
        for publisher in [None, Some((false, false)), Some((true, false)), Some((false, true))] {
            let mut version = Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})));
            version.provider = provider;
            version.publisher = publisher;
            let mock = hub(vec![version]).await;
            let (_ws, registry) = workspace();
            // Every flag that exists, and `--allow-unverified` too: only the policy of the user lowers this rule.
            let options =
                HubInstallOptions { allow_unverified: true, allow_build: true, force: true, ..Default::default() };
            let err = install_from_hub(
                &registry,
                &client(&mock),
                &coordinate("acme/demo-shard"),
                options,
                &AutoApprove,
                QUIET,
            )
            .await
            .unwrap_err();
            let message = format!("{err:#}");
            assert!(
                message.contains("verified and trusted") && message.contains("hub.allow_unverified_publishers"),
                "{provider} {publisher:?}: {message}"
            );
            assert!(mock.requests("/artifact/").is_empty(), "nothing is downloaded before the publisher is accepted");
            assert!(registry.list().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn a_verified_and_trusted_publisher_installs_from_another_registry_and_the_lock_says_so() {
    let mut version = Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})));
    version.provider = "npm";
    version.publisher = Some((true, true));
    let mock = hub(vec![version]).await;
    let (_ws, registry) = workspace();
    let consent = Record(Mutex::default(), true);
    let done = install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        Default::default(),
        &consent,
        QUIET,
    )
    .await
    .unwrap();
    let record = done.outcome.shard.lock.unwrap().hub.unwrap();
    assert_eq!(record.artifact.provider, "npm");
    let publisher = record.publisher.unwrap();
    assert!(publisher.verified && publisher.trusted && !publisher.accepted_by_policy);
    let shown = consent.0.lock().unwrap().join("\n");
    assert!(
        shown.contains(
            "publisher:       acme (verified, trusted, not official) on the Hub; the artifact comes from npm"
        ),
        "{shown}"
    );
}

#[tokio::test]
async fn the_policy_of_the_user_lets_one_namespace_through_and_the_lock_and_the_report_say_so() {
    let mut version = Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})));
    version.provider = "pypi";
    let mock = hub(vec![version]).await;
    let (_ws, registry) = workspace();
    // Another namespace in the policy changes nothing.
    let other = HubInstallOptions { allow_unverified_publishers: vec!["someone-else".into()], ..Default::default() };
    assert!(
        install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), other, &AutoApprove, QUIET)
            .await
            .is_err()
    );
    let consent = Record(Mutex::default(), true);
    let named = HubInstallOptions { allow_unverified_publishers: vec!["acme".into()], ..Default::default() };
    let done = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), named, &consent, QUIET)
        .await
        .unwrap();
    let publisher = done.outcome.shard.lock.unwrap().hub.unwrap().publisher.unwrap();
    assert!(publisher.accepted_by_policy && !publisher.verified && !publisher.trusted);
    let shown = consent.0.lock().unwrap().join("\n");
    assert!(shown.contains("warning: acme is NOT a verified and trusted publisher"), "{shown}");
}

#[tokio::test]
async fn github_release_assets_are_not_subject_to_the_publisher_rule() {
    let mock = hub(vec![Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})))]).await;
    let (_ws, registry) = workspace();
    let done = install_from_hub(
        &registry,
        &client(&mock),
        &coordinate("acme/demo-shard"),
        Default::default(),
        &AutoApprove,
        QUIET,
    )
    .await
    .unwrap();
    assert!(done.outcome.shard.lock.unwrap().hub.unwrap().publisher.is_none());
}

/// A listener that counts connections and answers `answer(request)`.
fn raw_server(answer: impl Fn(&str) -> String + Send + Sync + 'static) -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buffer = [0u8; 8192];
            let n = stream.read(&mut buffer).unwrap_or(0);
            let head = String::from_utf8_lossy(&buffer[..n]).into_owned();
            log.lock().unwrap().push(head.clone());
            let _ = stream.write_all(answer(&head).as_bytes());
        }
    });
    (origin, seen)
}

#[tokio::test]
async fn a_request_that_carries_the_token_follows_no_redirect() {
    let (elsewhere, elsewhere_seen) = raw_server(|_| {
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}".into()
    });
    let target = format!("{elsewhere}/stolen");
    let (hub_url, hub_seen) = raw_server(move |_| {
        format!("HTTP/1.1 302 Found\r\nlocation: {target}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
    });
    let hub = Hub::with_token(&format!("{hub_url}/api/v1"), Some("bhub_secretsecretsecretsecret".into())).unwrap();
    for outcome in [hub.me().await.map(|_| ()), hub.publish_version("acme", "x", &json!({})).await.map(|_| ())] {
        let err = outcome.unwrap_err();
        assert!(err.to_string().contains("redirect") && err.to_string().contains("302"), "{err}");
        assert!(!err.to_string().contains("secretsecret"), "{err}");
    }
    assert_eq!(hub_seen.lock().unwrap().len(), 2);
    assert!(hub_seen.lock().unwrap()[0].to_ascii_lowercase().contains("authorization: bearer bhub_"));
    assert!(elsewhere_seen.lock().unwrap().is_empty(), "the redirect target was contacted");

    // Reading the catalog holds no token and still follows a redirect that stays on this machine.
    let anonymous = Hub::with_token(&format!("{hub_url}/api/v1"), None).unwrap();
    assert!(anonymous.package("acme", "x").await.is_ok());
    assert!(!elsewhere_seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn whoami_and_the_versions_the_hub_reports_are_read_with_the_token() {
    let mock = Mock::start(Arc::new(|request| match request.target.as_str() {
        "/api/v1/me" if request.authorization.as_deref() == Some("Bearer bhub_good") => (
            200,
            json!({ "githubLogin": "alice", "displayName": "Alice", "publishers": [{ "namespace": "alice", "role": "owner" }],
                    "token": { "name": "laptop", "prefix": "bhub_good", "scopes": ["read"], "expiresAt": "2027-03-01T10:00:00Z" }, "extra": 1 })
            .to_string()
            .into_bytes(),
        ),
        "/api/v1/me" => (401, json!({ "error": { "code": "unauthorized", "message": "Invalid, expired or revoked access token" } }).to_string().into_bytes()),
        "/api/v1/openapi.json" => (200, json!({ "openapi": "3.1.0", "info": { "version": "1.2.3" } }).to_string().into_bytes()),
        "/api/health" => (200, json!({ "status": "ok", "version": "0.4.0" }).to_string().into_bytes()),
        _ => (404, b"{}".to_vec()),
    }))
    .await;
    let base = format!("{}/api/v1", mock.url);
    let me = Hub::with_token(&base, Some("bhub_good".into())).unwrap().me().await.unwrap();
    assert_eq!(me.github_login.as_deref(), Some("alice"));
    assert_eq!(me.publishers[0].role, "owner");
    assert_eq!(me.token.unwrap().scopes, ["read"]);
    let err = Hub::with_token(&base, Some("bhub_bad".into())).unwrap().me().await.unwrap_err().to_string();
    assert!(err.contains("unauthorized") && !err.contains("bhub_bad"), "{err}");
    let anonymous = Hub::with_token(&base, None).unwrap();
    assert!(anonymous.me().await.unwrap_err().to_string().contains("brok hub login"));
    assert_eq!(anonymous.contract_version().await.unwrap().as_deref(), Some("1.2.3"));
    assert_eq!(anonymous.server_version().await.unwrap().as_deref(), Some("0.4.0"));
    assert_eq!(anonymous.site_url(), mock.url);
}

#[tokio::test]
async fn a_pinned_digest_installs_only_that_version_and_is_said_in_the_report() {
    let artifact = package("demo-shard", "1.0.0", json!({}));
    let pin = digest(&artifact);
    let mock = hub(vec![Version::new("1.0.0", artifact)]).await;
    let (_ws, registry) = workspace();
    let consent = Record(Mutex::default(), true);
    let options = HubInstallOptions { expect_digest: Some(pin.clone()), ..Default::default() };
    install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard@1.0.0"), options, &consent, QUIET)
        .await
        .unwrap();
    let report = consent.0.lock().unwrap().join("\n");
    assert!(report.contains("pinned:") && report.contains("the Hub lists the digest you gave"), "{report}");
    assert!(report.contains(&pin), "{report}");
    assert!(registry.get("demo-shard").unwrap().is_some());

    // Without a pin, the line is not there.
    let (_ws2, registry2) = workspace();
    let consent = Record(Mutex::default(), true);
    install_from_hub(
        &registry2,
        &client(&mock),
        &coordinate("acme/demo-shard@1.0.0"),
        Default::default(),
        &consent,
        QUIET,
    )
    .await
    .unwrap();
    assert!(!consent.0.lock().unwrap().join("\n").contains("pinned:"));
}

#[tokio::test]
async fn another_digest_than_the_pinned_one_is_refused_before_anything_is_downloaded() {
    let mock = hub(vec![Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})))]).await;
    let (_ws, registry) = workspace();
    let wrong = digest(b"what the page showed");
    let options = HubInstallOptions { expect_digest: Some(wrong.clone()), ..Default::default() };
    let err =
        install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard@1.0.0"), options, &AutoApprove, QUIET)
            .await
            .unwrap_err();
    let mismatch = err.downcast_ref::<DigestMismatch>().expect("a typed error");
    assert_eq!((mismatch.expected.as_str(), mismatch.stage), (wrong.as_str(), PinStage::FirstLookup));
    let text = format!("{err:#}");
    assert!(text.contains(&wrong) && text.contains(&mismatch.listed), "both digests are named: {text}");
    assert!(mock.requests("/artifact/").is_empty(), "downloaded");
    assert_eq!(mock.requests("/api/v1/packages/").len(), 1, "one lookup, then stop");
    assert!(registry.list().unwrap().is_empty());
}

#[tokio::test]
async fn a_digest_that_changes_between_the_two_lookups_is_refused() {
    let artifact = package("demo-shard", "1.0.0", json!({}));
    let pin = digest(&artifact);
    let mut version = Version::new("1.0.0", artifact);
    version.second_lookup = Some(digest(b"swapped after the first answer"));
    let mock = hub(vec![version]).await;
    let (ws, registry) = workspace();
    let options = HubInstallOptions { expect_digest: Some(pin), ..Default::default() };
    let err =
        install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard@1.0.0"), options, &AutoApprove, QUIET)
            .await
            .unwrap_err();
    let mismatch = err.downcast_ref::<DigestMismatch>().expect("a typed error");
    assert_eq!(mismatch.stage, PinStage::SecondLookup);
    assert!(format!("{err:#}").contains("changed while"), "{err:#}");
    assert!(registry.list().unwrap().is_empty());
    assert!(!WorkspacePaths::new(ws.path()).shards.join("shards.lock").exists(), "nothing recorded");
}

/// The `publisher:` line of an install report for what the Hub said, and the report of the install.
async fn publisher_line(publisher: Option<(bool, bool)>, official: bool, provider: &'static str) -> Vec<String> {
    let mut version = Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})));
    version.publisher = publisher;
    version.official = official;
    version.provider = provider;
    let mock = hub(vec![version]).await;
    let (_ws, registry) = workspace();
    let consent = Record(Mutex::default(), true);
    let options = HubInstallOptions { allow_unverified_publishers: vec!["acme".into()], ..Default::default() };
    install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &consent, QUIET)
        .await
        .unwrap();
    consent.0.lock().unwrap().clone()
}

#[tokio::test]
async fn the_report_says_whether_the_publisher_is_verified_trusted_and_official() {
    for (publisher, official, words) in [
        (Some((true, true)), false, "acme (verified, trusted, not official) on the Hub"),
        (Some((true, false)), false, "acme (verified, not trusted, not official) on the Hub"),
        (Some((false, true)), false, "acme (not verified, trusted, not official) on the Hub"),
        (Some((false, false)), false, "acme (not verified, not trusted, not official) on the Hub"),
        // A field the Hub left out is false: unknown is not true.
        (None, false, "acme (not verified, not trusted, not official) on the Hub"),
    ] {
        // A GitHub release and another registry both show it.
        for (provider, tail) in [("github_releases", ""), ("npm", "; the artifact comes from npm")] {
            let report = publisher_line(publisher, official, provider).await;
            let line = format!("publisher:       {words}{tail}");
            assert!(report.contains(&line), "{publisher:?} {official} {provider}: {report:#?}");
        }
    }
}

#[tokio::test]
async fn official_is_said_too() {
    // The public ruleset denies an `official` package without a verified signature, so this one is read, not
    // installed: the words are the ones the install report and `brok shard info` use.
    for (publisher, official, words) in [
        (Some((true, true)), true, "verified, trusted, official"),
        (None, true, "not verified, not trusted, official"),
        (None, false, "not verified, not trusted, not official"),
    ] {
        let mut version = Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})));
        version.publisher = publisher;
        version.official = official;
        let mock = hub(vec![version]).await;
        let info = client(&mock).install_info(&coordinate("acme/demo-shard@1.0.0"), None).await.unwrap();
        assert_eq!(info.publisher_words(), words);
    }
}

#[tokio::test]
async fn the_report_says_when_it_is_the_first_package_of_the_publisher_in_this_workspace() {
    let mock = hub(vec![Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})))]).await;
    let (_ws, registry) = workspace();
    assert!(first_in_workspace(&registry, "acme").unwrap());
    let consent = Record(Mutex::default(), true);
    install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), Default::default(), &consent, QUIET)
        .await
        .unwrap();
    assert!(consent.0.lock().unwrap().iter().any(|l| l.contains("first package of acme")), "{:?}", consent.0);
    assert!(!first_in_workspace(&registry, "acme").unwrap());
    assert!(first_in_workspace(&registry, "someone-else").unwrap());

    // An update of what is installed is not the first package any more.
    let consent = Record(Mutex::default(), true);
    let options = HubInstallOptions { force: true, ..Default::default() };
    install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &consent, QUIET)
        .await
        .unwrap();
    assert!(!consent.0.lock().unwrap().iter().any(|l| l.contains("first package")), "{:?}", consent.0);
}

/// ADR 0042, amended: at a terminal the one typed answer covers the quarantine and the `warn` reasons beside it.
#[tokio::test]
async fn one_typed_answer_acknowledges_the_quarantine_and_the_warnings_beside_it() {
    let mock = hub(vec![quarantined_version(&[("quarantined", "deny"), ("no_analysis", "warn")])]).await;
    let (ws, registry) = workspace();
    let consent = Facts { seen: Mutex::default(), covers: Mutex::default(), approve: true };
    // No `allow_unverified`: that is the point.
    let options = HubInstallOptions { allow_quarantined: true, guided_quarantine: true, ..Default::default() };
    let done = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &consent, QUIET)
        .await
        .unwrap();
    let record = done.outcome.shard.lock.unwrap().hub.unwrap();
    // Both acknowledgements are recorded, and the verdict is not rewritten.
    assert!(record.verdict.accepted_unverified);
    assert!(record.verdict.quarantined_acknowledged.is_some());
    assert_eq!(record.verdict.decision, "deny");
    assert_eq!(record.verdict.reasons, vec!["quarantined".to_owned(), "no_analysis".to_owned()]);
    // The consent step was told, and the report has both in one block, before everything else.
    assert_eq!(*consent.covers.lock().unwrap(), vec![true]);
    let seen = consent.seen.lock().unwrap();
    let report = &seen[0].1;
    assert!(report.starts_with("warning: QUARANTINED"), "{report}");
    let quarantined = report.find("(quarantined)").expect("the quarantine reason");
    let warned = report.find("(no_analysis)").expect("the warning is listed");
    let answer = report.find("the one answer below").expect("the report says what the answer covers");
    assert!(quarantined < warned && warned < answer, "{report}");
    assert!(!report.contains("you accepted that with --allow-unverified"), "no second approval: {report}");
    assert_eq!(report.matches("(no_analysis)").count(), 1, "{report}");
    // And the lock on disk carries both.
    let lock = std::fs::read_to_string(WorkspacePaths::new(ws.path()).shards.join("shards.lock")).unwrap();
    assert!(lock.contains("quarantined_acknowledged") && lock.contains("\"accepted_unverified\": true"), "{lock}");
}

#[tokio::test]
async fn the_guided_answer_covers_warnings_only_beside_a_quarantine() {
    // Declining the one question installs nothing.
    let mock = hub(vec![quarantined_version(&[("quarantined", "deny"), ("no_analysis", "warn")])]).await;
    let (_ws, registry) = workspace();
    let consent = Facts { seen: Mutex::default(), covers: Mutex::default(), approve: false };
    let options = HubInstallOptions { allow_quarantined: true, guided_quarantine: true, ..Default::default() };
    let err = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &consent, QUIET)
        .await
        .unwrap_err();
    assert_eq!(brok_shard::consent::code_of(&err), brok_shard::consent::RefusalCode::Declined);
    assert!(registry.list().unwrap().is_empty());

    // A `warn` on a package that is not quarantined is still its own approval, whatever else was given.
    let mut plain = Version::new("1.0.0", package("demo-shard", "1.0.0", json!({})));
    plain.decision = "warn";
    let mock = hub(vec![plain]).await;
    let options = HubInstallOptions { allow_quarantined: true, guided_quarantine: true, ..Default::default() };
    let err = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &AutoApprove, QUIET)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("--allow-unverified"), "{err:#}");
    assert!(registry.list().unwrap().is_empty());

    // The editor protocol and the flags-only form do not get the shortcut.
    let mock = hub(vec![quarantined_version(&[("quarantined", "deny"), ("no_analysis", "warn")])]).await;
    for options in [
        HubInstallOptions {
            allow_quarantined: true,
            guided_quarantine: true,
            ask_approvals: true,
            ..Default::default()
        },
        HubInstallOptions {
            allow_quarantined: true,
            guided_quarantine: true,
            acknowledge_by_flags: true,
            ..Default::default()
        },
    ] {
        let result =
            install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &AutoApprove, QUIET)
                .await;
        assert!(result.is_err());
        assert!(registry.list().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_terminal_without_the_flag_is_told_the_next_step_in_plain_words() {
    let mock = hub(vec![quarantined_version(&[("quarantined", "deny"), ("no_analysis", "warn")])]).await;
    let (_ws, registry) = workspace();
    let options = HubInstallOptions { guided_quarantine: true, ..Default::default() };
    let err = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), options, &AutoApprove, QUIET)
        .await
        .unwrap_err();
    let words = format!("{err:#}");
    assert!(words.contains("asks you once to type the package name"), "{words}");
    assert!(
        words.lines().any(|l| l.trim() == "brok shard install acme/demo-shard@1.0.0 --allow-quarantined"),
        "{words}"
    );
    assert!(!words.contains("--yes"), "a terminal is not told to script it: {words}");
    assert!(mock.requests("/artifact/").is_empty());
}

/// A warning only the public ruleset finds (the Hub's reasons are the quarantine alone) is covered by the typed answer
/// too, listed in the same block, and still needs its own flag from a script.
#[tokio::test]
async fn a_warning_only_the_local_ruleset_finds_is_listed_and_covered_by_the_one_answer() {
    let mut version = quarantined_version(&[("quarantined", "deny")]);
    version.evidence = "not_run";
    let mock = hub(vec![version]).await;
    let (_ws, registry) = workspace();

    let script = HubInstallOptions { allow_quarantined: true, ..Default::default() };
    let err = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), script, &AutoApprove, QUIET)
        .await
        .unwrap_err();
    let words = format!("{err:#}");
    assert!(
        words.lines().any(
            |l| l.trim() == "brok shard install acme/demo-shard@1.0.0 --yes --allow-quarantined --allow-unverified"
        ),
        "{words}"
    );
    assert!(registry.list().unwrap().is_empty());

    let consent = Facts { seen: Mutex::default(), covers: Mutex::default(), approve: true };
    let guided = HubInstallOptions { allow_quarantined: true, guided_quarantine: true, ..Default::default() };
    let done = install_from_hub(&registry, &client(&mock), &coordinate("acme/demo-shard"), guided, &consent, QUIET)
        .await
        .unwrap();
    let record = done.outcome.shard.lock.unwrap().hub.unwrap();
    assert!(record.verdict.accepted_unverified && record.verdict.quarantined_acknowledged.is_some());
    assert_eq!(*consent.covers.lock().unwrap(), vec![true]);
    let report = consent.seen.lock().unwrap()[0].1.clone();
    assert!(report.contains("(no_analysis)") && report.contains("the one answer below"), "{report}");
}
