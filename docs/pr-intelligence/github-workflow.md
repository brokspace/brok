# The GitHub review workflow

[`.github/workflows/pr-review.yml`](../../.github/workflows/pr-review.yml) runs `brok review --report` on
every pull request and uploads the report as an artifact. It is the analysis job of
[ADR 0024](../adr/0024-pr-intelligence-boundaries.md) decision 7 (brokspace/brok#174). Publishing the
results as a comment and a Check Run is a separate job with its own permissions (brokspace/brok#175).

## What it does

1. Checks out the **base** commit of the pull request (`pull_request.base.sha`), full history, without
   keeping the token in the git config.
2. Fetches `refs/pull/<n>/head` (it exists in the base repository for fork PRs too) and checks that the
   head commit is there. Nothing of the head is checked out.
3. Downloads a pinned brok release (`BROK_VERSION`) and checks it against the SHA-256 written in the
   workflow (`BROK_SHA256`), not against a file that comes with the download.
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

Permissions: `contents: read` only, for the whole workflow. The token is used once, to fetch the head ref (so
private repositories work) and is never stored. Fork PRs get the same read-only token GitHub gives every
`pull_request` run from a fork, and no secrets.

## Threat model

Everything that comes from the pull request is untrusted: file contents, file names, the diff, commit
messages, and any `brok.yml`, build script, git attribute or hook it adds.

| Threat | Mitigation |
|---|---|
| PR code runs in the job (build scripts, tests, hooks, a changed workflow step) | The head is never checked out or built; brok reads it with `git show`. The workflow runs on `pull_request`, so a PR that edits this file runs its own copy, but with the same read-only token and no secrets: it can only hurt its own run. |
| A PR changes the reviewer (brok itself, or its config) to hide findings | brok is a release binary checked against a hash in the workflow, never built from the checkout. `brok.yml` is read from the base. A PR that edits the workflow can change what its own run does; that is why the job is advisory and why #175 checks the report against the API rather than trusting the run. |
| Secret theft from fork PRs | No secrets are referenced. `pull_request` from a fork gets a read-only token. No `pull_request_target`. |
| Write access abused | `contents: read` only. The job never comments, approves, merges, pushes or changes the source. |
| Malicious file names or contents in the summary or report (Markdown injection, a fake "approved") | brok escapes every string in the Markdown report; the summary is cut at 900 KB. Readers of the JSON must still escape it (#175 does). |
| git tricks: external diff or textconv drivers, colored output | brok runs git with `--no-ext-diff --no-textconv --no-color`; drivers come from the base's config anyway. |
| Prompt injection | No model runs in this workflow (deterministic mode, no hosted model in brokspace CI). If a model is added later, its findings are hypotheses checked against the diff, never actions. |
| Tampered download or compromised action | The binary is checked against a pinned SHA-256; `actions/checkout` and `actions/upload-artifact` are pinned to full commit SHAs. |
| A stale report published for a newer head | The job checks `target.head` against the event; `metadata.json` carries repository, PR number and SHAs for #175 to compare with the API. A new push cancels the old run. |
| Huge PRs exhausting the runner | Timeouts; brok skips files over 1 MiB or 10,000 changed lines. |
