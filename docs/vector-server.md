# A vector server for very large workspaces (optional)

Most workspaces never need this. The built-in store searches exactly, on your machine, and
[ADR 0029](adr/0029-ann-vector-index-for-the-built-in-store.md) adds an approximate index above 100 000
chunks. Read this page if you already run a [Qdrant](https://qdrant.tech) server and want brok to search
its vectors there, instead of on every machine. It is **off by default**, and nothing changes for you
unless you set `index.store: qdrant` **and** connect a server.

## What it is

The built-in store stays complete and is the source of truth. The server holds a **search copy of the
vectors**, nothing else. This follows [ADR 0026](adr/0026-optional-qdrant-backend.md):

- Switching between `auto` or `arrow` and `qdrant` rebuilds nothing, embeds nothing and deletes nothing.
- An unreachable server costs speed, not results: brok searches the local store and says so on stderr.
- A server that lost its data is filled again without embedding anything.
- Keyword (BM25) search, the chunk text and the result format do not change. `brok search --json` and
  the MCP tools return the same schema.

| | Built-in store | LanceDB build | Qdrant server |
|---|---|---|---|
| Available | now | now, built from source (`cargo install brok-cli --features lancedb`) | opt-in, this page |
| Where vectors are searched | this machine | this machine | the server |
| What leaves the machine | nothing | nothing | vectors and opaque ids (below) |
| Cost | none | 18 to 44 min build, 161 to 235 MB binary | a server to run and protect |
| Search at 400 000 chunks | 176 to 311 ms, 1.2 to 1.7 GB (exact), less with the approximate index | 39 to 66 ms | not measured yet |

Numbers for the first two are in [benchmarks](benchmarks.md#chunk-stores-with-and-without-lancedb). The
Qdrant column has not been measured: do that on your own workspace before relying on it.

## What leaves the machine

Only when `index.store` is `qdrant` **and** a server is connected, for each chunk with a vector: the
vector, a point id and a partition tag. For each semantic search: the query's vector. Never the chunk
text, a path, a symbol, a line number, a file hash, a branch or a chunk id. The point id is made from a
random key kept only on your machine and the chunk id, so someone reading the server cannot test a guess
against it.

**This is not anonymous.** The embedding model is public, and research recovers much of a text from its
embedding. Treat the server as one that holds your source: use HTTPS, an access token scoped to this
collection, and a server you would trust with the code. The server also sees when chunks change and when
you search.

## Setting it up

```sh
# A local server to try it (the default Qdrant has no authentication or TLS: keep it on localhost)
docker run -d -p 127.0.0.1:6333:6333 qdrant/qdrant

brok store connect http://localhost:6333            # nothing is sent yet
brok config set index.store qdrant
brok index                                          # sends the vectors after each save
brok store test                                     # reachable? key accepted? collection?
```

For a server with a key, give brok the **name** of the environment variable that holds it, never the key:

```sh
export BROK_QDRANT_API_KEY=...                       # in your shell profile, not in brok.yml
brok store connect https://qdrant.example.com --api-key-env BROK_QDRANT_API_KEY
```

- The connection (address and variable name) is kept in your user configuration directory, per workspace
  and per machine, **not** in `brok.yml`. A repository can ask for `index.store: qdrant`, but it cannot
  choose where vectors go or which of your variables is sent as a key. In CI, set `BROK_CONFIG_DIR` and run
  `brok store connect` there.
- HTTPS is required for every host except this machine. There is no option to skip certificate checks,
  and brok never follows a redirect (the key would go along). An address with a user name or password is
  refused.
- Each workspace on each machine gets its own collection, named with random characters (`brok_<32 hex>`).
  Use a read-write key; a read-only key cannot upload.

## Commands

| Command | What it does |
|---|---|
| `brok store connect <url> [--api-key-env NAME] [--prefix p]` | Records the server for this workspace after showing what will be sent. Sends nothing. |
| `brok store status [--json]` | The setting, the server, the points acknowledged and its health. |
| `brok store test [--json]` | The same check `brok doctor` runs: reachable, key accepted, collection. |
| `brok store sync [--reset]` | Uploads now what the server lacks. `--reset` deletes the collection and sends everything again (no embedding). |
| `brok store purge` | Deletes this workspace's collection on the server. The local index is untouched. |
| `brok store disconnect [--purge]` | Forgets the server. What it holds stays unless `--purge`. |

`brok status --json` has a `store` object (`setting`, `active`, `server` with its address, key variable
name, collection and what was acknowledged, `large_index`, `warning`) that editors read. It never contacts
the server, because editors poll it; `brok store status --json` adds the server's `health`.

## How it stays correct

1. A save commits the local index as always. The server never blocks or fails it.
2. Then the writer uploads the difference (256 points a request) and deletes the points of removed chunks.
   What the server acknowledged is recorded next to the index state, so an interrupted run finishes on
   the next one.
3. A partition is searched on the server **only when the server has acknowledged its current local
   state**. Otherwise, or if the server answers badly or slowly (a query waits 2 s), the local exact
   search answers, and a long-running process leaves the server alone for a minute.
4. Linked workspaces and Meta Workspace members are always searched with their local vectors.
5. An index made with LanceDB is not copied: `brok doctor` says so, and `brok index --rebuild` converts it
   (this embeds again; brok never does it silently).

Changing the embedding model or its dimensions makes brok delete and recreate the collection, since the
old points are of no use. Changing `index.store` deletes nothing on the server: `brok doctor` tells you it
is still there, and `brok store purge` removes it.

## Not done yet

`--ca-file` for a private certificate authority, `--api-key-secret` (a secret of the local store instead
of a variable), `brok gc` for the collections of deleted projects, and `brok store sync --verify`
(listing the ids on the server). Integration tests against a real Qdrant container are not in CI: the
tests use a fake server in the test process.
