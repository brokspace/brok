# 0023. Machine-local workspace state lives in the user home, not in the project

- **Status**: Accepted
- **Date**: 2026-12-02

## Context

Until brok 0.18 the whole of a workspace's state sat in `<project>/.brokspace/`: the configuration next to
indexes (hundreds of MB), caches, private memories, metrics, logs, the daemon's socket and token, installed
shards and clones of linked workspaces. The folder had to be ignored in pieces (`.gitignore` rules, one per
folder, repaired by `brok doctor` when a version forgot one), editors and searches needed to skip it, a copied or
zipped project dragged an index along, and a path inside the project capped the socket path (~104 bytes).
Claude Code solved the same problem by keeping per-project data under `~/.claude/projects/` and leaving the
project with only its settings.

## Decision

1. **The project keeps what describes the project**: `brok.yml`, `skills/`, `local.yml` (this machine's isolation
   setting), `.gitignore`, `id`, and the two folders other tools write for the person (`shards-data/`, because
   shards such as brok-obsidian address it by that path, and `reports/` from `brok bug`).
2. **The Brokspace home keeps everything brok generates**: `~/.brokspace/workspaces/<id>/` holds `cache/`,
   `databases/`, `logs/`, `memory/`, `metrics/`, `run/`, `shards/`, `links/`, `members/` and `audit/`.
   `$BROKSPACE_HOME` replaces `~/.brokspace` (tests, CI, containers, a different disk).
3. **The id is a cuid-shaped string** (a letter and 23 base-36 characters from the OS random generator) written to
   `<project>/.brokspace/id`, ignored by git. It is a per-clone identity: two clones of one repository on a
   machine have two states. `workspace.json` in the state folder records the project root; a copy of a project
   (same id, the recorded root still exists) gets a new id, and a moved one (recorded root gone) keeps its state.
4. **Nothing is lost or hidden by an update.** A workspace made by an older brok still has its state in the project,
   and brok keeps using it there (every path in `WorkspacePaths` points into the project) until it is migrated.
   The layout is chosen by one fact: `workspace.json` exists and names this root. It is written last.
5. **Migration is automatic, safe and explicit on request.** Every command moves an older workspace before using it,
   unless a brok daemon of that workspace is running (the old daemon keeps its socket where it started; a hint says
   to stop it). `brok migrate [--dry-run]` does it on request and `BROKSPACE_NO_MIGRATE=1` turns the automatic move
   off. Each folder moves whole: a rename, or a copy to a temporary name that is renamed once complete and only then
   removed from the project, under a lock file; an interrupted run is finished by the next one. `run/` is discarded
   (sockets and tokens of a daemon that is not running).
   What is in the project may have come with it, so the move trusts nothing by where it is (GHSA-j33w-w7gx-6wf3):
   it goes through no link, takes only what git names as untracked and nothing when git does not answer, is made only
   on request in a folder without git, and marks the memories it moves `brok_origin: repository`
   ([0027](0027-engineering-knowledge-model.md)).
6. **What git keeps on purpose stays in the project**: a folder tracked by git (a team that commits `shards/`),
   one the `.gitignore` opts in with `!/memory/`, and the index of a workspace that chose Git LFS (`brok setup sync`
   with `git-lfs` brings it back to `.brokspace/databases/`). The migration records these folders in
   `workspace.json`, so the paths keep following them.
7. **The bus endpoint follows the state**: `<state>/run/brok.sock`, the `$XDG_RUNTIME_DIR` fallback for long paths
   and the Windows pipe as before. Shards, brok-agent and the editor get it from `BROK_ENDPOINT`, so no other
   program changes.

## Consequences

- A project folder is small, clean and safe to commit, share or archive; state follows the user, not the repository.
- Several people sharing one machine account get a state each per clone, and deleting a project leaves its state
  behind: `brok storage` shows its size and `brok migrate` / `brok doctor` show where it is. Removing orphaned state
  (a state whose recorded root is gone) is left to a later command, not done by surprise. That command is
  `brok gc` (brokspace/brok#74): it lists such a state, removes only on `--apply` or `--yes`, and keeps its
  memories.
- An older brok opened on a migrated project starts an empty state in `.brokspace/` and a team that mixes versions
  sees two indexes; the changelog says to update together.
- The id file is the only new thing git could see; `protect_private_files` adds its rule to older `.gitignore` files.
