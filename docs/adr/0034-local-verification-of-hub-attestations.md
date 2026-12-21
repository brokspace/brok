# 0034. Verify the attestation of a Hub artifact locally, offline, and reproduce the Hub's verdict

- **Status**: Accepted (takes effect when the pull request that carries it is merged; an agent wrote it, so the maintainer's review of that pull request is what accepts it)
- **Date**: 2026-12-10
- Issue: brokspace/brok#94 (epic brokspace/brok#101). Builds on [0010](0010-trust-model-and-attestations.md) and [0033](0033-shard-hub-client-and-lock-version-2.md). The verifier is the one of `brokspace/brok-shard-check` ([its ADR 0002](https://github.com/brokspace/brok-shard-check/blob/staging/docs/adr/0002-attestation-verification-without-a-sigstore-client-crate.md)), copied here because `brok-cli` is published on crates.io and cannot depend on a git repository. The two copies are tested against the same real attestation.

Nothing changes unless a new flag is given. Installs, updates and `verify` behave as in ADR 0033, with two differences that
only make an install stricter and are explained below: the Hub's verdict is reproduced from the public ruleset, and the
lock records more fields.

## Context

Until now the Hub's `signatureVerified` and `provenanceVerified` were shown as the Hub's claims. A client that trusts
them trusts the Hub for the one thing the Hub exists to let you stop trusting it for.

## Decision

1. **`--attestation FILE`, `--verify-attestation`, `--require-attestation`** on `brok shard install` and `update` (Hub
   packages only; other sources refuse them). `FILE` is a Sigstore bundle (or a `.intoto.jsonl` of several) you hold.
   `--verify-attestation` instead reads the attestations of the artifact from GitHub's public API
   (`GET /repos/{owner}/{repo}/attestations/{digest}`, https only, no redirects, 4 MiB cap, no token): **a network read,
   so it is opt-in**, and nothing is fetched otherwise. `--require-attestation` refuses the install, with nothing
   written, unless one verified.
2. **Verification is offline, against a pinned trust root.** The Sigstore public-good `trusted_root.json` is compiled in
   (dated in the lock: `sigstore-public-good 2026-12-10`); `--trusted-root FILE` pins another one and the lock records its
   SHA-256. No clock is read and no TUF refresh happens: certificates are judged at the log's integrated time. It checks
   the Fulcio chain, the Rekor signed entry timestamp, the inclusion proof and the signed checkpoint, the DSSE signature,
   that the subject is the SHA-256 brok computed, that the certificate names the repository the package is built from
   (a GitHub release source names it; an npm package needs `--attestation-repository owner/repo`) and, when the Hub
   resolved one, the commit. SLSA provenance must agree with the certificate. Timestamp-authority proofs, Ed25519 log
   keys, key-signed bundles and message signatures are refused as `unsupported`, never accepted.
3. **Pure Rust, hand-assembled from RustCrypto** (p256, p384, x509-cert, base64) rather than a Sigstore client crate,
   for the reasons in the checker's ADR 0002: the available crates need a C toolchain (aws-lc-rs) or pull HTTP clients and
   OpenSSL. That adds 26 crates to `Cargo.lock`, all pure Rust, and no build requirement. The size effect on the release
   binary is expected to be small (no new runtime, no TLS stack: brok already has one) but was not measured on a release
   build locally; the release workflow's artifact size is the place to read it.
4. **The checker's own statement counts only when verified and about this tree.** A signed predicate of type
   `https://brokspace.org/shard-check/v1` is recorded as the checker result with `verified: true` only if its
   `subject.treeDigest` equals the tree hash brok computed from the download. Otherwise it is ignored with a reason.
5. **The Hub's verdict is reproduced.** The public `hub-policy` ruleset 1.0.0 is compiled in and applied to the Hub's
   recorded evidence, with signature and provenance taken from the local verification when there was one. The stricter
   of the two wins: a local `deny` the Hub did not give refuses the install, a local `warn` where the Hub said `allow`
   needs `--allow-unverified`. If the Hub judged with a ruleset this brok does not have, brok says so and relies on the
   Hub's verdict as in ADR 0033; it never fetches a ruleset.
6. **`shards.lock`** (still version 2 only while a `hub` record exists, ADR 0033) records, all optional and ignored by
   readers that do not know them: `source_commit`, `checker` (version, ruleset version, verdict, `verified`), `runtime`
   (the `brok` range the manifest asked for and the version that installed it), `attestation` (`verified`, `failed` with a
   reason, signer, issuer, repository, commit, predicate types, whether provenance verified, signing time, trust root) and
   `local_verdict`. Absence means "not checked", which `brok shard info` and `verify` say in words.

A signature says who signed an artifact and provenance where it was built. Neither says it is safe, and the output says so.

## Consequences

- Without a flag, the only new behaviour is the local policy check, which cannot make a correct Hub answer fail.
- When this was decided the Hub was not live; it now is (https://hub.brokspace.org). Where the Hub does not serve a bundle
  for a version, `--attestation` with a file you hold, or `--verify-attestation` against GitHub, are the ways to use this;
  the same verifier reads bundles the Hub serves.
- A bundle verified here proves a signature by that repository's workflow, not that the repository is the one the
  publisher intended: the repository comes from the Hub's source or from your flag.
- Windows and macOS verify the same way (nothing here is platform specific).
