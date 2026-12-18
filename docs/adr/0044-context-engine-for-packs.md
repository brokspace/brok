# 0044. An opt-in context engine for Context Packs: recency, co-change and code links over the lexical lookup

- **Status**: Accepted (2026-12-17: opt-in engine shipped, default still `lexical`)
- **Date**: 2026-12-17
- Issue: brokspace/brok#618 (engine), brokspace/brok#617 (pack-recall), epic brokspace/brok#612; related: brokspace/brok#372 (Context Packs),
  brokspace/brok#71 (benchmarks), brokspace/brok-agent#23 (token-aware context assembly), ADR 0045 (Pocket Context)

## Context

`brok pack` picks code by the words and names of the task over BM25 chunks, without a model or a graph
(`crates/brok-index/src/pack.rs`, `context.rs`: "There is no call graph"). It is deterministic, offline and cheap.
Nothing measures how often it finds the files a task really touches.

brok-context-lab (a sidecar, no change to brok) measured it on the git history of 8 repositories (Java, Go, Python,
TypeScript, Markdown-heavy; 106 to 1998 files): the index and the graph are built at a split commit, every later
commit is a task (its message) and the files it changed are the answer. A re-implementation of the pack's lexical
lookup (`lexical`) was compared with an engine that adds, on top of it:

- **recency**: how often and how lately each file changed before the snapshot (half-life 50 commits);
- **co-change**: files changed together in earlier commits (commits of at most 20 files);
- **code links**: imports, symbols defined in at most two files, code and its test files;
- **folder**: a small bonus for files next to the best lexical hits;

combined as `lambda * lexical + (1 - lambda) * personalized PageRank(seeds = lexical hits) + dir + recency`.

Results (objective `0.5 nDCG@10 + 0.25 Recall@10 + 0.25 Recall@20`, mean over repositories):

| | lexical (today) | engine, untuned | engine, tuned |
|---|---|---|---|
| Held-out tasks (odd commits; tuned on even ones) | 0.473 | 0.484 | **0.574** (+21%) |

Leave-one-repository-out (tuned on 7, measured on the 8th, all its tasks), mean of 8:

| | Recall@10 | MRR | nDCG@10 |
|---|---|---|---|
| lexical | 0.502 | 0.437 | 0.394 |
| engine | **0.614** | **0.544** | **0.485** |

The engine wins Recall@10 on 8 of 8 repositories and MRR and nDCG@10 on 7 of 8 (one Java service loses about 0.06
MRR). Ablation on held-out tasks: without recency 0.467 (the main signal), without co-change 0.561, without imports,
symbols, tests or folder within 0.003 of the full engine. Cost on a laptop CPU (Apple Silicon, release build): 0.2 to 2 ms per task up to 660 files, 4.7 ms at 2000 files
and 30 000 graph edges (lexical 2.8 ms), no model, no network. The engine's top 10 files fill more of the budget
(about 3900 to 5400 estimated tokens against 2400 to 4600 for lexical, all within the 6000-token default).

## Decision

1. `brok pack` gets an **opt-in** engine, `pack.engine: lexical | graph` in `brok.yml` and `--engine` on the
   command line, default `lexical`. The default changes only in a later release, after the comparison with the real
   `brok pack` on Linux (the lab's `brok` method) confirms the lexical re-implementation and the gain, and after
   `brok-bench` measures memory and time on the large benchmark repositories.
2. The engine is built from data brok already has or can read without a model: the index's chunks and symbols, and
   the local git history (`git log --name-only`, bounded to 5000 commits). The graph is kept per partition next to
   the BM25 index and updated incrementally from the commits `brok index` sees.
3. Every pick keeps saying why: the lexical words, and the strongest graph evidence (`changed with X in 3 commits`,
   `test pair of X`, `imports X`, `changed often lately`), in the pack text and in `--json`.
4. Same input, same pack: the history read is part of the input. The parameters are fixed constants in the release,
   tuned with the lab on public and volunteered repositories, and listed in the pack JSON.
5. Retrieval quality becomes a measured property: a `brok-bench` scenario replays history the way the lab does,
   and any change to pack selection states before/after numbers, as AGENTS.md asks for CPU and memory.

## Consequences

- Recency favours files that are active. A task about a quiet corner of the code relies on the lexical part
  (`lambda` keeps it about 40% of the score); the pack still marks why each file is there.
- Shallow clones have little history: the engine then degrades to lexical plus code links, with a note.
- Co-change and recency read only local git history: nothing leaves the machine, no model is downloaded.
- Pocket Context items (ADR 0045) join the graph as nodes linked to files and symbols through `relates_to`, so
  the walk reaches an item when the task reaches the code it is about.
- Not decided here: an optional embedding re-ranking stage (CPU by default, GPU through ONNX Runtime execution
  providers) measured by the same scenario; `brok ask` using the engine's pack.

## Update 2026-12-18

Decision accepted on 2026-12-18:

- The graph is updated on use: when a pack or search runs, it reads the commits it has not seen yet and updates the
  graph incrementally, rather than rebuilding it.
- No symbol-reference edges: the graph links files through imports, test pairs, folders, co-change and recency only.
- `lexical` stays the default engine; `graph` remains opt-in through `pack.engine` or `--engine graph`.
- CI runs the graph engine on the repository itself (job `graph engine (lean)`, not a required check yet) and fails
  if it errors or returns an empty pack.

## Reference implementation

brok-context-lab (`src/graph.rs`, `src/retrieve.rs`, `src/eval.rs`, `src/tune.rs`) is the measured prototype; its
tuned constants are in `data/params.json` of the plan. The tuned values (rounded): seeds 26, alpha 0.90, lambda 0.42,
import 2.03, reference 0.18, co-change 0.92, test 2.14, folder 0.14, recency 0.97.
