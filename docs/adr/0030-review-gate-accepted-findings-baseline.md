# 0030. Review gate: an accepted findings baseline, read from the base revision

- **Status**: Accepted
- **Date**: 2026-12-10
- Issue: brokspace/brok#497 (readiness check in brokspace/brok#178; related: [ADR 0024](0024-pr-intelligence-boundaries.md))

**Accepted** by choosing alternative C in the maintainer's own task for #497; it takes effect when the pull request that
carries it is merged. Nothing here changes the default behavior of `brok review`: without a baseline file reports are
what they were, and `BROK_REVIEW_GATE` stays off.

## Context

`BROK_REVIEW_GATE` stays off. `secrets/secret-value` and `secrets/private-key` are errors, and made-up values in
tests look like real ones, so a gate would fail pull requests that leak nothing. On 2026-12-07, 7 of the last 50
commits would still have failed (#178). `brok review` has no way to accept such a finding. The report already has
`suppression` with the sources `config`, `inline` and `baseline`, and everything that reads it (the exit code, the
counts, Markdown, SARIF and the publisher) already leaves suppressed findings out of the counts and the gate. Nothing
writes it.

What the code does today (read on `staging`):

- `Finding.fingerprint` is the first 16 bytes of SHA-256 over the rule id, the path and the **evidence**
  (`Finding::fingerprint_of`, `crates/brok-core/src/review/report.rs`). The evidence of a secret finding is the line
  with its values **masked** (`password = "[secret]"`). SARIF carries it as `brokFingerprint/v1`. It ignores the line
  number, which is right for deduplicating comments.
- The `secrets` analyzer only sees added lines, at most 20 findings per file.
- `brok review --head <rev>` reads files from git objects and never checks the head out. `--base <rev>` names the base,
  and `target.base` of the report is its commit id. In CI the base is checked out and the head is fetched
  (`.github/workflows/pr-review.yml`); the publisher only reads the report.

### Can the existing fingerprint hold a baseline?

No. It was designed to say "same finding, across runs and line moves", and it is too coarse for a security decision:

- Two different secrets on lines of the same shape in the same file have **the same fingerprint**, because the masked
  evidence is the same. A baseline keyed on it would let `password = "<new secret>"` inherit the acceptance of
  `password = "<made-up value>"`. A replaced secret would be invisible.
- It changes if the masking patterns change between releases, which would silently un-accept (safe) or merge (unsafe)
  entries.
- It cannot be salted or stretched without changing what existing consumers deduplicate on.

It stays as it is, for what it is for. The baseline gets its own identity, derived from the added text, and this record
says why a second mechanism is justified: the existing one cannot be made safe for this use without breaking its
current one.

## Decision

1. **Alternative C: a committed baseline of accepted findings, `.brokspace/review-baseline.json`.** Findings in it are
   marked `suppression.source: baseline` (the value the contract already has). They stay in the JSON, Markdown and SARIF
   reports, are not counted in `summary`, and never fail the gate. Every other finding stays active.
2. **The baseline is read from the base revision, as git objects.** `brok review` reads `.brokspace/review-baseline.json`
   from `target.base` (`git ls-tree`, `git cat-file`), never from the head and never from the working tree. Nothing is
   checked out or run. A change that adds, edits or deletes the file does not change how that same change is reviewed.
   The change is reviewed against the baseline of the branch it targets.
3. **Where**: `.brokspace/` is where `brok init` puts the files a repository commits (`brok.yml`), and its default
   `.gitignore` does not ignore `review-baseline.json` (tested). The `.brok/` suggested in the issue does not exist in
   the repository's conventions. The file is at the top of the git repository.
4. **Format, version 1** (`docs/pr-intelligence/baseline.schema.json`, generated from the types):

   ```json
   {
     "version": 1,
     "salt": "0f3a...32 hex digits",
     "findings": [
       {
         "fingerprint": "sha256:<64 hex digits>",
         "rule": "secrets/secret-value",
         "path": "tests/fixtures/auth.test.ts",
         "reason": "Made-up token of the auth tests"
       }
     ]
   }
   ```

   - Strict: unknown fields, repeated keys, a bad value anywhere, or a `version` other than 1 are errors. A newer
     version is reported as such ("upgrade brok") and is not read at all. A new field or meaning raises `version`.
   - Deterministic: written with entries sorted by path, rule and fingerprint, two-space indent, one final newline.
     Merge conflicts are line-based and rare because entries are independent objects.
   - Limits: 1 MiB, 5,000 entries, reasons of at most 300 characters on one line, and a reason that looks like a secret
     (the masking patterns match it) is refused. Paths are relative to the repository, with `/`, no `.`, `..`, empty
     segments, backslashes, drive letters or control characters (the rules of every other path of the report).
   - No value, no line of code, no evidence: only the fingerprint, the rule, the path and the reason.
   - Only `secrets/secret-value` and `secrets/private-key` can be accepted. Credential files are never read, so
     nothing could bind an acceptance to what they hold; model findings are hypotheses and never gate by default.
     Another rule in an entry is an error.
5. **Fingerprint**: `sha256:` plus SHA-256, stretched, of: the rule, the path and the **added text of the finding**,
   with the baseline's salt. The added text is the line, trimmed; for a private key the block from its `BEGIN` line
   to its `END` line (at most 200 lines), each line trimmed. Parts are length-prefixed. The line number is not part of
   it.
   - A replaced secret changes the text, so it is a new finding. The same secret in another file changes the path,
     so it is new. A new, different secret in a file that has accepted ones is new.
   - Moving code (including moving the accepted line inside the file) keeps the match, because the line number is not
     in it. For a renamed file (git `-M`), the old path is tried too, so a rename does not un-accept. A copy is a new
     place.
   - A change to the line itself (another comment on it, another name) is a new finding that needs accepting again.
     This is the safe direction and the cost of binding to the text.
   - A secret that appears twice with the same text in the same file is one entry.
   - The salt is 16 random bytes made when the file is created (`init`) and kept by every update. Entries are not
     comparable across repositories. The stretch is 4,096 rounds of salted SHA-256. A baseline of 5,000 entries costs
     nothing when findings are in other files: only a finding in a file with entries is hashed (one hash lookup per
     finding, then at most two stretched hashes).
6. **Fail closed.** A baseline in the base that is not valid JSON, has an unknown field, a bad entry, a duplicate
   fingerprint, is too large, is not a regular file in git (a link), or has an unsupported version, accepts **nothing**.
   The report gets a required analyzer `baseline` with status `failed` and a message ("... cannot be used, so no
   finding is accepted ... run `brok review baseline check --at <base>`"), so the run is `incomplete` (exit code 3,
   or 1 when findings reach `--fail-on`). It does not stop the review, so the findings are still shown and still gate.
   A missing file is not an error: no baseline, no suppression, no analyzer entry, and the report is byte-for-byte what
   an older brok writes.
7. **Acceptance is deliberate.** `brok review baseline`:
   - `init` and `update` scan the whole tree of a revision (as a change from nothing, default `HEAD`) and show
     the new findings with an id each (12 hex digits of a hash of the rule, file and text, the same in every run, never stored). They write nothing unless findings are
     named: `--accept <id>` (repeatable, 8 or more digits, must match exactly one), or chosen in a terminal from a list
     with nothing selected. There is no `--all`. `--remove <id>` and `--remove-stale` remove entries. Every change is
     listed, and written only after `--yes` or a confirmation in a terminal. In a script without `--yes` the command
     refuses (exit 2).
   - `list` shows fingerprint, rule, path and reason. `check` validates the file (exit 1 when it is invalid or has
     stale entries, `--allow-stale` for the second) and `--at <rev>` reads the committed one.
   - `--json` on `init` and `update` prints the preview for scripts and writes nothing.
   - A report is not an input: it holds the masked evidence and the old fingerprint, which cannot identify a value,
     and the baseline commands need the text of the line.
8. **Lifecycle.** The accepting change and the code it accepts cannot merge together under the gate, by design: the
   review of the pull request that adds a fixture reads the baseline of its base, which does not have it yet. Merge the
   baseline first (a pull request with only `.brokspace/review-baseline.json`, made from the branch that has the
   fixture), then the code, or merge the code with the gate's failure as a conscious maintainer decision. Protect the
   file with CODEOWNERS so that accepting a finding needs the people who own the gate. Stale entries (the line is gone
   or changed) are found by `check` and removed with `update --remove-stale`.
9. **No path-based allow list and no inline suppression in v1.** See below.
10. **`BROK_REVIEW_GATE` stays opt-in and off.** This record changes nothing in this repository's variables. The
    pinned brok of `.github/workflows/pr-review.yml` is a release: the baseline works in CI once the pin is a release
    that has it.

## Trust model

| | Who can change it | Read by a review |
|---|---|---|
| Baseline | whoever can merge to the base branch (CODEOWNERS can narrow that) | from the base revision's objects |
| Head's `review-baseline.json` | the author of the pull request | never; it is part of the diff and is reviewed as a file |
| Working tree's copy (local runs) | the person running | never; local runs read `HEAD`'s |
| `brok.yml`, validation profiles | as today (ADR 0024) | unchanged |

For `brok review` with no `--base`, the base is `HEAD` and the baseline is the one committed there. The analysis job of
the workflow has no new permission, no secret and no `pull_request_target`; the publisher still validates the report
with the contract's rules, and a suppressed finding is a field it already understands. The publisher leaves suppressed
findings out of the table, the annotations and the counts, as before, and now says how many there are ("N accepted
findings ... in the artifact").

## Security considerations

- **Raw secrets are never persisted.** The file holds a salted, stretched hash of the rule, path and the line. Tests
  check that neither the value nor the line appears in the file or in any report.
- **Dictionary attacks.** A hash of a low-entropy value can be confirmed by someone who has the file and guesses. The
  salt rules out tables made in advance and links across repositories, and the stretch makes each guess cost 4,096
  hashes, but a short password still falls to a patient attacker. The file is for **made-up values that are in the
  repository anyway**: the same value is in the file it is accepted in, readable by anyone who can read the baseline. A
  real secret must be removed and rotated, not accepted. The documentation says so, and the reason field refuses text
  that looks like a secret.
- **Inheritance.** Replacing, adding, copying or moving a secret to another file never inherits an acceptance
  (tests: replaced value with the same masked evidence, new secret in an accepted file, same value in another
  file, copied file, replaced private key block).
- **A pull request accepting itself** is covered by decision 2 (tests: head with its own baseline, a working tree
  baseline, a baseline that exists only in the head).
- **The base is trusted only as far as its branch is protected.** If everyone can push to the base branch, they can
  accept findings. That is the same trust as `brok.yml`.
- **A suppressed finding is not a verdict.** It stays in every report, with the reason, in SARIF as an `external`
  suppression with its justification.
- **Ids are not fingerprints.** The 12-digit id of a finding in a preview must be the same in the run that accepts it,
  even before a baseline (and its salt) exists, so it cannot depend on the salt. It is a stretched, unsalted hash of
  the same material, kept out of the file and out of every report. A published `--json` preview would let someone confirm
  a guess of a line; treat it as you treat the terminal.
- **A stale entry cannot accept anything new**: an entry matches only the exact text in the exact file.
- Limits: a line over 4,096 characters is not scanned, at most 20 findings per file are reported, and a file that is
  generated, binary or over 1 MiB is not analyzed. An entry for one of those looks stale. These are limits of the
  `secrets` analyzer, not of the baseline.

## Failure behavior

| Case | Result |
|---|---|
| No baseline file | no suppression; report unchanged |
| Empty `findings` | no suppression; analyzer `baseline` ran |
| Not JSON, unknown field, duplicate key or fingerprint, bad rule, path, reason, or salt | nothing accepted; analyzer `baseline` failed; `incomplete` |
| `version` above 1 | same, with "upgrade brok" |
| Too large, or not a regular file in git | same |
| `check` on any of them | exit 1 with the reason |
| Git cannot read the base revision | the review fails as it does today |

## Alternatives considered

- **A. Paths in `brok.yml`.** The smallest change, and read from the base. Rejected as the main answer: a path-based list
  hides a real secret that is later added to a listed path, and globs grow. Brok would stop reporting what it is for.
  It can be added later, restricted to test directories and read from the base, as another source of `suppression`.
- **B. Inline comments.** Precise and visible, but the change under review writes the marker, so the gate would depend
  on a person noticing it. Not in v1. If added, it must still fail the gate unless the marker already exists in the
  base, or the same trust model applies.
- **C. Baseline.** Chosen.
- **D. Gate on less.** Today the useful rules are `low` confidence, so the gate would check almost nothing.
- **E. Leave it advisory.** brok's own repository could never gate.
- **Reuse `Finding.fingerprint` for the baseline.** Rejected above: it does not bind to the value.
- **Store a hash of the secret value alone.** Rejected: the same value in another file would inherit, and the identity
  of a finding on a line with two values would be unclear. Binding to the line text covers the value and its name.
- **Store line numbers.** Rejected: any edit above would break every entry, and a line number says nothing about the
  value.
- **A bulk-accept command.** Rejected: acceptance would stop being a review.
- **Load the baseline from the PR artifact or the head with a signature.** Rejected: more machinery for the same
  guarantee that the base branch already gives.

## Consequences

- One new file, one new analyzer id (`baseline`, present only when a file exists), no new report field, no schema
  change except a description (`SuppressionSource::baseline`) and one new schema file for the baseline itself.
- Reports from a repository without a baseline are the same bytes as before. An older brok reading a report that has
  `suppression.source: baseline` already handles it (the contract has it, and the publisher excludes suppressed
  findings from comments, annotations and counts).
- An older brok ignores the file: in CI, before the pinned brok has this feature, the baseline does nothing. The
  documented sequence is: release, then the pin bump PR, then enable the gate.
- A maintainer has a file to look after. `check` in CI (or locally) finds invalid and stale entries.

### Future extension points

- `version: 2` can add rules (a `credential-file` entry bound to a content hash, a model rule) or another matching key,
  and an older brok refuses it rather than misreading it.
- A path-scoped, base-read allow list for generated test data (alternative A) can use the same `suppression` source.
- A **pending** note for findings that the *head's* baseline would accept once merged, to make the two-step lifecycle
  easier to see (it must never suppress).
- `brok review baseline` over a report from CI, if the report ever carries the value-bound fingerprint under a salt.
