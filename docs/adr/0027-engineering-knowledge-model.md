# 0027. Engineering knowledge: prefixed front matter on memory files, and a file can only lower its own standing

- **Status**: Accepted
- **Date**: 2026-12-07
- Issue: brokspace/brok#369 (epic brokspace/brok#365; related: brokspace/brok#370 to brokspace/brok#375,
  brokspace/vscode#142)

**Accepted.** The maintainer approved this record as proposed on 2026-12-07. It is built in steps: first only the
rewrite rules, which ship in a release of their own: decision 9 (every scope keeps unknown keys, and an unknown `kind`
when the write sets none), and the two refusals to rewrite of decisions 1 and 10 (a newer `brok_schema`; invalid front
matter, with its warning but not yet a standing or status). Nothing writes a key of this record before that release is
out. The context below describes the code before that first step.

## Context

brokspace/brok#369 asks for a versioned, backward-compatible knowledge model on top of the memory front matter, and
for this record first. The maintainer allowed writing it while brokspace/brok#178 is open.

### What the code does today

Read on `staging` (`crates/brok-core/src/memory.rs` unless said otherwise):

- A memory is a Markdown file with YAML front matter: `title`, `kind`, `tags`, `created`, `updated`, `source`. Notes
  in the `obsidian` scope also get `id`, `aliases`, `related` and `files`, and keep unknown properties. There is no
  schema version, status or evidence.
- `kind` is a closed set (`note`, `decision`, `fact`, `session`, `handoff`; `link` is never a file).
- A save builds the front matter anew (in the vault it carries `aliases` and unknown properties over).
  `brok memory add --id` and `brok_memory_save` with `id` replace title, kind, tags and body with what they were given.
- Search is BM25 over the files, outside the chunk store (`crates/brok-index/src/memory.rs`). `brok search`,
  `brok ask` and the MCP tools `brok_search` and `brok_memory_search` receive memories as search hits;
  `brok_memory_recent` lists them (`crates/brok-cli/src/cmd/mcp.rs`).
- `brok memory list`, `add` and `show` print the `Memory` struct with `--json`; `memory search --json` prints the
  `SearchHit` type of `brok-sdk`.
- `brok-agent` does not read or write memory files; it sees memories only as search hits.
- The VS Code extension writes no memory file. It calls `brok memory`, rewrites only its own session memories by id,
  and opens other files in the editor (`src/memory.ts`, `src/core/brok.ts`).

### What an older brok does with a newer file

Tested with the released 0.21.0 binary on Linux, on files carrying keys it does not know (`schema`, `status`,
`evidence`, `supersedes`, a user property) and a comment. `memory.rs` on `staging` differs from that release only in
secret masking.

| Case | Result |
|---|---|
| Read a file with unknown keys | The keys are ignored and do not appear in `--json`. |
| Rewrite it in `private`, `shared` or `global` (`add --id`, MCP save with `id`) | **Every unknown key and comment is gone.** |
| Rewrite it in `obsidian` | Unknown keys survive; comments and key order do not. |
| `memory export --obsidian` of a file with unknown keys | The new note does not have them. |
| `kind: constraint` (a value it does not know) | **The whole front matter is ignored**: title from the file name, `note`, no tags, dates from the file. A rewrite in the vault then drops the unknown keys too. |
| One known key of the wrong type, a duplicated key, or git conflict markers in the front matter | The same: the whole front matter is ignored, with no message. |

So new values for `kind`, or a new type for an existing key, would break older readers, and anything a safety rule
depends on must survive in keys that older versions write: `source` is one.

### Corrections to the "current state" of the epic and the issue

- `docs/adr/` held 27 records (0000 to 0026) before this one, not 24.
- The `domain-modeling` skill writes `- Status: accepted | superseded by [NNNN]`, while this repository's records use
  `- **Status**: Accepted`. brokspace/brok#371 has to read both.
- `source` in practice is `cli`, `mcp`, `vscode` or `vscode-chat` (and `brok.yml` for link entries). `ide` appears
  only in help text.
- The other claims hold. (The source-control contract names a `History` capability and has `head_revision`, but no
  method that lists revisions yet.)

## Decision

### 1. One version key, written only when needed

`brok_schema: 1`. A file without it is version 0 and stays valid. brok writes it only together with another key of
this record, so plain notes do not change. The number grows only when a key is removed or changes meaning; adding one
does not. brok reads what it knows from a higher version and **refuses to rewrite** the file ("update brok").

### 2. The new keys carry a `brok_` prefix

A vault note may already have properties named `status` or `type` (a test of brok itself keeps `status: accepted` as
the user's), and Obsidian gives a property name one type across the whole vault. Prefixed names stay out of the way.
The existing keys keep their names and types.

```yaml
---
title: Orders are idempotent per cart id
kind: decision
tags: [checkout, constraint]
created: 2026-12-01T10:00:00Z
updated: 2026-12-07T09:30:00Z
source: cli
brok_evidence:
- file:src/orders.rs#L10-40
- commit:1a2b3c4
brok_schema: 1
brok_supersedes:
- 20261101-orders-may-retry
brok_verified: 2026-12-07T09:30:00Z
---
```

| Key | Value | Absent means |
|---|---|---|
| `brok_origin` | `inferred` (an agent or a heuristic wrote it) or `repository` (copied from a repository) | nothing is claimed against the file |
| `brok_status` | `needs-review`, `stale` or `superseded` | `active` |
| `brok_verified` | RFC 3339 date of the last confirmation | never confirmed explicitly |
| `brok_supersedes` | list of references to items this one replaces | none |
| `brok_relates_to` | list of references | none |
| `brok_evidence` | list of references to code, commits and documents | none |
| `brok_export` | set by `memory export --obsidian` on its own copies (brok 0.22), owned only in the vault; it does not bring `brok_schema` with it | not a copy brok may replace |

All four scopes store the same keys. In Obsidian they are text and list properties; title-named notes, `aliases`,
wikilinks, `related` and `files` behave as before, and a renamed note keeps its keys and its `id`.

A reference to an item is `<id>` (same scope) or `<scope>:<id>`, never a file name. A note written by hand in the vault
without an `id` is known by its file name, so renaming it leaves references to it unresolved. There is no stored
`superseded_by`: it is computed from `brok_supersedes`, so replacing a decision never edits the old file.

Left out on purpose: `confidence` (nothing produces it without a model; brokspace/brok#375 can add it with the first
heuristic that does), a `reviewed` date next to `verified`, and dismissals and review signals (brokspace/brok#373).

### 3. `kind` does not grow

`constraint`, `convention`, `discovery` and `risk` are **tags** with a reserved meaning. Every brok already keeps,
shows and searches tags, while a new `kind` value makes an older one lose the whole front matter. A rationale is the
body of a `decision`, not a type.

### 4. Evidence is a list of strings

`<type>:<target>`, optionally followed by a space and `@<algorithm>:<hex>` (the fingerprint). Types: `file`, `symbol`,
`commit`, `pr`, `test`, `doc` and `memory`.

```text
file:src/auth.rs#L10-40          symbol:src/auth.rs#verify_token       symbol:verify_token
commit:1a2b3c4                   pr:https://github.com/acme/shop/pull/12
test:tests/auth.rs#rejects_expired_token
doc:docs/adr/0003-tokens.md      memory:shared:20261101-orders
```

Obsidian does [not support nested properties](https://help.obsidian.md/properties) in its properties view, and one
line per link also merges better in git than a block per link. A reference holds no content. A path is relative to the
workspace with `/`; an absolute one or one with `..` is reported and ignored. Entries of an unknown type are kept and
shown as such. brokspace/brok#369 reads, keeps and shows the list; adding links, what the fingerprint is made of and
resolving them (`resolved`, `moved`, `unresolved`, never stored) are brokspace/brok#370. `files` and `related` stay
derived output for Obsidian.

### 5. Status: stated by people, computed by brok, never rewritten by brok

The states are `active`, `needs-review`, `stale` and `superseded`.

- A person sets them by editing the file or with a command (`brok memory mark`, designed with brokspace/brok#373). A
  committed file may state them about itself.
- **brok never writes a status on its own.** What it works out (changed evidence, age, supersession) is computed when
  reading and reported with the reason. Running a check never changes a file.
- No MCP tool changes the status of an existing item, or confirms or dismisses anything. brokspace/brok#373 lets an agent do so "recorded as inferred"; here an agent can only propose, by saving a suggestion.
- An item is shown as `superseded` when another one that counts names it in `brok_supersedes`. It counts only if it is
  not a suggestion and its standing (below) is at least that of the target: a file from a repository cannot retire one
  of your private or global items. A suggestion shows as "replacement proposed". References of an item from a linked
  workspace or a member stay inside that workspace. Forgetting the newer item brings the older one back.
- Superseded and stale items stay listed and searchable. Ranking does not change here.

### 6. Standing is worked out by brok: `confirmed`, `repository` or `suggestion`

`.brokspace-memory/` arrives with a clone, and agents save memories. So no key in a file can say "the user confirmed
this". brok computes the standing, and **what a file says can only lower it, never raise it**:

1. `suggestion` if `source` is `mcp` or `brok_origin` is `inferred`.
2. Otherwise `repository` if `brok_origin` is `repository`, or the file is not in a folder of your own.
3. Otherwise `confirmed`: a person wrote it or accepted it.

Folders of your own are the workspace's private memories in your home, your global memories and the memory folder of
your vault. A folder inside a project is repository content whatever its scope (a private memory folder that git tracks,
or one not migrated yet, stays in the project, [0023](0023-workspace-state-in-the-user-home.md)), and so is everything
from a linked workspace or a member. `source: mcp` alone is enough for `suggestion`, so memories agents saved before this record are
suggestions too, and so is one an older brok let an agent overwrite.

A committed file therefore cannot be `confirmed`, retire your items or pass off an agent's text as yours. For a team,
the review of the pull request is what accepts a shared item; brok keeps **no list of confirmations on the side**.

This is not protection from a program running as you: it can edit your files or run brok. The documentation says so.

`session` memories and `link` entries are not knowledge items: they get no new keys and no standing.

### 7. What agents may and may not do (MCP)

- `brok_memory_save` writes `brok_origin: inferred`. It takes no argument for origin, status or verification, and
  ignores one that is sent.
- With `id`, it replaces **suggestions only**. For anything else it answers with an error that says to save a new item
  with `supersedes`, which has no effect until a person confirms it.
- A **new** item asked for in `global` is saved in `private`, and the answer says so: the epic does not allow inferred
  knowledge into every workspace without confirmation. `private`, `shared` and `obsidian` work as today (a vault that
  several workspaces use shows the suggestion, marked, in each of them).
- `brok_memory_save` also accepts `supersedes` and `relates_to` (and `evidence` with brokspace/brok#370).

### 8. Confirming

`brok memory confirm <id> [--scope S]` asks in a terminal and needs `--yes` without one, like other approvals
([0019](0019-validation-profiles-and-approval.md)). It removes `brok_origin`, sets `source` to the confirming client
and sets `brok_verified`. `--to global` also moves the item there. There is no MCP tool for it, and built-in skills
never run it. The editor runs it after the user's click (brokspace/vscode#142).

On a shared item it edits the committed file, so the team sees it in the diff; the standing there stays `repository`.

A save through brok that changes the title or body of an item removes `brok_verified`. A rewrite keeps the standing
claim of the file it replaces: a file that was a suggestion gets `brok_origin: inferred` written down even if the new
`source` is not `mcp`. No write replaces a `confirmed` item unless a person asked for that item to be replaced.

### 9. Writing keeps what it does not know

Every scope keeps unknown keys on rewrite, not only `obsidian`. brok changes the keys it owns and carries the rest.
Comments and key order are still not kept. A `kind` brok does not know is also kept by a write that does not set the
kind. **This ships in a release of its own, before any release writes a key of this record**, to shorten the time in
which an older brok can drop one.

A copy made by `memory export --obsidian` carries the keys, and a copy of a shared item gets
`brok_origin: repository` (a suggestion stays `inferred`), so copying into your vault confirms nothing.

### 10. Old, hand-edited and malformed files

- **No migration.** Version 0 files read as today and are rewritten only when somebody saves them.
- **Keys are read one by one.** A bad value costs that key, not the file, and is reported by `brok memory show` and
  `brok doctor`. An unknown `kind` reads as `note`.
- A doubtful value never helps the file: an unknown `brok_origin` is `suggestion`, an unknown `brok_status` is
  `needs-review`, a reference that does not resolve has no effect.
- A front matter that is not valid YAML (a typo, a duplicated key, conflict markers): the body stays searchable as
  today, with standing `suggestion`, status `needs-review` and a warning, and **brok refuses to rewrite the file**.
  The issue asked for such a record to be skipped; hiding text that is found today would be worse.
- A file without front matter stays a valid note.

### 11. `--json`, MCP and search: additions only

- `memory list`, `add` and `show` gain `standing` and `status`, and, when present, `verified`, `supersedes`,
  `superseded_by`, `relates_to`, `evidence` (`{type, target, fingerprint}`) and `warnings`. No existing field changes,
  and no new value appears in `kind`.
- `memory search --json` adds `standing` and `status` to each hit in `brok-cli`. `SearchHit` in `brok-sdk` and the bus
  do not change. brokspace/brok#370 decides how `brok search --json` carries evidence.
- In text (MCP answers, hit `signature` and one line at the top of hit `content`, which reaches `brok ask`), brok
  marks only what asks for caution: `suggestion`, `needs-review`, `stale`, `superseded`. It never writes "confirmed"
  into text, so a note that imitates a mark can only make itself look weaker. Programs use the JSON fields.
- `brok status --json` does not change. The extension ignores fields it does not know.

### 12. Merging shared memories in git

One file per item stays the unit, and brok adds no merge driver. Nothing computed is stored, so checks and indexing
make no diffs; superseding touches only the new file; lists have one entry per line. Two people editing one item get
an ordinary conflict. Two branches creating the same title on the same day get the same file name and an add/add
conflict, to be resolved by renaming one. A file left with conflict markers is handled as in decision 10. Do not use
`merge=union` on these files: it can duplicate keys and make the front matter invalid.

## Compatibility

| | Older brok (0.21.0) | brok with this model |
|---|---|---|
| Version 0 file | as today | as today, with computed `standing` and `status` |
| File with `brok_*` keys, read | keys ignored: no marks, a superseded item looks active | all keys |
| Same file, rewritten by it | `private`, `shared`, `global`: keys lost. `obsidian`: kept | kept |

The remaining holes, all from software already released: a rewrite loses `brok_supersedes` and the status; a rewrite
in the vault keeps `brok_verified` although the text changed; and its export into the vault drops `brok_origin`, so a
shared item copied by it counts as yours (a suggestion saved by an agent still does not, through `source: mcp`).

## What later steps get

- brokspace/brok#370: the evidence grammar; it adds writing, fingerprints and resolution.
- brokspace/brok#371: status and `brok_supersedes`. An ADR file is a read-only item of standing `repository`;
  `Proposed` maps to `suggestion` and `Superseded by` to `superseded`. The files stay the source of truth.
- brokspace/brok#372: `standing` and `status` to choose and label what goes in a pack.
- brokspace/brok#373: the states and `brok_verified`; it adds signals, `mark`, review and dismissals.
- brokspace/brok#374 and brokspace/brok#375: `created`, `brok_verified`, `brok_supersedes` and the tags. Status changes
  carry no date of their own; for shared items git has it. Retrieval counts belong in metrics, not in the files.
- brokspace/vscode#142: the JSON fields and `brok memory confirm`. The extension reimplements none of the rules.

## Consequences

- Existing memories saved over MCP start to show as suggestions.
- An agent can no longer overwrite a memory a person wrote, or add a new global one.
- Teammates see a shared item as `repository`, never as `confirmed`.
- No second store, no new storage engine, no model and no `brok-sdk` change.
- `docs/memory.md`, `docs/obsidian.md` and `docs/integrations.md` describe the keys, the standing and the JSON.

## Tests the implementation needs

Version 0 fixtures (with and without front matter, Obsidian, vault) read as before; unknown keys survive every write
path; a committed file with any combination of keys is never `confirmed` and never supersedes a private or global
item; MCP cannot raise a standing or replace a non-suggestion; each malformed case above; the 0.21.0 rewrite cases as
fixtures.

## Not verified

- Obsidian itself was not run; what it does with properties comes from its help pages.
- Rewrites were tested on Linux with 0.21.0 only. From the history, releases before 0.9.0 do not keep unknown keys
  in the vault either.
- The extension and `brok-agent` were read, not run. Git merge behaviour is the usual one and was not tried.

## Alternatives

- **Unprefixed names** (`schema`, `status`, `origin`), as the issue wrote them: shorter, but they take over
  properties people may already use in Obsidian.
- **New values of `kind`**: rejected in decision 3.
- **`origin: confirmed` stored and believed**: any repository or agent could write it.
- **A local record of confirmations** (content hashes in the user configuration, as `brok trust` does): it would let
  one user mark a shared item `confirmed` on one machine. It is a second place to keep and lose, and nothing in the
  epic needs it yet.
- **Maps in `brok_evidence`**: easier to extend, but Obsidian does not edit them.
- **A sidecar file or a database for the metadata**: ruled out by the epic.

## Maintainer decisions (2026-12-07)

All approved as proposed.

1. **Version**: `brok_schema: 1`, written only with other new keys; a newer version is read and never rewritten.
2. **Names**: all new keys start with `brok_` (this differs from the issue).
3. **Types**: `kind` stays closed; `constraint`, `convention`, `discovery` and `risk` are tags; no `rationale` type.
4. **Fields now**: origin, status, verified, supersedes, relates_to and the evidence shape; `confidence`, `reviewed`,
   signals and dismissals wait; `superseded_by` is computed.
5. **Evidence**: a list of one-line strings.
6. **Lifecycle**: four states, set by people; brok computes and reports, and never writes one by itself.
7. **Trust**: standing is computed, a file can only lower it, a repository file is never `confirmed`, and there is no
   local list of confirmations.
8. **Agents**: MCP saves are suggestions (old `source: mcp` ones too), replace only suggestions, new global ones go
   to private, and agents cannot confirm, dismiss or change a status (this differs from brokspace/brok#373).
9. **Confirming**: `brok memory confirm`, with a prompt or `--yes`; not over MCP.
10. **Rollout**: keep unknown keys in every scope, released before anything writes the new ones.
11. **Compatibility**: no migration; keys read one by one; invalid files stay searchable, are reported and are not
    rewritten (this differs from the issue's "skipped").
12. **Output**: additive JSON, warnings only in text, no `brok-sdk` change.
13. **Git**: one file per item, nothing computed stored, no merge driver.
