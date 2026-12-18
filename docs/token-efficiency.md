# Token-efficient reads

Coding agents often read a whole large file, or several, when a task needs a few symbols or a line range. Each full
read stays in the primary model's context. Brokspace answers that locally first: a read policy that says when a
full read is wasteful, a focus mode of `brok pack` that returns cited excerpts, an opt-in hook that enforces the
policy in Claude Code, and the `bulk-read` skill that tells agents when to use them. The design is
[ADR 0046](adr/0046-token-efficiency-routing.md).

Everything on this page runs on your machine, offline, with no model. Nothing is sent anywhere.

## The pieces

| Piece | Command | What it does |
|---|---|---|
| Read policy | `brok context read-policy --path F [--mode full\|range\|edit] [--offset N --limit N] --json` | `allow`, `suggest_targeted_read` or `suggest_bulk_read`, with a reason and a next step. Reads only size, line count and the requested range |
| Focused pack | `brok pack "<question>" --focus --path P [--symbol S]` (MCP `brok_pack` with `focus: true`) | Only the code of the given files, folders and symbols, cited `path:start-end` ([details](memory.md#context-packs)) |
| Hook | `brok setup hooks` | Claude Code only, opt-in: denies a full `Read` the policy redirects ([details](integrations.md#large-read-hook-claude-code-opt-in)) |
| Skill | `bulk-read` (model-invoked) | When to use a focused pack instead of whole files, and when not to ([skills](skills.md)) |

```sh
brok context read-policy --path src/big_module.rs --json
brok pack "what does the retry loop do?" --focus --path src/net --symbol retry_policy --max-tokens 4000
```

## Limits

- Threshold: a full read of a file over **64 KiB or 800 lines** is redirected. Change it per call with
  `--max-bytes` and `--max-lines`. The numbers come from the token scenarios below, not from other tools.
- Ranged reads, reads for an edit (`--mode edit`), small files, missing or unreadable files, paths that leave the
  workspace and malformed input are always `allow`: the policy fails open.
- A focused pack keeps the pack's limits: `--max-tokens`, up to 12 excerpts of a file and 40 in all, each up to
  200 lines or 8 KiB, with what was cut reported. Secrets are masked and credential files left out, as in any pack.
- Same input, same pack.

## When not to use it

Read the file yourself when you will edit it, when you debug, when an architecture or security decision depends on a
line you might miss, when you need an exact string, or when the file is small. The policy allows these reads, and
the hook never blocks them.

## Worker delegation and code generation: not planned

ADR 0046 made an optional `worker` role (brokspace/brok-agent#179) and reference-grounded generation
(brokspace/brok-agent#180) conditional on the token scenarios showing that local retrieval leaves a primary-token
gap of at least 20% at equal quality. The scenarios below did not (87 to 92% of the primary input already removed
locally), so both were closed as not planned on 2026-12-18 (gate record: brokspace/brok#626), together with the
`code-write` skill and the generation scenarios of brokspace/brok#628. No repository content goes to any model
through these commands. Deterministic scaffolding needs no model at all: `brok shard templates` and
`brok shard new --template rust-minimal` (see [Shards](shards.md)).

## Measured results

From the `tokens-*` scenarios of `brok-bench` ([benchmarks](benchmarks.md#token-scenarios-tokens-)), brok 0.31,
synthetic versioned workspace. Provider: the stub (estimates at 4 characters per token, `estimated: true`); no
worker; no real model, so these are not answer-quality scores. Latency is not reported for these scenarios.

| Scenario | Primary input, full read | Primary input, routed | Worker tokens | Coverage full → routed |
|---|---:|---:|---|---|
| large single file | 35,860 | 4,216 | none (no worker) | 1.00 → 1.00 |
| source and test pair | 32,976 | 4,124 | none | 1.00 → 0.75 |
| multi-file flow | 51,530 | 4,264 | none | 1.00 → 1.00 |
| small file (control) | 65 | 65 | none | 1.00 → 1.00 |
| debugging (control) | 35,856 | 35,856 | none | 1.00 → 1.00 |

Coverage is the share of the task's known identifiers in what the model receives. Your numbers depend on your
files, your model and your tasks; no savings are promised beyond these scenarios. Reproduce them with:

```sh
brok-bench run --only tokens-large-file,tokens-source-test,tokens-multi-file,tokens-small-file,tokens-debug-control --out tokens.json
```

Provider usage that a model does not report is recorded as `null`, never 0, in `brok usage` and in the bench.

## Turning it off

- One session: `BROK_READ_POLICY=off`.
- The hook: `brok setup hooks --remove` (add `--local` if you installed it there) restores your settings exactly.
- The skill is guidance only; without it, agents read as before. `brok pack` without `--focus` is unchanged.

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| Claude Code refuses to read a large file | The hook redirected it: use a ranged read (`offset`, `limit`), `brok search`, or `brok pack --focus`; or `BROK_READ_POLICY=off` |
| `brok setup hooks --status` says advisory | Only Claude Code supports enforcement; Cursor, VS Code and Codex get the skill and MCP guidance |
| A focused pack says the index is stale or missing | Run `brok index` (or keep `brok run` going) |
| `--focus` is refused | Give at least one `--path` or `--symbol` |
| A file read through `cat` was not redirected | The hook sees the `Read` tool only; shell commands are not parsed |
