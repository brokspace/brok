//! `brok shard install --consent-stdio`: the consent step talks to the calling program (ADR 0041, section 7).
//!
//! stdout carries only events, one JSON object per line. stderr is free text. stdin is read once, after `consent` was
//! written: one `decision` line. The install itself is the one of `brok shard install`: the same gates, limits and
//! hashes; only where the person is asked changes. Nothing is written outside the staging folder before the reply.
//!
//! Every string that came from outside (the manifest, the Hub, the report) is cleaned before it is written: control and
//! bidirectional override characters are removed and the string is cut at 4096 characters.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::Result;
use brok_core::activity::ActivityLog;
use brok_core::resources::ShardSandbox;
use brok_sdk::ShardManifest;
use brok_shard::consent::{ConsentDecision, ConsentRequest, Need, RefusalCode, code_of, refusal};
use brok_shard::hub::Coordinate;
use brok_shard::os_sandbox::{self as sandbox, Level, Support};
use brok_shard::{Consent, InstallOptions, InstallSource, Registry, ShardSource};
use serde_json::{Value, json};

use super::shard::Command;
use super::shard_hub::{self, Flags, HubFlags, UrlSource};

/// The version of the event format. A breaking change bumps it; additions inside it are additive.
pub const SCHEMA: u32 = 1;
/// Seconds a person has to answer.
const REPLY_SECONDS: u64 = 600;
/// A line of the client is at most this many bytes.
const MAX_REPLY: usize = 4096;
/// Strings that came from outside are cut at this many characters.
const MAX_TEXT: usize = 4096;
/// Shortens the time to answer, for tests. It can only shorten it.
pub const TIMEOUT_ENV: &str = "BROK_CONSENT_STDIO_TIMEOUT_SECS";

/// The writer of the events: one line each, flushed.
pub struct Events {
    out: Mutex<std::io::Stdout>,
}

impl Events {
    fn new() -> Self {
        Self { out: Mutex::new(std::io::stdout()) }
    }

    /// Writes one event. A client that went away is not our error: the install ends at the next read of its answer.
    pub fn send(&self, event: Value) {
        let Ok(mut out) = self.out.lock() else { return };
        let mut line = serde_json::to_string(&clean_value(event)).unwrap_or_else(|_| "{}".into());
        line.push('\n');
        let _ = out.write_all(line.as_bytes()).and_then(|()| out.flush());
    }
}

/// Whether `c` could repaint, hide or reorder text, or end a line.
fn forbidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

/// `text` without control and bidirectional override characters, cut at 4096 characters.
pub fn clean(text: &str) -> String {
    text.chars().filter(|c| !forbidden(*c)).take(MAX_TEXT).collect()
}

fn clean_value(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(clean(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(clean_value).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, clean_value(v))).collect()),
        other => other,
    }
}

/// What the client's reply was, before it is compared with the request.
#[derive(Debug, PartialEq, Eq)]
enum Line {
    /// The first line, without its line break.
    One(Vec<u8>),
    /// End of input, a line that is too long, or a second line: all of them decline.
    Nothing,
}

/// Reads the reply from `input`: exactly one line of at most 4096 bytes. Anything after the first line, in what
/// arrived together with it, is a second line.
fn read_line(input: &mut impl Read) -> Line {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = match input.read(&mut chunk) {
            Ok(0) | Err(_) => {
                // End of input: a last line without a line break counts.
                return if bytes.is_empty() || bytes.len() > MAX_REPLY { Line::Nothing } else { Line::One(bytes) };
            }
            Ok(n) => n,
        };
        bytes.extend_from_slice(&chunk[..n]);
        if let Some(end) = bytes.iter().position(|b| *b == b'\n') {
            let rest = &bytes[end + 1..];
            if end > MAX_REPLY || !rest.is_empty() {
                return Line::Nothing;
            }
            bytes.truncate(end);
            return Line::One(bytes);
        }
        if bytes.len() > MAX_REPLY {
            return Line::Nothing;
        }
    }
}

/// The decision a reply line means for the request `id`, or a decline. Approval is exactly: a JSON object with
/// `event` `decision`, this `id` and `approve` `true`. A flag counts only when it is `true`.
fn parse_reply(line: &Line, id: &str) -> ConsentDecision {
    let Line::One(bytes) = line else { return ConsentDecision::default() };
    let Ok(Value::Object(reply)) = serde_json::from_slice::<Value>(bytes) else { return ConsentDecision::default() };
    let is = |key: &str, value: &Value| reply.get(key) == Some(value);
    if !is("event", &json!("decision")) || !is("id", &json!(id)) || !is("approve", &json!(true)) {
        return ConsentDecision::default();
    }
    ConsentDecision {
        approve: true,
        allow_unverified: is("allowUnverified", &json!(true)),
        accept_permission_changes: is("acceptPermissionChanges", &json!(true)),
    }
}

/// The time to answer: 600 seconds, or less when the environment says so.
fn reply_timeout() -> Duration {
    let seconds = std::env::var(TIMEOUT_ENV).ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(REPLY_SECONDS);
    Duration::from_secs(seconds.min(REPLY_SECONDS))
}

/// Waits for the reply on stdin, or for the time to run out.
fn wait_for_reply(timeout: Duration) -> Line {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read_line(&mut std::io::stdin().lock()));
    });
    rx.recv_timeout(timeout).unwrap_or(Line::Nothing)
}

/// The consent step that asks the client.
struct StdioConsent<'a> {
    events: &'a Events,
    mode: ShardSandbox,
    /// Where the Hub address came from, when the install is from a Hub.
    url_source: Option<UrlSource>,
    timeout: Duration,
}

impl Consent for StdioConsent<'_> {
    fn approve(&self, _: &ShardManifest, _: &[String]) -> bool {
        // Everything goes through `decide`, which carries the approvals that are not given up front.
        false
    }

    fn decide(&self, request: &ConsentRequest<'_>) -> ConsentDecision {
        let id = uuid::Uuid::new_v4().simple().to_string();
        self.events.send(consent_event(request, &id, self.mode, self.url_source));
        parse_reply(&wait_for_reply(self.timeout), &id)
    }
}

fn level_word(level: Level) -> &'static str {
    match level {
        Level::Enforced => "enforced",
        Level::Partial | Level::Allowed => "partially_enforced",
        Level::NotEnforced => "not_enforced",
        Level::Unsupported => "unsupported",
    }
}

/// `read files: a, b` as `{kind: "read files", items: ["a", "b"]}`; warnings stay in `display`.
fn permissions(manifest: &ShardManifest) -> Vec<Value> {
    manifest
        .capability_report()
        .iter()
        .filter(|line| !line.starts_with("warning"))
        .filter_map(|line| {
            let (kind, rest) = line.split_once(':')?;
            let items: Vec<&str> = rest.split(',').map(str::trim).filter(|i| !i.is_empty() && *i != "none").collect();
            Some(json!({ "kind": kind.trim(), "items": items }))
        })
        .collect()
}

/// The `consent` event.
fn consent_event(request: &ConsentRequest<'_>, id: &str, mode: ShardSandbox, url_source: Option<UrlSource>) -> Value {
    let manifest = request.manifest;
    let source = match request.provenance {
        ShardSource::Hub { .. } => {
            let hub = request.hub;
            json!({
                "kind": "hub",
                "package": hub.map(|h| h.package.clone()),
                "version": hub.map(|h| h.version.clone()),
            })
        }
        ShardSource::Git { url, .. } => json!({ "kind": "git", "url": url }),
        ShardSource::Local { path } => json!({ "kind": "path", "path": path }),
        ShardSource::Builtin => json!({ "kind": "path", "path": "" }),
    };
    let hub = request.hub.map(|h| {
        json!({
            "url": h.url,
            "urlSource": url_source.map(|s| match s {
                UrlSource::Flag => "flag",
                UrlSource::Env => "env",
                UrlSource::Config => "config",
                UrlSource::Default => "default",
            }),
        })
    });
    let publisher = request.hub.map(|h| {
        json!({
            "namespace": h.publisher.namespace,
            "verified": h.publisher.verified,
            "trusted": h.publisher.trusted,
            "official": h.publisher.official,
            "firstInWorkspace": h.publisher.first_in_workspace,
        })
    });
    let digests = request
        .hub
        .map(|h| json!({ "version": h.digests.version, "artifact": h.digests.artifact, "tree": h.digests.tree }));
    let verdict = request.hub.map(|h| {
        let v = &h.verdict;
        json!({
            "decision": v.decision,
            "hubDecision": v.hub_decision,
            "localDecision": v.local_decision,
            "tier": v.tier,
            "ruleset": v.ruleset,
            "reasons": v.reasons.iter().map(|(code, message)| json!({ "code": code, "message": message })).collect::<Vec<_>>(),
        })
    });
    let evidence: Vec<Value> = request
        .hub
        .map(|h| h.evidence.iter().map(|e| json!({ "kind": e.kind, "status": e.status, "detail": e.detail })).collect())
        .unwrap_or_default();

    let (sandbox_status, sandbox_detail, sandbox_lines) = if manifest.has_process() {
        let status = sandbox::assess(manifest, mode, &Support::detect());
        (level_word(status.overall()), status.headline(), status.lines())
    } else {
        let detail = "skills only: there is no process to limit".to_owned();
        ("not_enforced", detail.clone(), vec![format!("os sandbox:     {detail}")])
    };

    let mut display = vec![format!("Installing {} {}", manifest.name, manifest.version)];
    if !manifest.description.is_empty() {
        display.push(format!("  {}", manifest.description));
    }
    display.extend(request.report.iter().map(|line| format!("  {line}")));
    display.extend(sandbox_lines.into_iter().map(|line| format!("  {line}")));

    json!({
        "event": "consent",
        "id": id,
        "source": source,
        "shard": {
            "name": manifest.name,
            "version": manifest.version.to_string(),
            "description": (!manifest.description.is_empty()).then(|| manifest.description.clone()),
            "repository": manifest.repository,
        },
        "hub": hub,
        "publisher": publisher,
        "pinned": request.hub.is_some_and(|h| h.pinned),
        "digests": digests,
        "verdict": verdict,
        "evidence": evidence,
        "permissions": permissions(manifest),
        "installed": request.installed.map(|v| json!({ "version": v.to_string() })),
        "widened": request.widened,
        "sandbox": {
            "status": sandbox_status,
            "system": std::env::consts::OS,
            "detail": sandbox_detail,
        },
        "pockets": request.pockets.iter().map(|p| {
            let m = &p.model;
            json!({
                "name": m.name,
                "path": p.path,
                "description": m.description,
                "topics": m.topics,
                "appliesTo": { "languages": m.applies_to.languages, "files": m.applies_to.files, "paths": m.applies_to.paths },
                "items": m.stats.items,
                "tokens": m.stats.tokens,
                "budgetTokens": m.budget_tokens,
                "sourceDigest": m.source_digest,
            })
        }).collect::<Vec<_>>(),
        "needs": request.needs.iter().map(|need: &Need| need.as_str()).collect::<Vec<_>>(),
        "display": display,
    })
}

/// `brok shard install ... --consent-stdio`. Every outcome after the `start` event is an event; the exit code is 0
/// after `installed` and 1 after `error`.
pub async fn run(cwd: &Path, command: Command) -> Result<()> {
    let Command::Install { source, tag, hub, allow_build: _, expect_digest, attest, .. } = command else {
        unreachable!("`--consent-stdio` is a flag of `install`");
    };
    let events = Events::new();
    events.send(json!({ "event": "start", "schema": SCHEMA, "brok": env!("CARGO_PKG_VERSION") }));
    let flags = Flags {
        attest,
        expect_digest,
        yes: false,
        force: false,
        allow_unverified: false,
        // Never from an editor: the flag is a usage error with `--consent-stdio` (ADR 0042).
        allow_quarantined: false,
        allow_build: false,
        accept_permission_changes: false,
    };
    match install(cwd, &events, &source, tag, &hub, flags).await {
        Ok(done) => {
            events.send(done);
            Ok(())
        }
        Err(error) => {
            let code = code_of(&error);
            events.send(json!({ "event": "error", "code": code.as_str(), "message": format!("{error:#}") }));
            Err(super::Reported.into())
        }
    }
}

async fn install(
    cwd: &Path,
    events: &Events,
    source: &str,
    tag: Option<String>,
    hub_flags: &HubFlags,
    flags: Flags,
) -> Result<Value> {
    let workspace = super::workspace(cwd)?;
    let registry = Registry::new(workspace.paths());
    let activity = ActivityLog::new(workspace.paths(), workspace.config());
    let progress = |line: &str| events.send(json!({ "event": "progress", "message": line }));
    let mode = workspace.config().runtime.shard_sandbox;
    let is_hub = Coordinate::looks_like(source) && !Path::new(source).is_dir();
    let timeout = reply_timeout();

    if is_hub {
        anyhow::ensure!(tag.is_none(), "--tag is for git sources; for the Hub write namespace/name@version");
        let target = shard_hub::target_in(cwd, hub_flags);
        // A repository must not choose the Hub that vouches for a link-driven install: before any request.
        if target.source == UrlSource::Config {
            return Err(refusal(
                RefusalCode::HubNotDefault,
                format!(
                    "this repository sets hub.url in brok.yml ({}): an install started from a link does not use a Hub \
                     chosen by a file in the repository. Install it in a terminal with `brok shard install {source}` to \
                     see and approve that Hub there",
                    clean(&target.url)
                ),
            ));
        }
        let hub = brok_shard::hub::Hub::new(Some(&target.url))?;
        let coordinate = Coordinate::parse(source)?;
        let consent = StdioConsent { events, mode, url_source: Some(target.source), timeout };
        let mut options = shard_hub::options(&workspace, &flags, false);
        options.ask_approvals = true;
        options.force = false;
        options.allow_build = false;
        let pinned = options.expect_digest.is_some();
        let done =
            brok_shard::hub_install::install_from_hub(&registry, &hub, &coordinate, options, &consent, &progress)
                .await
                .inspect_err(|e| record_failure(&activity, &coordinate.name, &hub.base_url(), e))?;
        let record = done.outcome.shard.lock.as_ref().and_then(|l| l.hub.as_ref());
        let extra = shard_hub::activity_extra(record, pinned);
        super::shard::record_install(&workspace, &activity, &done.outcome, "consent-stdio", extra)?;
        // Reported for the editor, which reports through brok (brokspace/brok#600); `canVote` is additive.
        let can_vote = shard_hub::report_install(&workspace, &target, &hub, &done.info, "editor").await;
        let mut event = installed(&done.outcome, Some(format!("{}/{}", done.info.namespace, done.info.name)));
        event["canVote"] = json!(can_vote);
        return Ok(event);
    }

    flags.attest.refuse_for_other_sources()?;
    let consent = StdioConsent { events, mode, url_source: None, timeout };
    let spec = InstallSource::parse(source, tag);
    let package = match &spec {
        InstallSource::Git { url, .. } => url.clone(),
        InstallSource::Local(path) => path.display().to_string(),
    };
    let outcome = brok_shard::install(&registry, spec, InstallOptions { force: false }, &consent, &progress)
        .await
        .inspect_err(|e| record_failure(&activity, "", "", e))?;
    super::shard::record_install(&workspace, &activity, &outcome, "consent-stdio", json!({}))?;
    Ok(installed(&outcome, Some(package)))
}

fn record_failure(activity: &ActivityLog, name: &str, hub: &str, error: &anyhow::Error) {
    let mut detail = json!({ "error": format!("{error:#}"), "code": code_of(error).as_str() });
    if !hub.is_empty() {
        detail["hub"] = json!(hub);
    }
    activity.record("install_failed", name, detail);
}

fn installed(outcome: &brok_shard::InstallOutcome, package: Option<String>) -> Value {
    let manifest = &outcome.shard.manifest;
    json!({
        "event": "installed",
        "package": package,
        "name": manifest.name,
        "version": manifest.version.to_string(),
        "restartRequired": manifest.has_process(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_from_outside_lose_control_and_bidirectional_characters_and_are_cut() {
        assert_eq!(clean("a\u{1b}[31mb\nc\u{202e}d\u{2066}e\u{0}f"), "a[31mbcdef");
        assert_eq!(clean(&"x".repeat(5000)).chars().count(), 4096);
        let value = clean_value(json!({ "k": ["a\u{7}b", { "n": 1 }] }));
        assert_eq!(value, json!({ "k": ["ab", { "n": 1 }] }));
    }

    fn reply(text: &str) -> Line {
        read_line(&mut text.as_bytes())
    }

    #[test]
    fn only_a_decision_with_the_id_and_approve_true_approves() {
        let ok = r#"{"event":"decision","id":"abc","approve":true}"#;
        let decision = |text: &str| parse_reply(&reply(text), "abc");
        assert!(decision(&format!("{ok}\n")).approve);
        assert!(decision(ok).approve, "a last line without a line break counts");
        let both = decision(
            r#"{"event":"decision","id":"abc","approve":true,"allowUnverified":true,"acceptPermissionChanges":true}"#,
        );
        assert!(both.allow_unverified && both.accept_permission_changes);
        // A flag that is not exactly `true` is not given.
        let loose = decision(
            r#"{"event":"decision","id":"abc","approve":true,"allowUnverified":"true","acceptPermissionChanges":1}"#,
        );
        assert!(loose.approve && !loose.allow_unverified && !loose.accept_permission_changes);
        for bad in [
            "",
            "\n",
            "not json\n",
            "[]\n",
            r#"{"event":"decision","id":"other","approve":true}"#,
            r#"{"event":"decision","approve":true}"#,
            r#"{"event":"other","id":"abc","approve":true}"#,
            r#"{"event":"decision","id":"abc","approve":false}"#,
            r#"{"event":"decision","id":"abc","approve":"true"}"#,
            r#"{"event":"decision","id":"abc","approve":1}"#,
        ] {
            assert!(!decision(bad).approve, "{bad:?}");
        }
    }

    #[test]
    fn a_second_line_or_a_line_that_is_too_long_declines() {
        let ok = r#"{"event":"decision","id":"abc","approve":true}"#;
        assert_eq!(reply(&format!("{ok}\n{ok}\n")), Line::Nothing);
        assert_eq!(reply(&format!("{ok}\nx")), Line::Nothing);
        assert_eq!(reply(&"a".repeat(MAX_REPLY + 1)), Line::Nothing);
        assert_eq!(reply(&format!("{}\n", "a".repeat(MAX_REPLY + 1))), Line::Nothing);
        assert!(matches!(reply(&format!("{}\n", "a".repeat(MAX_REPLY))), Line::One(_)));
    }

    #[test]
    fn permissions_are_the_capability_report_as_data() {
        let manifest = ShardManifest::from_json(
            r#"{"name":"demo-shard","version":"0.1.0","entrypoint":"bin/demo","permissions":{"filesystem":{"read":["src/","docs/"]},"network":true}}"#,
        )
        .unwrap();
        let list = permissions(&manifest);
        assert!(list.contains(&json!({ "kind": "read files", "items": ["src/", "docs/"] })), "{list:?}");
        assert!(list.contains(&json!({ "kind": "network access", "items": ["yes"] })), "{list:?}");
        assert!(list.contains(&json!({ "kind": "write files", "items": [] })), "{list:?}");
    }
}
