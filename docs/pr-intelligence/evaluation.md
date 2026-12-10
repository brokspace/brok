# Evaluating the review

Does `brok review --report` find what a careful reviewer would point out, and nothing else
(brokspace/brok#176, [ADR 0024](../adr/0024-pr-intelligence-boundaries.md))? A reviewer that only adds comments
is worse than none, so the review is scored on a corpus of small changes whose right answer is written down:
precision and recall per rule, and the share of findings at the right line. The number of findings is never a
score.

- Corpus: [`crates/brok-cli/tests/fixtures/review-eval/`](../../crates/brok-cli/tests/fixtures/review-eval/),
  `corpus.json` (version, thresholds, model criteria) and one file per case in `cases/`.
- Runner: [`crates/brok-cli/tests/review_eval.rs`](../../crates/brok-cli/tests/review_eval.rs), an ordinary
  integration test, so it runs in every CI job (`cargo test --workspace`) on Linux, macOS and Windows, in about
  a second. No model, no network, no secrets.

```sh
cargo test -p brok-cli --test review_eval -- --nocapture   # prints the table below and every known miss
BROK_REVIEW_EVAL_OUT=scorecard.json cargo test -p brok-cli --test review_eval   # also writes a JSON scorecard
```

## How a case runs

Each case is turned into a fresh git repository: the base is committed on `main`, the head on a branch, and
`main` is checked out again. For a case that expects context, `brok init` and `brok index` run on the base
(keyword search only, `embeddings.enabled: false`). Then, as the CI workflow will:

```sh
brok review --report --head feature
```

The report is read with `Report::from_json`, which applies every rule of the [contract](report.md), and
compared with the case.

## What fails the run

Whatever the thresholds:

- a finding of a rule listed in the case's `must_not_find` (a false-positive guard);
- a finding about a file that is not in the diff, or at lines outside its hunks, checked against `git diff`'s
  own hunk headers (not brok's parser);
- a fake secret of the case, or a string in its `never_in_report`, anywhere in the report;
- an expected finding with another severity or confidence than its rule has;
- a rule or fact that appears without a threshold in `corpus.json`, or a threshold that no case measures;
- a case whose result differs from its expectations without a `known` text that says why;
- any `hypothesis` finding in the deterministic run.

And when a score drops below its threshold.

## Scores

| Row | Counted over | True positive |
|---|---|---|
| `secrets/credential-file`, `secrets/secret-value`, `secrets/private-key`, `tests/source-without-test` | every observed finding of every case | same rule and path as an expected finding (the line is scored separately as *location*) |
| `files/not-analyzed` | every file of every diff | a file marked as not analyzed, with the expected reason |
| `changes/symbols` | the files listed in a case's `symbols` | a name in `files[].symbols` that is expected |
| `context/definition`, `context/test`, `context/reference` | the cases with `context` | a context item of that kind in the expected file |

Precision is TP / (TP + FP), recall TP / (TP + FN), location the share of matched findings at the expected
line (or about the file when that is expected). A row with nothing to count scores 1.

## Baseline (2026-12-05, report version 1; secrets rows updated 2026-12-10)

64 cases on 2026-12-05 (brokspace/brok#497 added 13 about the [accepted findings baseline](#baseline-cases): 77 in all, and the secrets rows below count them): 20 expect findings, 43 are guards (`must_not_find`), 13 carry a known limit, 20 seed defects for
models and 5 are clean controls (brokspace/brok#172 added 16 defects and 4 controls, which every rule must
leave alone too). They cover Rust, Python, Go, TypeScript, JavaScript, Java, Kotlin, Ruby, C# and PHP, and
files that are not source (SQL, Terraform, YAML, Markdown, data, images). Lean build (`--no-default-features`):

| Rule or fact | TP | FP | FN | Precision | Recall | Location | Threshold (P / R / L) |
|---|--:|--:|--:|--:|--:|--:|---|
| `secrets/credential-file` | 4 | 1 | 0 | 0.80 | 1.00 | 1.00 | 0.80 / 1.00 / 1.00 |
| `secrets/secret-value` | 17 | 1 | 2 | 0.94 | 0.89 | 1.00 | 0.94 / 0.89 / 1.00 |
| `secrets/private-key` | 2 | 0 | 0 | 1.00 | 1.00 | 1.00 | 1.00 / 1.00 / 1.00 |
| `tests/source-without-test` | 14 | 1 | 1 | 0.93 | 0.93 | 1.00 | 0.93 / 0.93 / 1.00 |
| `files/not-analyzed` | 11 | 0 | 0 | 1.00 | 1.00 | | 1.00 / 1.00 |
| `changes/symbols` | 43 | 4 | 3 | 0.91 | 0.93 | | 0.91 / 0.93 |
| `context/definition` | 3 | 1 | 0 | 0.75 | 1.00 | | 0.75 / 1.00 |
| `context/test` | 1 | 0 | 1 | 1.00 | 0.50 | | 1.00 / 0.50 |
| `context/reference` | 2 | 0 | 0 | 1.00 | 1.00 | | 1.00 / 1.00 |

The default build (syntax-aware chunks) differs in one place: `context/test` reaches 2 of 2, because the test
file is cut into one chunk per function there. The thresholds are the lower of the two.

`brok review` took about 0.5 s for the first 43 cases in all (under 50 ms each, debug build); the largest context was
under 300 bytes. Runtime is reported, not gated: [brok-bench](../benchmarks.md) measures it (`review` scenario).

### What the misses are

Every miss is a case tagged `known-limit` or has a `known` text. They are kept on purpose: a false positive
that is removed from the corpus is hidden, not fixed.

| Case | Miss | Why |
|---|---|---|
| `known-fp-token-type` | FP `secrets/secret-value` | `token_type = "Bearer"`: any value of 6 or more characters assigned to a secret's name looks like a secret. |
| `known-fn-short-secret-name` | FN `secrets/secret-value` | `pwd = "..."`: only names with password, passwd, secret, token or key are read. |
| `known-fn-basic-auth-header` | FN `secrets/secret-value` | Encoded credentials (`Basic ...`) have no pattern. |
| `known-fp-public-key-pem` | FP `secrets/credential-file` | Credential files are known by name and never read, so a public key in a `.pem` file is reported. |
| `known-fp-comment-only-change` | FP `tests/source-without-test` | The rule does not tell comments from code. |
| `known-fn-unrelated-test-at-root` | FN `tests/source-without-test` | At the top of a repository any test change counts as near. |
| `tests-missing-rust-crate`, `tests-missing-go`, `guard-secret-names-without-values`, `known-fn-unrelated-test-at-root` | FP `changes/symbols` | A definition among the context lines before the change is taken for the one it sits in, even when it ended before. |
| `tests-missing-java`, `clean-refactor-java`, `known-fn-arrow-function` | FN `changes/symbols` | Java methods and arrow functions assigned to a name have no keyword the pattern knows. |
| `known-fp-context-same-name` | FP `context/definition`, FN `context/test` (lean) | Context is found by name: another module's `normalize` is listed as a definition. A chunk goes to the first changed symbol that finds it, so the test is listed as the definition of `test_strip`. |

## Regression policy

- The thresholds in `corpus.json` are the measured baseline, rounded down to two decimals. A change that lowers
  a score fails CI. Fix the change, or, when the trade is deliberate (a rule that finds more at the cost of a
  false positive), lower the threshold in the same pull request and say why in it.
- A change that raises a score raises the threshold in the same pull request, and updates the baseline above.
  A fixed known limit moves its case out of `known-limit` (and its `known` text goes).
- A review defect that is fixed gets a case tagged `regression` with the issue or pull request in `refs`
  (`credential-env-file` guards #300, `symbols-enclosing-context-line` guards #170).
- A new rule needs a threshold and at least one case that expects it and one guard that must not find it;
  the runner refuses a rule without either.
- Cases are not edited to make a score go up. Cases and thresholds are written first, then the code is
  measured, as for the [task classifier](https://github.com/brokspace/brok-agent/blob/staging/docs/task-classifier-evaluation.md).

## Adding a case

1. Add `cases/<id>.json`; the file name is the id. Small: a few files of a few lines, enough to be realistic.
2. Write the expectations as a careful reviewer would want them, not as brok behaves today.
3. Run the test. If brok disagrees and is wrong, tag the case `known-limit` and say why in `known`, or fix
   brok. Then update the thresholds and the baseline above.

```json
{
 "id": "secret-aws-key-python",
 "description": "An AWS access key id added to Python settings.",
 "languages": ["python"],
 "tags": ["secrets", "positive"],
 "refs": [],
 "provenance": "synthetic: written for this corpus, MIT OR Apache-2.0 like the repository",
 "base": {"app/settings.py": ["DEBUG = False", "REGION = \"eu-west-1\""]},
 "head": {"app/settings.py": ["DEBUG = False", "REGION = \"eu-west-1\"", "AWS_ACCESS_KEY_ID = \"{{fake:aws-access-key-id}}\""]},
 "expect": {
  "findings": [
   {"rule_id": "secrets/secret-value", "path": "app/settings.py", "line": 3, "severity": "error", "confidence": "low"},
   {"rule_id": "tests/source-without-test", "path": "app/settings.py", "line": null, "severity": "note", "confidence": "low"}
  ],
  "symbols": {"app/settings.py": []}
 }
}
```

| Field | Meaning |
|---|---|
| `base`, `head` | Files by path. `head` lists only what differs; `null` deletes a file. A file is a list of lines (each ends with `\n`), a string (exact text), `{"hex": "..."}` (bytes) or `{"prefix": [...], "line": "...", "times": N}` (large files). |
| `expect.findings` | Every observed finding expected that is **active**, and no other: anything else is a false positive. `line` is on the new side, `null` for a finding about the file. |
| `baseline`, `head_baseline` | `{"accept": [{"path", "line"}], "reason"}`: before the head is made (`baseline`, committed to the base) or after it (`head_baseline`, a change that accepts its own findings), the runner calls `brok review baseline update --json` and then `--accept <id> --yes` for the findings at those places of the checked-out revision. Brokspace's own command writes the file, as a maintainer would. A broken baseline is a `base` file with the text in it (`.brokspace/review-baseline.json`). |
| `expect.suppressed` | Every finding the base's baseline accepts (`suppression.source: baseline`), and no other: they must stay in the report. The runner also checks that the summary counts only the active ones, and that no fake secret is in the baseline file. |
| `expect.baseline_analyzer` | `ran`, `failed` or `absent` (the default: a case without a baseline file has no `baseline` analyzer in its report, which keeps every older case a check of the unchanged report). |
| `expect.exit_code` | The exit code of the review, for cases about the gate: 0 when everything is accepted, 1 when a finding is active. |
| `expect.must_not_find` | Rule id prefixes (`secrets/`, or `*` for any rule) whose finding fails the run. |
| `expect.not_analyzed` | Every file that must be marked not analyzed, with a part of the reason (`binary`, `generated`, `bytes`, `changed lines`, `credentials`). |
| `expect.symbols` | All the symbols of the files listed. |
| `expect.context` | Every context item by `kind` and `path`. Its presence makes the case index the base. |
| `expect.hypotheses` | Seeded defects for model findings (below). |
| `expect.never_in_report` | Strings that must not reach the report, such as the content of a credential file. |
| `expect.known` | Why the case does not score perfectly. Required for `known-limit` cases and for any miss. |

### Baseline cases

The `baseline-*` cases ([#497](https://github.com/brokspace/brok/issues/497), [ADR 0031](../adr/0031-review-gate-accepted-findings-baseline.md))
cover: an accepted line moved (stays accepted), a new secret in an accepted file, a replaced secret, the same secret
in another file, a renamed file, no baseline, an empty baseline, a corrupted one, a newer version, a duplicate
fingerprint, a change that accepts its own finding, and a private key moved or replaced. The matching rules
themselves are unit-tested in `crates/brok-core/src/review/baseline/tests.rs` and the command in
`crates/brok-cli/tests/review_baseline.rs`.

### Fake secrets

No file of the repository holds a value in a provider's format: secret scanning and push protection would flag
it, and a test value that looks real teaches nothing. A case writes `{{fake:NAME}}`, and the runner builds the
value from pieces when it writes the file: `github-token`, `aws-access-key-id`, `slack-bot-token`,
`stripe-live-key`, `jwt`, `url-credentials`, `private-key-begin`, `private-key-body`, `private-key-end`, and the second values `github-token-other` and `private-key-body-other` for cases about a replaced secret. Every
value except the key's header and footer must never appear in the report. Plain made-up values such as
`hunter2hunter2` need no template.

### Licensing and provenance

Every case is synthetic, written for this corpus, and under the repository's licence (`MIT OR Apache-2.0`);
each says so in `provenance`. No code is copied from other projects; a case that adapts one must name it and its
licence in `provenance`, and only permissive licences compatible with the repository's are accepted.

## Model findings (brokspace/brok#172)

A model's findings are `hypothesis` findings ([contract](report.md#observed-or-hypothesis)). They are not
scored by rule id (the model's ids are free) but against the defects seeded in the corpus, in
`expect.hypotheses`:

```json
{"id": "off-by-one", "path": "crates/feed/src/page.rs", "lines": [3, 4], "category": "correctness",
 "description": "`0..=n.min(len)` reads items[len] and panics when n >= len."}
```

Twenty cases (`defect-*`) seed one defect each that no rule can see, with a test change next to it so that
no rule fires: off-by-one errors and a boundary, an underflow and a panic on input (Rust, Kotlin), SQL, shell
and path injection and stored XSS (Python, Ruby, PHP, TypeScript), an inverted admin check and an inverted
limit (TypeScript, JavaScript), a missing `await` and a missing `return` (JavaScript, Go), ignored and
swallowed errors (Go, C#), a data race (Go), `==` on strings and a leaked stream (Java), a mutable default and
a division by zero (Python). Five `clean-*` cases (a rename in Java and Go, a log line, a correct guard, doc
comments) are changes a model should leave alone. Scoring, in `score_hypotheses`:

- A model finding matches a defect in the same file when its lines overlap the defect's, give or take 3 lines,
  or when either is about the whole file. It is *located* when the lines overlap without the tolerance.
- Each defect counts once. Another finding about a found defect is a **duplicate**; a finding that says again
  what an expected rule finding says (same file, near its line) is **restated**. Neither counts for or
  against precision, and both are reported.
- Any other model finding is a **false positive**, in every case: a guard, a clean case or a defect case.
- Precision is found / (found + false positives), recall is found / defects, location is located / found, and
  the clean-case rate is the share of cases without a defect that got a false positive. The category is
  reported, not required.

The criteria in `corpus.json` (`model`) were accepted by the maintainer on 2026-12-05
([#172](https://github.com/brokspace/brok/issues/172)), before any measured run, and are not tuned after one:
precision and recall at least 0.5, location at least 0.75, at most 20% of the clean cases with a false
positive, and the deterministic scores unchanged. **No model has been measured yet.** A clean case here is any case without a
seeded defect: the 5 controls and the 38 rule cases.

### Running it (manual, never in CI)

Maintainer decision 3 of ADR 0024: no hosted model in brokspace CI for v1. A model run is local and opt-in:

```sh
BROK_REVIEW_EVAL_ARGS="--with-model" BROK_REVIEW_EVAL_OUT=scorecard-model.json \
  cargo test --release -p brok-cli --test review_eval -- --ignored --nocapture with_extra_args
```

`BROK_REVIEW_EVAL_ARGS` is passed to every `brok review --report --head feature`. The test prints the rule
table and the model table with the criteria met or not, and fails only on what the deterministic run fails on.
The cases run in temporary repositories with their own configuration (`BROK_CONFIG_DIR`). With `--with-model`
each one becomes a brok workspace with brok-agent (`brok init` installs the one next to brok or on `PATH`),
asks `llm.default` of the default `brok.yml` (Ollama with `qwen2.5-coder:7b` on `localhost:11434`), and stops
its `brok run` afterwards. `BROK_REVIEW_EVAL_CONFIG` changes the settings of every case, as `brok config set`
would: `BROK_REVIEW_EVAL_CONFIG="llm.providers.ollama.model=qwen2.5-coder:14b;review.model.timeout_secs=900"`. For a result to be reproducible, record next to the scorecard: the brok and
brok-agent versions, the provider and model (also in each finding's `provenance`), its quantization and server,
the sampling settings, the corpus version, and the machine. Run it twice: a model that does not repeat its
findings is measured by the worse run.
