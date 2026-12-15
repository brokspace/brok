# 0042. Quarantined packages need an explicit, recorded acknowledgement

- **Status**: Accepted (maintainer decision of 2026-12-14, brokspace/hub#74)
- **Date**: 2026-12-14
- Issue: brokspace/brok#598. Counterpart of brokspace/hub#74. Builds on [0033](0033-shard-hub-client-and-lock-version-2.md), [0034](0034-local-verification-of-hub-attestations.md), [0038](0038-third-party-registries-need-verified-and-trusted-publishers.md) and [0041](0041-one-click-install-deep-link-and-editor-consent.md). A part is implemented only once its pull request merges (section 2a: brokspace/brok#602), and no user document may describe a part as available before then.

## Context

The Hub's moderators can **quarantine** a package or one version: it stays listed, with a warning, while they review it. The Hub's install verdict for it is `deny` with the reason code `quarantined` (and nothing else, unless the evidence is bad too).

Today two things disagree. brok refuses a quarantined package or version before it downloads anything, whatever flag is given ([0033](0033-shard-hub-client-and-lock-version-2.md), step 1), while the Hub's package page keeps the install command under a warning banner. The maintainer decided (2026-12-14) that a quarantined package must be **flagged and must ask the person for a security confirmation**, instead of simply hiding the command. There was no way to say "I have read the warning" that brok could check, record and later show.

## Decision

### 1. Who asks: the Hub warns, brok enforces

- The **Hub** explains and reveals. The details page of a quarantined package or version shows the warning and **no command by default**. A button "I understand the risk, show the command" reveals the command for the version chosen. That click is not a security control (anyone can read the flag in a document); it keeps a copied command from skipping the warning.
- **brok** is the only enforcement point. Without `--allow-quarantined` it refuses, whatever the page showed. With it, brok asks its own question in a terminal and records the answer. A person who never saw the Hub's page still meets the same wording and the same question.

### 2. The opt-in: `--allow-quarantined`

`brok shard install namespace/name[@version] --allow-quarantined` (and `brok hub add`, the alias).

1. **What it opens, and nothing more.** It opens exactly one refusal: the package or the version is `quarantined` and **every** reason of the Hub's `deny` verdict has the code `quarantined`. The same holds for the verdict brok reproduces locally from the public ruleset ([0034](0034-local-verification-of-hub-attestations.md)): a local `deny` for another reason refuses.
2. **It is a separate approval, except in the one guided question of a terminal (section 2a).** The remaining reasons are judged as always. With `--yes`, a `warn` that is left still needs `--allow-unverified` written out. `--allow-quarantined` never implies `--allow-build`, `--accept-permission-changes` or `--force`, and none of them implies it; it implies `--allow-unverified` only through the typed answer of section 2a.
3. **The confirmation.**
   - In a terminal, brok prints the quarantine warning (what quarantine means, the reasons the Hub gave, the digests) and asks the person to **type the package name** (`namespace/name`). Anything else cancels. The usual capability prompt follows, default no.
   - `--yes` approves the usual prompt and does **not** replace the typed question's flag: without `--allow-quarantined` a quarantined package is refused even with `--yes`. `--yes --allow-quarantined` together is the explicit, non-interactive form (the person wrote both words); it skips the typed question and says in the report that the acknowledgement came from the flags.
   - Not a terminal and no `--yes`: refused, as every install.
4. **Not from the editor, not from a link.** `--consent-stdio` and `--allow-quarantined` together are a usage error (exit 2, no events), so the extension cannot pass it and a one-click link cannot carry it ([0041](0041-one-click-install-deep-link-and-editor-consent.md) sections 4 and 6). A quarantined version in the editor flow ends in `error` with the code `moderated`, as today, and the message says to use a terminal. Giving the editor its own confirmation screen needs a new ADR.
5. **Not for updates.** `brok shard update` never installs a quarantined version, and has no such flag. To move to one, install it by name and version with the flag.
6. **`--expect-digest` works with it** (the Hub's command uses both), and nothing else about the install changes: digests, limits, attestation, the second lookup and the permission prompt are the same.

### 2a. Amendment (2026-12-14, brokspace/brok#602): one guided confirmation in a terminal

Maintainer feedback on the first implementation: a quarantined version that also has a leftover `warn` made a person discover two flags, one refusal after the other. Quarantine and the warnings beside it are one decision for the person, so in a terminal they are **one question**. Nothing changes for scripts.

1. **The answer.** In a terminal without `--yes`, `--allow-quarantined` prints one block: the quarantine explanation and the Hub's reasons for it, then the `warn` reasons that are left (the Hub's, and any the public ruleset adds, [0034](0034-local-verification-of-hub-attestations.md)), then the permissions. It asks the person to type `namespace/name` **once**. The answer acknowledges the quarantine **and** the listed `warn` reasons. The capability prompt follows (default no). Anything else cancels and nothing is installed.
2. **What the answer never covers.** A `deny` reason other than `quarantined`, a blocked version, a suspended or delisted package, a moderation word this brok does not know, a digest mismatch, and the `warn` of a package that is **not** quarantined (that still needs `--allow-unverified`). The gate is the same code as before; only the `warn` that sits beside a quarantine is decided by the typed answer instead of a second flag.
3. **`--yes` keeps both flags explicit.** Non-interactive installs need `--allow-quarantined` and, when `warn` reasons are present, `--allow-unverified`. `--yes --allow-quarantined` alone does not accept the warnings: it is refused, and the message names the flag that is missing.
4. **Refusals say the next step in plain words, with one copy-pasteable line.** Without `--allow-quarantined`: in a terminal, the command with `--allow-quarantined` and what brok will ask; from a script, the exact line, for example `brok shard install acme/tool@1.0.0 --yes --allow-quarantined --allow-unverified` (`--allow-unverified` only when a `warn` is present). The line is the last of the message, alone, so it can be copied as it is. The editor protocol gets the terminal form: it cannot carry the answer.
5. **The lock records both, additively.** `quarantined_acknowledged` (time) as before, and `accepted_unverified: true` for the warnings, which is the field `--allow-unverified` already sets. No new field and no lock `version` change; `reasons` keeps every code, so the warnings acknowledged are the ones listed. `brok shard info` and `verify` say "warnings accepted together with the quarantine".
6. **Not from the editor, not from a link.** Unchanged: `--consent-stdio` and `--allow-quarantined` are a usage error, and a quarantined version there ends in `moderated`. The typed answer exists only in the terminal consent step; the library option (`HubInstallOptions::guided_quarantine`) is never combined with the editor protocol (`ask_approvals`) or with `acknowledge_by_flags`.

Alternative considered and not taken: letting a bare `brok shard install` in a terminal start the question without `--allow-quarantined`. The flag is the deliberate act that section 1 relies on (a copied command from a page cannot skip it), and the refusal now tells the person exactly what to run, so the extra step is one copy.

### 3. What stays refused, with no flag

A `blocked` version, a `suspended` or `delisted` package, a `deny` verdict for any reason other than `quarantined` (including a quarantined package that is also, for example, an official one without its signature, or has no source, or whose digest changed), a moderation or decision word this brok does not know, a digest mismatch, a publisher that [0038](0038-third-party-registries-need-verified-and-trusted-publishers.md) does not allow, and every refusal after the download. One-click links stay refused for quarantined versions.

### 4. What `shards.lock` records

`hub.verdict` gains `quarantined_acknowledged`: the UTC time (RFC 3339) of the install, present only when the Hub listed the package or version as quarantined at the second lookup and the person acknowledged it. `decision` stays what the Hub said (`deny`) and `reasons` keeps `quarantined`, so the record is not rewritten to look clean. The field is additive and skipped when absent, so the lock `version` does not change. A brok that predates it ignores the field when it reads the file and drops it the next time it writes the lock: that loses only the marker, never a digest or a permission.

- `brok shard info` prints "installed while quarantined, acknowledged at ...".
- `brok shard verify` adds a note for such a shard, and with `--online` a **problem** when the Hub still (or now) lists the version as quarantined.
- The activity log of the install carries `quarantined_acknowledged` next to `accepted_unverified`.

### 5. What the words say

The refusal (no flag) says: the package or version is quarantined, its moderators are reviewing it and have not found it safe, nothing was installed, the opt-in is `--allow-quarantined` with its own confirmation, and where the documentation is (`docs/shards.md#quarantined-packages`). The terminal warning says the same in the present tense, lists the Hub's reasons, and says that a verdict says which published rules the evidence meets, not that the package is safe. Neither says the package is malicious: quarantine means under review.

### 6. The Hub's contract, and what it does not need

brok reads the **existing** install answer: `packageModeration`, `versionModeration`, `policy.decision` and `policy.reasons[].{code,severity}`. No field is added, so the Hub's API and the public ruleset stay as they are, and brok needs no Hub change to ship. The reason code `quarantined` and its severity `deny` become a public contract of the ruleset: renaming or merging them is a breaking change of `hub-policy` (a new ruleset version, the fixtures of `brok-shard` and an update of this record).

## Consequences

- The Hub and brok agree: the page does not offer the command until the person says they understand, and brok refuses until they say it again, in its own words, in the tool that installs.
- A person who accepts the risk has a command that works, and the lock says so. A script that wants it writes `--yes --allow-quarantined` and is readable in review.
- Release: the opt-in is a new flag, so it needs a brok release. An older brok answers the flag with a usage error (exit 2) and installs nothing, which is the safe failure. The Hub's reveal shows a command that needs that release; the maintainer decides when the Hub deploys it.
- An editor user who wants a quarantined version has to open a terminal, on purpose.
- The two decisions are independent in code: `--allow-quarantined` is checked by the gate and recorded; the typed question is asked by the terminal consent step only.

## Alternatives considered

- **Make quarantine a `warn` verdict** (so `--allow-unverified` covers it). Merges two different claims, "evidence is missing" and "moderators are reviewing a report", behind one flag that scripts already pass, and changes the public ruleset.
- **The Hub asks, brok trusts it** (a token or signed acknowledgement from the page). A page cannot bind a person's decision to a program on their machine, and it would add state to the Hub for nothing.
- **`--yes` alone is enough.** Many scripts pass `--yes`; a quarantined package must not slip in through one.
- **A confirmation screen in the extension.** Possible later; it needs the consent protocol's `needs` list, its own wording and its own ADR. Not now.
- **A new `quarantined` field in the install answer.** The reason code already carries it, and an additive field would not remove the need to read the reasons.
