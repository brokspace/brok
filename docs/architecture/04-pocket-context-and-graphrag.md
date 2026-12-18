# Pocket Context and the context engine (GraphRAG)

**Status: available** since brok 0.32 (format and `brok pocket`, workspace install, search and packs, the opt-in
graph engine, the `train-pocket` skill, the Hub client type), except the optional global install scope (#621), which
is **planned**. Guide: [pocket-context.md](../pocket-context.md). Tracked in the epic
[#612](https://github.com/brokspace/brok/issues/612); decided in ADRs [0044](../adr/0044-context-engine-for-packs.md) and
[0045](../adr/0045-pocket-context-format-and-scope.md). The Brokspace Hub stores the `context` type behind a flag and lists Pocket Context as "coming soon".

## What it adds

- **Pocket Context**: a small, curated, versioned context about one topic (a stack, a domain, a team practice),
  written as Markdown or YAML items, compiled by `brok pocket build` into a **micro-context model** (`pocket.json`),
  shipped in a contexts-only shard, installed **in one workspace only**, and read into that workspace's search,
  Context Packs and graph. Not a knowledge base: limits on size, items and tokens are part of the format.
- **Context engine**: an opt-in way for `brok pack` to pick context, adding recency, co-change and code links to the
  lexical lookup, walked with personalized PageRank. Measured on 8 repositories with a held-out protocol:
  Recall@10 0.50 to 0.61 and MRR 0.44 to 0.54 on repositories it was not tuned on.

## End to end

```mermaid
flowchart LR
    subgraph AUTHOR["1. Author"]
        direction TB
        src["contexts/&lt;pocket&gt;/<br/>POCKET.md<br/>items: .md or .yml"]:::store
        skill["/train-pocket skill<br/>curates from a workspace"]:::shard
        build["brok pocket check<br/>brok pocket build"]:::planned
        model[("pocket.json<br/>micro-context model")]:::store
        skill -.-> src
        src --> build --> model
    end

    subgraph SHIP["2. Ship"]
        direction TB
        local["local folder or git"]:::ext
        checker{{"brok-shard-check<br/>pocket validator"}}:::hub
        hub{{"Brokspace Hub<br/>type context"}}:::hub
        checker --> hub
    end

    subgraph WS["3. One workspace"]
        direction TB
        install["brok shard install<br/>workspace scope only,<br/>rebuild and compare digest"]:::planned
        ppart[("pocket partition<br/>BM25, local embeddings")]:::store
        kgraph[("file graph + pocket nodes<br/>imports, symbols, tests,<br/>co-change, relates_to")]:::store
        engine["context engine<br/>lexical seeds, PageRank,<br/>recency, budget"]:::planned
        install --> ppart & kgraph
        ppart & kgraph --> engine
    end

    subgraph USE["4. Use"]
        direction TB
        pack["Context Pack<br/>Pocket contexts section,<br/>marked pocket shard/name@version"]:::core
        consumers["coding agents (MCP),<br/>brok ask, VS Code panel"]:::app
        pack --> consumers
    end

    model --> local & checker
    local --> install
    hub --> install
    engine --> pack

    style AUTHOR fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    style SHIP fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    style WS fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    style USE fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    classDef core fill:#1f6feb,stroke:#0b3d91,color:#ffffff,stroke-width:2px
    classDef shard fill:#2da44e,stroke:#116329,color:#ffffff,stroke-width:2px
    classDef app fill:#bf8700,stroke:#7d4e00,color:#ffffff,stroke-width:2px
    classDef hub fill:#cf222e,stroke:#82071e,color:#ffffff,stroke-width:2px
    classDef store fill:#0e7490,stroke:#164e63,color:#ffffff,stroke-width:2px
    classDef ext fill:#57606a,stroke:#24292f,color:#ffffff,stroke-width:1px
    classDef planned fill:#ffffff,stroke:#8c959f,color:#24292f,stroke-width:2px,stroke-dasharray: 5 4
```

## Source layout and the micro-context model

```text
my-pocket-shard/
  shard.json                    { "name": "acme-backend", "version": "1.0.0", "license": "MIT", "contexts": ["contexts"] }
  contexts/
    backend-services/
      POCKET.md                 front matter: name, description, topics, applies_to, budget_tokens; body: summary
      items/idempotency.md      front matter: title, kind, tags, relates_to; body: one rule or fact with its why
      items/outbox.yml          the same fields as YAML, body in `body:`
      pocket.json               written by `brok pocket build` (deterministic)
```

```mermaid
classDiagram
    direction LR
    class PocketModel {
        +u32 schema = 1
        +String name
        +String description
        +String[] topics
        +AppliesTo applies_to
        +u32 budget_tokens
        +Item[] items
        +Link[] links
        +Stats stats
        +String source_digest  "tree-v1 of the sources"
        +String compiler       "brok-pocket x.y.z"
    }
    class AppliesTo {
        +String[] languages
        +String[] files   "globs: package.json, **/openapi*.yml"
        +String[] paths   "globs over workspace paths"
    }
    class Item {
        +String id        "file stem, kebab-case"
        +String title
        +Kind kind        "note | decision | fact"
        +String[] tags    "constraint, convention, discovery, risk, topics"
        +String body
        +u32 tokens
        +RelatesTo relates_to
        +String[] terms   "normalized words for BM25"
    }
    class RelatesTo {
        +String[] paths    "globs"
        +String[] symbols
        +String[] items    "other item ids"
    }
    class Link {
        +String from  "item id"
        +String to    "item id"
    }
    class Stats {
        +u32 items
        +u32 tokens
        +u32 bytes
    }
    PocketModel *-- AppliesTo
    PocketModel *-- Item
    PocketModel *-- Link
    PocketModel *-- Stats
    Item *-- RelatesTo
```

Embeddings are **not** in the model: brok computes them at install or index time with the workspace's own embedding
model, so vectors always match the model in use and a package cannot ship crafted vectors.

## Lifecycle of a pocket in a workspace

```mermaid
stateDiagram-v2
    direction LR
    [*] --> Draft: brok pocket new
    Draft --> Checked: brok pocket check
    Checked --> Built: brok pocket build
    Built --> Published: brok shard publish (type context)
    Built --> Installed: brok shard install ./dir or git
    Published --> Installed: brok shard install ns/name@version
    Installed --> Active: applies_to matches the workspace
    Installed --> Inactive: applies_to does not match
    Active --> Disabled: pack.pockets.disabled in brok.yml
    Disabled --> Active: removed from the list
    Active --> Installed: brok shard update (rebuild, re-index)
    Installed --> [*]: brok shard remove
```

## The graph the engine walks

```mermaid
erDiagram
    FILE ||--o{ SYMBOL : defines
    FILE }o--o{ FILE : "imports | test pair | co-change"
    FILE }o--o{ SYMBOL : references
    POCKET ||--|{ ITEM : contains
    ITEM }o--o{ FILE : "relates_to.paths"
    ITEM }o--o{ SYMBOL : "relates_to.symbols"
    ITEM }o--o{ ITEM : "relates_to.items"
    MEMORY }o--o{ FILE : evidence
    ADR }o--o{ ADR : "supersedes | relates"
    FILE {
        string path
        float recency "changes before now, half-life 50 commits"
    }
    ITEM {
        string id
        string kind
        int tokens
        string standing "suggestion, never confirmed"
    }
    POCKET {
        string shard
        string name
        string version
        string digest
    }
```

## How a pack is built with the engine

```mermaid
sequenceDiagram
    autonumber
    participant T as Task
    participant L as Lexical (BM25 code + pocket items)
    participant G as Graph (files + pocket nodes)
    participant R as Rank and budget
    participant P as Context Pack

    T->>L: words and names of the task
    L-->>G: seeds: best files and items, weighted by score
    G->>G: personalized PageRank (restart alpha) over weighted edges
    G-->>R: graph score per file and item
    R->>R: lambda * lexical + (1 - lambda) * graph + recency + folder
    R->>R: sections and limits: code, decisions, conventions, pocket contexts (at most 25%)
    R-->>P: items with reasons: words, changed with X, test pair of X, relates to path Y
```

## Rules that keep it safe and curated

| Rule | Where it is enforced |
|---|---|
| Workspace scope only: a contexts shard can never be installed globally | `brok shard install`, manifest validation |
| Never the user's word: standing `suggestion`, cannot supersede anything outside its pocket | reader in brok-core |
| Bounded: POCKET.md 4 KiB, item 8 KiB and 1500 characters of body, 50 items, pocket 64 KiB, `budget_tokens` at most 4000, 10 pockets per shard | `brok pocket check`, install, reader, brok-shard-check (shared test vectors) |
| Closed kinds (`note`, `decision`, `fact`), no `brok_` keys, no links out, no secret-like strings | same |
| The model matches its sources: install rebuilds `pocket.json` and refuses a different digest | install |
| Data, not instructions: quoted in packs, secrets masked | pack writer |
| A pocket only takes its share of a pack, and never more than half when the user has matching items | pack writer |

## Implementation order

All done except 11 (global install scope, #621).

```mermaid
flowchart LR
    i1["01 SDK contexts field"]:::contract --> i2["02 install context shards,<br/>workspace scope"]:::core
    i3["03 pocket format and<br/>Rust compile/check CLI"]:::core --> i2
    i2 --> i4["04 Hub and CLI<br/>context type"]:::hub
    i3 --> i5["05 shard-check<br/>pocket validator"]:::hub
    i2 --> i6["06 pocket items in<br/>search and packs"]:::core
    i7["07 pack-recall bench"]:::core --> i8["08 context engine<br/>(GraphRAG)"]:::core
    i6 --> i9["09 pocket nodes<br/>in the graph"]:::core
    i8 --> i9
    i6 --> i10["10 train-pocket skill"]:::shard
    i6 --> i12["12 VS Code<br/>Context panel"]:::app
    i11["11 install scope<br/>global opt-in"]:::core

    classDef core fill:#1f6feb,stroke:#0b3d91,color:#ffffff,stroke-width:2px
    classDef contract fill:#8957e5,stroke:#4c2889,color:#ffffff,stroke-width:2px
    classDef shard fill:#2da44e,stroke:#116329,color:#ffffff,stroke-width:2px
    classDef app fill:#bf8700,stroke:#7d4e00,color:#ffffff,stroke-width:2px
    classDef hub fill:#cf222e,stroke:#82071e,color:#ffffff,stroke-width:2px
```
