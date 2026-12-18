# 0045. Pocket Context: a curated micro-context model, compiled from Markdown or YAML, installed per workspace

- **Status**: Accepted (maintainer decision, 2026-12-18)
- **Date**: 2026-12-17
- Issue: brokspace/brok#614 (format and CLI), epic brokspace/brok#612; brokspace/brok-sdk#68 (`contexts` field)
- Related: ADR 0001 (brok-sdk is the contract), 0012 (manifest and lockfile compatibility), 0027 (engineering
  knowledge model), 0033 (Hub client), 0041 (one-click install), 0044 (context engine). The Brokspace Hub lists
  "Pocket Context: coming soon, small contexts that users create or train, integrated within the workspace scope".

## Context

A workspace's context today is its own code, memories, ADRs and history. Knowledge about a stack, a domain or a team
practice (how this team builds REST services, how data pipelines are versioned) has no home: copied into every
repository's `AGENTS.md` it drifts, kept as global memories it reads as the user's own word (standing `confirmed`), and
linking a whole workspace for a handful of notes is heavy. The Hub has a slot for it (Pocket Context, not publishable
yet), but there is no format, no manifest field, no reader and no tool to build one.

Three constraints shape the answer:

1. **Curated, not a knowledge base.** A pocket must stay small enough to be reviewed by a person and to fit a share of
   a Context Pack. Size is part of the format, not a recommendation.
2. **Workspace scope.** A pocket enriches the workspace it was installed in, and only that one.
3. **Untrusted text.** A Hub package is written by someone else and ends up in prompts.

## Decision

### 1. Sources

A contexts shard declares `"contexts": ["contexts"]` in `shard.json` (additive field, brok-sdk; readers that predate it
refuse the manifest, as for `purpose`). Each direct subfolder with a `POCKET.md` is one pocket:

```text
contexts/<pocket>/
  POCKET.md        front matter: name (= folder), description, topics, applies_to, budget_tokens; body: summary
  items/<id>.md    front matter: title, kind, tags, relates_to; body: the item
  items/<id>.yml   the same keys, with the text in `body`
  pocket.json      the compiled model (section 2)
```

- `kind` is closed: `note`, `decision`, `fact` (as memories; `constraint`, `convention`, `discovery`, `risk` are tags).
- `applies_to`: `languages` (names as `brok recommend` detects them), `files` (globs that must exist in the workspace),
  `paths` (globs the pocket is about). Empty means it always applies.
- `relates_to`: `paths` (globs over workspace paths), `symbols`, `items` (ids in the same pocket).
- No `brok_` keys (brok works out standing and status), no links that leave the pocket, no secret-like strings.

### 2. The micro-context model

`brok pocket build` compiles each pocket into `pocket.json`, schema 1, deterministic (same sources, same bytes):
normalized items (id from the file stem, title, kind, tags, body, estimated tokens, `relates_to`, BM25 terms),
item-to-item links, stats, the canonical tree hash (`tree-v1`) of the sources and the compiler version. It is not a
trained model and holds no embeddings: brok computes vectors locally with the workspace's own embedding model.

### 3. Limits (the "curated" contract)

| Limit | Value |
|---|---|
| `POCKET.md` | 4 KiB |
| item file | 8 KiB, body at most 1500 characters |
| items per pocket | 50 |
| sources per pocket | 64 KiB |
| `budget_tokens` | default 1200, at most 4000; the items' estimated tokens must fit it |
| pockets per shard | 10 |

The same limits are enforced by `brok pocket check`, by install, by the reader (an item over a limit is skipped with a
warning) and by brok-shard-check, from shared test vectors.

### 4. Install and scope

- A contexts-only shard runs no process and requests no capability.
- It is installed like any shard (folder, git, Hub) into the **workspace state**; if a global install scope is ever
  added for other shard types, a manifest with `contexts` is refused there.
- Install rebuilds `pocket.json` from the sources and refuses the package when the digest differs, so the model always
  matches the reviewed sources.
- Hub type value `context` (shown as Pocket Context); `brok shard search --type context`; the deep link of ADR 0041
  accepts `type=context`.

### 5. Reading

- Pocket items are indexed in a **pocket partition** of the workspace (BM25, and vectors when embeddings are on).
- They read with standing `suggestion` (or a new `installed` standing, maintainer's choice) and never retire, supersede
  or outrank an item outside their pocket. Every line about them carries `pocket <shard>/<pocket>@<version>`.
- Context Packs get a section "Pocket contexts", at most 25% of the pack and the pocket's `budget_tokens`, with the
  existing rule that up to half of each section's places are held for the user's own items.
- A pocket is active when `applies_to` matches; `pack.pockets.disabled: [shard/pocket]` in `brok.yml` turns one off.
  Nothing needs configuring to use one.
- With the context engine (ADR 0044), items are graph nodes linked to files and symbols through `relates_to`.

## Consequences

- One install command gives a workspace curated stack or team knowledge, marked as third-party everywhere it shows.
- The format is small on purpose: a pocket that grows past the limits must split into topics.
- brok-shard-check needs the same parser and limits: either it depends on a published `brok-pocket` crate, or it
  implements the spec against the shared test vectors (maintainer decision, as for the tree hash).
- Readers older than the release that adds `contexts` refuse contexts shards; packages set `brok` to that version.
