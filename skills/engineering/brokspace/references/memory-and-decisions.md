# Memory, decisions and ADRs

## Reading

- `brok memory search "<query>"` (`-n, --limit`, `--json`): this workspace's,
  global and linked workspaces' memories.
- `brok memory list` (`-k, --kind`, `-s, --scope`, `-n, --limit`, `--json`).
- `brok memory show <id>` (`-s, --scope`, `--json`).
- `brok memory review`: memories that may be out of date, and why.

## Decisions and ADR files

`brok memory decisions` reads decision memories and the project's ADR files together.

- `brok memory decisions list` / `brok memory decisions search "<topic>"` /
  `brok memory decisions show <id>`.
- Filters: `-t, --tag`, `-s, --scope private|shared|global|obsidian|adr`,
  `--status active|needs-review|stale|superseded`, `-e, --evidence <path|symbol:..|commit:..>`,
  `-n, --limit`, `--json`.

## Writing (ask the user first)

- `brok memory add "<one line title>"` with `-b, --body <markdown>` or `--stdin`,
  `-k, --kind note|decision|fact|session|handoff`, `-t, --tag <tags>`,
  `-s, --scope private|shared|global|obsidian` (default private; `shared` is
  committed in `.brokspace-memory/`), `-e, --evidence src/auth.rs:10-40`
  (repeatable), `--id <id>` to replace one, `--json`.
- `brok memory link <id> <evidence>...` (`--remove` to take it away).
- `brok memory confirm <id>`: accept a suggestion an agent saved (`--to global`).
- `brok memory mark`: needs-review, stale, superseded or active.
- `brok memory forget <id>`: moves it aside; destructive, always ask.

Never store secrets, tokens or personal data in a memory.
