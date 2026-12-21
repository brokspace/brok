# Search, Context Packs, timeline and insights

Read-only: none of these change the workspace.

## Index

- `brok index`: update the index (incremental). `brok index --rebuild` starts over.
- `brok status --json`: workspace, index, daemon and shards.

## Search

`brok search "<query>"` is hybrid (BM25 + semantic) over the index.

- `-n, --limit <N>`: number of results.
- `--full`: whole chunks instead of a preview.
- `--scope workspace`: also the Meta Workspace members (`brok workspace add`).
- `--json`: results as JSON.

## Context Packs

`brok pack "<task>"` gathers the code, decisions, conventions, risks and
recent changes for a task, within a size limit.

- `-p, --path <PATH>` and `-s, --symbol <NAME>`: what the task touches (repeatable).
- `--max-tokens <N>` (default 6000) or `--max-bytes <N>`.
- `--engine lexical|graph`: `graph` also follows imports, tests and co-changed files.
- `--focus`: only the code of `--path` / `--symbol`, more of each file (needs one of them).
- `--json`.

## Read policy

`brok context read-policy --path <file>` says whether to read a file in full
or take a targeted read, search or pack instead. `--mode full|range|edit`,
`--offset`, `--limit`, `--max-bytes`, `--max-lines`, `--json`.
`brok setup hooks` installs it as a Claude Code hook (opt-in, `--dry-run` first).

## Timeline

`brok timeline` lists decisions, knowledge, commits and pull requests, newest first.

- `--since <YYYY-MM-DD>`, `--until <YYYY-MM-DD>`.
- `-p, --path <PATH>` (repeatable).
- `-k, --kind <KIND>`: recorded, status, verified, superseded, commit, pr, decision, fact, note, handoff.
- `-n, --limit <N>` (default 50), `--max-commits <N>`, `--json`.

## Insights

`brok insights` lists what has no recorded knowledge (`-s, --scope <PATH>`,
`-k, --kind`, `-n, --limit`, `--dismissed`, `--json`). Turning them on, saving
or converting one changes state: `brok insights enable`, `brok insights save`,
`brok insights convert`, `brok insights dismiss`. Ask first.

## Linked and member workspaces

- `brok link list`, `brok link add <dir-or-git-url>`, `brok link sync`.
- `brok workspace list`, `brok workspace status`, `brok workspace add <dir>`,
  `brok workspace relate <a> <relation> <b>`.
