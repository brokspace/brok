# PR Intelligence: discovery (brokspace/brok#168)

Companion of [ADR 0024](../adr/0024-pr-intelligence-boundaries.md). Tracking issue: brokspace/brok#178. Facts
below were read from the repositories on 2026-12-05 (brok `staging` at b666c92, brok-agent `staging` at
5dd0ea7).

## 1. Repositories

From `gh repo list brokspace` and each checkout's `origin`. Every repository's default branch is `staging`
(except `homebrew-brok`: `main`); the Promote workflow moves `staging` to `main` and tags releases.

| Repository | Language | Role for PR Intelligence |
|---|---|---|
| `brok` | Rust | Owns all of v1: contract, analyzers, context, CLI, workflows |
| `brok-agent` | Rust | Model calls through `agent:ask`, unchanged unless #172 needs a setting |
| `brok-sdk` | Rust | Not changed in v1 (ADR 0024, point 1) |
| `.github` | YAML | Organization workflows (`promote.yml`, `pr-policy.yml`, `lint.yml`); a possible home for a reusable review workflow later |
| `website` | TypeScript | Receives `docs/` by `scripts/sync-docs.mjs` (#177) |
| `vscode` | TypeScript | Could show a report later; out of v1 |
| `brok-shard-template`, `brok-obsidian`, `brok-api-watch`, `brok-fde`, `brok-dock`, `example-nestjs`, `homebrew-brok`, `ide`, `brand` | various | Not involved |

Licence: `MIT OR Apache-2.0` (`LICENSE-MIT`, `LICENSE-APACHE`, workspace `Cargo.toml`). Release platforms
(`.github/workflows/release.yml`): Linux x86_64 (glibc 2.31) and aarch64, macOS aarch64 and x86_64 (text
search only), Windows x86_64.

## 2. What exists and can be reused

| Capability | Where | Use in PR Intelligence |
|---|---|---|
| `brok review` | `crates/brok-cli/src/cmd/git_assist.rs` | Kept as is; gains `--report` and friends (#173) |
| Diff target selection | `review_target` in the same file | Base for `--base`/`--head` handling |
| Credential files left out | `without_credentials`, `brok_core::fsutil::is_credential_file` | Same rule for every mode; also an analyzer |
| Secret masking | `brok_core::memory::mask_secrets` | Secret-looking values analyzer; masking before a model (#172) |
| `code-review` skill | `skills/engineering/code-review/SKILL.md` | Instructions for the model step |
| Workspace skill override | `brok_skills::Catalog::load`, `workspace_skills_dir` | Must come from the base, not the head (ADR 0024, point 6) |
| `brok verify` | `crates/brok-core/src/verify/` (`report.rs` has `schema_version`), ADR 0019 | Opt-in analyzer (`--verify`); its report style is the model for the review report |
| Chunk metadata | `crates/brok-index/src/schema.rs`: path, lines, `symbol`, `parent`, `signature` | Changed-symbol summary; context by symbol name |
| Syntax-aware chunking | `crates/brok-index/src/chunk/ast.rs`, `language.rs` | Rust, Python, JavaScript, TypeScript, Go, Java, C#; other languages are plain text |
| Search | `brok search --json`, `SearchRequest` over the bus | Context retrieval (#170) |
| Model calls | brok-agent `src/ask.rs`, `src/llm.rs`, `src/orchestrate/` (ADR 0022) | Optional model step through `agent:ask` (#172) |
| Pre-indexation review | brok-agent `src/review.rs`, `ReviewResult` in brok-sdk | Different purpose (a verdict per file before indexing); not reused |
| Project trust | `crates/brok-core/src/trust.rs`, `brok trust` | Servers a repository names are not used without approval |
| Benchmarks | `crates/brok-bench` | Home for the evaluation corpus runner (#176) |
| Provenance attestations | `release.yml` (`actions/attest-build-provenance`) | Lets the CI job verify the brok binary it downloads |

## 3. Gaps

| Gap | Issue |
|---|---|
| No machine-readable review output; `--json` streams model text | #169, #173 |
| `brok review` needs a model | #171, #173 |
| No reference graph (callers, callees, imports) in the index | #170 approximates by symbol name; a graph is out of v1 |
| No way to review a commit without checking it out | #173 (`--head`, reading git objects) |
| The diff sent to a model is not masked for secrets | #172 |
| No GitHub workflow or publishing step | #174, #175 |
| No corpus to judge findings | #176 |

## 4. Data flow and trust boundaries

```
local:   working tree ──git diff──▶ brok review ──▶ analyzers ──▶ report (stdout or file)
                                        │
                                        └─(--with-model)─▶ agent:ask ──▶ configured model server

GitHub:  [analysis job: pull_request, contents: read, no secrets]
           checkout base ─▶ fetch head ─▶ brok review --head <sha> --report ─▶ artifact
         [publishing job: workflow_run, checks/pull-requests: write, no checkout of the PR]
           download artifact ─▶ validate repo, PR, head SHA, schema ─▶ Check Run and one comment
```

| Input | Trusted? | Rule |
|---|---|---|
| Base revision (`brok.yml`, skills, profiles) | Yes, it is what the maintainers merged | Read from the working tree |
| Head revision (code, file names, `.brokspace/`) | No | Read as data with `git show`; never configuration, never run without `--verify` |
| Model output | No | Validated against the contract and the diff; `hypothesis` findings only |
| Report artifact in the publishing job | No, until checked | Repository, PR number, head SHA and schema must match |

## 5. Deferred

- A reference graph, language servers, and analyzers for languages without syntax-aware chunking.
- Model review of fork PRs, inline comments beyond the validated locations, and any automatic approval.
- A Marketplace Action or a reusable workflow for other organizations (ADR 0024, open question 1).
- Showing reports in the VS Code extension.
