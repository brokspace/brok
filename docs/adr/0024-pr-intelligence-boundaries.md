# 0024. PR Intelligence: a deterministic review in `brok review`, published by a separate trusted job

- **Status**: Accepted
- **Date**: 2026-12-05

## Context

brokspace/brok#168 asks where pull-request review belongs before brokspace/brok#169 to #178 add code. The
inventory, with source paths, is in [docs/pr-intelligence/discovery.md](../pr-intelligence/discovery.md).
In short:

- `brok review` exists (`crates/brok-cli/src/cmd/git_assist.rs`). It sends the diff, truncated to 14,000
  characters and without credential files, to `agent:ask` with the `code-review` skill. It needs a model and
  returns free text. `--json` streams the `ask` events.
- `brok verify` (ADR 0019) runs a project's checks after approval and has a versioned JSON report.
- The index keeps, per chunk, the path, lines, symbol, enclosing symbol and signature. It has no reference
  graph: callers and callees can only be approximated by searching for a name.
- Models are reached only through brok-agent (`agent:ask`), with OpenAI-compatible providers, roles and
  workflows (ADR 0022). brok never calls a vendor SDK.
- A repository decides a lot about how brok behaves in it: `brok.yml`, validation profiles and workspace
  skills, which replace built-in skills with the same name (`docs/skills.md`). That is right for your own
  repository and wrong for a change someone else proposes.
- `SCOPE.md`: a team's review policy is a skill or a shard, not a core feature.

## Decision

1. **Everything for v1 lives in the `brok` repository; no new repository or crate.**
   - `brok-core::review`: the finding contract, the diff model, location checks and the analyzers that need
     only git and files. It sits next to `brok-core::verify`, which it reuses.
   - `brok-index`: review context, a bounded query over the existing index (brokspace/brok#170).
   - `brok-cli`: `brok review` wires them together and writes the report.
   - The GitHub workflows are YAML documented in `docs/` and used in `brok` first. A reusable workflow in
     `brokspace/.github` or a Marketplace Action comes later and needs the maintainer's approval
     (open question 1).
   - brok-sdk is not changed. Findings become a wire type only when a shard has to produce them, with its
     own ADR, as ADR 0015 does for source control.
2. **The contract is a versioned JSON report owned by brok** (brokspace/brok#169), serialized with serde as
   the `brok verify` report is, with `schema_version` and a JSON Schema in `docs/`. SARIF 2.1.0 is an output
   mapping of the same report, in line with brokspace/brok#92, not a second schema. Each finding has a
   stable rule id, a `kind` (`observed` for a rule, `hypothesis` for a model), a severity (`error`,
   `warning`, `note`, as in SARIF), a confidence, a location and its provenance. A location must be on the
   new side of a hunk of the reviewed diff; a line outside the diff becomes a file-level finding, and a
   path not in the diff is dropped and counted.
3. **Deterministic review is the default mode, not a fallback.** It needs no model, no network and no
   credentials, and it is what CI runs. The first analyzers (brokspace/brok#171) use only what exists:
   - a summary of changed files and symbols;
   - credential files and secret-looking values added (`is_credential_file`, `mask_secrets`);
   - binary, generated and large files;
   - source changed without a test change nearby, as a `note` with low confidence;
   - the result of a `brok verify` profile, only when it is asked for (`--verify <profile>`), with that
     command's approval rules.

   An analyzer that cannot run is reported as `unavailable`, never as passed. Nothing is called a
   vulnerability on the strength of a pattern.
4. **The model is optional and goes through brok-agent** (brokspace/brok#172). brok sends a bounded diff and
   context through `agent:ask` and asks for findings as JSON. It validates them against the contract and the
   diff. A malformed answer is an analyzer error, not a finding. Findings from a model are always
   `hypothesis` and never fail a run unless `--fail-on` is extended to them on purpose. A failing model keeps
   the deterministic findings.
5. **One command, old behavior kept** (brokspace/brok#173). `brok review`, `--staged`, `--base`,
   `--provider` and `--json` keep working as today. The new pipeline is behind new flags: `--report [FILE]`
   (stdout by default), `--format json|markdown|sarif`, `--head <rev>`, `--with-model`, `--verify <profile>`
   and `--fail-on <severity>`. Exit codes match `brok verify`: 0 when nothing reaches `--fail-on`, 1 when a
   finding does (or on an operational error, as every brok command), 2 for a usage error, 3 when a required
   analyzer could not run. `brok review` never writes files outside `--report`, commits, pushes, approves or
   merges.
6. **The policy of a review comes from the trusted side.** With `--head`, brok reviews `base...head` from
   git objects: it reads the changed files with `git show <head>:<path>` and does not check out the head.
   `brok.yml`, workspace skills and validation profiles are read from the working tree, which in CI is the
   base. Files of the head are data, never configuration or instructions.
7. **On GitHub, analysis and publishing are two jobs** (brokspace/brok#174, #175).
   - Analysis runs on `pull_request` with `contents: read` and no secrets. It checks out the base, fetches
     the head commit and runs `brok review --head <sha> --report`. It never builds or runs PR code unless a
     maintainer adds `--verify`, which still has no secrets and no write token. It uploads the report, with
     the exact base and head SHAs in it.
   - Publishing runs on `workflow_run`, never checks out the PR, and has only `checks: write` and
     `pull-requests: write`. It accepts the report only if the schema, repository, PR number and head SHA
     match what the GitHub API says now. It escapes every string from the report (file names are input
     too), caps its size, and updates its own comment and Check Run instead of adding more.
     It also has two read-only permissions: `actions: read`, to download the analysis run's artifact,
     and `contents: read`, to check out its own script from the default branch (never the PR).
   - No `pull_request_target`, no automatic approval or merge. Third-party actions are pinned to full
     commit SHAs.
   - A model on fork PRs is not supported in v1: forks get no secrets, and a local model in CI is too slow
     to be useful.
8. **Privacy is stated per mode.** Deterministic: nothing leaves the machine or the runner. Local model: the
   diff and bounded context go to the configured local server. Hosted model: the same goes to the provider,
   which must be configured by the user (`api_key_env`, and `brok trust` for a server named by the
   repository). Credential files are never sent (as today). Masking secrets in the diff before it is sent
   is new work for #172.
9. **Platforms, licence and releases are brok's**: Linux, macOS (Intel included: review needs no
   embeddings) and Windows; `MIT OR Apache-2.0`; released with brok through Promote, no separate package.

## Sequence

1. #169 contract, with fixtures.
2. #171 and #173 together: deterministic analyzers and `brok review --report`, usable locally end to end.
3. #170 review context, then #176 evaluation corpus (deterministic part in ordinary CI).
4. #172 model adapter, measured against #176.
5. #174 analysis workflow, then #175 publishing, tried on `brok` itself.
6. #177 documentation, #178 release readiness.

#92 (SARIF and SBOM for the Hub checker) and #93 (Hub action) reuse the SARIF mapping and the two-job
pattern; neither blocks this work.

## Alternatives considered

- **A new `brok-review` crate or repository**: nothing outside `brok` needs it yet, and the code it would
  hold depends on `brok-core` and `brok-index` anyway. Split it when a second consumer appears.
- **Findings as a brok-sdk type now**: freezes a public contract before any shard produces findings.
- **A review shard**: shards cannot read git objects of another revision or answer a CLI command with a
  report; it would need new SDK contracts for one consumer.
- **Model-first review with a deterministic fallback**: makes CI depend on credentials and makes quality
  depend on a model the user may not have.
- **One job that analyzes and comments** (`pull_request_target`): gives a write token to the job that reads
  untrusted input. Rejected.
- **A call graph for context**: the index has none, and building one per language is a project of its own.
  v1 searches for the changed symbols' names and says that this is an approximation.

## Consequences

- `brok review` keeps its current behavior. Users opt in to reports with `--report`.
- New analyzers, report fields and outputs are additive within a `schema_version`; a breaking change raises
  it and is listed in the changelog.
- Reviewing a head with `--head` cannot use the head's own skills or profiles, even when they are better.
  A repository that wants a different review policy changes it on its default branch first.
- The quality of model findings is judged by #176, not by how many there are.

## Maintainer decisions (2026-12-05)

1. **Workflow location:** the workflows start in `brok` and are documented in `docs/`. A reusable workflow
   in `brokspace/.github` or a public Action repository is decided when another project wants to use it.
2. **`--fail-on` defaults to `error`.** Warnings and notes are reported without failing the run.
3. **No hosted model in brokspace's own CI for v1.** CI runs the deterministic review only; model review
   stays a local, opt-in step until #176 shows it is worth a budget.
4. **Priority:** PR Intelligence starts now, with #169.
