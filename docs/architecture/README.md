# Brokspace architecture

How the Brokspace organization fits together: what each repository is for, how the `brok` runtime is built, how the
main flows run, and where Pocket Context and the context engine (GraphRAG) will plug in. For the crates and the on-disk layout in
more detail, see [../architecture.md](../architecture.md).

| File | What it covers |
|---|---|
| [01-ecosystem.md](01-ecosystem.md) | Every repository, its role, language and how they depend on each other |
| [02-brok-internals.md](02-brok-internals.md) | The crates of `brok`, the on-disk layout, the index, memory and the bus |
| [03-flows.md](03-flows.md) | Sequence diagrams: init and index, search and packs, `brok ask`, shard install (local, git, Hub, one-click), sync, publish |
| [04-pocket-context-and-graphrag.md](04-pocket-context-and-graphrag.md) | **Planned**: Pocket Context authoring, compile, install, indexing, and the graph engine |

Status words follow [concepts](../concepts.md): **available** (shipped and tested) or **planned** (designed or tracked, not in
the product). Snapshot: brok 0.28.1, brok-agent 0.13.1, brok-sdk 0.7.0, VS Code extension 0.16.0 (2026-12-14).

## Diagram conventions

All diagrams are Mermaid, rendered by GitHub and by any Mermaid-capable docs site. The same palette is used everywhere:

```mermaid
flowchart LR
    core["Core runtime"]:::core
    contract["Public contract"]:::contract
    shard["Shard or skill"]:::shard
    app["Editor or app"]:::app
    hub{{"Trust and distribution"}}:::hub
    store[("Local store")]:::store
    ext["Outside Brokspace"]:::ext
    planned["Planned"]:::planned

    classDef core fill:#1f6feb,stroke:#0b3d91,color:#ffffff,stroke-width:2px
    classDef contract fill:#8957e5,stroke:#4c2889,color:#ffffff,stroke-width:2px
    classDef shard fill:#2da44e,stroke:#116329,color:#ffffff,stroke-width:2px
    classDef app fill:#bf8700,stroke:#7d4e00,color:#ffffff,stroke-width:2px
    classDef hub fill:#cf222e,stroke:#82071e,color:#ffffff,stroke-width:2px
    classDef store fill:#0e7490,stroke:#164e63,color:#ffffff,stroke-width:2px
    classDef ext fill:#57606a,stroke:#24292f,color:#ffffff,stroke-width:1px
    classDef planned fill:#ffffff,stroke:#8c959f,color:#57606a,stroke-width:2px,stroke-dasharray: 5 4
```

Shapes: rectangles are programs, cylinders are stored data, hexagons are trust and distribution, dashed boxes are
planned. Solid arrows are calls or data flow; dotted arrows are optional or planned.
