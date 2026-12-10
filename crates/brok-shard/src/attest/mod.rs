//! Offline verification of a Sigstore bundle that carries a DSSE envelope with an in-toto statement, which is what
//! GitHub Artifact Attestations (`actions/attest-build-provenance`, `attest-sbom`) and `cosign attest` produce.
//!
//! What [`verify`] establishes, and only if every step passes (see `docs/attestation.md` and ADR 0002):
//!
//! 1. the signing certificate chains to a certificate authority of the **pinned** [`TrustedRoot`], and was valid when
//!    a pinned transparency log recorded the signature (the log's signed entry timestamp, and its inclusion proof and
//!    signed checkpoint when the bundle has them);
//! 2. the certificate is for code signing and carries an OIDC identity (issuer, repository, commit, workflow), which
//!    must be the one [`Expected`] asks for;
//! 3. the DSSE signature over the statement verifies with the certificate's key;
//! 4. the statement names the artifact's SHA-256 digest as a subject;
//! 5. for a SLSA provenance statement, what it says about the repository, workflow and commit agrees with the
//!    certificate.
//!
//! It never touches the network and never reads the clock: the time that matters is the one the log recorded. This
//! module depends on nothing else of the crate, so that the CLI can carry a copy until the crate is published.

mod cert;
mod error;
mod tlog;
mod trust_root;
mod util;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub use cert::Identity;
pub use error::{AttestError, Result};
pub use trust_root::{PUBLIC_GOOD_DATE, TrustedRoot};

use util::{b64, int};

/// The only OIDC issuer this verifier accepts by default: GitHub Actions.
pub const GITHUB_ACTIONS_ISSUER: &str = "https://token.actions.githubusercontent.com";
/// The predicate type of SLSA provenance v1, which GitHub's `attest-build-provenance` writes.
pub const SLSA_PROVENANCE_V1: &str = "https://slsa.dev/provenance/v1";
/// The largest bundle accepted (bytes). A real one is a few kilobytes.
pub const MAX_BUNDLE_BYTES: usize = 1024 * 1024;
const MAX_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawBundle {
    media_type: String,
    verification_material: RawMaterial,
    dsse_envelope: Option<RawEnvelope>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMaterial {
    certificate: Option<RawCert>,
    x509_certificate_chain: Option<RawChain>,
    #[serde(default)]
    tlog_entries: Vec<RawEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCert {
    raw_bytes: String,
}

#[derive(Debug, Deserialize)]
struct RawChain {
    certificates: Vec<RawCert>,
}

#[derive(Debug, Deserialize)]
struct RawEnvelope {
    payload: String,
    #[serde(rename = "payloadType")]
    payload_type: String,
    signatures: Vec<RawSig>,
}

#[derive(Debug, Deserialize)]
struct RawSig {
    sig: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEntry {
    #[serde(deserialize_with = "int")]
    log_index: i64,
    log_id: RawLogId,
    kind_version: RawKind,
    #[serde(deserialize_with = "int")]
    integrated_time: i64,
    inclusion_promise: Option<RawPromise>,
    inclusion_proof: Option<RawProof>,
    canonicalized_body: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLogId {
    key_id: String,
}

#[derive(Debug, Deserialize)]
struct RawKind {
    kind: String,
    version: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPromise {
    signed_entry_timestamp: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawProof {
    #[serde(deserialize_with = "int")]
    log_index: i64,
    root_hash: String,
    #[serde(deserialize_with = "int")]
    tree_size: i64,
    hashes: Vec<String>,
    checkpoint: Option<RawCheckpoint>,
}

#[derive(Debug, Deserialize)]
struct RawCheckpoint {
    envelope: String,
}

/// What the caller requires of the artifact and of who signed it.
#[derive(Debug, Clone)]
pub struct Expected {
    /// `sha256:<64 hex>` of the artifact the statement must name.
    pub subject_digest: String,
    /// The OIDC issuer; [`GITHUB_ACTIONS_ISSUER`] by default.
    pub issuer: String,
    /// `owner/repo` the workflow ran in. Required in practice: without it any repository would do, so [`verify`]
    /// refuses an `Expected` that leaves it out unless [`Expected::any_repository`] is set.
    pub repository: Option<String>,
    /// Set to accept a signer from any repository (you then only learn which one it was).
    pub any_repository: bool,
    /// The workflow file, `.github/workflows/release.yml`, when only one workflow may sign.
    pub workflow_path: Option<String>,
    /// The commit the workflow must have run at.
    pub commit: Option<String>,
    /// The git ref (`refs/tags/v1.0.0`) the workflow must have run at.
    pub reference: Option<String>,
    /// The predicate type the statement must have; `None` accepts any (and reports it).
    pub predicate_type: Option<String>,
}

impl Expected {
    /// Requires the artifact `digest` (`sha256:<hex>`) signed by a GitHub Actions workflow of `repository`.
    pub fn github(digest: &str, repository: &str) -> Self {
        Self {
            subject_digest: digest.to_owned(),
            issuer: GITHUB_ACTIONS_ISSUER.to_owned(),
            repository: Some(repository.to_owned()),
            any_repository: false,
            workflow_path: None,
            commit: None,
            reference: None,
            predicate_type: None,
        }
    }
}

/// What the build provenance says, after it was checked against the certificate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Provenance {
    /// The builder's identity, as the predicate states it.
    pub builder_id: Option<String>,
    /// `owner/repo`.
    pub repository: String,
    /// The workflow file.
    pub workflow_path: String,
    /// The git ref.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The source commit.
    pub commit: Option<String>,
    /// `github-hosted` or `self-hosted`, from the predicate.
    pub runner: Option<String>,
}

/// A bundle that passed every step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Verified {
    /// The artifact digest that the statement names and the caller asked for.
    pub subject_digest: String,
    /// The predicate type of the statement.
    pub predicate_type: String,
    /// Who signed.
    pub signer: Identity,
    /// The time the log integrated the signature (seconds since the Unix epoch): the signing time.
    pub signed_at: i64,
    /// The log entry (index in the log).
    pub log_index: i64,
    /// Whether the entry's inclusion proof and checkpoint were verified too, not only the log's signed promise.
    pub inclusion_proof_verified: bool,
    /// The statement's predicate when it is not SLSA provenance (for example the checker's own, see
    /// `docs/predicate.md`), only after everything else verified. Its content is as trustworthy as the signer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub predicate: Option<Value>,
    /// Present for SLSA provenance v1, after it agreed with the certificate. `None` means this is a signature only:
    /// it says who signed the artifact, not how it was built.
    pub provenance: Option<Provenance>,
}

/// The DSSE pre-authentication encoding.
fn pae(payload_type: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = format!("DSSEv1 {} {} {} ", payload_type.len(), payload_type, payload.len()).into_bytes();
    out.extend_from_slice(payload);
    out
}

/// `sha256:<hex>` to the 32 bytes, in lower case.
pub fn parse_digest(digest: &str) -> Option<String> {
    let hex = digest.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hex.to_ascii_lowercase())
}

/// Verifies a Sigstore bundle (its JSON text) against a pinned trusted root and what is expected.
///
/// # Errors
///
/// An [`AttestError`] naming the first step that did not pass. Nothing is returned for a partial pass.
pub fn verify(bundle_json: &str, root: &TrustedRoot, expected: &Expected) -> Result<Verified> {
    if bundle_json.len() > MAX_BUNDLE_BYTES {
        return Err(AttestError::malformed("bundle", "larger than 1 MiB"));
    }
    let want_hex = parse_digest(&expected.subject_digest)
        .ok_or_else(|| AttestError::malformed("expected digest", "must be sha256: and 64 hexadecimal characters"))?;
    if expected.repository.is_none() && !expected.any_repository {
        return Err(AttestError::malformed(
            "expectation",
            "no repository was given: say which repository must have signed, or accept any explicitly",
        ));
    }

    let raw: RawBundle =
        serde_json::from_str(bundle_json).map_err(|e| AttestError::malformed("bundle", e.to_string()))?;
    if !raw.media_type.starts_with("application/vnd.dev.sigstore.bundle") {
        return Err(AttestError::malformed("bundle", "mediaType is not a Sigstore bundle"));
    }
    let envelope = raw.dsse_envelope.as_ref().ok_or_else(|| {
        AttestError::Unsupported("a bundle without a DSSE envelope (a plain message signature)".into())
    })?;
    if envelope.payload_type != "application/vnd.in-toto+json" {
        return Err(AttestError::Unsupported(format!("DSSE payload type {}", envelope.payload_type)));
    }
    let payload = b64(&envelope.payload, "bundle")?;
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(AttestError::malformed("bundle", "the payload is larger than 4 MiB"));
    }
    if envelope.signatures.len() != 1 {
        return Err(AttestError::Unsupported("a DSSE envelope with other than one signature".into()));
    }
    let signature = b64(&envelope.signatures[0].sig, "bundle")?;

    // The certificate: a v0.3 bundle holds the leaf, older ones a chain whose first element is the leaf. Only the leaf
    // is used; the rest of the chain is never trusted, the root's own certificates are.
    let material = &raw.verification_material;
    let leaf = match (&material.certificate, &material.x509_certificate_chain) {
        (Some(c), _) => &c.raw_bytes,
        (None, Some(chain)) => {
            &chain
                .certificates
                .first()
                .ok_or_else(|| AttestError::malformed("bundle", "empty certificate chain"))?
                .raw_bytes
        }
        (None, None) => {
            return Err(AttestError::Unsupported("a bundle signed with a key instead of a certificate".into()));
        }
    };
    let leaf_der = b64(leaf, "bundle")?;

    // The log entry fixes the time. One entry is enough and more than 8 is not a bundle of this kind.
    if material.tlog_entries.is_empty() || material.tlog_entries.len() > 8 {
        return Err(AttestError::Tlog(
            "the bundle has no transparency log entry, so the signing time is unknown".into(),
        ));
    }
    let payload_hash = Sha256::digest(&payload);
    let mut last_error = None;
    let mut verified_entry = None;
    for raw_entry in &material.tlog_entries {
        let entry = to_entry(raw_entry)?;
        let outcome = tlog::verify_entry(&entry, root, payload_hash.as_slice(), &signature, &leaf_der);
        match outcome {
            Ok(v) => {
                verified_entry = Some(v);
                break;
            }
            Err(e) => last_error = Some(e),
        }
    }
    let entry = verified_entry.ok_or_else(|| last_error.unwrap_or_else(|| AttestError::Tlog("no entry".into())))?;

    let signer = cert::verify_leaf(&leaf_der, root, entry.integrated_time)?;

    // DSSE signature.
    if !signer.key.verify(&pae(&envelope.payload_type, &payload), &signature, None) {
        return Err(AttestError::BadSignature);
    }

    // The statement.
    let statement: Value =
        serde_json::from_slice(&payload).map_err(|e| AttestError::malformed("statement", e.to_string()))?;
    let statement_type = statement["_type"].as_str().unwrap_or_default();
    if !matches!(statement_type, "https://in-toto.io/Statement/v1" | "https://in-toto.io/Statement/v0.1") {
        return Err(AttestError::malformed("statement", "not an in-toto statement"));
    }
    let subjects = statement["subject"].as_array().ok_or_else(|| AttestError::malformed("statement", "no subjects"))?;
    if !subjects.iter().any(|s| s["digest"]["sha256"].as_str().is_some_and(|d| d.eq_ignore_ascii_case(&want_hex))) {
        return Err(AttestError::SubjectMismatch(format!(
            "none of its {} subject(s) has sha256 {want_hex}",
            subjects.len()
        )));
    }
    let predicate_type = statement["predicateType"].as_str().unwrap_or_default().to_owned();
    if let Some(required) = &expected.predicate_type
        && *required != predicate_type
    {
        return Err(AttestError::PredicateType { found: predicate_type, expected: required.clone() });
    }

    check_identity(&signer.identity, expected)?;

    let (provenance, predicate) = if predicate_type == SLSA_PROVENANCE_V1 {
        (Some(check_slsa(&statement["predicate"], &signer.identity)?), None)
    } else {
        (None, Some(statement["predicate"].clone()).filter(|p| !p.is_null()))
    };

    Ok(Verified {
        subject_digest: format!("sha256:{want_hex}"),
        predicate_type,
        signer: signer.identity,
        signed_at: entry.integrated_time,
        log_index: entry.log_index,
        inclusion_proof_verified: entry.inclusion_proof,
        predicate,
        provenance,
    })
}

fn to_entry(raw: &RawEntry) -> Result<tlog::Entry> {
    let proof = raw
        .inclusion_proof
        .as_ref()
        .map(|p| -> Result<tlog::Proof> {
            Ok(tlog::Proof {
                log_index: p.log_index,
                root_hash: b64(&p.root_hash, "bundle")?,
                tree_size: p.tree_size,
                hashes: p.hashes.iter().map(|h| b64(h, "bundle")).collect::<Result<_>>()?,
                checkpoint: p.checkpoint.as_ref().map(|c| c.envelope.clone()),
            })
        })
        .transpose()?;
    Ok(tlog::Entry {
        log_index: raw.log_index,
        key_id: b64(&raw.log_id.key_id, "bundle")?,
        kind: raw.kind_version.kind.clone(),
        version: raw.kind_version.version.clone(),
        integrated_time: raw.integrated_time,
        set: raw.inclusion_promise.as_ref().map(|p| b64(&p.signed_entry_timestamp, "bundle")).transpose()?,
        proof,
        body: b64(&raw.canonicalized_body, "bundle")?,
    })
}

fn mismatch(field: &'static str, found: &str, expected: &str) -> AttestError {
    AttestError::IdentityMismatch { field, found: found.to_owned(), expected: expected.to_owned() }
}

fn check_identity(identity: &Identity, expected: &Expected) -> Result<()> {
    if identity.issuer != expected.issuer {
        return Err(mismatch("issuer", &identity.issuer, &expected.issuer));
    }
    if let Some(repository) = &expected.repository {
        let found = identity.repository.as_deref().unwrap_or("(none)");
        if !identity.repository.as_deref().is_some_and(|r| cert::same_repository(r, repository)) {
            return Err(mismatch("repository", found, repository));
        }
        // The subject is the workflow URL of that repository: a second, independent statement of the same fact.
        let prefix = format!("https://github.com/{repository}/.github/workflows/");
        if !identity.subject.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()) {
            return Err(mismatch("subject", &identity.subject, &format!("{prefix}...")));
        }
    }
    if let Some(path) = &expected.workflow_path {
        let found = identity.workflow_path.as_deref().unwrap_or("(none)");
        if identity.workflow_path.as_deref() != Some(path.as_str()) {
            return Err(mismatch("workflow", found, path));
        }
    }
    if let Some(commit) = &expected.commit {
        let found = identity.commit.as_deref().unwrap_or("(none)");
        if !identity.commit.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(commit)) {
            return Err(mismatch("commit", found, commit));
        }
    }
    if let Some(reference) = &expected.reference {
        let found = identity.reference.as_deref().unwrap_or("(none)");
        if identity.reference.as_deref() != Some(reference.as_str()) {
            return Err(mismatch("ref", found, reference));
        }
    }
    Ok(())
}

/// Reads the build definition of a SLSA provenance v1 predicate and requires it to agree with the certificate. Two
/// things that must be true for GitHub: the workflow the predicate names is the one that signed, and the commit is
/// the one the certificate was issued for.
fn check_slsa(predicate: &Value, identity: &Identity) -> Result<Provenance> {
    let workflow = &predicate["buildDefinition"]["externalParameters"]["workflow"];
    let repository_url = workflow["repository"].as_str().unwrap_or_default();
    let repository = repository_url
        .strip_prefix("https://github.com/")
        .ok_or_else(|| AttestError::malformed("statement", "the provenance does not name a GitHub repository"))?
        .to_owned();
    let path = workflow["path"].as_str().unwrap_or_default().to_owned();
    let reference = workflow["ref"].as_str().unwrap_or_default().to_owned();
    if path.is_empty() || reference.is_empty() {
        return Err(AttestError::malformed("statement", "the provenance does not name the workflow and its ref"));
    }
    let agree = |what: &str, a: Option<&str>, b: &str| -> Result<()> {
        if a.is_some_and(|a| a.eq_ignore_ascii_case(b)) {
            Ok(())
        } else {
            Err(AttestError::Inconsistent(format!(
                "{what}: the certificate says `{}`, the provenance `{b}`",
                a.unwrap_or("(nothing)")
            )))
        }
    };
    agree("repository", identity.repository.as_deref(), &repository)?;
    agree("workflow", identity.workflow_path.as_deref(), &path)?;
    agree("ref", identity.reference.as_deref(), &reference)?;
    let commit = predicate["buildDefinition"]["resolvedDependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|d| d["digest"]["gitCommit"].as_str())
        .map(str::to_owned);
    if let Some(commit) = &commit {
        agree("commit", identity.commit.as_deref(), commit)?;
    }
    Ok(Provenance {
        builder_id: predicate["runDetails"]["builder"]["id"].as_str().map(str::to_owned),
        repository,
        workflow_path: path,
        reference,
        commit,
        runner: predicate["buildDefinition"]["internalParameters"]["github"]["runner_environment"]
            .as_str()
            .map(str::to_owned),
    })
}
