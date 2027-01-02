# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project
adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.39.3] - 2027-01-02

### Changed

- Bump uuid from 1.29.3 to 1.30.0 (#772)
- Bump async-trait from 0.1.92 to 0.1.95 (#773)
- Bump thiserror from 2.0.21 to 2.0.27 (#774)
- Bump flate2 from 1.1.10 to 1.2.0 (#771)

## [0.39.2] - 2027-01-01

### Changed

- Bump actions/create-github-app-token from 3.4.0 to 3.5.0 (#767)

## [0.39.1] - 2026-12-26

### Changed

- Bump tracing from 0.1.44 to 0.1.45 (#761)
- Bump zip from 9.9.0 to 9.10.1 (#759)
- Bump wasmtime from 36.0.24 to 36.0.25 (#760)
- Bump x509-cert from 0.3.1 to 0.3.2 (#758)

## [0.39.0] - 2026-12-23

### Added

- `brok shard publish --new` creates a package and publishes its first version in one step: the Hub checks everything first (printed in words, `--dry-run` stops there) and nothing is created if a check fails. Name, type, license and description come from `shard.json`; `--type`, `--category` (repeatable) and `--license` override them. The three publishing terms need `--accept-terms` or a yes at each prompt; `--yes` alone does not accept them. `--create` is another name for `--new`.

### Fixed

- `brok shard publish` to a package the Hub does not know yet now says to run it again with `--new` instead of only `not_found`.

### Changed

- Docs: Brokspace Hub is now called a Beta (was Alpha) in the README, glossary, shards guide and ecosystem architecture (brokspace/hub#217).

### Fixed

- Docs: the shards guide linked a private Hub issue; it now links ADR 0041.

## [0.38.1] - 2026-12-22

### Documentation

- crates.io: the README (the `brok-cli` page) uses absolute image and link URLs, so the logo and links work on crates.io; each library crate (`brok-core`, `brok-bus`, `brok-pocket`, `brok-shard`, `brok-skills`, `brok-index`, `brok-sync`) has a short README saying it is an internal building block with no stable API. README lists `brok work` and `brok daemon token`, and the README, getting started and troubleshooting give one Cargo build without local embeddings: `cargo install brok-cli --no-default-features --features ast,wasm`, then `cargo install brok-agent` (#739)

### Fixed

- Docs: `cargo install brok-cli` on glibc older than 2.38 fails to link ONNX Runtime; the install and troubleshooting guides now say what to use instead.

- crates.io publishing: `brok-pocket` is now published, and crates go out in dependency order (`brok-index` needs `brok-pocket`, `brok-shard` and `brok-skills` first). Publishing had failed since 0.36.0.

## [0.38.0] - 2026-12-21

### Added

- An opt-in, read-only HTTP endpoint on `127.0.0.1` for editor plugins that cannot start processes: `runtime.http.enabled` (or `brok run --http-port`) serves `GET /v1/status` and `POST /v1/search` (the JSON of `brok search --json`), with a per-workspace bearer token from `brok daemon token`, no browser origins but `app://obsidian.md`, and size and time limits. `brok status --json` reports the address when it is on (ADR 0050, #728)
- `brok skill export --global` works outside a brok workspace (no `brok init` needed) and exports the built-in skills; without `--global` a workspace is still required (#724)
- A built-in `brokspace` skill that lets Claude Code, Codex, OpenCode and Gemini CLI use the whole `brok` CLI (and brok-agent through `brok ask`, `brok work`, `brok review`): install check, core workflows and safety rules in `SKILL.md`, one reference per area. A test fails when it names a command or flag the CLI does not have (#721)
- `brok skill export --skill <name>` exports only the named skills, and `--dry-run` lists the folders without writing (#721)
- OpenCode and Gemini CLI as agents of `brok skill export`, `brok setup agents` and `brok integration add`: skills in `.opencode/skills/` (`~/.config/opencode/skills/` with `--global`) and `.gemini/skills/`, MCP in `opencode.json` and the project's Gemini `settings.json` (#721)

### Documentation

- README: brok-obsidian is released (shard on the Hub, Obsidian plugin), and the repository table lists brok-pocket and brokspace-skill (#726)

## [0.37.0] - 2026-12-20

### Changed

- The embedding model is now loaded when a text first needs it and freed after 5 minutes without use by default (`balanced`; `fast` loads on demand and keeps it). Commands that need no vector and an idle `brok run` or `brok mcp` use about 230 MB less; the first search after a pause waits about 0.2 s for the model. `embeddings.preload: true` restores loading at start (ADR 0049, #72)

### Added

- Indexing adapts to the machine between batches (`index.adaptive`, on by default): on battery, when memory runs short or other programs keep the CPU busy it uses the limits of the `low` profile, and when memory is nearly gone it pauses briefly and goes on with smaller batches. Linux, macOS and Windows; what a platform cannot report counts as no pressure (#72)
- An end-to-end test of `brok ask --json --events v1 --allow-writes`: a stub agent on the bus asks to run a tool on `agent:ask.tool` and gets the decision back on `brok:ask.approval` (approve, reject, already decided, wrong id, end of input, outside the workspace, writes off) (#690)
- `brok work <task>` hands the planning steps of `/work` (understand, inspect, specify, plan) to a coding agent switched on in brok-agent's `agent-exec.json`, in `plan` mode by default or `--read-only`; the agent changes nothing. `--connector` hands it the read-only tools of installed integrations, and `--providers` lists the providers (brokspace/brok-agent#183)
- `brok integration list --json` now reports `token_env`, the name of the variable a remote token is read from (never its value)
- A `Memory` workflow measures peak memory of indexing a large workspace of many files and partitions, in text and semantic mode, and whether the idle embedding model really leaves memory in a running `brok mcp` (`scripts/measure-index-memory.py`, CI only) (#72)

### Fixed

- `brok --help`, the Hub client docs and ADRs 0033/0034 no longer say the Shard Hub is not live: it is served at https://hub.brokspace.org (#724)
- Adaptive indexing reads the battery state on macOS through IOKit instead of starting `pmset`; the child process could hold the index lock for a moment and make the next open fail (#72)

## [0.36.0] - 2026-12-19

### Changed

- Secret detection is wider: `brok review` and stored or emitted text may now mask and report values that 0.35 let through (temporary AWS keys and high-entropy `*_KEY` / `*Key` assignments). Released as a minor version for that reason (#705)

### Fixed

- Secret detection now catches temporary AWS keys (`ASIA...`) and the other IAM key prefixes, and high-entropy values assigned to names ending in `_KEY` or `Key`; hex digests and UUIDs are still left alone (#705)

## [0.35.1] - 2026-12-19

### Changed

- Bump tar from 0.4.46 to 0.4.47 (#700)
- Bump tracing-subscriber from 0.3.23 to 0.3.24 (#699)
- Bump tree-sitter from 0.27.2 to 0.27.3 in the tree-sitter group (#696)
- Bump tokio from 1.54.1 to 1.54.2 (#698)
- Bump dialoguer from 0.12.0 to 0.12.1 (#697)

## [0.35.0] - 2026-12-19

### Added

- The `brok.yml` template is back to `nomic-embed-text-v1.5`: Qwen3 embeddings ship opt-in in 0.35.0, to be reconsidered as the default after field feedback. Model files stay on upstream Hugging Face, pinned by commit and SHA-256, with no Brokspace mirror (ADR 0048).
- `qwen3-embedding-0.6b` is opt-in: `brok init --model qwen3-embedding-0.6b` chooses it, and new and existing workspaces keep `nomic-embed-text-v1.5` by default (ADR 0048, accepted). Model files are pinned to a Hugging Face commit with size and SHA-256: `brok model download [model]` checks them and removes a partial or mismatching file, and `brok model status` lists every downloaded model with disk use and checksum health ([#681](https://github.com/brokspace/brok/issues/681)).

- `embeddings.model: qwen3-embedding-0.6b` runs Qwen3-Embedding-0.6B (multilingual, code aware) in process: int8 ONNX export pinned to a commit, last-token pooling, 768 Matryoshka dimensions, the code search instruction on queries and none on documents. Existing workspaces keep nomic until they choose otherwise ([#680](https://github.com/brokspace/brok/issues/680)).

- `brok status` and `brok doctor` warn when the index was built with another embedding model or width than `brok.yml` asks for, with `brok index --rebuild` as the fix. Embedding models are now typed profiles; a `brok.yml` without `embeddings.model` keeps meaning `nomic-embed-text-v1.5`, so upgrading brok never re-embeds an index. ADR 0048 makes `qwen3-embedding-0.6b` opt-in ([#679](https://github.com/brokspace/brok/issues/679)).

- `brok ask --json --events v1 --allow-writes` (and `brok skill run`): when the agent asks to run a tool that writes files, brok prints `tool` (`{id, name, input_summary, writes: [{path, change, diff?}]}`) and `approval_required` (`{id, step_id, summary, preview?}`) events and waits for `{"type":"approval","id":...,"decision":"approve"|"reject"}` on stdin, then prints `approval_resolved`. Writes are off by default: without `--allow-writes` every request is rejected. Invalid answers, another id, end of input and 300 seconds without an answer reject; a decision is final; paths must be workspace-relative; secrets are masked and diffs cut to 8,000 characters. brok never runs the tool: the agent asks on `agent:ask.tool` and gets the decision on `brok:ask.approval`. No released brok-agent sends tool requests yet. See [integrations.md](docs/integrations.md#tool-and-approval-events---allow-writes) ([#152](https://github.com/brokspace/brok/issues/152)).
- `brok skill import` and `brok shard new` report a skill description longer than 400 characters (the brok-shard-check limit) as a failed `description` check, with the limit in the message. It is a report, not a block ([#90](https://github.com/brokspace/brok/issues/90)).

### Fixed

- `brok integration add` no longer prints an empty `source:` on its approval screen when the Hub's registry leaves out the entry's repository (older Hubs); the Hub now sends it.

### Documentation

- `docs/offline.md` bundles the default `nomic-embed-text-v1.5` files with their pinned commit and SHA-256 check; the `qwen3-embedding-0.6b` steps move to an opt-in subsection.
- Embedding model comparison (`scripts/embedding-eval/`, docs/benchmarks.md): qwen3 vs nomic Recall@5 0.84 vs 0.69 in English and 0.75 to 0.83 vs 0.33 to 0.58 in Portuguese, Spanish and Chinese, at 81 vs 14 ms per query and 1.2 vs 0.4 GB. README, architecture, configuration and offline install describe qwen3 as opt-in ([#682](https://github.com/brokspace/brok/issues/682)).

- Devin Desktop (formerly Windsurf) and Kiro in the editor lists of `getting-started.md`, `integrations.md`, `publishing.md` and the ecosystem map; `getting-started.md` links the site's guided CLI path and shows `--contexts-only` and `--global` shards ([#683](https://github.com/brokspace/brok/issues/683)).
- Architecture pages in `docs/architecture/` with Mermaid diagrams: the ecosystem map, brok internals, the main flows (init and index, search and packs, `brok ask`, shard install, sync, publish) and the Pocket Context and context engine design ([#663](https://github.com/brokspace/brok/issues/663)).

## [0.34.0] - 2026-12-18

### Added

- Glossary: **Skill pack** (sub-types `workflow` and `bundle`) and **Agent profile** (the `agent` content type and the optional `agents` manifest field of brok-sdk), for the platform concepts epic ([#83](https://github.com/brokspace/brok/issues/83)). Docs only.

- `brok integration add <name>` adds an MCP integration from the Hub's vetted reference registry (`GET /api/v1/integrations/registry`, Hub ADR 0037), or an unlisted one by hand with `--url` or `--command`, after showing what it asks for (endpoint or command, variables and secrets, auth, scopes, tools) and asking for approval (`--yes` in CI). It writes an `integrations` section in `brok.yml`, pins it in `.brokspace/integrations.lock`, and writes it into each coding agent's MCP file through `brok setup agents`, which from now on writes every approved integration. No credential is ever written: tokens are `env:NAME` references the agent expands, and a stdio server's secrets are resolved by `brok integration exec` when the agent starts it. An integration a teammate added or changed waits for `brok trust`. Also `brok integration list` and `remove`. ADR 0047 ([#87](https://github.com/brokspace/brok/issues/87)).

- `brok hub reports off` turns off install reports to the Shard Hub for you, in every workspace, from your user configuration (`on` undoes it, `brok hub reports [--json]` shows the effective setting and what turned it off). It sits next to `hub.report_installs` in `brok.yml` and `BROK_HUB_REPORT_INSTALLS=0`: any off wins ([#600](https://github.com/brokspace/brok/issues/600)).

- `brok shard install --global` (and `update`, `verify`, `remove --global`): one install of skills, agent profiles and tools in `~/.brokspace/shards/` with its own `shards.lock`, seen by every workspace except isolated ones and those with `workspace.global_shards: false`. A workspace shard of the same name wins; `brok shard list` shows the scope (`scope` in `--json`). A global tool starts only in workspaces that approved it (`brok trust`). Shards with Pocket Contexts are refused globally before anything is copied ([#621](https://github.com/brokspace/brok/issues/621)).

- `brok shard new --template rust-minimal` takes least-privilege grants by name: `--read`, `--write`, `--network`, `--process`, `--env`. Broad grants (the whole workspace, paths outside it, program paths, every variable) are refused before anything is written; with no grant the output is byte-identical to before ([#625](https://github.com/brokspace/brok/issues/625)).

- `brok shard install` and `brok shard update` report a verified Hub install to that Hub (package, exact version and client kind, nothing else), best effort and never failing the install, so the Hub can count it (Hub ADR 0025). Not for a Hub named by `hub.url` in `brok.yml`; off with `hub.report_installs: false` or `BROK_HUB_REPORT_INSTALLS=0`. The receipt the Hub returns stays in the local secret store, and `brok shard vote ns/name@X.Y.Z up|down|none` uses it. A one-click install (`--consent-stdio`) reports as `editor` and its `installed` event gains `canVote` ([#600](https://github.com/brokspace/brok/issues/600)).

### Fixed

- `brok restart` after `brok trust` approved the project's `run/` folder stops the brok that was already running, whose runtime files stayed under the Brokspace home, instead of leaving it running (Linux, macOS) or failing to find its token (Windows). `brok stop` finds it in either place, and `brok start` says it is still running with its old settings instead of starting a second one ([#516](https://github.com/brokspace/brok/issues/516)).
- A search no longer returns nothing silently from an Obsidian vault whose approved settings changed in `brok.yml`: `brok search` and `brok memory search` say on stderr that the settings changed since they were approved and that `brok trust` is needed, `brok search --json` and `brok status --json` carry `vault_pending` (`reason`: `settings_changed` or `not_approved`), and `brok status` and `brok doctor` show it. Nothing is approved automatically ([#554](https://github.com/brokspace/brok/issues/554)).

### Documentation

- New guide `docs/token-efficiency.md`: the read policy, focused packs, the large-read hook and the `bulk-read` skill, their limits, when not to use them, how to turn them off, troubleshooting, and the measured `tokens-*` results with their provider and coverage. Worker delegation and `code-write` are documented as not planned, with the measurement that decided it ([#629](https://github.com/brokspace/brok/issues/629)).

- ADRs 0045 (Pocket Context) and 0046 (token-efficiency routing) are Accepted (maintainer decision, 2026-12-18). ADR 0046 gains its data-flow diagram, the baseline scenarios with their quality rubric, and a source map for the token-efficiency issues ([#622](https://github.com/brokspace/brok/issues/622)).

## [0.33.0] - 2026-12-18

### Added

- CI job `graph engine (lean)`: builds brok without default features, indexes the repository and runs `brok pack --engine graph`, failing on an error or an empty pack. Not a required check yet. ADR 0044 records the decision of 2026-12-18: the graph is updated on use, has no symbol-reference edges, and lexical stays the default.

### Changed

- The graph engine lets a Pocket Context item into a pack without a word of the task only when its graph score is at least 0.45 (was 0.15), tuned on `pocket-recall`: same recall of expected items (0.9 synthetic, 0.55 on the brok repository), fewer items of other tasks per pack (4.5 to 4.25, 3.1 to 2.2). `pack-recall` reports that count as `pocket_recall_noise` ([#619](https://github.com/brokspace/brok/issues/619)).

## [0.32.0] - 2026-12-18

### Added

- `brok-bench` `pack-recall` gains a `pocket-recall` case: a curated pocket whose expected items share no word with their tasks, packed with both engines; `pocket_recall_lexical` and `pocket_recall_graph` in `extra` (0.0 and 0.9 on the synthetic repository) ([#619](https://github.com/brokspace/brok/issues/619)).

- `brok setup hooks`: an opt-in Claude Code `PreToolUse` hook on `Read` that denies full reads of files over 64 KiB or 800 lines and points to a ranged read, `brok search` or `brok pack --focus`. The decision is `brok context read-policy --hook claude-code` (new), which fails open on anything it cannot judge. Setup asks first (or `--yes`), is idempotent, keeps other hooks and settings, and is undone by `--remove`; `--status` reports enforced (Claude Code) or advisory (Cursor, VS Code, Codex) per client ([#627](https://github.com/brokspace/brok/issues/627)).

- `brok shard info <name> --json` and `brok shard list --json` (schema 1): name, version, source and each pocket with its `applies_to`, whether it applies to this workspace (`active`) and why (`reasons`, including `pack.pockets.disabled`), and its source files. For the VS Code Context panel ([brokspace/vscode#238](https://github.com/brokspace/vscode/issues/238)).

- The Hub type `context` (Pocket Context, [ADR 0045](docs/adr/0045-pocket-context-format-and-scope.md)) on the client: `brok shard search --type context`; `brok shard info` lists the pockets the Hub reports (names, topics, items, tokens, budget); `brok shard publish` sends `context` for a contexts-only shard and refuses one whose pockets fail `brok pocket check`; the `--consent-stdio` `consent` event gains `pockets` (empty for other shards) with a new golden file; the ADR 0041 install link accepts `type=context`. Types the client does not know are shown as sent ([#615](https://github.com/brokspace/brok/issues/615)).

- brok-bench token scenarios `tokens-large-file`, `tokens-source-test`, `tokens-multi-file`, `tokens-small-file` and `tokens-debug-control`: primary-model input of full reads against reads routed by `brok context read-policy` and `brok pack --focus`, with a fact-coverage score, on a versioned synthetic workspace. Counts are stub estimates marked `estimated`; output and worker tokens that nothing reported are `null`, never 0. A new `kind: "tokens"` and `tokens` object in the report (additive; the field allowlist test pins them); `compare` gates coverage, routed tokens and the route, and the Bench workflow runs them on three platforms. On the fixture, routing saves 87 to 92% of primary input on large reads ([#628](https://github.com/brokspace/brok/issues/628)).

- The Hub type `context` (Pocket Context, [ADR 0045](docs/adr/0045-pocket-context-format-and-scope.md)) on the client: `brok shard search --type context`; `brok shard info` lists the pockets the Hub reports (names, topics, items, tokens, budget); `brok shard publish` sends `context` for a contexts-only shard and refuses one whose pockets fail `brok pocket check`; the `--consent-stdio` `consent` event gains `pockets` (empty for other shards) with a new golden file; the ADR 0041 install link accepts `type=context`. Types the client does not know are shown as sent ([#615](https://github.com/brokspace/brok/issues/615)).
- With the graph engine (`--engine graph`), Pocket Context items become nodes of the pack's graph: an item reaches the "Pocket contexts" section through the files its `relates_to.paths` match among the files the walk ranked, the definitions its `relates_to.symbols` name, and one hop along `relates_to.items`, even with no word in common with the task. It says why (`relates to src/orders/create.ts`, `relates to symbol createOrder`, `relates to item <id>`). Items are ranked `lambda * lexical + (1 - lambda) * graph`; pocket budgets, section limits and `applies_to` are unchanged, so an inactive pocket never enters. The lexical engine and its packs are untouched (golden test) ([#619](https://github.com/brokspace/brok/issues/619), [ADR 0044](docs/adr/0044-context-engine-for-packs.md)).

- The `train-pocket` skill (user-invoked, `/train-pocket <topic>`): curate a Pocket Context from what the workspace knows (decisions, pack, search, timeline), generalised (no hostnames, people, repository paths or secrets) and cut to its token budget, then `brok pocket check`, `build` and `preview`. Installing and publishing stay the user's action. Listed in the engineering README and `ask-brok` ([#620](https://github.com/brokspace/brok/issues/620), [ADR 0045](docs/adr/0045-pocket-context-format-and-scope.md)).

- Search finds Pocket Context items: `brok search`, `brok memory search`, `brok_search` and `brok_memory_search` return the items of the installed pockets that apply, after the memories and never scored above them, marked `pocket <shard>/<pocket>@<version>` and `suggestion` (`--json` adds `scope: "pocket"` and `pocket`). They are read only: `brok memory confirm` and `forget` refuse them and `brok_memory_save` cannot supersede one, with a hint to copy it with `brok memory add`. A new brok-bench scenario `pack-pockets` measures `brok pack` with 0 and 10 installed pockets ([#616](https://github.com/brokspace/brok/issues/616), [ADR 0045](docs/adr/0045-pocket-context-format-and-scope.md)).

- The `bulk-read` skill (model-invoked): answer questions about large files or many files with `brok pack --focus` and cited excerpts instead of reading them whole, with when not to (edits, small files, decisions where a missed line matters) and how to check staleness. Listed in the engineering README, `ask-brok` and `brok-context` ([#626](https://github.com/brokspace/brok/issues/626)).

- `brok pack --focus` (and `focus` in `brok_pack`): local bulk-read of the given files, folders and symbols without a model. Only their code goes in, up to 12 excerpts of a file (40 in all) of up to 200 lines each, cited as `path:start-end`; decisions, conventions, recent changes and linked workspaces are left out. Limits, marks, index staleness, secret masking and credential rules are those of every pack, and it is deterministic. With `pack.engine: graph`, linked files (tests, imports) can join. Without `--focus` the pack is unchanged ([#624](https://github.com/brokspace/brok/issues/624)).

- Context shards: `brok shard install` installs shards that declare `contexts` (Pocket Contexts, [ADR 0045](docs/adr/0045-pocket-context-format-and-scope.md)) from a folder, git or the Hub, into the workspace only. Every pocket is checked with `brok-pocket` before consent and before anything is written; a pocket over a limit (the message names the file and the limit), a shipped `pocket.json` that is not the model rebuilt from its sources (named by pocket) or a link refuses the install. The consent lists the pockets; `shards.lock` records them under `contexts` (additive, the lock version is unchanged); `brok shard list`, `info` and `verify` show and re-check them. `brok shard new --contexts-only` (template `contexts`) scaffolds one. Shards without `contexts` install exactly as before. brok now builds on brok-sdk 0.8 ([#613](https://github.com/brokspace/brok/issues/613)).

- An opt-in graph engine for Context Packs: `brok pack --engine graph`, `engine` in `brok_pack`, or `pack.engine: graph` in `brok.yml`. It starts from the files the words and names of the task found and walks a file graph of the workspace (imports, code and test pairs, files changed together in the last 5000 local commits), with files changed often lately counted more, using the constants tuned with brok-context-lab (listed under `engine` in `--json`). Added files say why they are there. What the graph is built from is kept in `pack-graph.json` and updated from new commits and changed files only. The default stays `lexical`, whose packs are byte-identical to before (pinned by a golden test). `brok-bench` pack-recall gains `--recall-history`, which gives the workspace its history up to the split, to compare engines ([#618](https://github.com/brokspace/brok/issues/618), [ADR 0044](docs/adr/0044-context-engine-for-packs.md)).
- Context Packs get a "Pocket contexts" section with the matching items of the Pocket Contexts installed in the workspace whose `applies_to` matches it ([#616](https://github.com/brokspace/brok/issues/616), [ADR 0045](docs/adr/0045-pocket-context-format-and-scope.md)). Each pocket stays within its `budget_tokens`, the section within a quarter of the pack and 8 items (4 when you have matching decisions), after every other section. Items read as `suggestion`, are marked `pocket <shard>/<pocket>@<version>` and never supersede anything. Only pockets recorded in `shards.lock` are read, compiled again from their installed sources; one changed since install is left out with a note. `--json` adds `pocket` to those items and `pockets: [{shard, pocket, version, digest, items_used, items_left_out}]`; `PACK_SCHEMA` is unchanged. `pack.pockets.disabled` in `brok.yml` turns one off. With no pocket installed, packs are byte-identical (golden test).

- `brok context read-policy` tells a coding agent whether to read a file in full or take a targeted read, `brok search` or a Context Pack instead: `allow`, `suggest_targeted_read` or `suggest_bulk_read`, with a reason code, the reason in words and a next step (`--json`, schema 1; the request as flags or as JSON on standard input with `--stdin`). It reads metadata only (size, line count, file type, requested range), sends nothing and writes nothing. Reads with an offset or a limit, `--mode edit` reads and files within 64 KiB and 800 lines are allowed; the thresholds are `--max-bytes` and `--max-lines`, and `BROK_READ_POLICY=off` turns it off. Missing or unreadable paths, directories, paths that resolve (also through a symlink) outside the workspace and malformed input fail open as `allow`. Advisory only: no hook enforces it yet ([#623](https://github.com/brokspace/brok/issues/623), [ADR 0046](docs/adr/0046-token-efficiency-routing.md)).

- `brok shard new --template <id>` and `brok shard templates [--json]`: versioned, deterministic templates for new shards. `rust` (the default, cloned from brok-shard-template) and `skills` (same as `--skills-only`) are what `brok shard new` already wrote, kept byte-identical by golden tests. The new `rust-minimal` is rendered offline from named slots only (`--description`, `--subscribe`, `--publish`): one handler, a typed payload per published topic, tests, `brok-sdk` 0.6, and no filesystem, network or process permission. `--dry-run` previews its files ([#625](https://github.com/brokspace/brok/issues/625)).

### Fixed

- The `brok shard new` golden tests compare `shard.json` by value, so they also pass with the `lancedb` feature, which orders JSON keys as written ([#625](https://github.com/brokspace/brok/issues/625)).
- Pocket Context, format and authoring tools: a new pure-Rust crate `brok-pocket` and `brok pocket new | check | build | preview` ([#614](https://github.com/brokspace/brok/issues/614), [ADR 0045](docs/adr/0045-pocket-context-format-and-scope.md)). `check` reports every problem at once with a stable code (`--json`); `build` compiles each pocket into a deterministic `pocket.json` (schema 1: items with estimated tokens, BM25 terms, links, the `tree-v1` digest of the sources; `\r\n` sources give the same bytes) and writes nothing when a problem is found; `preview` ranks the items for a task and says whether `applies_to` matches the workspace, reading the index manifest only, and says when there is no index. The limits that keep a pocket curated (4 KiB `POCKET.md`, 8 KiB items with at most 1500 characters of body, 50 items, 64 KiB of sources, `budget_tokens` 1200 by default and at most 4000, 10 pockets per shard, closed kinds, no `brok_` keys, no links that leave the pocket, no secret-like strings) are pinned by shared test vectors in `crates/brok-pocket/tests/vectors/` for brok-shard-check and the Hub. Guide: [docs/pocket-context.md](docs/pocket-context.md). Installing and reading pockets come later (#612); no existing command changes.

## [0.31.0] - 2026-12-17

### Added

- Proposed ADRs for the next retrieval and token work, docs only: [0044](docs/adr/0044-context-engine-for-packs.md) an opt-in context engine for Context Packs ([#618](https://github.com/brokspace/brok/issues/618)), [0045](docs/adr/0045-pocket-context-format-and-scope.md) the Pocket Context format and workspace scope ([#614](https://github.com/brokspace/brok/issues/614)), and [0046](docs/adr/0046-token-efficiency-routing.md) token-efficiency routing: local retrieval first, an optional worker second, and usage a provider does not report recorded as `null`, never 0 ([#622](https://github.com/brokspace/brok/issues/622)). Nothing changes in behaviour.

- `brok-bench` has a `pack-recall` scenario, the first of kind `quality`: it reads a repository at a split commit from git objects, indexes that snapshot, runs `brok pack --json` for each later commit and scores the packed code files against the files the commit changed (Recall@5/10/20, Precision@10, MRR, nDCG@10, Hit@10, estimated pack tokens). Reports gain an additive `kind` and a counts-only `quality` object (pinned by the field test), `compare` fails on any score drop, and a stub provider estimates token usage without a model. CI runs it on a deterministic synthetic history on Linux, macOS and Windows against `crates/brok-bench/baselines/pack-recall.json`; `--recall-repo` runs it by hand on a real repository. `brok pack` is unchanged ([#617](https://github.com/brokspace/brok/issues/617), part of [#628](https://github.com/brokspace/brok/issues/628)).
- `brok shard submit <github-repository-url>` (alias `brok hub submit`) lists a public GitHub repository on the Hub as a Community package with no account: it checks the address locally (only `https://github.com/<owner>/<repository>`, as strict as the Hub), sends it anonymously to `POST /community/submissions`, and prints the public status page (`<hub>/publish/status/<id>`), the state, the reason code in words and the Hub's exact next step. `--wait` polls with a growing pause until the Hub is done (`--timeout`, default 300 s; Ctrl-C stops waiting, not the submission), `--json` prints the record (schema 1), `--dry-run` only validates the address and prints what would be sent, and `--hub` picks the Hub. It never reads, sends, prints or logs `BROK_HUB_TOKEN` or a stored token and adds no `Authorization` header; a Hub that answers `404` (the feature is off there) gets a message that points to `brok shard publish`. `brok hub status` now says whether the Hub takes community submissions (`Community:` line, `community_submissions` in `--json`) ([#607](https://github.com/brokspace/brok/issues/607), [ADR 0043](docs/adr/0043-community-submission-from-the-cli.md), part of brokspace/hub#90). Needs a Hub with community submissions switched on.

### Changed

- `brok shard publish` is unchanged for signed-in publishers, but its help, its dry run, its error without a token and [shards.md](docs/shards.md#publishing) now say when an account is required (a token with the `publish` scope, for publishing as your publisher or from a source other than a GitHub release) and point community authors to `brok shard submit`. The signing-in section says tokens are for publishing, not for browsing, installing or submitting ([#607](https://github.com/brokspace/brok/issues/607)).

### Fixed

- `brok shard publish` no longer sends `"meta": {"permissions": null}` for a shard that declares no permissions (a skills-only shard): the key is left out, which the Hub accepts, instead of being refused with `400 Invalid request` ([#610](https://github.com/brokspace/brok/issues/610)).

## [0.30.0] - 2026-12-15

### Added

- `brok shard install namespace/name@X.Y.Z --allow-quarantined` (and `brok hub add`): the one opt-in for a package or version the Hub lists as quarantined (its moderators are reviewing it), which brok refused with no way forward. It opens the quarantine and nothing else: a blocked version, a suspended or delisted package and a `deny` for any other reason stay refused, and a `warn` that is left still needs `--allow-unverified`. In a terminal brok shows the warning and asks you to type the package name; without a terminal `--yes --allow-quarantined` (both written out) is the explicit form, and `--yes` alone never installs a quarantined package. It is a usage error with `--consent-stdio`, `brok shard update` never installs a quarantined version, and a one-click link cannot carry it. `shards.lock` records `quarantined_acknowledged` (UTC time) while the verdict stays `deny`; `brok shard info` and `brok shard verify` say so, and `verify --online` reports a problem while the Hub still lists the version as quarantined. The refusal now says what quarantine means, how to go on and where to read ([#598](https://github.com/brokspace/brok/issues/598), [ADR 0042](docs/adr/0042-quarantined-packages-need-an-explicit-acknowledgement.md), counterpart of brokspace/hub#74). Needs a release of brok to be available; an older brok answers the flag with a usage error and installs nothing.

### Changed

- A quarantined version that also has a `warn` is now one guided confirmation in a terminal: `brok shard install ns/name@X.Y.Z --allow-quarantined` prints the quarantine explanation and the warnings together and asks you once to type `namespace/name`, and that answer acknowledges the quarantine and the listed `warn` reasons (no second `--allow-unverified` to discover). It never covers another `deny` reason, a blocked, suspended or delisted version, or the `warn` of a package that is not quarantined. `shards.lock` records both (`quarantined_acknowledged` and `accepted_unverified`), and `info` and `verify` say so. With `--yes` both flags stay explicit, and a refusal now says the next step in plain words and ends with the one copy-pasteable command line that has exactly the flags it needs, for example `brok shard install acme/tool@1.0.0 --yes --allow-quarantined --allow-unverified`. The editor protocol (`--consent-stdio`) and one-click links still cannot carry the acknowledgement ([#602](https://github.com/brokspace/brok/issues/602), amends [ADR 0042](docs/adr/0042-quarantined-packages-need-an-explicit-acknowledgement.md)).

## [0.29.0] - 2026-12-14

### Added

- `brok shard install <source> --consent-stdio`: the consent step talks to the calling program instead of a terminal, so an editor can show the verdict, permissions, evidence, digests and publisher and install without `--yes`. stdout carries only events, one JSON object per line (`start`, `progress`, one `consent`, then `installed` or `error`), and the answer is one `decision` line on stdin; anything but an exact approval (invalid JSON, a wrong id, `approve: false`, a second line, end of input, no reply in 600 seconds) declines and installs nothing. A `warn` verdict and a widening of the permissions are asked for in the answer (`needs`), not refused up front; `deny`, moderation, a digest mismatch and the other refusals end in an `error` event with a stable code and no `consent`. A Hub address that comes from `hub.url` in `brok.yml` is refused with `hub_not_default` before any request. Not with `--yes`, `--force`, `--allow-unverified`, `--allow-build` or `--accept-permission-changes` (usage error, exit 2, no events). Golden event files are in `crates/brok-cli/tests/fixtures/consent-stdio/` ([#584](https://github.com/brokspace/brok/issues/584), [ADR 0041](docs/adr/0041-one-click-install-deep-link-and-editor-consent.md)).
- The install report and `brok shard info` always say whether the Hub lists the publisher as verified, trusted and official (a field the Hub leaves out is "not"), for packages from GitHub releases as well as from other registries, and the report says when it is the first package of that namespace installed from the Hub in the workspace. It shows state and changes no rule ([#583](https://github.com/brokspace/brok/issues/583), [ADR 0041](docs/adr/0041-one-click-install-deep-link-and-editor-consent.md)).
- `brok shard install namespace/name@X.Y.Z --expect-digest sha256:<hex>` (and `brok hub add`) installs only if the Hub's version digest for that version is the pinned one, checked before the download and again at the second lookup; the report says `pinned` and the activity log records it. A git or path source, no version, `@latest` or a digest that is not `sha256:` and 64 lower case hex digits is a usage error with exit code 2 ([#582](https://github.com/brokspace/brok/issues/582), [ADR 0041](docs/adr/0041-one-click-install-deep-link-and-editor-consent.md)).

### Fixed

- The golden event files of `--consent-stdio` are compared as values, not as text, so the lancedb build (which keeps the order of JSON keys) passes the same tests ([#594](https://github.com/brokspace/brok/issues/594)).

### Changed

- [shards.md](docs/shards.md#one-click-install-the-editor-protocol---consent-stdio) documents the editor protocol of `brok shard install --consent-stdio` (schema 1: streams, events, fields, the answer, error codes, exit codes and a transcript), what a link may and may not carry, and what a digest pin does and does not prove; [enterprise-boundary.md](docs/enterprise-boundary.md) lists the protocol among the public contracts with its versioning rule, and ADR 0041 records where the implementation settled open points. The Hub's button and the extension's handler are described as not shipped ([#585](https://github.com/brokspace/brok/issues/585)).
- [ADR 0041](docs/adr/0041-one-click-install-deep-link-and-editor-consent.md) is Accepted (maintainer decision of 2026-12-14; not implemented yet, [#587](https://github.com/brokspace/brok/issues/587)): unknown link keys are rejected, the Desktop deep link adopts the `brokspace://install?v=1&...` format ([#390](https://github.com/brokspace/brok/issues/390)), and a link-driven install (`--consent-stdio`) is refused with the error code `hub_not_default` when the Hub address comes from `hub.url` in `brok.yml`. It records the contract of one-click install from the Hub: the `brokspace://install?v=1&package=...&version=...&digest=sha256:...` deep link and the `vscode://brokspace.brokspace/install?...` form for the VS Code extension (strict parsing, what a link never carries, no `latest`), the consent rules, and the editor consent protocol for brok (`--expect-digest`, `--consent-stdio` with NDJSON events). No behavior changes ([#580](https://github.com/brokspace/brok/issues/580)).
- Documentation states the Brokspace Hub concept ([#577](https://github.com/brokspace/brok/issues/577)): [shards.md](docs/shards.md#brokspace-hub) says what the Hub is (two areas, Shards and Integrations, the types Agent Skills, Agent Profile, Agent Tools, Pocket Context as coming soon and Connectors, the 18 categories), that browsing and installing need no login (only publishing does), and that the Hub is an Alpha version with no stability promise yet; it no longer says the Hub is not live. The README, the glossary, the configuration reference and the enterprise boundary page use "Brokspace Hub" instead of "Shard Hub" (ADR titles and text are unchanged). One-click install is described as planned, not available.

## [0.28.1] - 2026-12-13

### Changed

- Bump serde from 1.0.229 to 1.0.230 (#573)
- Bump getrandom from 0.4.3 to 0.4.4 (#572)
- Bump base64 from 0.22.1 to 0.23.1 (#574)
- Bump process-wrap from 11.0.0 to 11.1.0 (#571)
- Bump serde_json from 1.0.154 to 1.0.157 (#570)
- Load a vector graph without copying its links three times (#568)

## [0.28.0] - 2026-12-12

### Changed

- Loading a vector graph (`seg-*.ann`) no longer holds three copies of its links at once: the file is mapped instead of read whole and each link is parsed once into the graph. A graph search of 400 000 chunks needs 95 MB of heap instead of 123 MB, measured by the ANN benchmark. Results, files and formats are unchanged ([#563](https://github.com/brokspace/brok/issues/563)).
- The ANN benchmark splits the search peak into heap and mapped file memory, and [benchmarks.md](docs/benchmarks.md#where-the-search-memory-goes) says where the 754 MB of a 400 000 chunk graph search goes: 123 MB of heap and 630 MB of memory-mapped vector file that one query maps almost entirely ([#563](https://github.com/brokspace/brok/issues/563)).
- [benchmarks.md](docs/benchmarks.md#approximate-vector-index) now has the 400 000 chunk results of the ANN benchmark: search p50 1.0 ms (LanceDB 6.2 ms) and recall@10 99.6%, but a search peak of 766 MB against 130 MB for LanceDB, so the memory criterion of [#367](https://github.com/brokspace/brok/issues/367) is not met; [#563](https://github.com/brokspace/brok/issues/563) tracks it.
- Code owners: `.github/CODEOWNERS` now lists the `@brokspace/maintainers` team next to `@paulowdev`, with explicit rules for the sensitive paths. Advisory only: no ruleset requires code owner review ([brokspace/brok#557](https://github.com/brokspace/brok/issues/557)).

### Added

- `brok shard versions namespace/name [--json]` lists the versions of a Hub package, newest first, and `brok hub search | info | install | add | update | verify | publish | versions` are documented aliases of the `brok shard` commands (same flags, output and exit codes; `add` is `install`). `brok shard` stays the canonical name.
- `brok hub login | logout | whoami | status` (each with `--json`): sign in to the Shard Hub with an access token created on the Hub's Access tokens page (scopes `read`, `publish`). The token is read from a hidden prompt, from standard input (`--with-token`) or from a named variable (`--token-env NAME`), never from an argument, checked with the Hub before it is stored, and kept in the OS keyring or the encrypted file of `brok secret`, one entry per Hub, never in `brok.yml`. `brok shard publish` uses it (`BROK_HUB_TOKEN` still works and wins). New `hub.url` in `brok.yml`; a Hub named there never receives `BROK_HUB_TOKEN`. Requests that carry a token follow no redirect. See [the Shard Hub](docs/shards.md#signing-in-brok-hub) and [ADR 0040](docs/adr/0040-hub-access-tokens-in-the-keyring.md).
- Optional vector server (Qdrant) for very large workspaces, off by default: `index.store: qdrant` plus `brok store connect <url> [--api-key-env NAME]` keeps a search copy of the vectors on a server you run, while the built-in store stays complete and is searched whenever the server cannot answer. Nothing is sent unless **both** are set. The server and the name of the key variable are kept in your user configuration per workspace, never in `brok.yml`, so a repository cannot choose where vectors go; the key is only ever the name of an environment variable, HTTPS is required except on this machine, redirects are never followed. Only vectors, opaque ids and a partition tag leave the machine, never text, paths, symbols or chunk ids (not anonymous: see the docs). `brok store status|test|sync|purge|disconnect`, a `vector server` check in `brok doctor`, and a `store` object in `brok status --json` (setting, server, points acknowledged, large-index warning; it never contacts the server, `brok store status --json` adds its health). Switching stores rebuilds and deletes nothing. See [vector-server.md](docs/vector-server.md) and [ADR 0026](docs/adr/0026-optional-qdrant-backend.md) ([#368](https://github.com/brokspace/brok/issues/368)).

## [0.27.0] - 2026-12-11

### Added

- When brok-agent found context and had to leave all of it out because the prompt window was full (long system prompt, skill, question or history with `context.max_input_tokens` set), brok now says so: `brok ask` prints a line on stderr, the `done` event of `--json` has `context_dropped` (numbers only), the `answer` metrics event records it, `brok usage` counts the answers without context and the tokens left out (`totals.context_dropped`, only present when it happened), and `brok status` shows it for the last 7 days (also `context_dropped` in `--json`, only when it applies). Nothing changes for an agent that does not send it. See [troubleshooting](docs/troubleshooting.md#metrics) ([#548](https://github.com/brokspace/brok/issues/548), brokspace/brok-agent#165).
- `brok shard install namespace/name` reads a `.zip` artifact (a wheel, a JAR) besides a `.tar.gz`, under the same rules: only plain files and folders, no links, devices, encrypted entries, repeated or case-colliding names, absolute or escaping paths, only the stored and deflate methods, a local header that matches the central directory, entries that share bytes refused, and the size and file count limits checked against the bytes that come out. The new `zip` dependency has no default features (deflate through the `flate2` brok already ships). brokspace/brok#95.
- Opt-in OpenTelemetry export of `brok run` (`runtime.telemetry.otlp`: `enabled`, `endpoint`, `signals`, `interval_seconds`, `headers_env`), **off by default**: nothing is sent, no variable is added and no log field changes unless `enabled: true` with a valid endpoint (`https`, or this machine; no credentials in the URL; no redirects). It posts OTLP over HTTP with JSON to `/v1/metrics` and `/v1/traces` with a small encoder on the `reqwest` brok already has, so there is no new dependency and no OpenTelemetry SDK ([ADR 0039](docs/adr/0039-opt-in-otlp-export-without-the-opentelemetry-sdk.md)). Metrics: a heartbeat, uptime, shards running, event-bus counters (published, delivered, dropped, denied, connections: counts, never events), runs by outcome, run time and, where measured, CPU and peak memory; traces: one span per shard run. A test checks that every word of the documents is on a closed list even when a shard's event holds output, prompts or paths. While it is on, each shard run gets a W3C trace context: the shard is started with `TRACEPARENT`, and brok's log lines and the activity log carry `trace_id`. A token goes in a variable named by `headers_env`, never in `brok.yml`. See [shards.md](docs/shards.md#sending-it-to-an-opentelemetry-collector-opt-in) ([#96](https://github.com/brokspace/brok/issues/96)).
- Packages from a registry other than GitHub Releases (npm, crates.io, PyPI, Maven Central, Go) are installed only when the Hub lists the publisher as verified and trusted: `brok shard install` refuses before downloading, naming what the Hub says. `--allow-unverified` does not lower this rule; the only opt-out is the explicit `hub.allow_unverified_publishers: [namespace]` in `brok.yml`, shown as a warning before you approve, recorded in `shards.lock` (`publisher`) and printed by `brok shard info`. A Hub answer without `publisher` counts as neither. `brok shard publish --source` also accepts `crates:`, `pypi:`, `maven:` and `go:`. [ADR 0038](docs/adr/0038-third-party-registries-need-verified-and-trusted-publishers.md), brokspace/brok#95.
- `brok shard search | info | install | update | verify | publish` for the Shard Hub, and `brok shard install namespace/name[@version]`. **The Hub service is not live yet**: the default address (`https://hub.brokspace.org/api/v1`) does not answer until it is; `--hub <url>` or `BROK_HUB_URL` points brok at another one, and installing from git or a folder is unchanged. An install refuses a quarantined, suspended, delisted or blocked package or version and a `deny` verdict before downloading anything (`warn` needs `--allow-unverified`), downloads the listed artifact without sending your token, refuses it unless its SHA-256 is the listed one, reads it as a `.tar.gz` of plain files only (no links, no paths outside the folder, size limits), computes its tree hash, shows the permissions with the verdict, the evidence and what the system enforces before asking, never runs `postinstall` or package scripts, and does not run a `build` command without `--allow-build`. An update that asks for more permissions than the version you approved is not approved by `--yes` (`--accept-permission-changes`). `brok shard verify [--online]` checks files, tree hash and approved permissions against `shards.lock`. `publish` sends the Hub the source of your artifact (`BROK_HUB_TOKEN`, `--dry-run` sends nothing). `shards.lock` records the Hub, digests, tree hashes, the permissions you read, `enforced`, `not_enforced`, `unsupported` or `declared` for the sandbox, and the verdict; the lock is `version: 2` only while a Hub record exists, and older versions refuse it instead of dropping the records. See [shards.md](docs/shards.md#the-shard-hub) and [ADR 0033](docs/adr/0033-shard-hub-client-and-lock-version-2.md) ([#86](https://github.com/brokspace/brok/issues/86)).
- `brok shard metrics [--days N] [--json]` shows what shards used while `brok run` supervised them. The supervisor now records one `shard-run` event per run in the local metrics (shard name and version, how it ended, exit code, restart number, run time and, on Linux, peak memory, CPU time and threads read from `/proc` every 5 seconds; on macOS and Windows those are `not measured`, never zero). Events hold names and numbers only, never output, messages, files, prompts or variables (a test enforces the field list), nothing leaves the machine, and `metrics.enabled: false` records nothing. Resource limits are not done yet; the OpenTelemetry export is a separate opt-in (above). See [shards.md](docs/shards.md#what-a-shard-uses-brok-shard-metrics) and [ADR 0035](docs/adr/0035-local-first-shard-run-metrics.md) ([#96](https://github.com/brokspace/brok/issues/96)).
- Documented, for macOS and Windows, why shard permissions stay `unsupported` (declared and shown for consent, never enforced): what Seatbelt, App Sandbox, AppContainer and Job Objects could and could not do, from their documentation and not from experiments on those systems, and what a future sandbox must prove (off by default, a test on that system's runner, the existing status words, a record in `shards.lock`). No behavior changes. See [shards.md](docs/shards.md#os-sandbox-linux) and [ADR 0037](docs/adr/0037-macos-and-windows-stay-unsupported-for-now.md) ([#97](https://github.com/brokspace/brok/issues/97)).
- [The enterprise boundary](docs/enterprise-boundary.md): the list of public contracts that private modules (SSO, organization policy, private registries, audit export, air-gapped deployments) may rely on, the extension points that exist today, what stays private, and a versioning and deprecation policy (additive changes any time; a breaking change keeps the old version for two minor releases and 90 days). A sample consumer test (`crates/brok-cli/tests/enterprise_contract.rs`) uses only the binary and the documented outputs. Documentation and a test only: no behavior changes and no private code. See [ADR 0036](docs/adr/0036-enterprise-boundary-contracts-and-deprecation.md) ([#100](https://github.com/brokspace/brok/issues/100)).
- `brok shard install` and `update` can verify the signature and provenance of a Hub artifact themselves, opt-in: `--attestation FILE` (a Sigstore bundle), `--verify-attestation` (reads the attestations from GitHub's public API, the only network read, off unless given), `--require-attestation` (refuse unless one verified), `--trusted-root FILE` and `--attestation-repository owner/repo`. Verification is offline against a pinned trust root (Sigstore public-good, compiled in): certificate chain, transparency log entry and inclusion proof, DSSE signature, artifact digest, repository and commit, SLSA provenance. brok also applies the public `hub-policy` ruleset to the Hub's evidence and refuses a verdict it would deny that the Hub allowed. `shards.lock` records the source commit, checker version and result, the `brok` range and the version that installed it, the attestation result and the locally reproduced verdict (still `version: 2` only with a Hub record). Pure Rust, 26 new crates, no C toolchain. See [shards.md](docs/shards.md#the-shard-hub) and [ADR 0034](docs/adr/0034-local-verification-of-hub-attestations.md) ([#94](https://github.com/brokspace/brok/issues/94), [#86](https://github.com/brokspace/brok/issues/86)).
- `brok usage` (and `--json`, schema 1) adds up the tokens the model providers reported for answers: totals, per model, per day (`--utc-offset` for the reader's own days), the latest answers and, with `--since`, a session. The `answer` metrics event now carries `input_tokens` and `output_tokens` when the provider reported them, and `cli` when an agent CLI answered. An answer without counts (an agent CLI, a provider that reports none, an older brok) is counted as an answer and adds no tokens, so a reader can say "not reported" instead of showing zero. Counts only: no question, answer or path is recorded, nothing leaves the machine, and `metrics.enabled: false` records nothing. No prices: brok does not claim a cost. `brok stats --json` is unchanged ([#521](https://github.com/brokspace/brok/issues/521)).
- Resource profiles for indexing: `runtime.resource_profile` is `low`, `balanced` (the default, exactly the behaviour of before) or `fast`. A profile sets how many files are chunked at once, how many file bytes are in flight (a batch ends before the file that would pass the budget, and a file larger than the whole budget is indexed alone), the batch and group sizes, the threads of the embedding model, and whether the model is loaded only when a text needs it and freed after a time without use. New optional keys win over the profile: `index.max_parallel_files` (`auto` or a number), `index.max_inflight_bytes`, `embeddings.threads` and `embeddings.unload_after_secs`; `embeddings.batch_size` is now optional too. Indexing gives the same chunks, ids and search results with every profile and no file format changes. `brok status` and `brok doctor` show the profile in use. See [configuration.md](docs/configuration.md#runtime), [ADR 0029](docs/adr/0028-resource-profiles.md) and [benchmarks.md](docs/benchmarks.md#resource-profiles) ([#72](https://github.com/brokspace/brok/issues/72)).
- `scripts/measure-index-rss.sh` measures the peak memory of one index of a small synthetic workspace.
- An optional approximate vector index for the built-in store, so large workspaces search faster and with less memory. Once a partition has 100 000 chunks (`index.ann_threshold`), each big segment gets a pure-Rust HNSW graph file next to it (`seg-*.ann`, 128 bytes a row, vectors stay in the segment), built by the next write or `brok index` and used by search; smaller indexes keep exact search, and so does any segment whose graph is missing, damaged, made for other data or measured below 90% recall. `index.ann: off` always searches exactly. Saving a file does not rebuild a graph, an index without graph files opens and searches as before, brok versions without graphs ignore the files, and the same data gives the same graph and results. `brok status` (and `--json`) shows whether graphs are in use, their size and the recall measured when they were built; `brok doctor` compares them with exact search on eight stored vectors. The 400 000 chunk measurement is run by the new **ANN benchmark** workflow. See [ADR 0029](docs/adr/0029-ann-vector-index-for-the-built-in-store.md) and [configuration.md](docs/configuration.md) ([#367](https://github.com/brokspace/brok/issues/367)).
- The operating system can now enforce the file system and network permissions of shards on Linux, with Landlock. It is off by default (nothing changes): set `runtime.shard_sandbox: auto` in `brok.yml` (or `shards.<name>.sandbox` for one shard), then `brok restart`. A shard then reads only its declared `filesystem.read` paths, its own folder, system libraries and a short list of system files, and writes only its declared `filesystem.write` paths and a temporary folder of its own; with `network: false` TCP connect and bind are denied (Linux 6.7). `strict` does not start a shard whose permissions the system cannot enforce; `auto` starts it anyway with one warning. Where it cannot work (kernel older than 5.13, Landlock disabled, macOS, Windows) brok says `not enforced` or `unsupported`, never `enforced`. `brok shard info`, the approval text of `brok shard install` and `brok trust` show the status per shard, and `brok status` and `brok doctor` do when the sandbox is on. `process`, UDP and local sockets are not limited, and the network is never reported as fully enforced. See [shards.md](docs/shards.md#os-sandbox-linux) and [ADR 0031](docs/adr/0030-landlock-for-shard-permissions.md) ([#6](https://github.com/brokspace/brok/issues/6), [#97](https://github.com/brokspace/brok/issues/97)).
- An accepted findings baseline for `brok review` ([ADR 0031](docs/adr/0031-review-gate-accepted-findings-baseline.md), [#497](https://github.com/brokspace/brok/issues/497)), so that `BROK_REVIEW_GATE=true` can be used in a repository with made-up credentials in tests. A committed `.brokspace/review-baseline.json` lists findings (`secrets/secret-value`, `secrets/private-key`) that a person accepted; a review reads it from the **base revision** as git objects, never from the change under review, and marks those findings `suppression.source: baseline`. They stay in the JSON, Markdown and SARIF reports and count nowhere: not in the summary, the exit code or the Check Run. A new, replaced or moved-to-another-file secret is still active. An entry binds the rule, the file and the text of the line with a salted, stretched hash, never a value; a baseline that cannot be read accepts nothing and makes the run `incomplete` (analyzer `baseline`, exit code 3). Without the file nothing changes. See [the user guide](docs/pr-intelligence/README.md#accept-known-findings-the-baseline) and [`baseline.schema.json`](docs/pr-intelligence/baseline.schema.json).
- `brok review baseline init`, `update`, `list` and `check` keep the baseline: `init` and `update` preview the new findings with an id each, accept only the ones named with `--accept <id>` (or chosen in a terminal), remove obsolete entries with `--remove-stale` or `--remove`, and write only after `--yes` or a confirmation. There is no way to accept everything. `--json` prints the preview for scripts; `check --at <rev>` validates the file as committed there.
- The pull request comment and Check Run say how many findings were accepted, without listing or annotating them.
- `brok sync push | pull | status | plan | history | restore` shares the index through S3, Cloudflare R2, MinIO or another S3 compatible store you control. Files are uploaded as immutable objects named by their SHA-256, each push publishes a manifest for a new generation with a conditional write (two machines cannot overwrite each other), and a pull verifies every file in a staging folder before it replaces the index, keeping the previous one until the swap is complete. Only the index is synchronized, never configuration, memories, shards, secrets or runtime state. It is manual (no automatic sync), reports conflicts instead of merging them, refuses snapshots made with another embedding model, dimensions, index format or store before touching anything, supports `--dry-run` and `--json`, and exits non-zero on failure. See [integrations.md](docs/integrations.md#sharing-the-index-brok-sync) and [ADR 0032](docs/adr/0032-index-synchronization-protocol.md) ([#5](https://github.com/brokspace/brok/issues/5)).
- `sync.remote.workspace` names the workspace in the bucket so that everyone who shares an index uses the same one (`brok setup sync` writes it, `--workspace-name` sets it), and `sync.remote.session_token_env` names a variable with a session token for temporary credentials. `brok.yml` refuses a credential written where a variable name belongs.
- brok-index exposes `lock_databases`, `stored_partition` and `check_partition`, the small surface `brok sync` needs from the index.

### Changed

- ADR 0033 (`shards.lock` version 2 only while a Hub record exists) is recorded as accepted by the maintainer on 2026-12-11.
- The decision to keep the Obsidian mirror (ADR 0016) is confirmed: a live remote vault source inside brok is declined and recorded in `.out-of-scope/` (brokspace/brok#104).
- License: now MIT only (a single `LICENSE` file, `license = "MIT"` in the manifests); releases up to v0.26.0 remain available under MIT OR Apache-2.0 ([#540](https://github.com/brokspace/brok/issues/540)).
- The pull request template asks for `Closes #<issue-number>` and for an approved issue (`ready-for-agent`, `ready-for-human`, `help wanted` or `good first issue`) within [SCOPE.md](https://github.com/brokspace/brok/blob/main/SCOPE.md); see [Pull requests start with an issue](https://github.com/brokspace/.github/blob/main/CONTRIBUTING.md#pull-requests-start-with-an-issue).
- The Obsidian guide describes what exists for a vault on another machine (the brok-obsidian shard mirrors it, read only, and why brok has no live remote source: [ADR 0016](docs/adr/0016-remote-obsidian-vaults-by-mirroring.md)) and for searching from inside Obsidian (a desktop plugin that runs `brok search --json`, not released yet), and no longer lists them as not supported ([#104](https://github.com/brokspace/brok/issues/104), [#105](https://github.com/brokspace/brok/issues/105)).
- The template written by `brok init` no longer writes `embeddings.batch_size: 1` (it is the default, and an explicit value now overrides the profile); existing files keep theirs. A brok older than this version refuses a `brok.yml` that has a `runtime` section or the new keys, `runtime.shard_sandbox` and `shards.<name>.sandbox` included.
- `brok setup sync` no longer says the sync engine is on the roadmap.
- The guide to shards in other languages names the thin SDKs: the TypeScript SDK `@brokspace/sdk` is on npm, and the Python and Java ones are not yet on PyPI and Maven Central (install them from the `brok-sdk` repository).
- CI: the `Issue first` check (`issue / check`, not required) and its report. A pull request from a fork without a linked, approved issue fails the check, gets the `needs-issue` label and one comment; bots, release automation and maintainers are not checked ([brokspace/.github#41](https://github.com/brokspace/.github/issues/41)).

## [0.26.0] - 2026-12-10

### Added

- A shard in Python, JavaScript, TypeScript or Java can be installed and run on Windows without a native `.exe`: `runtime` in `shard.json` may now be the command that runs the entrypoint, as a list (`["python3"]`, `["node"]`, `["java", "-jar"]`), on every system. brok starts it with the installed entrypoint and the shard's `args` after it, with no shell, and adds no `.exe` to the file. The first entry is a bare program name looked up on the shard's `PATH`; a path, a space or a shell character in an entry is refused. The runtime is shown in the install and `brok trust` approval text (`runs with:`), with a warning when it is not on `PATH`, and `brok shard info` lists it; it is part of `shard.json`, which `brok trust` fingerprints, so changing it asks again. On Windows `python3` starts `python`, since python.org and winget provide no `python3.exe`. `"native"` and manifests without `runtime` behave as before. brok 0.25 and older refuse a manifest with a list. See [shards.md](docs/shards.md#scripts-and-runtimes) ([#500](https://github.com/brokspace/brok/issues/500)).

## [0.25.0] - 2026-12-09

### Added

- Context Packs over the bus (`index:pack`), so that `brok ask` can start from one: a shard that lists the topic in `publishes_to` gets the pack `brok pack` would show here, under the same boundaries, and `BROK_REQUESTS` tells it that this brok answers. With a brok-agent that uses it (0.12), `brok ask` says whether a pack was used and how much it left out, in a `Context Pack:` line, in `pack` of the `done` event and in a `pack` step of `--events v1`. See [shards.md](docs/shards.md#context-packs) ([brok-agent#115](https://github.com/brokspace/brok-agent/issues/115)).
- `brok insights` says where a project's recorded knowledge is thin: important modules (by definitions, size or commits) with no decision or constraint, decisions with no evidence that resolves, decisions about the same symbol, and items returned so often that they could be a guide, each with what it rests on. It is off until you run `brok insights enable`. You can dismiss or save an insight, or turn it into a memory in your own words after confirming it. Thresholds, `--scope` and excluded paths control it. See [memory.md](docs/memory.md#insights) ([#375](https://github.com/brokspace/brok/issues/375)).
- While insights are on, brok counts which memories and ADRs its searches and packs return, as a day and a hash, never a query or text. The setting, the counts and your dismissals are in your configuration directory, not in `brok.yml`, and `brok insights disable` deletes the counts ([#375](https://github.com/brokspace/brok/issues/375)).
- MCP tool `brok_insights`, read only, which returns the JSON of `brok insights` ([#375](https://github.com/brokspace/brok/issues/375)).
- `brok timeline` shows how a project evolved, newest first: when decisions and other knowledge were written, confirmed or replaced, status changes of ADR files and shared memories, and the commits and pull requests behind them, filtered with `--since`, `--until`, `--path` and `--kind`. A decision and the commits that carry it are one entry, and every entry names its sources. It reads memories, ADR files and local git only (the newest 2,000 commits of each repository, `--max-commits`), names no author and never reads session records. `--json` is the contract for editors and agents. See [memory.md](docs/memory.md#timeline) ([#374](https://github.com/brokspace/brok/issues/374)).
- MCP tool `brok_timeline`, which returns the JSON of `brok timeline` ([#374](https://github.com/brokspace/brok/issues/374)).
- The source-control contract lists history (`history` and `contents_at`, [ADR 0015](docs/adr/0015-provider-registry-and-source-control-contract.md)); a provider without it answers `Unsupported` ([#374](https://github.com/brokspace/brok/issues/374)).
- Releases ship `THIRD-PARTY-NOTICES.txt`, the licenses of the third-party software in the binaries, as a release file and in the `.deb` ([#178](https://github.com/brokspace/brok/issues/178)).

### Changed

- The README shows release, license and compatibility badges under the tagline, and ends with a short note inviting a star on GitHub.
- Release binaries are built from pinned inputs: `Cargo.lock` as committed, with `brok-sdk` as published on crates.io instead of its development branch, and a fixed Rust version. See [publishing.md](docs/publishing.md#what-a-brok-release-is-built-from) ([#178](https://github.com/brokspace/brok/issues/178)).

### Fixed

- The docs no longer name commands that do not exist (`brok remember`, `brok setup lfs`, `brok shard check`), and the
  deprecation note for `brok mode` no longer promises its removal in 0.23.0.

### Security

- A repository can no longer make brok keep its session token, process id, logs, audit log or bug reports in the working tree (a `.gitignore` that opts `run/`, `logs/`, `audit/` or `reports/` in needs `brok trust`, as `memory/` does), and a committed link at `.brokspace/<folder>` that leads out of the project is no longer followed (GHSA-6897-7q94-2m35). `brok bug` writes to your Brokspace home unless `reports/` is approved.
- The text of a model's answer, of `brok.yml`, of logs and of the commit message `brok commit` proposes is shown with control, bidi and invisible characters as `\u{..}` escapes, so it cannot move the cursor, retitle the window or write to the clipboard (GHSA-5cxf-h76m-94wx).
- `brok trust` now records what the Obsidian vault approval covers (folder, `read_only`, `search: vault` and its excludes) and what the review of changed files by a model sends; a change in `brok.yml` asks again, and the review stays off until you approve it (GHSA-56vv-h8jg-jw3m). If you approved a vault with `search: vault`, a folder other than `Brokspace` or `read_only`, run `brok trust` once more.
- Indexing a changed path no longer indexes files that `.gitignore` excludes, and a damaged or hand made `bm25.bin` is discarded and rebuilt instead of making search panic (GHSA-33pm-w9mc-hg4h).

## [0.24.0] - 2026-12-08

### Security

- Indexing a changed file followed symbolic links, which indexing the whole workspace does not. With `brok run` active, a pull or checkout that brought a link, or turned a folder into one, put the file it points to in the index, from anywhere on your machine, and search, models and agents got its text. The check for credential files saw only the name of the link, so a link inside the project also exposed files such as an untracked `.env`. Links are now followed by neither, and a path outside the workspace is not read (GHSA-5hxf-mhjh-p73p).
- A shared memory (`.brokspace-memory/`), or a note of an Obsidian vault inside the project, that is a link could name any file of the project, such as an untracked `.env` or `.git/config`, which memory search then returned. A linked memory is now read only when it names another Markdown file that is not a credential file (GHSA-5hxf-mhjh-p73p).

**After upgrading:** if you ran brok in a repository you did not write, look for links in it (`git ls-files -s | grep '^120000'`) and run `brok index --rebuild`, also in linked workspaces and members. If you mirror the index to object storage or Git LFS, check what was copied there. Replace any key or token that a link named. Update brok-agent too, whose pre-indexation review followed the same links (GHSA-35jm-f3vx-v38w).

### Added

- `brok pack <task>` builds a Context Pack: the code and documents, decisions with their evidence, conventions, risks, items that need review and recent commits that bear on one task, with `--path`, `--symbol`, `--max-tokens` (6000 by default) and `--max-bytes`. It reads the index, memories, ADR files and git, with no model or network, says what it left out and when the index is missing or out of date, and gives the same pack for the same input. Each item names its source, standing and status. `--json` is the contract for editors and agents. See [memory.md](docs/memory.md#context-packs) ([#372](https://github.com/brokspace/brok/issues/372)).
- MCP tool `brok_pack`, which returns the text of a Context Pack, and a `brok-context` skill that starts a task with it ([#372](https://github.com/brokspace/brok/issues/372)).
- Evidence links from memories to code, commits and documents ([ADR 0027](docs/adr/0027-engineering-knowledge-model.md)), in every scope: `brok memory add --evidence src/auth.rs:10-40 --evidence symbol:verify_token`, `brok memory link <id> <evidence>...` (`--remove` takes them away) and `evidence` on `brok_memory_save`. Types are `file`, `symbol`, `commit`, `pr`, `test`, `doc` and `memory`. A file keeps the reference and a fingerprint, never content. See [memory.md](docs/memory.md#evidence) ([#370](https://github.com/brokspace/brok/issues/370)).
- `brok memory decisions` explores why the code is the way it is: `decision` memories and the project's ADR files (`docs/adr/`, `doc/adr/`, `docs/decisions/`, or `memory.adr_folders` in `brok.yml`) as one list, with `search <topic>`, `show <id>`, and filters by `--tag`, `--scope`, `--status` and `--evidence` (what was decided about a file, symbol or commit). `show` gives the text, alternatives, status, what replaced it, related decisions, evidence with its state and the decisions about the same things. See [memory.md](docs/memory.md#decisions) ([#371](https://github.com/brokspace/brok/issues/371)).
- ADR files are read as read-only decisions of standing `repository` (proposed and rejected ones are suggestions): `Status:` lines, `## Status` sections and front matter, with `Superseded by` and `Supersedes`. A file brok cannot read is skipped with a warning, and no ADR can retire a memory ([#371](https://github.com/brokspace/brok/issues/371)).
- MCP tool `brok_decisions`, which returns the JSON of `brok memory decisions` ([#371](https://github.com/brokspace/brok/issues/371)).
- `brok memory review` lists the memories that may be out of date and why: linked evidence changed or gone, a commit that is not on the current branch, replaced by another memory, marked, or neither written nor checked for `memory.review_after` days (180 by default, `0` turns it off; an older brok refuses a `brok.yml` with the key). Nothing is rewritten. Search results, `brok ask`, `show` and the MCP tools mark them `needs-review`, `stale` or `superseded`, so memories older than 180 days now show as `needs-review`. See [memory.md](docs/memory.md#review) ([#373](https://github.com/brokspace/brok/issues/373)).
- `brok memory dismiss <id>` stops reporting what you were shown until it changes again, and `brok memory mark <id> needs-review|stale|superseded|active` states a status in the file. Dismissals and your own checks are kept in your configuration directory, never in the repository, and there is no MCP tool for them ([#373](https://github.com/brokspace/brok/issues/373)).
- MCP tool `brok_memory_review`, read only, which returns the JSON of `brok memory review` ([#373](https://github.com/brokspace/brok/issues/373)).
- Reading looks each reference up and says `resolved`, `moved` (a renamed file or a symbol in another file, found through the index) or `unresolved`, and whether it changed since it was linked; nothing is removed from the file. `brok memory show` and `search`, `brok search` and the MCP tools show it, and `--json` carries it in `evidence[]`. Evidence is looked up only inside the workspace its memory belongs to ([#370](https://github.com/brokspace/brok/issues/370)).

### Changed

- The `files` property of Obsidian notes lists the files of the evidence first, then those the text mentions ([#370](https://github.com/brokspace/brok/issues/370)).
- In `brok memory show` and MCP answers each piece of evidence is on its own `evidence:` line, without the fingerprint (`--json` has it) ([#370](https://github.com/brokspace/brok/issues/370)).
- `brok memory confirm` also shows why a memory is up for review, removes a `brok_status` of `needs-review` or `stale`, and renews the fingerprint of evidence that changed ([#373](https://github.com/brokspace/brok/issues/373)).

## [0.23.0] - 2026-12-08

### Security

- A repository could make brok run a command of its choice: it committed, under `.brokspace/`, files that git takes for a repository when it runs inside that folder, with a program named in their configuration. `brok doctor`, `brok trust`, `brok memory add` and `forget` (also what agents save through MCP) and `brok level set` ran git there. brok now asks git only from the folder that holds `.git`, and tells it not to take other folders for repositories (GHSA-r2v7-hf8c-w6c6).
- The move of an older workspace's state to your home (brok 0.19 and later, made by the first command that runs) took files of a repository or a download for your own: through a committed `.brokspace` link, from a submodule, from a folder without git, and whenever git failed to answer. Through a link it could move and delete files outside the project. brok now moves nothing through a link, nothing git does not call untracked, and nothing when git does not answer; memories it moves are marked `brok_origin: repository`, so they never count as confirmed by you (GHSA-j33w-w7gx-6wf3).

**What changes for you:** a workspace that is not a git repository is no longer moved by itself: run `brok migrate` (it asks first; `--yes` without a terminal). Memories that move from a project keep standing `repository` until you run `brok memory confirm <id>`. A `.brokspace` that is a link leading out of the project is refused: replace it with a real folder.

**After upgrading:** if you ran brok in a repository or download you did not write, read your private memories (`brok memory list --scope private`) and forget what you do not recognise, and check for links with `git ls-files -s | grep '^120000'`.

- brok started the agent CLI of a `kind: cli` provider in the repository, so the repository's own settings for that CLI applied, and non-interactive runs ask you nothing about them. Asking a model in a repository you did not write could run its commands as you (Claude Code hooks, `apiKeyHelper` and `.mcp.json`; Qwen Code's approval mode and MCP servers; Gemini CLI and Codex project settings in some versions and setups) or send your API key to a server it chose (Claude Code, Gemini CLI and Qwen Code settings or `.env`). CLIs now run in an empty folder of yours, outside the workspace (GHSA-92p6-m977-rf48).
- The CLI kept its tools, and repository text in the prompt could steer it into using them: reading files (with Codex and Qwen Code anywhere on your machine), and in some setups writing or running commands. With Claude Code, an `@path` written in repository text also attached that file, from anywhere on your machine, to what was sent to its vendor. brok now asks for an answer only, with the CLI's tools off (GHSA-92p6-m977-rf48).

**After upgrading:** if you asked a model through an agent CLI in a repository you did not write, look at its `.claude/`, `.codex/`, `.gemini/`, `.qwen/`, `.mcp.json` and `.env` files, in its history too. If they name commands, treat these as run, and if they name another server, replace the API key. What changes: the CLI no longer reads files of the repository by itself, nor settings, instructions or keys from the project (`CLAUDE.md`, `AGENTS.md`, a project `.env`); relative paths in `args` no longer start at the workspace; and Claude Code must be 2.0.31 or newer. See [Agent CLIs as models](docs/local-llm.md#agent-clis-as-models).

- The `model` of a `kind: cli` provider was given to the agent CLI as a separate argument, and `brok trust` does not approve it, so a repository's `brok.yml` could set it to an option of the CLI (one that turns its permission prompts off or starts a program, for example) and run commands as you. Such a name (it starts with `-`) and one with control characters are now refused, and the model is passed as `--model=<name>` (GHSA-gqqh-63f2-9pmf).
- The approval of an agent CLI now names its `command` when `path` is a folder or a program named otherwise, and keeps each of the `args` apart, so neither can change into something you did not approve (GHSA-gqqh-63f2-9pmf).

**After upgrading:** run `brok trust` once if a `kind: cli` provider has a `path` that is a folder or a renamed executable, or `args` that hold spaces or quotes. If you asked a model in a repository you did not write, check the `model` of its `kind: cli` providers, in its history too, and treat a value that starts with `-` as a command that may have run.

### Added

- Engineering knowledge on top of memories ([ADR 0027](docs/adr/0027-engineering-knowledge-model.md)). Every memory now has a `standing` that brok works out, `confirmed` (yours), `repository` (it came with a repository) or `suggestion` (an agent wrote it), and a `status` (`active`, `needs-review`, `stale`, `superseded`). A file can state `brok_status`, `brok_supersedes`, `brok_relates_to` and `brok_evidence`; nothing it says raises its standing, and a memory of standing `repository` never retires one of your own. `brok memory list`, `show`, `add` and `search` carry these in `--json`, and MCP answers, search hits and `brok ask` mark what asks for caution. See [memory.md](docs/memory.md#engineering-knowledge) ([#369](https://github.com/brokspace/brok/issues/369)).
- `brok memory confirm <id>` shows a memory and what it would supersede, then accepts it; `--to global` also moves it there, and `--yes` is needed without a terminal. There is no MCP tool for it ([#369](https://github.com/brokspace/brok/issues/369)).

### Changed

- `brok_memory_save` saves suggestions: it now replaces only suggestions (not memories you or your team wrote, nor session records), saves a new `global` memory as `private`, refuses an `id` that belongs to another scope, and takes `supersedes` and `relates_to`. Memories agents saved before show as suggestions ([#369](https://github.com/brokspace/brok/issues/369)).
- `brok memory export --obsidian` copies the `brok_` keys: a copy of a shared memory says `brok_origin: repository`, so copying into your vault confirms nothing. Untouched copies made by earlier versions get that line on the next export ([#369](https://github.com/brokspace/brok/issues/369)).
- A property of the wrong type in a memory's front matter now costs that property only, not the whole front matter, and `brok memory show` and `brok doctor` report it ([#369](https://github.com/brokspace/brok/issues/369)).

## [0.22.0] - 2026-12-08

### Security

- `brok shard install` followed symbolic links in a shard, so a shard could have a file from elsewhere on your machine copied into the installed shard, from where `brok skill export` wrote it into your agents' skill folders. A shard with a link in its skills folders (or on the way to them), as `shard.json` or as its prebuilt program is now refused before you are asked to approve it (GHSA-r74j-625p-4ffc).
- `brok skill export` and `brok skill run` followed links inside skill folders, workspace skills committed to a repository included. A skill that contains a link is now refused, and a linked skill folder is used only when it stays inside the workspace.

**After upgrading:** if you installed a shard from a source you do not trust, look at the files under the skill folders it exported (`.claude/skills/`, `.agents/skills/` and the like) before committing them, and run `brok shard remove` on it. A workspace skill that links to files elsewhere has to hold copies of them.

- Text from a shard or a skill was printed to the terminal as written, so escape sequences in a description, a permission or a folder name could erase, repaint or reorder lines of what `brok shard install` and `brok trust` ask you to approve. brok now shows control, direction and invisible characters as escapes (`\u{1b}`) in these prompts, in listings of shards and skills, in `skill show` and `skill import`, and in warnings and errors; `--json` output writes them as `\uXXXX`, with the same values (GHSA-33pw-77ph-cmg8).
- The same was true of memories, and a shared one is a file of the repository: `brok memory list`, `search`, `show`, `add`, `forget` and `export`, `brok search`, the sources of `brok ask` and `chat` and the errors of `brok stats` now show these characters as escapes, and a title cannot start a line of its own (GHSA-33pw-77ph-cmg8).
- `brok memory export --obsidian` replaced any note of your vault's brok folder that had the same name as a private or shared memory and an older date, and a repository chooses both for its shared memories. Export now replaces only its own copies that you have not edited, and lists the notes it keeps. Saving with `--id` no longer overwrites a note whose `id` property says something else, and forgetting the same name again no longer overwrites an earlier note in `.forgotten/` (GHSA-j752-gpjr-x34w).
- A repository could point `memory.obsidian.vault` inside itself, so that exporting or saving to the `obsidian` scope wrote your private memories into its working tree, and could commit links there that made brok read files outside the project. Writing to a vault inside the project now needs `brok trust` once, and its links are not followed out of it (GHSA-j752-gpjr-x34w).

**After upgrading:** if your vault is inside the project folder (for example the workspace is your vault), run `brok trust` once there; reading and `read_only` copies need nothing. If you ran `brok memory export --obsidian` or saved to the vault in a repository you did not write, check its working tree and history for your memories, and your vault's brok folder for replaced notes.

- Secrets in the tags of a memory were written in clear text, although the title and body were masked: `brok memory add --tag` and the `brok_memory_save` MCP tool now replace them with `[secret]` too (GHSA-rrqq-c3q7-pxg9).

**After upgrading:** memories saved before are not rewritten. Check their `tags:` (in `.brokspace-memory/`, your private and global memories and your vault) and rotate anything found there, above all if it was committed.

- A repository could commit symbolic links where brok writes, and several writers followed them out of the project: the temporary files behind most of what brok saves (their names could be guessed), index segments, usage metrics and logs, and `brok setup agents`. Running brok in a repository you did not write could overwrite your own files with text from that repository, or copy one of them into its working tree. Temporary files are now created anew, logs and locks that are links are not opened, a linked `.brokspace/.gitignore` is replaced by brok's rules, and agent setup refuses skill folders and MCP files that lead out of the project (GHSA-6rc6-ghw5-35cg).
- Linked folders of a repository could also make brok delete or move your files: `brok gc` and `brok index --rebuild` through a linked index folder, `brok link remove`, `brok workspace remove`, `brok shard remove` and `brok skill import --force` through a linked folder of theirs, and `brok memory forget` through a linked `.forgotten/`. brok no longer deletes behind a link that leads out of the project, and does not move a private memory through a linked `.forgotten/` (GHSA-6rc6-ghw5-35cg).

**After upgrading:** if you ran brok in a repository you did not write, look for links in it (`git ls-files -s | grep '^120000'`) and check what they point to, and what `git status` lists. If your own skill folder or MCP file in a project is a link to somewhere else, `brok setup agents` now refuses it. If you keep a project's index, shards or skills elsewhere through a link, brok now refuses to rebuild or remove there.

- The PR review publisher did not stop `@` mentions and issue references coming from report strings, such as a file path in a fork's pull request, so the `brok review` comment and Check Run could notify people and add cross-references in the name of `github-actions[bot]`. A word joiner now breaks mentions, references and math in the publisher and in the Markdown report of `brok review` (GHSA-g29p-j65x-c8cr).
- Two pull requests with the same head commit no longer update each other's `brok review` Check Run.

**If you copied the PR review workflows into your repository:** copy `.github/scripts/pr_review_publish.py` again.

- A repository could have your private memories written into its working tree, where `git add -A` takes them, by committing a `.brokspace/.gitignore` with `!/memory/` or a rule that only names the folder, and the same for usage metrics and the clones and indexes of linked workspaces and members. brok no longer saves a private memory that git would commit, and keeps the others under the Brokspace home, until you agree with `brok trust` (GHSA-6m4f-9fm8-7x42).

**After upgrading:** if your team shares `.brokspace/memory/`, `metrics/`, `links/` or `members/` through git on purpose, each person runs `brok trust` once. If you did not mean to share them, check `git status` and the history of repositories you did not write for these folders.

### Added

- `brok verify` can confine its steps ([ADR 0025](docs/adr/0025-optional-confinement-for-verify.md)). A step whose `command` ends in `.wasm` is a WASI module that always runs sandboxed, on Linux, macOS and Windows: it reads and writes only the workspace, a temporary folder, a cache folder of its own and the listed folders, with no network and none of your environment variables. `--confine`, or `confine` in a profile (part of what you approve), limits what native commands may write with Landlock on Linux 6.2 or newer. This limits writing only: those commands still read your files and use the network. Elsewhere they run and the output says `unsupported`; `--require-confinement` refuses to run them. `brok verify --json` reports `confinement` per step. Release binaries include the WebAssembly runtime (cargo feature `wasm`, on by default), which makes them larger. See [configuration.md](docs/configuration.md#confinement) ([#422](https://github.com/brokspace/brok/issues/422)).
- A model per shard: `llm.roles` accepts `shard:<name>`, naming the provider (an agent CLI included) that answers that shard's `agent:ask` requests, and `brok shard info` shows the one it gets. brok-agent 0.10 or newer now receives the agent CLI providers you approved, so they work for shard questions, named runs and workflows; when `llm.default` is a CLI the agent no longer substitutes another provider for it, and with `review.enabled` the pre-indexation review uses it too. Other shards still receive `llm` without CLIs. Picking a shard's model needs a brok-agent newer than 0.10.0, and brok 0.21 and older refuse a `brok.yml` with these keys. See [shards.md](docs/shards.md#a-model-per-shard) ([brok-agent#122](https://github.com/brokspace/brok-agent/issues/122)).
- `brok recommend [--json]` suggests Quick Skills and shards for the workspace, one reason each, with the command to run. It uses fixed rules on the file names (languages, tests, Compose files, shard manifests, skills), `brok.yml` and the installed shards: no model, no network, no source file opened, and nothing is installed or enabled. See [skills.md](docs/skills.md#which-fit-this-workspace) ([#423](https://github.com/brokspace/brok/issues/423)).
- `brok shard new` and `brok skill import` check what they produce, reading files only and running nothing. `shard new` validates `shard.json` and the skills it ships, takes `--description` (asked in a terminal) and rejects an empty or default one with the next step to take: a bad `--description` creates nothing, and without one outside a terminal the files are created and the command exits non-zero. `skill import` checks each imported `SKILL.md` front matter, description and linked files, and keeps the import when it finds something. Both support `--json` (`{ok, checks: [{id, ok, detail, next_step}]}`); `skill import --json` with `--skill` or `--all` now prints that result instead of text. `shard.json` accepts an optional `purpose`, which brok 0.21 and older refuse. See [shards.md](docs/shards.md#lifecycle) and [skills.md](docs/skills.md#checks-after-an-import) ([#417](https://github.com/brokspace/brok/issues/417)).
- `/work` writes numbered acceptance criteria in its specify step, and its report repeats every one marked `met` or `not met` with evidence (test name, command output, or file and line). A criterion that is partly done or unchecked is `not met`, said plainly ([#416](https://github.com/brokspace/brok/issues/416)).
- `llm.fallback` can be an ordered list of models on this machine; one name keeps working. `brok doctor` checks each one, `brok status` shows the chain (`llm.fallback_chain` in `--json`), and a list with a provider that is not on this machine, an agent CLI or a duplicate is rejected. With a brok-agent newer than 0.10.0, the next model is asked when the one before it is out of quota or rate limited, cannot be reached or sends nothing for 120 seconds; older agents use the first name on quota errors only. The "answered by the fallback" note no longer assumes a quota error. See [local-llm.md](docs/local-llm.md#switching-to-a-local-model-when-a-hosted-one-runs-out) ([#419](https://github.com/brokspace/brok/issues/419)).
- `brok ask --json --events v1` and `brok skill run --json --events v1` stream `step` events `{id, kind, label, state, duration_ms?, detail?}` for the index search and the model call; without `--events` the stream is unchanged, and `brok status --json` lists `"ask_events": ["v1"]`. Every answer is also announced on the bus as `brok:run.event` (`run` events `started|finished|failed` with run id and name, and the same `step` events), in the shape of brok-agent's `agent:run.event`, so the VS Code Brok Agents view and the Assistant can follow active answers. Events carry labels and timings only; error text is masked. `brok ask` and `brok skill run` with an agent CLI as provider no longer need brok-agent on the bus. `tool` and `approval_required` wait for a tool that writes and stay open in #152. See [integrations.md](docs/integrations.md#step-events---events-v1) ([#152](https://github.com/brokspace/brok/issues/152)).
- `skills.export.<agent>` in `brok.yml` sets where `brok skill export` writes Quick Skills per code agent, defaulting to each agent's known folder, and adds custom agents (`--agent <id>`). `brok skill export --json` streams `progress` events `{agent, skill, index, total}` and one `summary` per agent `{agent, dir, exported, skipped, errors}`. Nothing is written outside the chosen folders: `..` is refused, links out of the workspace are refused, and folders outside the workspace need the user's agreement once (prompt or `--allow-outside`). See [skills.md](docs/skills.md#export-destinations) ([#444](https://github.com/brokspace/brok/issues/444)).
- `brok setup agents --status [--json]` reports per coding agent `{id, name, detected, connected, config_path, mcp, skills_dir, skills}` for Claude, Agents, Cursor, VS Code and Codex; `--enable <id>` and `--disable <id>` connect or disconnect one agent idempotently, removing only the `brokspace` MCP entry and brok-managed Quick Skill folders, and report Quick Skills left in the shared `.agents/skills/` and Codex's manual `~/.codex/config.toml` step in JSON. `brok mcp status [--json]` reports whether agents can start the brok MCP server (`startable`, a heuristic that starts nothing) and lists the MCP servers declared in the workspace's agent configs, JSONC included (name, source, transport, status), keeping no credential values. See [integrations.md](docs/integrations.md#status-enable-and-disable) ([#443](https://github.com/brokspace/brok/issues/443)).
- `brok llm models --json [--provider <id>]` lists the models each configured provider reports (`/models`, Ollama tags), or suggestions (the configured model, known hosted and agent CLI names) when it cannot list them; `brok llm check --json` reports `{id, kind, ok, latency_ms?, error?, note?}` per provider, querying providers concurrently. Keys come only from `api_key_env` and never appear in output; providers awaiting `brok trust` are not contacted and agent CLIs are not started. `brok setup llm` now states its existing default rule in code and tests (Ollama when present, otherwise the first detected local server) ([#442](https://github.com/brokspace/brok/issues/442)).
- Agent CLIs as models: a provider with `kind: cli` (`command: claude | codex | gemini | qwen`, optional `path`, `model` and `args`) is run by brok as a subprocess for `brok ask`, `brok chat`, Quick Skills and commit messages, with the prompt on stdin and its output streamed as the usual `chunk` and `done` events. `brok setup llm --detect [--json] [--path <executable>]` lists the CLIs found with their version and login command, and `brok setup llm --cli <command>` makes one the default. The CLI handles its own login: brok never reads its credential files (a test checks the sources). A CLI that only a repository's `brok.yml` names waits for `brok trust` like a shard; secrets in the context, earlier turns and Quick Skill instructions are masked before the prompt reaches the CLI; `path` must be absolute and outside the workspace; shards do not receive CLI providers, and a `default`, role or fallback naming one is dropped from what they get (brok-agent does: see the entry on a model per shard) ([#441](https://github.com/brokspace/brok/issues/441)).

- `brok ask --json` reports the provider's token counts in the `done` event
  (`"usage": {"input_tokens", "output_tokens"}`), and plain `brok ask` prints
  them after the sources. The `llm-answer` benchmark records them with
  `brok-bench run --llm` (brokspace/brok#71).
- `brok.yml` has a JSON Schema generated from the config types: `brok config schema` prints it, `docs/brok.schema.json` is committed with a test that fails CI when it is out of date (`BROK_UPDATE_SCHEMA=1` regenerates it), and it is published at `https://raw.githubusercontent.com/brokspace/brok/staging/docs/brok.schema.json`. `brok init` starts `brok.yml` with a `yaml-language-server` `$schema` header so editors validate and complete it. See [configuration.md](docs/configuration.md#editor-validation) (#424).
- A GitHub workflow, `.github/workflows/pr-review.yml`, runs `brok review --report` on pull requests, fork PRs included: `contents: read`, no secrets, no `pull_request_target`. It checks out the base, fetches the head without checking it out, installs a pinned brok release checked against a SHA-256 in the workflow (never built from the PR), writes the Markdown report to the job summary and uploads the JSON, SARIF and Markdown reports with `metadata.json` (repository, PR number, base and head SHAs) for publishing. Advisory unless the repository variable `BROK_REVIEW_GATE` is `true`; no `--verify`; a new push cancels the old run. How to adopt it and the threat model: [github-workflow.md](docs/pr-intelligence/github-workflow.md) (#174).
- `.github/workflows/pr-review-publish.yml` publishes the PR review: on `workflow_run` after the analysis workflow, from the default branch, without checking out the PR. It downloads the `brok-review` artifact of that exact run, refuses it unless it passes the rules of `Report::from_json` and names this repository, this run and a head SHA that the API says is the open PR's head now (a moved head is skipped as stale), then creates or updates one `brok review` Check Run (summary, up to 50 annotations, `failure` only with `BROK_REVIEW_GATE=true`) and one PR comment found by a hidden marker. Every report string, file names included, is escaped for Markdown and HTML and sizes are capped. Permissions: `checks: write`, `pull-requests: write`, `actions: read`, `contents: read`; no SARIF upload to code scanning (it would need `security-events: write`). Threat model: [github-workflow.md](docs/pr-intelligence/github-workflow.md#publishing-the-results) (#175).
- `brok review --report --with-model` also asks a model for findings, through brok-agent (`agent:ask`), never a vendor SDK. It sends the diff of the files the review read, numbered on the new side, with secret-looking values and private key lines masked, plus excerpts of the review context, at most 14,000 characters, to one provider: `--provider`, else `llm.roles.reviewer`, else `llm.default`. Files that hold credentials, binary, generated and large files are never sent, and a provider that does not run on this machine gets the diff only when it is named. The answer must be strict JSON; each finding needs a path that was sent and evidence quoted from it, becomes a `hypothesis` with the rule id `model/<rule>`, at most `medium` confidence and `local_model` or `hosted_model` provenance (provider and model names, never URLs or keys), and its lines are fitted to the diff. A missing model, a malformed answer, an agent error or a timeout (`review.model.timeout_secs`, default 600) marks the optional `model` analyzer `unavailable` or `failed` and keeps every deterministic finding. Hypotheses never fail a run unless `--fail-on-hypotheses` is given. `--help` and `docs/pr-intelligence/report.md` say what is sent where in each mode (#172).
- The review evaluation corpus gains 16 seeded defects (path traversal, a mutable default, division by zero, a missing `await`, an inverted limit, stored XSS, a missing `return`, a data race, `==` on strings, a resource leak, a boundary off by one, SQL and command injection, a panic and an underflow on input, a swallowed exception) in Python, JavaScript, TypeScript, Go, Java, Kotlin, Ruby, Rust, C# and PHP, and 4 clean controls: 20 defects and 5 clean cases for scoring a model. With `--with-model` the manual run makes each case a workspace with brok-agent, and `BROK_REVIEW_EVAL_CONFIG` configures it (#172).
- `brok-bench` measures the shared embedding model cache (`model-cache` scenario, `model_cache_bytes`), read from `brok storage --json`, and the Bench workflow, run by hand with `baselines`, produces text and semantic baselines on Linux, macOS and Windows runners as artifacts. See `docs/benchmarks.md` (refs #71).
- Background indexing runs at low OS priority: reading, chunking and embedding run on a dedicated reused thread pool whose threads are lowered at nice 10 and best-effort I/O level 7 on Linux, background QoS on macOS and `THREAD_PRIORITY_BELOW_NORMAL` on Windows, while searches keep normal priority. The embedding model's worker threads are shared with searches and keep normal priority. `index.low_priority: false` turns it off ([#425](https://github.com/brokspace/brok/issues/425)).
- `brok setup llm` detects hosted API keys from environment variables (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `DEEPSEEK_API_KEY`, `GROQ_API_KEY`, `OPENROUTER_API_KEY`, `GEMINI_API_KEY`, `MISTRAL_API_KEY`) and offers to add each one found to `brok.yml` as a provider with `api_key_env` naming the variable, never the key. Nothing is added without a yes in a terminal, since `brok.yml` is usually committed; `--yes` only prints hints. With no local server running it offers them as the default interactively, keeping the base URL and model of an entry the user already has; `--yes` keeps the local default. `brok setup llm --provider <name>` fills in the base URL, model and key variable of these providers. `brok doctor` (and `--json`) lists them in a `hosted llm` check, also outside a workspace. No other tool's credential files are read ([#418](https://github.com/brokspace/brok/issues/418)).

- Secret grants: a shard asks for secrets of the local store with `permissions.secrets` in `shard.json` (read by brok before the manifest reaches `brok-sdk`); `brok shard install` and `brok trust` list them and approving grants them for that workspace. At start a shard gets each granted, stored secret in `BROK_SECRET_<NAME>` and nothing else. brok-agent receives a provider's `api_key_secret` the same way, after `brok secret grant <name> --to brok-agent`, and `brok doctor` and readiness say so when the grant is missing. `brok secret grants [--json]`, `brok secret grant <name> --to <shard>` and `brok secret revoke <name> --from <shard>` (or `--all`) manage grants; removing a shard drops its grants. Every hand-over is a `secret_read` entry in the shard activity log with names only, kept even with `debug.shard_log` off. Names that share a variable (`work.key` and `work_key`) are rejected in `shard.json` and at grant time, and withheld at start, so a provider never receives another secret's value. Docs and CLI output call grants consent, not protection, until the OS enforces the sandbox (brok#6). See [Secrets](docs/shards.md#secrets) ([#421](https://github.com/brokspace/brok/issues/421)).
- `brok secret set|list|rm [--global]` keeps secrets such as API keys on this machine, for one workspace or all of them, in the OS keyring (macOS Keychain, Windows Credential Manager, the Secret Service on Linux) with an encrypted file in the user configuration directory where no keyring answers (`BROK_SECRET_STORE=file` forces it). Values come from a hidden prompt or stdin, never an argument, and are never printed; `list` shows names, scopes and the store. `llm.providers.<name>.api_key_secret` names the secret holding a provider's key (the keychain label of ADR 0015), used when `api_key_env` is unset, the workspace's secret first. brok-agent receives it once granted (see the entry for #421). Values brok stores or reads are masked by value in memories, the activity log and `brok bug` reports. `brok trust` asks before a `brok.yml` sends one anywhere. See [Secrets](docs/configuration.md#secrets) (#420).

### Documentation

- ADR 0027 (Accepted; only its first step is implemented: keeping unknown keys and not rewriting files brok does not understand) designs the Engineering Knowledge model on top of memory front matter: new `brok_` keys for status, verification, supersession and evidence, a standing that brok computes so that a committed file or an agent cannot declare itself confirmed, and no migration of existing files ([#369](https://github.com/brokspace/brok/issues/369)).
- ADR 0026 (Accepted, not implemented) records a design for an optional Qdrant backend: only vectors and opaque ids would leave the machine, the local index stays complete, and the server is set per machine, never by a repository's `brok.yml`. It is not to be built until someone reports a workspace above 100 000 chunks and its owner wants Qdrant; the vector index of [#367](https://github.com/brokspace/brok/issues/367) comes first ([#368](https://github.com/brokspace/brok/issues/368)).
- The out-of-scope entry on non OpenAI-compatible APIs no longer covers LLM CLIs: using an installed agent CLI as a model, run as a subprocess with its own login and without reading its credential files, is now planned. The glossary records that skills are shown as **Quick Skills** in user-facing text.
- README, getting started and integrations lead with the editor extension (VS Code, and Cursor, Windsurf and other VS Code based editors through Open VSX) and present the CLI as optional; Shard Hub and Brokspace Desktop are marked planned with their issues. Concepts and the glossary gain **Level**, the README lists C# chunking, review reports and levels, `brok chat` documents the note for dropped turns, and stale "later" statements in PR Intelligence are corrected. New `.out-of-scope` entries record why higher levels never get more permissions, why other tools' credential files are not read, why the fallback model stays local and why brok-agent does not execute shard work; LLM CLIs as backends extend the OpenAI-compatible entry.

- `docs/shards.md` no longer uses an em-dash, so the website docs sync stops copying one.

### Changed

- brok requires brok-sdk 0.5 (the optional `AskDone.usage`).
- Levels replace the collaboration modes of 0.21.0: `brok level list | current [--policy] | set <level> [--focus <domain>] [--user] | clear [--user]` (with `--json`) picks Level 1 `guided` (small steps, explains, waits for approval before changes), Level 2 `copilot` (agrees a plan, pauses at checkpoints) or Level 3 `autonomous` (end to end within the agreed scope, reports at the end), with an optional focus at any level; no level is the default and changes nothing. `1`/`2`/`3` and `guiado`, `copiloto`, `autonomo`/`autônomo` work as names. `--level`/`--focus` on `brok ask`, `brok chat` and `brok skill run`, `/level` in `brok chat`, the `brok_level` MCP tool, the `level` skill and the `level` key in `.brokspace/local.yml` and the user `config.yml`. Every level keeps the security rules, never grants more permissions, runs required checks through `brok verify` and needs your go-ahead for destructive actions. `/work` and `/implement` follow it: `autonomous` may go ahead with a plan inside the scope, the default, `guided` and `copilot` wait for plan approval ([guide](docs/levels.md), [#428](https://github.com/brokspace/brok/issues/428)).
- After each stable release, the Release workflow opens a PR into `staging` that moves the brok pin (`BROK_VERSION`, `BROK_SHA256`) of every PR review workflow to the new release. The SHA-256 is computed from the published `brok-linux-x86_64` after `gh attestation verify`, not taken from the `.sha256` sidecar, and the PR is opened by the brokspace-bot app so CI runs on it (`scripts/bump-review-pin.sh`). `pr-review.yml` now also verifies the build provenance of the binary after the SHA-256 check.
- The built-in `implement` skill validates with `brok verify` (profiles from `brok verify --list`) instead of hard-coded cargo commands. It never passes `--yes`: when the checks are not approved it asks you to run `brok verify` once in a terminal (ADR 0019). `/implement` and `/work` each say when to use which.

### Deprecated

- Collaboration modes, until brok 0.23.0: `brok mode ...` is a hidden alias of `brok level ...` that prints a one-line note on stderr, `--mode` an alias of `--level`, `/mode` of `/level`, and the `brok_mode` MCP tool answers like `brok_level` with a `deprecation` field. A mode stored under the 0.21.0 `collaboration` key is read as a level (`junior` as `guided`, `pleno` as `copilot`, `senior` and `specialist` as `autonomous`, keeping the focus) and replaced by the `level` key on the next write, keeping other settings such as isolation. The `collaboration-mode` skill only points to `level` ([migration](docs/levels.md#migrating-from-collaboration-modes-brok-0210), [#428](https://github.com/brokspace/brok/issues/428)).

### Documentation

- PR Intelligence guide: the brok versions and platforms each mode needs, a supported local model setup, a way to try the GitHub review on one repository, how to roll it back or turn it off, and what stays compatible (report, CLI, workflows). The evaluation page says the model criteria were accepted and that no model has been measured yet, and the workflow's threat model no longer lists two rows twice ([#178](https://github.com/brokspace/brok/issues/178)).
- PR Intelligence user guide (`docs/pr-intelligence/README.md`): local review without a model, optional local or hosted model and what each mode sends, CI and GitHub pull request setup with permissions and fork rules, reading a report, exit codes, supported languages, known false positives and troubleshooting ([#177](https://github.com/brokspace/brok/issues/177)).

### Fixed

- Replacing a memory (`brok memory add --id`, `brok_memory_save` with `id`) no longer deletes front matter keys brok does not own. `private`, `shared` and `global` memories now keep them, as notes in the Obsidian vault already did, also when a key brok owns has a value of the wrong type. A `kind` brok does not know reads as `note` instead of making brok ignore the whole front matter, and it is kept unless the replacement chooses a kind. Comments, key order and YAML formatting are still not kept, and `memory export --obsidian` still copies only brok's own keys. This is the first step of [ADR 0027](docs/adr/0027-engineering-knowledge-model.md): brok writes none of its new keys yet ([#369](https://github.com/brokspace/brok/issues/369)).
- brok no longer replaces a memory file it does not understand. A file with an invalid front matter (YAML that does not parse, a duplicated key, git conflict markers, a block that is never closed), with a `brok_schema` newer than 1, or that is not UTF-8 text stays searchable, but `brok memory add --id`, `brok_memory_save` with `id` and `brok memory export --obsidian` now fail, naming the file and the problem, instead of writing over it (export copies the other memories first). Invalid front matter is also reported by `brok memory show`, by `brok doctor` (a `memory` warning) and in `warnings` of `brok memory list|add|show --json`. A broken note in the vault is still found by its `id`, and `brok memory forget` no longer overwrites a file forgotten earlier under the same name. Part of the first step of [ADR 0027](docs/adr/0027-engineering-knowledge-model.md) ([#369](https://github.com/brokspace/brok/issues/369)).
- `brok shard new` leaves the template's Python, TypeScript and Java variants out of the new Rust shard: `variants/`, `.github/workflows/variants.yml` and what its `README.md` and `AGENTS.md` say about them. An existing directory is still refused and nothing in it is touched ([#462](https://github.com/brokspace/brok/issues/462)).
- Tests that run a fake program write it from a child process, so they no longer fail now and then with "Text file busy" when another test starts a process at the same moment.
- The PR review publisher tries a read again when GitHub or the artifact storage answers 500, 502, 503 or 504, so one such answer no longer leaves a pull request without its review. CI now tests the publisher: reruns, a force push, stale and mismatched reports, the gate and the report fixtures (#178).
- `brok review --report` no longer reports code that holds no value as `secrets/secret-value`: paths such as `a::b` and type annotations in source files (kept in comments and when the line also has a string or ends with `=`), the name of an environment variable under a key ending in `_env`, a workflow that passes its secrets on with `inherit`, and `${NAME:?message}` in shell. Masking is unchanged. On brok's own tree the errors drop from 127 to 77; most of the rest are made-up values in tests (#178).
- The PR review workflow no longer fails the analysis job when a finding is reported: GitHub runs steps with `bash -e`, which stopped the step before the exit code was read, so no report was uploaded. Findings only fail the job with `BROK_REVIEW_GATE=true`, as documented.

### Documentation

- ADR 0024 lists the two read-only permissions the publishing job needs: `actions: read` for the analysis artifact and `contents: read` for its own script on the default branch.

## [0.21.0] - 2026-12-05

### Added

- `/work`, a built-in user-invoked skill that takes one task from request to a validated, reviewed change: understand, inspect the index, specify, plan, implement (`tdd`, or `diagnosing-bugs` for a bug), validate with `brok verify`, review with `brok review --report` and the `code-review` skill, and summarize. It composes the existing skills, follows the collaboration mode (in `senior` it goes ahead with a plan that stays inside the request, the other modes agree the plan first), asks before scope changes and high-impact actions, never commits, pushes or merges unless asked, never passes `--yes` to `brok verify`, writes no plan or memory files, and reports validation, rule findings and AI review separately, with "not run" for any check that did not run ([guide](docs/skills.md#one-task-start-to-finish-work), [#77](https://github.com/brokspace/brok/issues/77)).
- Collaboration modes: `brok mode list | current | set | clear` picks `junior`, `pleno`, `senior` or `specialist` (`--focus security`, `performance`, ...), for this workspace on this machine (`.brokspace/local.yml`, not committed) or as your default (`--user`). `brok ask`, `brok chat` and `brok skill run` send the policy of the mode in effect to the agent, `--mode`/`--focus` (and `/mode` in `brok chat`) override it for one request, coding agents read it through the new `brok_mode` MCP tool, and the policies live in the new model-invoked `collaboration-mode` skill, which a workspace can override. A mode changes the collaboration policy, not the model, and every mode keeps the same safety and validation rules ([guide](docs/collaboration-modes.md), [#75](https://github.com/brokspace/brok/issues/75)).
- `brok chat` no longer drops turns beyond the last 12 silently: the first turn it sends starts with a note such as `[4 earlier turns not included]`, which brok-agent adds to the turns it leaves out itself (refs [brok-agent#24](https://github.com/brokspace/brok-agent/issues/24)).
- C# (`.cs`) files get syntax-aware chunks like Java: one chunk per namespace, class, record, struct, interface, enum, method, constructor or property (one-line auto-properties stay with the fields around them), with `symbol`, `parent` and `signature`, doc comments and attributes attached. File-scoped namespaces are supported. Existing indexes re-chunk a `.cs` file the next time it changes, or all of them after `brok index --rebuild` (#4).
- `brok review --report [FILE]` writes a deterministic review report: no model, no network, no credentials. `--format json|markdown|sarif` (SARIF 2.1.0), `--head <rev>` reviews `base...head` from git objects without a checkout, `--fail-on <severity>` (default `error`), and `--verify <profile>` runs a validation profile with the approval rules of `brok verify`. Exit codes match `brok verify`: 0, 1 for findings or errors, 2 for usage errors, 3 when a required analyzer could not run. `brok review` without `--report` works as before (#173).
- The first review analyzers: changed files and the definitions they touch; binary, generated and large files marked as not analyzed; credential files and added values that look like secrets, with masked evidence and low confidence when only a pattern matched; source changed without a test change nearby, as a low-confidence note; and the result of `--verify`. An analyzer that cannot run is reported as unavailable, never as passed (#171).
- Review context: `brok review --report` adds the code around the change to the report (`context`), looked up in the existing index of the working tree: definitions of the changed symbols, and tests and other code that mention them, found by name and marked approximate. Bounded by `review.context` in `brok.yml` (symbols, items, bytes, time, `exclude`), deterministic, local, and reported as `partial` or `unavailable` when the index is stale or missing. With `--head` it comes from the base and says so. Optional within report version 1 (#170).
- The `changes` analyzer also finds the definition a change sits in when it is a context line of the hunk, not only when git prints it after `@@` (#170).
- A review evaluation corpus: 43 small synthetic changes with the findings a careful reviewer expects, including guards that must find nothing and known false positives and negatives kept on purpose. A test runs `brok review --report --head` on each in ordinary CI and fails when the precision, recall or location accuracy of a rule drops below the baseline in `corpus.json`, when a guard finds something, when a finding points outside the diff, or when a case's fake secret reaches the report. Model findings are scored against seeded defects, in a manual run that never needs a model in CI. See `docs/pr-intelligence/evaluation.md` (#176).
- The review report gains `files[].additions`, `files[].deletions`, `files[].symbols` and `verification`, all optional within version 1 (#171).

- `brok gc` removes what brok can make again and nothing uses: indexes of repositories that left the workspace, replaced chunk store generations, temporary files and model downloads that stopped over an hour ago, model files the configuration does not use, and the rebuildable folders of workspaces whose project folder is gone (their memories, member clones and any Obsidian vault stay). It only shows the plan and what it would free unless `--apply` (asks first) or `--yes` is given, takes the index lock first, skips what a running brok writes or a program holds open, and `--json` prints the plan or the result (brokspace/brok#74).
- `storage.warn_above_mb` (default 5120) and `storage.warn_reclaimable_mb` (default 1024) in `brok.yml`: `brok doctor` and `brok storage` warn when the workspace or what `brok gc` can free grows past them; 0 turns a warning off. `brok doctor` also shows the workspace size, and `brok storage --json` gains `abandoned_workspaces`, `reclaimable_bytes` and a `kind` for each leftover (brokspace/brok#74).

- The review report contract, version 1: findings with a rule id, severity, confidence, whether a rule observed it or a model proposed it, and a location checked against the reviewed diff. Documented in `docs/pr-intelligence/report.md` with a JSON Schema; `brok review --report` will write it (#169).

### Fixed

- The build with the LanceDB store (`--features lancedb`) failed after lancedb moved to arrow 59 while brok still used arrow 58. brok now uses arrow 59 too.

### Documentation

- Code comments now say where private memories live (`~/.brokspace/workspaces/<id>/memory/`, ADR 0023) and what `index.store: auto` does (Arrow for new indexes, an existing LanceDB index kept, ADR 0021).
- ADR 0024 and `docs/pr-intelligence/discovery.md`: where pull-request review belongs, what it reuses, and its trust boundaries (#168).
- The README and guides cover `brok trust`, what a cloned repository must be approved for, where uninstalling leaves data, and the `brok-dock`, `brok-api-watch` and `brok-obsidian` shards.

## [0.20.2] - 2026-12-04

### Security

- A repository's `brok.yml` could name a model server and folders outside the project, and brok would read them and send what it found, with your global memories, to that server. A server now gets nothing unless it is on your machine, belongs to a company that issues keys, is in your own defaults or you approved it, and links, members and Obsidian vaults outside the project are not read until approved with `brok trust` (GHSA-xhhx-ccjw-888m).
- A symbolic link committed as `.brokspace-memory/` (or a file in it) let brok read Markdown files outside the project as shared memories. Memory folders of a project are no longer followed outside it (GHSA-xhhx-ccjw-888m).
- A `branch` or git URL starting with `-` in `brok.yml` was read by git as an option and could run a command at `brok link sync` or `brok workspace sync`. Such values are refused (GHSA-crh5-9c2g-gpmx).

**After upgrading:** run `brok trust` once in workspaces that use links, members or an Obsidian vault outside the project folder, or a model server elsewhere on your network.

## [0.20.1] - 2026-12-04

### Security

- A shard found in a repository's `.brokspace/shards/` ran without asking. brok now starts a shard only after you installed or approved it on this machine; the new `brok trust` lists what is waiting and approves it ([GHSA-6crj-4458-245v](https://github.com/brokspace/brok/security/advisories/GHSA-6crj-4458-245v)).
- A repository's `brok.yml` could send an API key of yours to a server it chose. A key is now withheld unless the server is on your machine, is the issuer of that key, is in your own defaults, or you approved it with `brok trust` ([GHSA-w6vq-3cfg-w797](https://github.com/brokspace/brok/security/advisories/GHSA-w6vq-3cfg-w797)).

**After upgrading:** shards you installed before are not started until you run `brok trust` once in each workspace, and the same applies to a key sent to your own gateway or proxy. brok-agent itself needs nothing.

### Fixed

- `brok link sync` and `brok workspace sync` could discard uncommitted changes in a repository of yours: when brok's clone of a Git link or member was damaged (an interrupted clone or delete) and sat inside another repository, such as a home folder kept in Git, or when Git variables such as `GIT_DIR` were set, as in a Git hook. Git commands on a clone now act on that clone only, and a damaged one is cloned again.

### Changed

- The workflow documentation covers the experimental local classifier of brok-agent, its limits, and what happens when a question is cancelled ([#167](https://github.com/brokspace/brok/issues/167)).
- The documentation of model workflows has a local-only quick start, how to add a hosted model, the limits and what is not there ([#167](https://github.com/brokspace/brok/issues/167)).

## [0.20.0] - 2026-12-02

### Added

- `goldfish-review` skill: reviews a design document against the live code from a clean session with none of the drafting conversation, so what it assumes without saying shows up as questions. The idea is credited to Google's Elephant and Goldfish Model in `skills/CREDITS.md`; the text is our own.
- `brok skill import <folder or git URL>` copies skills into `.brokspace/skills/`: it lists what it finds, runs nothing, refuses links and oversized skills, replaces an existing skill only with `--force`, and records where each came from ([#333](https://github.com/brokspace/brok/pull/333)).
- `brok workspace sync --rebuild` and `brok link sync --rebuild` build the indexes brok keeps for members and links again.

### Fixed

- After upgrading from brok 0.17 or earlier, an index made with LanceDB no longer looks empty or healthy: `search`, `status` and `doctor` say it cannot be read and name the command that converts it. Indexes of Meta Workspace members and links, which `brok index --rebuild` never reached, are converted with the `sync --rebuild` commands above ([#335](https://github.com/brokspace/brok/issues/335)).

## [0.19.0] - 2026-12-02

### Added

- The project's `.brokspace/` now holds only what describes the project (`brok.yml`, `skills/`, `local.yml`, `.gitignore`, an `id`). The indexes, caches, memories, metrics, logs, runtime files, installed shards and clones of linked workspaces and members live in `~/.brokspace/workspaces/<id>/` (`$BROKSPACE_HOME` changes it), one folder per project, found by the cuid in `.brokspace/id`. A workspace made by an older brok moves by itself the first time a command runs and no brok is running in it (`brok migrate [--dry-run]` does it on request, `BROKSPACE_NO_MIGRATE=1` turns it off); until then it keeps working where it is. What git tracks, a `!/memory/` rule opts in and the Git LFS index stay in the project. `brok doctor` shows where the state is ([ADR 0023](docs/adr/0023-workspace-state-in-the-user-home.md)).

- `brok ask --workflow single|review|panel`: answer with several models when brok-agent 0.7 has orchestration turned on; the steps are printed, and `--json` lists them in the `done` event. Built on brok-sdk 0.4, which also lets `file:changed` name a Meta Workspace member ([#166](https://github.com/brokspace/brok/issues/166)).
- [ADR 0022](docs/adr/0022-orchestration-boundary.md): where model orchestration lives (a module of brok-agent, off by default), who owns its settings and what is left out ([#164](https://github.com/brokspace/brok/issues/164)).
- `llm.roles`: names the provider of a role (`primary`, `planner`, `reviewer`, `synthesizer`) for the model workflows that follow, checked against `llm.providers`; nothing changes until they land ([#165](https://github.com/brokspace/brok/issues/165)).

### Changed

- The socket, token and pid file of the daemon are in the workspace state (`<state>/run/`); `brok logs`, `brok status`, `brok storage` and `brok doctor` print the real locations. A program that built the path `.brokspace/run/brok.sock` itself should use `BROK_ENDPOINT`, which shards already receive. The benchmark harness runs against a home of its own.
- LanceDB is no longer in the default build or the release files: the binary is a quarter of the size and builds several times faster, and building needs no `protoc`. An index made with LanceDB is not touched; `brok index --rebuild` converts it. Who needs LanceDB builds it: `cargo install brok-cli --features lancedb` ([#260](https://github.com/brokspace/brok/issues/260), [ADR 0021](docs/adr/0021-default-chunk-store.md)).

## [0.18.0] - 2026-12-02

### Added

- A skill shard for Forward Deployed Engineers, [brok-fde](https://github.com/brokspace/brok-fde): `/client-discovery`, `/contract-drift` and `/infosec-readiness` with cited evidence ([#262](https://github.com/brokspace/brok/issues/262)).

### Changed

- `index.store: auto` makes new indexes with the built-in (Arrow) store; an index made with LanceDB keeps its store, and `brok status` and `brok doctor` say how to convert it (`brok index --rebuild`). A build without LanceDB no longer deletes such an index when it indexes: it stops and says what to do ([#259](https://github.com/brokspace/brok/issues/259), [ADR 0021](docs/adr/0021-default-chunk-store.md)).
- Searching and writing the built-in (Arrow) store use about half the memory on Linux: 124 MB instead of 249 MB to search 100 000 chunks, because pages that were only read to check the file are handed back ([#309](https://github.com/brokspace/brok/issues/309)).
- The built-in (Arrow) store writes only what changed: saving one file at 100 000 chunks takes 15 ms instead of 0.7 to 4 s, and the index no longer grows with updates. Small pieces are merged, and removed content leaves the disk when its piece is rewritten (at once with `brok index --rebuild`). An index made by an earlier brok is read as it is and converted by its next save, without embedding again; a brok 0.17 or older meeting a converted index rebuilds it, so set `index.store: arrow` and keep one version per workspace ([#308](https://github.com/brokspace/brok/issues/308)).
- Search by meaning in the built-in (Arrow) store uses all cores: on a 20 thread machine, 6 ms instead of 74 ms at 100 000 chunks ([#309](https://github.com/brokspace/brok/issues/309)).

## [0.17.0] - 2026-12-01

### Added

- Switch to a local model when a hosted one runs out: set `llm.fallback` to a provider on this machine, and a question refused by a quota or rate limit is answered there, saying so. Needs brok-agent 0.6 or newer ([brok-agent#82](https://github.com/brokspace/brok-agent/issues/82)).
- A Meta Workspace directory without a Brokspace of its own is indexed by the coordinating workspace and searched with `--scope workspace`; nothing is written in it. `brok workspace add`, `sync` and `brok run` keep the index ([#264](https://github.com/brokspace/brok/issues/264)).

### Fixed

- `brok review` and `brok commit` no longer send changes to files that hold credentials to the model; they name the files they leave out ([GHSA-mcpq-r36h-9ch9](https://github.com/brokspace/brok/security/advisories/GHSA-mcpq-r36h-9ch9)).

## [0.16.0] - 2026-12-01

### Added

- Search finds endpoints and tables: OpenAPI and Swagger files are indexed one operation and one schema at a time, SQL files one `CREATE TABLE` or `CREATE VIEW` at a time. An existing index picks this up for a file when it changes, or at once with `brok index --rebuild` ([#265](https://github.com/brokspace/brok/issues/265)).

### Fixed

- Files that hold credentials (`.env`, private keys and key stores, `.npmrc`, `.netrc`, credential and secrets files) are no longer indexed, so their content cannot reach search results, the model or coding agents. Content indexed by earlier versions leaves search results with the next indexing run; `brok index --rebuild` also removes it from disk ([GHSA-mcpq-r36h-9ch9](https://github.com/brokspace/brok/security/advisories/GHSA-mcpq-r36h-9ch9)).

## [0.15.0] - 2026-12-01

### Added

- A guide to installing brok, the agent, the search model, a local model and the extension on a machine without internet access, with checksum and attestation checks ([#267](https://github.com/brokspace/brok/issues/267)).
- A shard activity log for debugging, off by default: `brok config set debug.shard_log true` records installs, starts, exits and granted permissions in `.brokspace/audit/` ([#263](https://github.com/brokspace/brok/issues/263)).
- `brok workspace export` writes a handover document (Markdown or JSON) with the repositories, shared memories, skills and shards of a workspace: nothing personal unless asked for, secrets masked and this machine's paths rewritten ([#261](https://github.com/brokspace/brok/issues/261)).
- `brok status` and `brok doctor` of an isolated workspace list the links and members still searched from other folders, and `brok init` mentions `brok isolate` ([#272](https://github.com/brokspace/brok/issues/272)).
- `brok init --isolated` sets up an isolated workspace. An isolated workspace takes your default model only if you agree in a terminal, and the model chosen there with `brok setup llm` does not become your default ([#272](https://github.com/brokspace/brok/issues/272)).
- Isolated workspaces: `brok isolate` (this machine) or `isolated: true` in `brok.yml` (everyone) stops global memories and the Obsidian vault from being read or written in a workspace, also by running agents. `brok status` and `brok doctor` show it. Others that link an isolated workspace, or have it as a member, get its code and shared memories, never its private ones, and adding a link or member to an isolated workspace asks first (`--yes`) ([#272](https://github.com/brokspace/brok/issues/272)).

## [0.14.1] - 2026-11-30

### Fixed

- `brok search --scope workspace` applies this workspace's memory settings to everything it returns: searching a Meta Workspace member no longer brings in your global memories or Obsidian vault through the member's configuration ([GHSA-677c-qrmp-c944](https://github.com/brokspace/brok/security/advisories/GHSA-677c-qrmp-c944)).

## [0.14.0] - 2026-11-30

### Added

- `brok verify --json` prints the result as one versioned document, for scripts and CI, and the guide shows a GitHub Actions job ([#76](https://github.com/brokspace/brok/issues/76)). `brok verify` also lists the commands before running them when they are already approved.
- `brok verify --changed` and `--staged` run only the steps whose `paths` match what changed or what is staged, and report the result as partial when steps were skipped ([#76](https://github.com/brokspace/brok/issues/76)).
- `brok verify` runs a project's checks, described in `validation.profiles` in `brok.yml`: each is one program and its arguments, with a time limit. It runs them only after you approve them (or with `--yes`, for CI), shows what passed, failed or could not run, and says so with its exit code ([#76](https://github.com/brokspace/brok/issues/76)).

## [0.13.5] - 2026-11-30

### Fixed

- The Linux x86_64 release build no longer depends on Launchpad answering to add its compiler packages.

## [0.13.4] - 2026-11-30

### Fixed

- On a Windows machine without the Microsoft Visual C++ Redistributable, the install script reported success for programs that could not start. It now checks both and says what to install; the guides list the requirement.

### Changed

- APT and Homebrew are published automatically after a release, and Homebrew's update merges once its install checks pass ([#42](https://github.com/brokspace/brok/issues/42)).

## [0.13.3] - 2026-11-28

### Added

- A weekly check installs the released programs on Linux, macOS and Windows with the install scripts and goes through a first run: setup, search, and a question without a model ([#198](https://github.com/brokspace/brok/issues/198)).
- Release files carry a build provenance attestation, checked with `gh attestation verify <file> --repo brokspace/brok` ([#44](https://github.com/brokspace/brok/issues/44)).

### Changed

- Installing `brok` with Homebrew or APT brings `brok-agent` with it, from the next package update ([#46](https://github.com/brokspace/brok/issues/46)).
- Documentation: installing and upgrading with Homebrew and APT, and a step-by-step guide to adding a source-control provider, including what it cannot do yet ([#111](https://github.com/brokspace/brok/issues/111)).

### Fixed

- `brok upgrade` no longer replaces a brok installed with APT or Homebrew: it shows the package manager's command instead. Before, `/usr/bin/brok` could change while `dpkg` still reported the old version ([#232](https://github.com/brokspace/brok/issues/232)).
- `brok workspace discover` no longer lists the workspace itself ([#233](https://github.com/brokspace/brok/issues/233)).

## [0.13.2] - 2026-11-28

### Fixed

- Searching across a Meta Workspace (`--scope workspace` in `brok search`, the MCP `brok_search` tool and shard searches) searches members by meaning. They fell back to keyword search with `only one environment is allowed per process`. The search model is also loaded once per process instead of once per member ([#228](https://github.com/brokspace/brok/issues/228)).

## [0.13.1] - 2026-11-28

### Fixed

- Stopping a question (Ctrl+C, **Stop** in the editor, or the process ending) tells brok-agent, which closes its request to the model. Before, the model kept generating until the answer was complete, on your machine or on your bill. Needs brok-agent 0.5.3 or newer ([#219](https://github.com/brokspace/brok/issues/219)).

## [0.13.0] - 2026-11-28

### Added

- `brok status --json` reports `readiness`: whether keyword and meaning search, the agent and the model are ready, with one suggested next action and a stable code for it, so editors need not read error text. Only a model server on this machine is contacted (brokspace/brok#201).

### Fixed

- `brok search` no longer says to enable embeddings when they are enabled and search by meaning is not ready yet.
- `brok index` finishing an interrupted run says how many chunks got their vector, instead of only "Indexed 0 files (0 chunks)".
- `brok index --rebuild`, the fix `brok doctor` suggests for an index it cannot read, now works on one: it failed while opening the damaged data.
- `brok status --json` reports an index it cannot read, with `brok index --rebuild` as the next step, instead of failing (brokspace/brok#201).

## [0.12.0] - 2026-11-27

### Changed

- Search works within seconds on a new workspace: indexing first stores the text and keyword index, then computes vectors, saving about once a minute. Interrupting keeps what is done and the next run continues. A partition is searched by meaning once 95% of it has vectors, and `brok status` and `brok doctor` show the progress. The daemon answers searches while embedding and takes over from a `brok index` running beside it. On Linux, memory freed between the passes is handed back to the system, so the peak stays close to a single pass. New and rebuilt indexes work this way; brok 0.11 and earlier rebuild them (brokspace/brok#200, ADR 0018).

### Fixed

- A search on an Arrow index could fail with "No such file or directory" when the index was written at that moment; it now reads the newer data.
- A command run in the moment a daemon is starting waits for it instead of failing with "cannot read .../operator.token", or with an invalid token left behind by a daemon that crashed.

## [0.11.0] - 2026-11-27

### Added

- Shards in Python, TypeScript and Java: a guide to the protocol and packaging (`docs/shards-other-languages.md`) and three working examples in `examples/shards`, tested in CI on Linux and macOS.
- `brok setup agents --dry-run [--json]` lists the files connecting your coding agents would write.

### Changed

- New indexes store vectors as `float16`: about 35% (Arrow) to 49% (LanceDB) less disk for the chunk store, with the same search results in our measurements. Existing indexes keep working and are not rebuilt; `brok index --rebuild` converts one. brok 0.10 and earlier rebuild an index made this way (brokspace/brok#73, ADR 0017).

### Fixed

- `brok review` in a repository without commits reviews the staged files, or says to `git add` them, instead of showing git's error; outside a repository it says so (brokspace/brok#199).
- `ask`, `chat`, `review`, `commit` and `skill run` stop at once, saying what to do, when no shard can answer, instead of waiting for up to 10 minutes. `brok start` no longer fails after a minute when the agent cannot connect: it starts and warns (brokspace/brok#197).
- **Security:** private files under `.brokspace/` (private memories including saved chats, metrics, member and linked repository clones, shard data and bug reports) could be committed to git. New workspaces ignore them and existing ones are repaired by the next command, keeping your own rules; `brok doctor` reports files already tracked. Ignoring does not remove them from git history: see "Private files were committed" in the troubleshooting guide (brokspace/brok#195).
- Semantic search in large workspaces (10 000 chunks or more, LanceDB store) now uses its vector index: it was built with one metric and searched with another, so every search scanned all chunks. In our measurements vector search at 100 000 chunks takes about 9 ms instead of 75, returning 98.9% of the exact results. An existing index is replaced the next time indexing changes something (brokspace/brok#192).
- `brok init` and the daemon refuse a `brok-agent` that says it needs another brok version, keeping the installed one, and `brok doctor` reports a mismatch with `brok upgrade` as the fix (brokspace/brok#46).
- `brok init` without a terminal and without `--yes` no longer writes agent files into your project; the interactive question lists them (brokspace/brok#198).

## [0.10.0] - 2026-11-26

### Added

- `brok doctor` warns when `embeddings.batch_size` is large enough to take gigabytes while indexing on a CPU, and shows how to lower it; it changes nothing itself (brokspace/brok#72).
- `brok storage [--json]` reports the disk a workspace uses per kind of data and per partition, the shared model cache, and leftovers (indexes of removed repositories, replaced chunk store generations, old temporary files). It deletes nothing (brokspace/brok#74).

### Changed

- Built on `brok-sdk` 0.3.1: events waiting to be handled are limited to 32 MiB as well as 256 events, so large events can no longer queue gigabytes (brokspace/brok-sdk#25).
- Semantic indexing uses far less memory on a CPU: `embeddings.batch_size` now defaults to 1 (about 0.5 GB instead of 3.1 GB at peak, and faster). Existing `brok.yml` files that set 16 keep it; see the troubleshooting guide (brokspace/brok#72).
- Faster text search for common words: only the results that are returned get sorted, with the same ranking and scores (brokspace/brok#162).
- Indexing no longer keeps a list of every workspace file in memory while it looks for changes (brokspace/brok#72).

### Fixed

- `brok start` returns once the index service can answer, and commands that reach a daemon that is still starting wait for it, instead of timing out after 60 seconds (brokspace/brok#179).

## [0.9.0] - 2026-11-26

### Added

- A step-by-step guide, `docs/shard-tutorial.md`, builds a complete shard from an empty folder; the shard reference lists the shards made by Brokspace, and its examples and the `write-shard` skill declare a `brok` range that includes current releases.
- `memory.obsidian.read_only` searches a vault brok must never write to, such as the mirror of a remote vault (brokspace/brok#104).
- Obsidian notes for a better graph: `memory.obsidian.names: title` names new notes after their title (the id stays in the note, so renaming the file never breaks updates), notes link related memories as `[[wikilinks]]` and list the files they mention, properties you add are kept, and `brok memory export --obsidian` copies your private and shared memories into the vault (brokspace/brok#103).

## [0.8.0] - 2026-11-26

### Added

- `memory.obsidian.search: vault` searches every Markdown note of your Obsidian vault, read only, alongside your memories: hidden folders and `memory.obsidian.exclude` are skipped, `tags` and `aliases` are searchable, secrets are masked in results, and a size budget keeps large vaults within bounds. Off by default; brok still writes only to the memory folder (brokspace/brok#102).

### Documentation

- New Concepts page: Meta Workspace compared with a monorepo and a Git superproject, repository identity, local-first isolation, provider categories with their real status (available or planned), and step by step adoption.

## [0.7.0] - 2026-11-24

### Added

- The index service answers `SearchRequest` with `scope: workspace` by searching the Meta Workspace members too (`member:path` hits), so shards and agents can search across repositories. Requires `brok-sdk` 0.3.
- Shards learn the Meta Workspace members through `client.context().members` (id, directory, whether the member has a Brokspace of its own), so an agent can search the repositories around its workspace. Requires `brok-sdk` 0.2.

## [0.6.0] - 2026-11-23

### Added

- Meta Workspace foundation: `brok workspace add|list|status|remove|relate|unrelate|discover`
  registers independent repositories as members of a workspace and records
  typed relationships between them (`workspace.members` and
  `workspace.relationships` in `brok.yml`). Opt-in: workspaces without members
  are unchanged. See `docs/meta-workspace.md` (brokspace/brok#108).
- `brok search --scope repository|workspace`: `workspace` also searches the
  members that have their own Brokspace, read-only, and names the member of
  each hit (`member` in `--json`). The default is unchanged.
- The MCP tool `brok_search` accepts `scope: "workspace"` to search member
  repositories, and `brok status` (and `--json`, as `members`) lists them. Both
  only appear or change when a workspace has members.
- `brok doctor` lists the source-control provider with its contract version and
  capabilities, and checks each Meta Workspace member (brokspace/brok#109,
  brokspace/brok#108).
- Meta Workspace members can be git URLs: `brok workspace add <git-url>`
  (`--branch`, `--no-fetch`) clones the repository read only into
  `.brokspace/members/<id>/` and indexes it; `brok workspace sync` pulls and
  re-indexes; `remove` deletes what brok made. URLs with credentials are
  refused (brokspace/brok#108).

### Fixed

- `brok search | head` and other piped commands no longer panic when the reader closes the pipe; brok exits quietly like `grep` does (brokspace/brok#115).

## [0.5.0] - 2026-11-23

### Added

- Source control sits behind a capability-based `SourceControl` contract with
  a provider registry in `brok-core`; Git is the default adapter and behaves
  as before (brokspace/brok#109, ADR 0015).
- Release builds attach Debian packages (`brok_<version>_amd64.deb`, `arm64`)
  next to the standalone binaries, and the new manual workflows publish a
  signed APT repository and update the `brokspace/homebrew-brok` tap. See
  `docs/publishing.md`.
- Obsidian as an optional memory store and second brain: set
  `memory.obsidian.vault` (a local or cloud-synced vault folder) and use
  `--scope obsidian` in `brok memory`, or `scope: "obsidian"` in the MCP
  tools. Notes live in `<vault>/Brokspace/`, are searched with your code and
  are masked for secrets before they are written. A vault that does not exist
  is an error, never created. See `docs/obsidian.md`.

### Changed

- crates.io publishing uses Trusted Publishing (OIDC) instead of a
  `CARGO_REGISTRY_TOKEN` secret, and starts on the release tag but waits for
  the GitHub release to be published.
- The Linux ARM64 build now checks the glibc floor (2.39) like x86_64 does.

## [0.4.1] - 2026-11-14

### Fixed

- An unreadable `shards.lock`, or one written by a newer brok, is no longer
  read as empty and overwritten: installs and removals stop with an error and
  leave the file untouched (`brok shard list` still works). A missing lock is
  still an empty one (#116).
- Saving brok.yml (`brok config set`, `brok link`, editor settings) keeps
  your comments, key order and line endings, and adds new keys in their
  section. A file that cannot be merged safely is written as before.
- The Linux x86_64 binary ran only on the newest distributions: it was built
  on `ubuntu-latest` and needed its glibc (2.43) and libssl 3. It is now built
  on Ubuntu 20.04 with OpenSSL and libstdc++ linked in, so it runs on glibc
  2.31 and newer (Ubuntu 20.04+, Debian 11+). The release fails if it needs
  more. See `scripts/build-linux-compat.sh`.

### Added

- Cargo feature `vendored-openssl` on `brok-cli`: builds OpenSSL into the
  binary instead of using the system libssl.

## [0.4.0] - 2026-11-03

### Added

- Local metrics: searches, answers, indexing runs and failed commands are
  recorded in `.brokspace/metrics/` (timings and counts only, never queries or
  content; nothing leaves the machine). `brok stats [--days N] [--json]` shows
  latencies (p50, p95), failures and the latest errors. `metrics.enabled` and
  `metrics.retention_days` in brok.yml.
- `brok bug`: a report with versions, OS, `brok doctor`, metrics, the end of
  the log and brok.yml (secrets masked, home directory as `~`), saved to
  `.brokspace/reports/`, and a prefilled issue form opened in the browser.
  `--repo brok|brok-agent|ide`, `--json` for editors.
- `brok doctor --json`, and doctor checks linked workspaces.
- docs/troubleshooting.md: common problems, metrics and bug reports.

## [0.3.0] - 2026-11-02

### Added

- Memory: decisions, facts, notes, handoffs and chat sessions kept between
  sessions as Markdown files, private (`.brokspace/memory/`), shared with the
  team (`.brokspace-memory/`, committed) or global (every workspace). Search
  includes them; `brok memory add | list | search | show | forget`; MCP tools
  `brok_memory_save`, `brok_memory_search` and `brok_memory_recent`. Secrets
  are masked before anything is saved. See docs/memory.md.
- Linked workspaces (`workspace.links`): the services and libraries a
  workspace depends on, as a path or a git URL, searched with it (results like
  `../checkout/src/orders.ts`, labeled `@checkout`). `brok link add | list |
  sync | remove`; git links are cloned and indexed in `.brokspace/links/`.
- `brok config get | set | unset`: read and change `brok.yml` with validation.
- `brok status --json` reports `links` and `memory`.

### Changed

- Search ranks every partition, linked workspace and memory together, with
  a text relevance that compares across indexes (the share of the query's
  terms a chunk contains, relative to the best match in its index). A strong
  match in another submodule or a linked workspace now beats a weak one in
  the current partition; before, each partition's best hit scored the same.

## [0.2.4] - 2026-11-01

### Added

- JSON output for editors and scripts: `brok status --json` (workspace,
  daemon, index, LLM and shards in one document; `{"initialized": false}`
  outside a workspace) and `--json` on `brok ask`, `brok review` and
  `brok skill run`, streaming one event per line (`chunk`, then `done` with
  the sources). See docs/integrations.md.
- `brok ask --history <file>`: follow-up questions with the conversation so
  far, for chat interfaces built on the CLI.

### Fixed

- "Starting brok in the background" goes to stderr, so `brok ask ... > file`
  and JSON readers get only the answer on stdout.

## [0.2.3] - 2026-10-30

### Changed

- Machines without a GPU get a model one size smaller (`brok init`,
  `brok setup llm`): `qwen2.5-coder:3b` with 16 GB, `qwen2.5-coder:7b` with
  32 GB. On a laptop CPU a 7B model needs 3 to 5 minutes per review; 3B is
  about twice as fast. With an NVIDIA GPU or Apple Silicon nothing changes.

### Fixed

- A shard whose `shard.json` was saved with a byte order mark (Notepad,
  Windows PowerShell 5.1) is no longer ignored as malformed (brok-sdk 0.1.2).

## [0.2.2] - 2026-10-30

### Added

- `brok upgrade`: shows what changed since your version (from this
  changelog), downloads the new `brok` and `brok-agent`, verifies their
  checksums, swaps them in (also on Windows, where a running program cannot
  be overwritten) and restarts brok in every workspace where it was running.
  `brok upgrade --check` only reports; `--to <version>` picks a version.
  Installs made with Cargo are pointed to `cargo install` instead.
- `brok doctor` says when a newer brok is available.
- Each workspace's copy of `brok-agent` is refreshed when brok starts and the
  agent next to `brok` is newer, so upgrades reach every workspace.

### Fixed

- `brok stop` (and `brok restart`) return only after the daemon process has
  exited, not when it stops listening: replacing `brok.exe` right after a
  stop (an upgrade) no longer fails with "file in use" on Windows.

## [0.2.1] - 2026-10-30

### Changed

- Lock files (`pnpm-lock.yaml`, `package-lock.json`, `npm-shrinkwrap.json`,
  `go.sum`, plus `*.lock` as before) are not indexed by default: in a small
  NestJS project `pnpm-lock.yaml` alone was 64% of the chunks and the top
  search hit, and indexing took 5x longer.
- JavaScript and TypeScript functions written as `const name = () => ...`
  (or wrapped, like `memo(() => ...)`) are indexed as functions with their
  name, instead of anonymous preamble code.
- `brok review` sends the diff first and a self-contained instruction last,
  so local models review instead of asking for a spec.
- Answers wait up to 10 minutes for the first word, with a spinner: a 7B
  model on a laptop CPU needs minutes to read a review prompt. The 3-minute
  limit still applies between words.
- `brok bus tail` shows the time of day instead of epoch milliseconds.

### Fixed

- Claude Code (VS Code / JetBrains extension) and Cursor are detected from
  their settings folder in the home directory, so `brok init` and
  `brok setup agents` set them up without a `claude` command on `PATH`.
- Saving `brok.yml` (`brok setup llm`, `brok setup sync`, `brok init`) keeps
  the explanatory comments of the template.
- `brok mcp` ignores a byte order mark at the start of a message.
- Hints point to `brok start` / `brok restart` instead of the foreground
  `brok run` (`brok doctor`, `brok shard install`, `brok shard new`).

## [0.2.0] - 2026-10-25

### Added

- `brok start`, `stop`, `restart` and `logs`: the daemon runs in the
  background; `ask`, `chat`, `review`, `commit` and `skill run` start it on
  demand and wait until the agent is ready.
- `brok chat`: conversations with follow-up questions, `/skill`, `/clear`.
- `brok review` (uncommitted, `--staged` or `--base <ref>`) and
  `brok commit` (Conventional Commits message from the staged diff, then
  commit), plus the built-in `commit-message` skill.
- Workspaces made of several independent git repositories: nested
  repositories become hot partitions like submodules.
- The daemon catches up on changes made while it was stopped.
- `brok completions <shell>`.
- User-level defaults: the embedding model is cached once per user and the
  LLM chosen with `brok setup llm` applies to every new workspace.

### Fixed

- Piping `brok ask` no longer hangs on Windows when it starts the daemon.

## [0.1.1] - 2026-10-24

### Fixed

- Windows: `brok.exe` declares long path awareness, so LanceDB writes work in
  deep workspaces when long paths are enabled; `brok doctor` explains how to
  enable them.

### Documentation

- Manual install steps for Windows machines whose antivirus blocks the
  install script.

## [0.1.0] - 2026-10-24

### Added

- `brok init`, `index`, `search`, `ask`, `run`, `status`, `setup`, `shard`,
  `model` and `bus` commands.
- AST chunking with tree-sitter (Rust, Python, JavaScript, TypeScript/TSX,
  Go, Java); heading-aware Markdown and block chunking for other text.
- Apache Arrow chunk schema with LanceDB and memory-mapped Arrow IPC stores.
- Code-aware BM25 and hybrid search with Reciprocal Rank Fusion.
- Local `nomic-embed-text-v1.5` embeddings on ONNX Runtime (CPU, CUDA,
  CoreML, DirectML).
- Hot (submodule) / cold (root) partitions with federated search.
- Local event bus over Unix sockets / named pipes with token
  authentication, manifest-based topic ACLs and request/reply routing.
- Shard registry, installer (git or local, checksum-verified releases),
  scrubbed environments and a restarting supervisor.
- Sync target configuration for S3, Cloudflare R2, MinIO and Git LFS.
- Guided `brok init` (workspace, agent, search model, local LLM, first index,
  coding agents) and `brok doctor` with fix suggestions.
- `brok setup llm`: detects Ollama and LM Studio, recommends a model sized to
  the machine's memory and can download it; `brok setup agents` and
  `brok setup sync`.
- Agent skills: 19 built-in skills (engineering and productivity buckets),
  `brok skill list|show|run|new|export`, workspace overrides in
  `.brokspace/skills/`, and skill shards (`"skills"` in `shard.json`,
  `entrypoint` now optional).
- `brok mcp`: Model Context Protocol server with `brok_search` and
  `brok_status` for Claude Code, Cursor, VS Code / Copilot and Codex.
- `brok shard new` (from the template, or `--skills-only`).
- One-line installers for macOS/Linux and Windows.

### Project

- Development lifecycle adopted from [mattpocock/skills](https://github.com/mattpocock/skills):
  `AGENTS.md` (with `CLAUDE.md` pointing to it), `GLOSSARY.md`, `SCOPE.md`,
  `.out-of-scope/` decision records and architecture decision records in
  `docs/adr/`.
- Issue triage state machine (`needs-triage`, `needs-info`, `ready-for-agent`,
  `ready-for-human`, `wontfix`) documented in `docs/agents/`, with workflows
  that label new issues and close unanswered `needs-info` issues after 14 days.
- Bug and idea issue forms, a pull request template with a risk section, and
  `CODEOWNERS`.
- "How work flows" section in `CONTRIBUTING.md`.
