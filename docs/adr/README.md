# Architecture decision records

One file per decision, numbered, in the format described in [0000](0000-record-architecture-decisions.md). These records apply to every repository in the brokspace organization.

| ADR | Decision | Status |
|---|---|---|
| [0000](0000-record-architecture-decisions.md) | Record architecture decisions | Accepted |
| [0001](0001-polyrepo-with-brok-sdk-as-contract.md) | Polyrepo with brok-sdk as the shared contract | Accepted |
| [0002](0002-native-backends-behind-cargo-features.md) | Native backends behind default-on cargo features | Accepted |
| [0003](0003-local-event-bus-with-capability-acls.md) | Local event bus with token auth and topic ACLs | Accepted |
| [0004](0004-advisory-filesystem-and-network-sandbox.md) | File system and network permissions are advisory for now | Accepted (opt-in Landlock on Linux: 0030) |
| [0005](0005-agent-skills-format-for-skills.md) | Agent Skills (SKILL.md) as the skill format | Accepted |
| [0006](0006-mcp-stdio-server-for-coding-agents.md) | MCP stdio server for coding agents | Accepted |
| [0007](0007-lancedb-remote-feature-workaround.md) | LanceDB `remote` feature workaround | Accepted (temporary) |
| [0008](0008-supabase-as-hub-backend.md) | Supabase as the Shard Hub backend | Accepted |
| [0009](0009-federated-distribution-and-distribution-provider.md) | Federated distribution behind a `DistributionProvider` | Accepted |
| [0010](0010-trust-model-and-attestations.md) | Trust model: independent signals and verifiable evidence | Accepted |
| [0011](0011-brok-shard-check-as-a-separate-rust-project.md) | `brok-shard-check` as a separate Rust project | Accepted |
| [0012](0012-shard-manifest-and-lockfile-compatibility.md) | Compatibility rules for `shard.json` and `shards.lock` | Accepted |
| [0013](0013-open-core-and-repository-boundaries.md) | Open core and repository boundaries | Accepted |
| [0014](0014-meta-workspace-extends-linked-workspaces.md) | Meta Workspace extends linked workspaces | Accepted |
| [0015](0015-provider-registry-and-source-control-contract.md) | Provider registry and a capability-based source-control contract | Accepted |
| [0016](0016-remote-obsidian-vaults-by-mirroring.md) | Remote Obsidian vaults: mirror them with a shard, keep core off the network | Accepted |
| [0017](0017-compact-vector-storage.md) | Store vectors as float16, keep 768 dimensions | Accepted |
| [0018](0018-text-first-indexing.md) | Index text first, then add vectors in saved batches | Accepted |
| [0019](0019-validation-profiles-and-approval.md) | `brok verify`: validation profiles run only after approval | Accepted |
| [0020](0020-isolated-workspaces.md) | Isolated workspaces keep one client's data in that client's workspace | Accepted |
| [0021](0021-default-chunk-store.md) | The built-in store becomes the default, once writes and search are fixed | Accepted |
| [0022](0022-orchestration-boundary.md) | Model orchestration lives in brok-agent, bounded and off by default | Accepted |
| [0023](0023-workspace-state-in-the-user-home.md) | Machine-local workspace state lives in the user home, not in the project | Accepted |
| [0024](0024-pr-intelligence-boundaries.md) | PR Intelligence: a deterministic review in `brok review`, published by a separate trusted job | Accepted |
| [0025](0025-optional-confinement-for-verify.md) | Confining `brok verify`: a WebAssembly sandbox everywhere, a Landlock write limit on Linux | Accepted |
| [0026](0026-optional-qdrant-backend.md) | Optional Qdrant backend: a search replica of the local index, connected per machine | Accepted (built in steps) |
| [0027](0027-engineering-knowledge-model.md) | Engineering knowledge: prefixed front matter on memory files, and a file can only lower its own standing | Accepted |
| [0028](0028-resource-profiles.md) | Resource profiles bound indexing memory by batches, and the embedding model can leave memory when idle | Accepted |
| [0029](0029-ann-vector-index-for-the-built-in-store.md) | An approximate vector index for the built-in store: one HNSW graph per big segment | Accepted |
| [0030](0030-landlock-for-shard-permissions.md) | Landlock enforces shard file system permissions on Linux, opt-in, with an honest status | Accepted |
| [0031](0031-review-gate-accepted-findings-baseline.md) | Review gate: an accepted findings baseline, read from the base revision | Accepted |
| [0032](0032-index-synchronization-protocol.md) | Index synchronization: immutable objects, a manifest per generation, a conditional head | Accepted |
| [0033](0033-shard-hub-client-and-lock-version-2.md) | The Shard Hub client verifies everything locally and records it in `shards.lock` version 2, only when needed | Accepted |
| [0034](0034-local-verification-of-hub-attestations.md) | Verify the attestation of a Hub artifact locally, offline, and reproduce the Hub's verdict | Accepted |
| [0035](0035-local-first-shard-run-metrics.md) | Local first metrics of shard runs (memory, CPU, outcome), before any export | Accepted |
| [0036](0036-enterprise-boundary-contracts-and-deprecation.md) | Enterprise boundary: a list of public contracts, a deprecation policy and a sample consumer | Accepted |
| [0037](0037-macos-and-windows-stay-unsupported-for-now.md) | macOS and Windows: no shard sandbox yet, and what a future one must prove | Accepted |
| [0038](0038-third-party-registries-need-verified-and-trusted-publishers.md) | Third party registries: only from publishers the Hub lists as verified and trusted | Accepted |
| [0039](0039-opt-in-otlp-export-without-the-opentelemetry-sdk.md) | Opt-in OTLP export of the supervisor, written on `reqwest`, without the OpenTelemetry SDK | Accepted |
| [0040](0040-hub-access-tokens-in-the-keyring.md) | Hub access tokens: keyring storage per Hub, never an argument, never sent where a repository points | Accepted |
| [0041](0041-one-click-install-deep-link-and-editor-consent.md) | One-click install: the `brokspace://` deep link and the editor consent protocol | Accepted |
| [0042](0042-quarantined-packages-need-an-explicit-acknowledgement.md) | Quarantined packages need an explicit, recorded acknowledgement (`--allow-quarantined`) | Accepted |
| [0043](0043-community-submission-from-the-cli.md) | Community submission from the CLI: `brok shard submit` is anonymous by construction, `publish` stays the authenticated path | Accepted |
| [0044](0044-context-engine-for-packs.md) | An opt-in context engine for Context Packs: recency, co-change and code links over the lexical lookup | Accepted |
| [0045](0045-pocket-context-format-and-scope.md) | Pocket Context: a curated micro-context model, compiled from Markdown or YAML, installed per workspace | Accepted |
| [0046](0046-token-efficiency-routing.md) | Token-efficiency routing: local retrieval first, an optional worker second, usage that is never invented | Accepted |
| [0047](0047-integration-registry-and-brok-integration.md) | MCP integrations: a vetted reference registry, `brok integration`, and brok.yml as the single source of truth | Accepted |
| [0048](0048-qwen3-embedding-default-for-new-workspaces.md) | Qwen3-Embedding-0.6B (ONNX int8, 768-dim Matryoshka) as an opt-in embedding model | Accepted |
| [0049](0049-embedding-model-loaded-on-demand-by-default.md) | The embedding model is loaded on demand and freed when idle by default | Accepted |
| [0050](0050-opt-in-loopback-http-endpoint.md) | An opt-in, read-only HTTP endpoint on the loopback address | Accepted |
