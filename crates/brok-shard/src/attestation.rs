//! The local verification of a Hub artifact's signature and provenance (brokspace/brok#94, ADR 0034).
//!
//! Off unless asked for: `--attestation FILE` verifies a Sigstore bundle you hold, `--verify-attestation` fetches the
//! artifact's attestations from GitHub's public API (a network read, so it is opt-in) and `--require-attestation` refuses
//! the install unless one verified. The verification itself is [`crate::attest`]: offline, against a pinned trust root,
//! for the repository the package is built from. What the Hub says about signatures is never recorded as verified here.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use futures::StreamExt;
use sha2::{Digest, Sha256};

use crate::attest::{self, Expected, TrustedRoot};
use crate::hub::{InstallInfo, Source};
use crate::registry::{AttestationRecord, CheckerRecord};

/// The predicate type of the checker's own statement (`brok-shard-check predicate`).
pub const CHECKER_PREDICATE: &str = "https://brokspace.org/shard-check/v1";
/// GitHub's API, where the attestations of a public repository's artifacts can be read.
pub const GITHUB_API: &str = "https://api.github.com";
const MAX_ANSWER: usize = 4 * 1024 * 1024;
const MAX_BUNDLES: usize = 20;

/// What to verify and how.
#[derive(Debug, Clone, Default)]
pub struct AttestOptions {
    /// A file with one Sigstore bundle, or several as JSON lines (`*.intoto.jsonl`).
    pub bundle: Option<PathBuf>,
    /// Read the artifact's attestations from GitHub's API (a network read to `api.github.com`).
    pub fetch_github: bool,
    /// Refuse the install unless an attestation verified.
    pub require: bool,
    /// A Sigstore `trusted_root.json` to pin instead of the public-good root compiled in.
    pub trusted_root: Option<PathBuf>,
    /// `owner/repo` that must have signed; for a GitHub release source it is the source's repository.
    pub repository: Option<String>,
    /// Another API base than [`GITHUB_API`] (tests only: https, or http on this machine).
    pub github_api: Option<String>,
}

impl AttestOptions {
    /// Whether anything was asked for.
    pub fn enabled(&self) -> bool {
        self.bundle.is_some() || self.fetch_github || self.require
    }
}

/// The outcome of the verification.
#[derive(Debug, Clone)]
pub struct Checked {
    /// What `shards.lock` records.
    pub record: AttestationRecord,
    /// What the checker's verified predicate said, when there was one.
    pub checker: Option<CheckerRecord>,
    /// A signature over this artifact verified.
    pub signature_verified: bool,
    /// SLSA provenance verified and agreed with the certificate.
    pub provenance_verified: bool,
    /// Lines for the report the user reads.
    pub lines: Vec<String>,
}

fn valid_repository(repository: &str) -> bool {
    repository.split_once('/').is_some_and(|(owner, name)| {
        let part = |p: &str| {
            !p.is_empty()
                && p.len() <= 100
                && !p.starts_with('.')
                && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        part(owner) && part(name)
    })
}

fn allowed_api(url: &reqwest::Url) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => url
            .host_str()
            .is_some_and(|h| h == "localhost" || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())),
        _ => false,
    }
}

async fn fetch_github(api: &str, repository: &str, digest: &str) -> Result<Vec<String>> {
    let mut url = reqwest::Url::parse(api).with_context(|| format!("`{api}` is not a URL"))?;
    ensure!(allowed_api(&url), "the attestations API must be https");
    url.path_segments_mut()
        .map_err(|()| anyhow::anyhow!("the attestations API URL cannot hold a path"))?
        .pop_if_empty()
        .extend(["repos"])
        .extend(repository.split('/'))
        .extend(["attestations", digest]);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("brok/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let response = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .context("asking GitHub for the attestations of the artifact")?;
    let status = response.status();
    ensure!(
        status.is_success(),
        "GitHub answered {status} for the attestations of {digest} in {repository} (none were published, or the repository is private)"
    );
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk?);
        ensure!(body.len() <= MAX_ANSWER, "GitHub's answer is larger than 4 MiB");
    }
    let value: serde_json::Value = serde_json::from_slice(&body).context("GitHub's answer is not JSON")?;
    Ok(value["attestations"]
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_BUNDLES)
        .filter_map(|a| a.get("bundle").map(ToString::to_string))
        .collect())
}

fn read_bundles(path: &std::path::Path) -> Result<Vec<String>> {
    let meta = std::fs::metadata(path).with_context(|| format!("cannot read {}", path.display()))?;
    ensure!(
        meta.len() <= (attest::MAX_BUNDLE_BYTES * MAX_BUNDLES) as u64,
        "{} is too large for a bundle",
        path.display()
    );
    let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    // One bundle (pretty printed JSON), or one per line.
    if serde_json::from_str::<serde_json::Value>(&text).is_ok() {
        return Ok(vec![text]);
    }
    Ok(text.lines().filter(|l| !l.trim().is_empty()).take(MAX_BUNDLES).map(str::to_owned).collect())
}

/// Verifies the attestations of `artifact_digest` (`sha256:<hex>`), which downloaded from `source`, whose files have
/// the tree hash `tree_hash`. `None` when nothing was asked for.
pub async fn check(
    options: &AttestOptions,
    info: &InstallInfo,
    source: &Source,
    artifact_digest: &str,
    tree_hash: &str,
) -> Result<Option<Checked>> {
    if !options.enabled() {
        return Ok(None);
    }
    let repository = options
        .repository
        .clone()
        .or_else(|| (source.provider == "github_releases").then(|| source.external_id.clone()))
        .context("which repository must have signed it? Name it with --attestation-repository owner/repo")?;
    ensure!(valid_repository(&repository), "`{repository}` is not `owner/repo`");
    let (root, root_label) = match &options.trusted_root {
        Some(path) => {
            let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
            let label = format!("file sha256:{}", hex::encode(Sha256::digest(text.as_bytes())));
            (TrustedRoot::from_json(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?, label)
        }
        None => (TrustedRoot::sigstore_public_good(), format!("sigstore-public-good {}", attest::PUBLIC_GOOD_DATE)),
    };
    let mut bundles = Vec::new();
    if let Some(path) = &options.bundle {
        bundles.extend(read_bundles(path)?);
    }
    if bundles.is_empty() && options.fetch_github {
        let api = options.github_api.as_deref().unwrap_or(GITHUB_API);
        bundles = fetch_github(api, &repository, artifact_digest).await?;
    }
    let mut expected = Expected::github(artifact_digest, &repository);
    expected.commit = info.commit_sha.clone().filter(|c| !c.is_empty());

    let mut verified = Vec::new();
    let mut reasons = Vec::new();
    for bundle in &bundles {
        match attest::verify(bundle, &root, &expected) {
            Ok(v) => {
                if v.predicate_type == CHECKER_PREDICATE
                    && v.predicate.as_ref().and_then(|p| p["subject"]["treeDigest"].as_str()) != Some(tree_hash)
                {
                    reasons.push("the checker's statement is about another tree than the one downloaded (the statement is valid, the files differ)".to_owned());
                } else {
                    verified.push(v);
                }
            }
            Err(e) => reasons.push(format!("{} ({})", e, e.code())),
        }
    }
    if bundles.is_empty() {
        reasons.push("no attestation was found for this artifact".to_owned());
    }
    reasons.sort();
    reasons.dedup();

    if verified.is_empty() {
        let reason = reasons.join("; ");
        if options.require {
            bail!(
                "no attestation verified for {artifact_digest} (signed by {repository}): {reason}; nothing was installed"
            );
        }
        return Ok(Some(Checked {
            record: AttestationRecord {
                status: "failed".into(),
                reason: Some(reason.clone()),
                signer: None,
                issuer: None,
                repository: Some(repository),
                commit: None,
                predicate_types: Vec::new(),
                provenance_verified: false,
                signed_at: None,
                trusted_root: root_label,
            },
            checker: None,
            signature_verified: false,
            provenance_verified: false,
            lines: vec![format!("attestation:     NOT verified ({reason})")],
        }));
    }

    let provenance_verified = verified.iter().any(|v| v.provenance.is_some());
    let main = verified.iter().find(|v| v.provenance.is_some()).unwrap_or(&verified[0]);
    let checker = verified.iter().find(|v| v.predicate_type == CHECKER_PREDICATE).and_then(|v| {
        let p = v.predicate.as_ref()?;
        Some(CheckerRecord {
            version: p["checker"]["version"].as_str().map(str::to_owned),
            ruleset_version: p["ruleset"]["version"].as_str().map(str::to_owned),
            verdict: p["verdict"].as_str().map(str::to_owned),
            verified: true,
        })
    });
    let mut types: Vec<String> = verified.iter().map(|v| v.predicate_type.clone()).collect();
    types.sort();
    types.dedup();
    let record = AttestationRecord {
        status: "verified".into(),
        reason: None,
        signer: Some(main.signer.subject.clone()),
        issuer: Some(main.signer.issuer.clone()),
        repository: main.signer.repository.clone(),
        commit: main.signer.commit.clone(),
        predicate_types: types,
        provenance_verified,
        signed_at: Some(main.signed_at),
        trusted_root: root_label,
    };
    let mut lines = vec![format!(
        "attestation:     verified: signed by {} (commit {}), {}",
        record.signer.as_deref().unwrap_or("?"),
        record.commit.as_deref().map_or("not stated", |c| &c[..c.len().min(12)]),
        if provenance_verified { "build provenance verified" } else { "no build provenance in it" }
    )];
    if let Some(c) = &checker {
        lines.push(format!(
            "checker:         {} (ruleset {}): {}, from a signed statement about this very tree",
            c.version.as_deref().unwrap_or("?"),
            c.ruleset_version.as_deref().unwrap_or("?"),
            c.verdict.as_deref().unwrap_or("?")
        ));
    }
    lines.push(
        "note: a signature says who signed the artifact and provenance where it was built, not that it is safe".into(),
    );
    Ok(Some(Checked { record, checker, signature_verified: true, provenance_verified, lines }))
}
