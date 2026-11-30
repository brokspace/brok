# 0019. `brok verify`: validation profiles run only after approval

- **Status**: Accepted
- **Date**: 2026-11-30

## Context

brokspace/brok#76 asks for a deterministic way to run a project's checks. The development workflow
(brokspace/brok#77) and review analyzers (brokspace/brok#171) build on it, so it belongs in the core
rather than a shard, and the approval below belongs to the CLI. The commands live in `brok.yml`, which
comes with a repository: cloning one must never be enough to run its commands.

## Decision

1. **Profiles of steps in `brok.yml`** (`validation.profiles.<name>.steps`). A step is one program and
   its arguments, never a shell command line. No `enabled` key and no project detection: running the
   command is the opt-in.
2. **Approval before running.** The first run lists every command and asks. The approval is kept in the
   user's configuration directory, never in the repository, keyed by the workspace's canonical path and
   a hash of the resolved profile, so any change asks again. Without a terminal nothing unapproved runs;
   `--yes` approves that run only, for CI. Coding agents get no tool that approves or starts checks.
3. **Step results** are `passed`, `failed` (including a timeout), `skipped` (no changed path matches),
   `unavailable` (program not found) or `not_run` (not approved, or interrupted).
4. **The overall result** counts required steps only: `passed` (exit 0), `partial` when every step that
   applied passed and others were skipped by their paths (exit 0), `failed` (exit 1), or `incomplete`
   when a required step is unavailable or not run (exit 3). A run with a skipped step is never called
   `passed`. Exit 2 stays for usage errors.
5. **`--staged` selects steps from the staged paths and runs them on the working tree.** With unstaged
   changes, the output says so.
6. **The current repository only.** Verifying Meta Workspace members needs each member's approval and is
   a separate piece of work.

## Consequences

- Approval is consent, not a sandbox: approving `./scripts/test.sh` approves that command line, not the
  script's contents, and the checks run with the user's environment and permissions.
- An older brok that meets `validation` stops with its unknown-field error, as for members
  ([0014](0014-meta-workspace-extends-linked-workspaces.md)).
- Ending a step that times out must end its whole process tree, which needs platform code.
- `--json` output is versioned. It is not the review finding contract of brokspace/brok#169.
