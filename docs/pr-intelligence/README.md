# PR Intelligence: user guide

`brok review --report` reviews a change and writes one report: findings with evidence, the files it read and
skipped, the code around the change, and optional checks. It runs on your machine, in CI, or on every pull
request of a GitHub repository. It is advisory: it never approves, merges, pushes or edits code.

This page is the guide. The reference pages go deeper:

| Page | What it holds |
|---|---|
| [report.md](report.md) | Every flag, the analyzers and rules, the model review, the report format ([schema](report.schema.json)) |
| [github-workflow.md](github-workflow.md) | The two GitHub workflows step by step, and their threat models |
| [evaluation.md](evaluation.md) | How the review is measured, its scores and every known miss |
| [discovery.md](discovery.md) and [ADR 0024](../adr/0024-pr-intelligence-boundaries.md) | Why it is built this way |

## Versions and platforms

| You want | brok version |
|---|---|
| `brok review --report` and `--verify` | 0.21.0 or newer |
| `--with-model` | 0.22.0 or newer |

The deterministic review runs wherever brok does: Linux (x86_64, aarch64), macOS (Apple Silicon and Intel) and
Windows (x86_64). CI tests it on Linux, macOS and Windows. The GitHub analysis workflow runs on Linux x86_64
runners.

## Review your change locally (no model)

Install brok ([getting started](../getting-started.md#1-install-brok)), then in a git repository:

```sh
brok review --report                              # uncommitted changes, JSON on stdout
brok review --report review.md --format markdown  # a report for people
brok review --staged --report --format markdown   # only what is staged
brok review --base main --report --format markdown  # the commits of this branch (main...HEAD)
brok review --base main --head feature --report   # main...feature, read from git objects, nothing checked out
```

No model, no network, no credentials: nothing leaves the machine. A one-line summary goes to stderr. If the
repository is a brok workspace with an index (`brok index`, or `brok run` kept going), the report also lists
definitions, tests and likely callers of the changed symbols.

To also run your checks, name a profile of `validation.profiles` ([configuration](../configuration.md)):
`brok review --report --verify default`. The commands need approval, as with `brok verify`; `--yes` approves
them for one run (CI).

## Add a model (optional)

```sh
brok review --report --with-model                     # provider: llm.roles.reviewer, else llm.default
brok review --report --with-model --provider ollama   # a named provider of llm.providers
```

The model's findings are added as **hypotheses**: checked against the diff (a finding about a file or line
that was not sent, or whose evidence is not in the diff, is rejected), never `high` confidence, and they never
fail the run unless you pass `--fail-on-hypotheses`. brok does not call the model itself: it sends one request
to brok-agent, which it starts if needed. Set up a local model with [Local LLM setup](../local-llm.md). Wait
time: `review.model.timeout_secs` (default 600 s, [configuration](../configuration.md#review)).

### A supported local setup

| Part | Supported |
|---|---|
| Server | [Ollama](https://ollama.com) (`http://localhost:11434/v1`) or [LM Studio](https://lmstudio.ai) (`http://localhost:1234/v1`), or another OpenAI-compatible server on `localhost`, `127.0.0.1` or `[::1]` |
| Model | `qwen2.5-coder:7b` is the default; [what your machine can run](../local-llm.md#what-your-machine-can-run) |
| Agent | The `brok-agent` installed with brok, in a brok workspace (`brok init`); `brok doctor` checks both |
| Credentials | None |

```sh
brok init                          # once, in the repository: workspace and brok-agent
ollama pull qwen2.5-coder:7b
brok setup llm                     # writes llm.default
brok review --report review.md --format markdown --with-model
```

Without a GPU a 7B model takes minutes per review. Raise `review.model.timeout_secs` if the `model` analyzer
times out. "Supported" means the request, the checks on the answer and the failure handling are tested; it says
nothing about how good a model's findings are. No model's scores on the corpus are published yet
([evaluation](evaluation.md#model-findings-brokspacebrok172)).

## Privacy: what leaves your machine, per mode

| Mode | What is sent | Where |
|---|---|---|
| `brok review --report` | Nothing | Nowhere |
| `--report --with-model`, provider on `localhost`, `127.0.0.1` or `[::1]` | One prompt: the diff (masked) and some context | brok-agent, then the local server (Ollama, LM Studio). Nothing leaves the machine. |
| `--report --with-model`, hosted provider (bring your own key) | The same prompt | That provider, under its own terms. Only when named by `--provider` or `llm.roles.reviewer`: a hosted `llm.default` alone is never sent a diff. The key comes from the provider's `api_key_env`. |
| `brok review` without `--report` | The diff (up to 14,000 characters, files that hold credentials left out) and four index excerpts | The provider of `--provider` or `llm.default` |
| GitHub analysis workflow | Nothing outside GitHub | The report is an artifact of the run, and the job summary |

The model prompt is at most 14,000 characters. It never holds files that hold credentials (by name), binary,
generated or large files; values that look like secrets are replaced by `[secret]`, and private key blocks
are blanked. brok prints on stderr which provider it sends to, whether it is local, and what it masked and
left out. Masking is pattern based: a secret no pattern knows (see [limitations](#limitations-and-known-false-positives))
would be sent. Use a local provider for code you cannot share. Details: [Model review](report.md#model-review).

## Review in CI

Any CI can run the deterministic review. A minimal step:

```sh
brok review --base "origin/main" --report report.json            # JSON for scripts
brok review --base "origin/main" --report report.md --format markdown
brok review --base "origin/main" --report report.sarif --format sarif   # for SARIF viewers
```

Checkout with full history (or enough to find the merge base). Gate on the exit code, or ignore it to stay
advisory. Do not give `--verify --yes` a job that holds secrets: it runs the change's own code.

## Review every pull request on GitHub

brok's repository ships two workflows. Together they post one comment and one Check Run named `brok review`
on each pull request, from forks too, without running the pull request's code and without secrets.

| Workflow | Trigger | Permissions | Does |
|---|---|---|---|
| [`pr-review.yml`](../../.github/workflows/pr-review.yml) (analysis) | `pull_request` | `contents: read` | Checks out the base, fetches the head as git objects, downloads a pinned brok release checked against a SHA-256 in the file, runs `brok review --head <sha> --report`, uploads the artifact `brok-review` (JSON, SARIF, Markdown, `metadata.json`) and writes the job summary. |
| [`pr-review-publish.yml`](../../.github/workflows/pr-review-publish.yml) (publishing) | `workflow_run` of "PR review" | job only: `checks: write`, `pull-requests: write`, `actions: read`, `contents: read` | Runs the default branch's copy, downloads the artifact, validates it and binds it to the repository, run and current head SHA, then creates or updates the Check Run and the comment. Stale heads are skipped. |

### Adopt it in another repository

1. Copy both workflow files to `.github/workflows/`, and `.github/scripts/pr_review_publish.py` to the same
   path. Keep the workflow name `PR review` and the file name `pr-review.yml`: the publisher listens for both.
2. Merge them into the **default branch**. GitHub runs a `workflow_run` workflow only from there, so the
   publisher does nothing on the pull request that adds it; the next pull request shows it working.
3. Optional: a `brok.yml` with `review` settings on the default branch (the base's copy is used, never the
   pull request's).
4. Optional: the repository variable `BROK_REVIEW_GATE=true` (Settings, Secrets and variables, Actions,
   Variables) fails the analysis job and the Check Run when a finding reaches `--fail-on` (`error`).

No secrets, app or model are needed. Every action is pinned to a full commit SHA and brok to a release and
its hash (`BROK_VERSION`, `BROK_SHA256`). To upgrade, change both together; take the hash from the release's
`brok-linux-x86_64.sha256` and confirm it with a second download or `gh attestation verify --repo
brokspace/brok`. The analysis job runs on Linux x86_64.

### Try it on one repository first

1. Adopt both workflows with the gate off (no `BROK_REVIEW_GATE`).
2. Open one pull request from a branch and one from a fork. Each should get one `brok review` Check Run and one
   comment; push again and check that both are updated, not duplicated.
3. For a few weeks, note each finding that was wrong, and open an issue with a minimal diff: it becomes a case
   of the [corpus](evaluation.md).
4. Turn the gate on only when the `error` findings of real pull requests were right.

### Roll back or turn it off

| To | Do |
|---|---|
| Stop failing pull requests | Delete the `BROK_REVIEW_GATE` variable (or set it to anything but `true`). Applies to the next run. |
| Pause the review | Actions tab, "PR review", "Disable workflow" (or `gh workflow disable "PR review"`). The publisher then has nothing to publish. If `brok review` is a required check, remove that rule too, or merges wait for it. |
| Remove it | Revert the commit that added the two workflow files and the script, and delete the variable. Comments and Check Runs already posted stay; nothing else is stored, and artifacts expire after 14 days. |
| Go back to an older reviewer | Set `BROK_VERSION` and `BROK_SHA256` in `pr-review.yml` to the previous release (0.21.0 is the oldest that works), together. |
| Go back on your machine | `brok upgrade --to <version>` for the standalone binary; with Homebrew, APT or Cargo, install the older version with that tool. A review changes no file but the report, so nothing has to be migrated back. |

### Fork pull requests and secrets

- The analysis runs on `pull_request`, so a fork gets GitHub's read-only token and no secrets. It never uses
  `pull_request_target`, never checks out or builds the head, and reads `brok.yml` from the base.
- The publisher holds write permissions but never checks out the pull request: it parses the artifact as JSON
  and escapes every string before posting. Never add a step that checks out, builds or runs the head in it.
- Do not add secrets or a hosted model to either workflow. No model runs in them.
- A pull request controls its own analysis run (it can edit `pr-review.yml`), so it can hide its own findings
  in its own comment. Treat the review as advice. A gate that matters must be a required check in trusted CI.
- The SARIF is not uploaded to code scanning (it would need `security-events: write` and trust the artifact).

Full threat models: [analysis](github-workflow.md#threat-model), [publishing](github-workflow.md#threat-model-of-the-publisher).

## Read a report

- `status`: `complete`; `partial` (an optional analyzer did not run, or some files were skipped: still a full
  answer for what it covers); `incomplete` (a required analyzer failed: no finding does **not** mean nothing
  is wrong).
- `severity` is how much it matters if true (`error`, `warning`, `note`). `confidence` is how likely it is
  true (`high`, `medium`, `low`). They are independent: a pattern that looks like a key is `error`, `low`.
- `kind`: `observed` (a deterministic rule matched; anyone can check the evidence) or `hypothesis` (a model
  proposed it; not verified).
- `files` lists every file of the diff, with the reason any was not analyzed (binary, generated, over 1 MiB or
  10,000 changed lines, holds credentials).
- `context` items found by name are leads, not a call graph.

Rules today: `secrets/credential-file`, `secrets/secret-value`, `secrets/private-key` (errors) and
`tests/source-without-test` (note), plus `model/<rule>` hypotheses with `--with-model`. See
[Analyzers](report.md#analyzers).

## Exit codes and gating

| Code | Meaning |
|---|---|
| `0` | Nothing reaches `--fail-on` (default `error`). |
| `1` | An observed finding reaches `--fail-on`, a required `--verify` step failed, or an error stopped the review (no report written). |
| `2` | Usage error: a flag, a revision that is not a commit, an unknown profile, `--provider` without `--with-model`. |
| `3` | A required analyzer could not run (`incomplete`) and nothing reached `--fail-on`. |

`--fail-on note|warning|error` sets the threshold. Hypotheses count only with `--fail-on-hypotheses`.

## What stays compatible

- **Report** (JSON): within `schema_version` 1 brok only adds optional fields and values of open enums
  ([rules](report.md#versions)). Anything else raises the version, and readers, the publisher included, refuse
  a newer one. SARIF and Markdown are views of it: parse the JSON.
- **CLI**: the flags of `brok review --report` and the [exit codes](#exit-codes-and-gating) keep their meaning.
  A change that breaks them is listed in the [changelog](../../CHANGELOG.md) as breaking. Rule ids keep their
  meaning; new rules may appear in any release, so a gate can start failing after an upgrade.
- **GitHub workflows**: there is no packaged Action. You copy the files, so nothing changes until you copy them
  again. What you set is `BROK_VERSION`, `BROK_SHA256` and `BROK_REVIEW_GATE`. The workflow name `PR review`,
  the file path `.github/workflows/pr-review.yml`, the artifact `brok-review` and `metadata_version` 1 tie the
  two workflows together: when you update, copy both and the script from the same commit. The Check Run is
  named `brok review`, which is what a branch rule refers to.

## Supported languages

- Secrets and credential files: any text file, any language.
- Changed symbols (`files[].symbols`): line patterns for common definition keywords (`fn`, `def`, `func`,
  `class` and the like), not a parser.
- Context from the index: syntax-aware for Rust, Python, JavaScript, TypeScript, Go, Java and C#; other
  files are indexed as plain text.
- The [evaluation corpus](evaluation.md) covers Rust, Python, Go, TypeScript, JavaScript, Java, Kotlin, Ruby,
  C# and PHP, and non-source files.

## Limitations and known false positives

From [evaluation.md](evaluation.md#what-the-misses-are), each kept as a case in the corpus:

- A token type such as `Bearer` assigned to a name with `token` in it is flagged: any value of 6 or more characters assigned to a secret-like name is.
- Code can still be flagged when a name with `token` or `secret` in it is followed by a type the review does
  not know, or by a path or type on a line that also has a string. Made-up values in tests are flagged like real
  ones.
- Short names (`pwd = "..."`) and encoded credentials (`Basic ...`) are not detected.
- A public key in a `.pem` file is reported: credential files are known by name and never read.
- `tests/source-without-test` fires on comment-only changes, and at a repository's top level any test change
  counts as nearby.
- Changed symbols: Java methods and arrow functions assigned to a name are missed; a definition in the context
  lines before a change can be named instead of the one around it.
- Context is found by name: another module's function with the same name can be listed as a definition.
- No call graph, no language server, no data-flow analysis. A clean report is not a proof of safety.
- With `--head`, the context comes from the index of the working tree (the base in CI), not the head.
- Model findings vary by model and run; measure one on the corpus before gating on it.
- No model has been measured on the corpus, local or hosted: `--with-model` ships without quality numbers.
- A finding cannot be accepted: there is no allow list and no inline comment that suppresses one. A gate
  therefore fails on made-up values in tests, and brok's own repository leaves `BROK_REVIEW_GATE` off
  ([#497](https://github.com/brokspace/brok/issues/497)).

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| `context` is `unavailable` | No brok workspace or no index. Run `brok init` and `brok index`. |
| `context` is `partial` with `stale_files` | The index is older than the files. Run `brok index` or keep `brok run` going. |
| `verify` analyzer `unavailable` | The commands were not approved (pass `--yes` in CI), a step could not start, or with `--head` the head is not on disk. |
| `model` analyzer `unavailable` | No workspace, no provider, a hosted `llm.default` not named with `--provider` or `llm.roles.reviewer`, or brok-agent missing. |
| `model` analyzer `failed` | Agent error, an answer that is not the JSON asked for, or the timeout. Raise `review.model.timeout_secs` for slow local models. The rest of the report is kept. |
| Exit code 2 on `--head` | The revision is not a commit here: fetch it first (`git fetch origin <ref>`). |
| No comment or Check Run on a pull request | The publisher runs only from the default branch, only for `pull_request` runs of "PR review" that succeeded or failed. A head pushed since is skipped as stale (a notice in the log). A run cancelled by a newer push publishes nothing. |
| Publishing job fails with a rule name | The artifact broke a report rule and nothing was published. Check the analysis run and its brok version. |
| A false positive | Check [the known list](#limitations-and-known-false-positives). Otherwise open an issue with a minimal diff; it becomes a corpus case. |

More: the general [troubleshooting](../troubleshooting.md) page.

## Develop and contribute

- Code: `crates/brok-core/src/review/` (report, analyzers), `crates/brok-cli/src/cmd/review_report.rs`.
- Evaluate a change to a rule: `cargo test -p brok-cli --test review_eval -- --nocapture`, and follow the
  [regression policy](evaluation.md#regression-policy). A new rule needs a case that expects it and a guard.
- Test the publisher: `python3 -I .github/scripts/test_pr_review_publish.py` (runs in CI). To see what it
  would post: `DRY_RUN=1 ARTIFACT_DIR=<dir> GITHUB_REPOSITORY=... RUN_ID=... RUN_HEAD_SHA=...
  python3 -I .github/scripts/pr_review_publish.py` prints the Check Run and the comment instead of posting them.
- Report format changes follow [Versions](report.md#versions): within `schema_version` 1 brok only adds.
