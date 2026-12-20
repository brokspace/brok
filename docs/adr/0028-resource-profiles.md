# 0028. Resource profiles bound indexing memory by batches, and the embedding model can leave memory when idle

- **Status**: Accepted
- **Date**: 2026-12-10
- Issue: brokspace/brok#72

## Context

Indexing reads files in parallel on every core, in batches of 512 files, and embeds in groups of 256 chunks.
The embedding model (about 0.5 GB) is loaded when a command or the daemon starts and kept until it ends, even
when nothing changed and no vector is needed. A developer who shares the machine with an IDE, containers or a
local LLM has no way to ask for less, and the file batch can hold up to 256 MiB of file bytes (512 files of up
to `index.max_file_kb`), plus their chunks.

## Decision

1. **`runtime.resource_profile`: `low`, `balanced` or `fast`.** `balanced` is the default and holds exactly the
   values that shipped before profiles (a unit test pins them). A profile only supplies defaults: any key set in
   `index:` or `embeddings:` wins, and the `runtime` section is not written to `brok.yml` while it is the
   default, so a brok without profiles still reads the file.
2. **Memory is bounded by admission, not by a semaphore.** Indexing is a pipeline with one consumer: a batch
   is read and chunked, then written, then the next is read. The bytes in flight are therefore the bytes of one
   batch, and `index.max_inflight_bytes` decides how many files a batch admits: it ends before the file that
   would pass the budget, and a file larger than the whole budget is admitted alone. A reader never waits
   for a writer to free something it was never given, so this cannot deadlock, and a single large file is
   never starved or skipped. The vector pass cuts its jobs by the same budget. The store keeps what it was
   given in memory until it is committed, which dominated the peak, so `low` also commits to disk every 16 MiB
   of files instead of once at the end of a partition.
3. **Fewer workers on request.** `index.max_parallel_files` runs the chunking on a pool of that size (at low OS
   priority when `index.low_priority` is on); `embeddings.threads` sets the model's threads.
4. **The model loads on demand and can unload.** With `low`, or any `embeddings.unload_after_secs`, the model
   is loaded when the first text needs it (opening the index, finding nothing changed and keyword search need
   none) and freed after that many seconds without a text; the next text loads it again. `balanced` and `fast`
   load at start and keep it, as before.
5. **Results do not depend on the profile.** Files, chunks, ids, manifests and the vectors for a given batch
   size are the same; no file format changes. One caveat, which predates profiles: chunks with exactly equal
   scores are ordered by where the store keeps them, and that depends on how writes were grouped. A test
   compares whole result lists across profiles and limits on a fixture without such ties.

## Consequences

- `low` indexes more slowly and, with the model unloaded, the first search after a quiet period waits for the
  model to load (a few seconds).
- Memory under a byte budget is about three to four times the budget (bytes, string and chunks), plus the
  model: the budget is a lever, not an exact cap.
- `batch_size` is optional in `brok.yml` (the template no longer writes it); `1` stays the effective default.
- Adaptive throttling (later addition, #72): between batches the indexer samples available memory (a container's
  limit where there is one), the CPU used by other programs and the battery state, and only ever shrinks the
  profile's limits: to those of `low` on battery, under 15% memory or a busy CPU, and to a quarter of them after
  a pause of up to 5 seconds under 5% memory. `index.adaptive: false` turns it off.
