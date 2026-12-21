<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/assets/brokspace-on-dark.svg">
    <img src="https://raw.githubusercontent.com/brokspace/brok/staging/.github/assets/brokspace.svg" alt="Brokspace" height="88">
  </picture>
</p>
<p align="center"><b>Local-first search, agents and skills for every developer.</b></p>
<p align="center">
  <a href="https://github.com/brokspace/brok/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/brokspace/brok?sort=semver"></a>
  <a href="https://github.com/brokspace/brok/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/brokspace/brok/ci.yml?branch=staging&label=CI"></a>
  <a href="#license"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue"></a>
  <a href="https://github.com/brokspace/brok/blob/staging/docs/integrations.md"><img alt="MCP compatible" src="https://img.shields.io/badge/MCP-compatible-5A4BE6"></a>
  <a href="https://github.com/brokspace/brok/blob/staging/SCOPE.md"><img alt="Local-first" src="https://img.shields.io/badge/local--first-yes-2EA043"></a>
</p>

Brokspace (`brok`) makes any development workspace, from a side project to a
corporate monorepo with dozens of submodules, instantly searchable and
agent-ready. One command sets everything up; nothing leaves your machine
unless you choose a hosted model.

```console
$ brok init
[1/6] Workspace        ✓ Created .brokspace
[2/6] Agent            ✓ Installed brok-agent 0.8.0
[3/6] Semantic search  ✓ Embedding model ready
[4/6] Local LLM        ✓ Found Ollama with 3 model(s): brok ask will use qwen2.5-coder:7b
[5/6] Index            ✓ Indexed 1 284 files (9 912 chunks)
[6/6] Coding agents    ✓ Claude Code: MCP server registered in .mcp.json, 21 skills in .claude/skills

$ brok search "where do we validate jwt tokens"
0.97 services/auth/src/jwt.rs:42-77 function validate_token
```

## Where to start: your editor

Brokspace is meant to be used from your editor. The
[Brokspace extension](https://github.com/brokspace/vscode) runs in VS Code and,
through Open VSX, in Cursor, Windsurf and other VS Code based editors: the
**Brokspace** button opens the sidebar with chat, memory, skills, shards, the
level menu and a getting-started checklist, and it offers to download `brok`
when it is missing. The `brok` CLI below is optional: use it if you live in a
terminal, or to wire Brokspace into scripts, CI and other tools.

Already in Claude Code, Codex, OpenCode or Gemini CLI? Install the `brokspace`
skill and ask your agent to use Brokspace:
`brok skill export --skill brokspace --agent claude` (or `codex`, `opencode`,
`gemini`; add `--global` for every project). See
[the brokspace skill](https://github.com/brokspace/brok/blob/staging/docs/skills.md#brokspace-from-any-agent-the-brokspace-skill).

Brokspace Hub, the catalog of shards and integrations, is an Alpha version: see
[Brokspace Hub](https://github.com/brokspace/brok/blob/staging/docs/shards.md#brokspace-hub). Brokspace Desktop and a floating app are planned
([Desktop and floating launcher](https://github.com/brokspace/brok/issues/376));
they are not available yet.

## What you get

- **Search that understands code.** Functions, classes and sections are
  indexed whole (tree-sitter: Rust, Python, JavaScript, TypeScript, Go, Java
  and C#), found by meaning or by name, across every git submodule. Works offline; works without any LLM.
- **Your coding agent, Brokspace-aware.** `brok setup agents` gives Claude
  Code, Cursor, VS Code / Copilot and Codex `brok_search` and memory tools
  (MCP) and a set of proven engineering **skills**.
- **Memory that lasts.** Decisions, facts and chat sessions are remembered
  between sessions (privately, shared with your team through git, or for all
  your workspaces) and found with your code.
- **Linked workspaces.** Working on the `user` service? Link the `checkout`
  service it calls, on disk or as a git URL: answers know about both.
- **A Meta Workspace for many repositories.** Register them as members, even
  folders you must not write to, search across them and hand the whole setup
  to the next engineer.
- **Client work kept apart.** Isolate a workspace so nothing personal or from
  another project reaches it. Files that hold credentials are never indexed.
- **A local LLM in one step.** `brok setup llm` sizes a model to your machine
  and wires up Ollama or LM Studio. Hosted models work too, and when one runs
  out of quota the local one can answer instead.
- **Checks you approve.** `brok verify` runs your project's own format, lint
  and test commands, on everything or on what changed. WebAssembly checks run
  sandboxed; native ones can have their writes limited on Linux
  ([what that covers](https://github.com/brokspace/brok/blob/staging/docs/configuration.md#confinement)).
- **Reviews you can gate on.** `brok review --report` writes a deterministic
  report (JSON, Markdown or SARIF) for people, scripts and CI, optionally with
  your model's findings as hypotheses.
- **Levels.** Tell agents how much autonomy they get: Guided, Copilot or
  Autonomous ([levels](https://github.com/brokspace/brok/blob/staging/docs/levels.md)). A level never relaxes security or
  grants permissions.
- **Shards: build your own integrations.** Small event-driven programs that
  react to your workspace (a change, a question, a review) with only the
  permissions they declare. Scaffold one with `brok shard new`.
- **Skills: share your team's workflows.** Write a `SKILL.md` once, use it in
  every agent and on your local LLM; publish a set as a skill shard.

Simple by design: zero required configuration, sensible defaults, one file
(`.brokspace/brok.yml`) when you want to change something.

## Install

**macOS / Linux**

```sh
curl -fsSL https://raw.githubusercontent.com/brokspace/brok/main/scripts/install.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/brokspace/brok/main/scripts/install.ps1 | iex
```

**Homebrew** (macOS and Linux): `brew install brokspace/brok/brok` and, for
the default agent, `brew install brokspace/brok/brok-agent`.

**APT** (Debian and Ubuntu): add the repository as shown in
[Getting started](https://github.com/brokspace/brok/blob/staging/docs/getting-started.md#1-install-brok), then
`sudo apt install brok brok-agent`.

On Windows both programs need the
[Microsoft Visual C++ Redistributable](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist)
(x64). Most machines have it, and the script says when it is missing.

Managed (corporate) Windows machines often block downloaded scripts. Then
install by hand: download `brok-windows-x86_64.exe` and
`brok-agent-windows-x86_64.exe` from the
[latest release](https://github.com/brokspace/brok/releases/latest) and the
[agent release](https://github.com/brokspace/brok-agent/releases/latest),
check them against the `.sha256` files, rename them to `brok.exe` and
`brok-agent.exe`, and put both in one folder on your `PATH`.

Both install `brok` and `brok-agent` (checksums verified). Prebuilt
binaries: Linux x86_64 (glibc 2.31 or newer) and arm64, macOS Apple Silicon, Windows x86_64, and macOS
Intel (text search only: ONNX Runtime has no Intel Mac build). Prefer Cargo?
Both are on crates.io: `cargo install brok-cli brok-agent` (needs a C compiler
and `protoc`). Without local embeddings (text search only, no ONNX Runtime):
`cargo install brok-cli --no-default-features --features ast,wasm`, then
`cargo install brok-agent`. On Linux with glibc older than 2.38 (Ubuntu 22.04,
Debian 12 and older) the full Cargo build fails to link ONNX Runtime: use a
release binary, Homebrew or APT (built for glibc 2.31), or that build.

## Quick start

```sh
cd your-project              # one repo, or a folder holding many repos
brok init                    # guided setup, ~1 minute plus downloads
brok search "how does X work"
brok ask "how is a refresh token rotated?"   # starts brok in the background
```

Then, in your coding agent: `/ask-brok` to pick a workflow, `/grill-me`
before a big change, or just ask it to "use brok_search".

`brok doctor` checks everything and tells you how to fix what is missing.
New here? Follow the **[getting started guide](https://github.com/brokspace/brok/blob/staging/docs/getting-started.md)**.

## A day with brok

```sh
brok start                       # once a day (or let `brok ask` start it): live indexing in the background
brok chat                        # think through a change with follow-up questions
brok review                      # AI review of your uncommitted changes (or --staged, --base main)
git add -p && brok commit        # Conventional Commits message from the staged diff, then commit
brok skill run tdd "add retry to the http client"
brok stop                        # when you are done
```

The index follows you: edits, commits, pulls and branch switches are picked
up within seconds, and `brok start` catches up on anything that changed
while it was off. The embedding model and your LLM choice are shared by all
your workspaces, so `brok init` in the next project takes seconds.

## Everyday commands

| Command | What it does |
|---|---|
| `brok init [--yes]` | Guided setup: workspace, agent, search model, local LLM, index, coding agents |
| `brok search <query> [-n N] [--json]` | Hybrid search (semantic + keywords) |
| `brok ask <question> [-p provider]` | Answer from your LLM, grounded in your code, with sources |
| `brok chat [--skill name]` | Conversation with follow-ups (`/skill`, `/clear`, `/exit`) |
| `brok review [--staged \| --base main]` | Code review of your changes with the `code-review` skill |
| `brok review --report [FILE] [--format json\|markdown\|sarif]` | Deterministic review report, no model or network: secrets, credential files, untested changes, optional checks, and context from the index ([details](https://github.com/brokspace/brok/blob/staging/docs/pr-intelligence/report.md#running-a-review)) |
| `brok review baseline init\|update\|list\|check` | Keep the accepted findings (made-up credentials in tests) that a review leaves out of its counts and its gate: only what you name is accepted, and a review reads the file from its base revision ([details](https://github.com/brokspace/brok/blob/staging/docs/pr-intelligence/README.md#accept-known-findings-the-baseline)) |
| `brok work <task> [--read-only]` | Hand the planning steps (understand, inspect, specify, plan) to a coding agent switched on in brok-agent; it changes nothing |
| `brok commit [--yes \| --print]` | Commit message for the staged changes, then commit |
| `brok start` / `stop` / `restart` / `logs -f` | The background daemon (bus, live indexing, agent) |
| `brok isolate` | Keep this workspace apart: no global memories or Obsidian vault in it |
| `brok level list \| current \| set \| clear` | [Level](https://github.com/brokspace/brok/blob/staging/docs/levels.md): `guided` (1), `copilot` (2) or `autonomous` (3), for this workspace or as your default |
| `brok workspace export` | A handover document: repositories, shared memories, skills and shards |
| `brok verify` | Your project's checks from `brok.yml`, run after you approve them |
| `brok trust` | Approve what a repository asks of your machine: shards to run, keys and questions to send, folders to read |
| `brok status` / `brok doctor` | What is indexed and running / health check with fixes |
| `brok stats [--days N]` | Local metrics: search and answer latency, indexing, recent errors |
| `brok usage [--days N] [--json]` | Tokens the model providers reported for answers, per model and per day (local metrics, counts only) |
| `brok storage [--json]` | Disk used per kind of data and partition, and what is left over (read only) |
| `brok gc [--apply \| --yes] [--json]` | Shows what is left over and what removing it frees; `--apply` removes it after asking, `--yes` without asking |
| `brok bug` | A bug report with diagnostics (secrets masked) and a prefilled issue |
| `brok upgrade [--check]` | Upgrade brok and brok-agent to the latest release, with what changed |
| `brok index [--rebuild]` | Re-index (incremental; the daemon does it automatically) |
| `brok memory add \| list \| search \| show \| confirm \| forget` | What Brokspace remembers between sessions |
| `brok pack <task> [--path P] [--symbol S] [--max-tokens N]` | A [Context Pack](https://github.com/brokspace/brok/blob/staging/docs/memory.md#context-packs): the code, decisions, conventions and risks for one task |
| `brok memory decisions [search \| show]` | Why the code is this way: decision memories and ADR files |
| `brok timeline [--since D] [--until D] [--path P] [--kind K]` | How it got this way: the [timeline](https://github.com/brokspace/brok/blob/staging/docs/memory.md#timeline) of decisions, knowledge, commits and pull requests |
| `brok insights [--scope PATH]` | Where knowledge is thin: optional [insights](https://github.com/brokspace/brok/blob/staging/docs/memory.md#insights) you turn on, dismiss, save or turn into memories |
| `brok link add \| list \| sync \| remove` | Workspaces this one depends on (a path or a git URL) |
| `brok config get \| set \| unset` | Read and change `brok.yml` |
| `brok setup llm \| agents \| sync` | Local LLM, coding agent integrations, index mirroring |
| `brok sync push \| pull \| status \| plan \| history \| restore` | Share the index through S3, R2 or MinIO (manual; see [integrations](https://github.com/brokspace/brok/blob/staging/docs/integrations.md#sharing-the-index-brok-sync)) |
| `brok skill list \| show \| run \| new \| export` | Agent skills |
| `brok shard new \| install \| list \| info \| remove` | Shards |
| `brok shard submit <github-url>` | List a public GitHub repository on Brokspace Hub as a Community package: no account, no login, no token (see [Publishing](https://github.com/brokspace/brok/blob/staging/docs/shards.md#publishing)) |
| `brok hub login \| logout \| whoami \| status` | Sign in to Brokspace Hub, to publish from an account (`brok shard publish`), with an access token kept in the keyring (see [Brokspace Hub](https://github.com/brokspace/brok/blob/staging/docs/shards.md#signing-in-brok-hub)) |
| `brok pocket new \| check \| build \| preview` | Pocket Contexts: create, check and compile curated micro-contexts, and preview what a pack would take from them (see [Pocket Context](https://github.com/brokspace/brok/blob/staging/docs/pocket-context.md)) |
| `brok recommend [--json]` | Skills and shards that fit this workspace, worked out locally; installs nothing |
| `brok daemon token [--rotate]` | The bearer token for the opt-in, read-only HTTP endpoint on `127.0.0.1` (`runtime.http.enabled` or `brok run --http-port`) for editor plugins ([HTTP endpoint](https://github.com/brokspace/brok/blob/staging/docs/http-endpoint.md)) |
| `brok mcp` | MCP server for coding agents (started by them) |
| `brok completions <shell>` | Shell completions (bash, zsh, fish, powershell) |
| `brok run` / `brok bus tail \| emit` | Foreground daemon / watch and inject events (shard development) |
| `brok model download \| status` | Embedding model |

## Guides

| | |
|---|---|
| **[Getting started](https://github.com/brokspace/brok/blob/staging/docs/getting-started.md)** | **Step by step: install, first workspace, daily use, configuration, troubleshooting** |
| [Concepts](https://github.com/brokspace/brok/blob/staging/docs/concepts.md) | Meta Workspace vs monorepo, providers, local-first isolation, what is available and planned |
| [Meta Workspace](https://github.com/brokspace/brok/blob/staging/docs/meta-workspace.md) | Coordinate several repositories: members, relationships, scoped search |
| [Local LLM setup](https://github.com/brokspace/brok/blob/staging/docs/local-llm.md) | Ollama / LM Studio, which model fits your machine |
| [Installing without internet](https://github.com/brokspace/brok/blob/staging/docs/offline.md) | Copy and check the files, then work with no network |
| [Memory and linked workspaces](https://github.com/brokspace/brok/blob/staging/docs/memory.md) | What Brokspace remembers, and the workspaces yours depends on |
| [Obsidian](https://github.com/brokspace/brok/blob/staging/docs/obsidian.md) | Use an Obsidian vault (local or cloud-synced) as memory and second brain |
| [Token-efficient reads](https://github.com/brokspace/brok/blob/staging/docs/token-efficiency.md) | Read policy, focused packs, the large-read hook and measured results, all local |
| [Integrations](https://github.com/brokspace/brok/blob/staging/docs/integrations.md) | Coding agents (MCP + skills), LLMs, storage |
| [Troubleshooting](https://github.com/brokspace/brok/blob/staging/docs/troubleshooting.md) | Doctor, logs, metrics, common problems and reporting bugs |
| [Skills](https://github.com/brokspace/brok/blob/staging/docs/skills.md) | Built-in workflows, writing and sharing skills |
| [Write your first shard](https://github.com/brokspace/brok/blob/staging/docs/shard-tutorial.md) | A complete shard, step by step |
| [Shards](https://github.com/brokspace/brok/blob/staging/docs/shards.md) | Build event-driven integrations, `shard.json` reference |
| [Shards in Python, TypeScript and Java](https://github.com/brokspace/brok/blob/staging/docs/shards-other-languages.md) | The protocol, working examples and packaging |
| [PR Intelligence](https://github.com/brokspace/brok/blob/staging/docs/pr-intelligence/README.md) | Review a change locally, in CI or on every GitHub pull request: privacy, setup, limits |
| [Configuration](https://github.com/brokspace/brok/blob/staging/docs/configuration.md) | Every `brok.yml` key |
| [Architecture](https://github.com/brokspace/brok/blob/staging/docs/architecture.md) | How indexing, search and the bus work |
| [Developer experience roadmap](https://github.com/brokspace/brok/blob/staging/docs/dx/README.md) | The current priority: audit, journeys, specifications and diagrams |

## How it works

```text
            coding agents ──MCP──┐        ┌── brok ask / skill run / bus
                                 ▼        ▼
   ┌──────────────────────── brok run: local event bus ─────────────────────┐
   │  index service          brok-agent               your shards          │
   │  hybrid search          git change tracking      (sandboxed, with     │
   │  hot/cold partitions    review · RAG · skills     declared topics)    │
   └──────┬──────────────────────────┬───────────────────────────────────────┘
          ▼                          ▼
   ~/.brokspace (index)       Ollama / LM Studio / hosted LLM
```

Code is chunked along its syntax tree, embedded locally
(`nomic-embed-text-v1.5` on ONNX Runtime by default; `Qwen3-Embedding-0.6B`, multilingual and
code aware, is opt-in) and stored in memory-mapped Arrow files
(LanceDB for older indexes, in a build that has it) next to a BM25 index; search fuses both rankings.
Each git submodule is its own small *hot* database, so changes stay cheap and
searches favour the code you are working in. Details in
[docs/architecture.md](https://github.com/brokspace/brok/blob/staging/docs/architecture.md).

## Repositories

| Repository | Purpose |
|---|---|
| [`brok`](https://github.com/brokspace/brok) | This repo: CLI, event bus, indexer, shard runtime, built-in skills |
| [`brok-sdk`](https://github.com/brokspace/brok-sdk) | Protocol, `shard.json` schema and client library for shards |
| [`brok-agent`](https://github.com/brokspace/brok-agent) | The default shard: change tracking, review, answers, skills |
| [`vscode`](https://github.com/brokspace/vscode) | Brokspace for VS Code and compatible editors |
| [`brok-fde`](https://github.com/brokspace/brok-fde) | Skills for Forward Deployed Engineers: discovery, contract drift, security review drafts |
| [`brok-dock`](https://github.com/brokspace/brok-dock) | Skills that map and start the local infrastructure of your repositories |
| [`brok-api-watch`](https://github.com/brokspace/brok-api-watch) | Warns which Meta Workspace members an API change may affect |
| [`brok-obsidian`](https://github.com/brokspace/brok-obsidian) | Mirrors a remote Obsidian vault into a read-only copy, and the Brokspace plugin for Obsidian |
| [`brok-pocket`](https://github.com/brokspace/brok-pocket) | Starter Pocket Contexts and the `train-pocket` skill |
| [`brokspace-skill`](https://github.com/brokspace/brokspace-skill) | The `brokspace` skill as a shard, to pin a version |
| [`brok-shard-template`](https://github.com/brokspace/brok-shard-template) | Template for your own shard |
| [`example-nestjs`](https://github.com/brokspace/example-nestjs) | A NestJS project set up with Brokspace, to try it in minutes |

## Security

The bus is local-only and token-authenticated; every shard is limited to the
event topics its manifest declares, starts with a scrubbed environment, and
its requested permissions are shown before install. File system and network
permissions are declared and shown for consent; on Linux you can have the OS
enforce them with Landlock (`runtime.shard_sandbox: auto`, off by default, see
[shards](https://github.com/brokspace/brok/blob/staging/docs/shards.md#os-sandbox-linux) and
[ADR 0030](https://github.com/brokspace/brok/blob/staging/docs/adr/0030-landlock-for-shard-permissions.md)), and brok says what is
and is not enforced. Install shards you trust.

A cloned repository brings its own `.brokspace/`. Its shards do not run, its servers get no key or question,
and folders outside it are not read until you approve them with
[`brok trust`](https://github.com/brokspace/brok/blob/staging/docs/configuration.md#where-your-keys-questions-and-files-may-go). See [SECURITY.md](https://github.com/brokspace/brok/blob/staging/SECURITY.md).

## Contributing

Brokspace is built with the workflow it ships: issues are triaged with a
small label state machine, changes go through spec, tickets, test-first
implementation and review. Start with [CONTRIBUTING.md](https://github.com/brokspace/brok/blob/staging/CONTRIBUTING.md),
[SCOPE.md](https://github.com/brokspace/brok/blob/staging/SCOPE.md) and [GLOSSARY.md](https://github.com/brokspace/brok/blob/staging/GLOSSARY.md); questions go to
[Discussions](https://github.com/brokspace/brok/discussions).

## License

Licensed under the [MIT license](https://github.com/brokspace/brok/blob/staging/LICENSE). Releases up to v0.26.0 remain available under `MIT OR Apache-2.0`.

The [VS Code extension](https://github.com/brokspace/vscode) is licensed under MIT only.

## Support the project

If Brokspace saves you time finding your way around a codebase, or gives your coding agents better context, consider giving the repository a star on GitHub. It helps other developers find it.
