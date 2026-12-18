# The Brokspace ecosystem

Brokspace is a local-first platform: it indexes a development workspace, runs small event-driven **shards** on a local
**bus**, and connects the workspace to coding agents and LLMs through **integrations** and **skills**. The core stays
small; domain behaviour lives in shards and skills (`SCOPE.md`). Every repository is MIT licensed, except the Hub
repositories, which are private.

## The map

```mermaid
flowchart TB
    dev(["Developer"]):::ext

    subgraph APPS["Editors and apps"]
        direction LR
        vscode["vscode<br/>VS Code and Open VSX extension<br/><i>TypeScript</i>"]:::app
        obsplug["brok-obsidian plugin<br/>search from a vault<br/><i>TypeScript</i>"]:::app
        desktop["Desktop and Raycast<br/>launcher and extension"]:::planned
    end

    subgraph CORE["Core runtime"]
        brok["brok<br/>CLI, index, bus, shard runtime,<br/>built-in skills, MCP server<br/><i>Rust</i>"]:::core
    end

    subgraph CONTRACT["Public contract"]
        sdk["brok-sdk<br/>protocol, shard.json, Rust client<br/>+ TypeScript, Python, Java SDKs"]:::contract
    end

    subgraph SHARDS["Shards and skill shards"]
        direction LR
        agent["brok-agent<br/>system shard: tracking,<br/>review, RAG answers<br/><i>Rust</i>"]:::shard
        apiwatch["brok-api-watch<br/>API change impact<br/><i>Rust</i>"]:::shard
        obsshard["brok-obsidian<br/>vault mirror<br/><i>Rust</i>"]:::shard
        fde["brok-fde<br/>FDE skills"]:::shard
        dock["brok-dock<br/>local infra skills"]:::shard
        template["brok-shard-template<br/>starting point<br/><i>Rust, Python, TS, Java</i>"]:::shard
    end

    subgraph TRUST["Trust and distribution"]
        direction LR
        hub{{"Brokspace Hub<br/>catalog, evidence, publish<br/><i>private, Alpha</i>"}}:::hub
        check{{"brok-shard-check<br/>manifest, skills, tree hash,<br/>SARIF, SBOM, attestations"}}:::hub
        pkgs{{"homebrew-brok, APT,<br/>crates.io, npm, releases"}}:::hub
    end

    subgraph DOCS["Docs and community"]
        direction LR
        website["website<br/>brokspace.org docs<br/><i>React Router, Vite</i>"]:::app
        github[".github<br/>profile, health files"]:::ext
    end

    subgraph OUTSIDE["Outside Brokspace"]
        direction LR
        agents["Coding agents<br/>Claude Code, Codex, Cursor,<br/>Copilot, Windsurf"]:::ext
        llm["LLM providers<br/>OpenAI-compatible: Ollama,<br/>LM Studio, hosted APIs"]:::ext
        git["git"]:::ext
        bucket[("S3, R2, MinIO")]:::store
        qdrant[("Qdrant<br/>optional")]:::store
        mcpremote["Remote MCP servers<br/>Hub Connectors"]:::ext
    end

    dev --> APPS
    dev -- "brok CLI" --> brok
    APPS -- "spawn brok, parse --json" --> brok
    brok -- "bus: Unix socket or named pipe" --> SHARDS
    sdk -. "contract for every shard" .-> SHARDS
    sdk -. "contract" .-> brok
    agents -- "MCP stdio, exported skills" --> brok
    agent -- "chat completions" --> llm
    brok --> git
    brok -- "brok sync" --> bucket
    brok -. "vector server" .-> qdrant
    brok -- "search, install, publish" --> hub
    template -- "CI" --> check
    check -- "verdict, evidence" --> hub
    hub -. "Connectors" .-> mcpremote
    pkgs -- "install brok" --> dev
    website -. "copies docs/" .-> brok

    style APPS fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    style CORE fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    style CONTRACT fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    style SHARDS fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    style TRUST fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    style DOCS fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    style OUTSIDE fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    classDef core fill:#1f6feb,stroke:#0b3d91,color:#ffffff,stroke-width:2px
    classDef contract fill:#8957e5,stroke:#4c2889,color:#ffffff,stroke-width:2px
    classDef shard fill:#2da44e,stroke:#116329,color:#ffffff,stroke-width:2px
    classDef app fill:#bf8700,stroke:#7d4e00,color:#ffffff,stroke-width:2px
    classDef hub fill:#cf222e,stroke:#82071e,color:#ffffff,stroke-width:2px
    classDef store fill:#0e7490,stroke:#164e63,color:#ffffff,stroke-width:2px
    classDef ext fill:#57606a,stroke:#24292f,color:#ffffff,stroke-width:1px
    classDef planned fill:#ffffff,stroke:#8c959f,color:#57606a,stroke-width:2px,stroke-dasharray: 5 4
```

## Repositories

| Repository | Role | Language | Key paths | Status |
|---|---|---|---|---|
| [brok](https://github.com/brokspace/brok) | The `brok` binary: workspace discovery, index and hybrid search, memory and Context Packs, local bus, shard registry and supervisor, Hub client, built-in skills, MCP server, sync | Rust | `crates/`, `skills/`, `docs/`, `docs/adr/` | available |
| [brok-sdk](https://github.com/brokspace/brok-sdk) | The contract between brok and shards: wire protocol, `shard.json` manifest and schema, async Rust client; thin SDKs for TypeScript (npm), Python and Java | Rust, TS, Python, Java | `src/manifest.rs`, `shard.schema.json`, `docs/protocol.md`, `sdks/` | available |
| [brok-agent](https://github.com/brokspace/brok-agent) | The system shard: change tracking, pre-index review, RAG answers for `brok ask`, Context Pack use, runs, agent-execution provider contract | Rust | `src/ask.rs`, `src/pack.rs`, `src/context.rs`, `src/orchestrate/`, `src/agent_exec/` | available |
| [vscode](https://github.com/brokspace/vscode) | Editor extension for VS Code, Cursor and Windsurf (Open VSX): search, chat, memory, levels, runs, shards, Hub install links with a consent screen | TypeScript | `src/core/brok.ts` (CLI bridge), `src/core/install-*.ts`, `src/chat.ts` | available |
| [brok-obsidian](https://github.com/brokspace/brok-obsidian) | Shard that mirrors a remote Obsidian vault read-only, plus the Obsidian plugin that searches Brokspace | Rust, TypeScript | `src/`, `plugin/` | available |
| [brok-api-watch](https://github.com/brokspace/brok-api-watch) | Shard: warns which Meta Workspace members an API change may affect | Rust | `src/` | available |
| [brok-fde](https://github.com/brokspace/brok-fde) | Skill shard for Forward Deployed Engineers | Markdown | `skills/` | available |
| [brok-dock](https://github.com/brokspace/brok-dock) | Skill shard: map and run the local infrastructure of the workspace's repositories | Markdown, shell | `skills/` | available |
| [brok-pocket](https://github.com/brokspace/brok-pocket) | Context shard starter: Pocket Contexts for dev environments and the `train-pocket` skill (installable once context shards land, #613) | Markdown, shell | `contexts/`, `skills/` | planned |
| [brok-shard-template](https://github.com/brokspace/brok-shard-template) | Template for new shards (Rust, with Python, TypeScript and Java variants), CI with brok-shard-check | Rust | `src/`, `variants/` | available |
| [brok-shard-check](https://github.com/brokspace/brok-shard-check) | Reproducible checks for shards and skills: manifest, package, skill validator, canonical tree hash, JSON, SARIF, SBOM, Sigstore attestations, GitHub Action | Rust | `src/checks.rs`, `src/skills.rs`, `src/treehash.rs` | available |
| hub (private) | Brokspace Hub: catalog, publishers, evidence, trust signals, publish API (Supabase: Postgres, Auth, Edge Functions, PGMQ) | TypeScript, SQL | private | Alpha |
| [homebrew-brok](https://github.com/brokspace/homebrew-brok) | Homebrew tap for `brok` and `brok-agent` | Ruby | `Formula/` | available |
| [website](https://github.com/brokspace/website) | brokspace.org and docs (English and Portuguese), synced from `brok/docs` | TypeScript | `app/`, `content/` | available |
| [example-nestjs](https://github.com/brokspace/example-nestjs) | Example workspace to try search, ask, review and commit | TypeScript | | available |
| [.github](https://github.com/brokspace/.github) | Organization profile and community health files | | | available |
| [ide](https://github.com/brokspace/ide) | Former Brokspace IDE | TypeScript | | discontinued (replaced by the editor extensions) |

## How the repositories depend on each other

```mermaid
flowchart LR
    sdk["brok-sdk<br/>crates.io"]:::contract
    brok["brok"]:::core
    agent["brok-agent"]:::shard
    others["brok-api-watch<br/>brok-obsidian<br/>brok-shard-template"]:::shard
    skills["brok-fde<br/>brok-dock"]:::shard
    vscode["vscode"]:::app
    check{{"brok-shard-check"}}:::hub
    hub{{"Brokspace Hub"}}:::hub
    web["website"]:::app

    sdk -- "Rust dependency" --> brok
    sdk -- "Rust dependency" --> agent
    sdk -- "Rust or language SDK" --> others
    brok -- "runs as a process,<br/>bus protocol" --> agent
    brok -- "runs, bus protocol" --> others
    brok -- "reads SKILL.md" --> skills
    vscode -- "spawns brok, parses --json" --> brok
    check -- "CI action, pinned" --> others
    check -- "evidence" --> hub
    brok -- "HTTP API v1" --> hub
    web -- "pnpm sync-docs" --> brok

    classDef core fill:#1f6feb,stroke:#0b3d91,color:#ffffff,stroke-width:2px
    classDef contract fill:#8957e5,stroke:#4c2889,color:#ffffff,stroke-width:2px
    classDef shard fill:#2da44e,stroke:#116329,color:#ffffff,stroke-width:2px
    classDef app fill:#bf8700,stroke:#7d4e00,color:#ffffff,stroke-width:2px
    classDef hub fill:#cf222e,stroke:#82071e,color:#ffffff,stroke-width:2px
```

Rules that hold across repositories:

- **brok-sdk is the public contract.** Manifest and protocol changes are additive unless an ADR covers the migration;
  a manifest change updates `manifest.rs`, `shard.schema.json` and `brok/docs/shards.md` together.
- **Development is polyrepo side by side.** `brok/scripts/bootstrap.sh` clones the siblings and writes
  `../.cargo/config.toml` so brok builds against the local brok-sdk.
- **Branch flow.** Every repository merges into `staging` by squash PRs; a release PR promotes `staging` to `main`.
  PRs need an approved issue first (issue-first check) and Conventional Commit titles.
- **Decisions** live in `brok/docs/adr/` for the whole organization; rejected ideas in `brok/.out-of-scope/`.

## Brokspace Hub areas and types

```mermaid
flowchart LR
    hub{{"Brokspace Hub<br/>Alpha"}}:::hub
    subgraph SH["Area: Shards"]
        direction TB
        skill["Agent Skills<br/><code>skill</code>"]:::shard
        profile["Agent Profile<br/><code>agent</code>"]:::shard
        tools["Agent Tools<br/><code>shard</code><br/>process on the bus"]:::shard
        pocket["Pocket Context<br/><code>context</code> (proposed)<br/>coming soon"]:::planned
    end
    subgraph IN["Area: Integrations"]
        conn["Connectors<br/><code>integration</code><br/>official remote MCP servers"]:::ext
    end
    hub --> SH
    hub --> IN

    style SH fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    style IN fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    classDef hub fill:#cf222e,stroke:#82071e,color:#ffffff,stroke-width:2px
    classDef shard fill:#2da44e,stroke:#116329,color:#ffffff,stroke-width:2px
    classDef ext fill:#57606a,stroke:#24292f,color:#ffffff,stroke-width:1px
    classDef planned fill:#ffffff,stroke:#8c959f,color:#57606a,stroke-width:2px,stroke-dasharray: 5 4
```

Browsing and installing need no login; publishing does. Packages are filed in 18 categories. Only **Agent Tools** is a
shard in the bus sense (a process); skills and profiles are instructions, Pocket Context is data.
