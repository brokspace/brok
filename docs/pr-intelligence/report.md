# The review report

The document a review produces, for people, scripts, CI and the step that publishes results on a pull
request ([ADR 0024](../adr/0024-pr-intelligence-boundaries.md)). One format for every analyzer, with or
without a model. JSON Schema: [report.schema.json](report.schema.json), generated from the Rust types in
`crates/brok-core/src/review/`. Examples: `crates/brok-core/tests/fixtures/review/valid/`.

`brok review --report` writes it (below), and `--with-model` adds a model's findings
([Model review](#model-review)). The GitHub workflows (analysis and publishing) are in [github-workflow.md](github-workflow.md). Start with the [guide](README.md). How well the review does is measured on a corpus of small
changes in CI: [evaluation.md](evaluation.md).

## Running a review

```sh
brok review --report                              # the uncommitted changes, JSON on stdout
brok review --report review.md --format markdown  # to a file, for people
brok review --staged --report --format sarif      # the staged changes, SARIF 2.1.0
brok review --base main --head feature --report   # main...feature, read from git objects
brok review --report --verify default --yes       # also run a validation profile (CI)
brok review --report --with-model                 # also ask your model, through brok-agent
```

`--report` turns on the deterministic review: no model, no network, no credentials, and nothing leaves the
machine. Without it, `brok review` works as before: it sends the diff to your LLM with the `code-review`
skill.

If the base revision of the review (`--base`, else `HEAD`) has `.brokspace/review-baseline.json`, the findings it
accepts are marked as suppressed and counted nowhere ([the baseline](README.md#accept-known-findings-the-baseline),
kept with `brok review baseline`). The file is read from git objects of the base, never from the head or the
working tree.

| Flag | Meaning |
|---|---|
| `--report [FILE]` | Write the report to `FILE`, or to stdout without one. A one-line summary goes to stderr. |
| `--format json\|markdown\|sarif` | `json` (default) is this contract. `markdown` and `sarif` are mappings of it. |
| `--staged` | Review what is staged instead of all uncommitted changes. |
| `--base <rev>` | Review `<rev>...HEAD`, the commits of this branch. |
| `--head <rev>` | Review `<base>...<rev>` (the base defaults to `HEAD`). The files are read from git objects (`git show <rev>:<path>`): nothing is checked out. |
| `--fail-on note\|warning\|error` | The lowest severity that fails the run. Default `error`. |
| `--verify <profile>` | Also run a profile of `validation.profiles`, with the approval rules of `brok verify`. |
| `--yes` | Approve the `--verify` commands for this run only (for CI). |
| `--with-model` | Also ask a model for findings, through brok-agent ([Model review](#model-review)). |
| `--provider <name>` | With `--with-model`: the provider of `llm.providers` to ask. Without `--with-model` it is a usage error. |
| `--fail-on-hypotheses` | With `--with-model`: model findings that reach `--fail-on` fail the run too. |

When the repository is in a brok workspace with an index, the report also carries the code around the
change: definitions of the changed symbols, places that mention them and tests, read from that index
([Context](#context) below). Run `brok index` first (or keep `brok run` going) so the index is current.

What comes from where: the diff and, with `--head`, the files come from the repository's objects. `brok.yml`
and its validation profiles come from the working tree, which in CI is the base: files of the reviewed head
are data, never configuration. `--verify` runs the checks on the files on disk, so with `--head` the head
must be checked out; otherwise the `verify` analyzer is `unavailable`. `brok review --report` never writes a
file other than the report, never commits, pushes, approves or merges, and runs git with `--no-color
--no-ext-diff --no-textconv --src-prefix=a/ --dst-prefix=b/`.

Exit codes, as `brok verify`:

| Code | Meaning |
|---|---|
| `0` | Nothing reaches `--fail-on`. |
| `1` | An observed finding reaches `--fail-on`, a required `--verify` step failed, or an error stopped the review (the report is then not written). |
| `2` | Usage error: a flag, a revision that is not a commit, an unknown profile. |
| `3` | A required analyzer could not run (`status` is `incomplete`), and nothing reached `--fail-on`. |

### Analyzers

| Analyzer | Required | What it does | Rules |
|---|---|---|---|
| `files` | yes | Marks files no analyzer reads, with the reason: binary, generated (lock files, `*.min.js` and the like, or a first line saying `@generated` or `DO NOT EDIT`), larger than 1 MiB or with more than 10,000 changed lines, and files that hold credentials. | none |
| `changes` | yes | Lines added and removed per file, and the names of the definitions the change touches (`files[].symbols`). Patterns over the diff, not a parser. | none |
| `secrets` | yes | Files that hold credentials, by name (`.env`, private keys, key stores; never read), and added lines that look like secrets (provider tokens, private keys, values assigned to names such as `password`). Values that point elsewhere (`${VAR}`, `process.env.X`, `changeme`) are left out, and so is syntax that holds no value: paths (`a::b`) and type annotations in source files, unless the line is a comment, has a string or ends with `=`; the name of an environment variable under a key ending in `_env`; `inherit` for the secrets of a called workflow; and `${NAME:?message}`. Evidence is masked. | `secrets/credential-file` (error, high), `secrets/secret-value` (error, low), `secrets/private-key` (error, low) |
| `tests` | no | Source changed without a test change nearby: in the same package (the part of the path before `src/`, `lib/` and the like) or named after the file, and no tests added in the file itself. A hint. | `tests/source-without-test` (note, low) |
| `baseline` | yes, when the file exists | Only when `.brokspace/review-baseline.json` exists in the **base** revision (read from git objects, never from the head or the working tree): marks the findings it accepts as suppressed (`secrets/secret-value` and `secrets/private-key` only). `failed`, with a message, when the file cannot be used (invalid, unsupported version, too large, not a regular file): then nothing is accepted and the run is `incomplete`. Absent when there is no file. | none |
| `verify` | yes, when asked | The result of `--verify <profile>`, in `verification`. Unavailable when not approved, when a step cannot start, or when the reviewed head is not on disk. | none: a failed required step fails the run |
| `model` | no, when asked | `--with-model`: a model's findings, checked against the diff ([Model review](#model-review)). Unavailable without a workspace, provider or agent; failed on an agent error, a timeout or an answer that is not the JSON asked for. | `model/<rule>`, any severity, `low` or `medium` confidence, always `hypothesis` |

A pattern is not proof: `secrets/secret-value` and `secrets/private-key` say a value looks like a secret,
never that the change leaks one or is vulnerable.

### Model review

`--with-model` adds the optional `model` analyzer (brokspace/brok#172, ADR 0024 decisions 4 and 8). brok
never calls a model or a vendor SDK itself: it sends one `agent:ask` request to brok-agent, which calls the
provider, as `brok ask` does. brok starts `brok run` in the background first if it is not running.

**What is sent, and where.** Exactly one prompt, to one provider:

| Mode | What leaves the process | Where it goes |
|---|---|---|
| `brok review --report` | Nothing. | Nowhere: no model, no network. |
| `brok review --report --with-model`, provider on this machine (`localhost`, `127.0.0.1`, `[::1]`) | The prompt below. | brok-agent, then the local server (Ollama, LM Studio). Nothing leaves the machine. |
| `brok review --report --with-model`, any other provider | The prompt below. | brok-agent, then that provider. Only when it is named with `--provider` or `llm.roles.reviewer`: `llm.default` alone never sends a diff off the machine, and its key comes from `api_key_env` as for every brok-agent request ([configuration](../configuration.md#where-your-keys-questions-and-files-may-go)). |
| `brok review` (no `--report`) | The diff, up to 14,000 characters, without files that hold credentials, and four matching excerpts of the index. | brok-agent, then the provider of `--provider` or `llm.default`, as before. |

The provider is `--provider`, else `llm.roles.reviewer`, else `llm.default`. With brok-agent's orchestration
on, brok asks for its `single` workflow, so no other role's provider gets the prompt. If that provider is out
of quota, brok-agent may answer with `llm.fallback`, which must run on this machine; the findings then name it.

The prompt holds, at most 14,000 characters in all (brok-agent refuses more than 16,000):

- the diff of the files the review read, each line numbered on the new side. Never: files that hold
  credentials (by name, also when renamed from or to one), binary, generated and large files, and files that
  do not fit the budget (the first file is cut at a line instead, and the prompt says so);
- values that look like secrets replaced by `[secret]`, with the patterns of the `secrets` analyzer, and every
  line of a private key block replaced too;
- up to 3,000 characters of the [context](#context) (definitions, tests and references outside the diff),
  masked again;
- the instructions and the JSON shape to answer with.

No skill, no history, and no search of brok-agent's own (`context_chunks: 0`). brok prints on stderr which
provider it sends to, whether it runs on this machine, how many files and context items, how many values were
masked and which files were left out and why.

**What is taken back.** The answer must be one JSON object, `{"findings": [...]}`, each with `rule`, `path`,
`start_line`, `end_line`, `category`, `severity`, `confidence`, `title`, `explanation` and `evidence`. A code
fence or a sentence around the object is tolerated; anything else (no object, not JSON, no `findings` list)
marks the analyzer `failed` with the reason, and is never a finding. Then each finding:

- is rejected when its `path` is not a file that was sent, when it has no `evidence`, or when no line of its
  evidence is text of a line sent for that file (fabricated), when its severity is unknown, or past 20 findings;
  the analyzer's `message` counts the rejected ones and says why;
- becomes a `hypothesis` with the rule id `model/<rule>` (`rule` made lowercase with `-`), its severity,
  at most `medium` confidence (`high` is for checks that are exact), `provenance.kind` `local_model` or
  `hosted_model` by where the provider that answered runs, and `provenance.provider` and `model` as names,
  never a URL or a key;
- is fitted to the diff like every finding ([Locations](#locations)): lines outside a hunk become a finding
  about the file.

Titles, explanations and evidence are put on one line, cut, and masked again.

**When it goes wrong.** No workspace, no provider, a hosted default that was not named, or no brok-agent:
`unavailable`. An agent error, an answer that is not the JSON asked for, or no whole answer within
`review.model.timeout_secs` (default 600 s, [configuration](../configuration.md#review)): `failed`. Either way
the deterministic findings, context and checks are in the report as they would be without `--with-model`, the
run is `partial` (the analyzer is optional), and the exit code does not change.

**Exit code.** Hypotheses never fail a run: `--fail-on` counts observed findings only. `--fail-on-hypotheses`
counts model findings too, for someone who decided to gate on them; [evaluation.md](evaluation.md) is how to
decide whether a model is worth that. No hosted model runs in brokspace's own CI (ADR 0024, maintainer
decision 3).

### Markdown and SARIF

Markdown lists the findings most severe first with their evidence, the checks, the analyzers and the files.
Every string of the report is escaped, since file names and evidence come from the change. When `brok review
--report` writes to a terminal, control, bidi and invisible characters in it are shown as `\u{..}`; a file or a
pipe gets the report as it is.

SARIF is one run: a rule per `rule_id`, a result per finding (`level` is the severity, the location with
`uriBaseId` `SRCROOT`, `partialFingerprints["brokFingerprint/v1"]` is the fingerprint, and confidence, kind
and evidence are in `properties`), suppressions, and the analyzers that did not run and failed checks as
`toolExecutionNotifications`. `executionSuccessful` is false when the report is `incomplete`.

## Versions

`schema_version` is `1`. Within a version, brok only **adds**: new optional fields and new values of the
enums marked *open* below. Readers must ignore fields they do not know and treat an unknown value of an
open enum as `other`. Anything else (a field removed, renamed, made required or given another meaning, a
new severity or confidence) raises `schema_version`, and a reader refuses a report newer than it knows.

## Top level

| Field | Required | Meaning |
|---|---|---|
| `schema_version` | yes | See above. |
| `tool` | yes | `{name, version}` of what wrote it. |
| `target` | yes | What was reviewed (below). |
| `status` | yes | `complete`, `partial` or `incomplete` (open). |
| `summary` | yes | `files`, counts of `findings` per severity, and `highest_severity`. Suppressed findings are not counted. |
| `findings` | no (empty) | Most severe first, suppressed ones included. |
| `analyzers` | no (empty) | Every analyzer asked for: `id`, `required`, `status`, `message`, `duration_ms`. |
| `files` | no (empty) | Every file of the diff: `path`, `old_path`, `change`, `binary`, `analyzed`, `reason`, `additions`, `deletions`, `symbols`. |
| `dropped_findings` | no (0) | Findings left out because their file is not in the diff. |
| `context` | no | The code around the change, from the index ([Context](#context)). `brok review --report` always writes it, `unavailable` when there is no index. It does not change `status`. |
| `verification` | no | The `--verify` profile: `profile`, `result` (`passed`, `partial`, `failed`, `incomplete`; open), `approved`, and `steps` with `name`, `required`, `status`, `exit_code`, `timed_out`, `duration_ms` and the end of `output` (secrets masked). |

`status`:

- `complete`: every analyzer ran on every file it applies to.
- `partial`: an optional analyzer did not run (no model configured, for example), or some files were not
  analyzed (binary, too large). The report is still a full answer for what it covers.
- `incomplete`: a required analyzer did not run or failed. No finding does **not** mean nothing is wrong.

`target`: `kind` is `working_tree`, `staged` or `range` (open). `base` and `head` are full commit ids
(40 or 64 lowercase hex characters); `head` is absent for changes not committed yet. `repository`
(`owner/name`) and `pull_request` are set in CI, and the publishing step checks them.

Analyzer `status` (open): `ran`, `skipped` (nothing in the diff is for it), `unavailable` (cannot run here:
no model, program missing, not approved) or `failed`. An analyzer that did not run is never reported as
passed.

## Context

The code a reviewer (or the model of `--with-model`) needs next to the diff, looked up in the existing index of the
working tree: no second index, no model, no network, and nothing outside the workspace (no linked
workspace, no memory). There is no call graph ([ADR 0024](../adr/0024-pr-intelligence-boundaries.md)):
for each symbol in `files[].symbols`, brok finds every indexed chunk whose text holds the name as a whole
identifier and sorts it:

| `kind` | `found_by` | `approximate` | What it is |
|---|---|---|---|
| `definition` | `index_symbol` (the syntax-aware chunker named it) or `definition_pattern` (a line that looks like `fn name`, `def name`, `class name`...) | `false` | Where a symbol with that name is defined. |
| `test` | `name_search` | `true` | A test file or test module that mentions the name. |
| `reference` | `name_search` | `true` | Other code that mentions it: a likely caller or user. |

Found by name, a reference may be about another symbol with the same name, and a call through another
name is missed. Read them as leads, not as a list of callers.

| Field | Meaning |
|---|---|
| `status` | `complete`: everything found is in, from an index that is current for every file used. `partial`: something was left out by the limits or the time, or the index is older than some files (`stale_files`). `unavailable`: no workspace or no index; no context says nothing about the code. Open enum. |
| `basis` | `working_tree`: a review of uncommitted changes, so the index holds the reviewed side. `base`: `--staged`, `--base` or `--head`; the index is of the working tree (in CI, the base), the changes are only in the diff, and lines in changed files are left out. Open enum. |
| `notes` | Why it is partial or unavailable, and, with `--head`, that the context comes from the base and not from the reviewed head. |
| `symbols` | The changed symbols looked up, in the order of the diff. Names shorter than 3 characters are not. |
| `items` | `kind`, `symbol`, `location` (`path` relative to the repository; lines only when reliable), `found_by`, `approximate`, `enclosing` (the function or class around it), `in_diff`, `stale`, and `excerpt`: the indexed text, cut to 2 KiB, secrets masked. One item of each symbol in turn, definitions first, then tests, then references outside the diff before those in it. |
| `omitted`, `stale_files`, `bytes`, `limits`, `duration_ms` | Items left out, files whose index entry is out of date, the size of the excerpts, the limits used, and the time taken. |

Lines are left out (and `stale` set) when the file changed on disk since it was indexed, and for files of
the diff when `basis` is `base`. The same index, change and limits give the same context; only a time limit
that runs out can change it, and the context then says so.

The limits are `review.context` in `brok.yml` ([configuration](../configuration.md#review)): symbols (20),
items in all (40) and per symbol (6), bytes of excerpts (32 KiB), time (3 s), and `exclude` globs on top of
`index.exclude`. Files that hold credentials are never indexed, so never in context.

## Findings

| Field | Required | Meaning |
|---|---|---|
| `fingerprint` | yes | Same finding, same value across runs and line moves, for deduplicating comments: the first 16 bytes, in hex, of SHA-256 over `rule_id`, `location.path` and each `evidence` item, each preceded by its length in bytes as a little-endian 64-bit integer. |
| `rule_id` | yes | `<analyzer>/<rule>`, lowercase letters, digits and `-`. Stable: the same check keeps its id. |
| `category` | yes | `correctness`, `security`, `testing`, `maintainability`, `performance`, `style`, `validation` (open). |
| `severity` | yes | Below. |
| `confidence` | yes | Below. |
| `kind` | yes | `observed` or `hypothesis`, below. |
| `title` | yes | One line. |
| `explanation` | yes | Why it matters. |
| `remediation` | no | What to do. |
| `location` | yes | `path`, and `start_line` / `end_line` on the new side, or no lines when it is about the file. |
| `location_adjusted` | no | The lines were outside the diff, so the finding was moved to the file. |
| `evidence` | yes, not empty | What it is based on: the matched text with secrets masked, a command's output, the model's quote. |
| `provenance` | yes | `analyzer`, `kind` (`rule`, `local_model`, `hosted_model`; open), and `model` and `provider` (the name in `llm.providers`, never a URL or key) for a model. |
| `suppression` | no | `{source, reason}` when dismissed; `source` is `config`, `inline` or `baseline` (open). Only `baseline` is written today: the finding is in the accepted findings [baseline](README.md#accept-known-findings-the-baseline) of the base revision, and `reason` is the entry's. A suppressed finding stays in `findings` (and in Markdown and SARIF, as an `external` suppression with its justification), is not counted in `summary`, and never fails a run. |
| `related` | no | Symbols, tests or files it relates to: `{kind, name, location}`. |

### Severity: how much it matters if it is true

The levels are SARIF's, so they map one to one.

| Severity | Meaning |
|---|---|
| `error` | Must be fixed: broken behavior, an unsafe change, a leaked secret. |
| `warning` | Should be fixed, or explained, before merging. |
| `note` | Worth knowing; nothing to fix necessarily. |

`brok review --fail-on` defaults to `error` (ADR 0024): warnings and notes are reported without failing.

### Confidence: how likely it is true

| Confidence | Meaning |
|---|---|
| `high` | Checked exactly (a file name, a command's exit code) or reproduced. |
| `medium` | Usually right. |
| `low` | A heuristic, often wrong; read it as a hint. |

Severity and confidence are independent: a possible leaked key is `error` with `low` confidence when only a
pattern matched.

### Observed or hypothesis

- `observed`: a deterministic rule matched or a command failed. The evidence can be checked by anyone, and
  the same input gives the same finding.
- `hypothesis`: a model proposed it. Plausible, not verified. A finding from a model (`provenance.kind`
  `local_model` or `hosted_model`) is always a hypothesis, and a report saying otherwise is refused.

## Locations

Paths are relative to the repository, with `/`, and never absolute, with `..`, `.`, empty parts,
backslashes, drive letters or control characters. Lines count from 1 and refer to the **new** side.

Before a report is written, every finding is fitted to the diff that was reviewed:

- lines inside one hunk of the file (context lines included) are kept;
- lines elsewhere, or any lines in a deleted file, are removed and `location_adjusted` is set: the finding
  is now about the file;
- a finding about a file the diff does not touch is dropped and counted in `dropped_findings`.

So a model cannot point a comment at a line the change did not touch, and a stale report cannot point at
lines that moved.

## Reading a report

`brok_core::review::Report::from_json` applies every rule above: it refuses a newer version, missing or
mistyped required fields, invalid paths and lines, findings without evidence, model findings that claim to
be observed, and a summary that does not match the findings. The invalid examples in
`crates/brok-core/tests/fixtures/review/invalid/` show one broken rule each.
