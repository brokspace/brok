//! Anonymous community submissions: `POST /community/submissions` and `GET /community/submissions/{id}`
//! ([ADR 0043](../../../../docs/adr/0043-community-submission-from-the-cli.md)).
//!
//! Nothing here ever holds, reads or sends a token. These calls go through the client that reads the catalog (the
//! one built without credentials), whatever token the [`Hub`] was given for other calls, and they add no
//! `Authorization` header. The Hub ignores credentials on these routes anyway; not sending them is the rule.
//!
//! The repository address is checked here with the same strictness as the Hub's own check, before any request, so a
//! typo is answered in words without a round trip. The Hub still decides: this is a courtesy, not the gate.

use anyhow::Result;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Hub, HubError};

/// The longest address the Hub reads.
const MAX_CHARS: usize = 200;

/// Why an address is not `https://github.com/<owner>/<repository>`. The codes are the Hub's `details.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlProblem {
    /// Nothing was given.
    Empty,
    /// More than 200 characters.
    TooLong,
    /// Not `https://`.
    Scheme,
    /// A user name or password in the address.
    Credentials,
    /// Not `github.com`.
    Host,
    /// A port.
    Port,
    /// A `#fragment`.
    Fragment,
    /// A `?query`.
    Query,
    /// Extra path parts, encodings or odd characters.
    Path,
    /// Not a GitHub user or organization name.
    Owner,
    /// Not a GitHub repository name.
    Repository,
}

impl UrlProblem {
    /// The Hub's stable code (`url_scheme`, ...).
    pub fn code(self) -> &'static str {
        match self {
            Self::Empty => "url_empty",
            Self::TooLong => "url_too_long",
            Self::Scheme => "url_scheme",
            Self::Credentials => "url_credentials",
            Self::Host => "url_host",
            Self::Port => "url_port",
            Self::Fragment => "url_fragment",
            Self::Query => "url_query",
            Self::Path => "url_path",
            Self::Owner => "url_owner",
            Self::Repository => "url_repository",
        }
    }

    /// What is wrong and what to write instead.
    pub fn words(self) -> &'static str {
        match self {
            Self::Empty => "give the address of a public GitHub repository",
            Self::TooLong => "the address is longer than 200 characters",
            Self::Scheme => "only https:// addresses are accepted",
            Self::Credentials => "the address must not contain a user name or a password",
            Self::Host => "only github.com repositories are accepted for now",
            Self::Port => "the address must not name a port",
            Self::Fragment => "the address must not contain a # fragment",
            Self::Query => "the address must not contain a ? query",
            Self::Path => {
                "use the repository address, https://github.com/<owner>/<repository>, without extra path parts"
            }
            Self::Owner => "the owner is not a valid GitHub user or organization name",
            Self::Repository => "the repository is not a valid GitHub repository name",
        }
    }
}

/// A repository address in its canonical form, as the Hub would read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    /// `owner/repository`.
    pub full_name: String,
    /// `https://github.com/owner/repository`: what is sent.
    pub url: String,
}

/// Accepts exactly `https://github.com/<owner>/<repository>` (a trailing `/` or `.git` is dropped) and refuses
/// everything else: other schemes and hosts, credentials, ports, fragments, queries, extra path parts,
/// percent-encoding, backslashes, spaces and control characters. Parsed by hand, like the Hub does, because a URL
/// parser would normalize away exactly what must be refused.
pub fn parse_github_repository_url(input: &str) -> std::result::Result<Repository, UrlProblem> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err(UrlProblem::Empty);
    }
    if raw.chars().count() > MAX_CHARS {
        return Err(UrlProblem::TooLong);
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\' || c == '%') {
        return Err(UrlProblem::Path);
    }
    let (scheme, rest) = raw.split_once("://").ok_or(UrlProblem::Scheme)?;
    let mut scheme_chars = scheme.chars();
    let scheme_ok = scheme_chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme_chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
    if !scheme_ok || !scheme.eq_ignore_ascii_case("https") {
        return Err(UrlProblem::Scheme);
    }
    let (rest, fragment) = match rest.split_once('#') {
        Some((before, _)) => (before, true),
        None => (rest, false),
    };
    let (rest, query) = match rest.split_once('?') {
        Some((before, _)) => (before, true),
        None => (rest, false),
    };
    let (authority, path) = match rest.find('/') {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    if authority.contains('@') {
        return Err(UrlProblem::Credentials);
    }
    if authority.contains(':') {
        return Err(UrlProblem::Port);
    }
    if !authority.eq_ignore_ascii_case("github.com") {
        return Err(UrlProblem::Host);
    }
    if fragment {
        return Err(UrlProblem::Fragment);
    }
    if query {
        return Err(UrlProblem::Query);
    }
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = path.strip_suffix('/').unwrap_or(path);
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() != 2 {
        return Err(UrlProblem::Path);
    }
    let owner = segments[0];
    let name = {
        let n = segments[1];
        match n.len().checked_sub(4).and_then(|at| n.get(at..)) {
            Some(tail) if tail.eq_ignore_ascii_case(".git") => &n[..n.len() - 4],
            _ => n,
        }
    };
    let owner_ok = (1..=39).contains(&owner.len())
        && owner.starts_with(|c: char| c.is_ascii_alphanumeric())
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !owner_ok {
        return Err(UrlProblem::Owner);
    }
    let name_ok = (1..=100).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        && !name.chars().all(|c| c == '.');
    if !name_ok {
        return Err(UrlProblem::Repository);
    }
    let full_name = format!("{owner}/{name}");
    Ok(Repository { url: format!("https://github.com/{full_name}"), full_name })
}

/// The repository of a submission, public GitHub data (untrusted text: escape it before showing it).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubmissionRepository {
    /// `owner/repository`.
    pub full_name: String,
    /// The GitHub address.
    pub url: String,
    /// The default branch.
    pub default_branch: Option<String>,
    /// Whether it is archived.
    pub archived: bool,
}

/// The package a published submission became.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct SubmissionPackage {
    /// The publisher namespace (`gh-<login>`).
    pub namespace: String,
    /// The package name.
    pub name: String,
    /// Where it is listed.
    pub listing: Option<String>,
}

/// What the person can do next. `code` is stable; `message` is the Hub's English wording.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct NextAction {
    /// `wait`, `none`, `add_topic`, `create_release`, ...
    pub code: String,
    /// For a person.
    pub message: String,
    /// Commands the Hub says are safe to paste.
    pub commands: Vec<String>,
    /// A path of the Hub's own documentation.
    pub docs: Option<String>,
}

/// A community submission as the Hub reports it. Unknown fields are ignored; text fields are somebody else's.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Submission {
    /// The public id (22 characters).
    pub id: String,
    /// `submitted`, `validating`, `published` or `validation_failed`.
    pub status: String,
    /// `checking`, `eligible` or `ingesting` while validating.
    pub stage: Option<String>,
    /// A stable code when it failed.
    pub reason: Option<String>,
    /// `owner_changed` when intake is paused.
    pub paused: Option<String>,
    /// The repository.
    pub repository: SubmissionRepository,
    /// The opt-in topics found.
    pub topics: Vec<String>,
    /// `shard` or `skill`.
    pub detected_type: Option<String>,
    /// Set once published.
    pub package: Option<SubmissionPackage>,
    /// Untrusted details (problems, findings).
    pub detail: Value,
    /// When it was first submitted.
    pub submitted_at: Option<String>,
    /// When the record last changed.
    pub updated_at: Option<String>,
    /// What to do now.
    pub next_action: Option<NextAction>,
    /// The Hub's own address of the record (the API one).
    pub status_url: Option<String>,
    /// `true` when this request created the record (the `POST` answer only).
    pub created: Option<bool>,
}

impl Submission {
    /// Whether the Hub is done: it listed the package or gave a reason it cannot.
    pub fn finished(&self) -> bool {
        matches!(self.status.as_str(), "published" | "validation_failed")
    }

    /// Whether the id is what the Hub issues: 22 characters of `A-Za-z0-9_-`. It goes into a URL, so nothing else is
    /// ever put there.
    pub fn valid_id(id: &str) -> bool {
        id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    }
}

impl Hub {
    /// `POST /community/submissions`: asks the Hub to list a public GitHub repository. **Anonymous**: no token, no
    /// `Authorization` header, whatever this client holds. `repository` is sent as given; check it with
    /// [`parse_github_repository_url`] first.
    pub async fn submit_community(&self, repository: &str) -> Result<Submission> {
        let url = self.url(&["community", "submissions"]);
        let value = self.send(self.http.request(Method::POST, url).json(&json!({ "repository": repository }))).await?;
        self.submission_from(value)
    }

    /// `GET /community/submissions/{id}`: the same record, later. Anonymous.
    pub async fn community_submission(&self, id: &str) -> Result<Submission> {
        if !Submission::valid_id(id) {
            return Err(HubError::Unreachable {
                url: self.base_url(),
                reason: "the Hub sent an id of an unexpected shape".into(),
            }
            .into());
        }
        let value = self.send(self.http.get(self.url(&["community", "submissions", id]))).await?;
        self.submission_from(value)
    }

    /// Whether this Hub takes community submissions: `Some(true)`, `Some(false)` (the routes answer `404` while the
    /// Hub's switch is off, and on an older Hub), or `None` when it cannot be told. Asks about an id that cannot
    /// exist: a Hub with the routes on answers `400` for it, one without them `404`. Anonymous, changes nothing.
    pub async fn community_available(&self) -> Option<bool> {
        match self.send(self.http.get(self.url(&["community", "submissions", "probe"]))).await {
            Err(e) => match e.downcast_ref::<HubError>() {
                Some(HubError::Api { status: 400, .. }) => Some(true),
                Some(HubError::Api { status: 404, .. }) => Some(false),
                _ => None,
            },
            Ok(_) => None,
        }
    }

    fn submission_from(&self, value: Value) -> Result<Submission> {
        let submission: Submission = serde_json::from_value(value).map_err(|e| HubError::Unreachable {
            url: self.base_url(),
            reason: format!("the answer has an unexpected shape ({e})"),
        })?;
        if !Submission::valid_id(&submission.id) {
            return Err(HubError::Unreachable {
                url: self.base_url(),
                reason: "the answer has no usable submission id".into(),
            }
            .into());
        }
        Ok(submission)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: &str) -> String {
        parse_github_repository_url(text).unwrap().url
    }

    fn bad(text: &str) -> &'static str {
        parse_github_repository_url(text).unwrap_err().code()
    }

    #[test]
    fn only_the_canonical_address_is_accepted() {
        assert_eq!(ok("https://github.com/octocat/hello-world"), "https://github.com/octocat/hello-world");
        assert_eq!(ok("  https://github.com/octocat/hello-world/ "), "https://github.com/octocat/hello-world");
        assert_eq!(ok("https://github.com/octocat/hello-world.git"), "https://github.com/octocat/hello-world");
        assert_eq!(ok("HTTPS://GitHub.com/octocat/a.b_c"), "https://github.com/octocat/a.b_c");
    }

    #[test]
    fn everything_else_is_refused_with_the_hubs_code() {
        assert_eq!(bad(""), "url_empty");
        assert_eq!(bad("   "), "url_empty");
        assert_eq!(bad(&format!("https://github.com/o/{}", "a".repeat(200))), "url_too_long");
        assert_eq!(bad("http://github.com/o/r"), "url_scheme");
        assert_eq!(bad("github.com/o/r"), "url_scheme");
        assert_eq!(bad("git@github.com:o/r.git"), "url_scheme");
        assert_eq!(bad("https://user:pw@github.com/o/r"), "url_credentials");
        assert_eq!(bad("https://github.com:443/o/r"), "url_port");
        assert_eq!(bad("https://gitlab.com/o/r"), "url_host");
        assert_eq!(bad("https://github.com.evil.example/o/r"), "url_host");
        assert_eq!(bad("https://www.github.com/o/r"), "url_host");
        assert_eq!(bad("https://github.com/o/r#readme"), "url_fragment");
        assert_eq!(bad("https://github.com/o/r?tab=x"), "url_query");
        assert_eq!(bad("https://github.com/o"), "url_path");
        assert_eq!(bad("https://github.com/o/r/tree/main"), "url_path");
        assert_eq!(bad("https://github.com/o/%72"), "url_path");
        assert_eq!(bad("https://github.com/o/r r"), "url_path");
        assert_eq!(bad("https://github.com/o\\r"), "url_path");
        assert_eq!(bad("https://github.com/-o/r"), "url_owner");
        assert_eq!(bad("https://github.com/o_o/r"), "url_owner");
        assert_eq!(bad(&format!("https://github.com/{}/r", "a".repeat(40))), "url_owner");
        assert_eq!(bad("https://github.com/o/.."), "url_repository");
        assert_eq!(bad("https://github.com/o/.git"), "url_repository");
        assert_eq!(bad(&format!("https://github.com/o/{}", "a".repeat(101))), "url_repository");
    }

    /// A Hub on this machine that answers every request with `status`/`body` and keeps the raw requests.
    fn listener(status: u16, body: &'static str) -> (String, std::sync::mpsc::Receiver<String>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api/v1", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buffer = [0u8; 8192];
                let n = stream.read(&mut buffer).unwrap_or(0);
                let _ = tx.send(String::from_utf8_lossy(&buffer[..n]).into_owned());
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            }
        });
        (url, rx)
    }

    const RECORD: &str = r#"{"id":"abcDEF012345_-abcDEF01","status":"submitted","repository":{"fullName":"o/r","url":"https://github.com/o/r"},"nextAction":{"code":"wait","message":"Wait.","commands":[],"docs":null},"created":true}"#;

    #[tokio::test]
    async fn a_submission_carries_no_credential_even_from_a_client_that_holds_a_token() {
        let (url, requests) = listener(201, RECORD);
        let secret = "bhub_thisisasecrettokenthatmustnotbesent";
        let hub = Hub::with_token(&url, Some(secret.to_owned())).unwrap();
        let record = hub.submit_community("https://github.com/o/r").await.unwrap();
        assert_eq!((record.status.as_str(), record.created), ("submitted", Some(true)));
        let request = requests.recv().unwrap().to_ascii_lowercase();
        assert!(request.starts_with("post /api/v1/community/submissions "), "{request}");
        assert!(request.contains(r#"{"repository":"https://github.com/o/r"}"#), "{request}");
        assert!(!request.contains("authorization") && !request.contains(secret), "{request}");
        let again = hub.community_submission("abcDEF012345_-abcDEF01").await.unwrap();
        assert_eq!(again.id, "abcDEF012345_-abcDEF01");
        let request = requests.recv().unwrap().to_ascii_lowercase();
        assert!(!request.contains("authorization") && !request.contains(secret), "{request}");
    }

    #[tokio::test]
    async fn the_routes_answering_404_mean_the_hub_takes_no_submissions() {
        let (url, _) = listener(404, r#"{"error":{"code":"not_found","message":"no"}}"#);
        let hub = Hub::new(Some(&url)).unwrap();
        assert_eq!(hub.community_available().await, Some(false));
        let (url, _) = listener(400, r#"{"error":{"code":"bad_request","message":"id"}}"#);
        assert_eq!(Hub::new(Some(&url)).unwrap().community_available().await, Some(true));
        let (url, _) = listener(500, "{}");
        assert_eq!(Hub::new(Some(&url)).unwrap().community_available().await, None);
    }

    #[test]
    fn an_id_is_22_url_safe_characters() {
        assert!(Submission::valid_id("abcDEF012345_-abcDEF01"));
        assert!(!Submission::valid_id("short"));
        assert!(!Submission::valid_id("abcDEF012345_-abcDEF0/"));
        assert!(!Submission::valid_id("abcDEF012345_-abcDEF0é"));
    }
}
