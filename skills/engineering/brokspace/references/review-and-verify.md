# Review, verify and commit

## Review

- `brok review --report --format markdown`: deterministic report of the local
  changes. No model, no network, nothing leaves the machine. Start here.
- `--staged`, `--base <ref>`, `--head <rev>`: what to review.
- `--format json|markdown|sarif`, `--report <FILE>` to write a file.
- `--fail-on note|warning|error` (default error): exit 1 at that severity.
- `--with-model` (with `--report`): also ask a model through brok-agent; sends
  the masked diff to the provider. Model findings are hypotheses.
- `brok review` alone: a review by the configured LLM (sends the diff). Tell the
  user what is sent before running it with a remote provider.
- `--verify <profile>`: also run a `brok verify` profile.
- `brok review baseline`: findings accepted as known.

## Verify

`brok verify --list` shows the commands of `validation.profiles` in `brok.yml`
and runs nothing. `brok verify` runs them after the user approves
(`--profile <name>`, `--changed`, `--staged`, `--json`, `--confine`).
Do not pass `--yes` for the user.

## Commit

`brok commit --print` only prints a Conventional Commits message for the staged
changes. `brok commit` commits after asking; `brok commit --yes` commits without asking.
