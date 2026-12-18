# Pocket Context: authoring guide

A Pocket Context is a small, curated set of notes, decisions and facts about a stack, a domain or a team practice
("how this team builds REST services"), shipped in a shard and meant to enrich the Context Packs of a workspace. The
format and its limits are decided in [ADR 0045](adr/0045-pocket-context-format-and-scope.md).

Pockets are installed into a workspace with a shard (see [Context shards](shards.md#context-shards)), and `brok pack`
reads them in a "Pocket contexts" section (see [memory.md](memory.md#pocket-contexts)). Search does not return them
yet (brokspace/brok#616).

## Layout

```text
my-shard/
  shard.json              "contexts": ["contexts"]
  contexts/
    backend-services/     one pocket: the folder name is its name (lowercase kebab-case)
      POCKET.md
      items/
        idempotency.md
        outbox.yml
      pocket.json         written by `brok pocket build`
```

`POCKET.md`:

```markdown
---
name: backend-services
description: How to build HTTP services that are safe to retry.
topics: [backend, api]
applies_to:
  languages: [Go, Rust]            # as `brok recommend` names them
  files: [go.mod, Cargo.toml]      # globs; without `/` they match a file name in any folder
  paths: ["services/**"]           # globs over workspace paths
budget_tokens: 1200                # default 1200, at most 4000
---

A short summary of what the items cover.
```

An item, `items/<id>.md` (the id is the file name):

```markdown
---
title: Writes that can be retried take an idempotency key
kind: fact                         # note, decision or fact
tags: [constraint, api]            # constraint, convention, discovery and risk are tags
relates_to:
  paths: ["src/api/**"]
  symbols: [create_order]
  items: [outbox]                  # other items of this pocket
---

POST endpoints accept an `Idempotency-Key` header and return the stored response on a repeat.
```

The same item as `items/<id>.yml` uses the same keys, with the text in `body`; both compile to the same item.

Quote a YAML value that holds `: ` (for example `description: "Rules: what to do"`), or the front matter does not
parse.

## Limits

| Limit | Value |
|---|---|
| `POCKET.md` | 4 KiB |
| item file | 8 KiB, body at most 1500 characters |
| items per pocket | 50 |
| sources per pocket | 64 KiB |
| `budget_tokens` | default 1200, at most 4000; the items' estimated tokens must fit it |
| pockets per shard | 10 |

Also refused: unknown keys, `brok_` keys (brok works those out), links that leave the pocket (absolute paths, `file:`
URLs, `../` out of the folder; web links are fine), anything that looks like a secret, files that are not UTF-8, and
files the layout has no place for.

## Commands

| Command | Does |
|---|---|
| `brok pocket new <name>` | creates `contexts/<name>/POCKET.md` and one item in the current folder (`--dir <shard>` for another) |
| `brok pocket check [<path>] [--json]` | checks a pocket, a contexts folder or a shard, and reports every problem at once |
| `brok pocket build [<path>] [--json]` | checks, then writes each `pocket.json`; writes nothing when there is a problem |
| `brok pocket preview <path> "<task>" [--json]` | shows which items a pack would take for the task, and whether `applies_to` matches this workspace |

`preview` reads the workspace index manifest only (run `brok index` first); with no index it says so and ranks the
items without checking `applies_to`. Nothing is installed.

Each problem has a stable code (`over_budget`, `invalid_kind`, `external_link`, ...); the list is in
`crates/brok-pocket/src/lib.rs` (`codes`).

## The micro-context model

`pocket.json` (schema 1) holds the pocket's fields, its items sorted by id (title, kind, tags, body, estimated tokens
as `brok pack` estimates them, `relates_to`, BM25 terms), the links between items, counts, the `tree-v1` digest of the
sources and the compiler (`brok-pocket/1`). The same sources give the same bytes on every platform: sources are read
with `\r\n` as `\n`. It holds no embeddings.

## Test vectors

`crates/brok-pocket/tests/vectors/` holds valid pockets with the `pocket.json` they compile to, and invalid ones with
the problem codes they must give. brok-shard-check and the Hub implement the same checks against them.
