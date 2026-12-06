---
name: implement
description: Build the work described by a spec or tickets, test-first at agreed seams, closing with a review and a commit.
disable-model-invocation: true
---

# Implement

Turn a spec, a ticket or a clear request into working, tested, reviewed code.

Use `/implement` when the work is already specified (a spec, or tickets on
the tracker) and ends in a commit. For a single task that still needs
understanding, a plan and a validated change, with no commit unless asked,
use `/work` instead.

## 1. Load the work

- Call the Skill tool with "level" and follow the developer's level for the
  whole flow: it sets how much you explain and where you pause, never which
  of the steps below you skip. Before implementing, `autonomous` may go
  ahead with a plan that stays inside the scope; the default (no level),
  `guided` and `copilot` wait for the developer to approve the plan.
- Read the source: the issue (via the command in `docs/agents/issue-tracker.md`),
  the file, or the conversation. If it is a spec with several tickets, work one
  ticket at a time, in dependency order, starting with any that are unblocked.
- Read `GLOSSARY.md` and the ADRs for the area. Use the glossary terms for
  every new name.
- Locate the code. Call the Skill tool with "brok-context" and search the
  index for the modules, symbols and similar features involved. List the
  files you expect to change.
- Run `brok verify --list` to learn the project's validation profiles and
  their commands. If it says there are no checks to run, note the checks
  `AGENTS.md` or `CONTRIBUTING.md` name instead.
- Restate the goal and acceptance checks in your own words. If anything is
  ambiguous, ask now, once, with a recommended answer for each question.

## 2. Agree the seams

Propose the public interfaces you will test through (a function, a CLI
command, an HTTP route, a bus topic) with one line each on what that seam
catches and what it misses. Wait for the user to confirm. No test is written
at an unconfirmed seam.

## 3. Build test-first

Call the Skill tool with "tdd" and follow it: one failing test, the least
code that passes it, repeat, one vertical slice at a time. After every slice
run the checks that cover it: `brok verify --changed --json`, or the targeted
test. Stop and report if a check fails in a way you cannot explain after two
attempts.

Validate with `brok verify --json` (the default profile) and read `result`
and each step's `status`:

- `passed` or `partial`: go on, naming any skipped step.
- `failed`: fix and run again, or report the failing step and its output.
- `incomplete` with `"approved": false`: the checks are not approved yet. Ask
  the developer to run `brok verify` once in a terminal, then run it again.
  Never pass `--yes` and never edit `validation` in `brok.yml` to get a pass
  (ADR 0019).
- Error "no checks to run": run the checks `AGENTS.md` or `CONTRIBUTING.md`
  name, report them as run outside `brok verify`, and suggest adding a
  `validation` profile to `brok.yml`.

## 4. Review

Call the Skill tool with "code-review" on the diff since the commit you
started from. Fix every finding marked must-fix. Refactor here, not during
the red-green loop. Run `brok verify --json` again.

## 5. Commit and hand back

- Commit with a Conventional Commits message that references the issue
  (`feat(index): lazy submodule partitions (#42)`). Do not push unless asked.
- If the user wants a pull request, call the Skill tool with "pr" for the
  description.
- Report: what changed (paths), the seams tested, the `brok verify` result
  (or "not run", and why) and any other checks run with results,
  anything deferred. Update the ticket (comment or checkbox) if the tracker
  allows it.
