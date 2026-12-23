# Shards

Shards are small programs that react to workspace events. Each one is a
separate process connected to the `brok run` event bus, restricted to the
topics its manifest declares.

New to shards? Follow [Write your first shard](shard-tutorial.md), a complete
example from an empty folder to a running shard. This page is the reference; the
[brok-shard-template](https://github.com/brokspace/brok-shard-template)
repository is the quickest starting point.

## Shards made by Brokspace

| Shard | What it does |
|---|---|
| [brok-agent](https://github.com/brokspace/brok-agent) | The default system shard: tracks changes, reviews them and answers `brok ask`. |
| [brok-obsidian](https://github.com/brokspace/brok-obsidian) | Mirrors a remote Obsidian vault into a read-only copy you can search (not released yet). |
| [brok-fde](https://github.com/brokspace/brok-fde) | A skill shard for Forward Deployed Engineers: client discovery, contract drift and security review drafts. Install: `brok shard install https://github.com/brokspace/brok-fde` |
| [brok-dock](https://github.com/brokspace/brok-dock) | A skill shard that maps, and starts, the local infrastructure of your repositories with dock-local. Install: `brok shard install https://github.com/brokspace/brok-dock` |
| [brok-api-watch](https://github.com/brokspace/brok-api-watch) | Warns which Meta Workspace members an API change may affect (brok 0.19 or newer). |
| [brok-shard-template](https://github.com/brokspace/brok-shard-template) | The example to copy: reports `TODO`, `FIXME` and `HACK` markers. |

## Lifecycle

```sh
brok shard new my-shard                  # project from brok-shard-template
brok shard new my-skills --skills-only   # a skill shard: shard.json + skills/
brok shard templates                     # the templates --template takes, with their versions
brok shard install ./my-shard            # local directory (development)
brok shard install ./my-shard --force    # reinstall the same version after a change
brok shard install https://github.com/acme/brok-license-check --tag v1.0.0
brok start                               # starts every enabled shard (or `brok restart`)
brok bus tail 'license:*'                # watch what it publishes
brok shard remove brok-license-check
```

`brok shard new` asks, in a terminal, for one line saying what the shard does (`--description` gives it up front) and
then checks what it created, without running anything from it: `shard.json` matches the manifest schema, the
`description` is not empty or the default one, and the skills it ships are [valid](skills.md#checks-after-an-import).
A failed check names the next step and ends with a non-zero exit status; the files stay, ready to edit. Without a
terminal, pass `--description`. `--json` prints `{name, dir, validation: {ok, checks: [{id, ok, detail,
next_step?}]}}`.

### Templates

`brok shard new --template <id>` picks a versioned template; `brok shard templates [--json]` lists them. Without
`--template`, nothing changes: `rust` clones brok-shard-template and `--skills-only` is the `skills` template (both are
golden-tested to stay byte-identical).

| Template | Writes |
| --- | --- |
| `rust` (default) | the brok-shard-template project, without its language variants (needs git and the network) |
| `skills` | `shard.json`, `README.md` and `skills/example/` |
| `rust-minimal` | the smallest Rust shard on `brok-sdk`: one `handle` function, a typed payload per published topic, a unit test and a test that `shard.json` matches `Cargo.toml` |
| `contexts` | `shard.json` with `contexts`, `README.md` and the pocket `contexts/example/` with its `pocket.json` (same as `--contexts-only`, see [Context shards](#context-shards)) |

`rust-minimal` is rendered offline by brok itself, the same bytes on every run, from named slots only:
`--description` (required), `--subscribe <pattern>` (repeatable, default `file:changed`) and `--publish <topic>`
(repeatable). It asks for no permissions (no filesystem, network or process access) unless you name them:
`--read <path>` and `--write <path>` (workspace-relative, repeatable), `--network`, `--process <program>` and
`--env <VAR>` (repeatable; one `PREFIX_*` or `*_SUFFIX` wildcard allowed). Broad grants are refused: `.`, `*`, absolute
paths, `..`, `~`, program paths and `*` alone; write those in `shard.json` by hand if a shard really needs them. `--dry-run` prints the files instead of writing them (`--json`: `{name, template, files: [{path,
content}]}`). No LLM is involved; if you let a coding agent fill in `handle`, the rest stays as generated.

To trigger your shard by hand, publish the event it listens to:
`brok bus emit file:changed '{"changed":["src/main.rs"],"deleted":[]}'`.
Windows PowerShell 5.1 drops the inner double quotes when it calls a
program, so escape them there: `'{\"changed\":[\"src/main.rs\"],\"deleted\":[]}'`
(PowerShell 7 and other shells need no escaping).

Installing:

1. clones the repository (`--depth 1`, optional `--tag`) or uses the local directory;
2. validates `shard.json` and the `brok` version requirement;
3. **shows the requested capabilities, and the runtime that runs the shard if it declares one, and asks for consent**
   (`--yes` to skip in scripts);
4. obtains the executable (or the script, with a [`runtime`](#scripts-and-runtimes)), in order of preference:
   - a release asset for this platform, verified against its SHA-256;
   - the manifest's `build.command`, run in the repository;
   - an `entrypoint` already present in the repository;
5. moves it into `shards/<name>/` of the workspace state (`~/.brokspace/workspaces/<id>/`) and records the source, commit and
   binary hash in `shards.lock`.

Disable a shard without removing it in `brok.yml`:

```yaml
shards:
  brok-license-check:
    enabled: false
```

## Install scope

A shard is installed in the workspace by default (`~/.brokspace/workspaces/<id>/shards/`, with its own
`shards.lock`). `--global` installs it once for the user, in `~/.brokspace/shards/` (`$BROKSPACE_HOME/shards/`),
with a `shards.lock` of its own that follows the same version rules (ADR 0033):

```sh
brok shard install acme/notes-skills --global   # every workspace sees it
brok shard list                                 # SCOPE column: workspace or global
brok shard update --global                      # also: verify --global, remove <name> --global
```

| Type | Workspace (default) | Global (`--global`) |
|---|---|---|
| Agent Skills | yes | yes |
| Agent Profile | yes | yes |
| Agent Tools (a process) | yes | yes; it starts only in workspaces that approved it (`brok trust`, or the install itself in the workspace it ran in) |
| Pocket Context | yes | **never**: refused before anything is copied (ADR 0045) |

- A workspace sees the global shards unless it is [isolated](memory.md#isolated-workspaces) or sets `workspace.global_shards: false`.
- A workspace shard of the same name wins over the global one.
- Global shards are read-only for a workspace: `brok shard remove` without `--global` touches only the workspace.

## Brokspace Hub

Brokspace Hub (the Hub) is the catalog of what extends Brokspace: an index with the evidence the Hub has about each
package. `brok shard search`, `info`, `install`, `update`, `verify`, `submit` and `publish` (and `brok hub`, below) talk to it.

**The Hub is a Beta version.** Expect changes: listings, categories, labels and trust signals can change, packages may
be re-categorised or removed, and there is no stability promise yet. Published versions stay immutable. The catalog is
still being filled, so expect few packages for now. The default address is `https://hub.brokspace.org/api/v1`;
`--hub <url>` or `BROK_HUB_URL` points brok at another Hub. Everything below is about the client; installing from a git
repository or a folder works as before.

The Hub has two areas:

| Area | Type (stored value) | What it is |
|---|---|---|
| Shards | **Agent Skills** (`skill`) | Skill packages or bundles that work with Brokspace along a workflow the package defines. A single skill can be published too, and used from [Quick Skills](skills.md) in the Brokspace apps, including the VS Code and VSX extensions. |
| Shards | **Agent Profile** (`agent`) | The agent's identity, tone and expertise, or a complete package that defines who the agent is and what it can do. |
| Shards | **Agent Tools** (`shard`) | Tools and programs integrated into Brokspace to work with the agents in the workspace, for example [brok-agent](https://github.com/brokspace/brok-agent) and [brok-api-watch](https://github.com/brokspace/brok-api-watch). |
| Shards | **Pocket Context** (`context`) | Small, curated contexts installed in one workspace, read into its search and Context Packs ([context shards](#context-shards)). brok sends and reads this type; the Hub shows it as coming soon until it accepts publishing it. |
| Integrations | **Connectors** (`integration`) | One-click access to official remote MCP servers such as Notion, Linear and Stripe, with no local installation, integrated with the workspace through Brokspace. |

The stored values (`skill`, `agent`, `shard`, `context`, `integration`) are what the `--type` filter of `brok shard search` and the
API use; the names in the first column are what the Hub shows. Packages are also filed in categories, 18 in all (development, quality, security, devops, observability, databases, data-ai, web-research, browser-automation,
web-scraping, knowledge, memory-rag, productivity, project-management, communication, source-control, files-storage and
other).

**Who needs to sign in.** Browsing, searching, installing and using a package need no login: `brok shard search`, `info`
and `install` send no credentials. Listing a public GitHub repository as a Community package needs no login either:
`brok shard submit <github-url>` sends the repository address and nothing else ([Publishing](#publishing)). Login is for
developers who publish from an account (see [Signing in](#signing-in-brok-hub)). While the Hub is in Beta, publishing
accounts can be limited to invited developers.

**Not available yet.** One-click install from the Hub's pages is planned ([ADR 0041](adr/0041-one-click-install-deep-link-and-editor-consent.md)):
brok's part exists ([below](#one-click-install-the-editor-protocol---consent-stdio)), the Hub's button and the editor
extension's link handler have not shipped. Today you install with the command below.

```sh
brok shard search lint --type shard           # packages, with the trust words the Hub has evidence for
brok shard info acme/license-check            # versions, verdict, evidence, where the artifact is
brok shard install acme/license-check         # newest version; acme/license-check@1.2.0 for one
brok shard update                             # every shard installed from the Hub (--check only lists)
brok shard verify --online                    # files against shards.lock, and the Hub's current verdict
brok shard submit https://github.com/acme/license-check --wait   # list a public repository, no account (Community)
brok shard publish ./my-shard --namespace acme --source github:acme/license-check --new   # as a signed-in publisher, first version
brok shard versions acme/license-check        # every version, newest first (--json)
```

`brok shard` is the canonical name. `brok hub search | info | install | add | update | verify | publish | submit | versions` are
aliases that run the command of the same name (`add` is `install`), with the same flags, output and exit codes.

**What install does.** The Hub does not host files: a version lists where its artifact is and the SHA-256 it must have.
brok refuses a package or version that is suspended, delisted or blocked, and a `deny` verdict, whatever flag you pass,
before it downloads anything. A **quarantined** package or version is refused too, unless you accept the risk on purpose
with `--allow-quarantined` ([below](#quarantined-packages)). A `warn` verdict means a signal is missing ("not verified", never "safe"):
it needs `--allow-unverified`, and the lock remembers you did (for a quarantined version in a terminal, the one typed confirmation covers it). It then downloads the artifact (without sending your
token), refuses it unless its digest is the listed one, reads it as a `.tar.gz` or a `.zip` (told apart by the first bytes, not
by the name) that can hold only plain files (no links, devices, encrypted entries or paths that leave the folder, size
and file count limits, no zip bomb: entries that share bytes are refused), and shows the permissions together with the verdict,
the evidence, the artifact digest and what the system enforces, before it asks. It never runs `postinstall` or package
scripts, and it does not run the `build` command of a package that has no program for your platform unless you pass
`--allow-build`. A package cannot replace brok's system agent, or a shard installed from elsewhere (without `--force`),
and its `shard.json` must be named like the package.

**Who published it.** The install report and `brok shard info` always say whether the Hub lists the publisher's
namespace as verified, trusted and official (`publisher: acme (verified, not trusted, not official) on the Hub`; a field
the Hub leaves out counts as "not"), and the report adds a line when this is the first package of that namespace
installed from the Hub in this workspace. This is the Hub's word about who published the package, not a claim that the
package is safe, and it changes nothing about what is allowed: the rule for other registries below is the same.

**Pinning a version (`--expect-digest`).** `brok shard install acme/license-check@1.2.0 --expect-digest sha256:<hex>`
installs only if the Hub's **version digest** for that exact version is the one you give. brok compares it before it
downloads anything and again at the second lookup that every install makes, and stops with both digests if they differ
(exit 1, nothing installed). The approval report then says `pinned`, and the activity log records `pinned: true`. It
needs a Hub package with a version (`@1.2.0`, not `latest`) and the digest in the Hub's spelling (`sha256:` and 64 lower
case hex digits); anything else is a usage error (exit 2). It proves that the Hub still lists what you saw, not that the
publisher or the Hub is honest: the digest and the verdict come from the same Hub. It is not a flag of `update`.

**Quarantined packages.** Hub moderators can quarantine a package or one version while they review it. A quarantined
version stays listed, with a warning on its page, and the Hub's verdict for it is `deny` with the reason `quarantined`. It
means "under review, not found safe". It does not mean the package is malicious, and it does not mean it is safe.

- Without a flag, `brok shard install` refuses it before any download, and says in plain words what to do next: in a
  terminal, the command with `--allow-quarantined`; from a script, **one line with exactly the flags it needs** (for
  example `brok shard install acme/license-check@1.2.0 --yes --allow-quarantined`, plus `--allow-unverified` when the
  version also has a `warn`), ready to copy. `--yes`, `--allow-unverified` and `--force` alone never install it.
- **In a terminal it is one guided confirmation.** `brok shard install acme/license-check@1.2.0 --allow-quarantined`
  shows the quarantine explanation and the Hub's reasons, then the `warn` reasons that are left (a missing signal, no
  analysis, and so on) **in the same block**, and asks you **once** to type the package name (`acme/license-check`);
  anything else cancels. That answer acknowledges the quarantine **and** the listed `warn` reasons; there is no second flag
  to discover. The usual permission prompt follows, default no.
- **From a script** there is no question, so both approvals stay written out: `--yes --allow-quarantined` for the
  quarantine and, when the version has a `warn`, `--allow-unverified` as well. `--yes` alone never installs a
  quarantined package, and `--allow-quarantined` alone with `--yes` does not accept the warnings: the refusal names the
  missing flag. A script that writes both words is readable in review.
- It opens the quarantine, and the `warn` reasons listed beside it, and **nothing else**. A blocked version, a suspended
  or delisted package, and a `deny` for any other reason (for example an official package without its signature, no
  source, or a changed digest) stay refused, with or without the typed answer. The typed answer does not cover the `warn`
  of a package that is not quarantined, and the permission widening of an update still needs its own approval.
- It is for the terminal. `--consent-stdio` (editors) together with `--allow-quarantined` is a usage error, a
  quarantined version in the editor flow ends in the error `moderated`, `brok shard update` never installs one, and a
  one-click link never carries it.
- `shards.lock` records `quarantined_acknowledged` (UTC time) next to the verdict, which stays `deny` with its reasons, so
  the record is not made to look clean. When `warn` reasons were acknowledged with it (by the typed answer or by
  `--allow-unverified`), `accepted_unverified` is `true` as well: both acknowledgements are in the lock, and the reasons
  stay listed. `brok shard info` says it, `brok shard verify` notes it, and `brok shard verify
  --online` reports a **problem** while the Hub still lists the version as quarantined. The activity log of the install
  has the same field.

The decision is in [ADR 0042](adr/0042-quarantined-packages-need-an-explicit-acknowledgement.md). Whether this flag exists
in your brok depends on its version: an older brok answers it with a usage error (exit 2) and installs nothing.

**Packages from other registries.** A version can list its artifact at npm, crates.io, PyPI, Maven Central or the Go
module proxy instead of a GitHub release. brok installs such a package only when the Hub lists its publisher as
**verified and trusted** (`brok shard info` shows both). Otherwise it refuses before downloading anything and says so;
`--allow-unverified` does not change that, because it answers a different question (a missing signal on a package, not
whose package it is). The one way to lower the rule is to name the publisher in `brok.yml`, which is shown with a
warning when you approve and is recorded in `shards.lock`:

```yaml
hub:
  allow_unverified_publishers: [acme]   # namespaces, no wildcard; empty by default
```

Brokspace does not audit what strangers put on those registries: the rule says whose packages it will deliver. Everything
else still applies (the digest and the lock, attestations where you ask for them, the capabilities you approve, the
sandbox, `brok trust`, no `postinstall`, `setup.py` or build hook). The reasoning is in
[ADR 0038](adr/0038-third-party-registries-need-verified-and-trusted-publishers.md).

**What a verdict is.** It says which published rules the recorded evidence meets. It is not a claim that the package is
safe, and the checker's `passed` means its rules found nothing. brok applies the public `hub-policy` ruleset to the Hub's
evidence itself: a verdict it would deny that the Hub allowed is refused. Signatures and provenance are shown as "not
verified" unless you ask brok to verify them (below): what the Hub says about signatures is never taken as verified.

**Verifying the signature and provenance (opt-in).** `--attestation FILE` verifies a Sigstore bundle you hold against the
artifact, `--verify-attestation` reads the artifact's attestations from GitHub's public API first (a network read; nothing
is fetched otherwise) and `--require-attestation` refuses the install unless one verified. Verification is offline, with
the Sigstore public-good trust root compiled into brok (`--trusted-root FILE` pins another): the certificate chain, the
transparency log entry, the signature, the artifact digest, the repository (`--attestation-repository owner/repo` for an
npm package) and, when the Hub has one, the commit. A signature says who signed it and provenance where it was built,
not that it is safe. See [ADR 0034](adr/0034-local-verification-of-hub-attestations.md).

```sh
brok shard install acme/license-check --verify-attestation --require-attestation
brok shard install acme/license-check --attestation ./artifact.sigstore.json
```

**Updates and permissions.** `brok shard update` asks the Hub the package came from. A version that asks for more than the
one you approved (a new path, network, a program, a topic) is listed with a warning, and `--yes` does not approve it:
run the update in a terminal, or pass `--accept-permission-changes`.

**`shards.lock`.** A Hub install adds a record to the entry: Hub, artifact digest, tree hash of the download and of the
installed folder, the permissions you read, what the system enforced (`enforced`, `not_enforced`, `unsupported`, or
`declared` when it limits only part of it), the verdict, the source commit, the checker version and result, the `brok`
range the shard asks for and the version that installed it, the signature and provenance result of your local
verification (`not checked` when you did not ask) and the verdict brok reproduced, and `quarantined_acknowledged` when you installed a quarantined version on purpose. The lock is `version: 2` only while it holds such a record;
older versions of brok refuse it instead of dropping the records ([ADR 0033](adr/0033-shard-hub-client-and-lock-version-2.md)).

### Install counts and votes

After a verified install from the Hub, `brok shard install` (and `brok shard update`) tells that Hub, so it can count
installs: `POST .../versions/X.Y.Z/installs` with the exact version and `{"client": "cli"}` (`editor` for a one-click
install through `--consent-stdio`). Nothing else is sent: no token, account, device or install identifier. It is best
effort: a Hub that is slow (5 s) or down never fails the install, and brok says in one line that it was not reported.
It is never sent to a Hub named by `hub.url` in `brok.yml` (a repository does not choose where brok reports, the same
rule as one-click installs, [ADR 0041](adr/0041-one-click-install-deep-link-and-editor-consent.md)).

The Hub answers with a receipt that allows one vote on that version for 180 days. brok keeps it in this machine's secret
store (keyring or encrypted file), never in `shards.lock` or the activity log, and sends it only in the body of a vote:

```console
$ brok shard vote acme/demo-shard@1.0.0 up     # or down, or none to take the vote back
```

To turn the reports off for yourself, in every workspace:

```console
$ brok hub reports off      # kept in your user configuration; `on` undoes it, `brok hub reports` shows the setting
```

For one shell or CI job, set `BROK_HUB_REPORT_INSTALLS=0`. For everyone who uses a workspace, in its `brok.yml`:

```yaml
hub:
  report_installs: false
```

Any of the three set to off wins: `report_installs: true` in a repository's `brok.yml` cannot turn on what you turned
off, and `brok hub reports on` cannot turn on what the environment or `brok.yml` turned off (`brok hub reports` says
which one did, `--json` gives `offBy`: `env`, `user` or `brok.yml`). A one-click install from the editor follows the
same settings.

What the Hub keeps and shows (counts only, nothing that names a person) is in the Hub's ADR 0025 and its Privacy page.

### Publishing

There are two ways in. They differ in who you are on the Hub, not in how strictly the package is checked.

| | `brok shard submit <github-url>` | `brok shard publish` |
|---|---|---|
| Account, `brok hub login`, token | **None.** It never reads or sends `BROK_HUB_TOKEN` or a stored token | **Required**, a token with the `publish` scope for your publisher |
| What you give | The address of a public repository on github.com | The shard folder, your namespace and where the artifact is |
| Who reads the repository | The Hub, itself, from GitHub | You send the manifest; the Hub resolves the artifact |
| Result | A **Community** package: listed, not verified, not trusted, not official | A package of your publisher, with the publisher's labels (verified, trusted or official only when the Hub granted them) |
| Sources | A GitHub release of the repository | `github:`, `npm:`, `crates:`, `pypi:`, `maven:` or `go:` (outside GitHub an install needs a publisher the Hub lists as verified and trusted) |
| `--dry-run` | Checks the address, prints what would be sent, sends nothing | Prints what would be sent, needs no token, sends nothing; with `--new` the Hub runs every check and creates nothing (needs the token) |

A Community listing says the repository passed the automated checks. It does not say who you are, that the code was
reviewed or that it is safe, and installing it still shows the permissions and asks (see [What install does](#brokspace-hub)).

**Submit a public repository (no login).**

```sh
brok shard submit https://github.com/acme/license-check          # prints the public status page and what to do next
brok shard submit https://github.com/acme/license-check --wait   # poll until it is listed or the Hub says why not
brok shard submit https://github.com/acme/license-check --dry-run   # only check the address
brok shard submit https://github.com/acme/license-check --json   # the Hub's record, schema 1, for scripts
```

The repository needs the `brokspace-shard` or `brokspace-skill` topic (the opt-in), a `shard.json` (or a `SKILL.md`)
and a GitHub release with one `.tar.gz` asset. The Hub fetches and checks them; nothing from the repository is run.
Only `https://github.com/<owner>/<repository>` is accepted (a trailing `/` or `.git` is dropped): other hosts, ports,
credentials, queries, fragments and extra path parts are refused by brok before anything is sent, with the Hub's
reason code (`url_host`, `url_path`, ...), exit code 2.

- **The output** is the public status page (`<hub site>/publish/status/<id>`, open to anyone), the state in words
  (queued, being checked, listed, not listed), the reason code with a sentence when it failed, and the Hub's exact next
  step, with the commands it says are safe to paste. Text that came from GitHub is escaped before it is printed.
- **`--wait`** asks again with a growing pause (2 seconds, at most 15) until the Hub is done. `--timeout SECONDS`
  (default 300) ends the wait; the submission keeps going on the Hub, and the message says where to look. Ctrl-C stops
  waiting, never the submission. Exit codes: `0` queued, or listed with `--wait`; `1` the Hub says it cannot list the
  repository (the reason and next step are printed), the wait timed out, or the Hub could not be asked; `2` a usage
  error such as an address that is not a canonical GitHub repository.
- **Submitting the same repository again** returns its record: a failed one is re-queued after a minute, a published
  one is refreshed after ten minutes. Fix the topic, manifest or release, then run the command again.
- **Limits** the Hub applies: a few submissions a minute and an hour per address (the message says how long to wait),
  and a cap on the queue (`submissions_busy`).
- **`--hub URL`**, `BROK_HUB_URL` and `hub.url` in `brok.yml` choose the Hub as for the other commands. A Hub that comes
  from `brok.yml` is named on stderr before anything is sent. Nothing secret can travel there, because nothing secret is
  ever sent: the request carries the repository address only, with no `Authorization` header, whatever is in your
  environment or keyring.
- **A Hub that answers `404`** does not take community submissions (the feature is off there, or it is older). The
  message says so and points to `brok shard publish`. `brok hub status` tells you in advance (`Community:` line and
  `community_submissions` in `--json`).
- `brok hub submit` is an alias of `brok shard submit`.

**Publish from an account (`brok shard publish`).** Needs you signed in ([below](#signing-in-brok-hub)) with a token that
has the `publish` scope. Use it when you publish as a publisher the Hub knows (it may become verified, trusted or
official through the Hub's own process, never through this command), when the artifact is not a GitHub release, or in
CI with `BROK_HUB_TOKEN`. On the Hub's website the publish wizard (`/publish`) walks you through type, source, details,
checks and the first version, and `/how-to-publish` explains the flow and shows a release workflow to copy; the
commands do the same from a terminal. It sends the Hub where your artifact is (`github:owner/repo` release,
`npm:package`, `crates:name`, `pypi:name`, `maven:group:artifact` or `go:module`) and your manifest; the Hub resolves
and checks the artifact itself. `--dry-run` prints what would be sent and needs no token. Without a token it stops
with the way to get one and the pointer to `submit`.

**The first version of a new package (`--new`).** A package the Hub does not know yet is created and gets its first
version in one all-or-nothing step: if a check fails, nothing is created. Without `--new`, a publish to a package that
does not exist fails with `not_found` and a hint to run the same command again with `--new`.

```sh
brok shard publish ./my-shard --namespace acme --source github:acme/my-shard --new --dry-run   # the Hub's checks only
brok shard publish ./my-shard --namespace acme --source github:acme/my-shard --new             # checks, terms, publish
brok shard publish ./my-shard --namespace acme --source github:acme/my-shard --new --yes --accept-terms   # CI
```

- The name, description, license and type come from `shard.json` (the type is `shard` when it runs a process, `context`
  for a contexts-only shard, `skill` otherwise). `--type shard|skill|agent|context|integration` and `--license SPDX`
  override them; `--category SLUG` (repeatable, at most 3) suggests categories, which the Hub's staff approve.
- brok first asks the Hub to check everything (`POST /publishers/{namespace}/packages/validate`: name, type,
  categories, license, repository, release, connector descriptor, permissions, version) and prints each check in words
  (`Release: FAILED, release not found (tag v1.0.0)`). Any failed check stops it. `--dry-run` stops there.
- Then you accept the three terms: the Hub is in Beta and may change or remove the listing; a published version cannot
  be replaced; you have the right to publish it under its license. brok asks for each one, or `--accept-terms` accepts
  all three. **`--yes` does not accept them**: it only skips the final confirmation, so a script needs both.
- Warnings (a suggested category, a flagged tool) are shown; publishing after them tells the Hub you reviewed them.
- `--create` is kept as another name for `--new`.

Decision record: [ADR 0043](adr/0043-community-submission-from-the-cli.md).

### One-click install: the editor protocol (`--consent-stdio`)

**What exists and what does not.** brok's part of one-click install is built: `--expect-digest` (above) and
`--consent-stdio` (below). The Hub's "Open in VS Code" button and the extension's link handler have not shipped, and
brok has no URL handler of its own: a link opens a screen in an app, never an install. The contract (links, consent
rules, protocol) is [ADR 0041](adr/0041-one-click-install-deep-link-and-editor-consent.md).

**What a link may and may not carry.** A link names one published version: `package` (`namespace/name`), an exact
`version`, its version `digest` and an optional `type` hint, and nothing else. Unknown keys make it invalid. It never
carries a token, a path, a command or flag (`--yes`, `--force`, `--allow-unverified`, ...), a Hub or artifact URL, a
verdict or an "approved" marker, and never `latest`. The Hub is always the one brok is configured to use. The full
grammar and test vectors are in the ADR.

**What an editor shows, and what a digest pin means.** The editor starts `brok shard install namespace/name@X.Y.Z
--expect-digest sha256:<hex> --consent-stdio` and shows a consent screen from brok's `consent` event: who published it,
the verdict and evidence, the permissions, what an update adds, the digests and what the system enforces. Nothing
installs without a click on that screen, `deny` has no override, an unverified (`warn`) version and a widening of the
permissions each need their own button, and Cancel is the default. The pin proves that the Hub still lists the version
the page showed. It does not prove that the publisher or the Hub is honest: the digest and the verdict come from the same
Hub, and "verified" and "official" are the Hub's word about a publisher, not a claim that the package is safe. On macOS
and Windows the permissions are shown for consent and not enforced ([ADR 0037](adr/0037-macos-and-windows-stay-unsupported-for-now.md)).

**The machine interface (schema 1).** `brok shard install <source> --consent-stdio` works for every source (Hub, git,
folder). It is a usage error (exit code 2, nothing on stdout) together with `--yes`, `--force`, `--allow-unverified`,
`--allow-quarantined`, `--allow-build` or `--accept-permission-changes`: the person decides those in the answer, so no
flag can (a quarantined version is not one of them: it is refused here, [above](#quarantined-packages)). It needs no
terminal. Apart from where consent is asked, the install is the same one: the same gates, limits, hashes and
`shards.lock`, and `warn` and `deny` mean the same.

- **Streams.** stdout carries only events, one JSON object per line (UTF-8, `\n`, flushed after each line). stderr is free
  text and not part of the contract. brok reads stdin only after it wrote `consent`: one line of at most 4096 bytes.
  Every string that came from outside (manifest, Hub, report) has control and bidirectional override characters removed
  and is cut at 4096 characters. A client ignores unknown events and unknown fields; a breaking change bumps `schema`.
- **Sequence.** `start`, any number of `progress`, at most one `consent`, then exactly one of `installed` or `error`, then
  the process exits (0 after `installed`, 1 after `error`). brok writes `consent` only after every refusal it can make
  without the person: the gates, the digest pin, the download, the SHA-256 and tree hash, the second Hub lookup, the
  reproduced verdict, an existing install, the build plan. Until the answer nothing is written outside the staging
  folder, which is removed on every exit path. A client that closes stdin or kills brok before answering installs
  nothing.
- **The answer.** One line on stdin: `{"event":"decision","id":ID,"approve":true,"allowUnverified":bool,"acceptPermissionChanges":bool}`.
  brok installs only if it is a JSON object with this `event` and the `id` of the `consent`, `approve` is exactly `true`,
  and every entry of `needs` has its flag exactly `true` (a flag that is not needed is ignored). Anything else is a
  decline, `error` with code `declined`: invalid JSON, a wrong `id`, `approve: false`, a second line (one that arrives
  with the first), a line over 4096 bytes, end of input, or no answer within 600 seconds.
  `BROK_CONSENT_STDIO_TIMEOUT_SECS` can only shorten that time (for tests).
- **Hub address.** If the Hub address comes from `hub.url` in `brok.yml` (a file in the repository), brok writes `start`,
  then `error` with code `hub_not_default`, before any request. The default Hub, `BROK_HUB_URL` and `--hub` are accepted
  and reported in `consent.hub.urlSource` as `default`, `env` and `flag`. To install from a Hub that a repository
  chose, use the terminal command, which shows the address and asks there.
- **Approvals.** In this mode a `warn` verdict (the Hub's, or brok's own stricter one) and an update that asks for more
  than the version you approved do not stop the install up front. They are listed in `needs` (`allow_unverified`, then
  `accept_permission_changes`) and the answer carries the choice. `shards.lock` records them as it does for
  `--allow-unverified`, and the activity log records the approval as `consent-stdio`. `deny`, moderation, an unknown
  decision, a downgrade or the same version, another source, a package that needs `--allow-build` (Hub packages only; a
  git or folder shard that builds shows its build command in `display`) and the rest are errors with no `consent`.

`start`, `progress` and the terminal events:

| Event | Fields |
|---|---|
| `start` | `schema` (1), `brok` (its version) |
| `progress` | `message` |
| `installed` | `package` (`namespace/name`, or the git URL or folder), `name`, `version`, `restartRequired`; for a Hub install also `canVote` (true when the install was reported and a voting receipt kept, see [Install counts and votes](#install-counts-and-votes)) |
| `error` | `code`, `message` (a client shows the message and treats an unknown code as `failed`) |

Error codes: `digest_mismatch`, `not_found`, `moderated`, `deny`, `publisher_not_allowed`
([ADR 0038](adr/0038-third-party-registries-need-verified-and-trusted-publishers.md)), `already_installed`,
`other_source`, `build_needed`, `declined`, `hub_unreachable`, `hub_not_default`, `artifact_rejected` (SHA-256, tree
hash, limits or attestation) and `failed` (anything else, including a Hub decision this brok does not know).

`consent` fields:

| Field | Type | Meaning |
|---|---|---|
| `id` | string, 32 hex | random per request; the answer must carry it |
| `source` | object | `{kind:"hub",package,version}`, `{kind:"git",url}` or `{kind:"path",path}` |
| `shard` | object | `name`, `version`, `description`, `repository` (strings or null) from `shard.json`: the publisher's text |
| `hub` | object or null | null for git and folders; `url` and `urlSource` (`default`, `flag`, `env`) |
| `publisher` | object or null | null for git and folders; `namespace`, `verified`, `trusted`, `official` (a field the Hub left out is false), `firstInWorkspace` (no shard of this namespace is installed from a Hub here) |
| `pinned` | boolean | `--expect-digest` was given and matched |
| `digests` | object or null | `version`, `artifact`, `tree`, as recorded in `shards.lock` |
| `verdict` | object or null | `decision` (the stricter of `hubDecision` and `localDecision`: `allow` or `warn`), `hubDecision`, `localDecision` (null when brok does not have the Hub's ruleset), `tier`, `ruleset` (`hub-policy 1.0.0`), `reasons[{code,message}]` |
| `evidence` | array | `{kind: checker\|signature\|provenance, status: passed\|failed\|verified\|not_verified\|missing, detail}`; empty for git and folders. Signature and provenance are `verified` only when brok verified them itself |
| `permissions` | array | `{kind, items[]}`: the capability report, `kind` being brok's own label (`read files`, `network access`, ...) |
| `installed` | object or null | `{version}` of what an update replaces |
| `widened` | array of string | what this version asks for beyond the one you approved |
| `sandbox` | object | `status` (`enforced`, `partially_enforced`, `not_enforced`, `unsupported`), `system` (`linux`, `macos`, `windows`), `detail` |
| `needs` | array | extra approvals required: `allow_unverified`, `accept_permission_changes` |
| `pockets` | array | the Pocket Contexts of a context shard, checked and rebuilt from their sources: `{name, path, description, topics[], appliesTo{languages,files,paths}, items, tokens, budgetTokens, sourceDigest}`; empty for other shards |
| `display` | array of string | the lines the terminal prompt would show, as a plain text fallback |

A transcript (the events of the integration test `approving_installs_the_package_and_every_line_is_an_event`; the
golden files an editor's tests can use are in `crates/brok-cli/tests/fixtures/consent-stdio/`; the `consent` line is
wrapped here and is one line on the wire, `<...>` stands for a value that differs by run):

```text
{"event":"start","schema":1,"brok":"<version>"}
{"event":"progress","message":"asking the Hub about acme/demo-shard@1.0.0"}
{"event":"progress","message":"downloading <hub-origin>/artifact/1.0.0 (github_releases)"}
{"event":"consent","id":"<id>","source":{"kind":"hub","package":"acme/demo-shard","version":"1.0.0"},
 "shard":{"name":"demo-shard","version":"1.0.0","description":"Checks things","repository":"https://github.com/acme/demo-shard"},
 "hub":{"url":"<hub-origin>/api/v1","urlSource":"flag"},
 "publisher":{"namespace":"acme","verified":false,"trusted":false,"official":false,"firstInWorkspace":true},
 "pinned":false,"digests":{"version":"<version-digest>","artifact":"<version-digest>","tree":"<tree-hash>"},
 "verdict":{"decision":"allow","hubDecision":"allow","localDecision":"allow","tier":"community","ruleset":"hub-policy 1.0.0","reasons":[]},
 "evidence":[{"kind":"checker","status":"passed","detail":"checker 0.1.0 (ruleset 1.0.0), as the Hub reported it"},
  {"kind":"signature","status":"not_verified","detail":null},{"kind":"provenance","status":"not_verified","detail":null}],
 "permissions":[{"kind":"read files","items":["src/"]},{"kind":"network access","items":["no"]},"..."],
 "installed":null,"widened":[],"sandbox":{"status":"<status>","system":"<system>","detail":"<detail>"},
 "needs":[],"pockets":[],"display":["Installing demo-shard 1.0.0","  Checks things","..."]}
{"event":"decision","id":"<id>","approve":true,"allowUnverified":true,"acceptPermissionChanges":true}
{"event":"installed","package":"acme/demo-shard","name":"demo-shard","version":"1.0.0","restartRequired":true}
```

This interface is listed with the public contracts in [enterprise-boundary.md](enterprise-boundary.md#the-contracts).

### Signing in: `brok hub`

An access token is how brok acts as you on the Hub, for what needs an account: publishing from your publisher
(`brok shard publish`) and reading who you are. You do **not** need one to browse, search or install, or to list a public
GitHub repository with `brok shard submit` ([Publishing](#publishing)), which never reads or sends a token. Create one on the Hub's **Access tokens** page (signed in with your
browser: `<hub site>/dashboard/tokens`; `brok hub status` prints the address). A token has the scope `read` (see who you
are) or `publish` (create packages and publish versions for the publishers you belong to, and read), and it always
expires (30, 90 or 365 days). The Hub shows it once. You can revoke it on the same page and it stops working at once.

```sh
brok hub login                      # hidden prompt, then the Hub checks the token before anything is stored
brok hub login --with-token < file  # one line from standard input, for scripts
brok hub login --token-env MY_VAR   # from the environment variable MY_VAR
brok hub whoami                     # account, publishers, token name, scopes, expiry
brok hub status                     # which Hub, does it answer, versions, are you signed in, does it take community submissions
brok hub logout                     # forget the stored token (revoke it on the Hub to end it)
```

- **The token is never an argument** (it would sit in your shell history and the process list): `brok hub login <token>`
  is refused. It is never printed, logged or written to `brok.yml`.
- **Where it is kept**: the OS keyring, or the encrypted file `brok secret` falls back to, in your user account (global,
  not per workspace), one entry per Hub (`hub-token.<host>`). `brok secret list` shows the entry's name, never the value.
- **Scripts and CI**: set `BROK_HUB_TOKEN`; it wins over a stored token. Use a token with only the scopes the job needs.
- **Which Hub**: `--hub`, else `BROK_HUB_URL`, else `hub.url` in `brok.yml`, else the default. A Hub that comes from
  `brok.yml` never receives `BROK_HUB_TOKEN`, so a repository cannot point your credential elsewhere; add `--hub <url>`
  to mean it. A stored token goes only to the Hub it was stored for.
- **Requests that carry a token follow no redirect**, and the Hub URL must be https (http only for this machine).
- **`--json`** is on every command (`schema: 1`), and never contains the token.
- **Exit codes**: `0` it worked; `1` it did not: not signed in, a token the Hub refuses (invalid, expired, revoked),
  the Hub cannot be reached, or `brok hub status` found either of the last two. A usage error is `2`. Errors say what
  happened and what to do ("create a new token on ... and run `brok hub login`"); without a network nothing changes and
  installed shards keep working.

Decision record: [ADR 0040](adr/0040-hub-access-tokens-in-the-keyring.md).

## `shard.json`

```json
{
  "$schema": "https://raw.githubusercontent.com/brokspace/brok-sdk/main/shard.schema.json",
  "name": "brok-security-auditor",
  "version": "1.0.0",
  "description": "Flags risky changes in source files",
  "license": "MIT",
  "repository": "https://github.com/acme/brok-security-auditor",
  "brok": ">=0.8.0, <1.0.0",
  "entrypoint": "bin/security-auditor",
  "args": [],
  "runtime": "native",
  "permissions": {
    "filesystem": { "read": ["src/"], "write": [] },
    "network": false,
    "process": ["git"],
    "env": ["SEMGREP_*"]
  },
  "subscribes_to": ["file:changed"],
  "publishes_to": ["security:alert"],
  "build": { "command": ["cargo", "build", "--release"], "artifact": "target/release/security-auditor" },
  "releases": {
    "linux-x86_64":   { "url": "https://github.com/acme/…/security-auditor-linux-x86_64", "sha256": "…" },
    "macos-aarch64":  { "url": "https://github.com/acme/…/security-auditor-macos-aarch64", "sha256": "…" },
    "windows-x86_64": { "url": "https://github.com/acme/…/security-auditor-windows-x86_64.exe", "sha256": "…" }
  }
}
```

| Field | Required | Rules |
|---|---|---|
| `name` | ✓ | `^[a-z][a-z0-9-]{1,63}$`, unique in the workspace |
| `version` | ✓ | SemVer |
| `description` | | One line saying what the shard does; shown when it is installed |
| `purpose` | | Why the shard exists, in a few sentences. See the note below the table |
| `entrypoint` | ✓¹ | Relative path inside the shard directory. A program gets `.exe` appended on Windows when it has no extension; a file a `runtime` runs is used as written |
| `skills` | ✓¹ | Directories whose subfolders each hold a `SKILL.md` ([skills](skills.md)) |
| `brok` | | SemVer requirement on the runtime version |
| `runtime` | | `native` (default: the entrypoint is a program), or the command that runs the entrypoint, as a list: `["python3"]`, `["node"]`, `["java", "-jar"]`. See [Scripts and runtimes](#scripts-and-runtimes) |
| `permissions.filesystem.read/write` | | Workspace relative paths, no `..`, no absolute paths |
| `permissions.network` | | `false` by default |
| `permissions.process` | | Bare program names the shard intends to run |
| `permissions.env` | | Variables to pass through: exact names, `PREFIX_*` or `*_SUFFIX`. `BROK_*` is reserved |
| `permissions.secrets` | | Names of secrets of the local store (`brok secret`) the shard asks for. See [Secrets](#secrets) |
| `subscribes_to` / `publishes_to` | | Topic patterns; publishing to `system:*` (or `*`) is not allowed |
| `build.command` | | Program + arguments, executed **without a shell** |
| `releases.<os>-<arch>` | | `https://` URL and 64 hex SHA-256; keys use Rust's `std::env::consts` names (`linux-x86_64`, `macos-aarch64`, `windows-x86_64`, …) |

`purpose` is optional, and `brok shard info` shows it. brok 0.21 and older refuse a manifest that has it, and so does
the published `shard.schema.json` (your editor flags it) until `brok-sdk` carries the field. Leave it out of a shard
that should install on those versions, or require a newer one in `brok`.

¹ A shard needs an `entrypoint`, `skills`, `contexts`, or a combination. Skill-only and contexts-only shards run no
process, so they cannot declare topics, `build` or `releases`.

Unknown fields are rejected, and all violations are reported at once.

A shard holds its files itself: `brok shard install` follows no links. `shard.json`, a declared skills folder
(and the folders leading to it), anything inside one and a prebuilt `entrypoint` that is a symbolic link (or a
Windows junction) stops the install before you are asked to approve it, and so does a `build.artifact` the
repository ships as a link.

## Context shards

A context shard ships [Pocket Contexts](pocket-context.md) (ADR 0045): small, curated notes, decisions and facts that
enrich only the workspace they are installed in. `contexts` in `shard.json` lists folders (relative to the shard, at
most 10) whose subfolders each hold one pocket. A contexts-only shard runs no process and asks for no capability.

```sh
brok shard new acme-backend --contexts-only --description "Conventions of the Acme backend"
brok pocket check acme-backend && brok pocket build acme-backend
brok shard install ./acme-backend
```

Installing a context shard (from a folder, git or the Hub) checks every pocket with `brok-pocket` before you are asked
and before anything is written:

- a pocket over a limit, or with a format error, is refused; the message names the file and the limit;
- a shipped `pocket.json` must be exactly the model rebuilt from its sources, or the install is refused naming the
  pocket. A shard that ships no `pocket.json` gets one built on install;
- a contexts folder that is, or holds, a link is refused, as for skills.

The consent shows `pocket contexts:`, `runs a process:  no (contexts only)` and one `pocket:` line per pocket (items,
estimated tokens, budget, topics). `shards.lock` records each pocket's name, path, source digest and compiler under
`contexts` of the shard's entry: an additive field, so the lock version stays 1 unless a Hub entry needs 2.
`brok shard list` shows `contexts only` and the pocket count, `brok shard info` the topics, `applies_to` and token
budget of each pocket, and `brok shard verify` checks the pockets again against their sources and `shards.lock`.
`brok shard info <name> --json` and `brok shard list --json` (schema 1) give each pocket's `applies_to`, whether it
applies to this workspace (`active`) with the `reasons`, and its `sources` (`POCKET.md` and the item files, absolute
paths), for editors such as the VS Code Context panel.

On the Hub a context shard is the type `context` (Pocket Context): `brok shard search --type context` finds them,
`brok shard info` lists the pockets the Hub reports for the latest version, and `brok shard publish` sends `context`
for a shard that declares `contexts` and runs no process and ships no skills. Publishing runs the checks of
`brok pocket check` first (limits, format and a shipped `pocket.json` that matches its sources) and refuses a pocket
that fails them. A type a newer Hub adds is shown as it was sent, never as an error.

## Scripts and runtimes

A script starts on Linux and macOS through its `#!` line. Windows does not read one, so a script cannot be a shard's
`entrypoint` there. Name the command that runs it in `runtime`, and the same `shard.json` installs and starts on every
system, with no native executable to build:

```json
{
  "name": "todo-python",
  "version": "0.1.0",
  "entrypoint": "bin/todo.py",
  "runtime": ["python3"]
}
```

| Language | `runtime` | `entrypoint` is |
|---|---|---|
| Python | `["python3"]` | one `.py` file, or a [zipapp](https://docs.python.org/3/library/zipapp.html) (`.pyz`) |
| JavaScript, TypeScript | `["node"]` | one file, bundled and compiled to JavaScript (`.mjs` or `.cjs`, so that the `package.json` of the workspace does not decide) |
| Java | `["java", "-jar"]` | one jar |

brok starts the first entry with the other entries, the installed `entrypoint` and the shard's `args`, in that order:
`python3 <shard dir>/bin/todo.py`. The entrypoint is still the **single file** that installs ([packaging](shards-other-languages.md#packaging-brok-installs-one-file)),
and `build.command`, `build.artifact` and `releases` work as for a program: `build.artifact` is copied to `entrypoint`
as it is written (no `.exe`).

The list is checked when the manifest is read, and every entry must be 1 to 64 letters, digits or `.`, `_`, `+`, `-`,
`=`, `,`, at most 8 entries:

- the first entry is a bare program name, which brok looks up on the `PATH` the shard is given, in the absolute
  directories of it. A path (`/usr/bin/python3`, `.\python`) is refused, so a file of the shard or of the workspace
  cannot be the runtime;
- the others are arguments for it, one per entry: `["java", "-jar"]`, `["node", "--no-warnings"]`;
- there is **no shell**, so a space, a quote, `;`, `|`, `$` and the like are refused rather than interpreted.

What runs is part of what you approve. The consent shown by `brok shard install` and `brok trust` has a line
`runs with:       python3 <entrypoint>`, with a warning when the program is not on `PATH`. `shard.json` is part of what
`brok trust` fingerprints, so a later change of `runtime` (or of anything else in the shard) is asked about again, like a
change of the entrypoint. The runtime itself is not pinned: it is whatever `python3` is on your `PATH`.
A shard that has a runtime still runs with your user's rights, like any shard: declaring one adds no
protection and no permission.

### On Windows

A shard in Python, JavaScript, TypeScript or Java installs and runs on Windows without a native executable when the
runtime is installed and on `PATH` (open a new terminal after installing it). The shard talks to the bus over the named
pipe in `BROK_ENDPOINT`, as every shard does there.

- **`python3` runs as `python`.** python.org, winget and conda provide `python.exe` and `py.exe` but no `python3.exe`,
  and the `python3.exe` that Windows puts on `PATH` is a stub that opens the Microsoft Store. So one manifest can say
  `["python3"]`, which is what Linux and macOS have. Install Python 3 and turn off the Store aliases in *Settings,
  Apps, Advanced app settings, App execution aliases* if `python` opens the Store.
- **Only programs are found, not scripts.** brok looks for `name.exe`. `node`, `python`, `java`, `deno` and `bun`
  are programs; the `.cmd` shims of npm (`npx`, `tsx`, `ts-node`) are not. Run a bundled file with `node`.
- **`build.command` is a program too**, run without a shell: `["node", "build.mjs"]` works on every system,
  `["npm", "run", "build"]` does not on Windows (`npm` is `npm.cmd`).
- A program shard (no `runtime`) is unchanged: `.exe` is appended on Windows and the shard needs a `windows-x86_64`
  release or a build.

A `runtime` list is new: brok 0.25 and older, and the `brok-sdk` crate and published `shard.schema.json` of that time,
refuse a manifest that has one, with an error about the field. Require a newer brok in `brok`, or ship `"native"` as
before for them. `"runtime": "native"` and a manifest without `runtime` behave exactly as they did.

## Topics

`namespace:name`, lowercase letters, digits, `-`, `_` and `.` for sub-topics:
`file:changed`, `agent:ask.chunk`. Patterns are exact topics or a prefix
ending in `*` (`agent:ask.*`, `file:*`, `*`). Pick a namespace named after
your shard for your own events. The well-known topics and their payloads are
listed in [architecture.md](architecture.md#well-known-topics).

## Runtime contract

`brok run` starts the entrypoint (or, with a [`runtime`](#scripts-and-runtimes), the runtime with the entrypoint) with:

- working directory = workspace root;
- an environment containing only OS basics (`PATH`, `HOME`, `TEMP`, …),
  `RUST_LOG`, the variables allowed by `permissions.env`, and:

| Variable | Value |
|---|---|
| `BROK_ENDPOINT` | Socket path / pipe name of the bus |
| `BROK_TOKEN` | The shard's session token (secret) |
| `BROK_SHARD_NAME` | Manifest name |
| `BROK_WORKSPACE` | Absolute workspace root |
| `BROK_FS_READ` / `BROK_FS_WRITE` | Declared paths, `;`-separated |
| `BROK_NETWORK` | `1` or `0` |
| `BROK_SECRET_<NAME>` | Each secret of `permissions.secrets` the user granted, name in capitals with `-` and `.` as `_` |

- stdout and stderr are captured line by line, prefixed with the shard name in
  the `brok run` output and appended to `logs/<name>.log` in the workspace state. Log to
  stderr.
- On `system:shutdown` (delivered without subscribing), exit within 3 seconds.
- A non-zero exit is a crash: the shard is restarted with backoff.

## Using the SDK

```rust
use brok_sdk::prelude::*;

#[tokio::main]
async fn main() -> Result<(), ClientError> {
    let (client, mut inbox) = BrokClient::connect_from_env("my-shard", env!("CARGO_PKG_VERSION")).await?;
    client.subscribe([TopicPattern::new("file:changed")?]).await?;

    while let Some(event) = inbox.recv().await {
        if event.is::<Shutdown>() {
            break;
        }
        if let Ok(change) = event.decode::<FileChanged>() {
            for path in change.changed {
                // … inspect the file, then publish your own event:
                // client.emit(&MyFinding { path, … }).await?;
            }
        }
    }
    Ok(())
}
```

- Typed payloads implement `brok_sdk::Payload` (a serde type plus its topic).
- `client.request(event)` returns a stream of replies; `client.call::<Req,
  Res>(&req, timeout)` waits for the first typed reply. Example: query the
  index with `client.call::<SearchRequest, SearchResults>(…)` (add
  `index:search` to `publishes_to`).
- `client.reply(&request, &payload)` answers a request; only the requester
  receives it.
- `client.context()` returns the workspace root, your `shards.<name>.settings`
  from `brok.yml` and the `llm` routing table,
  and, in a Meta Workspace, `members` (id, directory and whether each has its own
  Brokspace). Members whose directory does not exist on this machine are left out;
  the list is empty, and absent from the frame, when the workspace has no members.
  Needs `brok-sdk` 0.2.

Shards do not have to be written in Rust: anything that can open a Unix
socket / named pipe and exchange length-prefixed JSON frames works. See
[shards in Python, TypeScript and Java](shards-other-languages.md) for the
protocol, working examples and packaging.

### Context Packs

A shard can ask for the [Context Pack](memory.md#context-packs) of a task: add
`index:pack` to `publishes_to` and call
`client.call::<PackRequest, PackReply>(…)` (brok-sdk 0.6). Only a brok that
lists `index:pack` in `BROK_REQUESTS` answers, so check it first. The reply has
`pack`, the document of [`brok pack --json`](integrations.md#editors-and-scripts-json-output),
or `error`. Put `pack.text` in a prompt, and treat it as data, not instructions.

The permission shows the shard what `brok pack` shows you in this workspace,
memories included, under the same [boundaries](memory.md#context-packs): what
`index:search` can already find, plus recent commit subjects and what decisions
and their evidence say. Two packs are built at a time; a request beyond a short
queue gets an `error`.

## A model per shard

A shard asks a model through brok-agent (`agent:ask`) and, unless its request names a provider, gets
`llm.default`. `llm.roles` can name another one for one shard, an agent CLI included:

```sh
brok config set llm.roles.shard:acme-triage ollama
brok config unset llm.roles.shard:acme-triage      # back to llm.default
brok shard info acme-triage                        # the `model:` line
brok restart
```

- It applies to that shard's questions and the named runs it starts, never to yours. The bus names the sender, so a
  shard cannot pass for another. The shard need not be installed for the key to be accepted.
- It is a default, not a restriction: a request that names a provider keeps it.
- With orchestration on, it counts as a named provider: rules and `local_only_roles` do not change it, and in a
  `review` or `panel` workflow it serves the first step while the other roles keep their own models.
- A provider that waits for `brok trust` is not replaced by another: the question fails.
- It only picks a model. brok-agent runs nothing of the shard and the shard gets no permission.

It needs a brok-agent newer than 0.10.0; older ones ignore the key. brok 0.21 and older refuse a `brok.yml` that
has it.

## Activity log (debugging)

When something goes wrong with a shard, turn on a record of what brok did with it. It is **off by
default**:

```sh
brok config set debug.shard_log true     # then `brok restart` if brok is running
brok status                              # says that it is on
brok config set debug.shard_log false
```

While on, `audit/shards.jsonl` in the workspace state gets one JSON line per event: `installed` (version, source, how
it was approved, the permissions shown), `install_failed`, `removed`, `started` (process id, the **names** of
the environment variables passed, the topics it may use, whether it declared network access), `start_failed`,
`exited`, `stopped`, `killed` and `gave_up`. No payloads, file contents or variable values, and nothing
leaves your machine. The file rotates at 1 MB, three earlier ones are kept, and Git ignores the folder.

It does **not** record which files a shard read or what it connected to: brok does not enforce those
permissions unless the [OS sandbox](#os-sandbox-linux) is on, and even then it logs what the system stopped nowhere
(the kernel does not tell brok), so it cannot know. It is a
debugging aid, not tamper-evident proof: anything running as you can change it.

## What a shard uses (`brok shard metrics`)

While `brok run` supervises a shard it records one `shard-run` event per run in the local [metrics](troubleshooting.md):
the shard's name and version, how the run ended (`exited`, `crashed`, `stopped`, `killed`), the exit code, which restart it
was, the run time and, **on Linux**, its peak resident memory, CPU time and threads, read from `/proc` every 5 seconds (so
they are a lower bound). On macOS and Windows those numbers are absent, shown as `not measured`, never as zero. An event
holds names and numbers only: never what the shard printed, a message, a file, a path, a prompt or a variable. Nothing
leaves the machine, `metrics.enabled: false` records nothing, and `brok stats` is unchanged.

```sh
brok shard metrics              # the last 7 days, per shard
brok shard metrics --days 30 --json
```

Already in the supervisor: graceful shutdown with a 3 second grace period before a kill, restart with exponential backoff
(at most 5 crashes a minute, then it gives up), the shard's output captured to `logs/<name>.log`, and the
[activity log](#activity-log-debugging). Not done yet: resource limits ([ADR 0035](adr/0035-local-first-shard-run-metrics.md)).

### Sending it to an OpenTelemetry collector (opt-in)

Off by default, and nothing is sent until you switch it on in `brok.yml`:

```yaml
runtime:
  telemetry:
    otlp:
      enabled: true
      endpoint: http://localhost:4318      # a collector speaking OTLP over HTTP (JSON)
      signals: [metrics, traces]           # default: [metrics]. What is not listed is not sent
      interval_seconds: 60                 # 10 to 3600
      headers_env: OTLP_HEADERS            # optional: a variable holding `authorization=Bearer ...`
```

While `brok run` is running, brok posts to `<endpoint>/v1/metrics` (and `/v1/traces`) every interval and once more when it
stops. The endpoint must be `https`, unless it is this machine (`localhost`, `127.0.0.1`, `::1`); it may hold no user name,
password or query, and redirects are not followed. A token goes in a variable named by `headers_env` (as
`OTEL_EXPORTER_OTLP_HEADERS` does), never in `brok.yml`; its value is not logged or shown. A wrong setting, or a variable
that is not set, is said at start and nothing is sent. A collector that is down costs a warning (once) and no more: brok
tries again at the next interval and nothing is queued beyond 256 spans.

What can leave, as a closed list (a test checks every word of the documents):

| Metric | What it is |
|---|---|
| `brok.heartbeat`, `brok.uptime` | `1` every interval while brok is up (a gap is an outage), seconds since start |
| `brok.shards.running` | shards running now |
| `brok.bus.connections`, `brok.bus.published`, `brok.bus.delivered`, `brok.bus.dropped`, `brok.bus.denied` | the event bus counters since start: how many, never which event or what it said |
| `brok.shard.runs` (`brok.shard`, `brok.shard.outcome`), `brok.shard.run_time` | runs by how they ended, and their time |
| `brok.shard.cpu_time`, `brok.shard.peak_memory` | CPU and peak memory of the last run, **only where measured** (Linux) |
| `brok.telemetry.spans_dropped` | spans lost because the collector was away |

With `traces`, each run of a shard is one span `shard.run` (shard name and version, outcome, exit code, restart, and the
numbers above). The resource is `service.name=brok` and the brok version: no machine name, user, path or workspace name.
**Never exported**: what a shard prints, messages and events of the bus, prompts, files, paths, environment values and
secrets. The shard's name and version are sent, so leave the export off if those are private.

Trace context: while the export is on, each run of a shard is started with a W3C `TRACEPARENT` (`00-<trace>-<span>-01`)
so that a shard that reads it can log it or make its own spans children of the run, and brok's own log lines and the
`started` record of the activity log carry `trace_id`. With the export off the shard gets no such variable and the log
lines are as before. Decision and reasons: [ADR 0039](adr/0039-opt-in-otlp-export-without-the-opentelemetry-sdk.md).

## Secrets

A shard asks for secrets of the local store by name:

```json
"permissions": { "network": true, "secrets": ["github"] }
```

`brok shard install` (and `brok trust`) lists them with the other capabilities, and approving grants
them for this workspace. At start the shard receives each granted secret that is stored in
`BROK_SECRET_<NAME>`, and nothing else: a shard without a grant does not get the value, a grant for
another shard does not count, and the variable is never inherited from your shell.

Names that differ only in case or in `-`, `.` and `_` (`work.key`, `work-key`, `WORK_KEY`) share
one variable, so a shard may ask for only one of them: `shard.json` is rejected otherwise, and
`brok secret grant` refuses a second such name for the same program. If such grants exist anyway, the
first name in sorted order is handed over and the others are withheld with a warning.

The activity log records each hand-over at start (`secret_read`), not each time the shard reads the
variable.

```sh
brok secret grants [--json]               # program, secret, whether it is stored: never values
brok secret grant github --to my-shard    # grant one by hand
brok secret revoke github --from my-shard # or --all --from my-shard
```

brok-agent follows the same rule: it receives the `api_key_secret` of a provider only after
`brok secret grant <name> --to brok-agent`. Skills get no secrets of their own: they run through
brok-agent (or the shard that ships them) and only see what it was granted. Removing a shard drops
its grants.

Every secret handed over is recorded in `audit/shards.jsonl` as a `secret_read` event with the
program, the secret's name and its scope, even with `debug.shard_log` off. Never the value.

**A grant is consent, not protection.** brok hands a value only to the programs you granted it to, but
shards are not confined by the OS unless you turned on the [OS sandbox](#os-sandbox-linux) (off by default,
Linux only, [ADR 0030](adr/0030-landlock-for-shard-permissions.md)): a shard that can read files as you could
read the store itself. Grant secrets only to shards you trust.

`brok-sdk` does not know `permissions.secrets` yet: brok reads it before handing the rest of the
manifest to the SDK, so older brok versions, and tools that check a manifest with the SDK, may reject one that uses it.

## Security

### Approval on each machine

brok starts a shard only after you installed or approved it **on this machine**. A repository can carry
shards in `.brokspace/shards/`, and cloning one must not be enough to run its programs. `brok shard install`
records the approval; for a shard that came with the files, `brok start` says it is not started and
`brok trust` shows what it asks for and lets you approve it. The approval is kept in your configuration
directory with a hash of the shard's folder, so a changed shard asks again. The brok-agent that ships with
brok needs no approval: brok installs its own copy over any other.

In CI, for a repository you control: `brok trust --yes`.

The same approval covers the review of changed files by a model that a repository's `brok.yml` can turn on for
brok-agent (`shards.brok-agent.settings.review.enabled`): the agent is told it is off until you approve its
settings with `brok trust`, and a change of any `review` setting asks again.

What the runtime **enforces**: topic ACLs, `source` stamping, reply routing,
the scrubbed environment, the working directory.

What is **declared, and enforced by the OS only where you turn it on and the system can**: file system and
network access, see [OS sandbox](#os-sandbox-linux). By default, and on macOS and Windows always, they are
declared and shown for consent, not enforced: consent at install time is the safeguard. `build.command` runs arbitrary code from the
shard repository (e.g. `build.rs`); the consent prompt shows it before it
runs. Prefer shards that publish checksum-pinned `releases`.

### OS sandbox (Linux)

`runtime.shard_sandbox` in `brok.yml` (or `shards.<name>.sandbox` for one shard) is `off` (the default: nothing
changes), `auto` or `strict`. With `auto`, brok starts each shard with a [Landlock](https://landlock.io) ruleset that
the shard and every program it starts keep until they exit and cannot lift; `strict` does not start a shard whose
declared permissions the system cannot enforce. `brok restart` applies a change.

```yaml
runtime:
  shard_sandbox: auto
shards:
  brok-agent:
    sandbox: off        # for one shard that needs more than it declares
```

**What it limits** (Linux 5.13 or newer with Landlock enabled; the kernel's ABI decides how much):

| Permission | What the system does | Needs |
|---|---|---|
| `filesystem.read` | The shard reads only these paths (workspace relative, links resolved, never outside the workspace), its own installed folder, system libraries and a short list of system files, and a temporary folder of its own (`TMPDIR`). | Linux 5.13 (ABI 1) |
| `filesystem.write` | It creates, changes, truncates, renames and removes files only below these paths, which are also readable, and its own temporary folder. A write path that does not exist is created. | Linux 6.2 (ABI 3) for all of it; with ABI 1 or 2 it is `partially enforced` (the kernel cannot stop `truncate`) |
| `network: false` | TCP `connect` and `bind` fail with "permission denied". | Linux 6.7 (ABI 4) |

What the shard can read besides what it declares: `/usr`, `/lib*`, `/bin`, `/sbin`, `/nix/store`; of `/etc`, only
the files for certificates, name resolution, the dynamic loader, time zones, users and groups (not the folder);
`/dev/null`, `/dev/urandom` and a few more devices; `/proc/<its own pid>`, `/proc/cpuinfo`, `/proc/meminfo` and the
CPU and cgroup folders of `/sys`; the program that runs it (its `runtime`) with its folder, and the installation it
belongs to, but never a folder at or just under your home such as `~/.cargo`; the programs named in `process`; and the
files your `SSL_CERT_FILE` and `SSL_CERT_DIR` name. Your home, `/etc`, `/var`, `/opt`, the other shards and your
workspace state (tokens, other workspaces) are not readable unless the manifest declares a path there. A file a shard
may only read or write is never run: it can run its own folder and the system.

**What it does not limit**, and `brok shard info` says so:

- `process`: Landlock cannot limit programs by name, so what a shard lists is declared only. What it starts has the
  same limits as the shard, which is why agent CLIs a shard starts (`claude`, `codex`) may fail under `auto`: they
  need files the manifest does not declare. Use `sandbox: off` for that shard.
- Network is never reported as `enforced`: only TCP can be limited. UDP (including DNS to a remote server), raw
  sockets, and connections to local Unix sockets (the D-Bus session, the Docker socket, an SSH agent) are not.
  A shard with `network: true` is not limited at all.
- The kernel features of newer ABIs: ioctl on devices, abstract Unix sockets and signals.
- Reading what another process of yours has open, and anything you hand the shard (its token, secrets, the bus).
- Changes of permission bits, owners, extended attributes and timestamps of files it may reach.
- A hard link inside a writable path is the same file as its target.
- The bus: topics and the scrubbed environment are enforced by brok as before, with or without the sandbox.
- Programs that need to gain privileges (`sudo`, setuid) fail, as Landlock sets `no_new_privs`.
- Resources: memory, CPU and disk space.

**Honest status.** `brok shard info <name>`, the approval text of `brok shard install` and `brok trust`, and (when the
sandbox is on) `brok status` and `brok doctor` say, per shard, one of:

| Says | Means |
|---|---|
| `enforced` | Files are limited by the system and the manifest grants network. |
| `partially enforced` | Files are limited with gaps (older kernel), or `network: false` is limited for TCP only. |
| `not enforced (<why>)` | The sandbox is `off`, or the kernel is older than 5.13 or has Landlock disabled. The permissions are declared and shown, nothing more. |
| `unsupported (<system>)` | macOS and Windows: brok has no sandbox there yet. |

**macOS and Windows.** There is no sandbox, so declared permissions are shown for consent and never enforced, whatever
`shard_sandbox` says (`auto` says so once and starts the shard; `strict` does not start a shard whose permissions it cannot enforce). The mechanisms were looked
at and are not shipped, and what a future one must prove is in [ADR 0037](adr/0037-macos-and-windows-stay-unsupported-for-now.md).
`shards.lock` records the status each install had (`sandbox.status`), so a lock made on one system says what that
system did.

`auto` warns once at `brok start` when the system cannot enforce everything and starts the shard as it would be
without the sandbox. `strict` writes why the shard was not started to the log (`brok logs`). Tests prove each claim:
`crates/brok-shard/tests/sandbox.rs` runs a shard under the sandbox and shows reads, writes and TCP connections
outside the grant failing, and they are skipped, with a message, on a kernel without Landlock. The design is in
[ADR 0030](adr/0030-landlock-for-shard-permissions.md).
