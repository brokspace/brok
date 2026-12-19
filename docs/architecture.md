# Architecture

This document explains how the pieces of Brokspace fit together. It is aimed
at contributors and shard authors. For the whole ecosystem, the main flows as
diagrams and the Pocket Context design, see [architecture/](architecture/README.md).

## Crates and repositories

```text
brok-sdk  (own repo, crates.io)   protocol · manifest · transport · client
   ▲
   ├── brok-core      workspace discovery, .brokspace/ layout, brok.yml, partitions, git
   ├── brok-bus       event bus: listener, sessions, router actor, token auth / ACL
   ├── brok-index     chunking, Arrow schema, BM25, stores, embeddings, search, index service
   ├── brok-sync      index synchronization through S3, R2 and MinIO: manifests, generations, safe activation (ADR 0032)
   ├── brok-shard     registry, installer, sandbox environment, supervisor, verify confinement
   └── brok-cli       the `brok` binary: one module per subcommand
brok-agent (own repo)            default system shard, depends only on brok-sdk
```

Rules of thumb: library crates use `thiserror`/`anyhow::Result` with context
and never print; only `brok-cli` talks to the terminal. Optional native
backends are cargo features, so the pure-Rust build always works.

## Workspace layout

```text
<workspace>/.brokspace/             what describes the project (commit it)
├── brok.yml                        configuration
├── skills/                         the project's own skills
├── .gitignore                      keeps this machine's files out of git
├── local.yml                       this machine's settings (isolation), ignored by git
├── id                              workspace id (a cuid), ignored by git
├── shards-data/  reports/          files shards and `brok bug` write for you (reports/ moves to the home
│                                   if the .gitignore opts it into git and you have not run `brok trust`)

~/.brokspace/workspaces/<id>/       what brok generates on this machine
├── workspace.json                  which project this is; written last by a migration
├── cache/models/                   ONNX weights + tokenizer (a copy; the shared cache is preferred)
├── databases/
│   ├── .lock                       exclusive writer lock (brok index / brok run)
│   ├── cold/                       root repository partition
│   └── hot/<submodule-id>/         one micro-database per git submodule
│       ├── files.json              manifest: path → sha256, size, mtime, chunk count
│       ├── bm25.bin                BM25 index (postcard)
│       └── chunks.lance/ | CURRENT + chunks-NNNNNNNN.arrow
├── memory/  metrics/  audit/       private memories, usage metrics, shard activity log
├── links/  members/                clones and indexes of linked workspaces and members
├── shards/
│   ├── shards.lock                 provenance + binary sha256 of every shard
│   └── <name>/{shard.json, bin/…}
├── run/                            operator.token (0600), brok.pid, brok.sock (Unix)
└── logs/<shard>.log
```

The home is `~/.brokspace`, or `$BROKSPACE_HOME`. A workspace whose state is still in
`.brokspace/` (made by brok 0.18 or older) keeps working there until it is moved, which
every command does by itself in a git repository when no brok is running in it (`brok migrate` does it on
request). What git tracks stays in the project. See [ADR 0023](adr/0023-workspace-state-in-the-user-home.md).

## Source-control providers

Brok talks to source control through the `SourceControl` trait in `brok-core` (`provider.rs`, [ADR 0015](adr/0015-provider-registry-and-source-control-contract.md)). Git is the built-in, default provider and wraps the same `git` calls as before, so single-repository and Git workflows behave exactly as they did. Using brok never requires configuring a provider.

A provider declares a contract version and its capabilities (`status`, `history`, `submodules`, and later `diff`, `watch`, `worktrees`). Only `is_repository` and `nested_repositories` are required; any other operation on a provider that lacks the capability returns `ProviderError::Unsupported`, never an empty success. The `history` capability lists revisions (a range, paths, dates and a limit) with a summary line and what they changed, never who made them, and reads files as they were; [`brok timeline`](memory.md#timeline) is built on it. Revisions are opaque strings. Provider settings may hold credential references, never secret values.

These call Git directly and are Git-specific on purpose:

- clones of Git links and members (`brok link`, `brok workspace add <url>`), and the Git LFS choice of `brok setup sync`;
- `brok review` and `brok commit`, which need diffs and make commits: the contract has no `diff` operation, and changing a repository is not part of it;
- installing shards and importing skills from a Git URL;
- change tracking in `brok-agent`, which would need the contract in `brok-sdk` ([ADR 0015](adr/0015-provider-registry-and-source-control-contract.md)).

### Adding a provider

An adapter is not selectable yet: every command uses the built-in Git provider, and the registry is only listed by `brok doctor`. Choosing a provider per repository is planned (brokspace/brok#110), so agree on it there before writing one for real use.

1. Implement `SourceControl`. `info`, `is_repository` and `nested_repositories` are required:

   ```rust
   use std::collections::BTreeSet;
   use std::path::Path;

   use brok_core::provider::{CONTRACT_VERSION, ProviderInfo, SourceControl};

   /// Recognises directories that hold a `.example` folder.
   pub struct Example(ProviderInfo);

   impl Default for Example {
       fn default() -> Self {
           Self(ProviderInfo {
               id: "example".into(),
               contract_version: CONTRACT_VERSION,
               capabilities: BTreeSet::new(),
           })
       }
   }

   impl SourceControl for Example {
       fn info(&self) -> &ProviderInfo {
           &self.0
       }

       fn is_repository(&self, dir: &Path) -> bool {
           dir.join(".example").is_dir()
       }

       fn nested_repositories(&self, _root: &Path, _max_depth: usize) -> Vec<String> {
           Vec::new()
       }
   }
   ```

2. Declare a capability (`Status`, `History`, `Submodules`) only when you override its method (`status`, `head_revision`, `submodules`). The default methods return `ProviderError::Unsupported`; never return an empty success instead.
3. Register it with `ProviderRegistry::register`. The id is lowercase letters, digits and dashes; duplicate ids and other contract versions are rejected with a message naming the cause.
4. Keep credentials out of the configuration: refer to them (an environment variable name), never store their values.
5. Test it in `crates/brok-core/src/provider.rs` against the behavior the Git tests pin: repository detection, nested repositories, a repository without commits, and each `Unsupported` path. Run `cargo test -p brok-core`.

Changing `CONTRACT_VERSION` needs a new ADR.

## Indexing pipeline

1. **Walk** with the `ignore` crate (nested `.gitignore`s, global excludes),
   then apply `index.include` / `index.exclude`.
   A change event for one path (from the watcher or a shard) goes through the
   same rules: a path that `.gitignore` excludes, or that lies under an ignored
   folder, is not indexed because an event names it.
2. **Route** each file to the deepest partition containing it
   (`PartitionMap::resolve`).
3. **Skip unchanged files** cheaply: same size and mtime as in `files.json` →
   untouched; otherwise hash the content and compare.
4. **Chunk** in parallel (rayon). OpenAPI and Swagger files become one chunk
   per operation and schema, SQL files one per `CREATE TABLE` / `CREATE VIEW`
   (as text when they cannot be parsed). Rust, Python, JavaScript, TypeScript,
   Go, Java and C# go through the AST chunker, which emits one chunk per
   definition, attaches doc comments/attributes/decorators, splits large
   containers into a header plus members (`parent` = the container) and
   groups loose top-level code into `preamble` chunks.
5. **Embed** in batches on a blocking thread (`spawn_blocking`) with the
   workspace's model (ADR 0048). `qwen3-embedding-0.6b` (new workspaces): no
   document prefix, queries get a code search instruction; last-token pooling →
   first 768 of 1024 dimensions → L2 normalization; one text per run.
   `nomic-embed-text-v1.5` (workspaces from before, or chosen): `search_document:`
   prefix; mean pooling → layer norm → Matryoshka truncation → L2 normalization.
   Both store 768 dimensions, so the store schema is the same; the partition
   manifest records the model, and a partition made with another one is
   embedded again.
6. **Write**: delete the file's previous chunks, append the new ones, update
   BM25 and the manifest, then commit atomically. `bm25.bin` is checked when it
   is loaded: a file that is damaged, from another format version or whose parts
   do not agree with each other is discarded with a warning in the log, instead
   of failing a search; `brok index --rebuild` makes the keyword index again. Files are processed in
   batches of 512 so memory stays bounded on large repositories.

`brok index` and `brok run` take an exclusive OS file lock on
`databases/.lock`; readers (`brok search`, `brok status`) never block.

### Stores

Both stores share one Arrow schema (`brok-index/src/schema.rs`): `id`, `path`,
`language`, `kind`, `symbol`, `parent`, `signature`, line and byte ranges,
`file_hash`, `content` and an optional `FixedSizeList<Float16>` `vector`
(`Float32` in indexes created by brok 0.10 and earlier, until rebuilt:
[ADR 0017](adr/0017-compact-vector-storage.md)).

- **LanceDB**: deletes/appends go straight to the table; compaction runs every
  16 writes and an IVF-PQ index with the cosine metric is built past 10 000
  rows. Queries re-rank ten times the wanted results with the stored vectors
  ([measurements](benchmarks.md#vector-index)).
- **Two passes** ([ADR 0018](adr/0018-text-first-indexing.md)): changed files
  are first stored and added to the keyword index without vectors, so they are
  searchable at once. Vectors are then computed and saved about once a minute
  (whole files; a long run that is interrupted resumes from the last save). A
  partition is searched by meaning once 95% of its chunks have a vector. The
  daemon holds the index only while saving, and takes over from a `brok index`
  that was writing when it started.
- **Arrow IPC**: a commit writes only what changed: the new rows in one
  immutable segment file, and the rows that went away in a manifest, then
  flips `CURRENT`. Small segments are merged now and then, and a segment that
  is mostly removed rows is rewritten. Files are memory-mapped and decoded
  zero-copy; immutability is what makes `mmap` sound and lets readers keep an
  old generation (Windows cannot replace a mapped file). Vector search is exact (dot product over
  normalized vectors) up to `index.ann_threshold` chunks (100 000).
- **Approximate vector index** ([ADR 0029](adr/0029-ann-vector-index-for-the-built-in-store.md)): above that
  size, each big segment (8 192 vectors or more) gets a sidecar `<segment>.ann`, an HNSW graph of links only
  (128 bytes a row); the vectors are read from the mapped segment, so there is no second copy. A search goes
  through the graph of every segment that has one, skipping removed rows, scans the segments that have none
  (small new ones, or any whose graph is missing, damaged, made for other data or measured below 90% recall
  when built), and merges. A sidecar belongs to one immutable segment, so it cannot go stale: a merge writes a
  new segment and graph, and saving a file changes only a small segment and the removed-row marks. Graphs are
  written before the manifest is published, built in row order with seeded levels (the same data gives the same
  file), and `index.ann: off` or an index without graph files searches exactly, as before. Old brok versions
  ignore the files.

## Search

For each partition: BM25 top-k and vector top-k (when the partition has
vectors of the right size) → Reciprocal Rank Fusion (`k = 60`), normalized so
that rank 1 in every list scores 1.0. Partitions other than the focus (the
partition of the current directory) are multiplied by `search.cold_weight`.
The final top-k chunk ids are materialized from their stores.

## Event bus

- **Transport**: Unix domain socket at `<state>/run/brok.sock` (falls back
  to `$XDG_RUNTIME_DIR` for long paths) or the named pipe
  `\\.\pipe\brok-<hash of the workspace path>`. Frames are a 4-byte big-endian
  length plus JSON, capped at 16 MiB.
- **Handshake**: `Hello{protocol, name, version, token}` → `Welcome{session,
  identity, context}` or `Error`. Tokens are 256-bit random, stored hashed.
- **Router**: a single actor task owns all state, so routing is lock-free.
  Delivery uses bounded queues and `try_send`: a slow client loses events (and
  is logged) rather than stalling everyone.
- **Semantics**: topic patterns (`file:*`), `source` stamped by the bus,
  `system:*` reserved and broadcast, request/reply via `correlation_id` routed
  only to the requester (a bounded table with a 15 minute TTL).

### Built-in participants

| Participant | Identity | Publishes | Subscribes |
|---|---|---|---|
| CLI (`brok ask`, `brok bus`, `brok search`) | `operator` | any non-system topic | `*` |
| Index service | `brok-index` | `index:*` | `file:changed`, `index:search`, `index:pack` |
| Shards | their manifest name | `publishes_to` | `subscribes_to` |

### Well-known topics

| Topic | Payload | Direction |
|---|---|---|
| `file:changed` | `{changed: [path], deleted: [path]}` | agent → index (and anyone) |
| `index:search` / `index:search.result` | `SearchRequest` / `SearchResults` | request/reply |
| `index:pack` / `index:pack.result` | `PackRequest` / `PackReply` ([Context Pack](memory.md#context-packs)) | request/reply |
| `index:updated` | counts and duration | index → anyone |
| `agent:ask` | `{prompt, provider?, context_chunks?}` | CLI → agent |
| `agent:ask.chunk` / `.done` / `.error` | streamed reply | agent → requester |
| `review:result` | `{path, verdict, summary}` | agent → anyone |
| `system:shutdown` | `{reason}` | runtime → everyone |
| `system:request.cancelled` | `{request}` | runtime → the agent, when the client asking an `agent:ask` leaves before the answer is complete |

Types live in `brok_sdk::payload`.

## Daemon lifecycle

`brok run` is the daemon in the foreground; `brok start` launches the same
process detached (output in `<state>/logs/brok.log`, `brok logs`), and `brok ask`,
`chat`, `review`, `commit` and `skill run` start it on demand. Readiness means
the bus is listening and, when installed, `brok-agent` is connected; the CLI
checks it with a `daemon:status` request.

Start: bind the bus → issue the operator token (`run/operator.token`) → start
the control service (`daemon:status`, `daemon:stop`) → open the index for
writing (falls back to read-only search if the model or lock is unavailable),
catch up on changes made while stopped, and connect the index service → for
each enabled shard, issue a token from its manifest, build its sandbox
environment and supervise it.

Stop (Ctrl+C, or `brok stop` publishing `daemon:stop`): broadcast
`system:shutdown` → shards get 3 seconds to exit, then are killed → index
service stops → bus stops → runtime files removed.

Freshness: `brok-agent` reports dirty files every few seconds and, when a
repository's `HEAD` moves (commit, pull, checkout), the files that differ
between the two commits; root, submodules and nested repositories alike.

Crashing shards restart with exponential backoff (1 s … 30 s); five crashes
within a minute and the supervisor gives up.

## Model workflows

The optional `review` and `panel` workflows live in brok-agent (`src/orchestrate/`), not in this repository
([ADR 0022](adr/0022-orchestration-boundary.md)). brok owns `llm.providers` and `llm.roles`, and `brok ask
--workflow` only puts the name in the request; the agent routes, limits and runs the steps. Off by default.
The experimental [local classifier](local-llm.md#the-experimental-local-classifier) is also the agent's, behind a
build feature. The MCP server has no tool that asks a model, so workflows are reached through `brok ask`.

## Memory profile

- Text-only search (embeddings disabled or model missing): BM25 postings in
  memory plus memory-mapped chunk data; typically a few tens of MB.
- Semantic search loads the quantized model once per process: about 1.2 GB
  resident for `qwen3-embedding-0.6b` (614 MB of weights), about 0.4 GB for
  `nomic-embed-text-v1.5` (137 MB). Run `brok run` and searches reuse its already-loaded model through
  the bus instead of loading their own.
- Indexing streams files in batches; the Arrow store keeps staged batches in
  memory until commit, LanceDB writes per batch.
