# 0021. The built-in store becomes the default, once writes and search are fixed

- **Status**: Accepted
- **Date**: 2026-12-01
- Issue: brokspace/brok#258 (measurements: brokspace/brok#257)

## Context

brok stores chunks and vectors in LanceDB by default, or in its own memory-mapped Arrow store with exact
search ([ADR 0002](0002-native-backends-behind-cargo-features.md)). The maintainer's priorities for the default are
**performance, low memory use and a light program**. Measured
([Chunk stores](../benchmarks.md#chunk-stores-with-and-without-lancedb)):

| | Built-in (Arrow) | LanceDB |
|---|---|---|
| Release binary and build | 18 to 52 MB, 2 to 5 min | 161 to 235 MB, 18 to 44 min |
| Search p50, 20 000 chunks | 8 to 16 ms | 6 to 16 ms |
| Search p50, 100 000 chunks | 44 to 82 ms | 14 to 26 ms |
| Search memory, 100 000 chunks | about 300 MB | 40 to 100 MB |
| Saving one file, 100 000 chunks | 0.7 to 4 s | 45 to 160 ms |
| Search p50, 400 000 chunks | 176 to 311 ms, 1.2 to 1.7 GB | 39 to 66 ms, 60 to 125 MB |

Neither wins on all three. The built-in store is far lighter and as fast for small and medium workspaces.
It loses on writes, which grow with the whole index, and on search time and memory for large ones. Both
losses come from how it is written today, not from the choice of a built-in store: it rewrites its file at
every commit and scans it on one core.

## Decision

1. **The built-in store is the target default.** New indexes use it (`index.store: auto`), and the default
   build and release files drop LanceDB.
2. **Not before its weak points are fixed**, in this order:
   - writes proportional to what changed (brokspace/brok#308, done in 0.18): one file at 100 000 chunks
     under 0.2 s (measured 15 ms);
   - search on all cores with less memory (brokspace/brok#309): at 100 000 chunks, p50 at most 30 ms on the
     4 core benchmark runner and at most 200 MB (measured 124 MB; the runner check is pending);
   - then new indexes use it (brokspace/brok#259, done once the runner check of the line above passed), and one release later LanceDB leaves the default build
     (brokspace/brok#260).

   If a target cannot be met, this decision is looked at again before the default changes.
3. **Supported size.** Exact search is the design up to **100 000 chunks** (about 15 000 source files).
   Above that `brok status` and `brok doctor` say so. A vector index for the built-in store, or smaller
   vectors, waits for a report from someone who has such a workspace.
4. **Existing LanceDB indexes keep their store** as long as the program can read it: `auto` follows what the
   index was made with. A build without LanceDB that meets such an index says so and deletes nothing;
   `brok index --rebuild` converts it, embedding everything again.
5. **No LanceDB release files.** Who needs it builds it: `cargo install brok-cli --features lancedb`.
6. **Downgrading.** A brok older than brokspace/brok#259 expects LanceDB under `auto`: it rebuilds an index
   made with the built-in store, which embeds again. To avoid that, set `index.store: arrow` before going
   back. A format change in brokspace/brok#308 raises the partition manifest version, so older versions
   rebuild such a partition instead of misreading it. Both are said in the release notes.

## Consequences

- Downloads and builds become about four times smaller and several times faster; building no longer needs
  `protoc`.
- Until step 2 is done, nothing changes for users.
- Workspaces above the supported size either stay on a LanceDB build or accept slower search.
- Two storage paths remain to be tested while the feature exists.
- The measurements used synthetic vectors on shared runners, once each: the targets are checked with the
  same benchmark before and after.
