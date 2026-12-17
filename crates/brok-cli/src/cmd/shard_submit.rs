//! `brok shard submit <github-repository-url>`: asks the Hub to list a public GitHub repository as a Community
//! package, with no account and no token ([ADR 0043](../../../../docs/adr/0043-community-submission-from-the-cli.md)).
//!
//! **Anonymous by construction.** This module never calls `shard_hub::credential`, never opens the secret store and
//! never reads `BROK_HUB_TOKEN`: the client it builds holds no token and the submission calls send none. What goes
//! over the wire is the repository address and nothing else. The Hub's answer is somebody else's text (GitHub data),
//! so everything shown is escaped.

use std::time::Duration;

use anyhow::{Result, bail};
use brok_shard::hub::{Hub, HubError, Submission, UrlProblem, parse_github_repository_url};
use console::style;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::shard::Command;
use super::shard_hub::{self, Target, UrlSource};
use crate::ui;

/// Polling starts here and slows to the cap: the Hub lets a reader ask 60 times a minute and caches an answer 15 s.
const FIRST_DELAY: Duration = Duration::from_secs(2);
const MAX_DELAY: Duration = Duration::from_secs(15);
/// Failures to reach the Hub in a row that `--wait` forgives.
const FORGIVEN_FAILURES: u32 = 3;
/// A `Retry-After` longer than this is not obeyed blindly; the next poll still waits this long.
const MAX_RETRY_AFTER: u64 = 120;

/// Where the Hub documents the two ways in, for the messages.
const PUBLISH_DOCS: &str = "https://github.com/brokspace/brok/blob/main/docs/shards.md#publishing";

/// The public page of a submission: `<hub site>/publish/status/<id>`.
fn public_status_url(hub: &Hub, id: &str) -> String {
    format!("{}/publish/status/{id}", hub.site_url())
}

/// The state in plain words.
fn state_words(s: &Submission) -> String {
    let base = match (s.status.as_str(), s.stage.as_deref()) {
        ("submitted", _) => "queued: the Hub will check it shortly",
        ("validating", Some("eligible")) => "the intake checks passed and the Hub is about to create the first version",
        ("validating", Some("ingesting")) => "the Hub is reading your latest release and checking it",
        ("validating", _) => "being checked",
        ("published", _) => "listed as a Community package",
        ("validation_failed", _) => "not listed",
        _ => "the Hub reported a state this brok does not know; the status page says more",
    };
    match s.paused.as_deref() {
        Some("owner_changed") => {
            format!("{base} (paused: the repository changed owner and a moderator must look at it)")
        }
        _ => base.to_owned(),
    }
}

/// What a stable failure code means, for a person. Codes this brok does not know are shown as they are.
fn reason_words(code: &str) -> Option<&'static str> {
    Some(match code {
        "repository_not_found" => "GitHub has no repository at that address",
        "repository_private" => "the repository is private; only public repositories can be listed",
        "not_opted_in" => "the repository has no `brokspace-shard` or `brokspace-skill` topic",
        "no_manifest" => "no shard.json (or SKILL.md) was found",
        "manifest_invalid" => "the manifest does not pass the checks",
        "unsupported_type" => "agents and integrations are not listed without a review",
        "no_release" => "the repository has no usable GitHub release yet",
        "name_taken" => "a package with this name already exists under your namespace",
        "name_changed" => "the package name differs from the one already submitted",
        "reserved_owner" => "this owner name is reserved",
        "source_blocked" => "this repository or owner is blocked on the Hub",
        "owner_limit" => "this owner reached the limit of community repositories",
        "github_unavailable" => "GitHub did not answer for a long time",
        "checks_failed" => "the release did not pass the automated checks",
        "owner_changed" => "the repository changed owner",
        "validation_error" => "the checks failed unexpectedly",
        _ => return None,
    })
}

/// Prints one record in words. `site` is the Hub's website, for the docs link.
fn print_record(s: &Submission, hub: &Hub, repository_line: &str) {
    println!("{repository_line}");
    println!("  state:    {}", ui::printable(&state_words(s)));
    println!("  status:   {}", ui::printable(&public_status_url(hub, &s.id)));
    if let Some(reason) = &s.reason {
        let words = reason_words(reason).map(|w| format!(": {w}")).unwrap_or_default();
        println!("  reason:   {}{}", ui::printable(reason), ui::printable(&words));
    }
    if let Some(package) = s.package.as_ref().filter(|p| !p.name.is_empty()) {
        println!("  package:  {}/{}", ui::printable(&package.namespace), ui::printable(&package.name));
    }
    if let Some(action) = &s.next_action {
        println!("  next:     {}", ui::printable(&action.message));
        for command in &action.commands {
            println!("            $ {}", ui::printable(command));
        }
        if let Some(docs) = action.docs.as_deref().filter(|d| d.starts_with('/')) {
            println!("            read: {}{}", hub.site_url(), ui::printable(docs));
        }
    } else if !s.finished() {
        println!("  next:     wait, then open the status page or run this command again");
    }
    if s.status == "published" {
        ui::hint(
            "Community means listed without an account. It is not verified, trusted or official, and the automated checks are not a promise that the package is safe: installing still shows the permissions and asks you.",
        );
    }
}

/// A Hub failure in words, for a submission.
fn explain(error: anyhow::Error, target: &Target, hub: &Hub, sending: bool) -> anyhow::Error {
    match error.downcast_ref::<HubError>() {
        Some(HubError::Api { status: 404, .. }) if sending => anyhow::anyhow!(
            "the Hub at {} does not take community submissions (the feature is switched off there, or it is an older Hub). \
             Nothing was submitted. To publish there, an account is needed: sign in with `brok hub login` and use `brok shard publish` ({PUBLISH_DOCS}).",
            target.url
        ),
        Some(HubError::Api { status: 404, .. }) => {
            anyhow::anyhow!("the Hub does not know this submission any more; submit the repository again")
        }
        Some(HubError::Api { status: 413, .. }) => {
            anyhow::anyhow!("the Hub refused the request as too large; check the address")
        }
        Some(HubError::Api { status: 429, retry_after, .. }) => anyhow::anyhow!(
            "the Hub is rate limiting submissions from this address: wait {} and run the command again",
            retry_after.map_or_else(|| "a minute".to_owned(), |s| format!("{s} seconds"))
        ),
        Some(HubError::Api { status: 503, retry_after, .. }) => anyhow::anyhow!(
            "the Hub has too many submissions waiting: try again in {}",
            retry_after.map_or_else(|| "a few minutes".to_owned(), |s| format!("{s} seconds"))
        ),
        Some(HubError::Api { status: 502, .. }) => {
            anyhow::anyhow!("the Hub could not reach GitHub just now: try again in a minute ({error})")
        }
        Some(HubError::Api { status: 400, message, .. }) => anyhow::anyhow!(
            "the Hub does not accept this address: {message}. Use the canonical form https://github.com/<owner>/<repository>."
        ),
        _ => shard_hub::explain(error, target, hub),
    }
}

/// Polls until the Hub is done, the time is up or a failure that is not worth forgiving. Returns the last record and
/// whether the time ran out. Prints a line when the state changes unless `quiet`.
async fn follow(
    hub: &Hub,
    target: &Target,
    mut last: Submission,
    limit: Duration,
    quiet: bool,
) -> Result<(Submission, bool)> {
    let started = Instant::now();
    let mut delay = FIRST_DELAY;
    let mut failures = 0;
    let mut shown = state_words(&last);
    if !quiet {
        ui::step(&format!("waiting for the Hub (up to {} s): {shown}", limit.as_secs()));
    }
    while !last.finished() {
        if started.elapsed() + delay > limit {
            return Ok((last, true));
        }
        tokio::time::sleep(delay).await;
        match hub.community_submission(&last.id).await {
            Ok(next) => {
                failures = 0;
                last = next;
                let words = state_words(&last);
                if words != shown && !quiet {
                    ui::step(&words);
                }
                shown = words;
                delay = (delay + delay / 2).min(MAX_DELAY);
            }
            Err(e) => {
                let rate_limited = match e.downcast_ref::<HubError>() {
                    Some(HubError::Api { status: 429, retry_after, .. }) => Some(retry_after.unwrap_or(30)),
                    _ => None,
                };
                let transient = matches!(
                    e.downcast_ref::<HubError>(),
                    Some(HubError::Unreachable { .. } | HubError::Api { status: 500..=599, .. })
                );
                if let Some(seconds) = rate_limited {
                    delay = Duration::from_secs(seconds.min(MAX_RETRY_AFTER));
                } else if transient && failures < FORGIVEN_FAILURES {
                    failures += 1;
                    delay = (delay * 2).min(MAX_DELAY);
                } else {
                    return Err(explain(e, target, hub, false));
                }
            }
        }
    }
    Ok((last, false))
}

fn url_error(input: &str, problem: UrlProblem) -> anyhow::Error {
    super::UsageError(format!(
        "`{}` cannot be submitted: {} ({}). Use https://github.com/<owner>/<repository>.",
        ui::printable(input),
        problem.words(),
        problem.code()
    ))
    .into()
}

/// `brok shard submit`.
pub async fn submit(command: Command) -> Result<()> {
    let Command::Submit { repository, wait, timeout, json, dry_run, hub: flags } = command else { unreachable!() };
    let repo = parse_github_repository_url(&repository).map_err(|p| url_error(&repository, p))?;
    let target = shard_hub::target(&flags);
    // A client that holds no token, on purpose: nothing below looks for one.
    let hub = Hub::new(Some(&target.url))?;
    if target.source == UrlSource::Config && !json {
        ui::note(&format!("Hub {} (from hub.url in brok.yml)", ui::printable(&target.url)));
    }
    let endpoint = format!("{}/community/submissions", hub.base_url());

    if dry_run {
        let body = json!({ "repository": repo.url });
        if json {
            let out = json!({
                "schema": 1, "dry_run": true, "hub": hub.base_url(), "repository": repo.full_name,
                "request": { "method": "POST", "url": endpoint, "body": body, "credentials": "none" },
            });
            println!("{}", ui::printable_json(&serde_json::to_string_pretty(&out)?));
        } else {
            println!("Would submit {} to {}", ui::printable(&repo.full_name), ui::printable(&hub.base_url()));
            println!("  POST {}", ui::printable(&endpoint));
            println!("  body: {}", ui::printable(&body.to_string()));
            println!("  no account, no token, no credential of any kind is sent");
            println!("\n--dry-run: nothing was sent.");
        }
        return Ok(());
    }

    let first = hub.submit_community(&repo.url).await.map_err(|e| explain(e, &target, &hub, true))?;
    let line = match first.created {
        Some(false) => format!(
            "The Hub already knew {}: here is where it stands. It was sent to {}.",
            ui::printable(&repo.full_name),
            ui::printable(&hub.base_url())
        ),
        _ => format!(
            "Submitted {} to {}",
            style(ui::printable(&repo.full_name)).cyan().bold(),
            ui::printable(&hub.base_url())
        ),
    };
    if !json {
        print_record(&first, &hub, &line);
    }

    let (last, timed_out) = if wait && !first.finished() {
        let limit = Duration::from_secs(timeout);
        let id = first.id.clone();
        tokio::select! {
            result = follow(&hub, &target, first.clone(), limit, json) => result?,
            _ = tokio::signal::ctrl_c() => {
                let url = public_status_url(&hub, &id);
                if json {
                    let out = json!({ "schema": 1, "hub": hub.base_url(), "status_url": url, "interrupted": true, "submission": first });
                    println!("{}", ui::printable_json(&serde_json::to_string_pretty(&out)?));
                } else {
                    println!("\nStopped waiting. The Hub keeps working on it; check {}", ui::printable(&url));
                }
                bail!("interrupted while waiting; the submission was not cancelled");
            }
        }
    } else {
        (first.clone(), false)
    };

    if json {
        let out = json!({
            "schema": 1,
            "hub": hub.base_url(),
            "status_url": public_status_url(&hub, &last.id),
            "waited": wait,
            "timed_out": timed_out,
            "submission": serde_json::to_value(&last)?,
        });
        println!("{}", ui::printable_json(&serde_json::to_string_pretty(&out)?));
    } else if wait && last.id == first.id && (last.status != first.status || last.stage != first.stage) {
        println!();
        print_record(&last, &hub, &format!("Result for {}", ui::printable(&repo.full_name)));
    }
    if timed_out {
        bail!(
            "still not finished after {timeout} seconds: the Hub keeps working on it. Check {} or run this command again later",
            public_status_url(&hub, &last.id)
        );
    }
    if last.status == "validation_failed" {
        let code = last.reason.as_deref().unwrap_or("unknown");
        bail!("the Hub could not list this repository (reason: {}): see the next step above", ui::printable(code));
    }
    Ok(())
}

/// What the status report says about this Hub: whether `brok shard submit` works there.
pub fn availability_words(available: Option<bool>) -> (&'static str, Value) {
    match available {
        Some(true) => (
            "available: `brok shard submit <github-url>` lists a public repository, no account needed",
            json!("available"),
        ),
        Some(false) => (
            "not available on this Hub: list packages with `brok shard publish` (needs `brok hub login`)",
            json!("unavailable"),
        ),
        None => ("unknown: the Hub did not say", json!("unknown")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_state_has_words_and_a_pause_is_said() {
        let mut s = Submission { status: "validating".into(), stage: Some("ingesting".into()), ..Default::default() };
        assert!(state_words(&s).contains("latest release"));
        s.paused = Some("owner_changed".into());
        assert!(state_words(&s).contains("paused"));
        for status in ["submitted", "published", "validation_failed", "something_new"] {
            assert!(!state_words(&Submission { status: status.into(), ..Default::default() }).is_empty());
        }
    }

    #[test]
    fn the_known_reason_codes_have_words_and_an_unknown_one_has_none() {
        for code in ["not_opted_in", "no_release", "checks_failed", "repository_private"] {
            assert!(reason_words(code).is_some(), "{code}");
        }
        assert!(reason_words("brand_new_reason").is_none());
    }

    #[test]
    fn the_public_status_page_is_on_the_hubs_site_not_in_its_api() {
        let hub = Hub::new(Some("https://hub.example.com/api/v1")).unwrap();
        assert_eq!(
            public_status_url(&hub, "abcDEF012345_-abcDEF01"),
            "https://hub.example.com/publish/status/abcDEF012345_-abcDEF01"
        );
    }
}
