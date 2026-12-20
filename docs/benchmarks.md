# Benchmarks and resource budgets

`brok-bench` (`crates/brok-bench`) measures what brok costs a developer's
machine, so every optimization starts from a number and ends with a
before/after. It is a developer tool: it is not part of the `brok` binary and
is not published.

```sh
cargo build --release -p brok-cli --no-default-features   # or with default features
cargo run --release -p brok-bench -- run --brok target/release/brok --size small --out result.json
cargo run --release -p brok-bench -- compare crates/brok-bench/baselines/small-text.json result.json
```

`brok-bench list` prints the scenarios, `brok-bench fixture <dir>` generates a
workspace to experiment on by hand. Run `--help` on each command for flags.

## What it runs

Every scenario drives the real `brok` binary against a **synthetic
workspace** in a temporary directory, with its own user configuration (your
`~/.config/brokspace` is never touched) and, on Unix, a counting `git` first on
`PATH`.

| Scenario | What it measures |
|---|---|
| `init` | `brok init` in a fresh workspace (no model download, no agent) |
| `index-initial` | the first `brok index` |
| `index-noop` | `brok index` when nothing changed (repeated filesystem scans) |
| `index-incremental` | `brok index` after one file changed |
| `search` | 20 `brok search` runs; `p50_ms` and `p95_ms` include process startup |
| `idle-daemon` | `brok run` left alone for `--idle-secs` after a 3 s warm-up |
| `review` | 10 `brok review --report` runs on a change to one function, with a current index (the analyzers and the review context); `p50_ms` and `p95_ms` include process startup |
| `timeline` | 10 `brok timeline --json` runs on a history of 500, 5,000 or 25,000 commits (`small`, `medium`, `large`; the larger two are past the 2,000 it looks at) with 10 decisions whose evidence names changed files; `p50_ms` and `p95_ms` include process startup |
| `insights` | 10 `brok insights --json` runs over the indexed workspace, with 10 decisions each linked to one of its modules; `p50_ms` and `p95_ms` include process startup |
| `pack-pockets` | `brok pack --json` for every fixture query, first with no Pocket Context installed, then with a contexts shard of 10 pockets of 20 items that all apply ([memory.md](memory.md#pocket-contexts)); `wall_ms`, `p50_ms`, `p95_ms` and `peak_rss_bytes` are with the pockets, `*_without` the same without them, `shard_bytes` what the installed shard takes |
| `multi-repo` | the first index of a workspace with 3 nested repositories and 1 submodule |
| `multi-workspace-idle` | 3 workspaces running their daemons at once |
| `model-cache` | size of the embedding model cache shared by all workspaces, as `brok storage` reports it |
| `pack-recall` | a **quality** scenario: how often `brok pack` finds the files a task touches, replayed from git history (see [Pack recall](#pack-recall)) |
| `llm-answer` | one `brok ask --json` with a fixed question; `input_tokens` and `output_tokens` are the counts the provider reported. Runs only with `--llm` (skipped otherwise, as in CI) |

The default mode is **text only** (`embeddings.enabled: false`): it is
offline and reproducible. `--semantic` also downloads the embedding model once
(reuse it with `--models-dir`). `--with-agent` installs the default
`brok-agent` (network) so the idle scenario includes its Git polling; a
`brok-agent` binary first on `PATH` is the one that gets installed, which lets
you measure a local build. `--set key=value` (repeatable) applies a `brok.yml`
key after `init`, for A/B runs such as
`--set shards.brok-agent.settings.watch=polling`.

`llm-answer` needs a model, so it runs only with `--llm`, together with
`--with-agent` and a provider set through `--set`, for example a local Ollama:

```sh
brok-bench run --with-agent --llm --only init,llm-answer \
  --set llm.default=local \
  --set llm.providers.local.base_url=http://localhost:11434/v1 \
  --set llm.providers.local.model=qwen2.5-coder:7b
```

The report holds only the counts, never the question or the answer. A
provider that does not report usage leaves them out and says so in `reason`.

### Fixtures

Generated from a fixed seed, so the same size is byte-identical everywhere:
Rust, Python, TypeScript, Go, Java and Markdown files with identifiers from a
small vocabulary (realistic term overlap for BM25).

| Size | Files | Source |
|---|---:|---:|
| `small` | 50 | 0.1 MiB |
| `medium` | 1,500 | 2 MiB |
| `large` | 15,000 | 20 MiB |

### Metrics

Per scenario: wall time, CPU time (user + system), peak resident memory, disk
bytes read and written, `git` processes started, size of the index (`databases/`)
and of all of the workspace state. Idle scenarios also record the steady-state memory,
as opposed to the startup peak.

`model-cache` records `model_cache_bytes`: the shared embedding model cache
(`--models-dir`, a temporary folder by default), read from `brok storage --json`
(`shared_models`), so it is the number users see. It is 0 in text mode, where
no model is downloaded, and the size of the configured model with `--semantic`.

How the numbers are obtained, and what they mean:

- **One-shot commands** run under `/usr/bin/time` (GNU on Linux, BSD on macOS):
  the OS reports exact peak memory, CPU time and block I/O, even for a command
  that lives 5 ms. Peak memory is that of the largest process of the tree.
- **Daemons**, and one-shot commands where `time` is missing (Windows,
  minimal containers), are **sampled** every 25 to 100 ms with `sysinfo`. A
  process that lives less than one interval can be missed; threads are not
  counted as processes (Linux reports each thread with the memory of the whole
  process).
- Disk bytes are 0 where the OS does not expose them per process.
- **Git processes** are counted by a `git` shim on `PATH` (Unix only; the
  field is absent on Windows). It sees every `git` that brok and its shards
  start, and none started before the measuring window.
- `unsafe` is denied in this workspace, so the tool cannot call `getrusage`
  itself; that is why it relies on `time` and on sampling.

### Privacy

A report holds scenario names, counts, sizes and timings, nothing else. The
fixtures are synthetic, so no real source code, prompt or answer is involved,
and a test pins the exact set of fields a report can contain, so adding one
is a reviewed change.

## Reading the report

`result.json` has `schema_version: 1`. A scenario's `status` is `passed`,
`failed` or `skipped` (with a `reason`); a scenario that did not run is never
reported as passed. Fields that could not be measured are absent, not zero.

## Regression checks

`brok-bench compare baseline.json result.json` exits 1 when a **gated** metric
gets worse than allowed:

| Metric | Gate |
|---|---|
| `index_bytes` | grows by more than 10 % (and 4 KiB) |
| `git_subprocesses` | grows by more than 10 % and by at least 3 |
| scenario status | a scenario that passed in the baseline no longer passes |
| `peak_rss_bytes` | informational; gated only with `--memory-tolerance 0.5` |
| `model_cache_bytes` | informational (the model's size is not brok's code) |
| `cpu_ms`, `wall_ms` | informational (shared CI runners are noisy) |

Index size and the number of `git` processes are deterministic, so they are
safe to fail a build on. The two reports must have the same fixture size and
mode, otherwise the comparison is refused.

The **Bench** workflow builds the lean release binary, runs the `small`
fixture and compares it with `crates/brok-bench/baselines/small-text.json`. It
runs on pull requests that touch `crates/`, on `staging`, weekly and on demand,
and uploads the report as an artifact. It is not a required check.

To update a baseline after an intended change, run the benchmark on the
reference machine and commit the new JSON in the same PR, with the reason in the
description.

### Platform and semantic baselines

macOS, Windows and semantic baselines come from GitHub-hosted runners, never
from a developer machine. Run the **Bench** workflow by hand with
**baselines** checked (or
`gh workflow run bench.yml --ref staging -f baselines=true -f size=small`). Besides
the usual job it runs six `baseline` jobs, Linux, macOS and Windows in text
and semantic mode, and uploads each report as an artifact named
`baseline-<os>-<size>-<mode>`. Text mode measures the lean build, semantic
mode the default features (ONNX, no LanceDB) and downloads the model once.

To refresh them, download the artifacts and commit the reports as
`crates/brok-bench/baselines/ci/<os>-<size>-<mode>.json`:

```sh
gh run download <run-id> --pattern 'baseline-*' --dir /tmp/baselines
cp /tmp/baselines/baseline-*/*.json crates/brok-bench/baselines/ci/
```

The next run compares with them in its job summary, for information only:
runner hardware changes, so only the Linux `small-text.json` gates pull
requests. Windows reports have no `git` process counts (no shim there), and
times come from sampling.

First CI baselines, brok 0.21.0, `small` fixture, Bench run 47597450229 on
2026-12-05 (`ubuntu-latest` and `windows-latest` 4 CPUs, `macos-latest` 3 CPUs):

| platform | mode | `index-initial` wall | peak memory | index | `search` p50 / p95 | idle daemon (steady) | model cache |
|---|---|---:|---:|---:|---:|---:|---:|
| Linux | text | 10 ms | 15.0 MiB | 0.10 MiB | 4 / 5 ms | 15.6 MiB | 0 |
| Linux | semantic | 18 ms | 26.1 MiB | 0.17 MiB | 6 / 7 ms | 22.5 MiB | 132 MiB |
| macOS | text | 69 ms | 13.7 MiB | 0.10 MiB | 22 / 33 ms | 14.1 MiB | 0 |
| macOS | semantic | 83 ms | 19.4 MiB | 0.17 MiB | 24 / 30 ms | 16.4 MiB | 132 MiB |
| Windows | text | 67 ms | 12.8 MiB | 0.10 MiB | 38 / 39 ms | 13.0 MiB | 0 |
| Windows | semantic | 99 ms | 17.5 MiB | 0.17 MiB | 40 / 43 ms | 15.5 MiB | 132 MiB |

Every scenario passed on all three (`llm-answer` skipped). The search times
include process startup, which costs more on macOS and Windows runners.

## Pack recall

`pack-recall` scores retrieval instead of cost. A repository is read at a
**split** commit through git objects (no checkout, no history copied): its files
become a fresh workspace, which brok indexes. Every later commit with one
parent, a subject of at least 10 characters, not a revert, bump or release, and
at most 15 indexable files changed is a **task**: its message is the task, the
files it changed that existed at the split are the answer (lockfiles and
changelogs excluded). The default split is a quarter of the first-parent
history back, at most 150 commits. Each task runs `brok pack --json
--max-tokens 6000`, and the code files of the pack, in order, are scored.

A file added after the split never reaches the workspace or an answer; a test
pins that rule.

The report entry has `kind: "quality"` and a `quality` object with counts and
ratios only (means over `tasks`, rounded to 4 decimals): `recall_5`,
`recall_10`, `recall_20`, `precision_10`, `mrr`, `ndcg_10`, `hit_10`, and
`pack_tokens`, the mean estimated tokens of the pack text as a primary model
would receive it (a stub provider's estimate, never a provider-reported count).
No path, task text or source goes into the report. `compare` gates the scores:
a different number of tasks, or any drop of a score, fails; `pack_tokens` and
the time are informational.

In CI it runs on a **synthetic repository** (10 modules of 4 files, 120
commits from a fixed seed with fixed dates, including noise: cross-module
changes, vague subjects, bumps, a revert, a file added after the split), so the
split, the tasks and the numbers are the same on Linux, macOS and Windows. The
**Bench** workflow runs it on all three and compares with
`crates/brok-bench/baselines/pack-recall.json`. A gain is not a failure: commit
the new report with the change that made it.

Large repositories are manual only (they take minutes and are not for CI):

```sh
brok-bench run --brok target/release/brok --only pack-recall --recall-repo ~/src/some-repo --out recall.json
```

The repository is only read (`git ls-tree`, `git cat-file`, `git log`).

**pocket-recall** (brokspace/brok#619): after the file tasks, `pack-recall` installs a curated pocket with one item
per task (up to 20) whose `relates_to.paths` are the files the task changed and whose words share nothing with it
(its `expected_items`), plus an item linked to each by `relates_to.items`. Every task is packed with
`--engine lexical` and `--engine graph`; `extra` reports the share of expected items found by each
(`pocket_recall_lexical`, `pocket_recall_graph`), `pocket_recall_tasks`, and `pocket_recall_noise`, the mean
number of items of other tasks in a graph pack. Informational, not gated. On the synthetic repository: 0.0 lexical,
0.9 graph, 4.25 noise (20 tasks); with `--recall-repo` on brok itself: 0.55 graph, 2.2 noise. `ITEM_MIN` (0.45) was
tuned on both by a sweep: lower lets in more noise for the same recall, 0.55 and above loses expected items.
`ITEM_FILES` (40) and `ITEM_HOP` (0.5) changed nothing measured; `ITEM_SYMBOL` is not exercised by the case.

The [graph engine](memory.md#context-packs) reads history, which the default
workspace (one commit) does not have. `--recall-history` gives the workspace
the history of the split and nothing after it (`git fetch` of the split
commit); compare engines with it on both sides:

```sh
brok-bench run --only pack-recall --recall-history --out lexical.json
brok-bench run --only pack-recall --recall-history --set pack.engine=graph --out graph.json
```

Measured with brok 0.31 (lean release build, Linux x86_64, 100 tasks per real
repository, 24 on the synthetic one), lexical against graph, both with history:

| Repository | Recall@10 | Recall@20 | MRR | nDCG@10 | pack tokens | ms per task |
|---|---|---|---|---|---|---|
| synthetic (CI) | 0.694 → 0.778 | 0.694 → 0.813 | 0.521 → 0.488 | 0.502 → 0.527 | 1159 → 1951 | 9 → 12 |
| sharkdp/hyperfine | 0.644 → 0.725 | 0.644 → 0.727 | 0.528 → 0.489 | 0.517 → 0.515 | 2552 → 3747 | 14 → 19 |
| spf13/cobra | 0.733 → 0.821 | 0.743 → 0.823 | 0.651 → 0.714 | 0.614 → 0.676 | 3140 → 4130 | 17 → 21 |
| pallets/click | 0.556 → 0.635 | 0.556 → 0.637 | 0.538 → 0.574 | 0.475 → 0.527 | 3102 → 3968 | 19 → 25 |

## Token scenarios (`tokens-*`)

Five scenarios of the token-efficiency suite ([#628](https://github.com/brokspace/brok/issues/628), [ADR 0046](adr/0046-token-efficiency-routing.md)) compare what a primary coding agent receives when it reads files in full with what it receives when the read policy routes the read. Each task asks `brok context read-policy`; a redirected read becomes `brok pack --focus` with the task's files (and symbols), an allowed one stays a full read.

| Scenario | Task | Expected route |
|---|---|---|
| `tokens-large-file` | purpose and key functions of a ~2000-line file | focused pack |
| `tokens-source-test` | test coverage of a source and test pair | focused pack |
| `tokens-multi-file` | call chain and side effects across three modules | focused pack (with symbols) |
| `tokens-small-file` | negative control: a 10-line file | full read, no overhead |
| `tokens-debug-control` | negative control: debugging (`--mode edit`) | full read, stays in the primary context |

The workspace and tasks are synthetic and versioned (`fixture_version`). The report entry has `kind: "tokens"` and a `tokens` object with counts only: `full_primary_input`, `routed_primary_input`, `primary_output`, `worker_input`, `worker_output`, `worker_calls`, `total_input`, `primary_saved_percent`, `full_coverage`, `routed_coverage` (share of the task's known identifiers in what the model receives), `redirected` and `estimated`. Counts are stub-provider estimates (`estimated: true`). The stub writes no answer and no worker runs yet, so `primary_output`, `worker_input` and `worker_output` are `null`, never 0; `total_input` is `null` whenever a part is unknown. `compare` gates `routed_coverage` (no drop), `routed_primary_input` (at most 10% more) and `redirected` (the route may not change). The **Bench** workflow runs them on Linux, macOS and Windows against `crates/brok-bench/baselines/tokens.json`.

Measured with brok 0.31 (stub estimates, 4 characters per token, default pack budget):

| Scenario | full read | routed | saved | coverage full → routed |
|---|---:|---:|---:|---|
| `tokens-large-file` | 35,860 | 4,216 | 88.2% | 1.00 → 1.00 |
| `tokens-source-test` | 32,976 | 4,124 | 87.5% | 1.00 → 0.75 |
| `tokens-multi-file` | 51,530 | 4,264 | 91.7% | 1.00 → 1.00 |
| `tokens-small-file` | 65 | 65 | 0% | 1.00 → 1.00 |
| `tokens-debug-control` | 35,856 | 35,856 | 0% | 1.00 → 1.00 |

Local retrieval alone already removes 87 to 92% of the primary input on the large-read tasks. The only quality loss is in `tokens-source-test` (2 of 8 facts missing from the pack); that is the one place where a worker or a larger focus budget might help. Real models are not run here; these are not answer-quality scores.

## Baseline (text mode, brok 0.4.1)

Measured on Linux x86_64, Intel i9-10900KF (20 logical CPUs), 32 GB RAM, lean
release build. Absolute times are for this machine; the point is the relative
size of each cost.

| Scenario | small | medium | large |
|---|---:|---:|---:|
| `index-initial` wall / CPU | 14 ms / 10 ms | 91 ms / 130 ms | 920 ms / 1,320 ms |
| `index-initial` peak memory | 13.2 MiB | 22.6 MiB | 127.1 MiB |
| index size on disk | 0.1 MiB | 3.1 MiB | 31.4 MiB |
| `index-noop` wall / CPU | 4 ms / 0 ms | 13 ms / 10 ms | 121 ms / 120 ms |
| `index-incremental` wall | 11 ms | 32 ms | 244 ms |
| `search` p50 / p95 (process) | 3 / 3 ms | 9 / 10 ms | 82 / 87 ms |
| idle daemon memory (steady) | 10.9 MiB | 17.5 MiB | 74.3 MiB |
| idle daemon CPU over 15 s | 0 ms | 0 ms | 0 ms |
| idle `git` processes over 15 s | 0 | 0 | 0 |
| 3 idle workspaces together | 32.6 MiB | 32.4 MiB | 35.5 MiB |
| `multi-repo` (5 repositories) index size | 0.2 MiB | 4.4 MiB | 44.3 MiB |

What the numbers say:

- The core daemon is **quiet when idle**: no CPU and no `git` process, in
  every size. Its memory grows with the index, which is memory-mapped.
- A no-op `brok index` on the large workspace still costs 120 ms of CPU: the
  metadata check scans every file. That is the "repeated filesystem scans" cost
  of brokspace/brok#78, and the target for event-driven tracking.
- Indexing the large workspace peaks at 127 MiB, about 4 times the index size
  on disk.
- **With brok-agent installed** (`--with-agent`, medium fixture, 30 s idle): the
  daemon started **18 `git` processes** while nothing changed, from the agent's
  5-second polling (brokspace/brok-agent#22). Memory was 24.5 MiB in total.

Not measured here: semantic mode and other platforms, which come from CI
runners ([Platform and semantic baselines](#platform-and-semantic-baselines)),
and LLM answers, which need a model (`--llm`).

## Embedding batch size

First semantic index of this repository's `crates/` and `docs/` (141 files, about 1400 chunks), brok
0.9.0 release binary, quantized model, Linux x86_64, one run each:

| `batch_size` | peak memory, 20 threads | time, 20 threads | peak memory, 4 threads | time, 4 threads |
|---:|---:|---:|---:|---:|
| 1 | 0.53 GB | 118 to 125 s | 0.50 GB | 165 s |
| 2 | 0.72 GB | 133 s | | |
| 4 | 1.1 GB | 143 to 157 s | | |
| 8 | 1.9 GB | 160 s | | |
| 16 | 3.1 GB | 167 to 175 s | 3.1 GB | 229 s |
| 64 | 11 GB | 199 s | | |

Search quality did not depend on it: for 15 questions with a known answer file, batch sizes 1, 4 and
16 each found it in the top 10 for 14 and first for 9 (mean reciprocal rank 0.73, 0.72 and 0.74).
Result lists differ between batch sizes (about 85% top 10 overlap), because the quantized model
scales its numbers per batch; the same batch size gave the same results twice. Queries are always
embedded one at a time.

## Resource profiles

`runtime.resource_profile` ([configuration](configuration.md#runtime), [ADR 0028](adr/0028-resource-profiles.md))
against the same code without profiles. Peak resident memory of one text-only `brok index` (no model, no
network) of a synthetic workspace of 300 files, measured with `scripts/measure-index-rss.sh` (GNU
`/usr/bin/time -v`, "Maximum resident set size"), 5 runs each, release builds without LTO of the staging
commit before the change (`old`) and of this change, Linux x86_64 with 20 cores and 32 GB, other work running on
the machine:

| 300 files of | profile | peak memory (range) | wall time |
|---|---|---:|---:|
| 300 KiB (90 MiB, 103 000 chunks) | old (before profiles) | 545 to 547 MB | 4.9 to 5.8 s |
| | `balanced` (default) | 546 to 547 MB | 5.6 to 5.7 s |
| | `low` | 288 to 305 MB | 6.6 to 7.1 s |
| | `fast` | 542 to 544 MB | 5.5 to 5.7 s |
| 8 KiB (2.4 MiB) | old | 33 to 35 MB | 0.13 to 0.6 s |
| | `balanced` | 32 to 34 MB | 0.13 to 0.17 s |
| | `low` | 31 MB | 0.17 to 0.20 s |
| | `fast` | 33 to 34 MB | 0.17 to 0.18 s |

What it says: `balanced` is the old behaviour (same memory, same time). `low` takes about 45% less memory on
a workspace with large files, for about 20% more time; with ordinary small files there is little to save, as
the process itself is most of it. `fast` was not faster or lighter on this fixture, so it is not worth
recommending until a measurement shows a gain. What is not measured here: semantic mode and workspaces of thousands of files (both in the next section),
other platforms, and CPU contention with other programs.
One machine, one fixture and one binary each: read the ratios, not the megabytes. The method is
`scripts/measure-index-rss.sh <brok> 300 300 runtime.resource_profile=low` (the key is applied with
`brok config set`; an older brok cannot read it).

### Large workspace and semantic mode (CI)

The `Memory` workflow (`scripts/measure-index-memory.py`, GitHub-hosted `ubuntu-latest`, 4 cores, 16 GB, run on
pull requests that touch it and weekly) covers what the table above does not. Text mode, 8 partitions (nested
repositories), 20 000 files of 4 KiB and 8 000 git-ignored files:

| profile | full index | index, nothing changed |
|---|---:|---:|
| `balanced` | 232 MB, 4.3 s | 175 MB, 0.46 s |
| `low` | 226 MB, 4.6 s | 175 MB, 0.49 s |

Memory stays bounded with many small files and partitions; `low` saves little here because no file is large.
Semantic mode, with the default model (4 partitions, 120 files), and whether the idle model really leaves
memory, are in [ADR 0049](adr/0049-embedding-model-loaded-on-demand-by-default.md): a running `brok mcp` drops
from 272 MB to 62 MB once the model is freed, and loads it again in 0.2 s.

## Vector index

LanceDB store, `float16` vectors, 32 results, 50 queries, one Linux x86_64 machine. Real embeddings
mixed with noise to reach each size. Recall is against a full scan. "Re-ranked" means ten times the
wanted results are compared again with the stored vectors, which is what brok does.

| chunks | search | p50 ms | p95 ms | recall@32 | worst query |
|---:|---|---:|---:|---:|---:|
| 20 000 | full scan | 18.5 | 24.4 | 100% | 100% |
| 20 000 | index | 2.2 | 2.3 | 66.8% | 50% |
| 20 000 | index, re-ranked | 5.0 | 5.5 | 99.1% | 94% |
| 100 000 | full scan | 75.0 | 82.7 | 100% | 100% |
| 100 000 | index | 6.7 | 9.0 | 75.8% | 6% |
| 100 000 | index, re-ranked | 8.9 | 11.2 | 98.9% | 88% |
| 400 000 | full scan | 236.9 | 271.1 | 100% | 100% |
| 400 000 | index | 8.7 | 19.9 | 62.5% | 22% |
| 400 000 | index, re-ranked | 11.6 | 24.5 | 99.6% | 94% |

The index took 1, 6 and 22 MB and 4, 14 and 20 seconds to build. Probing more partitions changed
little (99.3% instead of 98.9% at 100 000), and re-ranking thirty times the results reached 99.8% to
100% at about 1.5 to 3 times the latency.

```sh
BROK_BENCH_VECTORS=vectors.f32 cargo test --release -p brok-index measure_index -- --ignored --nocapture
```

## Chunk stores, with and without LanceDB

Measured on 2026-12-01 for brokspace/brok#257, with the **Store benchmark** workflow
(`.github/workflows/store-benchmark.yml`) on GitHub-hosted runners, one run each. Times on shared runners
vary; read ratios, not milliseconds.

### Release binary

The release builds, cold (downloads excluded), with and without the `lancedb` feature. Intel Mac builds have
no ONNX Runtime either way.

| platform | binary, with | binary, without | build, with | build, without | crates, with / without |
|---|---:|---:|---:|---:|---:|
| Linux x86_64 | 205 MB | 52 MB | 22.6 min | 4.3 min | 759 / 356 |
| Linux aarch64 | 178 MB | 44 MB | 17.9 min | 2.3 min | 757 / 353 |
| macOS arm64 | 166 MB | 37 MB | 28.8 min | 1.9 min | 765 / 354 |
| macOS x86_64 | 161 MB | 18 MB | 40.2 min | 2.2 min | 732 / 300 |
| Windows x86_64 | 235 MB | 46 MB | 43.7 min | 5.4 min | 770 / 363 |

### The two stores

`store_benchmark` (below): `float16` vectors of 768 dimensions and about 1.2 KB of text per chunk. The Arrow
store compares the query with every vector (exact); LanceDB uses its IVF-PQ index, re-ranked, as brok does.

- **write**: storing every chunk, committing every 20 480. Embedding, the same for both and far slower, is
  not included.
- **update**: replacing the 8 chunks of one file and committing, as after a save (median of 5).
- **open** and **search**: a new process opens the store and runs 50 queries for 32 results. Memory is the
  highest of that process.
- **disk**: after the first write. For LanceDB it includes replaced data that brok removes later.

Linux x86_64 (`ubuntu-latest`):

| chunks | store | write s | update ms | disk MB | open ms | p50 ms | p95 ms | search memory MB |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 10 000 | Arrow | 0.2 | 147 | 28 | 3.4 | 4.3 | 4.5 | 51 |
| 10 000 | LanceDB | 6.1 | 18 | 38 | 1.1 | 9.7 | 12.1 | 94 |
| 20 000 | Arrow | 0.4 | 351 | 57 | 6.9 | 8.9 | 9.3 | 81 |
| 20 000 | LanceDB | 11.1 | 23 | 77 | 1.1 | 10.3 | 10.7 | 91 |
| 100 000 | Arrow | 7.9 | 1947 | 284 | 39.5 | 44.0 | 45.0 | 319 |
| 100 000 | LanceDB | 20.9 | 68 | 544 | 1.3 | 19.9 | 24.0 | 97 |
| 400 000 | Arrow | 84.8 | 7834 | 1137 | 191.8 | 176.2 | 180.3 | 1219 |
| 400 000 | LanceDB | 102.6 | 248 | 3783 | 1.6 | 65.9 | 76.6 | 124 |

macOS arm64 (`macos-latest`):

| chunks | store | write s | update ms | disk MB | open ms | p50 ms | p95 ms | search memory MB |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 10 000 | Arrow | 0.1 | 58 | 28 | 3.0 | 3.9 | 5.3 | 46 |
| 10 000 | LanceDB | 4.1 | 14 | 38 | 4.9 | 5.6 | 7.6 | 52 |
| 20 000 | Arrow | 0.2 | 168 | 57 | 9.5 | 7.6 | 13.1 | 76 |
| 20 000 | LanceDB | 7.3 | 18 | 77 | 2.6 | 5.5 | 8.4 | 52 |
| 100 000 | Arrow | 2.2 | 743 | 284 | 31.6 | 56.8 | 96.4 | 314 |
| 100 000 | LanceDB | 22.2 | 45 | 663 | 1.8 | 13.6 | 18.1 | 57 |
| 400 000 | Arrow | 124.5 | 12630 | 1137 | 441.8 | 186.6 | 258.1 | 1679 |
| 400 000 | LanceDB | 115.0 | 183 | 4466 | 6.7 | 39.3 | 53.0 | 77 |

Windows x86_64 (`windows-latest`):

| chunks | store | write s | update ms | disk MB | open ms | p50 ms | p95 ms | search memory MB |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 10 000 | Arrow | 0.3 | 284 | 28 | 9.0 | 7.8 | 10.0 | 40 |
| 10 000 | LanceDB | 7.8 | 43 | 38 | 4.2 | 14.7 | 16.8 | 33 |
| 20 000 | Arrow | 0.7 | 704 | 57 | 14.7 | 16.4 | 17.2 | 70 |
| 20 000 | LanceDB | 13.1 | 53 | 77 | 3.3 | 16.1 | 19.4 | 34 |
| 100 000 | Arrow | 12.1 | 3982 | 284 | 71.6 | 81.6 | 87.8 | 304 |
| 100 000 | LanceDB | 30.5 | 157 | 508 | 4.7 | 26.0 | 30.8 | 39 |
| 400 000 | Arrow | 171.2 | 16363 | 1137 | 303.4 | 311.4 | 318.6 | 1182 |
| 400 000 | LanceDB | 206.7 | 554 | 6515 | 4.8 | 59.6 | 73.3 | 57 |

### Without F16C

The Arrow store converts `float16` with the CPU's F16C instructions where there are any. One Linux x86_64
machine (i9-10900KF), with them and with their detection turned off in the `half` crate:

| chunks | p50 ms with | p50 ms without | update ms with | update ms without |
|---:|---:|---:|---:|---:|
| 10 000 | 7.2 | 16.4 | 104 | 169 |
| 20 000 | 14.9 | 32.7 | 192 | 510 |
| 100 000 | 74.3 | 161.4 | 1385 | 2332 |
| 400 000 | 297.8 | 645.2 | 7092 | 3957 |

Search takes about 2.2 times as long. Update times follow the disk more than the CPU, as the last row shows.

### Reading it

- Without LanceDB the binary is about a quarter of the size or less, and builds 5 to 18 times faster.
- Up to 20 000 chunks (about 3 000 source files, going by the index measured in ADR 0017) the two search
  equally fast, within a few milliseconds.
- Above that, exact search grows with the index: at 400 000 chunks 3 to 5 times slower than LanceDB, and
  1.2 to 1.7 GB of memory against 60 to 125 MB. Without F16C, twice as slow again.
- The larger difference was writing. These runs are from before brokspace/brok#308: the Arrow store rewrote
  its file at every commit, so saving one source file cost 0.7 to 4 s at 100 000 chunks and 8 to 16 s at
  400 000, against under 0.6 s for LanceDB. It now writes a small segment: 15 ms at 100 000 chunks on a
  Linux x86_64 development machine (i9-10900KF), with no growth on disk after updates.
- The memory of a search was mostly what decoding read: the whole file, text included, counted as the
  process's memory (249 MB at 100 000 chunks, of which the vectors are 154 MB). The store now hands the
  pages back to the system after checking each batch (Linux), and search peaks at 124 MB on the same
  machine, the write at 168 MB instead of 320 MB. The pages stay in the system cache, so nothing is read
  from disk again. On the 4 core `ubuntu-latest` runner of the Store benchmark (2026-12-02), 100 000 chunks:
  search p50 27 ms, p95 28 ms, peak 197 MB; one file replaced in 17 ms; write peak 221 MB.
- Recall is exact for Arrow (99.8% to 100%, the rounding to `float16`). The LanceDB index returned 100% of
  the exact results up to 20 000 chunks, 83% to 85% at 100 000 and 46% to 48% at 400 000. **Do not take
  these two as what users get**: the vectors are synthetic, with thousands of near ties, and real
  embeddings gave 99% at both sizes ([Vector index](#vector-index)). That test built the index once over all
  the data, while here, as in brok, it is built at the first commit that has 10 000 vectors and not rebuilt
  as the table grows. Whether that matters with real embeddings is not measured.

```sh
cargo test --release -p brok-index store_benchmark -- --ignored --nocapture   # BROK_BENCH_SIZES=10000,100000
```

## Approximate vector index

For brokspace/brok#367 and [ADR 0029](adr/0029-ann-vector-index-for-the-built-in-store.md): the built-in store
with and without graphs (`index.ann`), and LanceDB to compare with. `ann_benchmark` is `store_benchmark` with
a third store, the same synthetic `float16` vectors of 768 dimensions in 200 clusters, recall counted as the share of the exact top 10
that search returns. "graphs MB" is the size of the `.ann` files, included in "disk MB". Graphs are built while
writing, so "write s" includes them.

A quick check on a development machine (4 threads, release, 20 000 chunks, `BROK_BENCH_ANN_THRESHOLD=10000`
because graphs start at 100 000 by default; one run):

| chunks | store | write s | update ms | disk MB | open ms | p50 ms | p95 ms | search peak MB | recall@10 | graphs MB |
|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 20 000 | arrow (exact) | 0.2 | 9 | 57 | 22.6 | 4.7 | 5.0 | 32 | 100.0% | 0 |
| 20 000 | arrow (graphs) | 8.0 | 6 | 59 | 6.4 | 0.9 | 1.1 | 40 | 100.0% | 3 |

The 400 000 chunk acceptance of brokspace/brok#367 (search p50 and memory within twice LanceDB's, recall@10 at
least 0.95, saving one file within the brokspace/brok#308 target) is measured on the 4 core runner by the **ANN
benchmark** workflow (`.github/workflows/ann-benchmark.yml`, on demand only):

```sh
gh workflow run ann-benchmark.yml --ref staging                      # 100 000 and 400 000 chunks, with LanceDB
gh workflow run ann-benchmark.yml --ref staging -f lancedb=false     # without the LanceDB build: much faster
cargo test --release -p brok-index ann_benchmark -- --ignored --nocapture   # locally, BROK_BENCH_SIZES=20000 BROK_BENCH_ANN_THRESHOLD=10000
```

Result of the run of 2026-12-11 (workflow run 48703333546, `staging` at 629e2c5, 4 core Linux x86_64 runner, release
profile, 768 dimension `float16` vectors in 200 clusters, one run, graphs built at the default threshold):

| chunks | store | write s | update ms | disk MB | open ms | p50 ms | p95 ms | search peak MB | recall@10 | graphs MB |
|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 100 000 | arrow (exact) | 1.6 | 9 | 284 | 25.7 | 14.6 | 15.0 | 189 | 100.0% | 0 |
| 100 000 | arrow (graphs) | 35.3 | 11 | 298 | 27.0 | 0.9 | 1.0 | 208 | 100.0% | 13 |
| 100 000 | lancedb (index) | 11.3 | 27 | 540 | 1.2 | 4.6 | 5.6 | 113 | 42.2% | 0 |
| 400 000 | arrow (exact) | 13.0 | 74 | 1137 | 107.3 | 55.2 | 56.8 | 684 | 99.6% | 0 |
| 400 000 | arrow (graphs) | 263.5 | 115 | 1191 | 166.1 | 1.0 | 1.4 | 766 | 99.6% | 53 |
| 400 000 | lancedb (index) | 72.8 | 384 | 4423 | 1.7 | 6.2 | 8.7 | 130 | 26.6% | 0 |

Against the acceptance criteria of brokspace/brok#367 at 400 000 chunks:

- **Search p50 within twice LanceDB's: met.** 1.0 ms with graphs against 6.2 ms for LanceDB, and 55.2 ms without graphs.
- **Recall@10 of at least 0.95 against exact search: met.** 99.6% (100.0% at 100 000 chunks). The 26.6% of the LanceDB row is
  its index as the benchmark builds it, untuned: it says nothing about LanceDB tuned, and is not a comparison of quality.
- **Saving one file: within the benchmark's own baseline, not compared with the brokspace/brok#308 figure at this size.**
  115 ms with graphs against 74 ms without, and 384 ms for LanceDB. The 15 ms of brokspace/brok#308 was measured at
  100 000 chunks on a development machine; the same step takes 11 ms at 100 000 here. brokspace/brok#308 has no figure
  for 400 000 chunks to compare with.
- **Memory within twice LanceDB's: met on heap, by decision.** The search peak of this run is 766 MB with graphs
  against 130 MB for LanceDB (5.9 times, 684 MB without graphs), but 630 MB of it is the vector file mapped into the process,
  not memory the search holds (see "Where the search memory goes" below). The maintainer decided on 2026-12-12 that the
  criterion counts heap only; after the graph loading change below the heap is 95 MB against 130 MB.
- **Binary growth below 5 MB: not measured by this run.** The ADR 0029 comparison measured 0.2 MB for the chosen
  graph code.
- **An index without graph data still opens and searches; `brok status` and `brok doctor` report the graphs:** not
  measured by this run.

Other things the run shows: the graphs cost time at write (35 s at 100 000 chunks and 264 s at 400 000, against 2 s
and 13 s exact), and `open ms` grows from 107 to 166 ms at 400 000 chunks. On disk the built-in store is 1.2 GB at
400 000 chunks against 4.4 GB for LanceDB. One run on one runner: read the figures as an order of magnitude, not as exact.

### Where the search memory goes

For brokspace/brok#563. The benchmark now splits the search peak, from `/proc/self/status`, into **heap** (`RssAnon`: what
the process allocated) and **mapped** (`RssFile`: pages of the memory-mapped segment files that are mapped into
the process; clean, and the system can drop them and read them again). A second run of the 400 000 chunk case
without the LanceDB build (workflow run 48971535644, same runner type, `staging` plus the benchmark change):

| chunks | store | search peak MB | heap MB | mapped MB | after open (heap / mapped) | after the first query (heap / mapped) |
|---:|---|---:|---:|---:|---:|---:|
| 100 000 | arrow (exact) | 177 | 12 | 165 | 12 / 11 | 12 / 165 |
| 100 000 | arrow (graphs) | 195 | 31 | 165 | 12 / 11 | 31 / 164 |
| 400 000 | arrow (exact) | 672 | 41 | 630 | 41 / 15 | 41 / 630 |
| 400 000 | arrow (graphs) | 754 | 123 | 630 | 41 / 15 | 123 / 621 |
| 400 000 | arrow (graphs), graph loaded without the extra copies | 725 | 95 | 630 | 41 / 16 | 95 / 622 |

- **Mapped memory: 630 of the 754 MB.** The vectors of 400 000 chunks are 614 MB in the segment files, and one
  graph query already maps nearly all of them (621 MB after the first query), although a graph query reads about
  3 000 vectors of 1.5 KB, some 5 MB. Opening an index maps 15 MB.
- **Heap: 123 MB with graphs when this run was made, 41 MB without.** The 82 MB the graphs added were the graph file
  read whole (53 MB), a copy of all its links and the links parsed again into the graph, three buffers of about the
  graph's size alive at once while it loaded. Loading now maps the file and parses each link once into the graph
  (brokspace/brok#563): the same run on the changed code (workflow run 48977379259) gives **95 MB** of heap at
  400 000 chunks (41 MB without graphs plus the graph's own 53 MB), and 48 MB against 24 MB at 200 000 chunks. LanceDB's
  130 MB is the same kind of number (it reads with `pread`, so the file pages never count as its own memory):
  95 MB against 130 MB is within 2x, and 754 MB against 130 MB would not be.
- **Why a query maps the whole file.** When a process touches a page of a mapped file the kernel also maps
  the neighbouring pages that are already in the page cache ("fault-around", 64 KB by default, more with large
  folios on recent kernels). A graph query jumps between far rows, so every jump maps a window around a 1.5 KB
  vector. A small test (random 1.5 KB reads, 3 000 per query, in a 307 MB file, kernel 5.4) shows it: one query
  maps 136 MB, five queries 276 MB and fifty 293 MB, the whole file, while `pread` of the same bytes maps nothing.
  The first query of the benchmark on a development machine, 126 MB of 307 MB at 200 000 chunks, agrees with it. On the
  CI runner one query maps almost everything, which this page does not explain (it points to a larger mapping window on
  that kernel); the mapping behaviour, not the search, sets this figure.
- **What it means.** The mapped figure is not memory the search holds: it is clean file pages that count in the
  process's resident size while mapped, are shared with the page cache, and are dropped under memory pressure. It
  does not shrink the search's real need (about 5 MB of vectors and 95 MB of heap at 400 000 chunks), and it
  does count against a container's memory limit until the system reclaims it.

Done: the graph file is mapped and each link parsed once (28 MB less heap at 400 000 chunks). The criterion counts
heap only (maintainer, 2026-12-12). Not done, and not needed for the criterion: release the mapped pages of the
vectors after a query as opening already does (`madvise(DONTNEED)`, a system call per segment per query, and the peak
inside one query stays), or read the vectors of a graph query with `pread` (as LanceDB does; the Arrow buffers are
mapped, so it is a larger change). They would matter for a container with a tight memory limit.

A comparison of the candidates for the ADR (30 000 synthetic vectors, 4 threads, a throwaway benchmark, not kept)
is in the ADR.

## Embedding models (ADR 0048)

`scripts/embedding-eval/` compares the two models on code retrieval: 600 Rust functions of this repository (doc
comment removed) are the corpus, the first line of each doc comment is an English query, and 24 of them were
translated by hand into Portuguese, Spanish and Chinese. Same pipeline as brok (512 tokens, 768 dimensions, one text
per run), ONNX Runtime 1.20 on CPU, 4 threads, a 20-core Linux machine under other load (`nice`), 2026-12-18.

| | nomic-embed-text-v1.5 | qwen3-embedding-0.6b |
|---|---|---|
| Recall@5, English, 600 queries | 0.69 | **0.84** |
| MRR, English, 600 queries | 0.54 | **0.72** |
| Recall@5, English, 24 queries | 0.83 | **0.92** |
| Recall@5, Portuguese | 0.46 | **0.75** |
| Recall@5, Spanish | 0.58 | **0.75** |
| Recall@5, Chinese | 0.33 | **0.83** |
| MRR, Chinese | 0.17 | **0.67** |
| Mean cosine, query to its function | 0.70 | 0.58 |
| Mean cosine, query to any function | 0.59 | 0.30 |
| Query latency | **14 ms** | 81 ms |
| Indexing throughput | **7.5 chunks/s** | 2.4 chunks/s |
| Peak RSS of the process | **0.4 GB** | 1.2 GB |
| Download | **137 MB** | 625 MB |

Qwen3 separates relevant from unrelated code far better (a gap of 0.28 against 0.11), which is what ranking needs.
Its raw cosines are lower: nothing in brok compares a cosine with a fixed number (hybrid search fuses ranks with
RRF, and pack floors are shares of the best hit), so no calibration is needed. Latency misses the roadmap's 25 ms
target on this CPU; the `low` resource profile and `embeddings.unload_after_secs` still bound memory between uses.
