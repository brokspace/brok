# 0020. Isolated workspaces: one client's data stays in that client's workspace

- **Status**: Accepted
- **Date**: 2026-11-30

## Context

brokspace/brok#272: an engineer who serves several clients keeps their workspaces on one machine. These
things cross between workspaces:

| What | How it crosses |
|---|---|
| Global memories | `memory.global` is `true` by default; the CLI, the editor and coding agents (`brok_memory_save`) can write one from any workspace |
| Obsidian vault | every workspace that names it reads and writes it |
| Default model | `brok init` applies the model chosen with `brok setup llm` to every new workspace |
| Linked workspaces | their code, shared memories and, for a local workspace, private memories are searched (documented; `memory: false` turns memories off) |
| Meta Workspace members | their code and their private and shared memories are searched with `--scope workspace` |

Setting `memory.global: false` and naming no vault covers the first two for what a workspace itself reads
and writes. The setting is easy to miss, lives in a file that may be committed to a client's repository,
and says nothing about the other rows. Until brok 0.14.1, a member was also searched with its own memory
settings, so it could bring back global memories the searching workspace had turned off
([GHSA-677c-qrmp-c944](https://github.com/brokspace/brok/security/advisories/GHSA-677c-qrmp-c944)).

## Decision

1. **One setting, `isolated`.** An isolated workspace reads and writes only its own private and shared
   memories: no global memories and no Obsidian vault, from the CLI, the agent, the editor and MCP alike.
2. **Stricter wins.** It can be turned on in `brok.yml` (a team requires it) and in a file in
   `.brokspace/` that git ignores (the engineer requires it without touching the client's repository).
   Neither can turn it off when the other turns it on. `brok isolate [--off]` writes the local file.
3. **Both directions.** A workspace that links an isolated one, or has it as a member, may search its code
   and shared memories, because someone registered it on purpose, and never its private memories.
4. **The searching workspace decides** about the user's own memories: every result obeys its settings,
   whatever the settings of the link or member it came from.
5. **Leaving is visible.** In an isolated workspace, `brok link add` and `brok workspace add` say that
   they bring another folder's content into this one and ask (`--yes` without a terminal).
6. **Model.** `brok init --isolated` does not apply the user's default model: it shows it and asks.
7. **Shown.** `brok status`, `brok status --json` (`isolated`) and `brok doctor` say when a workspace is
   isolated, and the editor shows it.
8. **Defaults unchanged.** Workspaces behave as before unless isolation is turned on. Coding agents may
   still save global memories in a workspace that is not isolated; changing that is a separate decision.

## Consequences

- It is not a sandbox: shards and coding agents run with the user's permissions and can read files.
- Which model providers a client allows is not covered: choosing a provider stays with the user, and
  routing rules belong to orchestration (brokspace/brok-agent#54).
- What was already saved as a global memory stays global; `brok memory list --scope global` shows it.
- `isolated` is a new `brok.yml` key: an older brok stops on it as an unknown field
  ([0014](0014-meta-workspace-extends-linked-workspaces.md)). The local file is ignored by an older brok,
  which then does not isolate: `brok doctor` in the newer version is the way to check.
- Work, in order: the setting, its two sources and memory reads and writes; links and members; `brok init
  --isolated` and documentation; the extension.
