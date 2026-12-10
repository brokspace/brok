# 0029. An approximate vector index for the built-in store: one HNSW graph per big segment

- **Status**: Accepted
- **Date**: 2026-12-10
- Issue: brokspace/brok#367 (epic brokspace/brok#366). The maintainer decided on 2026-12-10 to implement it with the
  best approach and strategy, without impact on existing features or the current version.

## Context

[ADR 0021](0021-default-chunk-store.md) made the built-in Arrow store the default and set 100 000 chunks as the
size exact search is designed for. At 400 000 chunks it measured a search p50 of 176 to 311 ms and 1.2 to 1.7 GB
of memory, against 39 to 66 ms and 60 to 125 MB for LanceDB. The store is made of immutable, memory-mapped
segments with removed rows kept in a manifest ([brokspace/brok#308](https://github.com/brokspace/brok/issues/308)),
and vectors are `float16` ([ADR 0017](0017-compact-vector-storage.md)). The index must not need a C++ toolchain
or `protoc`, must add under 5 MB to the binary, must keep the cost of saving one file, and an index without it must
keep opening and searching.

## Candidates

Measured with a throwaway benchmark: 30 000 synthetic vectors of 768 dimensions in 200 clusters, 100 queries, 4
threads, one Linux machine. "Hard" is the same data with the noise raised until it is almost unclustered, which
makes nearest neighbours intrinsically uncertain. Query times are for the index alone, with the vectors in
memory. The binary column is the size added to a stripped hello-world that uses the crate.

| candidate | build | recall@10, clustered / hard | query | extra memory | binary | notes |
|---|---:|---|---:|---:|---:|---|
| exact scan (today) | none | 100% | 6.3 ms (4 threads) | none | none | 176 to 311 ms at 400 000 |
| own HNSW, links only (M=16) | 10 s | 100% / 94% | 0.8 / 1.3 ms | 4 MB file and memory | 0.2 MB | vectors stay in the mapped segment |
| `instant-distance` 0.6 | 122 s | 100% | 0.6 ms | 98 MB | 0.2 MB | builds in memory from its own copy of the vectors; no incremental update; last release 2023 |
| `hnsw_rs` 0.3 | 11 / 19 s | 100% / 95% | 0.7 / 1.7 ms | 61 to 81 MB | 0.4 MB | keeps its own copy of the vectors; heavier dependency tree; MIT/Apache, maintained |
| IVF-flat (k-means, 8 to 32 lists probed) | 10 s | 100% / 91% to 93% | 0.8 to 2.4 ms | 1.2 MB file | none | recall falls on hard data; cost grows linearly with the index |

All three Rust options are small enough in the binary and have fitting licenses (MIT or Apache-2.0). What decides
is memory and the store's shape. `instant-distance` and `hnsw_rs` hold the vectors themselves: at 400 000 chunks
that is another 1.2 GB (`f32`) next to the memory-mapped `float16` segments, which would lose the memory goal
(the acceptance criterion is at most twice LanceDB's 125 MB). Neither updates a graph per segment or reads
vectors from the mapped file. IVF-flat has the weakest recall for the same work and scans a share of the index
that grows with it. A graph that holds only links and reads vectors from the segment costs 128 bytes a row.

## Decision

1. **One HNSW graph per big immutable segment, written by brok in pure Rust inside `brok-index`**
   (`store/ann.rs`, about 650 lines, no new dependency; `rayon` is already used). A graph is the sidecar file
   `<segment>.ann` next to its `.arrow` segment. It holds links only; vectors are read from the mapped segment, so
   the graph costs about 128 bytes per row (51 MB at 400 000 chunks) and no second copy of the vectors.
2. **Built only above a threshold.** `index.ann: auto` (default) builds and uses graphs once a partition holds
   `index.ann_threshold` live chunks (default 100 000) and only for segments with at least 8 192 vectors; smaller
   segments are scanned. `index.ann: off` always searches exactly. Below the threshold nothing changes for anyone.
3. **Searching.** Segments with a usable graph are searched through it (`ef` 96 at least the number asked), skipping
   rows removed in the manifest; every other segment is scanned exactly; the best hits of both are merged. Hits
   are scored with the stored vectors, so a score is the one exact search would give.
4. **Writing.** A commit builds the missing graphs of big segments before it publishes the manifest, so a reader
   that opens the new generation finds them. A saved file writes a small segment and marks rows removed: no graph
   is rebuilt, so the cost of a save (brokspace/brok#308) does not change. A merge or rewrite writes a new segment
   and a new graph. `brok index` also builds missing graphs when nothing else changed, which is how an index from
   an older brok gets them.
5. **Never wrong, never forced.** A sidecar is checked whole before use (magic, version, size, checksum, the row
   count, and a fingerprint of the segment's vectors) and measured when built (recall of the exact top 10 over
   sampled queries; below 90% it is not used). Missing, damaged, foreign or low-recall sidecars mean the segment is
   scanned, with a log line. Nothing is rebuilt to open or search an index. The partition manifest version does
   not change. brok versions without graphs ignore `.ann` files and remove them with the segment they belong to.
6. **Deterministic.** Levels come from a seeded hash of the row number, rows are inserted in order, and the parallel
   build works in batches that search the graph as it was before the batch, so the same segment gives the same
   file on any number of threads (tested).
7. **Visible.** `brok status` shows, for a partition where it matters, whether searches use the graphs, how many,
   how much they cover, their size and the recall measured when they were built (and `--json` the same). `brok
   doctor` also compares graph search with exact search on eight stored vectors and warns below 95%.
8. **Partitions** are independent stores, so each Meta Workspace partition decides for itself by its own size.
9. LanceDB is unchanged and keeps its own index. Qdrant ([ADR 0026](0026-optional-qdrant-backend.md)) stays as
   decided.

## Consequences

- Above 100 000 chunks, search is approximate, as it already is with LanceDB. The measured recall is shown; `index.ann:
  off` returns to exact search at any time and the graph files are left unused.
- The first write after upgrading builds graphs for a big existing index, once: about 0.4 ms of time per vector on
  four cores (measured on 20 000 vectors of 768 dimensions in `float16`: 8 s), so roughly 3 minutes at 400 000
  chunks, while the writer holds the index. `brok index` does it without changing anything else.
- While a big index is first embedded, each commit builds the graphs of the segments it wrote and merges rebuild
  the merged one, a small share of the cost of embedding.
- A graph file adds about 8% to the disk size of the vectors (128 bytes against 1 536 per row).
- Approximate search takes about 1 ms a query and touches few pages (20 000 chunks, p50 4.7 ms exact against 0.9 ms with a graph), so search memory depends on the graph
  (51 MB) and the vectors it visits, not on the whole index. The 400 000 chunk acceptance (search p50 and memory
  within twice LanceDB's, recall@10 at least 0.95) is measured by the **ANN benchmark** workflow on the benchmark
  runner; its result is added to [benchmarks.md](../benchmarks.md#approximate-vector-index) when run.
- Not done: updating a graph in place, deleting from a graph, quantization (ADR 0017), and any change to the BM25
  index.
