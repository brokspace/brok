# 0049. The embedding model is loaded on demand and freed when idle by default

- **Status**: Accepted
- **Date**: 2026-12-19
- Issue: brokspace/brok#72 (follows [ADR 0028](0028-resource-profiles.md))

## Context

ADR 0028 made on-demand loading of the embedding model available (`low`, or any
`embeddings.unload_after_secs`) but kept `balanced` and `fast` loading it at start, so the default stayed
exactly what it was until it was measured. The `Memory` workflow (`scripts/measure-index-memory.py`,
GitHub-hosted `ubuntu-latest`, 4 cores, 16 GB) measured it with the default model, ONNX build, a workspace of
4 partitions and 120 files, peak resident memory from GNU time and the live memory of `brok mcp` from
`/proc`:

| model loaded | full index | index, nothing changed | `brok search` | `brok mcp` after a search | `brok mcp` idle 25 s | search after idle |
|---|---:|---:|---:|---:|---:|---:|
| at start (`balanced` before) | 263 MB, 83.6 s | 257 MB, 0.28 s | 265 MB, 0.30 s | 272 MB | 273 MB | 0.01 s |
| on demand, freed after 15 s | 288 MB, 82.3 s | 29 MB, 0.01 s | 273 MB, 0.30 s | 270 MB | 62 MB | 0.20 s |

An earlier run with 240 files gave the same picture (unchanged index 253 MB to 32 MB, idle `brok mcp` 271 MB to
73 MB, a reload of 0.35 s). Limiting glibc to two malloc arenas changed nothing, so the difference is the
model and not allocator fragmentation. The idle drop is the real ONNX session being freed: before, only a
stand-in model had been tested.

## Decision

1. **`balanced` loads the model when a text first needs it and frees it after 300 seconds without use.**
   Opening the index, keyword search and an index that finds nothing changed no longer load it.
2. **`fast` loads on demand and keeps the model once loaded**, so it never waits for a reload.
3. **`embeddings.preload: true` restores loading at start and keeping the model** (unless
   `embeddings.unload_after_secs` is also set); `unload_after_secs: 0` keeps the model once loaded.
4. `brok_index::load_embedder`, the API without a configuration, keeps loading at once.

## Consequences

- Memory: about 230 MB less for every command that needs no vector and for an idle daemon or MCP server,
  which is most of the time.
- Latency: the first search after five idle minutes waits for the model to load again, 0.2 to 0.35 s on the
  CI runner (longer on a slow disk or a cold file cache). A command that needs vectors pays the same load it
  paid at start before.
- A full semantic index peaked 25 MB (10%) higher with on-demand loading in the 120-file run and about
  100 MB higher in the 240-file run; time was the same. The model is loaded on an indexing thread after the
  text pass instead of before it. Accepted for now: it is small next to what idle commands save, and the
  `Memory` workflow keeps measuring it.
- Results do not change: the same model and batch size give the same vectors.
