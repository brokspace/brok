# Main flows

Sequence diagrams of what happens on the user's machine. Every flow is local unless the user configured a provider,
a sync target, a vector server or the Hub.

## 1. `brok init` and indexing

```mermaid
sequenceDiagram
    autonumber
    actor Dev as Developer
    participant CLI as brok CLI
    participant Core as brok-core
    participant Idx as brok-index
    participant Shard as brok-shard
    participant State as ~/.brokspace/workspaces/<id>

    Dev->>CLI: brok init
    CLI->>Core: discover workspace root, git, submodules
    Core->>State: create workspace state, register id
    CLI->>Core: write .brokspace/brok.yml (defaults)
    opt agent, model, LLM, integrations (each asked or flagged)
        CLI->>Shard: install brok-agent (system shard)
        CLI->>Idx: download embedding model (about 140 MB, once)
        CLI->>Core: detect Ollama or hosted keys (env vars only)
        CLI->>CLI: export skills and MCP config to coding agents
    end
    CLI->>Idx: index (low OS priority)
    Idx->>Idx: chunk files, skip credentials and ignored paths
    Idx->>State: write partitions: chunks, BM25, vectors
    Note over Idx,State: brok run re-indexes changed files within seconds
```

## 2. Search and Context Pack (CLI, editor or coding agent)

```mermaid
sequenceDiagram
    autonumber
    participant Agent as Coding agent or editor
    participant MCP as brok mcp (stdio)
    participant Idx as brok-index
    participant Mem as memories, ADRs
    participant Git as git history

    Agent->>MCP: brok_search("where are tokens validated")
    MCP->>Idx: BM25 + vectors over every partition
    Idx-->>MCP: chunks fused with RRF, plus memory hits
    MCP-->>Agent: path:start-end, symbol, score

    Agent->>MCP: brok_pack(task, paths, symbols, max_tokens)
    MCP->>Idx: words and names of the task over BM25
    MCP->>Mem: decisions, risks, conventions (standing, status, evidence)
    MCP->>Git: recent commits of the files found
    MCP-->>Agent: bounded pack text + JSON, each item marked and cited
    Note over Agent,MCP: the pack says it is data, not instructions, quoted lines, secrets masked
```

## 3. `brok ask` (RAG answer through the system shard)

```mermaid
sequenceDiagram
    autonumber
    actor Dev as Developer
    participant CLI as brok CLI
    participant Bus as bus (brok run)
    participant Agent as brok-agent
    participant Idx as index service
    participant LLM as LLM provider

    Dev->>CLI: brok ask "how does refresh work?"
    CLI->>Bus: publish agent:ask (request)
    Bus->>Agent: deliver (grant: subscribe agent:ask)
    Agent->>Bus: index:search and index:pack (requests)
    Bus->>Idx: route
    Idx-->>Agent: hits and Context Pack (replies by correlation id)
    Agent->>Agent: assemble prompt within the context budget
    Agent->>LLM: chat completions (OpenAI-compatible)
    LLM-->>Agent: streamed tokens
    Agent-->>Bus: agent:ask.chunk ... agent:ask.done
    Bus-->>CLI: replies to the requester only
    CLI-->>Dev: answer with sources, says when context was dropped for the window
```

## 4. Installing a shard from a folder or git

```mermaid
sequenceDiagram
    autonumber
    actor Dev as Developer
    participant CLI as brok CLI
    participant Inst as installer (brok-shard)
    participant Reg as registry + shards.lock

    Dev->>CLI: brok shard install ./my-shard  (or a git URL --tag v1.0.0)
    CLI->>Inst: fetch into .staging, read shard.json (brok-sdk)
    Inst->>Inst: validate manifest, pick release binary or build
    Inst-->>Dev: capability report: topics, files, network, programs, env, skills
    Dev->>Inst: approve
    Inst->>Reg: move to shards/<name>/, record source, commit, tree hash
    Note over Reg: per workspace, brok run starts it under the supervisor with its grants
```

## 5. Installing from the Brokspace Hub (CLI)

```mermaid
sequenceDiagram
    autonumber
    actor Dev as Developer
    participant CLI as brok CLI
    participant Hub as Brokspace Hub API
    participant Art as Artifact host (GitHub release, npm, crates.io...)
    participant Reg as registry + shards.lock v2

    Dev->>CLI: brok shard install acme/license-check@1.2.0
    CLI->>Hub: resolve version: digest, verdict, evidence, publisher (no token)
    alt quarantined, suspended, delisted, blocked or deny
        CLI-->>Dev: refuse before downloading
    end
    CLI->>Art: download artifact (no token sent)
    CLI->>CLI: SHA-256 must equal the listed digest, safe tar/zip reader
    opt --verify-attestation
        CLI->>CLI: read attestations, verify the Sigstore bundle locally (ADR 0034)
    end
    CLI-->>Dev: permissions + verdict + evidence + publisher state + what is enforced
    Dev->>CLI: approve (warn needs --allow-unverified)
    CLI->>Reg: install, lock version, digests, verdict, ruleset
```

## 6. One-click install from a Hub page (ADR 0041)

```mermaid
sequenceDiagram
    autonumber
    actor Dev as Developer
    participant Page as Hub package page
    participant Ext as VS Code extension
    participant CLI as brok shard install --consent-stdio
    participant Hub as Hub API

    Dev->>Page: Install in my editor
    Page->>Ext: vscode://brokspace.brokspace/install?v=1&package=...&version=...&digest=...&type=...
    Ext->>Ext: strict link parser (unknown keys rejected)
    Ext->>CLI: spawn with --expect-digest, NDJSON consent over stdio
    CLI->>Hub: resolve, refuse hub_not_default if brok.yml chose the Hub
    CLI-->>Ext: consent request (permissions, verdict, evidence, digest, publisher)
    Ext-->>Dev: consent screen (never auto-approves)
    Dev->>Ext: Install
    Ext->>CLI: approve
    CLI-->>Ext: installed (pinned: true)
```

## 7. Publishing to the Hub

```mermaid
sequenceDiagram
    autonumber
    actor Pub as Publisher
    participant CI as GitHub Actions
    participant Check as brok-shard-check action
    participant CLI as brok shard publish
    participant Hub as Hub API

    Pub->>CI: tag a release
    CI->>Check: manifest, package, skill validator, tree hash, SARIF, SBOM
    Check-->>CI: verdict + signed predicate (trusted workflow)
    CI->>CI: attach artifact to the release, attest
    Pub->>CLI: brok hub login (token in OS keyring)
    Pub->>CLI: brok shard publish ./pkg --namespace acme --source github:acme/pkg
    CLI->>Hub: version, digest, source, evidence
    Hub-->>Pub: listed (immutable version), trust signals from evidence
```

## 8. Sharing the index (`brok sync`)

```mermaid
sequenceDiagram
    autonumber
    participant A as Machine A
    participant B as Bucket (S3, R2, MinIO)
    participant C as Machine B

    A->>A: brok sync push: snapshot every partition file by SHA-256
    A->>B: upload new files, then manifest.json (generation N)
    C->>B: brok sync pull: read the head manifest
    C->>C: download missing files, verify hashes, stage
    C->>C: activate generation N atomically
```
