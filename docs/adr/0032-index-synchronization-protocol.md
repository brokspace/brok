# 0032. Index synchronization: immutable objects, a manifest per generation, a conditional head

- **Status**: Accepted
- **Date**: 2026-12-10
- Issue: brokspace/brok#5

**Accepted** by the maintainer's approval on 2026-12-10 of the pull request that carries it; it takes effect when that
pull request is merged. Nothing here changes the behavior of an existing workspace: `brok sync` runs only when it is
asked to, and only with a `sync.remote` in `brok.yml`.

## Context

`brok setup sync` records an S3, Cloudflare R2 or MinIO target, and nothing used it. A team wants to share a
prebuilt index (CI builds it, developers pull it) and a person wants the same index on two machines, without a
hosted Brokspace service ([.out-of-scope/cloud-hosted-service.md](../../.out-of-scope/cloud-hosted-service.md)) and
without the index ever being half old and half new on disk.

What the index is, on disk ([ADR 0021](0021-default-chunk-store.md), `brok-index`): per partition a folder
(`databases/cold/`, `databases/hot/<id>/`) with `files.json` (the partition manifest: format version, store, embedding
model and dimensions, indexed files), `bm25.bin` and a chunk store. The built-in store writes immutable segments and
publishes them by renaming `CURRENT`; LanceDB writes immutable fragments. Every writer holds the advisory lock
`databases/.lock` for as long as it lives. The files other than `files.json`, `bm25.bin` and `CURRENT` are never
modified after they are written.

## Decision

### What is synchronized

1. **Only the index**: the files under `databases/cold/` and `databases/hot/<id>/`. Nothing else is read for
   upload or written by a download: not `brok.yml`, memories, shards, `shards.lock`, trust or approval records, secrets,
   tokens, `run/`, logs, metrics, the lock file. A credential-looking file inside an index folder, a symbolic link
   or a name outside a small alphabet stops a push.
2. **The unit is a file**, hashed with SHA-256. The same code therefore moves the built-in store and LanceDB tables, and
   a changed index moves only the new segments plus the small files that are replaced (`files.json`, `bm25.bin`,
   `CURRENT`, the generation manifest).
3. **A shard definition is data here, never consent.** Index snapshots contain none. When a later milestone syncs
   shard or skill definitions, downloading one must not approve, install or start it (`brok trust` stays local).

### Layout in the bucket

```text
<prefix>/workspaces/<workspace>/
  manifest.json            the current snapshot (a copy of snapshots/<generation>.json)
  snapshots/<generation>.json   every published snapshot, never changed (generation zero-padded to 10 digits)
  objects/sha256/<hash>    file content, named by its SHA-256, never changed
  history/<generation>.json  what happened at each publication (a convenience; the snapshots are the record)
```

`<prefix>` is `sync.remote.prefix`. `<workspace>` is `sync.remote.workspace`, a name committed in `brok.yml` so that
everyone who shares an index uses it (`brok setup sync` writes the id of the clone that ran it). Without it the id of
this clone is used, which is right for one person with one machine.

### The manifest

One JSON document (`protocol`, `workspace`, `generation`, `parent`, `created_at`, `client`, `origin`, `index`
(highest partition format version, embedding), `partitions[]` (id, tier, source path, store, format version,
embedding, `files[]` with path, `sha256`, `size`), `resources` (files and bytes per kind, only `index`),
`encryption` (`scheme: none`)).

- **Reading is tolerant**: unknown fields are kept and ignored, so a later revision may add some. **The protocol number
  is strict**: a manifest with a higher `protocol` than this brok speaks is refused with "update brok" before anything
  else is looked at; this brok keeps reading every lower one it was told how to.
- Every manifest read from the bucket is validated before use, and the one about to be published is validated by the
  same code: it belongs to the expected workspace (a copy under another prefix is refused), generation and parent are
  ordered, there is exactly one root partition and each partition has a `files.json`, every checksum is 64 lowercase hex
  digits, every path is a plain relative path (no `..`, no drive, no backslash, no Windows device name, no case-only
  duplicate) and, for objects, the key is built from the checksum alone.
- `encryption` and `resources` exist so that client-side encryption of sensitive resources, and other kinds of
  resource, can be added later without changing the layout: an encrypted object would be stored under the hash of its
  ciphertext and the manifest would say how to open it.

### Publishing a generation (push)

1. Under the index write lock, link (or copy) every index file into an export folder and hash it there. The lock is
   then released: what is uploaded is exactly what was described, and `brok run` is blocked only for the copy.
2. Compare with the remote head (below). Refuse unless it is a fast-forward or `--force`.
3. Upload every object the bucket lacks (a listing of `objects/sha256/` says which, with sizes). Objects are created
   only if absent (`If-None-Match`), up to 16 MiB in one request and in parts above; an existing object of the wrong
   size is an integrity error, never overwritten.
4. Create `snapshots/<n>.json` if absent, where `n` is one above everything that was ever written (a snapshot left by
   an interrupted push is skipped, not reused).
5. Replace `manifest.json` **conditionally on the version (ETag) read at the start** (`If-Match`, or `If-None-Match: *`
   when there was none). A failed condition means somebody published meanwhile: `ConcurrentUpdate`, nothing is
   overwritten.
6. Write the history event, then record the generation and content digest in `cache/sync/state.json`.

The manifest is therefore only ever moved to a snapshot whose objects all exist, and an interrupted push leaves
unreferenced objects (reused by the next push), never a dangling manifest.

### Comparing and refusing (conflicts)

The local record is the generation and content digest (SHA-256 over sorted partition, path, checksum and size of every
file) of the last push or pull. With the remote head and the digest of the local index:

| Local index | Last sync | Relation | push | pull |
|---|---|---|---|---|
| none | | local-empty | nothing to push | ok |
| any | remote has nothing | remote-empty | ok | nothing to pull |
| equals head | | in-sync | no-op | no-op |
| changed since last sync, remote unchanged | | local-ahead | ok | refused |
| unchanged since last sync, remote moved | | remote-ahead | refused | ok |
| changed, remote moved | | diverged | refused | refused |
| any, never synced with this remote | | unrelated | refused | refused |

Refusals say what each way out costs. `--force` takes the person's side: `pull --force` replaces the local index and
keeps the replaced one as `cache/sync/backup-<time>` when it held content no snapshot has; `push --force` publishes on
top of the head, with `parent` set to it and `origin: push (forced)`. Nothing is merged: index files are not mergeable,
and "conflicting snapshots are reported, not merged" is the stated scope. The record lives in `cache/` (ignored by git
in both layouts); losing it only makes brok more cautious (relation `unrelated`).

### Activating a download (pull, restore)

1. Check compatibility from the manifest alone (below). Nothing local is touched on failure.
2. Stage in `cache/sync/staging/`: each file comes from the staging folder of an earlier attempt, from the live index
   (same checksum), or from the bucket, never written under its name before its size and checksum match. Leftover
   `.part` files and files of another snapshot are removed first, so an interrupted pull resumes.
3. Verify the staged tree against the manifest and read every staged partition with the same code the index uses
   (`files.json` says what the manifest says, the live generation and its segments exist).
4. Take the index write lock again and require the local index to be what the decision was made on.
5. Swap: write a journal, move the live entries of `databases/` (never `.lock`) to `cache/sync/previous/`, move the staged
   entries in, **then** write `state.json`, then remove the journal. Any later command (every one takes the lock first)
   that finds a journal finishes it when `state.json` already names the target, and otherwise puts the previous index
   back. The previous index is deleted after the swap unless it held changes (backup above).

`restore <generation>` is a pull of an older snapshot. `restore --publish` also publishes it as a **new** generation
(parent = head, `origin: restore of generation N`): history is never rewritten.

### Compatibility (nothing local is destroyed to find out)

Refused from the manifest, before any download: a partition format version this brok does not read (a newer brok made it),
a LanceDB partition on a build without LanceDB, an embedding model or dimension different from `embeddings` in
`brok.yml` (including embeddings on versus off), and `index.store` forced to the other store. Each is the case in which
brok's own `PartitionIndex::open` would discard the partition and rebuild it at the next `brok index`, so accepting the
snapshot would silently destroy what the download brought. A partition whose submodule is not in this workspace is kept
and reported.

### Trust

Whoever can write to the bucket can put content into the index of everyone who pulls from it, and so into what search
returns to people and to coding agents. Content is checked for integrity (it is what the manifest says) and for
structure (paths, formats), not for meaning. Treat write access to the bucket like write access to the repository, and
give developers read-only keys for pulling. A pull never runs anything it downloads.

### Storage

- `object_store` 0.14 with only its S3 client (`aws-base` and `reqwest`). It speaks AWS S3, Cloudflare R2, MinIO and any
  S3 endpoint that implements conditional writes; one that does not is told so at the first publish.
- **No new TLS or crypto stack.** TLS is the `reqwest` brok already uses; request signing (SHA-256 and HMAC) is a small
  `CryptoProvider` over the `sha2` crate, tested against the RFC 4231 vectors. The batteries-included `aws` feature would add
  rustls and `aws-lc-rs`, which needs a C toolchain, so the lean build would stop being pure Rust.
- Credentials come from the environment variables named in `sync.remote` (`access_key_env`, `secret_key_env`, and an
  optional `session_token_env` for temporary credentials). `brok.yml` refuses a value that is not a variable name. The
  client is built with explicit credentials only (no `from_env`, no instance metadata lookups). Messages name the
  variable, never a value. `http://` endpoints work for a local MinIO and print a warning.

### Where the code lives

A new crate `brok-sync` (storage in `remote`, protocol in `manifest` and `engine`, index integration in `local` and a
small public surface added to `brok-index`: `lock_databases`, `stored_partition`, `check_partition`), and `brok sync` in
`brok-cli`. The crate is part of the default `brok-cli` build, so release binaries have it.

### Not in this milestone

Automatic synchronization (no daemon hook; it can later be an opt-in using the same engine with retry and backoff),
deleting objects or old generations (retention and garbage collection are separate work), client-side encryption
(reserved in the manifest), partial pulls of one partition, memories, skills and shards, multi-user management.

## Consequences

- A bucket can be shared by a team with only environment variables and a committed `brok.yml`.
- Pushing needs the write lock for the time of the copy: with `brok run` active, stop it first (`brok stop`). That is
  the price of never copying an index while it changes. `brok sync status` still answers while a writer runs.
- Failed and superseded pushes leave unreferenced objects and snapshots in the bucket until retention is built; use a
  lifecycle rule on the bucket for incomplete multipart uploads.
- Two machines that index the same sources do not produce identical files, so they are `unrelated` or `diverged`
  until one of them pulls: the CI pattern is `pull`, `index`, `push`.
- One more crate to publish (`brok-sync`) and three more third-party packages in `Cargo.lock` (`crc-fast`, `quick-xml`, `spin`), all pure Rust: `object_store` was already there through LanceDB.

## Alternatives considered

- **LanceDB's own object store support** (`lancedb` connects to `s3://`). Ties sync to one optional store, gives no
  generations, conflicts or verified activation, and the default store is Arrow.
- **`rclone`/`aws s3 sync` of the folder.** Not atomic, no conflict detection, copies `.lock`, and cannot tell a
  half-uploaded index from a whole one.
- **A `brok sync` shard.** Sync needs the index write lock and the activation swap, which a shard cannot take; the
  protocol belongs next to the index. The transport stays replaceable (`Remote` over any `ObjectStore`).
- **Git LFS** (already offered by `brok setup sync`) fits a team that commits the index; it needs a git remote with LFS
  storage and moves the whole file set on every change.
