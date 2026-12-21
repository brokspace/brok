# 0033. The Shard Hub client: verify everything locally, record it in `shards.lock` version 2

- **Status**: Accepted (reviewed and accepted by the maintainer on 2026-12-11)
- **Date**: 2026-12-10 (written); accepted 2026-12-11
- Issue: brokspace/brok#86 (epic brokspace/brok#101). Builds on [0009](0009-federated-distribution-and-distribution-provider.md), [0010](0010-trust-model-and-attestations.md) and [0012](0012-shard-manifest-and-lockfile-compatibility.md).

Nothing here changes an existing command. `brok shard search`, `update`, `verify` and `publish` are new, `brok shard
info` and `install` keep their behavior for names, paths and git URLs, and a source of the form `namespace/name[@version]`
is new (a git URL needs a scheme, so it never looked like that).

## Context

The Shard Hub (a separate service) is an index and a source of trust evidence, not an artifact host (ADR 0009): a version
lists where its artifact is (a GitHub release asset or an npm tarball), its SHA-256 and the Hub's install verdict. The
CLI is the party that puts files on a machine, so it must not depend on the Hub being honest or correct.

## Decision

### The client calls a small, public HTTP contract

The base URL is `--hub`, else `BROK_HUB_URL`, else `https://hub.brokspace.org/api/v1`, the Shard Hub
(live at https://hub.brokspace.org; when it is unreachable, commands say they cannot reach the Hub). https is required (http only for localhost). Calls: search
and package reads, `GET .../versions/{version|latest}/install` (sources, evidence, verdict), and `POST` for creating a
package and publishing a version, with `BROK_HUB_TOKEN` as a bearer token (read from the environment when needed, never
stored or printed, sent only to the Hub's own origin). Answers are parsed leniently and read with a 4 MiB limit.

### Install verifies, shows, asks, records

1. Refuse before any download: a package that is quarantined, suspended or delisted, a version that is quarantined or
   blocked, a `deny` verdict, a verdict this brok does not know. No flag changes that.
   (Amended by [0042](0042-quarantined-packages-need-an-explicit-acknowledgement.md): `--allow-quarantined` opens the
   quarantine, and only the quarantine, with its own confirmation.) A `warn` verdict (a signal is
   missing: "not verified", never "safe") needs `--allow-unverified`, and is recorded as accepted.
2. Download from the listed place without the token, over https, and refuse unless the SHA-256 is the listed one.
3. Read the `.tar.gz` ourselves: regular files and folders only; no links, devices, repeated or case-colliding names,
   paths that leave the folder or that Windows reads differently; limits on bytes, expansion, files and depth.
4. Compute the [tree hash](https://github.com/brokspace/brok-shard-check/blob/main/docs/tree-hash.md) (`tree-v1`) of the
   package folder. brok carries its own copy of the algorithm, tested against the same vectors as `brok-shard-check`,
   until that crate is published and can be a dependency.
5. Ask the Hub again with `observedDigest`, so a digest changed after publication is refused, and refuse a description
   that differs from the first answer.
6. The checks of every install, plus: the shard must be named like the package, is never the system agent, does not
   replace a shard from another source without `--force`, and does **not** run a `build` command unless `--allow-build`.
   `postinstall` and package scripts never run: an npm tarball is read, not installed with npm.
7. Show the permissions together with the verdict, the evidence, the artifact digest and the sandbox status, and ask.
   An update that asks for more than the version the user approved is not approved by `--yes`: it needs a person at the
   prompt, or `--accept-permission-changes`.

### `shards.lock` version 2, written only when needed

A Hub entry adds a `hub` object: the Hub URL and package, the version digest, the artifact (provider, URL, digest), the
tree hash of the download and of the installed folder, the permissions as the user read them, the sandbox status per
permission group and the verdict (decision, tier, ruleset id and version, reason codes, evidence, whether
`--allow-unverified` was used). Sandbox words: `enforced`, `not_enforced`, `unsupported`, and `declared`, which means the
manifest grants or declares it and the system limits only part of it (see `detail`). `enforced` is never written for a
permission that is partly limited.

ADR 0012 prefers additive changes to `version: 1`. That does not work here: a brok without this change would read a
version 1 lock, ignore the `hub` objects it does not know and **drop them the next time it writes the lock**, losing the
pinned digests and the approved permissions. So the file is `version: 2` if and only if an entry has a `hub` object, and
`version: 1` otherwise (also again after the last Hub shard is removed). Older versions refuse a version 2 lock with
"upgrade brok" and change nothing, which `read_lock` already did for newer versions. A workspace that never uses the Hub
keeps a lock that every brok reads.

### `brok shard verify`

Offline: the executable against `binary_sha256`, the installed folder against its tree hash, the manifest's permissions
against what was approved. With `--online`: the Hub's current moderation and verdict for the installed version. A shard
that writes into its own folder will fail the tree hash check, which the message says.

## Consequences

- A Hub package gets the same consent as a git shard, with more evidence in front of the user, and a record that
  `brok shard verify` can check later.
- The tree hash exists twice until `brok-shard-check` is published; the vectors keep them equal.
- Only `.tar.gz` artifacts are read. Zip and bare binaries are refused with a message; adding them is a new decision
  (they need the same checks).
- Provenance and signature verification are not done here: the Hub reports `signatureVerified` and
  `provenanceVerified` as false today, and brok shows them as "not verified" (brokspace/brok#94).
