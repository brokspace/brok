# 0041. One-click install: the `brokspace://` deep link and the editor consent protocol

- **Status**: Accepted (maintainer decision of 2026-12-14)
- **Date**: 2026-12-14
- Issue: brokspace/brok#580. Counterpart of brokspace/hub#53. Builds on [0033](0033-shard-hub-client-and-lock-version-2.md), [0034](0034-local-verification-of-hub-attestations.md), [0037](0037-macos-and-windows-stay-unsupported-for-now.md), [0038](0038-third-party-registries-need-verified-and-trusted-publishers.md) and [0040](0040-hub-access-tokens-in-the-keyring.md). Changes no behavior by itself: a part is implemented only once its pull request merges, and no user document may describe a part as available before then.

## Context

The Hub's package page should offer "Install in my editor". Today `brok shard install namespace/name[@version]` already does the hard part of consent (it refuses `deny`, checks the digest, hashes the files, shows permissions, verdict and evidence, then asks), but the asking is a terminal prompt or `--yes`. An editor has no terminal, and the extension's current `brok shard install --yes` shows a generic modal and then approves everything. A link must never become that.

Three programs must agree on one contract, written by different people in different languages: brok (Rust), the VS Code extension (TypeScript) and the Hub's link builder (TypeScript). The CLI has no OS URL handler and should not get one: a handler has no workspace and no terminal, installs are per workspace, and macOS needs an app bundle (Brokspace Desktop). The extension can handle `vscode://` links of its own.

## Maintainer decisions of 2026-12-14

1. This record is **Accepted** as written, with the points below.
2. **Unknown query keys are rejected** (section 3), not ignored.
3. The Desktop issue brokspace/brok#390 moves to this link format: `brokspace://install?v=1&...`, with `install` as the one action that only opens a consent screen. It adopts `?v=` and drops the `brokspace://v1/<action>` shape for `install`.
4. **A link-driven install never uses a Hub address that a repository chose.** `--consent-stdio` is refused with the error code `hub_not_default` when the Hub address comes from `hub.url` in `brok.yml` (`urlSource` `config`), before any Hub request (after the `start` event, as the only other event). The default Hub, `BROK_HUB_URL` and `--hub` (the person's own settings; the extension passes no `--hub`) are accepted. The Hub's copyable command stays the way to install from a custom Hub in a terminal. The `consent` event keeps `hub{url,urlSource}`.

## Decision

### 1. A link opens a screen, nothing else

A deep link is a request to **open an install screen** for one published version. It is data, not a command. Only a click on the app's own consent screen installs anything, and only through `brok`.

### 2. The links

Canonical form, for apps that register the scheme (Brokspace Desktop later; no program registers it today):

```text
brokspace://install?v=1&package=acme%2Flicense-check&version=1.2.0&digest=sha256:<64 hex>&type=shard
```

VS Code and Open VSX extension (`brokspace.brokspace`), reached through the editor's own scheme, which routes by extension id (an extension cannot register `brokspace://` without an OS handler). Same query, same rules:

```text
vscode://brokspace.brokspace/install?v=1&package=acme%2Flicense-check&version=1.2.0&digest=sha256:<64 hex>&type=shard
```

Other editors with the same extension id use their own scheme in place of `vscode` (`vscode-insiders`, `vscodium`, `cursor`, `windsurf`). A scheme is added to the Hub only after it was checked in that editor.

**Builder (canonical serialization).** Keys in the order `v`, `package`, `version`, `digest`, `type` (`type` only when known). Every byte of a value except `A-Z a-z 0-9 - . _ ~ :` is percent-encoded with upper case hex, so `/` is `%2F`. A parser accepts `%3A` for `:`, and parse then build gives the canonical text.

### 3. Parameters and strict parsing

| Key | Required | Grammar (after one percent-decoding) |
|---|---|---|
| `v` | yes | `^[1-9][0-9]*$`. Only `1` is understood. |
| `package` | yes | `namespace/name`. Each part: 2 to 39 characters, `^[a-z0-9]+(-[a-z0-9]+)*$` (the rule of `Coordinate` in brok-shard). No leading `@`. |
| `version` | yes | Exact SemVer 2.0.0 without build metadata, at most 64 characters: `MAJOR.MINOR.PATCH` and an optional `-prerelease`, no leading zeros in numeric parts. `latest`, ranges, a `v` prefix and `+build` are not accepted. |
| `digest` | yes | `^sha256:[0-9a-f]{64}$`: the Hub's version digest (`digest` of the install answer), lower case. |
| `type` | no | `shard`, `skill`, `agent`, `context` (Pocket Context, ADR 0045) or `integration`. A hint for wording only: the app trusts nothing from it. |

A parser is a pure function from text to a typed object or an error, with no I/O, and it runs before anything else. It rejects:

1. a link longer than 512 bytes, a fragment (`#`), userinfo or a port;
2. a wrong target: the canonical form needs host `install` and an empty path or `/`; the editor form needs authority `brokspace.brokspace` and path exactly `/install` (scheme and host compare case-insensitively, path and query do not);
3. a pair without exactly one `=`, an empty key or value, a duplicate key, a key outside the table (so `hub`, `yes`, `force` and friends are errors, never ignored);
4. an invalid percent escape, a decoded byte outside printable ASCII, a `+` anywhere (it is not a space here), and any value that does not match its grammar. Decoding happens once, so `%252F` stays `%2F` and fails;
5. a missing required key.

Check order: length and structure, then `v`. A valid `v` other than `1` is `unsupported_version` ("this link needs a newer Brokspace") before any other key is judged, so a future link is not misread as garbage. Everything else is `malformed`. The error text never repeats the link. `integration` parses, and the app then says integrations are not installed from links yet.

Test vectors (`H` is 64 characters of `0123456789abcdef` repeated):

| Link (after `brokspace://install?` or `vscode://brokspace.brokspace/install?`) | Result |
|---|---|
| `v=1&package=acme%2Flicense-check&version=1.2.0&digest=sha256:H&type=shard` | valid |
| `v=1&package=acme%2Flicense-check&version=1.2.0-rc.1&digest=sha256%3AH` | valid, no `type` |
| (canonical form with `install/` before `?`) | valid |
| `...&version=latest...` | malformed |
| `...&version=1.2.3%2Bbuild...` | malformed |
| `...&package=%40acme%2Flicense-check...` | malformed |
| `...&package=acme%252Flicense-check...` | malformed (double encoding) |
| `...&digest=sha256:` + upper case hex | malformed |
| `...&digest=...` given twice | malformed |
| `...&hub=https%3A%2F%2Fevil.example` or `...&yes=1` | malformed |
| the valid link without `digest` | malformed |
| `v=2&anything=1` | unsupported_version |
| `v=01&...` | malformed |
| valid link followed by `#x`, or longer than 512 bytes | malformed |

### 4. What a link never carries

No token or credential (not `bhub_...`, not an environment variable value, not an API key). No local path or workspace id. No command, shell fragment or flag, in particular nothing that stands for `--yes`, `--force`, `--allow-unverified`, `--allow-build`, `--accept-permission-changes`, `--hub`, `--tag` or `--trusted-root`: those are decisions the user takes on the consent screen. No Hub URL and no artifact URL: the Hub is the one brok is configured to use (flag, `BROK_HUB_URL`, `hub.url`, or the default of [0033](0033-shard-hub-client-and-lock-version-2.md)), because the digest and the verdict both come from the chosen Hub and a link that chose it would let a fake Hub vouch for itself. No verdict, permission list, trust claim or "approved" marker: the app shows only what brok computed. No `latest`, no tracking identifier and no referrer.

### 5. What the Hub renders

On the install panel of a package version page, built on the server from the version being shown (never `latest`; its version digest) by one shared link builder, as plain `<a href>` elements that work without JavaScript:

- **Open in VS Code**: the `vscode://` form. Buttons for other editors appear once their scheme is verified.
- The canonical `brokspace://` form is produced by the builder but rendered as a button only once an app that registers it has shipped. Until then it is not shown: a dead button is worse than none.
- **Always visible and copyable**: `brok shard install acme/license-check@1.2.0 --expect-digest sha256:<hex>` (and the short form without the digest), plus a one-line hint: "Nothing opened? Install the extension, or copy the command." Browsers cannot tell whether a scheme has a handler, so there is no detection.
- No link and no command for a `deny` verdict, a moderated package or version, an integration, or a version whose digest is not known. For `warn` the links stay, next to a "not verified" mark.

The package page's Connect or integration panel stays copy-snippet only for now.

### 6. Consent rules (every app that opens a link)

1. **Never auto-install.** No parameter, setting, "remember my choice" or stored approval skips the screen. An approval belongs to one pending request in memory. One request is pending at a time; links that arrive meanwhile are dropped with a message.
2. **Cancel is the default.** Escape and closing the window cancel. The install button is never preselected.
3. **The screen is rendered from brok's `consent` event** (section 7), after brok asked the Hub, checked the digest, downloaded, verified the SHA-256, hashed the tree, asked the Hub again and reproduced the verdict. Identity is `namespace/name` from brok, never the link text. Publisher text (description, repository, reasons) is plain text, labelled as from the publisher; no HTML or markdown.
4. **`deny` has no override.** brok refuses `deny` (the Hub's or the one it reproduced), a moderated package or version and an unknown decision before any download and before any event but `error`. The app shows the reason and no install control.
5. **`warn` needs its own button**, worded "Install unverified", never the default, never combined with another approval. It sets `allowUnverified` and nothing else.
6. **Widened permissions need their own approval.** An update that asks for more than the version the user approved shows the added items highlighted and needs a second, separate confirmation, which sets `acceptPermissionChanges`. A package that needs both approvals shows two steps.
7. **No downgrade, reinstall or replacement from a link.** If the same or a newer version is installed, or the name is installed from another source, brok refuses and the app says to use a terminal. The app never passes `--force`.
8. **No `--allow-build`.** A package that needs a build command to get a program is refused in this mode.
9. **Say where it goes.** The screen names the workspace folder (asked when several are open, never the home folder), and the Hub host when it is not the default Hub, with where the address came from (`flag` or `env`). A `config` source never reaches the screen: brok refuses it with `hub_not_default` (section 7).
10. **Say what the pin means.** `--expect-digest` proves "the Hub still lists what the page showed", not that the publisher or the Hub is honest. Verified and official are the Hub's word about a publisher, not a safety claim. On macOS and Windows permissions are shown for consent and not enforced ([0037](0037-macos-and-windows-stay-unsupported-for-now.md)).

### 7. The editor consent protocol (`brok shard install`)

Two new flags, both for `brok shard install` (and its `brok hub add` alias):

- `--expect-digest sha256:<hex>`: Hub sources only, and the source must name a version (`ns/name@X.Y.Z`). brok refuses (`digest_mismatch`) unless the Hub's version digest for that version equals it, at the first lookup before any download and again at the second lookup that every install makes. The report says `pinned`. It works in a terminal too, so the Hub's copy button gives the same guarantee.
- `--consent-stdio`: the consent step talks to the caller instead of a terminal, for every source. It is a usage error (exit 2, nothing written to stdout) together with `--yes`, `--force`, `--allow-unverified`, `--allow-build` or `--accept-permission-changes`. It needs no terminal. Apart from where consent is asked, the install is the one of [0033](0033-shard-hub-client-and-lock-version-2.md): same gates, limits, hashes and `shards.lock`.

**Streams.** stdout carries only events, one JSON object per line, UTF-8, `\n` terminated, flushed after each line; progress text goes into `progress` events. stderr is free text and not part of the contract. brok reads stdin only after it wrote `consent`, exactly one line of at most 4096 bytes. Every string that came from outside (manifest, Hub, report) has control and bidirectional override characters removed and is cut at 4096 characters. A client ignores unknown events and unknown fields (additions inside schema 1 are additive); a breaking change bumps `schema`.

**Sequence.** `start`, any number of `progress`, at most one `consent`, then exactly one terminal event, `installed` or `error`, then exit. brok writes `consent` only after every refusal it can make without the user (gates, digest, download, SHA-256, tree hash, second lookup, local verdict, existing installs, build plan, widening); until the reply nothing is written outside the staging folder, which is removed on every exit path. A client that closes stdin or kills brok before replying installs nothing.

```json
{"event":"start","schema":1,"brok":"0.29.0"}
{"event":"progress","message":"downloading acme/license-check 1.2.0"}
{"event":"consent","id":"3f9c1d5e0a7b4c2e8d6f1a0b9c8d7e6f",
 "source":{"kind":"hub","package":"acme/license-check","version":"1.2.0"},
 "shard":{"name":"license-check","version":"1.2.0","description":"Checks licenses","repository":"https://github.com/acme/license-check"},
 "hub":{"url":"https://hub.brokspace.org/api/v1","urlSource":"default"},
 "publisher":{"namespace":"acme","verified":true,"trusted":false,"official":false,"firstInWorkspace":true},
 "pinned":true,
 "digests":{"version":"sha256:...","artifact":"sha256:...","tree":"sha256:..."},
 "verdict":{"decision":"warn","hubDecision":"allow","localDecision":"warn","tier":"community","ruleset":"hub-policy 1","reasons":[{"code":"no_signature","message":"..."}]},
 "evidence":[{"kind":"checker","status":"passed","detail":null},{"kind":"signature","status":"not_verified","detail":null},{"kind":"provenance","status":"not_verified","detail":null}],
 "permissions":[{"kind":"network","items":["yes"]},{"kind":"files read","items":["src/"]}],
 "installed":null,"widened":[],
 "sandbox":{"status":"not_enforced","system":"linux","detail":"not enforced (off ...)"},
 "needs":["allow_unverified"],
 "display":["capabilities: ...","verdict: warn ..."]}
{"event":"decision","id":"3f9c1d5e0a7b4c2e8d6f1a0b9c8d7e6f","approve":true,"allowUnverified":true,"acceptPermissionChanges":false}
{"event":"installed","package":"acme/license-check","name":"license-check","version":"1.2.0","restartRequired":true}
```

On the wire every event is one line; the `consent` line is wrapped above for reading. The `decision` line is the only one that goes to stdin, the others come from stdout.

**`consent` fields.**

| Field | Type | Meaning |
|---|---|---|
| `id` | string, 32 hex | random per request; the reply must carry it |
| `source` | object | `{kind:"hub",package,version}`, `{kind:"git",url}` or `{kind:"path",path}` |
| `shard` | object | `name`, `version`, `description` and `repository` (strings or null) from the downloaded `shard.json`: publisher text |
| `hub` | object or null | null for git and path; `url`, and `urlSource` in `default`, `flag`, `env` (`config` is refused before consent: `hub_not_default`) |
| `publisher` | object or null | null for git and path; `namespace`, `verified`, `trusted`, `official` (booleans; a field the Hub left out is false) and `firstInWorkspace` (no shard of this namespace is installed from the Hub here) |
| `pinned` | boolean | `--expect-digest` was given and matched |
| `digests` | object or null | `version`, `artifact`, `tree`: as brok records them in `shards.lock` |
| `verdict` | object or null | `decision` is the stricter of `hubDecision` and `localDecision` (`allow` or `warn`; `deny` never reaches consent), `localDecision` may be null, `tier`, `ruleset` (string or null), `reasons[{code,message}]` |
| `evidence` | array | `{kind: checker\|signature\|provenance, status: passed\|failed\|verified\|not_verified\|missing, detail}`; signature and provenance are `verified` only when brok verified them itself ([0034](0034-local-verification-of-hub-attestations.md)) |
| `permissions` | array | `{kind, items[]}`: the capability report, `kind` being brok's own label, shown as text |
| `installed` | object or null | `{version}` of what an update replaces |
| `widened` | array of string | what this version asks for beyond the approved one; empty on a first install |
| `sandbox` | object | `status` in `enforced`, `partially_enforced`, `not_enforced`, `unsupported`; `system`; `detail` (brok's words) |
| `needs` | array | extra approvals required, from `allow_unverified` (verdict `warn`) and `accept_permission_changes` (`widened` not empty), in that order |
| `display` | array of string | the lines the terminal prompt would show, as a plain text fallback |

**Reply.** One line on stdin: `{"event":"decision","id":ID,"approve":true,"allowUnverified":bool,"acceptPermissionChanges":bool}`. brok proceeds only when it is a JSON object with this `event` and `id`, `approve` is exactly `true`, and every entry of `needs` has its flag exactly `true`. A flag that is not needed is ignored. The flags are the same switches as `--allow-unverified` and `--accept-permission-changes`, and `shards.lock` records them the same way. Anything else is a decline: invalid JSON, a wrong `id`, `approve: false`, a second line, end of input, or no reply in 600 seconds. A decline is `error` with code `declined`.

**`error` codes** (`{"event":"error","code":C,"message":M}`; a client shows `message` and treats an unknown code as `failed`): `digest_mismatch`, `not_found`, `moderated`, `deny`, `publisher_not_allowed` ([0038](0038-third-party-registries-need-verified-and-trusted-publishers.md)), `already_installed`, `other_source`, `build_needed`, `declined`, `hub_unreachable`, `hub_not_default`, `artifact_rejected` (SHA-256, tree hash, limits or attestation), `failed`.

**Hub address.** With `--consent-stdio` and a Hub source, brok resolves the Hub address as always (`--hub`, `BROK_HUB_URL`, `hub.url`, default). When it comes from `hub.url` in `brok.yml`, brok writes `start`, then `error` with code `hub_not_default` (the message says to install from that Hub in a terminal with the copyable command), and exits 1, before contacting any Hub. `brok.yml` is a file in a repository: whoever controls it must not be able to make a one-click link vouch through a server of their choice (the same reasoning as [0040](0040-hub-access-tokens-in-the-keyring.md) for tokens). Git and path sources have no Hub and are not affected. The `consent` event reports `hub.urlSource` as `default`, `flag` or `env`; `config` is listed for the terminal flow only.

**Exit codes.** 0 after `installed`; 1 after any `error`; 2 for a usage error, with no events (an older brok also answers 2 to the unknown flag, which is how a client learns it must upgrade brok).

**Publisher in the report.** Every Hub install and `brok shard info` say whether the namespace is verified, trusted and official, not only when [0038](0038-third-party-registries-need-verified-and-trusted-publishers.md) requires it.

### 8. What the extension does

It registers a URI handler (`onUri` activation) and a command "Install from the Hub..." that take the same typed request. It runs the parser, checks that a workspace folder is open and brok is new enough, then starts `brok` with an argv array and the workspace folder as the working directory: `shard install ns/name@X.Y.Z --expect-digest=sha256:<hex> --consent-stdio` (values as `--key=value`, never a shell). It never passes `--yes`, `--force`, `--allow-unverified`, `--allow-build`, `--accept-permission-changes`, `--hub` or `--tag` on this path, and a unit test asserts it. It shows the consent screen as a native modal with plain text, answers with one `decision` line, and shows the terminal event. The existing `brok shard install --yes` calls (the install command and the brok-agent step) move to the same flow, using `--consent-stdio` with a git source.

## Consequences

- One download and one decision: no plan-then-apply gap, no `--yes` from any editor, and the Hub cannot be chosen by a link.
- The same `--expect-digest` gives terminal users the "what you saw is what you get" guarantee, with a longer copyable command.
- brok gets a public, versioned machine interface (schema 1). It must be documented when built, and added to the list of public contracts in [enterprise-boundary.md](../enterprise-boundary.md).
- Any web page can open the install screen, so the screen, not the link, is the security boundary. The digest in the link comes from the same Hub as the verdict: it prevents a swapped version, not a dishonest Hub or publisher, and docs must say so.
- `brokspace://` has no handler until Brokspace Desktop ships one; the CLI gets none. The Desktop issue #390 adopts this format (`brokspace://install?v=1&...`, decided 2026-12-14), with `install` as the one action that only opens a consent screen.
- A repository cannot make a link-driven install go through its own Hub: such an install is refused (`hub_not_default`) and the user is sent to the terminal command, which shows the Hub address and asks there.
- Integrations are not installable from links ([hub#53](https://github.com/brokspace/hub/issues/53) keeps them copy-snippet). They need their own ADR (descriptor consent, where config is written, authentication).

## Implementation notes

Where the code differs from, or settles a point left open by, section 7 (the first release after 0.28.1, [#582](https://github.com/brokspace/brok/issues/582), [#583](https://github.com/brokspace/brok/issues/583), [#584](https://github.com/brokspace/brok/issues/584)):

- `--expect-digest` accepts only `sha256:` and 64 lower case hex digits and exits 2 for a git or folder source, no version or `latest`. It is not a flag of `update`.
- `hub_not_default` is written after `start` and before any Hub request; `urlSource` in `consent` is therefore `default`, `flag` or `env`.
- A Hub decision this brok does not know ends in `error` with code `failed`, not `deny`.
- A second line is detected when it arrives together with the first; a later line is never read. A line over 4096 bytes, an empty line and end of input decline.
- `build_needed` applies to Hub packages. A git or folder shard whose manifest builds it keeps the existing consent: the build command is shown in `display` and approving runs it.
- `evidence` is empty and `sandbox.status` is `not_enforced` for a shard without a process (skills only).
- `BROK_CONSENT_STDIO_TIMEOUT_SECS` can shorten the 600 seconds, for tests; it cannot lengthen them.
- A brok killed without a chance to clean up (SIGKILL) installs nothing but can leave its staging folder.

## Alternatives considered

- **`brok shard install --plan --json`, then `--yes --expect-tree-hash`.** Two downloads and a gap between what was shown and what is installed.
- **An OS URL handler in the CLI.** No workspace, no terminal, no macOS registration without an app bundle.
- **`brok://`.** Rejected by the maintainer in favour of the product name, which is less likely to collide.
- **A `hub` or artifact URL in the link.** Lets an attacker's Hub supply its own digest and an `allow` verdict.
- **Ignoring unknown keys.** Friendlier to future additions, but a link carrying `yes=1` would look accepted. A change bumps `v` instead.
- **Library embedding or a daemon API.** The Rust crates cannot be linked into the extension, and the daemon is for search.

## Not verified

This record was written from the code and docs, without running any editor. Not checked: how VS Code routes `vscode://publisher.name` links, `onUri` activation and the editor's own "open this URI" prompt; the schemes of Insiders, VSCodium, Cursor and Windsurf; which extension host receives a link in SSH, WSL and Codespaces windows; behavior in a Restricted Mode workspace; that the Hub can render the version digest on the page; that custom-scheme links pass the Hub's content security policy in real browsers; and that no other program registers `brokspace://`. Each is a check in the implementation issues before a claim goes into user documentation.
