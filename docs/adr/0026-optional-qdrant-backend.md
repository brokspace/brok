# 0026. Optional Qdrant backend: a search replica of the local index, connected per machine

- **Status**: Accepted
- **Date**: 2026-12-07
- Issue: brokspace/brok#368 (related: brokspace/brok#367, brokspace/vscode#141)

**Accepted. Built in steps from 2026-12-11.** The maintainer approved this record as proposed on 2026-12-07 and
decided on 2026-12-11 to implement it (see "Implementation notes" at the end). The text below is the design as
approved, including its original wording on timing.

The original decision was: nothing here is to be implemented until someone reports a large workspace (above the
100 000 chunks that [0021](0021-default-chunk-store.md) supports) and its owner wants Qdrant. brokspace/brok#367, a
vector index with no server, comes first.

## Context

brokspace/brok#368 asks for an optional Qdrant backend for very large Meta Workspaces, and for this record first. It
is a design only: nothing here is built.

What the code does today:

- **Two stores behind one enum.** `ChunkStore` (`crates/brok-index/src/store/mod.rs`) dispatches to the built-in Arrow
  store or, with the `lancedb` feature, to LanceDB. `index.store` accepts `auto`, `arrow` and `lancedb`.
- **A store holds everything about a chunk**: id, path, language, symbol, signature, line and byte ranges, file hash,
  source text and vector (`schema.rs`). A chunk id is a truncated SHA-256 of path, byte range and content
  (`chunk/mod.rs`).
- **Search** (`search.rs`) takes BM25 matches from a local index and vector matches from the store, per partition and
  per linked workspace, and fuses them with RRF. Chunk text for the hits is read back from the store. An error from a
  vector search fails the whole search.
- **Embeddings are computed on the machine** (`embed/`: `nomic-embed-text-v1.5` with ONNX Runtime). There is no remote
  embedding provider.
- **A change of store discards the partition.** Opened for writing, a partition made with another store, model or size
  is removed and rebuilt (`partition_index.rs`). `auto` is the exception: it keeps a LanceDB index, or refuses to write
  it when the build cannot ([0021](0021-default-chunk-store.md)).
- **Credentials are references**: `api_key_env` (a variable name) or `api_key_secret` (a name in the local secret
  store) ([0015](0015-provider-registry-and-source-control-contract.md)). A repository's `brok.yml` cannot send an LLM
  key or a question to an unexpected server until its user agrees; the agreement is kept in the user configuration
  directory (`crates/brok-core/src/trust.rs`).
- **Local-first** (`SCOPE.md`): nothing leaves the machine unless the user configured a provider or a sync target.

## Whether to build it now

**No.** The design is accepted and brokspace/brok#368 stays open; it is built when someone reports a workspace above
the supported size and wants the server they already run.

| | Built-in, exact | LanceDB build | Qdrant (this record) |
|---|---|---|---|
| Available | now | now, built from source | not built |
| Search p50, 100 000 chunks | 27 ms, peak 197 MB | 14 to 26 ms, 39 to 97 MB | not measured |
| Search p50, 400 000 chunks | 176 to 311 ms, 1.2 to 1.7 GB | 39 to 66 ms, 57 to 124 MB | not measured |
| Cost | none | 18 to 44 min build, 161 to 235 MB binary (default: 2 to 5 min, 18 to 52 MB) | a server to run, and data leaves the machine |

Numbers from [benchmarks.md](../benchmarks.md#chunk-stores-with-and-without-lancedb) (GitHub-hosted runners, one run
each, synthetic vectors). The built-in figure for 100 000 chunks is from the Linux runner on 2026-12-02, after
brokspace/brok#309; the one for 400 000 is from 2026-12-01, before it, and was not measured again. The LanceDB figures
are from 2026-12-01. With real embeddings the LanceDB index recalled about 99%
([Vector index](../benchmarks.md#vector-index)). The binaries of release 0.21.0, without LanceDB, are 27 to 60 MB.

- Nobody has reported a workspace above 100 000 chunks. ADR 0021 waits for such a report before adding a vector index,
  and brokspace/brok#367 (a pure-Rust ANN index) is parked for the same reason. `SCOPE.md` asks for an observed
  problem; brokspace/brok#368 describes a possible one.
- The performance problem already has a local answer (LanceDB). A better one, with no server, is brokspace/brok#367,
  which would help every large workspace. It should come before Qdrant.
- Qdrant saves less than it seems to. Each machine still chunks and embeds everything, keeps the text and the BM25
  index, and (decision 3) keeps the vectors on disk. What it can save is the time and memory of scanning vectors.
  The memory of the BM25 index at these sizes is not measured.

## Decision

### 1. What leaves the machine: vectors and opaque ids

Per chunk, brok sends the vector, a point id and a partition tag. For each semantic search it sends the query vector.
It sends **no chunk text, path, symbol, signature, language, line number, file hash or branch**.

- The point id is a UUID made from `SHA-256(local random key || chunk id)`. The chunk id itself is a hash of path and
  content, which would let anyone with access to the server test a guess. The mapping back is built locally.
- The partition tag is a hash of the partition id. It keeps submodule names out of plain sight, but can be guessed.

**This is not anonymous, and the documentation must say so.** The model is public, so whoever reads the server can
embed a candidate text and see whether something close to it is there. Research recovers text from embeddings: Morris
et al., [Text Embeddings Reveal (Almost) As Much As Text](https://arxiv.org/abs/2310.06816), report recovering 92% of
32-token inputs exactly (for the encoders they studied; `nomic-embed-text` was not checked). Treat the server as one
that holds the source: secrets written in code are part of what the vectors encode. The server also sees how many
chunks change, when, and when you search.

Sending text or paths is rejected: brok would not use them (BM25 and the hits are local), and it would turn a
partial disclosure into a copy of the source.

### 2. Local-first: opt-in twice

The server is contacted only when **both** are true: `index.store: qdrant`, and the user connected this workspace to a
server on this machine (decision 4). With the first alone brok behaves exactly like the built-in store, and `brok
status` and `brok doctor` say that no server is connected. A connection is per workspace, so in an isolated workspace
([0020](0020-isolated-workspaces.md)) one client's server never receives another client's data by default. With
embeddings off there is nothing to send.

### 3. The local index stays complete

The built-in Arrow store, vectors included, remains the source of truth. Qdrant holds a **replica of the vectors, used
only to search**. This follows from keeping BM25 and text local, and it gives:

- switching between `auto` or `arrow` and `qdrant` rebuilds nothing, embeds nothing and deletes nothing;
- an unreachable server costs speed, not results;
- a server that lost its data is filled again without embedding.

The price is the disk the issue hoped to save: about 154 MB of `float16` vectors per 100 000 chunks, as today. They
are not read while the server answers.

The issue asks that switching backends say a rebuild is needed and delete nothing. Between the built-in store and
Qdrant no rebuild is needed; only a LanceDB index needs one (decision 7).

### 4. Where the settings live: the server is never named by the repository

`brok.yml` gains one value, `index.store: qdrant`, and **no** URL, key reference or collection setting. The
connection is stored in the user configuration directory (next to `trust.json`), per workspace:

```sh
brok config set index.store qdrant
brok store connect https://qdrant.example.com --api-key-env BROK_QDRANT_API_KEY
#   or --api-key-secret <name>; optional --ca-file <path> and --prefix <name>
```

`connect` shows the server, the key reference and what will be sent, and asks (`--yes` without a terminal). The record
is bound to the workspace's canonical root and its id (ADR 0023), so another project later put at that path does not
inherit it.

This differs from the example in brokspace/brok#368 on purpose. A committed `brok.yml` with `qdrant.url` and
`qdrant.api_key_env` would let a repository choose both where the vectors go and which of the user's environment
variables is sent there as a key. Here it can do neither: at most it asks for a store, which does nothing without the
user's own connection. The cost is one command per person and machine (CI: `BROK_CONFIG_DIR` and the same command).

The alternative, if the team-shared URL matters more: keep the keys in `brok.yml` and require `brok trust` for the
exact (server, key reference) pair, as for LLM providers. It works, but depends on the user reading the question.

### 5. Credentials and transport

- Only references: a variable name or a secret name. The value is never written, logged, put in an error or shown, and
  goes in the `api-key` header.
- **HTTPS for every host that is not this machine.** Plain HTTP only for `localhost` and loopback addresses (read as
  `LlmProvider::runs_here` does). No option skips certificate checks; a private authority goes in `--ca-file`.
- **No redirects.** The HTTP library removes `Authorization` and cookies on a redirect to another host, but not a
  custom header such as `api-key` (reqwest 0.13.5, `redirect.rs`).
- A URL with a user name or password is refused. Loopback requests use no proxy.
- A self-hosted Qdrant is [not secure by default](https://qdrant.tech/documentation/security/): no authentication and
  no TLS until configured. brok's documentation says so, and recommends a granular access token (`jwt_rbac`,
  Qdrant 1.9, same page) over the admin key.
  A read-only key is not enough, since brok writes.

### 6. Collections: one per workspace per machine, never shared

The name is `<prefix>_<32 random hex digits>` (prefix `brok` by default), created at `connect` and kept in the record.
It contains no project, path, user, host or branch name.

- **Two machines or two clones** never share one: each follows its own working tree, and a shared collection would let
  one delete what the other still has.
- **Branches**: a switch updates the collection the way it updates the local index.
- **Model or dimensions changed**: the collection is deleted and made again.
- **Partitions** share the collection and are filtered by the tag, with one batched query for all of them.
- **Meta Workspace members and links** with a Brokspace of their own have their own connection and collection. When
  searched from another workspace, a member's server is used only if it is the **same server** (scheme, host, port) as
  the searching workspace's; otherwise its local vectors are. A question asked in one project never reaches a server
  that project does not use.
- **Git members and managed links**, which brok indexes itself, always use the built-in store.

Qdrant [recommends one collection with payload partitioning](https://qdrant.tech/documentation/manage-data/multitenancy/)
over many, and Qdrant Cloud limits a cluster to 1 000 collections by default. One per clone is chosen anyway: removing
a workspace is one `DELETE`, a mistake in a filter cannot reach someone else's points, and access tokens can be scoped
to a collection. It suits tens of clones, not thousands.

### 7. Consistency between the local index and the replica

1. A save commits the local store, BM25 and manifest as today. The server never blocks or fails it.
2. Then the index writer (the process holding `databases/.lock`) sends the difference: upserts and deletions with
   `wait=true`, 256 points a request (the default request limit is 32 MB). Searches never write.
3. What the server has acknowledged is recorded in the workspace state, outside `databases/`, so a rebuild or a failed
   deletion is not forgotten.
4. **A partition is searched on the server only when the server has acknowledged its current local state.** Otherwise
   it is searched locally. Edited or deleted files therefore never come back from a stale replica, and ids the local
   store does not know are dropped before fusion.
5. `brok doctor` compares the point count with the local count. `brok store sync --verify` lists the ids on the server
   and repairs the difference, without embedding.

BM25 and the RRF fusion do not change. Server results and local ones are both cosine similarities, so they can stay in
one ranked list; the integration test must confirm the scale. An index built with LanceDB is not replicated: brok asks
for `brok index --rebuild` and deletes nothing.

### 8. When the server cannot be used

Unreachable, refused key, bad certificate, missing variable or collection: search continues with the local exact
search, `brok search` prints one line on stderr, `brok status` and `brok doctor` say which it is, and indexing goes
on. `brok search --json` and the MCP tools keep their schema. A query waits at most 2 s, and a long-running process
(`brok run`, the MCP server) leaves the server alone for a minute after a failure. The agent and the editor see no
error. On a very large workspace this fallback has the memory and time of the built-in store.

### 9. Deleting what is on the server

- `brok store purge` deletes this workspace's collection, after asking.
- `brok store disconnect` asks whether to purge. If the server cannot be reached, the record is kept and says what is
  left.
- `brok gc` lists the collections of workspaces whose project is gone and removes them only with `--apply`.
- Changing `index.store` deletes nothing; `brok doctor` says that data is still on the server.

Server snapshots and backups are outside brok's reach, and deleting a project folder does not delete its collection.

### 10. Where the code goes

- **Crates**: the client and replica in `brok-index` (`store/qdrant.rs`); the connection record and URL rules in
  `brok-core`; the commands, status and doctor in `brok-cli`. Nothing in `brok-sdk` (ADR 0015). It is not a shard:
  shards cannot supply vector results to `brok search` ([0016](0016-remote-obsidian-vaults-by-mirroring.md)).
- **No Cargo feature.** `reqwest`, `serde_json` and `sha2` are already dependencies of `brok-index`; no new crate and
  no gRPC or `protoc`. Features here exist for native backends ([0002](0002-native-backends-behind-cargo-features.md)).
  If it turns out to need a new dependency, this is looked at again.
- **Enum, not a trait.** A third variant, `ChunkStore::Qdrant { local: ArrowStore, replica }`, delegates everything to
  the local store except `commit` and `vector_search`. A trait waits for a backend that does not wrap the local store.
- **No generic REST contract and no second adapter.** A contract designed from one server would be Qdrant's API under
  another name, and brok would have to document and keep it.

REST calls used, all in [Qdrant's OpenAPI description](https://github.com/qdrant/qdrant/blob/master/docs/redoc/master/openapi.json):
`PUT` and `DELETE /collections/{name}` (`Cosine`, `float16`), `PUT .../points`, `POST .../points/delete`,
`.../points/count`, `.../points/scroll`, `.../points/query/batch`, and `GET /healthz`. The older `.../points/search`
is not in it and is not used.

### 11. Testing

In required CI, against a fake HTTP server in the test process:

- with `index.store: qdrant` and no connection, and with a connection and another store, no request is made;
- no request body contains a path, symbol or text of the indexed files, nor a plain chunk id;
- plain HTTP to another host, a URL with credentials and a redirect are refused, and the key appears in no output;
- unreachable, slow, wrong key and lost collection: same results as the built-in store and a clear message;
- an interrupted upload or deletion converges on the next run; a stale replica is not searched.

Opt-in, outside required CI: `#[ignore]` tests with `BROK_TEST_QDRANT_URL` against a local
`qdrant/qdrant` container (`docker run -p 127.0.0.1:6333:6333 qdrant/qdrant`), run by hand or by a manual workflow
with a pinned image.

Before release, measure on at least 100 000 and 400 000 real embeddings: search latency over a real network, recall,
the first upload (about 1 GB of JSON per 100 000 chunks, an estimate) and memory. If it does not beat the local
search clearly, it is not shipped.

## Not verified

- No Qdrant server was run. API facts come from its documentation and API reference (1.20.x) and the OpenAPI
  description on its main branch, read on 2026-12-07. The oldest server version to support is for the integration tests
  to settle.
- Whether a collection-scoped token can create its own collection. If not, an administrator creates it, and `connect`
  needs the name.
- Whether Qdrant accepts any 128 bits in UUID form, and the exact scale of the cosine score it returns.
- All latency, recall and upload figures for Qdrant, and everything about a Meta Workspace large enough to need it.

## Consequences

- When built: a documentation page comparing the built-in store, LanceDB builds and Qdrant, with its Portuguese version
  on the website.
- `SCOPE.md` and `docs/concepts.md` list what can receive data; both gain the vector server.
- brokspace/vscode#141 sets the server with `brok store connect`, not `brok config set`.
- A brok older than this feature refuses a `brok.yml` with `index.store: qdrant`, so a team updates together.
- Moving a project needs a new `connect`, and leaves the old collection behind.
- Two machines upload and store the same code twice. Sharing embeddings between people is not part of this.

## Alternatives

- **Only vectors on the server**, none locally: saves the disk, but an unreachable server means keyword search only,
  and losing the server, or leaving it, means embedding everything again.
- **Chunk text and metadata on the server too**: rejected in decision 1.
- **One collection shared by a team**: needs one agreed state of the code (a CI-built index of a branch) and a
  different consistency model. A separate record if someone asks.
- **A brok-defined vector API** that any database implements through a proxy: rejected in decision 10.
- **Do nothing**: LanceDB builds today, brokspace/brok#367 later. This is what happens until there is a report.

## Maintainer decisions (2026-12-07)

All approved as proposed.

1. **Timing**: accept the design, build only after a report of a workspace above 100 000 chunks whose owner wants
   Qdrant; brokspace/brok#367 comes first.
2. **Data**: only vectors, keyed opaque ids, partition tags and query vectors leave; never text, paths or symbols.
3. **Local copy**: the built-in store stays complete, and Qdrant is a search replica (this gives up the issue's
   "instead of keeping all vectors on each machine").
4. **Settings**: `brok.yml` has only `index.store: qdrant`; server and key reference are per workspace in the user
   configuration, set by `brok store connect` (this differs from the issue's example).
5. **Transport**: references only, HTTPS except loopback, no skipping verification, no redirects.
6. **Collections**: one per workspace per machine, random name; a member's server is used only when it is the same one.
7. **Consistency**: local first; the server is searched only when it is up to date.
8. **Failure**: fall back to the local exact search with a message.
9. **Deletion**: only on request (`purge`, `disconnect`, `gc --apply`), never as a side effect of switching.
10. **Code**: in `brok-index`, a third enum variant, no trait, no Cargo feature, no generic contract.
11. **Testing**: a fake server in required CI, a real container opt-in, and measurements before release.

## Implementation notes (2026-12-11)

Built as the design says, in small opt-in steps (brokspace/brok#368). Where the code differs from the text above:

- **Not a `ChunkStore` variant.** `index.store: qdrant` resolves to the built-in store, and the replica is an
  optional field of `PartitionIndex` (`crates/brok-index/src/qdrant.rs`). The effect is the one decision 10
  describes (the local store does everything except the vector search of a partition whose server holds the saved
  state), with far less code in every `match` of the enum. Still no trait and no Cargo feature.
- **One query per partition**, not one batched query for all of them: search asks each partition's store in turn.
  The partition tag filter is the same.
- **The saved state is a fingerprint**: a hash of the manifest (every file's path, hash, chunk count and pending
  flag, and the embedding model and dimensions). The server is searched only when the fingerprint it acknowledged
  equals the current one. The acknowledged chunk ids are kept in `<state>/replica/<partition tag>.json`.
- **Not built yet**: `--ca-file`, `--api-key-secret`, `brok gc` for collections of deleted projects, and
  `brok store sync --verify`. `brok store sync --reset` (delete the collection and send everything again) covers
  most of what `--verify` is for.
- **No real Qdrant has been run.** The tests use a fake server in the test process. The opt-in container tests
  and the measurements before release (decision 11) are still to do, and the "Not verified" list above still
  stands.
