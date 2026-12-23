//! The client of the Shard Hub: the public HTTP contract that `brok shard search | info | install | update | publish`
//! call. The Hub is an index and a trust-evidence service, not an artifact host ([ADR 0009](../../../docs/adr/0009-federated-distribution-and-distribution-provider.md)):
//! a version lists where its artifact is (a GitHub release asset or an npm tarball) and the SHA-256 it must have, and
//! this client downloads it from there and checks the digest itself. Nothing the Hub says is taken as proof.
//!
//! What the client relies on, all of it the documented contract (`GET <base>/openapi.json`):
//!
//! | call | path | auth |
//! |---|---|---|
//! | search | `GET /packages?q=&type=&limit=&cursor=` | none |
//! | package | `GET /packages/{namespace}/{name}` | none |
//! | install info | `GET /packages/{namespace}/{name}/versions/{version|latest}/install[?observedDigest=]` | none |
//! | create package | `POST /publishers/{namespace}/packages` | bearer token (scope `publish`) |
//! | publish version | `POST /packages/{namespace}/{name}/versions` | bearer token (scope `publish`) |
//! | check a new package (dry run) | `POST /publishers/{namespace}/packages/validate` | bearer token (scope `publish`) |
//! | create a package and its first version | `POST /publishers/{namespace}/packages/publish` | bearer token (scope `publish`) |
//! | whoami | `GET /me` | bearer token (scope `read`) |
//! | contract | `GET /openapi.json` | none |
//!
//! Every response is parsed leniently (unknown fields are ignored, as the Hub adds fields) and read with a size limit.
//! The token is sent only to the Hub's own origin, never to the host an artifact is downloaded from, and a request
//! that carries it follows no redirect: a Hub that answers with one is refused, not obeyed.

use std::path::Path;
use std::time::Duration;

use crate::consent::{RefusalCode, refusal};
use anyhow::{Context, Result, anyhow, bail, ensure};
use futures::StreamExt;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

mod community;
pub use community::{
    NextAction, Repository, Submission, SubmissionPackage, SubmissionRepository, UrlProblem,
    parse_github_repository_url,
};

/// The Hub's public API, served by the Shard Hub at https://hub.brokspace.org. Point `BROK_HUB_URL` (or `--hub`) at
/// another one, for example a local one.
pub const DEFAULT_URL: &str = "https://hub.brokspace.org/api/v1";
/// Environment variable that replaces [`DEFAULT_URL`].
pub const ENV_URL: &str = "BROK_HUB_URL";
/// Environment variable with an access token, for scripts and CI. It wins over a token stored by `brok hub login`.
pub const ENV_TOKEN: &str = "BROK_HUB_TOKEN";

const MAX_JSON: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// `namespace/name`, with an optional `@version` (`latest` when left out).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coordinate {
    /// The publisher.
    pub namespace: String,
    /// The package.
    pub name: String,
    /// `Some` when a version was asked for.
    pub version: Option<semver::Version>,
}

fn valid_part(part: &str) -> bool {
    let mut chars = part.chars();
    (2..=39).contains(&part.len())
        && chars.next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && !part.ends_with('-')
        && !part.contains("--")
        && part.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

impl Coordinate {
    /// Whether `text` has the shape of a coordinate (`ns/name` or `ns/name@1.2.3`), so that it is not read as a
    /// path or a URL.
    pub fn looks_like(text: &str) -> bool {
        Self::parse(text.trim_start_matches('@')).is_ok()
    }

    /// Parses `namespace/name[@version]`; a leading `@` (the Hub's `@namespace/name`) is allowed.
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.strip_prefix('@').unwrap_or(text);
        let (slug, version) = match text.split_once('@') {
            Some((slug, version)) => (slug, Some(version)),
            None => (text, None),
        };
        let (namespace, name) = slug.split_once('/').with_context(|| format!("`{text}` is not `namespace/name`"))?;
        ensure!(
            valid_part(namespace) && valid_part(name),
            "`{slug}` is not a Hub package: namespace and name are lowercase letters, digits and single dashes"
        );
        let version =
            match version {
                None | Some("latest") => None,
                Some(version) => Some(semver::Version::parse(version).with_context(|| {
                    format!("`{version}` is not a version (use 1.2.3 or leave it out for the latest)")
                })?),
            };
        Ok(Self { namespace: namespace.to_owned(), name: name.to_owned(), version })
    }
}

impl std::fmt::Display for Coordinate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.namespace, self.name)?;
        match &self.version {
            Some(version) => write!(f, "@{version}"),
            None => Ok(()),
        }
    }
}

/// A Hub error response (`{ "error": { "code", "message", "requestId" } }`), or a failure to get one.
#[derive(Debug, thiserror::Error)]
pub enum HubError {
    /// The Hub answered with an error. Codes are stable, messages are not.
    #[error("the Hub refused the request: {code}: {message}{}", request.as_ref().map(|r| format!(" (request {r})")).unwrap_or_default())]
    Api {
        /// HTTP status.
        status: u16,
        /// Stable machine code, for example `not_found`.
        code: String,
        /// For a person.
        message: String,
        /// `X-Request-Id`, to quote in a bug report.
        request: Option<String>,
        /// `Retry-After` in seconds, when the Hub sent one (a `429` or `503` always does).
        retry_after: Option<u64>,
    },
    /// A request that carries a token was answered with a redirect. The token is not sent anywhere else.
    #[error(
        "the Hub at {url} answered with a redirect ({status}), which brok does not follow when it carries a token; check the Hub URL"
    )]
    Redirected {
        /// The base URL.
        url: String,
        /// HTTP status.
        status: u16,
    },
    /// No usable answer.
    #[error("cannot use the Hub at {url}: {reason}")]
    Unreachable {
        /// The base URL.
        url: String,
        /// What went wrong.
        reason: String,
    },
}

/// The answer of `GET /me`: the account a token belongs to.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Me {
    /// The GitHub login.
    pub github_login: Option<String>,
    /// The name shown on the Hub.
    pub display_name: String,
    /// The publishers the account belongs to.
    pub publishers: Vec<MyPublisher>,
    /// Present when the caller used an access token: which one.
    pub token: Option<TokenInfo>,
}

/// A publisher the account belongs to.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct MyPublisher {
    /// The namespace.
    pub namespace: String,
    /// `owner` or `member`.
    pub role: String,
}

/// The access token a request used, as the Hub describes it (never the secret).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TokenInfo {
    /// The name its owner gave it.
    pub name: String,
    /// `bhub_` and the first characters.
    pub prefix: String,
    /// `read`, `publish`.
    pub scopes: Vec<String>,
    /// When it stops working (RFC 3339).
    pub expires_at: String,
}

/// Trust signals of a package or version.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Trust {
    /// No verification evidence exists.
    pub unverified: bool,
    /// Quarantined by the Hub.
    pub quarantined: bool,
    /// Blocked by the Hub.
    pub blocked: bool,
    /// Every dimension, present or not.
    pub signals: Vec<Signal>,
}

/// One trust dimension.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Signal {
    /// Its name.
    pub key: String,
    /// Whether the Hub has evidence for it.
    pub present: bool,
}

/// A package in search results.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PackageSummary {
    /// Publisher.
    pub namespace: String,
    /// Package.
    pub name: String,
    /// Title.
    pub display_name: String,
    /// One paragraph.
    pub description: String,
    /// `shard`, `agent`, `skill`, `context`, `integration`; kept as sent, so a type a newer Hub adds is no error.
    pub content_types: Vec<String>,
    /// SPDX id.
    pub license: Option<String>,
    /// Newest version.
    pub latest_version: Option<String>,
    /// Trust signals.
    pub trust: Trust,
}

/// A page of search results.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PackagePage {
    /// The packages.
    pub items: Vec<PackageSummary>,
    /// Pass back for the next page.
    pub next_cursor: Option<String>,
}

/// A version in a package's list.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VersionSummary {
    /// SemVer.
    pub version: String,
    /// When.
    pub published_at: Option<String>,
    /// Version digest.
    pub digest: Option<String>,
    /// Runtime versions it supports.
    pub runtime_compat: Option<String>,
    /// `latest`, `stable`, `beta`.
    pub tags: Vec<String>,
    /// Trust signals.
    pub trust: Trust,
    /// `active`, `quarantined` or `blocked`.
    pub moderation: Option<String>,
}

/// One package.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PackageDetail {
    /// The summary fields.
    #[serde(flatten)]
    pub summary: PackageSummary,
    /// Project page.
    pub homepage: Option<String>,
    /// Source repository.
    pub repository_url: Option<String>,
    /// Published versions, newest first.
    pub versions: Vec<VersionSummary>,
    /// README, declared permissions, sources and checker evidence of the latest version, as the Hub sent them.
    pub latest: Option<Value>,
}

/// Where one artifact of a version can be downloaded, and what it must hash to.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Source {
    /// `github_releases` or `npm`.
    pub provider: String,
    /// `owner/repository`, or the npm package.
    pub external_id: String,
    /// The immutable URL of the artifact.
    #[serde(rename = "ref")]
    pub reference: String,
    /// `sha256:<hex>` of the artifact.
    pub digest: String,
    /// `os-arch` for a platform specific artifact.
    pub platform: Option<String>,
}

/// The checker evidence the Hub recorded.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Evidence {
    /// `not_run`, `passed`, `failed` or `error`.
    pub verdict: Option<String>,
    /// The digest the checker analysed.
    pub analyzed_digest: Option<String>,
    /// Checker version.
    pub checker_version: Option<String>,
    /// Ruleset version.
    pub ruleset_version: Option<String>,
    /// Whether a signature was verified.
    pub signature_verified: bool,
    /// Whether provenance was verified.
    pub provenance_verified: bool,
    /// Whether the Hub recorded `Hub Policy Passed`.
    pub policy_passed: bool,
}

/// A reason in a policy verdict.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Reason {
    /// Stable code.
    pub code: String,
    /// `deny` or `warn`.
    pub severity: String,
    /// For a person.
    pub message: String,
}

/// The identity of the ruleset that gave a verdict.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct RulesetId {
    /// Its id.
    pub id: String,
    /// Its version.
    pub version: String,
}

/// The install verdict of the Hub's public ruleset.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Policy {
    /// The ruleset that decided.
    pub ruleset: RulesetId,
    /// `allow`, `warn` or `deny`.
    pub decision: String,
    /// `official` or `community`.
    pub tier: String,
    /// Why.
    pub reasons: Vec<Reason>,
}

/// What the Hub records about the publisher of a package (ADR 0038). Both are the Hub's word, shown to the user and
/// never a reason to skip a check brok makes itself. A Hub that does not send this says neither: unknown is not true.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct PublisherInfo {
    /// The Hub verified who the publisher is (a repository, a domain).
    pub verified: bool,
    /// The publisher is on the Hub's list of trusted publishers, set by Hub staff.
    pub trusted: bool,
}

impl InstallInfo {
    /// What the Hub lists about the publisher, in words: `verified, not trusted, not official`. A field the Hub left
    /// out is `false`: unknown is never read as true. It is the Hub's word about who published the package, not a
    /// claim that the package is safe.
    pub fn publisher_words(&self) -> String {
        let word = |on: bool, yes: &'static str, no: &'static str| if on { yes } else { no };
        format!(
            "{}, {}, {}",
            word(self.publisher.verified, "verified", "not verified"),
            word(self.publisher.trusted, "trusted", "not trusted"),
            word(self.official, "official", "not official")
        )
    }
}

/// Everything the Hub says about installing one version.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct InstallInfo {
    /// Publisher.
    pub namespace: String,
    /// Package.
    pub name: String,
    /// The resolved version.
    pub version: String,
    /// Version digest.
    pub digest: String,
    /// The commit the version was built from, when the Hub resolved one.
    pub commit_sha: Option<String>,
    /// Whether it is an official package.
    pub official: bool,
    /// What the Hub records about the publisher.
    pub publisher: PublisherInfo,
    /// `active`, `suspended`, `quarantined` or `delisted`.
    pub package_moderation: String,
    /// `active`, `quarantined` or `blocked`.
    pub version_moderation: String,
    /// Where the artifacts are.
    pub sources: Vec<Source>,
    /// Recorded checker evidence.
    pub evidence: Evidence,
    /// The verdict.
    pub policy: Policy,
}

/// What `search` filters on.
#[derive(Debug, Clone, Default)]
pub struct Search {
    /// Free text.
    pub query: Option<String>,
    /// Content types (`shard`, `skill`, ...).
    pub types: Vec<String>,
    /// Page size.
    pub limit: Option<u32>,
    /// From a previous page.
    pub cursor: Option<String>,
}

/// The name of the stored receipt that allows one vote on one version of one Hub: `hub-receipt.` and a digest of
/// the Hub, the package and the version, so that the name says nothing of what was installed.
pub fn receipt_name(url: &str, namespace: &str, name: &str, version: &str) -> String {
    let digest = Sha256::digest(format!("{}\n{namespace}/{name}@{version}", url.trim_end_matches('/')).as_bytes());
    format!("hub-receipt.{}", hex::encode(&digest[..16]))
}

/// How long an install report may take before brok gives up on it.
const REPORT_TIMEOUT: Duration = Duration::from_secs(5);

/// Reported installs and votes of a version (Hub ADR 0025): counts only.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct EngagementStats {
    /// Reported installs.
    #[serde(default)]
    pub installs: u64,
    /// Positive votes.
    #[serde(default)]
    pub upvotes: u64,
    /// Negative votes.
    #[serde(default)]
    pub downvotes: u64,
}

/// The answer to an install report.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallReport {
    /// False when this address already reported this version today.
    #[serde(default)]
    pub counted: bool,
    /// The right to vote once on this version (`bhr1....`): a bearer secret. `None` when the Hub issues none.
    #[serde(default)]
    pub receipt: Option<String>,
    /// When the receipt stops being accepted.
    #[serde(default)]
    pub receipt_expires_at: Option<String>,
    /// The version's counts.
    #[serde(default)]
    pub stats: EngagementStats,
}

/// The answer to a vote.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct VoteResult {
    /// The vote now recorded (`up`, `down`, `none`).
    pub vote: String,
    /// The version's counts.
    #[serde(default)]
    pub stats: EngagementStats,
}

/// A client of one Hub.
#[derive(Debug, Clone)]
pub struct Hub {
    base: Url,
    /// Reads without credentials; follows redirects that stay https (or this machine).
    http: Client,
    /// Requests that carry the token: follows nothing.
    authenticated: Client,
    token: Option<String>,
}

/// Whether `url` is allowed: https, or http to this machine (a local Hub, or a test).
fn allowed_scheme(url: &Url) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => {
            let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
            host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
        }
        _ => false,
    }
}

/// The client for requests that carry a token: no redirect is followed, because the token must never leave the
/// origin it was given for, and a Hub URL is not a reason to trust where it points next.
fn client_without_redirects(timeout: Duration) -> Result<Client> {
    Ok(Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("brok/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

fn client(timeout: Duration) -> Result<Client> {
    // A redirect may go to https, or to this machine: never from https to a plain http server.
    let redirects = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            attempt.error("too many redirects")
        } else if allowed_scheme(attempt.url()) {
            attempt.follow()
        } else {
            attempt.error("redirected to a connection that is not https")
        }
    });
    Ok(Client::builder()
        .timeout(timeout)
        .redirect(redirects)
        .user_agent(concat!("brok/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

impl Hub {
    /// A client of the Hub at `base` (`None`: `BROK_HUB_URL`, else [`DEFAULT_URL`]) that holds no token: it can read
    /// the catalog and nothing else. Which token goes with which Hub is decided by the caller (`brok hub`), never
    /// here, so that no URL taken from a file can pick up a token from the environment.
    pub fn new(base: Option<&str>) -> Result<Self> {
        let env = std::env::var(ENV_URL).ok().filter(|v| !v.trim().is_empty());
        let base = base.map(str::to_owned).or(env).unwrap_or_else(|| DEFAULT_URL.to_owned());
        Self::with_token(&base, None)
    }

    /// A client with an explicit token.
    pub fn with_token(base: &str, token: Option<String>) -> Result<Self> {
        let mut base = Url::parse(base).with_context(|| format!("`{base}` is not a URL"))?;
        ensure!(allowed_scheme(&base), "the Hub URL must be https (http only for localhost): {base}");
        ensure!(
            base.username().is_empty() && base.password().is_none(),
            "the Hub URL must not hold a user or password"
        );
        ensure!(base.query().is_none() && base.fragment().is_none(), "the Hub URL must not hold a query or a fragment");
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        Ok(Self { base, http: client(TIMEOUT)?, authenticated: client_without_redirects(TIMEOUT)?, token })
    }

    /// Whether this client holds a token.
    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }

    /// The Hub's website: the scheme and host of the API (`https://hub.brokspace.org/api/v1` is
    /// `https://hub.brokspace.org`), where the account and its access tokens page live.
    pub fn site_url(&self) -> String {
        self.base.origin().ascii_serialization()
    }

    /// The base URL, as given.
    pub fn base_url(&self) -> String {
        self.base.as_str().trim_end_matches('/').to_owned()
    }

    fn url(&self, segments: &[&str]) -> Url {
        let mut url = self.base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend(segments);
        }
        url
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<Value> {
        let unreachable =
            |e: &dyn std::fmt::Display| HubError::Unreachable { url: self.base_url(), reason: e.to_string() };
        let response = request.send().await.map_err(|e| unreachable(&e))?;
        let status = response.status();
        if status.is_redirection() {
            // Only requests that carry a token are built without redirects, so this is the one case where the
            // Hub tried to send the token somewhere else.
            return Err(HubError::Redirected { url: self.base_url(), status: status.as_u16() }.into());
        }
        let request_id = response.headers().get("x-request-id").and_then(|v| v.to_str().ok()).map(str::to_owned);
        let retry_after =
            response.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok());
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            body.extend_from_slice(&chunk.map_err(|e| unreachable(&e))?);
            if body.len() > MAX_JSON {
                return Err(unreachable(&"the answer is larger than 4 MiB").into());
            }
        }
        let value: Result<Value, _> = serde_json::from_slice(&body);
        if status.is_success() {
            return value.map_err(|e| unreachable(&format!("the answer is not JSON ({e})")).into());
        }
        let error = value.ok().and_then(|v| v.get("error").cloned());
        let field = |name: &str| error.as_ref().and_then(|e| e.get(name)).and_then(Value::as_str).map(str::to_owned);
        Err(HubError::Api {
            status: status.as_u16(),
            code: field("code").unwrap_or_else(|| format!("http_{}", status.as_u16())),
            message: field("message").unwrap_or_else(|| status.to_string()),
            request: field("requestId").or(request_id),
            retry_after,
        }
        .into())
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, url: Url) -> Result<T> {
        let value = self.send(self.http.get(url)).await?;
        serde_json::from_value(value).map_err(|e| {
            HubError::Unreachable { url: self.base_url(), reason: format!("the answer has an unexpected shape ({e})") }
                .into()
        })
    }

    /// `GET /packages`.
    pub async fn search(&self, search: &Search) -> Result<PackagePage> {
        let mut url = self.url(&["packages"]);
        {
            let mut query = url.query_pairs_mut();
            if let Some(q) = search.query.as_deref().filter(|q| !q.trim().is_empty()) {
                query.append_pair("q", q);
            }
            if !search.types.is_empty() {
                query.append_pair("type", &search.types.join(","));
            }
            if let Some(limit) = search.limit {
                query.append_pair("limit", &limit.to_string());
            }
            if let Some(cursor) = &search.cursor {
                query.append_pair("cursor", cursor);
            }
        }
        self.get(url).await
    }

    /// `GET /integrations/registry`: the vetted reference registry of MCP integrations (brok ADR 0047), as the Hub
    /// sends it (`{"schemaVersion": 1, "integrations": [...]}`). The caller checks every entry.
    pub async fn integration_registry(&self) -> Result<Value> {
        self.send(self.http.get(self.url(&["integrations", "registry"]))).await
    }

    /// `GET /packages/{namespace}/{name}`.
    pub async fn package(&self, namespace: &str, name: &str) -> Result<PackageDetail> {
        self.get(self.url(&["packages", namespace, name])).await
    }

    /// `GET /packages/{namespace}/{name}/versions/{version}/install`. `observed` is the digest of an artifact the
    /// caller holds: the Hub then reports a digest that changed since publication as a refusal.
    pub async fn install_info(&self, coordinate: &Coordinate, observed: Option<&str>) -> Result<InstallInfo> {
        let version = coordinate.version.as_ref().map_or_else(|| "latest".to_owned(), ToString::to_string);
        let mut url = self.url(&["packages", &coordinate.namespace, &coordinate.name, "versions", &version, "install"]);
        if let Some(observed) = observed {
            url.query_pairs_mut().append_pair("observedDigest", observed);
        }
        self.get(url).await
    }

    /// `POST /packages/{namespace}/{name}/versions/{version}/installs` (Hub ADR 0025): tells the Hub that `client`
    /// (`cli` or `editor`) installed this exact version after verifying it. The request carries the client kind and
    /// nothing else: no token, no identifier. It follows no redirect and gives up after a few seconds, so a slow
    /// Hub never holds an install.
    pub async fn report_install(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
        client: &str,
    ) -> Result<InstallReport> {
        let url = self.url(&["packages", namespace, name, "versions", version, "installs"]);
        let http = client_without_redirects(REPORT_TIMEOUT)?;
        let value = self.send(http.post(url).json(&serde_json::json!({ "client": client }))).await?;
        Ok(serde_json::from_value(value).map_err(|e| HubError::Unreachable {
            url: self.base_url(),
            reason: format!("the answer has an unexpected shape ({e})"),
        })?)
    }

    /// `PUT /packages/{namespace}/{name}/versions/{version}/vote` with the receipt [`Hub::report_install`] returned.
    /// The receipt travels in the body only, on the client that follows no redirect.
    pub async fn vote(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
        receipt: &str,
        vote: &str,
    ) -> Result<VoteResult> {
        let url = self.url(&["packages", namespace, name, "versions", version, "vote"]);
        let body = serde_json::json!({ "receipt": receipt, "vote": vote });
        let value = self.send(self.authenticated.put(url).json(&body)).await?;
        Ok(serde_json::from_value(value).map_err(|e| HubError::Unreachable {
            url: self.base_url(),
            reason: format!("the answer has an unexpected shape ({e})"),
        })?)
    }

    /// A request that carries the token, on the client that follows no redirect.
    fn authorized(&self, method: reqwest::Method, url: Url) -> Result<reqwest::RequestBuilder> {
        let token = self.token.as_deref().with_context(|| {
            format!(
                "this needs an access token: run `brok hub login` (create one on the Hub's Access tokens page), or set {ENV_TOKEN}"
            )
        })?;
        Ok(self.authenticated.request(method, url).bearer_auth(token))
    }

    /// `POST /publishers/{namespace}/packages`.
    pub async fn create_package(&self, namespace: &str, body: &Value) -> Result<Value> {
        let url = self.url(&["publishers", namespace, "packages"]);
        self.send(self.authorized(reqwest::Method::POST, url)?.json(body)).await
    }

    /// `POST /publishers/{namespace}/packages/validate`: every check of a first publish, nothing written. The answer
    /// (`ok`, `checks`, `digest`, `platforms`, `warnings`) is `200` whether or not a check failed.
    pub async fn validate_new_package(&self, namespace: &str, body: &Value) -> Result<Value> {
        let url = self.url(&["publishers", namespace, "packages", "validate"]);
        self.send(self.authorized(reqwest::Method::POST, url)?.json(body)).await
    }

    /// `POST /publishers/{namespace}/packages/publish`: creates the package and publishes its first version, all or
    /// nothing. `body` carries the three `acknowledgements`.
    pub async fn publish_new_package(&self, namespace: &str, body: &Value) -> Result<Value> {
        let url = self.url(&["publishers", namespace, "packages", "publish"]);
        self.send(self.authorized(reqwest::Method::POST, url)?.json(body)).await
    }

    /// `POST /packages/{namespace}/{name}/versions`.
    pub async fn publish_version(&self, namespace: &str, name: &str, body: &Value) -> Result<Value> {
        let url = self.url(&["packages", namespace, name, "versions"]);
        self.send(self.authorized(reqwest::Method::POST, url)?.json(body)).await
    }

    /// `GET /me`: who the token belongs to. Needs scope `read`.
    pub async fn me(&self) -> Result<Me> {
        let url = self.url(&["me"]);
        let value = self.send(self.authorized(reqwest::Method::GET, url)?).await?;
        serde_json::from_value(value).map_err(|e| {
            HubError::Unreachable { url: self.base_url(), reason: format!("the answer has an unexpected shape ({e})") }
                .into()
        })
    }

    /// `GET /openapi.json`: the version of the API contract the Hub serves, if it says.
    pub async fn contract_version(&self) -> Result<Option<String>> {
        let value = self.send(self.http.get(self.url(&["openapi.json"]))).await?;
        Ok(value.pointer("/info/version").and_then(Value::as_str).map(str::to_owned))
    }

    /// `GET <site>/api/health`: the version of the running Hub, if it answers like one.
    pub async fn server_version(&self) -> Result<Option<String>> {
        let mut url = self.base.clone();
        url.set_path("/api/health");
        let value = self.send(self.http.get(url)).await?;
        Ok(value.get("version").and_then(Value::as_str).map(str::to_owned))
    }

    /// Downloads `url` to `target` and fails unless its SHA-256 is `expected` (`sha256:<hex>`). The artifact is
    /// fetched without the token, over https (or from this machine), through redirects that stay so. `target` is only
    /// written once the digest is right.
    pub async fn download(&self, url: &str, expected: &str, max_bytes: u64, target: &Path) -> Result<()> {
        let parsed = Url::parse(url).with_context(|| format!("the artifact URL `{url}` is not a URL"))?;
        ensure!(allowed_scheme(&parsed), "the artifact URL must be https: {parsed}");
        let expected_hex = parse_digest(expected)?;
        let http = client(DOWNLOAD_TIMEOUT)?;
        let response = http.get(parsed.clone()).send().await.with_context(|| format!("downloading {parsed}"))?;
        let response = response.error_for_status().with_context(|| format!("downloading {parsed}"))?;
        if let Some(length) = response.content_length() {
            ensure!(length <= max_bytes, "the artifact is {length} bytes, more than the limit of {max_bytes}");
        }
        let partial = target.with_extension("part");
        let mut file = tokio::fs::File::from_std(brok_core::fsutil::create_replacing(&partial)?);
        let mut hasher = Sha256::new();
        let mut size = 0u64;
        let mut stream = response.bytes_stream();
        let mut outcome: Result<()> = Ok(());
        while let Some(chunk) = stream.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(e) => {
                    outcome = Err(anyhow!(e).context(format!("downloading {parsed}")));
                    break;
                }
            };
            size += chunk.len() as u64;
            if size > max_bytes {
                outcome = Err(anyhow!("the artifact is larger than the limit of {max_bytes} bytes"));
                break;
            }
            hasher.update(&chunk);
            if let Err(e) = file.write_all(&chunk).await {
                outcome = Err(e.into());
                break;
            }
        }
        if outcome.is_ok() {
            outcome = file.sync_all().await.map_err(Into::into);
        }
        drop(file);
        let actual = hex::encode(hasher.finalize());
        if outcome.is_ok() && actual != expected_hex {
            outcome = Err(anyhow!(
                "the artifact does not match its digest: the Hub says sha256:{expected_hex}, the download is sha256:{actual}"
            ));
        }
        if let Err(e) = outcome {
            let _ = tokio::fs::remove_file(&partial).await;
            return Err(e);
        }
        tokio::fs::rename(&partial, target).await?;
        Ok(())
    }
}

/// The hex of a `sha256:<64 hex>` digest, lowercase.
pub fn parse_digest(digest: &str) -> Result<String> {
    let hex = digest.strip_prefix("sha256:").unwrap_or_default();
    ensure!(
        hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "`{digest}` is not a digest (sha256:<64 hex digits>)"
    );
    Ok(hex.to_owned())
}

/// The platform names of the Hub (`linux-x64`, `darwin-arm64`, `win32-x64`) and brok's (`linux-x86_64`, `macos-aarch64`
/// ...) that mean this machine.
pub fn platform_names() -> Vec<String> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let hub_os: &[&str] = match os {
        "macos" => &["darwin", "macos"],
        "windows" => &["win32", "windows"],
        other => &[other],
    };
    let hub_arch: &[&str] = match arch {
        "x86_64" => &["x64", "x86_64", "amd64"],
        "aarch64" => &["arm64", "aarch64"],
        other => &[other],
    };
    let mut names = vec![format!("{os}-{arch}")];
    for o in hub_os {
        for a in hub_arch {
            names.push(format!("{o}-{a}"));
        }
    }
    names.dedup();
    names
}

/// The artifact for this machine: the one made for this platform, else the one for every platform.
pub fn pick_source<'a>(sources: &'a [Source], platforms: &[String]) -> Result<&'a Source> {
    if let Some(source) = sources
        .iter()
        .find(|s| s.platform.as_deref().is_some_and(|p| platforms.iter().any(|name| name.eq_ignore_ascii_case(p))))
    {
        return Ok(source);
    }
    if let Some(source) = sources.iter().find(|s| s.platform.as_deref().is_none_or(str::is_empty)) {
        return Ok(source);
    }
    if sources.is_empty() {
        bail!("the Hub lists no artifact for this version");
    }
    let available: Vec<_> = sources.iter().filter_map(|s| s.platform.as_deref()).collect();
    bail!("no artifact for this platform ({}); the version has: {}", platforms.join(" / "), available.join(", "))
}

/// The provider of artifacts that are GitHub release assets. Every other provider (npm, crates.io, PyPI, Maven Central,
/// Go, and any the Hub adds later) is a third party registry.
pub const GITHUB_PROVIDER: &str = "github_releases";

/// How the publisher of an artifact from `provider` was accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublisherGate {
    /// The artifact is a GitHub release asset: this rule does not apply.
    NotRequired,
    /// The Hub lists the publisher as verified and trusted.
    VerifiedAndTrusted,
    /// The publisher is not, and the user's policy (`hub.allow_unverified_publishers`) names the namespace.
    AllowedByPolicy,
}

/// Packages from a registry other than GitHub Releases are accepted only from publishers the Hub lists as verified and
/// trusted. brok does not judge third party packages: the Hub's record says whose they are, and brok's own checks (the
/// digest, the lock, attestations, the sandbox, `brok trust`) still apply. `allowed` is the explicit policy that lowers
/// the rule for named namespaces.
pub fn gate_publisher(info: &InstallInfo, source: &Source, allowed: &[String]) -> Result<PublisherGate> {
    if source.provider == GITHUB_PROVIDER {
        return Ok(PublisherGate::NotRequired);
    }
    if info.publisher.verified && info.publisher.trusted {
        return Ok(PublisherGate::VerifiedAndTrusted);
    }
    if allowed.iter().any(|namespace| namespace == &info.namespace) {
        return Ok(PublisherGate::AllowedByPolicy);
    }
    let word = |on: bool| if on { "yes" } else { "no" };
    Err(crate::consent::refusal(
        crate::consent::RefusalCode::PublisherNotAllowed,
        format!(
            "{}/{}@{} is refused: its artifact comes from {} and brok accepts packages from a registry other than \
             GitHub Releases only from publishers the Hub lists as verified and trusted (publisher `{}`: verified {}, \
             trusted {}). Nothing was installed. If you trust this publisher anyway, add `{}` to \
             `hub.allow_unverified_publishers` in brok.yml",
            info.namespace,
            info.name,
            info.version,
            source.provider,
            info.namespace,
            word(info.publisher.verified),
            word(info.publisher.trusted),
            info.namespace
        ),
    ))
}

/// What brok does with the Hub's verdict before it asks anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// The ruleset allows it.
    Allowed,
    /// The ruleset warns and the user said they accept an unverified package: the reasons are shown with the
    /// permissions.
    AcceptedUnverified(Vec<Reason>),
}

/// Where the documentation of quarantined packages is, for the messages that refuse one.
pub const QUARANTINE_DOCS: &str = "https://github.com/brokspace/brok/blob/main/docs/shards.md#quarantined-packages";

/// Whether the Hub lists the package or the version as quarantined (moderators are reviewing it).
pub fn is_quarantined(info: &InstallInfo) -> bool {
    info.package_moderation == "quarantined" || info.version_moderation == "quarantined"
}

/// Whether quarantine is the **only** thing that refuses this version (ADR 0042): the package and the version are
/// `active` or `quarantined`, and the Hub's verdict is `deny` for no reason but `quarantined`. Anything else (a
/// blocked version, a suspended or delisted package, another `deny` reason, a word this brok does not know) is not
/// open to `--allow-quarantined`.
pub fn only_quarantined(info: &InstallInfo) -> bool {
    let open = |status: &str| matches!(status, "active" | "quarantined");
    if !(open(&info.package_moderation) && open(&info.version_moderation) && is_quarantined(info)) {
        return false;
    }
    match info.policy.decision.as_str() {
        "deny" => {
            let mut denies = info.policy.reasons.iter().filter(|r| r.severity == "deny").peekable();
            denies.peek().is_some() && denies.all(|r| r.code == "quarantined")
        }
        // The Hub never answers `allow` or `warn` for a quarantined version; if it did, the rest of the gate decides.
        "allow" | "warn" => true,
        _ => false,
    }
}

/// Applies the install verdict. A blocked package or version, any `deny` verdict and a quarantined package or version
/// are refused whatever flag is given, except that `allow_quarantined` opens the one refusal whose only reason is the
/// quarantine ([`only_quarantined`], ADR 0042): the caller must still ask the person to confirm it.
///
/// This is [`gate_with`] for a caller with no terminal question: the refusals name the flags of a script.
pub fn gate(info: &InstallInfo, allow_unverified: bool, allow_quarantined: bool) -> Result<Gate> {
    gate_with(info, allow_unverified, allow_quarantined, false)
}

/// The `warn` reasons that are left once the quarantine is set aside: what a person acknowledges together with it.
pub fn warnings_beside_quarantine(info: &InstallInfo) -> Vec<Reason> {
    info.policy.reasons.iter().filter(|r| r.code != "quarantined" && r.severity == "warn").cloned().collect()
}

/// The command line that installs a quarantined `info` from a script, with exactly the flags it needs (one line, to
/// copy): `--yes --allow-quarantined`, and `--allow-unverified` when `warn` reasons are left (ADR 0042).
pub fn quarantine_script_command(info: &InstallInfo) -> String {
    format!(
        "brok shard install {}/{}@{} --yes --allow-quarantined{}",
        info.namespace,
        info.name,
        info.version,
        if warnings_beside_quarantine(info).is_empty() { "" } else { " --allow-unverified" }
    )
}

/// [`gate`], told whether a person at a terminal will be asked the one typed question (`guided`: the answer covers
/// the quarantine and the `warn` reasons beside it, and the caller passes `allow_unverified` for them). It only
/// changes the words of a refusal: a terminal is told to run the command with `--allow-quarantined` and answer once,
/// a script is given the one line with every flag it needs.
pub fn gate_with(info: &InstallInfo, allow_unverified: bool, allow_quarantined: bool, guided: bool) -> Result<Gate> {
    let name = format!("{}/{}@{}", info.namespace, info.name, info.version);
    let describe = |reasons: &[Reason]| {
        reasons.iter().map(|r| format!("{} ({})", r.message, r.code)).collect::<Vec<_>>().join("; ")
    };
    // What can never be opened comes first, so the message does not suggest a flag that would not help.
    if !matches!(info.package_moderation.as_str(), "active" | "quarantined") {
        return Err(refusal(
            RefusalCode::Moderated,
            format!("{name} is refused: the package is {} on the Hub", moderation_word(&info.package_moderation)),
        ));
    }
    if !matches!(info.version_moderation.as_str(), "active" | "quarantined") {
        return Err(refusal(
            RefusalCode::Moderated,
            format!("{name} is refused: this version is {} on the Hub", moderation_word(&info.version_moderation)),
        ));
    }
    let quarantined = is_quarantined(info);
    if quarantined {
        let what = if info.package_moderation == "quarantined" { "the package is" } else { "this version is" };
        let warnings = warnings_beside_quarantine(info);
        if !allow_quarantined {
            let also = if warnings.is_empty() {
                String::new()
            } else {
                format!(" It is also not verified, the Hub's policy warns: {}.", describe(&warnings))
            };
            let next = if guided {
                format!(
                    "Next step: read the reasons on the package page, then run this in a terminal. brok shows the \
                     quarantine{} together and asks you once to type the package name:\n  brok shard install {name} --allow-quarantined",
                    if warnings.is_empty() { "" } else { " and the warnings" }
                )
            } else {
                format!(
                    "Next step: read the reasons on the package page. To approve it from a script, pass exactly \
                     these flags:\n  {}",
                    quarantine_script_command(info)
                )
            };
            return Err(refusal(
                RefusalCode::Moderated,
                format!(
                    "{name} is refused: {what} quarantined on the Hub. Its moderators are reviewing it and have not \
                     found it safe.{also} Nothing was installed. Documentation: {QUARANTINE_DOCS}\n{next}"
                ),
            ));
        }
        if !only_quarantined(info) {
            return Err(refusal(
                RefusalCode::Deny,
                format!(
                    "{name} is quarantined on the Hub and also refused for another reason ({}): --allow-quarantined \
                     opens only the quarantine. Nothing was installed. Next step: none from your side, the \
                     moderators or the publisher have to resolve that reason first. Documentation: {QUARANTINE_DOCS}",
                    describe(&info.policy.reasons)
                ),
            ));
        }
    }
    // With the quarantine acknowledged, its own reason is not judged again: the others are.
    let remaining: Vec<Reason> = if quarantined {
        info.policy.reasons.iter().filter(|r| r.code != "quarantined").cloned().collect()
    } else {
        info.policy.reasons.clone()
    };
    match info.policy.decision.as_str() {
        "allow" => Ok(Gate::Allowed),
        "warn" | "deny" if quarantined && !remaining.iter().any(|r| r.severity == "warn") => Ok(Gate::Allowed),
        "warn" | "deny" if quarantined => {
            ensure!(
                allow_unverified,
                "{name} is quarantined and not verified: --allow-quarantined accepts the quarantine only, and the \
                 Hub's policy {} also says `warn`: {}. Nothing was installed. Next step: accept the warnings \
                 too by adding --allow-unverified, or run it in a terminal without --yes to be asked once about both:\n  {}",
                info.policy.ruleset.version,
                describe(&remaining),
                quarantine_script_command(info)
            );
            Ok(Gate::AcceptedUnverified(remaining))
        }
        "warn" => {
            ensure!(
                allow_unverified,
                "{name} is not verified: the Hub's policy {} says `warn`: {}. Nothing was installed. If you trust the \
                 publisher anyway, install it with --allow-unverified",
                info.policy.ruleset.version,
                describe(&info.policy.reasons)
            );
            Ok(Gate::AcceptedUnverified(info.policy.reasons.clone()))
        }
        "deny" => Err(refusal(
            RefusalCode::Deny,
            format!("{name} is refused by the Hub's install policy: {}", describe(&info.policy.reasons)),
        )),
        other => {
            bail!("{name}: the Hub answered with a policy decision this brok does not know (`{other}`): update brok")
        }
    }
}

fn moderation_word(status: &str) -> &str {
    if status.is_empty() { "in an unknown state" } else { status }
}

/// The lines of two capability reports (`ShardManifest::capability_report`) in which `new` asks for more than `old`:
/// an item that was not listed, or a switch turned on. Narrowing is not reported.
pub fn permissions_widened(old: &[String], new: &[String]) -> Vec<String> {
    fn split(line: &str) -> Option<(&str, Vec<&str>)> {
        let (key, value) = line.split_once(':')?;
        if line.starts_with("warning") {
            return None;
        }
        let items = value.split(',').map(str::trim).filter(|i| !matches!(*i, "" | "none" | "no")).collect();
        Some((key.trim(), items))
    }
    let mut widened = Vec::new();
    for line in new {
        let Some((key, items)) = split(line) else {
            if line.starts_with("warning") && !old.contains(line) {
                widened.push(line.clone());
            }
            continue;
        };
        let before = old.iter().filter_map(|l| split(l)).find(|(k, _)| *k == key).map(|(_, items)| items);
        let before = before.unwrap_or_default();
        let added: Vec<&str> =
            items.iter().copied().filter(|i| !before.contains(i) && !i.starts_with("no (")).collect();
        if !added.is_empty() {
            widened.push(format!("{key}: + {}", added.join(", ")));
        }
    }
    widened
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(provider: &str) -> Source {
        Source { provider: provider.into(), ..Default::default() }
    }

    fn published_by(namespace: &str, verified: bool, trusted: bool) -> InstallInfo {
        InstallInfo {
            namespace: namespace.into(),
            name: "x".into(),
            version: "1.0.0".into(),
            publisher: PublisherInfo { verified, trusted },
            ..Default::default()
        }
    }

    #[test]
    fn a_registry_other_than_github_needs_a_publisher_that_is_verified_and_trusted() {
        // GitHub release assets are not subject to the rule, whoever publishes them.
        let none = published_by("acme", false, false);
        assert_eq!(gate_publisher(&none, &source(GITHUB_PROVIDER), &[]).unwrap(), PublisherGate::NotRequired);
        for provider in ["npm", "crates_io", "pypi", "maven", "go", "a_provider_added_later"] {
            for (verified, trusted) in [(false, false), (true, false), (false, true)] {
                let err = gate_publisher(&published_by("acme", verified, trusted), &source(provider), &[]).unwrap_err();
                let message = err.to_string();
                assert!(
                    message.contains("verified and trusted") && message.contains("hub.allow_unverified_publishers"),
                    "{provider}: {message}"
                );
            }
            assert_eq!(
                gate_publisher(&published_by("acme", true, true), &source(provider), &[]).unwrap(),
                PublisherGate::VerifiedAndTrusted
            );
        }
    }

    #[test]
    fn only_a_namespace_named_in_the_policy_is_let_through_and_no_wildcard_works() {
        let info = published_by("acme", false, false);
        let allowed = vec!["other".to_owned(), "acme".to_owned()];
        assert_eq!(gate_publisher(&info, &source("npm"), &allowed).unwrap(), PublisherGate::AllowedByPolicy);
        for not_a_policy in [vec![], vec!["other".to_owned()], vec!["*".to_owned()], vec!["Acme".to_owned()]] {
            assert!(gate_publisher(&info, &source("npm"), &not_a_policy).is_err(), "{not_a_policy:?}");
        }
    }

    #[test]
    fn a_hub_that_says_nothing_about_the_publisher_is_not_trusted() {
        let info: InstallInfo = serde_json::from_value(serde_json::json!({
            "namespace": "acme", "name": "x", "version": "1.0.0", "sources": [{ "provider": "npm" }]
        }))
        .unwrap();
        assert_eq!(info.publisher, PublisherInfo::default());
        assert!(gate_publisher(&info, &info.sources[0], &[]).is_err());
    }

    #[test]
    fn coordinates() {
        let c = Coordinate::parse("acme/license-check@1.2.3").unwrap();
        assert_eq!((c.namespace.as_str(), c.name.as_str()), ("acme", "license-check"));
        assert_eq!(c.version, Some(semver::Version::new(1, 2, 3)));
        assert_eq!(Coordinate::parse("@acme/license-check").unwrap().version, None);
        assert_eq!(Coordinate::parse("acme/license-check@latest").unwrap().version, None);
        assert_eq!(Coordinate::parse("acme/x-y@1.0.0").unwrap().to_string(), "acme/x-y@1.0.0");
        for bad in ["acme", "acme/", "/x", "Acme/x", "a/b/c", "acme/x@", "acme/x@one", "acme/..", "acme/a--b", "../x/y"]
        {
            assert!(Coordinate::parse(bad).is_err(), "{bad}");
        }
        assert!(Coordinate::looks_like("acme/tool"));
        assert!(!Coordinate::looks_like("https://github.com/acme/tool"));
        assert!(!Coordinate::looks_like("./tool"));
        assert!(!Coordinate::looks_like("git@github.com:acme/tool.git"));
    }

    #[test]
    fn the_url_must_be_safe() {
        assert!(Hub::with_token("https://hub.example/api/v1", None).is_ok());
        assert!(Hub::with_token("http://127.0.0.1:8080/api/v1", None).is_ok());
        assert!(Hub::with_token("http://localhost/api", None).is_ok());
        // A URL that holds a user name, built with the URL API: the point is that it is refused.
        let mut with_user = Url::parse("https://hub.example/").unwrap();
        with_user.set_username("someone").unwrap();
        let with_user = with_user.to_string();
        for bad in ["http://hub.example/api", "ftp://x", &with_user, "https://hub.example/?a=1", "nope"] {
            assert!(Hub::with_token(bad, None).is_err(), "{bad}");
        }
        let hub = Hub::with_token("https://hub.example/api/v1", None).unwrap();
        assert_eq!(hub.url(&["packages", "a b", "c/d"]).as_str(), "https://hub.example/api/v1/packages/a%20b/c%2Fd");
    }

    fn info(decision: &str, package: &str, version: &str) -> InstallInfo {
        InstallInfo {
            namespace: "acme".into(),
            name: "tool".into(),
            version: "1.0.0".into(),
            package_moderation: package.into(),
            version_moderation: version.into(),
            policy: Policy {
                decision: decision.into(),
                reasons: vec![Reason {
                    code: "no_analysis".into(),
                    severity: "warn".into(),
                    message: "No analysis.".into(),
                }],
                ..Policy::default()
            },
            ..InstallInfo::default()
        }
    }

    #[test]
    fn the_gate_refuses_what_must_be_refused() {
        assert_eq!(gate(&info("allow", "active", "active"), false, false).unwrap(), Gate::Allowed);
        assert!(
            gate(&info("warn", "active", "active"), false, false)
                .unwrap_err()
                .to_string()
                .contains("--allow-unverified")
        );
        assert!(
            matches!(gate(&info("warn", "active", "active"), true, false).unwrap(), Gate::AcceptedUnverified(r) if r.len() == 1)
        );
        for (decision, package, version) in [
            ("deny", "active", "active"),
            ("allow", "quarantined", "active"),
            ("allow", "suspended", "active"),
            ("allow", "delisted", "active"),
            ("allow", "active", "quarantined"),
            ("allow", "active", "blocked"),
            ("allow", "", "active"),
            ("surprise", "active", "active"),
            ("", "active", "active"),
        ] {
            // Not even the flag opens these (`--allow-quarantined` is not given here).
            assert!(gate(&info(decision, package, version), true, false).is_err(), "{decision} {package} {version}");
        }
    }

    fn quarantined(package: &str, version: &str, reasons: &[(&str, &str)]) -> InstallInfo {
        let mut info = info("deny", package, version);
        info.policy.reasons = reasons
            .iter()
            .map(|(code, severity)| Reason {
                code: (*code).into(),
                severity: (*severity).into(),
                message: format!("{code}."),
            })
            .collect();
        info
    }

    #[test]
    fn the_quarantine_alone_is_the_only_refusal_the_flag_opens() {
        let only = quarantined("active", "quarantined", &[("quarantined", "deny")]);
        let refused = gate(&only, true, false).unwrap_err();
        assert_eq!(crate::consent::code_of(&refused), crate::consent::RefusalCode::Moderated);
        let words = refused.to_string();
        assert!(words.contains("--allow-quarantined") && words.contains("quarantined-packages"), "{words}");
        assert!(only_quarantined(&only));
        // Package or version: both are opened; the quarantine reason itself is not judged again.
        assert_eq!(gate(&only, false, true).unwrap(), Gate::Allowed);
        let package = quarantined("quarantined", "active", &[("quarantined", "deny")]);
        assert_eq!(gate(&package, false, true).unwrap(), Gate::Allowed);
        // A warn that is left still needs its own flag.
        let warned = quarantined("active", "quarantined", &[("quarantined", "deny"), ("no_analysis", "warn")]);
        assert!(gate(&warned, false, true).unwrap_err().to_string().contains("--allow-unverified"));
        // The refusal for a script names exactly the flags that are needed, on one line; a terminal is not told to
        // script it.
        let script = gate_with(&warned, false, false, false).unwrap_err().to_string();
        assert!(
            script
                .lines()
                .any(|l| l.trim() == "brok shard install acme/tool@1.0.0 --yes --allow-quarantined --allow-unverified"),
            "{script}"
        );
        let terminal = gate_with(&warned, false, false, true).unwrap_err().to_string();
        assert!(
            terminal.lines().any(|l| l.trim() == "brok shard install acme/tool@1.0.0 --allow-quarantined"),
            "{terminal}"
        );
        assert!(!terminal.contains("--yes"), "{terminal}");
        assert_eq!(quarantine_script_command(&only), "brok shard install acme/tool@1.0.0 --yes --allow-quarantined");
        // With the typed answer covering the warning, the gate lets it through.
        assert!(matches!(gate_with(&warned, true, true, true).unwrap(), Gate::AcceptedUnverified(_)));
        assert!(
            matches!(gate(&warned, true, true).unwrap(), Gate::AcceptedUnverified(r) if r.len() == 1 && r[0].code == "no_analysis")
        );
    }

    #[test]
    fn the_flag_opens_nothing_but_the_quarantine() {
        let refused = [
            // Another deny reason next to the quarantine.
            quarantined("active", "quarantined", &[("quarantined", "deny"), ("missing_signature", "deny")]),
            quarantined("active", "quarantined", &[("quarantined", "deny"), ("digest_changed", "deny")]),
            // A deny with no reason that says why.
            quarantined("active", "quarantined", &[]),
            // Another moderation state, with or without a quarantine.
            quarantined("suspended", "quarantined", &[("quarantined", "deny")]),
            quarantined("delisted", "active", &[("delisted", "deny")]),
            quarantined("quarantined", "blocked", &[("quarantined", "deny"), ("blocked", "deny")]),
            quarantined("active", "blocked", &[("blocked", "deny")]),
            quarantined("", "quarantined", &[("quarantined", "deny")]),
            // A decision this brok does not know.
            {
                let mut odd = quarantined("active", "quarantined", &[("quarantined", "deny")]);
                odd.policy.decision = "surprise".into();
                odd
            },
            // A deny that is not about quarantine at all.
            quarantined("active", "active", &[("missing_signature", "deny")]),
        ];
        for (n, info) in refused.iter().enumerate() {
            assert!(!only_quarantined(info) || !is_quarantined(info), "case {n}");
            assert!(gate(info, true, true).is_err(), "case {n} was let through");
        }
    }

    #[test]
    fn the_source_is_the_one_for_this_platform() {
        let source = |platform: Option<&str>| Source {
            provider: "npm".into(),
            reference: format!("https://x/{}", platform.unwrap_or("any")),
            platform: platform.map(str::to_owned),
            ..Source::default()
        };
        let platforms = vec!["linux-x86_64".to_owned(), "linux-x64".to_owned()];
        let all = [source(Some("darwin-arm64")), source(Some("linux-x64")), source(None)];
        assert_eq!(pick_source(&all, &platforms).unwrap().platform.as_deref(), Some("linux-x64"));
        assert!(pick_source(&all[..1], &platforms).unwrap_err().to_string().contains("darwin-arm64"));
        assert_eq!(pick_source(&[source(None)], &platforms).unwrap().platform, None);
        assert!(pick_source(&[], &platforms).is_err());
        assert!(
            platform_names()
                .iter()
                .any(|n| n.starts_with(std::env::consts::OS) || n.starts_with("darwin") || n.starts_with("win32"))
        );
    }

    #[test]
    fn widened_permissions() {
        let old: Vec<String> = [
            "read files:      src/",
            "write files:     none",
            "network access:  no",
            "run programs:    git",
            "runs a process:  yes",
        ]
        .map(String::from)
        .to_vec();
        assert!(permissions_widened(&old, &old).is_empty());
        let new: Vec<String> = [
            "read files:      src/, secrets/",
            "write files:     out/",
            "network access:  yes",
            "run programs:    git",
            "warning: subscribes to every topic on the bus",
            "runs a process:  yes",
        ]
        .map(String::from)
        .to_vec();
        let widened = permissions_widened(&old, &new);
        assert_eq!(
            widened,
            [
                "read files: + secrets/",
                "write files: + out/",
                "network access: + yes",
                "warning: subscribes to every topic on the bus"
            ]
        );
        // Narrowing is not widening.
        assert!(permissions_widened(&new, &old).is_empty());
    }

    #[test]
    fn digests_are_parsed_strictly() {
        assert!(parse_digest(&format!("sha256:{}", "a".repeat(64))).is_ok());
        for bad in
            ["", "sha256:", &format!("sha256:{}", "A".repeat(64)), &format!("md5:{}", "a".repeat(32)), &"a".repeat(64)]
        {
            assert!(parse_digest(bad).is_err(), "{bad}");
        }
    }
}
