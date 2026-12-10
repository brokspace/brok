//! The local verification of a Hub artifact's attestation, with the real attestation of brok v0.26.0 (a Sigstore bundle
//! signed by the release workflow of brokspace/brok). Offline: the trust root is compiled in and no clock is read.

use brok_shard::attestation::{AttestOptions, check};
use brok_shard::hub::{InstallInfo, Source};

const DIGEST: &str = "sha256:5090204c572d891ddbc37e0ea88b04f5d940c72f56331c51a3b8616ce2983719";
const COMMIT: &str = "f4344cf0f936f26b9b6cf8b73eac0c5de48e8f1a";

fn bundle() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/brok-v0.26.0-linux-x86_64.sigstore.json")
}

fn info(commit: &str) -> InstallInfo {
    InstallInfo { commit_sha: Some(commit.into()), ..Default::default() }
}

fn source() -> Source {
    Source {
        provider: "github_releases".into(),
        external_id: "brokspace/brok".into(),
        reference: "https://example.invalid/brok.tar.gz".into(),
        digest: DIGEST.into(),
        platform: None,
    }
}

fn options(require: bool) -> AttestOptions {
    AttestOptions { bundle: Some(bundle()), require, ..Default::default() }
}

#[tokio::test]
async fn the_real_attestation_of_a_release_verifies_and_is_recorded() {
    let done = check(&options(true), &info(COMMIT), &source(), DIGEST, "tree-v1:sha256:00").await.unwrap().unwrap();
    assert!(done.signature_verified && done.provenance_verified);
    let r = &done.record;
    assert_eq!(r.status, "verified");
    assert_eq!(r.repository.as_deref(), Some("brokspace/brok"));
    assert_eq!(r.commit.as_deref(), Some(COMMIT));
    assert!(r.signer.as_deref().unwrap().ends_with("/.github/workflows/release.yml@refs/tags/v0.26.0"), "{r:?}");
    assert!(r.trusted_root.starts_with("sigstore-public-good"), "{r:?}");
    assert!(done.lines.iter().any(|l| l.contains("not that it is safe")));
}

#[tokio::test]
async fn other_digest_other_repository_or_other_commit_do_not_verify() {
    let other_digest = format!("sha256:{}", "0".repeat(64));
    let wrong_repo = AttestOptions { repository: Some("evil/brok".into()), ..options(false) };
    let cases = [
        check(&options(false), &info(COMMIT), &source(), &other_digest, "t").await,
        check(&wrong_repo, &info(COMMIT), &source(), DIGEST, "t").await,
        check(&options(false), &info(&"1".repeat(40)), &source(), DIGEST, "t").await,
    ];
    for case in cases {
        let done = case.unwrap().unwrap();
        assert_eq!(done.record.status, "failed", "{:?}", done.record);
        assert!(!done.signature_verified && !done.provenance_verified);
        assert!(done.record.reason.is_some());
    }
    // With the requirement the same cases are errors.
    let required = check(&options(true), &info(COMMIT), &source(), &other_digest, "t").await;
    assert!(required.is_err());
}

#[tokio::test]
async fn nothing_happens_unless_asked_for() {
    let done = check(&AttestOptions::default(), &info(COMMIT), &source(), DIGEST, "t").await.unwrap();
    assert!(done.is_none());
}

#[tokio::test]
async fn a_pinned_root_that_is_not_a_root_is_refused_and_a_bad_repository_name_too() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("root.json");
    std::fs::write(&file, "{}").unwrap();
    let pinned = AttestOptions { trusted_root: Some(file), ..options(false) };
    assert!(check(&pinned, &info(COMMIT), &source(), DIGEST, "t").await.is_err());
    let bad = AttestOptions { repository: Some("../etc".into()), ..options(false) };
    assert!(check(&bad, &info(COMMIT), &source(), DIGEST, "t").await.is_err());
}
