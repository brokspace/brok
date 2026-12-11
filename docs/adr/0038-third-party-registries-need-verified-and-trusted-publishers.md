# 0038. Third party registries: only from publishers the Hub lists as verified and trusted

- **Status**: Accepted (maintainer decision of 2026-12-11)
- **Date**: 2026-12-11
- Issue: brokspace/brok#95 (epic brokspace/brok#101). Builds on [0009](0009-federated-distribution-and-distribution-provider.md), [0010](0010-trust-model-and-attestations.md) and [0033](0033-shard-hub-client-and-lock-version-2.md). Replaces the sentence of 0033 that says zip artifacts are refused.

Nothing changes for an install whose artifact is a GitHub release asset, or for a shard installed from a path or a git
URL. The rule below applies only to an artifact that a Hub version lists at another registry.

## Context

The Hub is an index of artifacts that live elsewhere (0009). Issue #95 extends it from GitHub Releases and npm to crates.io,
PyPI, Maven Central and the Go module proxy. Those registries accept anything from anyone. It is not brokspace's role to
audit what a stranger put there, and the CLI cannot do it: a verdict says which published rules the evidence meets, not
that a package is safe (0010, 0033). What brokspace can do is decide whose packages it will deliver from those registries.

## Decision

### Whose packages

A package whose artifact is **not** a GitHub release asset (the provider is not `github_releases`: npm, crates.io, PyPI,
Maven Central, Go, and any provider the Hub adds later) is accepted only when its publisher is **verified and trusted**:

- **verified**: the Hub verified who the publisher is (the repository they control through the GitHub App, or a domain);
- **trusted**: the publisher is on the Hub's list of trusted publishers, a record that only Hub staff set and remove,
  like the official flag. Verified is evidence about identity; trusted is a decision about reliance.

The Hub states both in the install answer, `GET .../versions/{version}/install`, as `publisher: { verified, trusted }`
(additive: older clients ignore it). The Hub also refuses to record a source at such a registry for a publisher that is
not both, so the rule is enforced where the version is published **and** by the CLI that installs it, which does not
depend on the Hub being correct. A Hub answer without the field means neither: unknown is not true.

### The CLI

`brok shard install`, `update` and the second Hub call that every install makes refuse such a package before anything
is downloaded, naming the publisher, what the Hub says and the one way to change it. `--allow-unverified` does not lower
this rule: it is about a missing signal on a package, this is about whose package it is, and one flag must not mean both.

The only way to lower it is an explicit policy of the user, in `brok.yml`:

```yaml
hub:
  allow_unverified_publishers: [acme]   # publisher namespaces; no wildcard, empty by default
```

It names namespaces, never all publishers. Whatever it lets through is shown with a `warning:` line before the user
approves, `shards.lock` records `publisher.accepted_by_policy: true` (lock version 2, an additive record, ignored by
older readers), and `brok shard info` prints it. It is read from the `brok.yml` of the workspace the command runs in:
read a repository's `brok.yml` before installing from the Hub inside it.

### What does not change

The rule decides whose packages are delivered; it does not make them safe, and brok still does everything else, in the
same order: the SHA-256 listed by the Hub and the tree hash recorded in `shards.lock`, the Hub's verdict applied again
locally from the public ruleset (0033), attestation verification where the Hub lists one and the user asked for it
(0034), the capabilities shown and approved, the sandbox of 0030, `brok trust` for what a shard may read, and the shard
checker's policy. No lifecycle or build hook of any registry runs (`postinstall`, `setup.py`, build scripts, Maven
plugins); a `build` command of the manifest runs only with `--allow-build`.

### Zip artifacts

Wheels and JARs are zip files, and a Go module is a zip too. brok reads a `.zip` besides a `.tar.gz`, told apart by the
first bytes. The rules are those of the tar reader: regular files and folders only, no links, devices or encrypted
entries, no repeated or case-colliding names, no absolute, escaping or Windows-special paths, limits on bytes, expansion,
files, depth and path length counted on the bytes that come out. Zip adds three more because the format allows them: only the stored and
deflate methods; a local header that agrees with the central directory; entries that share bytes (one block listed many
times, the usual zip bomb) are refused. The dependency is the `zip` crate with no default features and deflate through
the `flate2` brok already ships (about 155 KiB in a release build, measured on a throwaway crate with the release
profile); it parses the central directory and inflates, and brok itself checks and writes every entry.

## Consequences

- A user can install from every registry the Hub federates, from publishers whose packages the Hub stands behind, with no
  new question: a refused install says what to do, and the escape hatch is a visible line in a file.
- The Hub, not the CLI, decides who is trusted. A Hub that is wrong or hostile cannot make the CLI deliver a third party
  package without the field, and cannot hide a digest change, because those checks run locally.
- A package in an ecosystem the publisher is not trusted for stays installable from a git URL or a path (the explicit
  development path of 0033), with the consent that has.
- The malicious-package fixtures (zip slip, links, bombs, encrypted entries) are tests of the reader in this repository;
  the registry side (resolving a coordinate, rate limits, caching, redirects to private addresses) is tested in the Hub
  against mocked registries, never against live ones.

## Alternatives considered

- **Validate third party packages in brok.** Out of scope for a local-first tool and not something it can promise.
- **One flag, `--allow-unverified`, for both missing signals and unknown publishers.** Hides two different risks behind a
  habit; a script that always passes it would stop protecting anyone.
- **A global switch (`allow_unverified_publishers: true`).** Too easy to leave on; a namespace list is the smallest
  statement that works.
- **Trust on first use of a publisher.** Moves the decision to the first install, which is where the user knows least.
