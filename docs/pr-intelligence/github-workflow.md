# The GitHub review workflow

[`.github/workflows/pr-review.yml`](../../.github/workflows/pr-review.yml) runs `brok review --report` on
every pull request and uploads the report as an artifact. It is the analysis job of
[ADR 0024](../adr/0024-pr-intelligence-boundaries.md) decision 7 (brokspace/brok#174). Publishing the
results as a comment and a Check Run is a separate workflow with its own permissions,
[`.github/workflows/pr-review-publish.yml`](../../.github/workflows/pr-review-publish.yml)
([below](#publishing-the-results), brokspace/brok#175).

## What it does

1. Checks out the **base** commit of the pull request (`pull_request.base.sha`), full history, without
   keeping the token in the git config.
2. Fetches `refs/pull/<n>/head` (it exists in the base repository for fork PRs too) and checks that the
   head commit is there. Nothing of the head is checked out.
3. Downloads a pinned brok release (`BROK_VERSION`) and checks it against the SHA-256 written in the
   workflow (`BROK_SHA256`), not against a file that comes with the download, then checks with
   `gh attestation verify` that brokspace/brok's Release workflow built it from that tag.
4. Runs `brok review --head <head sha> --report` (JSON, then SARIF and Markdown). The files of the head
   are read from git objects; `brok.yml` comes from the base.
5. Checks that the report's `target.head` is the head SHA of the event and writes `metadata.json`.
6. Writes the Markdown report to the job summary (brok escapes every string; it is cut at 900 KB).
7. Uploads the artifact `brok-review`, kept 14 days:

| File | Content |
|---|---|
| `report.json` | The [report](report.md), schema version 1. `target.base` is the merge base, `target.head` the head SHA. |
| `report.sarif` | The same report as SARIF 2.1.0. |
| `report.md` | The same report for people. |
| `metadata.json` | `metadata_version` (1), `repository`, `pr_number`, `base_sha` (the PR base), `head_sha`, `merge_base`, `brok_version`, `exit_code` of the review, `run_id`, `run_attempt`. |

A new push cancels the run for the older head (`concurrency` per PR number). The job has a 10 minute
timeout, the review step 5 minutes.

### Failing the job

The job is **advisory** by default: findings never fail it, a broken run does (no report written, a report
about another head). Set the repository variable `BROK_REVIEW_GATE` to `true` to fail the job when a
finding reaches `--fail-on` (default `error`, exit code 1). brok's own repository leaves it off: its tests
hold fake secrets on purpose, and the `secrets` patterns flag them.

### Turning the gate on with a baseline

A repository with made-up credentials in tests can gate once those findings are accepted in a
[baseline](README.md#accept-known-findings-the-baseline). In order:

1. Make sure the workflow's `BROK_VERSION` is a release that has `brok review baseline` (the release workflow's
   pin bump pull request moves it; `brok review baseline --help` on that binary tells).
2. On a clean checkout of the base branch, `brok review baseline init` shows the findings, and `--accept <id>
   --reason ... --yes` accepts the ones you checked. Merge `.brokspace/review-baseline.json` through a pull
   request, with `CODEOWNERS` on it.
3. Open a throwaway pull request that adds a new made-up value and read the `brok review` comment: it must be
   active, and the accepted ones must be listed as accepted in the report and not counted.
4. Set the repository variable `BROK_REVIEW_GATE` to `true`.

The analysis job reads the baseline from the base commit it already checks out (`git ls-tree` and `git cat-file` on
the base SHA), so nothing in the workflow changes: no new permission, no secret, no `pull_request_target`, no
artifact read back. The publisher still sees only the validated report, leaves suppressed findings out of the
table, the annotations and the counts, and says how many there are. Only active findings can fail the Check Run.
A baseline that cannot be read accepts nothing and makes the run `incomplete`; the gate then fails only for the
findings it does not hide.

### No `--verify`

`--verify` runs the commands of a validation profile on the files on disk. Here the head is not on disk, so
`verify` would only be reported as `unavailable` (see [report.md](report.md)); the workflow does not pass it.
Running the checks of a pull request means building and running its code, which the analysis job never does.
That belongs in your normal CI. A maintainer who wants it must add a separate job that checks out the head,
with no secrets and a read-only token, and accept that the PR's code runs there.

## Adopting it in another repository

Copy the file to `.github/workflows/` of your repository. Nothing else is needed: no secrets, no app, no
model. Optional:

- Add a `brok.yml` with `review` settings to the default branch; the base's copy is used.
- Set `BROK_REVIEW_GATE=true` (Settings, Secrets and variables, Actions, Variables) to gate merges on it.
- Bump `BROK_VERSION` and `BROK_SHA256` together. Take the hash from the release's `brok-linux-x86_64.sha256`
  and check it against a second download (or `gh attestation verify --repo brokspace/brok`) before you commit.
  `scripts/bump-review-pin.sh vX.Y.Z <sha256>` updates every workflow that pins them.

In brokspace/brok itself the pin follows the releases: after every stable release, the `bump-review-pin` job
of the Release workflow downloads the published `brok-linux-x86_64`, verifies its provenance, hashes it and
opens a PR into `staging` that updates every workflow pinning `BROK_VERSION` and `BROK_SHA256`. Review it like
any other change. It is opened with the brokspace-bot app token (`BROKSPACE_BOT_ID`, `BROKSPACE_BOT_KEY`),
so CI runs on it; without those secrets it falls back to `GITHUB_TOKEN`, whose PRs start no CI: close and
reopen the PR, or push a commit to it, to run the checks.

Permissions: `contents: read` only, for the whole workflow. The token is used once, to fetch the head ref (so
private repositories work) and is never stored. Fork PRs get the same read-only token GitHub gives every
`pull_request` run from a fork, and no secrets.

## Threat model

Everything that comes from the pull request is untrusted: file contents, file names, the diff, commit
messages, and any `brok.yml`, build script, git attribute or hook it adds.

| Threat | Mitigation |
|---|---|
| PR code runs in the job (build scripts, tests, hooks, a changed workflow step) | The head is never checked out or built; brok reads it with `git show`. The workflow runs on `pull_request`, so a PR that edits this file runs its own copy, but with the same read-only token and no secrets: it can only hurt its own run. |
| A PR adds a finding and a baseline entry for it, or edits the baseline, to hide it | The baseline is read from the base commit's git objects, never from the head or the artifact, so the pull request's own `review-baseline.json` is only a changed file in its diff. It takes effect once merged into the base branch. |
| A PR changes the reviewer (brok itself, or its config) to hide findings | brok is a release binary checked against a hash in the workflow, never built from the checkout. `brok.yml` is read from the base. A PR that edits the workflow can change what its own run does; that is why the job is advisory and why #175 checks the report against the API rather than trusting the run. |
| Secret theft from fork PRs | No secrets are referenced. `pull_request` from a fork gets a read-only token. No `pull_request_target`. |
| Write access abused | `contents: read` only. The job never comments, approves, merges, pushes or changes the source. |
| Malicious file names or contents in the summary or report (Markdown injection, a fake "approved") | brok escapes every string in the Markdown report; the summary is cut at 900 KB. Readers of the JSON must still escape it (#175 does). |
| git tricks: external diff or textconv drivers, colored output | brok runs git with `--no-ext-diff --no-textconv --no-color`; drivers come from the base's config anyway. |
| Prompt injection | No model runs in this workflow (deterministic mode, no hosted model in brokspace CI). `--with-model` exists in the CLI but is not used here; if a model is added to this workflow, its findings are hypotheses checked against the diff, never actions. |
| Tampered download or compromised action | The binary is checked against a pinned SHA-256 and its build provenance attestation; `actions/checkout` and `actions/upload-artifact` are pinned to full commit SHAs. |
| A stale report published for a newer head | The job checks `target.head` against the event; `metadata.json` carries repository, PR number and SHAs for #175 to compare with the API. A new push cancels the old run. |
| Huge PRs exhausting the runner | Timeouts; brok skips files over 1 MiB or 10,000 changed lines. |

## Publishing the results

[`.github/workflows/pr-review-publish.yml`](../../.github/workflows/pr-review-publish.yml) runs on
`workflow_run` when a "PR review" run for a pull request completes (success, or failure from the gate). It
runs the default branch's copy of itself and of
[`.github/scripts/pr_review_publish.py`](../../.github/scripts/pr_review_publish.py) (Python standard
library, run with `python3 -I`), and never checks out or fetches the pull request.

1. Lists the artifacts of exactly that run id through the API and downloads `brok-review` (refused over 5 MB).
   A read that answers 500, 502, 503 or 504 is tried up to three times; writes are not repeated.
   The zip is read in memory: only `report.json` and `metadata.json` are read, each at most 4 MB. The token is
   not forwarded on the redirect to the blob storage.
2. Validates both. The report gets the rules of `Report::from_json` ([report.md](report.md#reading-a-report)):
   no newer `schema_version`, required fields and types, full commit ids, relative paths, lines from 1, rule ids,
   evidence, model findings as hypotheses, a summary that matches the findings. Strict JSON: no `NaN`, no
   duplicate keys. The 13 invalid fixtures of `crates/brok-core/tests/fixtures/review/invalid/` are all refused.
3. Binds it: `metadata.json` must name this repository and this run id; its `head_sha` and the report's
   `target.head` must be the run's head SHA; `target.base` must be the merge base.
4. Asks the API now for the pull request of `pr_number`: it must be open, in this repository, with the same head
   SHA, from the run's head repository. A head that moved since is **stale**: nothing is published (a notice in
   the log), the newer push has its own run.
5. Creates or updates one Check Run named `brok review` on the head SHA, marked with the pull request number
   (`external_id`) so another pull request with the same head gets its own: a summary (escaped, cut under 60,000
   characters), up to 50 annotations (GitHub's limit per request; findings about a whole file go on line 1),
   and a conclusion: `success` with no findings, `neutral` with findings or an `incomplete` run, `failure`
   only when `BROK_REVIEW_GATE` is `true` and a finding reaches `--fail-on` (exit code 1 or an error counted).
6. Creates or updates one comment, found by the hidden marker `<!-- brok-review-publish:v1 -->` among comments
   written by `github-actions[bot]`: the counts and the first 20 findings, at most 20,000 characters.

A report that breaks a rule is refused whole: nothing from it is published and the job fails with the rule
broken, never the artifact's text. No artifact (the analysis run broke before uploading) is a notice.

Permissions, for the job only (the workflow has none): `checks: write` and `pull-requests: write`, the two of
ADR 0024, plus `actions: read` to download the artifact and `contents: read` to check out the publisher from the
default branch. No secrets.

### No SARIF upload

The publisher does not upload `report.sarif` to code scanning. It would need `security-events: write`, outside
the two write permissions of ADR 0024, and the SARIF would come straight from the untrusted artifact: a PR that
edits the analysis workflow could fill the repository's security alerts. The Check Run annotations show the same
findings on the diff. A repository that wants code scanning can add a job to its own CI that runs brok on trusted
code.

### Testing a change to the publisher

`python3 -I .github/scripts/test_pr_review_publish.py` runs in CI: reruns, a force push, stale and mismatched
reports, the gate, and every valid and invalid report fixture. GitHub runs a `workflow_run` workflow only from
the default branch, so a pull request that changes the publisher cannot run its own copy. To see its output,
run the script locally with `DRY_RUN=1 ARTIFACT_DIR=<dir with report.json and metadata.json>` (and
`GITHUB_REPOSITORY`, `RUN_ID`, `RUN_HEAD_SHA`): it prints the Check Run and the comment instead of calling the
API. After it merges, the next pull request shows whether it works.

### Threat model of the publisher

The publisher holds write permissions, so it trusts nothing the analysis run produced. A pull request controls
its own analysis run completely (it can edit `pr-review.yml` in the PR), so it controls the artifact.

| Threat | Mitigation |
|---|---|
| PR code runs with write permissions (the classic `workflow_run` / `pull_request_target` mistake) | The PR is never checked out; the publisher is the default branch's script; the artifact is parsed as JSON and never executed, unpacked to disk or used as a path or URL. |
| Markdown or HTML injection: links, images, fake "approved" text, closing the comment marker | Every report string, file names and rule ids included, is cut to one line, HTML-escaped and every Markdown special character backslash-escaped. Annotations are plain text, which GitHub does not render. |
| Notifications and cross-references sent in the bot's name: `@` mentions, `#1`, `GH-1`, issue, pull request and discussion URLs; math drawn from `$` | Escaping does not stop these, because GitHub links what it has decoded. A word joiner (U+2060) is put after `@`, `#` and `GH-`, before the number in such a URL and around `$`. A commit id on its own still links to the commit, which notifies nobody. GitHub's linking rules are not a stable contract: check a new form with its Markdown API. |
| A report for another PR or repository (a forged `pr_number`) | The report is published only on the PR whose head is, according to the API now, the head SHA of the run that uploaded it, in this repository, from the run's head repository. |
| A stale report overwriting a newer one | The head is checked against the API right before publishing; older heads are skipped. |
| Another pull request with the same head commit (a fork can reuse one) overwrites the check | The publisher updates only the Check Run marked with its own pull request number. Check Runs still belong to commits, so GitHub shows both runs on both pull requests, and a rule that requires `brok review` cannot tell them apart. |
| A PR hides its own findings (edits the analysis workflow, forges an empty report) | Possible, and limited to what it publishes: the comment is on its own PR, and the check on its head commit. This is why the review is advisory; a gate that matters must be a required check in trusted CI, not this one. |
| Oversized or malformed artifacts (zip bombs, deep JSON, huge fields) | 5 MB archive, 4 MB per file read with a hard limit, 5,000 findings, strings cut, summary and comment capped. |
| Comment or check spam | One Check Run and one comment, updated in place; only comments by `github-actions[bot]` with the marker are edited. |
| Token leakage | Only the job's `GITHUB_TOKEN`, sent as an unredirected header, `persist-credentials: false`, no secrets. |
| Approvals or merges | The job cannot approve, request changes or merge: it has no `contents: write` and uses only the check-runs and issue-comments APIs. |
| Compromised action | `actions/checkout` is pinned to a full commit SHA; the rest is the Python standard library on the runner. |
