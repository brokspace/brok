# Brokspace release and package publishing

Brokspace ships through independent release streams. Keep the CLI, agent and VS Code extension versions independent; each repository uses its own `vX.Y.Z` tag matching its manifest version.

## Distribution channels

| Channel | Source | Automation |
|---|---|---|
| GitHub Releases | Versioned standalone binaries, SHA-256 sidecars, Debian packages and, for `brok`, `THIRD-PARTY-NOTICES.txt` | Tag-triggered release workflow in each repository |
| crates.io | `brok-cli` workspace crates and `brok-agent` | Tag-triggered Trusted Publishing OIDC workflows |
| Homebrew | `brokspace/homebrew-brok` tap | Formula pull request from `brokspace/brok`, merged by the tap's checks |
| APT | `https://apt.brokspace.org` | Signed GitHub Pages deployment from `brokspace/brok` |
| Visual Studio Marketplace | Publisher `brokspace`, extension `brokspace` | VS Code tag-triggered OIDC workflow |
| Open VSX | Namespace `brokspace` (Cursor, Devin Desktop, Kiro, VSCodium) | Same VS Code workflow, with the `OVSX_PAT` secret |

## crates.io Trusted Publishing

The main workspace workflow is `.github/workflows/publish-crates.yml`. Configure a Trusted Publisher separately on each of these crates: `brok-core`, `brok-bus`, `brok-index`, `brok-sync`, `brok-shard`, `brok-skills`, and `brok-cli`.

For each crate, use:

- GitHub owner: `brokspace`
- Repository: `brok`
- Workflow file: `publish-crates.yml`
- Environment: `crates-io`

In `brokspace/brok`, create an Actions environment named `crates-io`, restricted to release tags (`v*`). The workflow uses `rust-lang/crates-io-auth-action@v1` to obtain a short-lived token and publishes the crates in dependency order, skipping versions already present.

Both crate workflows start on the release tag but wait (up to 90 minutes) for the Release workflow to publish the GitHub release, so nothing reaches crates.io for a release whose binaries failed to build. Re-run one by hand with `gh workflow run publish-crates.yml -f tag=vX.Y.Z` (`publish-crate.yml` in `brok-agent`).

For `brok-agent`, configure its crate's Trusted Publisher using owner `brokspace`, repository `brok-agent`, workflow `publish-crate.yml`, and environment `crates-io`. Create the matching environment in that repository.

Until a crate has a Trusted Publisher, the workflows fall back to the `CARGO_REGISTRY_TOKEN` Actions secret (repository, `crates-io` environment or organization level). Trusted Publishing is tried first, so adding the publisher later needs no workflow change; the token can then be deleted. Without either, the run fails at the authentication step with `No Trusted Publishing config found`.

A crate must already exist before its Trusted Publisher can be configured. If a crate has never been published, publish its first version once from a secure maintainer machine with a tightly scoped token, revoke that token immediately, and then configure OIDC for future versions. Do not put tokens in Git, workflow YAML or repository docs.

Official guidance: https://crates.io/docs/trusted-publishing

## Homebrew tap

The public repository `brokspace/homebrew-brok` exists and is seeded with the formulae of brok 0.4.1 and brok-agent 0.2.1, so `brew install brokspace/brok/brok` already works. Its `tests` workflow runs `brew style`, `brew audit` and a real install on Linux and macOS for every change.

Create a fine-grained token scoped only to `brokspace/homebrew-brok`, with Contents read/write and Pull requests read/write permissions. Store it as `HOMEBREW_TAP_TOKEN` in the `brokspace/brok` Actions secrets.

**Publish packages** (below) runs **Update Homebrew tap** when the formulae are behind; it can also be run by hand with the `brok_tag` and `agent_tag`. The workflow obtains the checksums from each `.sha256` release sidecar, generates `Formula/brok.rb` and `Formula/brok-agent.rb`, opens a pull request in the tap and enables auto-merge: it merges when the tap's required checks (style, audit and install on Linux and macOS) pass, and stays open when one fails.

Install commands:

```sh
brew install brokspace/brok/brok
brew install brokspace/brok/brok-agent
```

The formulae use upstream standalone executables, not source builds. Linux x86_64 requires glibc 2.31 or newer; Linux ARM64 requires glibc 2.39 or newer. The Linux ARM64 binary is built plainly and uses the system libstdc++ and OpenSSL 3 (the `.deb` declares them); the x86_64 binary has neither dependency.

## APT repository

The APT publisher runs from `.github/workflows/publish-apt.yml`, called by **Publish packages** or by hand. It selects the latest stable release from each Rust repository and requires `.deb` artifacts from both.

One-time setup:

1. Run `scripts/apt-signing-setup.sh` as a maintainer with admin rights. It generates a dedicated Ed25519 signing key in a throwaway GPG home, stores it as the `APT_GPG_PRIVATE_KEY` secret and its fingerprint as the `APT_GPG_KEY_ID` variable without printing the key, and deletes the local copy. The key has no passphrase (the secret is the protection) and expires in 3 years; refusing to run when the secret exists avoids an accidental rotation. To use a passphrase-protected key instead, create it yourself and set `APT_GPG_PRIVATE_KEY`, `APT_GPG_PASSPHRASE` and `APT_GPG_KEY_ID` by hand.
2. (Covered by step 1.)
3. (Covered by step 1.)
4. Configure repository Settings → Pages to use GitHub Actions.
5. Configure the DNS CNAME `apt` to `brokspace.github.io`, set the Pages custom domain to `apt.brokspace.org`, and enable HTTPS when available.

It needs the latest stable release of both programs to contain `.deb` files. It creates `Packages` indexes for `amd64` and `arm64`, signs `InRelease` and `Release.gpg`, exports the public key and deploys the static repository to Pages. The private key remains in GitHub Actions secrets and is not deployed.

Client setup:

```sh
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://apt.brokspace.org/brokspace-archive-keyring.asc \
  | sudo gpg --dearmor -o /etc/apt/keyrings/brokspace.gpg
echo "deb [arch=amd64,arm64 signed-by=/etc/apt/keyrings/brokspace.gpg] https://apt.brokspace.org stable main" \
  | sudo tee /etc/apt/sources.list.d/brokspace.list
sudo apt update
sudo apt install brok brok-agent
```

## Visual Studio Marketplace

Register or verify publisher ID `brokspace` at https://marketplace.visualstudio.com/manage/publishers/.

Create a Marketplace Trusted Publishing policy with:

- Repository owner: `brokspace`
- Repository: `vscode`
- Workflow: `release.yml`
- GitHub Actions environment: `marketplace-production`

Create the `marketplace-production` environment in `brokspace/vscode`. The release workflow grants `id-token: write` only to its release job and invokes `@vscode/vsce` with `publish --oidc`; no `VSCE_PAT` is needed. The workflow uses `@vscode/vsce@4.0.2`, which supports Trusted Publishing.

Official guidance: https://code.visualstudio.com/api/working-with-extensions/publishing-extension

## What a `brok` release is built from

| Input | Pinned by |
|---|---|
| Source | The tag |
| Crates, `brok-sdk` included | `Cargo.lock` (`cargo build --locked`), with `brok-sdk` as published on crates.io |
| Rust | `RUST_TOOLCHAIN` in `release.yml` |
| Actions | Commit ids in `release.yml` |
| ONNX Runtime | The version and checksum in the `ort-sys` crate |

The runner images, the Ubuntu 20.04 packages and the C compilers are not pinned, so two builds of one tag need not be identical byte for byte. The build provenance of each file says which run made it.

Because releases use the published `brok-sdk`, a change in `brok` that needs a new SDK can merge only after that SDK version is on crates.io and `Cargo.lock` names it: CI's `ubuntu-latest (default)` job checks this with `cargo check --locked` outside the polyrepo patch.

**Dry run.** A pull request that changes `release.yml` or one of its scripts runs the Release workflow too: every platform is built and packaged, and nothing is uploaded, attested or published. It can also be started by hand (`gh workflow run release.yml --ref <branch>`).

**Third-party notices.** `python3 -I scripts/third-party-notices.py --out THIRD-PARTY-NOTICES.txt` lists the crates linked into the release binaries with their license texts, where to get the source of the MPL-2.0 ones, and the notices of ONNX Runtime and OpenSSL. The release attaches the file and puts it in the `.deb` (`/usr/share/doc/brok/`). CI runs the script on every change and fails on a license that is not accepted in it, a crate with no license text, or a new ONNX Runtime version: update `ORT_VERSION`, `ORT_COMMIT` and the hashes in the script together. Homebrew and the install scripts download only the binary; the notices are on the release page.

## Release runbook

### CLI

1. Update the workspace and crate versions, internal version constraints, and `CHANGELOG.md`.
2. Run the full CI and promote the intended changes to the release branch.
3. Push a tag matching the workspace version, such as `v0.4.2`.
4. Verify the GitHub Release has binaries, checksum sidecars, Linux `.deb` files and `THIRD-PARTY-NOTICES.txt`. The crates.io workflow runs independently for the same tag.
5. Review and merge the `ci(review): pin brok vX.Y.Z` PR into `staging`. The Release workflow's `bump-review-pin` job opens it after a stable release: it hashes the published `brok-linux-x86_64` (after `gh attestation verify`, not from the `.sha256` sidecar) and updates `BROK_VERSION` and `BROK_SHA256` in every workflow that pins them ([github-workflow.md](pr-intelligence/github-workflow.md)). It uses the brokspace-bot app token so CI runs; without the bot secrets it opens the PR with `GITHUB_TOKEN`, and CI starts only after you close and reopen it.

### Agent

1. Update `Cargo.toml`, `Cargo.lock`, shard manifest metadata and `CHANGELOG.md` as appropriate.
2. Run CI and promote the release changes.
3. Push the matching agent tag, such as `v0.2.2`.
4. Verify the release assets and the automatic `shard.json` binary pinning update. The crates.io workflow runs independently for the same tag.

### Homebrew and APT

**Publish packages** (`.github/workflows/publish-packages.yml`) runs after every `brok` release, and every six hours so that a `brok-agent` release is picked up. It compares the latest releases with the APT index and the tap (`scripts/packages_due.py`) and publishes what is behind. No approval is asked: publishing a release publishes its packages. To hold them back, disable that workflow before releasing.

1. After a release, check that the tap pull request merged and the workflow is green.
2. Verify `InRelease` and the public key are reachable over HTTPS.
3. Test installation and upgrades on clean Ubuntu/Debian `amd64` and `arm64` environments.

### VS Code

1. Update `package.json`, `CHANGELOG.md`, localized strings and README as needed.
2. Run lint, typecheck, localization validation, build and VSIX packaging.
3. Push a tag matching the extension version, e.g. `v0.1.1`.
4. Verify Marketplace OIDC publishing succeeds and the VSIX is attached to the GitHub Release.

## Security and compatibility

- Protect stable branches and release tags; only trusted maintainers should be able to create `v*` tags.
- Use GitHub environment approval rules for `crates-io`, `marketplace-production`, and `github-pages` as appropriate.
- Keep APT private signing material and the Homebrew tap write token in Actions secrets only.
- Verify Linux glibc symbol checks in the release jobs; the configured Debian package floors are conservative compatibility limits.
- Test package upgrades before publishing a production release. APT currently indexes the latest stable release per crate stream, while historical `.deb` files remain on GitHub Releases.
