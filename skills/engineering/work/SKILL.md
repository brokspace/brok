---
name: work
description: Take one task from request to a validated, reviewed change in eight steps, following your level.
disable-model-invocation: true
---

# Work

One entry point for a task: understand, inspect, specify, plan, implement,
validate, review, summarize. Each step names its output. Say which step you
are on. Use `/work` for one task that still needs understanding and a plan;
for a spec or tickets already written, to be built and committed, use
`/implement`. Keep the plan and the notes in this conversation: write no plan,
spec or memory file and open no issue unless the developer asks.

Three rules hold in every step and every mode:

- **Approval.** Stop and ask, with your recommendation, before a scope
  change (work the plan did not list, a new public interface, dependency,
  schema or migration) and before any high-impact action (deleting files or
  data, rewriting history, anything outside the task). Never commit, push
  or merge unless the developer asks for that exact action.
- **Evidence.** Report only results you saw. A check you did not run is
  "not run", never "passed".
- **No tools?** If you cannot run commands or edit files (for example under
  `brok skill run`), do steps 1 to 4, then hand the developer the plan and
  the commands of steps 6 and 7 to run, and mark steps 5 to 7 as not done
  and every acceptance criterion as `not met`.

## 1. Understand

Call the Skill tool with "level" and follow the level for the
whole flow. Restate the request and the expected outcome in two or three
lines. Ask now, once, about anything ambiguous, with a recommended answer.
Output: the goal and how we will know it is done.

## 2. Inspect

Call the Skill tool with "brok-context" and search the index for the
modules, symbols, tests and similar features involved. Read `AGENTS.md` or
`CONTRIBUTING.md`, `GLOSSARY.md` and the ADRs of the area. Run
`brok verify --list` to learn the project's checks ("no checks to run"
means none are configured, see step 6). Change nothing yet.
Output: the files you expect to touch and the tests that cover them.

## 3. Specify

List the functional requirements (observable behaviour, edge cases, errors)
and the technical ones (interfaces, compatibility, performance, security),
each testable. Mark what is out of scope. If the task needs several pull
requests, say so and suggest the developer run `/to-spec` and `/to-tickets`.

Then write the **acceptance criteria** as a numbered list: one observable
outcome per number, each naming how you will check it (a test, a command, a
file). The plan covers every number. Keep the numbers to the end: do not
drop, merge or soften a criterion without the developer's agreement.
Output: the requirements and the numbered acceptance criteria.

## 4. Plan

A short plan: the slices in order, the public seams the tests go through
(one line each on what a test there catches), the risks. Then:

- no level (the default), `guided` or `copilot`: wait for the developer to
  approve the plan (for `copilot` this is its first checkpoint);
- `autonomous`: go ahead when the plan stays inside the request; wait when
  it does not.

## 5. Implement

One slice at a time. For a feature, call the Skill tool with "tdd". For a
bug, call the Skill tool with "diagnosing-bugs" first, so the bug is red
before the fix. After each slice run the checks that cover it
(`brok verify --changed --json`, or the targeted test). Stop and report if
a check fails in a way you cannot explain after two attempts.

## 6. Validate

Run `brok verify --json` (the whole default profile, in every mode) and
read `result` and each step's `status`:

- `passed` or `partial`: report it, naming any skipped step.
- `failed`: fix and run again, or report the failing step and its output.
- `incomplete` with `"approved": false`: the commands are not approved yet.
  Ask the developer to run `brok verify` in a terminal once; never pass
  `--yes` and never edit `validation` in `brok.yml` to get a pass.
- Error "no checks to run": run the checks `AGENTS.md` or `CONTRIBUTING.md`
  name, report them as run outside `brok verify`, and suggest adding a
  `validation` profile to `brok.yml`.

## 7. Review

A separate pass over the diff since the commit you started from:

1. `brok review --report --format markdown`: rule-based findings (secrets,
   files without tests). No model.
2. Call the Skill tool with "code-review", with the requirements of step 3
   as the spec.

Fix every must-fix and every error-level finding, then repeat step 6.

## 8. Summarize

Write the report in [report.md](report.md). It repeats every acceptance
criterion of step 3 with its number, marked `met` or `not met`, with the
evidence: a test name, command output, or file and line. `met` needs evidence
you saw after the last change; anything partly done or not checked is
`not met`, stated plainly with the reason. If the developer then asks for
a commit, call the Skill tool with "commit-message"; for a pull request,
call the Skill tool with "pr". To continue in another session, suggest
`/handoff`.
