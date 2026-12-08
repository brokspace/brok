# 0022. Model orchestration lives in brok-agent, bounded and off by default

- **Status**: Accepted
- **Date**: 2026-12-02
- Issue: brokspace/brok#164 (epic: brokspace/brok#163; hybrid decision model: brokspace/brok-agent#91 to #93)

## Context

The maintainer's product decision for the orchestration epic: a general-purpose, open-source way to coordinate
several models, local first and provider independent; deterministic policy by default, a small local decision
model only where it helps; sequential and parallel workflows; model analysis and synthesis only, no tool
execution. This ADR records where that code goes, who owns which setting, and what is left out. It was written
from the source, not from the documentation:

- **Provider selection** is `LlmConfig::resolve(requested)` in `brok-agent/src/settings.rs`: the requested
  name, else `llm.default`, else the only provider. `llm` is the global section `brok_core::config::LlmConfig`
  (`default`, `providers`, `fallback`), validated with `deny_unknown_fields`; `LlmProvider` has `base_url`,
  `model`, `api_key_env`, `temperature`, `max_tokens`, `max_input_tokens` and `runs_here()` (a loopback server).
  User defaults are layered by `brok-core/src/user.rs` (`brok setup llm`).
- **A question** is a bus request: `AskRequest { prompt, provider, context_chunks, skill, history }` in
  `brok-sdk/src/payload.rs`, answered by `AskChunk` events and a final `AskDone { provider, model, sources }` or
  `AskFailed`. `brok-agent/src/ask.rs` (`handle`, `answer`, `open_with_fallback`) retrieves context, builds the
  prompt within the token budget (`tuned`, `ContextSettings`), asks one provider through `LlmClient`
  (`src/llm.rs`, OpenAI-compatible chat completions with streaming) and, only before the answer starts and only
  on a quota or rate limit, asks `llm.fallback` (brokspace/brok-agent#82).
- **Limits already exist**: `AskQueue` bounds the questions asked at once (brokspace/brok-agent#50), requests
  are cancelled when whoever asked has left (`RequestCancelled`), and `ask.rs` counts tokens, never keeping
  prompt text.
- **Entry points**: `brok ask` and `brok chat` (`brok-cli/src/cmd/ask.rs`, `chat.rs`, `--provider`, `--json`),
  `brok skill run`, the VS Code chat, and `brok mcp`, which exposes search and memory tools but no ask.
- **Telemetry** is `brok-core/src/metrics.rs` and `activity.rs`: counts and timings, written locally.

[SCOPE.md](../../SCOPE.md) asks for an observed problem and for a check against the core versus shard
boundary, and `.out-of-scope/` rejects a built-in feature that could be a shard, an option for one person's
workflow and non-OpenAI-compatible APIs.

## Observed problem, honestly

What has been seen: someone running out of hosted tokens wanted the work to continue on a local model
(brokspace/brok-agent#27), which led to `llm.fallback`. People already pass `--provider` per question to pick a
model by hand. What has **not** been seen yet: users asking for multi-model workflows. The epic is a product
bet, so it ships behind a switch that is off, with small fixed behavior, and brokspace/brok-agent#93 measures
whether it helps against the single model before it is promoted from experimental. If that measurement shows
no benefit, the code is removed, not kept.

## Decision

1. **Where it lives: a module of brok-agent** (`brok-agent/src/orchestrate/`), not a new crate and not a
   separate shard. A separate shard would have to repeat the provider client, retrieval, token budgeting,
   streaming and fallback, or call `agent:ask` once per step through the bus and lose the budget and
   cancellation. Nothing outside brok-agent needs this logic, so no shared crate is justified yet. The module
   talks to the rest of the agent through two small seams (a step is an `ask`-like call with a provider and a
   prompt, a result is text plus counts), so it can move into a shard later if a second consumer appears.
   `AGENTS.md` of brok-agent gets the module and its rule: no tool execution there.
2. **Off by default.** Without `shards.brok-agent.settings.orchestration.enabled: true`, every request takes
   today's path, byte for byte. `brok ask` callers and old SDK payloads keep working.
3. **Configuration ownership.**
   - `brok-core` owns **roles**: `llm.roles: { <role>: <provider name> }`, validated against `llm.providers`
     like `default` and `fallback`, layered with the user defaults. A role is only an alias for a provider that
     already exists; there is no second provider registry.
   - `brok-agent` owns **workflows and limits**, in its own settings: which workflow is the default, the
     routing rules, per-run limits (steps, parallel calls, tokens, seconds) and the privacy rule.
   - Keys stay in the environment (`api_key_env`), as today.
4. **SDK: one additive field** is needed, `AskRequest.workflow: Option<String>` (serde default, skipped when
   unset), because a workflow is chosen per question (`brok ask --workflow review`). `AskDone` may gain an
   optional, serde-defaulted summary of the steps (provider, model, counts, no text) when brokspace/brok#166
   needs it. No other protocol change. Released as a minor version of brok-sdk (a crates.io publish, which
   needs the maintainer's go-ahead at that time).
5. **Two workflow shapes**, fixed, no graph language:
   - **review** (sequential): a drafting model answers, a reviewing model checks the answer against the same
     retrieved context and the final text is the draft, corrected or confirmed.
   - **panel** (bounded parallel): up to N models answer the same question with the same context at once, and
     a synthesizing model merges the answers, saying where they disagree.
   Both are bounded by the per-run limits; a step that fails ends the run with what was produced and says so.
6. **Deterministic routing first.** A rule table over what the request is (a skill, the length of the
   question, the files in the context, the language) picks a role, and `brok ask --explain` (brokspace/brok#166)
   prints which rule matched. The explanation is part of the result, never only a log line.
7. **Hybrid decision model (optional, recommendation only).** brokspace/brok-agent#91 to #93 add a small local
   classifier that scores the task so that routing can use it. The contract, fixed here so the runtime and the
   classifier can be built and measured separately:
   - typed input (the question text, a few counts, never retrieved code by default) and typed output (labels
     with scores and an `abstain`), bounded input size, a timeout, cancellation, and metadata of the model that
     answered;
   - a failure or an abstention falls back to the deterministic rules, never to another provider;
   - the output is a recommendation; deterministic policy makes the final selection and records both;
   - it runs on this machine, with no network at runtime; the model file is downloaded only by an explicit
     command, with its source, license, version and checksum recorded, and it works offline afterwards;
   - disabled by default; old configuration behaves as before.

   **Runtime and model are not chosen here.** The choice between an optional ONNX Runtime adapter (brok
   already ships `ort` behind the `onnx` feature of brok-index, with no prebuilt runtime for Intel Macs, see
   `release.yml`) and a smaller pure-Rust inference is made in brokspace/brok-agent#91 by measuring binary and
   build size, platform coverage, model size, tokenizer needs, license and CPU time on the reference
   machines, and recorded as an addendum to this ADR. The brok-agent binary is pure Rust and small today; the
   runtime must be optional (a Cargo feature or a separately installed component) so that the default agent does not
   grow.
8. **One run is recorded as counts, in the existing metrics** (`metrics.rs`): workflow, steps, providers and
   models used, token counts, timings, outcome. Prompts and answers are not stored, and nothing is saved to
   memory automatically.
9. **Privacy and limits** (brokspace/brok-agent#54): a role can be marked local only, and then only a provider
   for which `LlmProvider::runs_here()` is true can serve it; a workflow never sends context to a provider the
   rule did not select; `llm.fallback` still applies per step and still only to a loopback provider.
   Per-run limits have defaults and cannot be raised above a hard cap.

## Addendum, 2026-12-02: surfaces

- `brok ask --workflow single|review|panel` (clap lists the valid names), `AskRequest.workflow` and
  `AskDone.steps` shipped in brok-sdk 0.4.0. `--json` and the terminal show the steps.
- **MCP is deferred.** `brok mcp` exposes search and memory only: a coding agent that calls it has a model of
  its own, and an `ask` tool would make Brokspace's configured models, with their keys and tokens, answer
  on every tool call of another program. That deserves its own issue and a decision about who pays and
  what is allowed; it is not needed for the workflows.
- **Routing explanations**: the agent logs why a provider was chosen (`routing.rs` reasons). Returning the
  reasons to the CLI (`--explain`) needs one more additive field on `RunStep`; it waits for someone to ask.

## Addendum, 2026-12-03: classifier runtime and model

Chosen by the maintainer for brokspace/brok-agent#92: `intfloat/multilingual-e5-small` (MIT) on ONNX Runtime,
compared with example sentences per category, so nothing is trained. In brok-agent it is behind the cargo feature
`onnx`, off by default, with `ort` and `tokenizers` at brok's versions; released agent binaries do not include it,
and model files are fetched by hand and checksum verified. A pure-Rust inference was not measured. Measurements and
limits are in brok-agent's `docs/task-classifier.md`: it adds about 430 MB of memory (int8) and abstains on most
requests. The `brok model` download command and shipping it in releases wait for brokspace/brok-agent#93.

## Addendum, 2026-12-07: ordered fallback chain

brokspace/brok#419. `llm.fallback` is one provider name or an ordered list of them, every one on this machine
(`runs_here`). A hosted fallback stays out of scope (`.out-of-scope/hosted-llm-fallback.md`).

- brok-agent asks the provider chosen for the question, then each entry of the list, skipping that provider and
  any it was not given. It moves on only before the answer starts, and only on quota or rate limit, unreachable
  (connection failure, HTTP 502 or 503) or timeout (nothing from the server for 120 s, HTTP 408 or 504).
  Every other error ends the question. The last entry has no timeout, so a setup without fallbacks behaves as
  before.
- The 120 s limit is a constant, not a setting. It measures silence, not the first word: a model that is
  sending (reasoning, keep-alives) is not abandoned.
- The handover to shards stays additive: `llm.fallback` is the first name, as agents up to 0.10.0 expect, and
  `llm.fallback_chain` holds the list when there is more than one.
- Point 9 says the fallback applies per workflow step. brok-agent does not do that: review and panel steps ask
  their provider only. The chain covers single answers and Quick Skill sequences.

## Flow

```text
brok ask --workflow review            (brok-cli: sends AskRequest { workflow })
        │  bus: agent:ask
        ▼
brok-agent  ask.rs ── orchestration off or no workflow ──▶ today's single call (unchanged)
        │ on
        ▼
orchestrate/routing ── rules (+ optional classifier hint) ──▶ roles ─▶ providers (llm.roles → llm.providers)
        ▼
orchestrate/workflow ── review: draft ─▶ review         panel: N answers in parallel ─▶ synthesis
        │   each step: LlmClient (OpenAI-compatible), token budget, limits, llm.fallback
        ▼
AskChunk ... AskDone { provider, model, sources, steps? }     metrics: counts only
```

## Not now

A general workflow or DAG language, a visual editor, a dashboard, tool, shell or file execution by models,
non-OpenAI-compatible APIs (see `.out-of-scope/`), training or learning online, distributed or hosted
orchestration, a marketplace of workflows, automatic memory writes.

## Source files per follow-up issue

| Issue | Changes |
|---|---|
| brok#165 roles | `brok-core/src/config.rs` (`LlmConfig.roles`, validation), `user.rs` (defaults), `docs/configuration.md`, tests in `brok-core` |
| brok-agent#91 runtime | `brok-agent/src/orchestrate/decision.rs` (contract, runtime adapter), `Cargo.toml` (optional feature), `shard.json` if a component is installed |
| brok-agent#92 classifier | `orchestrate/classifier.rs`, a model card and the download command in `brok` (`brok model`) |
| brok-agent#51 routing | `orchestrate/routing.rs`, `settings.rs`, `ask.rs` (one call into the module) |
| brok-agent#52 workflows | `orchestrate/workflow.rs`, `ask.rs`, `llm.rs` (reused, not changed) |
| brok-agent#53 review and synthesis | `orchestrate/prompts.rs` (bounded prompts), `workflow.rs` |
| brok-agent#54 guardrails | `orchestrate/limits.rs`, `privacy.rs`, metrics |
| brok-sdk | `payload.rs` (`AskRequest.workflow`, optional `AskDone` steps), `CHANGELOG` |
| brok#166 CLI and MCP | `brok-cli/src/cmd/ask.rs`, `chat.rs`, `mcp.rs` (an ask tool only if asked for), `docs` |
| brok#167 tests and docs | `brok-cli/tests`, `docs/`, README, release notes |
| brok-agent#93 evaluation | `brok-bench` or an agent test harness, results in `docs/benchmarks.md` |

## Consequences

- No new crate, repository or runtime; existing callers are untouched until a person turns the switch on.
- One small SDK field and one small core field, both additive.
- The value of the feature is measured before it is promoted; the ADR commits to removing it if it is not.
- The classifier is the only part that can add weight to a download, and it is optional and decided by
  measurement.
