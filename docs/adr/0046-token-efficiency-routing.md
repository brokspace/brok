# 0046. Token-efficiency routing: local retrieval first, an optional worker second, usage that is never invented

- **Status**: Accepted (maintainer decision, 2026-12-18)
- **Date**: 2026-12-17
- Issue: brokspace/brok#622, part of the resource-efficiency epic brokspace/brok#78 (Phase 4). Builds on [0044](0044-context-engine-for-packs.md) for retrieval and [0022](0022-orchestration-boundary.md) for providers; related: brokspace/brok#372 (Context Packs), brokspace/brok#521 (`brok usage --json`), brokspace/brok-agent#23 (token-aware context assembly).

## Context

Coding agents often read a whole large file, or several, when the task needs a few symbols, a line range or a short cited summary. Each full read lands in the primary model's context and stays there. Spotify's Shunt plugin answers this with three layers: a hook that blocks large full reads, scripts that send bulk reading or boilerplate to a cheaper worker model, and skills that say when to use them. It reports 82 to 94% fewer primary-agent input tokens on its own scenarios; those are its numbers, not a Brokspace forecast.

Brokspace already has most of the pieces: a local index and `brok search`, Context Packs (`brok pack`, MCP `brok_pack`), token budgeting and redaction in brok-agent, provider roles in `llm.providers`, `brok usage`, Agent Skills and `brok-bench`. A direct port would add a second retrieval path, a second provider registry and a platform dependency. This ADR fixes the boundaries before any of the child issues (brokspace/brok#623 to #629, brokspace/brok-agent#179 and #180) is implemented. It does not define retrieval: that is ADR 0044.

## Decision

The seven questions of brokspace/brok#622, answered in order.

1. **When local retrieval is enough, and when a worker is justified.** Local retrieval is the default and always comes first: a targeted read (offset and limit), `brok search`, symbol lookup, or a focused Context Pack. A worker is justified only for semantic questions across more source than fits the primary budget (many files, or one very large file, where a cited summary is enough). Never delegated: debugging, architecture and security decisions, exact edits, small files, and anything that needs full fidelity. The worker and generation (brokspace/brok-agent#179, #180) are built only if the token scenarios (brokspace/brok#628) show local retrieval leaves a primary-token gap of at least 20% at equal quality.
2. **Read-policy semantics and thresholds.** `brok context read-policy --json` (brokspace/brok#623) answers `allow`, `suggest_targeted_read` or `suggest_bulk_read` with a reason and a next step. It reads metadata only (size, line count, file type, requested range), sends no content and writes nothing. Targeted reads, small files and direct reads for exact edits are allowed; missing or unreadable paths, malformed input and unsupported clients fail open (the decision is `allow`, the error is the client's normal one). The threshold is configurable, starts at 64 KiB or 800 lines (not Shunt's 350 lines) and is retuned from benchmark data. Decisions are advisory; only an opt-in hook (brokspace/brok#627, `brok setup hooks`) enforces them, and it never overwrites user hooks.
3. **The worker is an optional named role.** A `worker` role in the existing `llm.providers` and roles configuration, using the same OpenAI-compatible client, credentials, redaction, run limits, timeout and cancellation. Absent means disabled. No second provider registry, no new runtime, no hosted service.
4. **No `brok read` command.** Local bulk read is a focus mode of `brok pack`: `--paths`, `--symbols` and `--focus`, and the same parameters, additive, on MCP `brok_pack` (brokspace/brok#624). It uses the context engine when `pack.engine: graph` (ADR 0044) and the lexical path otherwise. With no new flags the pack is byte-identical and `PACK_SCHEMA` is unchanged.
5. **Ownership.** brok (Rust) owns policy, path safety, retrieval, pack focus, payload sizing, templates (brokspace/brok#625), skills (brokspace/brok#626), the hook adapter and the safe write boundary for generated files. brok-agent owns provider calls, the worker and generation. Hook adapters are thin wrappers that call the Rust policy command and decide nothing themselves. A worker never runs tools, shell commands, builds or tests, and generated code is never executed.
6. **Privacy, local-only, fallback, cancellation, compatibility.** Repository content sent to a worker is bounded excerpts with paths and line references, redacted first, marked as untrusted data; worker output is untrusted and its references are checked against what was sent. Local-only mode is authoritative: no silent fallback from a local to a hosted provider, ever. Timeouts and cancellation propagate to worker requests; a partial batch is reported as partial. Generation is dry-run by default, workspace-contained, atomic create, no implicit overwrite. With the worker absent and no new flags, `brok ask`, `brok pack`, MCP tools, bus and SDK payloads, config files and skill exports behave exactly as today.
7. **Evaluation separates primary savings from total cost and quality.** `brok-bench` reports primary, worker and total tokens, latency and a quality score separately (brokspace/brok#628; the shared harness, scenario kind `quality` and the stub provider land with pack-recall, brokspace/brok#617). The rubric scores correctness, source coverage, citations, convention match, and compile or test results for generated code. CI gates only deterministic metrics, with a stub provider; real-model runs are opt-in. `brok usage --json` grows additively: `role: primary | worker` and an `estimated` flag that keeps estimates apart from provider-reported counts. **When a provider does not report usage, the count is `null`, never 0**, and totals that include an unknown part say so instead of adding zero. Metrics hold counts and timings only: no prompts, source, answers or file paths (an allowlist test pins the fields).

## Data flow

```mermaid
flowchart LR
  A[Agent read request] --> P{brok context read-policy}
  P -- allow --> F[Full or ranged read, as asked]
  P -- suggest_targeted_read --> T[Ranged read or brok search]
  P -- suggest_bulk_read --> K[brok pack --focus / brok_pack focus]
  K --> R[Cited excerpts path:start-end, secrets masked, untrusted framing]
  K -. "worker role configured and the task is semantic (brok-agent#179)" .-> W[Worker in brok-agent: bounded, redacted excerpts]
  W --> C[Cited summary; references checked against what was sent]
  R --> A2[Primary model]
  C --> A2
  F --> A2
  T --> A2
```

The hook of `brok setup hooks` sits on the first arrow for Claude Code only and turns `suggest_*` into a deny with the next step; every other client gets the same decision as advice (skills, MCP). Nothing on the dotted path runs unless a `worker` role exists.

## Baseline scenarios and quality rubric

The `tokens-*` scenarios of `brok-bench` (`crates/brok-bench/src/tokens.rs`, baseline `crates/brok-bench/baselines/tokens.json`, brokspace/brok#628) are the baselines: a large single file, a source and test pair, a multi-file flow, a small-file control and a debugging control (direct read compared with the routed read), plus two generation scenarios (Rust test from a reference, minimal Rust shard) that wait for brokspace/brok-agent#180. Each task is scored on:

| Criterion | Question | Measured by |
|---|---|---|
| Correctness | Are the stated facts true of the code? | Expected facts per task (controlled eval) |
| Source coverage | Did the context hold the lines the task needs? | Expected line ranges found (deterministic, gated) |
| Citations | Does every claim cite `path:start-end` that was sent? | Reference check (deterministic) |
| Convention match | Does generated code follow the reference? | Template and lint checks |
| Compile and tests | Does generated code build and pass? | `cargo check` / `cargo test` on the output, never executed by the worker |

## Source map for the child issues

| Concern | Files |
|---|---|
| Read policy (brokspace/brok#623) | `crates/brok-core/src/read_policy.rs`, `crates/brok-cli/src/cmd/context.rs` |
| Hook adapter (brokspace/brok#627) | `crates/brok-cli/src/cmd/setup/hooks.rs` |
| Focus mode of packs (brokspace/brok#624) | `crates/brok-index/src/pack.rs`, `crates/brok-index/src/engine.rs`, `crates/brok-cli/src/cmd/pack.rs`, `crates/brok-cli/src/cmd/mcp.rs` |
| Templates (brokspace/brok#625) | `crates/brok-cli/src/cmd/shard_template.rs`, `crates/brok-cli/src/cmd/skill.rs` |
| Skills (brokspace/brok#626) | `skills/engineering/bulk-read/`, `skills/*/README.md`, `ask-brok`, `brok-context` |
| Usage and metrics (brokspace/brok#628) | `crates/brok-cli/src/cmd/usage.rs`, `crates/brok-bench/src/{tokens,provider,report,compare}.rs` |
| Worker and generation | brokspace/brok-agent (#179, #180) |
| Docs (brokspace/brok#629) | `docs/token-efficiency.md` (to come), `docs/integrations.md`, `docs/memory.md`, `docs/benchmarks.md` |

## Consequences

- One retrieval path (packs and the ADR 0044 engine), one provider registry, one template system (shared with the Pocket Context scaffolder of brokspace/brok#613).
- Savings are claimed only with their scenario, model, primary and worker tokens, latency and quality (brokspace/brok#629); Shunt's figures are comparison data.
- Advisory routing ships first and costs nothing when unused; enforcement and delegation are opt-in and can stay unbuilt if the measurements do not justify them.
- Unknown usage stays visible as unknown, so dashboards (for example the editor's token view) may show gaps rather than wrong totals.

## Alternatives considered

- **Port Shunt as is**: depends on a platform Brokspace does not have and duplicates retrieval and provider configuration.
- **A new `brok read` command**: a second entry point next to `brok pack` with the same job.
- **Delegate every large read to a worker**: spends worker tokens where a targeted read or pack is enough, and hides total cost.
- **Count unreported usage as 0**: makes totals look better than they are and breaks comparisons between providers.
