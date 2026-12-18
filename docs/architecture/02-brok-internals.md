# Inside `brok`

`brok` is one Rust binary built from a Cargo workspace. Libraries never print; only `brok-cli` talks to the terminal.
Native backends (tree-sitter, ONNX Runtime, LanceDB) sit behind cargo features so a pure-Rust build always works.

## Crates

```mermaid
flowchart TB
    cli["brok-cli<br/>the brok binary, one module per subcommand<br/><code>src/cmd/*</code>, MCP server, daemon, UI"]:::core

    subgraph LIBS["Libraries"]
        direction LR
        corec["brok-core<br/>workspace discovery, brok.yml,<br/>partitions, git, memory, knowledge,<br/>ADRs, verify, trust, secrets"]:::core
        index["brok-index<br/>chunking, Arrow schema, BM25,<br/>embeddings, stores, hybrid search,<br/>Context Packs, timeline, insights"]:::core
        bus["brok-bus<br/>listener, sessions, router actor,<br/>token auth, topic ACLs"]:::core
        shard["brok-shard<br/>registry, installer, Hub client,<br/>attestations, supervisor,<br/>sandbox, confinement, telemetry"]:::core
        skills["brok-skills<br/>embedded skills, import,<br/>check, recommend"]:::core
        sync["brok-sync<br/>index snapshots to<br/>S3, R2, MinIO"]:::core
    end

    sdk["brok-sdk<br/>manifest, protocol, client"]:::contract
    bench["brok-bench<br/>resource benchmarks<br/>(developer tool)"]:::ext

    cli --> corec & index & bus & shard & skills & sync
    index --> corec
    shard --> corec
    shard --> sdk
    bus --> sdk
    skills --> corec
    sync --> corec
    bench -.-> index

    style LIBS fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    classDef core fill:#1f6feb,stroke:#0b3d91,color:#ffffff,stroke-width:2px
    classDef contract fill:#8957e5,stroke:#4c2889,color:#ffffff,stroke-width:2px
    classDef ext fill:#57606a,stroke:#24292f,color:#ffffff,stroke-width:1px
```

| Crate | Owns | Notable modules |
|---|---|---|
| `brok-core` | Workspace model and everything on disk that is not the index | `workspace.rs`, `config.rs`, `partition.rs`, `memory.rs`, `knowledge.rs`, `adr.rs`, `verify/`, `review/`, `secrets.rs`, `state.rs` |
| `brok-index` | Retrieval | `chunk/` (tree-sitter AST, text, OpenAPI, SQL), `bm25.rs`, `embed/` (Qwen3-Embedding or nomic via ONNX), `store/` (Arrow, LanceDB, ANN), `qdrant.rs`, `search.rs`, `pack.rs`, `context.rs`, `memory.rs`, `timeline.rs` |
| `brok-bus` | The local event broker hosted by `brok run` | `router.rs`, `session.rs`, `auth.rs` |
| `brok-shard` | Shard lifecycle and trust | `manifest.rs`, `install.rs`, `hub.rs`, `hub_install.rs`, `hub_policy.rs`, `attest/`, `registry.rs`, `supervisor.rs`, `sandbox.rs`, `os_sandbox.rs`, `confine/`, `treehash.rs`, `telemetry.rs` |
| `brok-skills` | Agent Skills shipped in the binary and from skill shards | `import.rs`, `check.rs`, `recommend.rs` |
| `brok-sync` | `brok sync push and pull`: generations, manifests, staged activation, encryption | `engine.rs`, `remote.rs`, `manifest.rs`, `crypto.rs` |
| `brok-cli` | Commands, daemon, MCP server, terminal UI | `cmd/*.rs`, `daemon.rs`, `integrations.rs`, `ui.rs` |

## Where things live on disk

```mermaid
flowchart LR
    subgraph PROJECT["Project folder (the workspace)"]
        direction TB
        cfg["<code>.brokspace/brok.yml</code><br/>configuration, no secrets"]:::store
        shared[("<code>.brokspace-memory/</code><br/>shared memories, committed")]:::store
        adr[("<code>docs/adr/*.md</code><br/>ADR files, read only")]:::store
        conv[("AGENTS.md, CLAUDE.md,<br/>GLOSSARY.md, CONTRIBUTING.md")]:::store
    end
    subgraph STATE["Workspace state: ~/.brokspace/workspaces/&lt;id&gt;/"]
        direction TB
        db[("databases/cold, databases/hot/&lt;id&gt;<br/>index partitions")]:::store
        mem[("memory/<br/>private memories")]:::store
        sh[("shards/&lt;name&gt;/ + shards.lock<br/>installed shards")]:::store
        misc[("cache, logs, metrics, run,<br/>links, members, audit")]:::store
    end
    subgraph USER["User configuration directory"]
        direction TB
        glob[("memory/<br/>global memories")]:::store
        ucfg[("config.yml, secrets,<br/>Hub tokens in keyring")]:::store
    end
    vault[("Obsidian vault<br/>optional")]:::store

    brok["brok"]:::core --> PROJECT & STATE & USER
    brok -.-> vault

    style PROJECT fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    style STATE fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    style USER fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    classDef core fill:#1f6feb,stroke:#0b3d91,color:#ffffff,stroke-width:2px
    classDef store fill:#0e7490,stroke:#164e63,color:#ffffff,stroke-width:2px
```

`BROKSPACE_HOME` moves `~/.brokspace`, `BROK_CONFIG_DIR` the user configuration directory, `BROK_MODELS_DIR` the
model cache. Installed shards are **per workspace**: there is no global shard install today.

## The index

```mermaid
flowchart LR
    files["Workspace files<br/>(git-aware, credentials excluded)"]:::ext
    chunk["Chunker<br/>tree-sitter AST, Markdown,<br/>OpenAPI, SQL, text"]:::core
    parts[("Partitions<br/>cold: root repository<br/>hot: each submodule")]:::store
    bm25[("BM25")]:::store
    vec[("Vectors<br/>768-dim embeddings, int8 models;<br/>ANN above 100 000 chunks")]:::store
    qd[("Qdrant replica<br/>optional")]:::store
    rrf["Hybrid search<br/>Reciprocal Rank Fusion"]:::core
    pack["Context Pack<br/>words and names, no model,<br/>bounded, cited"]:::core
    know[("Memories, ADRs,<br/>git history")]:::store

    files --> chunk --> parts
    parts --> bm25 & vec
    vec -.-> qd
    bm25 & vec --> rrf
    bm25 --> pack
    know --> pack
    know --> rrf

    classDef core fill:#1f6feb,stroke:#0b3d91,color:#ffffff,stroke-width:2px
    classDef store fill:#0e7490,stroke:#164e63,color:#ffffff,stroke-width:2px
    classDef ext fill:#57606a,stroke:#24292f,color:#ffffff,stroke-width:1px
```

- **Hybrid search** (`brok search`, MCP `brok_search`) fuses BM25 and vector rankings; it falls back to BM25 when
  embeddings are off. `--scope workspace` adds Meta Workspace members.
- **Context Packs** (`brok pack`, MCP `brok_pack`, bus `index:pack`) gather decisions, risks, conventions, code and
  recent commits for one task, within a token limit, with no model, network or daemon. Code is found by the words and
  names of the task over BM25 (no call graph, no embeddings). Same input, same pack.
- **Memory** is Markdown with front matter in four scopes (`private`, `shared`, `global`, `obsidian`). The engineering
  knowledge model (ADR 0027) works out each item's **standing** (`suggestion`, `repository`, `confirmed`) and
  **status** (`active`, `needs-review`, `stale`, `superseded`) and links it to **evidence**.

## The bus and shards

```mermaid
flowchart LR
    op["Operator<br/>brok CLI"]:::core
    subgraph RUN["brok run (daemon)"]
        direction TB
        router["Router actor<br/>topics and patterns"]:::core
        acl["Grants<br/>from manifest capabilities"]:::core
        sup["Supervisor<br/>start, restart, health,<br/>metrics, OTLP opt-in"]:::core
        idx["Index service<br/>index:search, index:pack"]:::core
    end
    a["brok-agent<br/>agent:ask, file:changed"]:::shard
    s["Other shards"]:::shard
    sb["Sandbox env, Landlock on Linux<br/>declared vs enforced"]:::hub

    op -- "token auth" --> router
    a <--> router
    s <--> router
    router --- acl
    sup --> a & s
    sb -.- a & s
    router <--> idx

    style RUN fill:#f6f8fa,stroke:#d0d7de,stroke-width:1px,color:#24292f
    classDef core fill:#1f6feb,stroke:#0b3d91,color:#ffffff,stroke-width:2px
    classDef shard fill:#2da44e,stroke:#116329,color:#ffffff,stroke-width:2px
    classDef hub fill:#cf222e,stroke:#82071e,color:#ffffff,stroke-width:2px
```

A shard is described by `shard.json`: identity, entrypoint and runtime (native or a command such as `python3`),
`skills` directories, topics to publish and subscribe, filesystem, network, programs and environment permissions,
build and release binaries. A skill shard has `skills` and no entrypoint. The bus authenticates every session and
enforces topic grants; filesystem and network permissions are enforced by the OS only where the Linux sandbox is on
(ADR 0030), and shown as declared elsewhere (ADR 0037).

## Integrations

| Integration | How | Status |
|---|---|---|
| Coding agents | `brok mcp` (stdio MCP: search, pack, decisions, timeline, memory, insights) and `brok skill export` | available |
| LLM providers | `llm.providers` in `brok.yml`, any OpenAI-compatible endpoint; local fallback chain; agent CLIs as models | available |
| Git | source-control provider contract, Git is the only adapter | available |
| Object storage | `brok sync` to S3, R2, MinIO | available |
| Vector server | Qdrant replica (opt-in) | available |
| Engineering-context and agent-execution providers | contracts in brok-agent | planned |
