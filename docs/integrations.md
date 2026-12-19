# Integrations

Brokspace stays small and plugs into the tools you already use.

LLMs are reached through the OpenAI-compatible API, or through an installed
agent CLI (Claude Code, Codex, Gemini CLI and similar) run as a subprocess that
handles its own login (planned, [#426](https://github.com/brokspace/brok/issues/426)).
Native vendor clients and reading other tools' credential files are
[out of scope](../.out-of-scope/), with the reasons.

| Integration | How | Setup |
|---|---|---|
| Editors: VS Code, and Cursor, Devin Desktop (formerly Windsurf), Kiro and other VS Code based editors through Open VSX | The [Brokspace extension](https://github.com/brokspace/vscode) (sidebar chat, memory, skills, shards, level) | install the extension |
| Coding agents (Claude Code, Cursor, VS Code / Copilot, Codex) | MCP tools + skills | `brok setup agents` |
| MCP servers for every coding agent (vetted registry or by hand) | `integrations` in `brok.yml` | `brok integration add <name>` |
| Local LLMs (Ollama, LM Studio) | OpenAI-compatible API | `brok setup llm` |
| Hosted LLMs (Anthropic, DeepSeek, any OpenAI-compatible) | `llm.providers` in `brok.yml` | export the API key |
| Git and submodules | change tracking, hot/cold partitions | automatic |
| Team storage (S3, R2, MinIO, Git LFS) | index mirroring | `brok setup sync`, then `brok sync push` / `pull` (object storage) |
| Obsidian (memory and second brain, local or cloud-synced vault) | `memory.obsidian` in `brok.yml`; see [obsidian.md](obsidian.md) | `brok config set memory.obsidian.vault <path>` |
| Obsidian vault on another machine (remote, read only) | the [brok-obsidian](https://github.com/brokspace/brok-obsidian) shard mirrors it; see [obsidian.md](obsidian.md#a-remote-vault) | `brok shard install https://github.com/brokspace/brok-obsidian` |
| Searching Brokspace from inside Obsidian | the plugin in [brok-obsidian](https://github.com/brokspace/brok-obsidian/tree/staging/plugin) (desktop, not released yet) | see [obsidian.md](obsidian.md#search-from-inside-obsidian) |
| Anything else | write a shard | `brok shard new` |

## Coding agents

```sh
brok setup agents            # detects your agents and asks which to connect
brok setup agents -a claude -a cursor --yes
```

Skill folders and MCP files are written inside the project only: one that is a link leading out of it (a
`.mcp.json` kept with your dotfiles, say) is refused, since a repository can commit such a link too.

### Status, enable and disable

```sh
brok setup agents --status [--json]       # per agent: detected, connected, MCP entry, skills
brok setup agents --enable cursor [--json]
brok setup agents --disable cursor [--json]
brok mcp status [--json]                  # brok MCP server readiness and declared servers
```

`--status --json` prints `{"agents": [{id, name, detected, connected, config_path, mcp, skills_dir, skills}]}`
for `claude`, `agents`, `cursor`, `vscode` and `codex` (Devin Desktop, Kiro and other agents are not covered yet).
`skills` counts the Quick Skills brok exported; the field names `skills` and `skills_dir` are a stable API.
`connected` is `null` for Codex, which keeps MCP servers in `~/.codex/config.toml`: brok opens no file in your
home directory (detection only checks whether `~/.claude`, `~/.cursor` and `~/.codex` exist).

`--enable` and `--disable` are idempotent and cannot be combined with `-a/--agent`. Disabling removes only what
brok added: the `brokspace` MCP entry (other servers and settings stay, and the file is kept even when no server is
left) and Quick Skill folders carrying the `.brokspace-managed` marker. Quick Skills are removed from the agent's
own folder only: `.agents/skills/` is shared by Cursor, VS Code and Codex, so it is cleared with
`--disable agents`; `--disable cursor|vscode|codex --json` reports how many stay there as `removed.skills_left`.
For Codex, `--enable codex --json` adds `manual: {file, snippet}` (the entry to add by hand) and
`--disable codex --json` adds `manual: {file, remove}`; other agents report `manual: null`.

`brok mcp status --json` prints `{"brok": {startable, command, on_path, workspace, daemon}, "servers": [...]}`.
`startable` is a heuristic, nothing is started: `brok` is on `PATH` and the folder is a workspace, so agents can
start `brok mcp` here; the daemon only makes search faster. Each declared server (from `.mcp.json`,
`.cursor/mcp.json`, `.vscode/mcp.json`, JSONC accepted) lists `name`, `source`, `transport`, `brok` and `status`:
`available` or `missing` for a stdio command (a command with a `/` is resolved from the workspace root),
`unchecked` for remote servers, which are never contacted, and `unparsed` (with an empty `name`) for a file
brok could not read. Only `type` and `command` are kept from each entry: `env`, `headers` and other values are
never kept or reported.

For each agent it does two things.

**1. MCP server.** Registers `brok mcp` (a stdio
[Model Context Protocol](https://modelcontextprotocol.io) server) so the
agent gets these tools:

| Tool | What it does |
|---|---|
| `brok_search` | Hybrid search over the local index, the [linked workspaces](memory.md#linked-workspaces) and the memories; returns whole functions/classes with `path:start-end` |
| `brok_pack` | A [Context Pack](memory.md#context-packs) for a task: related code, decisions with evidence, conventions, risks and recent changes, within a size limit. Takes `task`, `paths`, `symbols`, `max_tokens` and `max_bytes`; returns the text. Read only |
| `brok_status` | What is indexed and linked, how many memories, and whether `brok run` is active |
| `brok_memory_save` | Saves a [memory](memory.md) (decision, fact, note, handoff) for later sessions, always as a [suggestion](memory.md#what-agents-can-do); takes `supersedes`, `relates_to` and [`evidence`](memory.md#evidence) |
| `brok_memory_search` | Searches the memories of this workspace, your global ones and the linked workspaces' |
| `brok_memory_recent` | The latest memories: agents call it at the start of a task to catch up |
| `brok_memory_review` | The memories that may be [out of date](memory.md#review), each with its reasons: the [JSON](#editors-and-scripts-json-output) of `brok memory review`, at most `limit` (30) with `total`. Read only |
| `brok_decisions` | The [decision explorer](memory.md#decisions): decision memories and ADR files, by topic, tag, scope, status or what they are about, and one with its rationale, evidence and relations. Returns the [JSON](#editors-and-scripts-json-output) of `brok memory decisions` |
| `brok_timeline` | The [project timeline](memory.md#timeline): knowledge and the commits and pull requests behind it, by date, path and kind. Takes `since`, `until`, `paths`, `kinds`, `limit` (50, at most 200) and `max_commits`; returns the [JSON](#editors-and-scripts-json-output) of `brok timeline`. Read only |
| `brok_insights` | The [insights](memory.md#insights), when the user turned them on: modules with no decision, decisions without evidence or about one symbol, and items returned often. Takes `scope`, `kinds` and `limit` (10 of each kind, at most 50); returns the [JSON](#editors-and-scripts-json-output) of `brok insights`. Read only: no tool turns them on, dismisses, saves or converts |
| `brok_level` | The developer's [level](levels.md) (Guided, Copilot, Autonomous) and the policy to follow |

Memories in these answers are marked when they ask for caution (`suggestion`, `needs-review`, `stale`,
`superseded`), with their references (`superseded by`, `replaces`, `related`) and one `evidence:` line for each
piece of [evidence](memory.md#evidence), with its state. The text of a marked
memory is quoted, and one [up for review](memory.md#review) has a `review:` line for each reason. No tool
confirms or dismisses a memory or changes its status.

| Agent | File written |
|---|---|
| Claude Code | `.mcp.json` (`mcpServers.brokspace`) |
| Cursor | `.cursor/mcp.json` (`mcpServers.brokspace`) |
| VS Code / Copilot | `.vscode/mcp.json` (`servers.brokspace`) |
| Codex | prints the snippet for `~/.codex/config.toml` |

Existing entries in those files are preserved; only `brokspace` is added or
updated. When `brok run` is active, searches reuse its loaded model;
otherwise `brok mcp` opens the index read-only on demand.

**2. Skills.** Exports the [skills](skills.md) to `.claude/skills/` (Claude
Code) and `.agents/skills/` (Codex, Cursor, Copilot and others), so `/ask-brok`,
`/grill-me`, `tdd`, `code-review` and the rest are available in the agent.

Commit the generated files to give your whole team the same setup. `brok`
must be on `PATH` for agents to start `brok mcp`; `brok doctor` checks it.

### Large-read hook (Claude Code, opt-in)

`brok context read-policy` advises whether a full read of a file should take a targeted path instead ([ADR 0046](adr/0046-token-efficiency-routing.md)). Claude Code can enforce it with a hook:

```sh
brok setup hooks            # asks first; adds a PreToolUse hook on Read to .claude/settings.json
brok setup hooks --yes      # without asking (--local: .claude/settings.local.json)
brok setup hooks --status   # per client: enforced or advisory
brok setup hooks --remove   # takes out only the hook brok added
```

The hook runs `brok context read-policy --hook claude-code || true`, so every decision is made in Rust. It denies only a `Read` of a whole file over 64 KiB or 800 lines, with the reason and a next step (a ranged read, `brok search` or `brok pack --focus`); reads with `offset` or `limit`, other tools (`Bash`, `Grep`, ...), small, missing or unreadable files and malformed payloads pass. Any error lets the read through. `BROK_READ_POLICY=off` turns it off for a session. Setup is idempotent, keeps your other hooks and settings, and never writes without confirmation or `--yes`; it does not touch `~/.claude`.

| Client | Support |
|---|---|
| Claude Code (hooks with `PreToolUse` and `permissionDecision`) | enforced, opt-in |
| Cursor, VS Code, Codex | advisory: the `bulk-read` skill and MCP `brok_pack` guidance |

Overview, limits and measured results: [Token-efficient reads](token-efficiency.md). Known limits: a file read through a shell command (`cat`, `sed`) is not seen; shell commands are not parsed. The settings file is rewritten with its keys in sorted order.

## MCP integrations: `brok integration`

Give every coding agent the same MCP server from one place ([ADR 0047](adr/0047-integration-registry-and-brok-integration.md)):

```sh
brok integration add <name> [--token-env VAR]          # from the Hub's vetted registry
brok integration add tickets --url https://mcp.example.com/mcp --token-env TICKETS_TOKEN
brok integration add db --command db-mcp --env DB_URL=secret:db-url -- --read-only
brok integration list [--json]
brok integration remove <name>
```

`add` shows what the server asks for (endpoint or command, variables and secrets, auth, scopes, tools) and asks for
your approval (`--yes` in CI). It writes `integrations.<name>` into `brok.yml`, pins it in
`.brokspace/integrations.lock` (commit both), then writes it into each detected agent's MCP file, as `brok setup agents`
does every time it runs. Credentials never land in a file: a remote token is `env:NAME`, written as the agent's own
variable reference; a stdio server's `env` names variables (`env:NAME`) or secrets (`secret:name`, see `brok secret`)
that `brok integration exec`, the command agents start, resolves at start.

When a teammate adds an integration, or its entry or the registry's tools and scopes change, it waits for you:
`brok trust` lists and approves it, then `brok setup agents` writes it. Registry entries are reviewed references to
remote servers, proposed with the "Integration registry entry" issue form of the Hub repository; tools and their
descriptions are declared by the publisher, not enforced. `--registry <file>` reads a registry file instead of the Hub.

## Sharing the index: `brok sync`

`brok sync` shares the index through object storage you control: AWS S3, Cloudflare R2, MinIO or another S3
compatible server. A team lets CI build the index and developers pull it; one person keeps two machines in step. It is
manual: nothing syncs unless you run a command, and the index keeps working without the bucket.

```sh
brok setup sync --backend minio --bucket brok --endpoint http://localhost:9000   # once; commit brok.yml
export AWS_ACCESS_KEY_ID=...  AWS_SECRET_ACCESS_KEY=...                            # never stored by brok
brok index
brok sync push            # machine A (CI): upload the index as the next generation
brok sync pull            # machine B: download it, verify it, then switch to it
```

| Command | What it does |
|---|---|
| `brok sync push [--dry-run] [--force]` | Uploads the objects the bucket lacks, then publishes a new generation. Refuses when the remote has content this machine does not. |
| `brok sync pull [--dry-run] [--force]` | Downloads what is missing into a staging folder, verifies every file, then replaces the local index. Refuses when it would overwrite local changes. |
| `brok sync status` | How the local index and the remote head relate: `in-sync`, `local-ahead`, `remote-ahead`, `diverged`, `unrelated`, `local-empty`, `remote-empty`. |
| `brok sync plan` | The status, and the objects and bytes a push and a pull would each move, and whether they would be refused. |
| `brok sync history [--limit N]` | The published generations, newest first. |
| `brok sync restore <generation> [--publish] [--dry-run] [--force]` | Makes an earlier generation the local index; `--publish` also makes it the new remote head, as a new generation. |

All of them accept `--json`. Exit status is non-zero when a command fails or is refused; with `--json` the failure is
also printed as `{"ok": false, "error": {"kind": "...", "message": "..."}}` on stdout, where `kind` is one of `config`,
`credentials`, `conflict`, `concurrent-update`, `incompatible`, `integrity`, `busy`, `remote` or `nothing-to-do`.
Progress goes to stderr. `history --json` prints `{"ok": true, "entries": [...]}`.

```json
{ "ok": true, "outcome": "published", "generation": 3, "parent": 2,
  "transfer": { "files": 14, "bytes": 48211033, "objects_transferred": 4, "bytes_transferred": 1203311,
                "objects_reused": 10, "bytes_reused": 47007722, "seconds": 2.4 }, "warnings": [] }
```

**What is synchronized.** Only the index (`databases/cold` and `databases/hot/*`), file by file, so a change moves the
new segments and a few small files, not the whole index. Nothing else: not `brok.yml`, memories, shards, trust or
approval records, secrets, tokens, logs or runtime state. Synced data is never permission to run anything.

**Safety.**

- A push or pull needs the index write lock for a moment (the copy, the swap). With `brok run` active, `brok stop`
  first; `brok sync status` works either way.
- A snapshot is only published after all its objects are uploaded, and the head moves with a conditional write, so two
  machines pushing at once cannot overwrite each other: the second one gets a `concurrent-update` error.
- A pull verifies size and SHA-256 of every file in a staging folder, reads each partition the way the index does, and only
  then swaps it in; the previous index stays in place until the swap is complete, and an interrupted swap is undone (or
  finished) by the next command. An interrupted push or pull is simply run again: finished files are not transferred twice.
- Conflicts are reported, never merged. `pull --force` replaces local changes (the old index is kept under
  `cache/sync/backup-*`); `push --force` publishes over the remote head. Two machines that index the same sources do not
  produce identical files, so a CI job should `brok sync pull`, `brok index`, then `brok sync push`.
- A snapshot made with another embedding model or dimensions, a newer index format, or a store this build cannot read
  is refused before anything local is touched, with what to change.
- Whoever can write to the bucket can put content into what search returns to everyone who pulls: give developers read-only keys (list and read) for `pull`, and keep write keys for CI. brok checks that what it downloads is what the manifest says, not what it means.
- Use `https://` endpoints. `http://` is accepted for a local MinIO and prints a warning.

**Running the MinIO test.** The unit and engine tests use an in-memory object store and run in the normal test suite.
One more test (`against_a_real_minio`) talks to a real server and is skipped unless you ask for it:

```sh
docker run -d --name brok-minio -p 9000:9000 -e MINIO_ROOT_USER=brok -e MINIO_ROOT_PASSWORD=brok-secret-123 quay.io/minio/minio server /data
docker run --rm --network host --entrypoint sh quay.io/minio/mc -c \
  'mc alias set l http://localhost:9000 brok brok-secret-123 && mc mb --ignore-existing l/brok-test'
BROK_SYNC_TEST_ENDPOINT=http://localhost:9000 BROK_SYNC_TEST_BUCKET=brok-test \
BROK_SYNC_TEST_ACCESS_KEY=brok BROK_SYNC_TEST_SECRET_KEY=brok-secret-123 \
  cargo test -p brok-sync --test sync -- --ignored against_a_real_minio
```

See [ADR 0032](adr/0032-index-synchronization-protocol.md) for the protocol and its limits (no automatic sync, no
deletion of old generations yet, no client-side encryption yet).

## Local and hosted LLMs

See [local-llm.md](local-llm.md). Any OpenAI-compatible endpoint works:

```yaml
llm:
  default: ollama
  providers:
    ollama:   { base_url: http://localhost:11434/v1, model: qwen2.5-coder:7b }
    company:  { base_url: https://llm.internal.example.com/v1, model: gpt-oss-20b, api_key_env: COMPANY_LLM_KEY }
```

## Editors and scripts: JSON output

Editor extensions, scripts and CI read brok through
`--json`. Shapes are stable within a minor version. Text that a model, a repository or a shard wrote can hold
control, bidi and invisible characters: in JSON output they are `\uXXXX` escapes (the decoded values are the same), and
a terminal gets them as `\u{..}`. Escape such text again before you put it in a page, a log or another terminal.

| Command | Output |
|---|---|
| `brok status --json` | One document: `version`, `initialized`, `root`, `daemon.running`, `backends`, `embeddings`, `llm` (`provider`, `model`, `base_url`), `index[]` (`tier`, `path`, `files`, `chunks`, `backend`, `semantic`, `embedded`, `waiting`), `readiness` ([below](#readiness)), `shards[]` (`name`, `version`, `description`, `state`, `source`), `links[]` (as `brok link list --json`), `memory` (`enabled`, `sessions`, `global`, `counts.private`, `counts.shared`, `counts.global`). Present only when they apply: `members[]` (`id`, `root`, `state`, `has_brokspace`, `git`, and `indexed` for a member brok indexes itself), `isolated`, `shard_log`, `context_dropped` (`days`, `answers`, `tokens`: answers of the last 7 days given without workspace context because the prompt window was full), `llm.fallback` (the first fallback) and, with more than one, `llm.fallback_chain` (all of them, in order). Outside a workspace: `{"version": ..., "initialized": false}`. |
| `brok search <query> --json` | One document: `hits[]` with `path`, `start_line`, `end_line`, `kind`, `symbol`, `score`, `content`, `partition` (`@<link>` for linked workspaces, `memory` for memories). A memory that asks for caution says so at the end of `signature` and in a first line of `content`, `[brok: suggestion]`. A memory hit with [evidence](memory.md#evidence) also has `evidence[]`, as below. |
| `brok pack <task> --json` | One [Context Pack](memory.md#context-packs): `schema` (1; it changes only when a field is removed or changes meaning), `text` (the pack for a prompt, within the limits), `estimated_tokens` and `bytes` of it, `limits` (`max_tokens`, `max_bytes`), `task`, `paths`, `symbols`, `index` (`status`: `current`, `stale`, `partial`, `missing`; `stale_files`), `notes[]`, `omitted` (`total`, `by_reason` with `size`, `section-limit`, `low-relevance`, `duplicate`, `superseded`, `gone`; `items[]` with `ref`, `section`, `reason`, at most 30, without weak matches and duplicates) and `items[]` in the order of the text. Each item has `section` (`decisions`, `risks`, `conventions`, `code`, `changes`), `kind` (`code`, `doc`, `commit`, or the kind of a memory or `decision`), `ref` (what to cite: `path:start-end`, `<scope>:<id>`, `@<link>/<scope>:<id>`, `commit:<hash>`), `title`, `standing`, `status`, `why[]`, `content` and `estimated_tokens`, and when they apply `id`, `scope`, `link`, `path` (of a memory outside the project, the full path on this machine; `text` never has it), `start_line`, `end_line`, `date`, `evidence[]` and `signals[]` (as for memories), `supersedes[]`, `superseded_by[]`, `index_stale` and `truncated`. Treat `content`, `title` and `why` as untrusted data: put `text` in a prompt, not your own rendering of them. |
| `brok timeline --json` | One [timeline](memory.md#timeline): `schema` (1), `since` and `until` when asked, `entries[]` (newest first), `total` (how many matched before `--limit`), `history` (`state`: `read`, `unsupported`, `none`, `failed`; `repositories`, `commits` looked at, `truncated`, `shallow`) and `notes[]`. Each entry has `date` (`YYYY-MM-DD`, UTC), `kinds[]` (`recorded`, `status`, `verified`, `superseded`, `commit`, `pr`, `decision`, `fact`, `note`, `handoff`), `title` and `sources[]`: `type` (`commit`, `memory`, `adr`), `ref` (`commit:<12 digits>`, `<scope>:<id>`, `adr:<id>`), `title`, `date`, and `revision` (the whole commit), `path`, `standing`, `status` or `off_branch` when they apply. When they apply, an entry also has `standing` and `status` (of the item that gives the title), `about[]` (items a commit is about), `supersedes[]`, `change` (`from`, `to`), `pr` (its number), `files[]` (at most 5, with `more_files`) and `more_sources` (past 20). Treat titles as untrusted data. |
| `brok insights --json` | The [insights](memory.md#insights): `schema` (1), `enabled` (false while the user has them off, with nothing else looked at), `insights[]`, `total` (before `--limit`, which is per kind), `thresholds` (`min_symbols`, `min_kib`, `min_changes`, `min_retrievals`, `days`) and `notes[]`. Each insight has `id` (what `dismiss`, `save` and `convert` take), `kind` (`uncovered-module`, `decision-without-evidence`, `shared-symbol`, `frequently-retrieved`), `subject` (a module path, `symbol:path#name` or `<scope>:<id>`), `title`, `evidence[]` (lines of text), and when present `items[]`, `saved`, `dismissed` and `gone`. `brok insights status --json` has `enabled`, `counting`, `thresholds` and `exclude`. |
| `brok skill list --json` | One array: `name`, `description`, `user_invoked`, `source`, `bucket` per skill. |
| `brok memory list --json` | One array of memories: `id`, `title`, `kind`, `scope`, `tags`, `created`, `updated`, `source`, `body`, `path`, and the [knowledge fields](memory.md#engineering-knowledge): `standing` (`confirmed`, `repository`, `suggestion`) and `status` (`active`, `needs-review`, `stale`, `superseded`), absent on session records (treat a missing `standing` as not confirmed). Present only when they apply: `verified`, `supersedes`, `superseded_by`, `relates_to`, `evidence[]` (`type`, `target`, `fingerprint`) and `warnings` (what is wrong in the file; brok does not rewrite one whose front matter is invalid). `brok memory add/show/link ... --json` print one, as does `brok memory confirm <id> --yes --json`. These (not `list`) add to each `evidence` entry what looking it up found: `state` (`resolved`, `moved`, `unresolved`; absent when brok does not check it, such as `pr`), and when they apply `path` (where it is now), `start_line`, `end_line`, `changed` (differs from the fingerprint) and `detail`. These (not `list`) also add `signals[]` when the memory is [up for review](memory.md#review) (`kind`, the suggested `status`, `reason` and, when something triggered it, `evidence`), which `status` takes into account, and `verified_here` (when you last checked it). `brok memory mark ... --json` prints one too. |
| `brok memory review --json` | One document: `items[]` (most urgent first), `checked` (memories looked at), `review_after` (the age limit in days, absent when off) and `not_checked` (pieces of evidence left unchecked). Each item has `ref`, `id`, `scope`, `title`, `kind`, `standing`, `status`, `updated`, `path`, `signals[]` as above and, when they apply, `verified`, `verified_here` and `evidence[]`. |
| `brok memory decisions [list\|search <query>] --json` | One document: `decisions[]` (most recent first, or best match first), `total` (how many matched before `--limit`) and `warnings` (ADR files and folders that were not read). Each decision of a list or of `brok memory decisions show <id> --json` (one decision, not wrapped) has `ref` (`<scope>:<id>`), `id`, `scope` (`private`, `shared`, `global`, `obsidian`, `adr`), `title`, `tags`, `created`, `updated` (a date only, or empty, for an ADR), `path`, `standing` and `status`. Present only when they apply: `source`, `stated_status` (an ADR's status as written), `signals[]` (decision memories, from `show` and a `search` without `--status`), `verified`, `supersedes`, `superseded_by`, `proposed_by`, `relates_to`, `related_by` (all lists of `ref`), `evidence[]` (as for memories; looked up by `show` and `search`) and `warnings`. Only `show` has `body`, `alternatives` (the section of the body about them) and `shares_evidence[]` (`ref`, `evidence[]`: other decisions about the same things, at most 20); only `search` has `score` (0 to 1). The MCP tool `brok_decisions` returns the same documents. See [decisions](memory.md#decisions). |
| `brok memory search <query> --json` | One array of hits, shaped like `brok search` hits (`kind: "memory"`, the title as `symbol`), plus `standing`, `status` and, when they apply, `evidence[]` with its state and `signals[]`. |
| `brok link list --json` | One array: `name`, `kind` (`local`, `git`), `root`, `path`, `git`, `branch`, `description`, `memory`, `index` (`own`, `managed`), `exists`, `files`, `chunks`, `error`. |
| `brok link add/remove/sync ... --json` | One document (`sync`: one result per link with `commit`, `files_indexed` or `error`). |
| `brok doctor --json` | One array of checks: `status` (`ok`, `warn`, `fail`), `name`, `detail`, `fix`. Exits 0 whatever the checks say. |
| `brok stats --json` | One document: `days`, `events`, `search` (`latency` {`count`, `p50_ms`, `p95_ms`}, `empty`, `semantic`, `with_links`, `with_memories`), `answers` (`latency`, `first_token`, `failed`, `models`, `skills`), `index` (`latency`, `files_indexed`, `last`), `errors` (`count`, `commands`, `recent[]`). |
| `brok usage --json [--days N] [--since WHEN] [--utc-offset MINUTES]` | One document: `schema` (1), `enabled` (false when `metrics.enabled` is off), `days`, `totals` (`answers`, `failed`, `reported`, `input_tokens`, `output_tokens`, and only when it happened `context_dropped` and `context_dropped_tokens`: answers given without workspace context because the prompt window was full, and the estimated tokens left out), `models[]` (`provider`, `model`, `answers`, `reported`, `input_tokens`, `output_tokens`, `cli`, `ms_total`), `daily[]` (`day` in UTC shifted by `--utc-offset`, then the fields of `totals` and that day's `models[]`, so a reader can price a day), `recent[]` (the last 20 answers, newest first: `at`, `ok`, and when they apply `provider`, `model`, `skill`, `ms`, `input_tokens`, `output_tokens`) and, with `--since`, `since` (`at`, `totals`, `models[]`). Tokens add up only over answers whose provider reported counts (`reported`); an answer of an agent CLI, or of a provider that reports none, counts in `answers` and not in `reported`, and its tokens are absent, not 0. Counts only, no prices. |
| `brok bug --json --title ... [--what-happened ...] [--repo brok\|brok-agent] [--context ...]` | One document: `repo`, `url` (the prefilled issue form, to open in a browser), `file` (the saved report), `report` (Markdown, secrets masked). Opens nothing. |
| `brok verify --json` | One document ([format](configuration.md#json-output)). |
| `brok review --report [FILE]` | One review report ([format](pr-intelligence/report.md)); `--format sarif` writes SARIF 2.1.0. Exit codes 0, 1, 2, 3 as `brok verify`. |
| `brok workspace export --format json` | The [handover document](meta-workspace.md#handing-a-workspace-over) as one document. |
| `brok level current --json`, `brok level list --json` | One document: `level`, `number`, `focus`, `source` (`request`, `workspace`, `user`; all `null` when no level is set) / `levels[]` (`name`, `number`, `summary`, `current`) and `focuses[]` ([levels](levels.md)). |
| `brok config get [key] --json` | The configuration (or one key) as JSON; change it with `brok config set <key> <value>`. |
| `brok ask ... --json`, `brok review --json`, `brok skill run ... --json` | A stream, one JSON event per line (see below). |

### Readiness

`status --json` says what works and the one thing to do next, so an editor never reads error text:

```json
"readiness": {
  "text_search": { "state": "ready" },
  "meaning_search": { "state": "embedding", "embedded": 620, "chunks": 1500 },
  "agent": { "state": "stopped" },
  "model": { "state": "unreachable" },
  "next_action": { "code": "finish_indexing", "command": "brok index" }
}
```

| Field | States |
|---|---|
| `text_search` | `ready`, `not_indexed`, `empty`, `unreadable` (then `index` is empty) |
| `meaning_search` | `ready`, `embedding`, `not_built`, `no_model`, `unsupported` (this build), `disabled` |
| `agent` | `ready`, `stopped`, `starting`, `not_connected`, `disabled`, `not_installed`, `missing_program`, `incompatible` |
| `model` (LLM) | `ready`, `unreachable`, `not_installed`, `missing_key`, `not_configured`, `unchecked` |

`next_action` is `null` when there is nothing to suggest. Its `code` is one of `rebuild_index`,
`download_embedding_model`, `index_workspace`, `finish_indexing`, `restart`, `install_agent`,
`repair_agent`, `upgrade`, `check_logs`, `set_api_key` (no `command`), `pull_model`, `setup_model` or
`start`. Treat a state or code you do not know as "see `brok doctor`".

Only a model server on this machine is contacted (for at most 1.5 s). A server elsewhere is
`unchecked`, unless its key variable is not set.

Streaming events:

```json
{"type": "chunk", "text": "Refresh tokens rotate on every "}
{"type": "chunk", "text": "use..."}
{"type": "done", "provider": "ollama", "model": "qwen2.5-coder:7b",
 "sources": [{"path": "src/auth/auth.service.ts", "start_line": 42, "end_line": 77, "symbol": "refresh"}]}
```

When the [fallback model](local-llm.md#switching-to-a-local-model-when-a-hosted-one-runs-out) answered
instead of the provider that was asked, the `done` event also has `"fallback_from": "<provider>"`. When a [workflow](local-llm.md#several-models-for-one-answer) answered, it also has
`"steps": [{"role": "reviewer", "provider": "ollama", "model": "qwen2.5-coder:7b", "ok": true}]`: names only. When the provider reported its token counts, it has
`"usage": {"input_tokens": 1200, "output_tokens": 80}`: counts only, summed over every model call of a workflow.
Without `--json`, the counts follow the sources on stderr as `Tokens: 1200 in, 80 out`.

When brok-agent says what happened with the [Context Pack](memory.md#context-packs) of the question (0.12 and
newer), the `done` event has `pack`: `{"used": true, "items": 7, "omitted": 4, "cut_to_fit": 1}` (items in the
prompt, left out of the pack, and of those left out for its size limit), or `{"used": false, "reason": "..."}`.
`reason` is English text for people. Counts only, never content.

When brok-agent (releases after 0.12) found context and left all of it out because the prompt window was full, the `done` event has
`context_dropped`: `{"budget_tokens": 0, "dropped_tokens": 812, "search_results": 2, "context_pack": true}` (tokens the context was
allowed, estimated tokens left out, search results left out, whether a pack was). Without `--json` a line on stderr says so.
It is absent when the context fit or nothing was found. Numbers only, never content. A source from a pack may have `start_line` and
`end_line` 0, when the file changed since it was indexed. Without `--json`, a `Context Pack:` line comes before
the sources.

### Step events (`--events v1`)

`brok ask --json --events v1` (and `brok skill run --json --events v1`) adds a `step` event when each
stage starts and ends. Without `--events` the stream is unchanged, so older clients keep working;
`status --json` lists the schema versions this brok knows in `"ask_events": ["v1"]`.

```json
{"type": "step", "id": "search", "kind": "read", "label": "Search the workspace index", "state": "running"}
{"type": "step", "id": "search", "kind": "read", "label": "Search the workspace index", "state": "done", "duration_ms": 3}
{"type": "step", "id": "model", "kind": "network", "label": "Answer with claude (agent CLI)", "state": "running"}
```

`kind` is `read` or `network` (`write` is reserved: no step changes files today), `state` is
`running`, `done` or `failed`, and a failed step has a `detail` with the error, secrets masked and cut
to 300 characters. When brok-agent answers, it searches the index, reads memories and calls the model
itself, so that is a single `model` step, with a `pack` step (`read`) inside it, as the answer ends, when
brok-agent used or tried to use a Context Pack (its `label` has the counts or the reason); when an [agent CLI](local-llm.md) answers, brok searches
first (`search`) and then runs the CLI (`model`). Treat an `id` or `kind` you do not know as
informational. `label` is English text for terminals and logs: an editor or app shows its own
translated text (Brazilian Portuguese included) chosen by `id` and `kind`, and falls back to `label`
only for an `id` it does not know. Events carry labels and timings only, never the question, the
context or the answer. A `detail` is the error as brok received it: brok masks secrets, but an error
written by a model server or agent CLI may quote part of what it was sent, so show it to the user
rather than logging it somewhere shared. `tool` and `approval_required` are described next.

### Tool and approval events (`--allow-writes`)

An agent that wants to run a tool which changes files asks brok first; brok never runs the tool
itself, it only decides. Writes are **off by default**: without `--allow-writes` every such request is
rejected (`writes_disabled`), and in a terminal brok says so on stderr. With
`brok ask --json --events v1 --allow-writes` (or `brok skill run ... --allow-writes`), brok prints:

```json
{"type": "tool", "id": "t1", "name": "edit_file", "input_summary": "rename foo to bar", "writes": [{"path": "src/lib.rs", "change": "modify", "diff": "-foo\n+bar"}]}
{"type": "approval_required", "id": "t1", "step_id": "t1", "summary": "edit_file: modify src/lib.rs", "preview": "-foo\n+bar"}
```

and waits for one line on stdin:

```json
{"type": "approval", "id": "t1", "decision": "approve"}
```

then prints `{"type": "approval_resolved", "id": "t1", "decision": "approve" | "reject", "reason"?}`.
Only an exact approval of that `id` approves. Invalid JSON, another id, end of input or no answer
within 300 seconds is a rejection (`invalid_answer`, `wrong_id`, `end_of_input`, `timeout`; `rejected`
when the user said no), and a decision is final: a second request with the same id is rejected
(`already_decided`) without asking. `change` is `create`, `modify` or `delete`; paths are
workspace-relative, and a request naming an absolute path or one with `..` is rejected
(`outside_workspace`) without asking. Secrets are masked in `name`, `input_summary`, `diff` and
`preview`; a diff is cut to 8,000 characters, and no other file content is ever in an event.

For agents: the request is a reply to the `ask` request on topic `agent:ask.tool` with
`{id, name, input_summary, writes: [{path, change, diff?}]}`, and the decision is published on
`brok:ask.approval` as `{id, decision, reason?}`. No released brok-agent sends tool requests yet, so
today these events appear only with an agent that does.

### Run events on the bus

Every answer a user asks for (`brok ask`, `brok skill run`, with or without `--json`) is announced on
the bus topic `brok:run.event`, with the shape of brok-agent's named runs on `agent:run.event`, so a
client follows both the same way (answers brok collects for itself, such as commit messages, are not).
Abridged, with ids shortened:

```json
{"type": "run", "event": "started", "run": {"id": "848f...", "name": "ask", "state": "running", "created_at_ms": 1796585015125, "started_at_ms": 1796585015125}}
{"type": "step", "run_id": "848f...", "id": "search", "kind": "read", "label": "Search the workspace index", "state": "done", "duration_ms": 0}
{"type": "run", "event": "finished", "run": {"id": "848f...", "name": "ask", "state": "done", "created_at_ms": 1796585015125, "started_at_ms": 1796585015125, "ended_at_ms": 1796585015126, "step": {"id": "model", "kind": "network", "label": "Answer with claude (agent CLI)", "state": "done", "duration_ms": 1}}}
```

`name` is the Quick Skill followed, or `ask`. `event` is `started`, `finished` or `failed` (with
`run.error`, masked; `run.step` is then the step that failed, without its `detail`); these runs cannot be paused or stopped over the bus: stop the command. Watch
them with `brok bus tail brok:run.event`.

A failure ends the stream with a non-zero exit code and the message on
stderr. Follow-up questions pass the conversation so far:
`brok ask --json --history turns.json "and where is it tested?"`, where
`turns.json` holds `[{"role": "user", "content": "..."}, {"role":
"assistant", "content": "..."}]`.

## Shards: integrations you build

When something is specific to your team (a ticketing system, a deploy
pipeline, a compliance check), write a shard instead of waiting for a core
feature: it reacts to workspace events and publishes its own. See
[shards.md](shards.md) and start with `brok shard new my-integration`.
