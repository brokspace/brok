# The review report

The document a review produces, for people, scripts, CI and the step that publishes results on a pull
request ([ADR 0024](../adr/0024-pr-intelligence-boundaries.md)). One format for every analyzer, with or
without a model. JSON Schema: [report.schema.json](report.schema.json), generated from the Rust types in
`crates/brok-core/src/review/`. Examples: `crates/brok-core/tests/fixtures/review/valid/`.

> The command that writes it (`brok review --report`) is brokspace/brok#173 and not released yet. This page
> describes the contract it will follow.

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
| `files` | no (empty) | Every file of the diff: `path`, `old_path`, `change`, `binary`, `analyzed`, `reason`. |
| `dropped_findings` | no (0) | Findings left out because their file is not in the diff. |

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
| `suppression` | no | `{source, reason}` when dismissed; `source` is `config`, `inline` or `baseline` (open). |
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
