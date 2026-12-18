# 0047. MCP integrations: a vetted reference registry, `brok integration`, and brok.yml as the single source of truth

- **Status**: Accepted (maintainer decision, 2026-12-18)
- **Date**: 2026-12-18
- Issue: brokspace/brok#87, part of the epic brokspace/brok#426. The Hub side is Hub ADR 0037 (the registry), built on Hub ADR 0035 (`integration.json`) and 0036 (the integration review). Related: brokspace/brok#420 (secret store), brokspace/brok#421 and #6 (grants are consent, not protection).

## Context

Developers wire MCP servers (issue trackers, databases, vendor APIs) into each coding agent by hand: a different file and syntax for Claude Code, Cursor, VS Code and Codex, often with a token pasted into a file that gets committed. Brokspace already writes its own MCP server into those files (`brok setup agents`) and already asks before anything a repository configures runs on the user's machine (`brok trust`). Installable integration packages from any publisher would add supply-chain risk the project does not need yet (platform concepts review, 2026-12-05).

## Decision

1. **A vetted reference registry, in the Hub repository.** Entries are `integration.json` files (Hub ADR 0035) in `registry/integrations/` of the Hub repository, proposed with an issue form and approved by a maintainer label after the nine-item integration review (Hub ADR 0036); CI writes the entry and opens the pull request. They are references to remote MCP servers, not packages: nothing is downloaded or executed. The Hub serves them at `GET /api/v1/integrations/registry`; the Hub repository is private, so brok reads only that endpoint (`--hub`, `BROK_HUB_URL`, `hub.url`, or `--registry <file>` offline).
2. **`brok integration add <name>`** adds a registry entry; `--url` (remote) or `--command ... -- <args>` (stdio) adds an unlisted server by hand, marked `manual`, with the same display. `brok integration list` and `brok integration remove` complete it.
3. **brok.yml is the single source of truth.** `add` writes an `integrations.<name>` section and pins it in `.brokspace/integrations.lock` (the entry's digest; for registry entries the version, tools, scopes and a capability digest over endpoint, auth, scope names and tools, as Hub ADR 0036 defines what a user grants). Both files are committed. `brok setup agents` writes every approved integration into each agent's MCP file (`.mcp.json`, `.cursor/mcp.json`, `.vscode/mcp.json`; a snippet for Codex's user settings) next to the `brokspace` server, and removes the ones brok wrote that are no longer approved. A server brok did not write is never touched, and `add` refuses a name an agent file already uses for one.
4. **Never a credential in a file.** `integrations.<name>.token` is `env:NAME` only, written into agent files as the agent's own variable reference (`${NAME}`, `${env:NAME}`, `bearer_token_env_var`). A stdio server's `env` maps a variable to `env:NAME` or `secret:name` (the local secret store); agents start it as `brok integration exec <name>`, which resolves them at start, so no value reaches an agent file. Values that look like a token in `url`, `command` or `args` are refused by validation, as is any literal in `env` or `token`.
5. **Explicit approval, like `brok trust`.** `add` shows the endpoint or command, the variables and secrets it receives, the auth method, scopes and tools (declared by the publisher, not enforced; descriptions are untrusted text) and asks; `--yes` approves in CI. The approval is recorded per workspace in the user's trust record against a digest of the brok.yml entry and the pinned capabilities. An integration that a teammate added, or whose entry or capabilities changed, is pending: `brok trust` lists and approves it, `brok setup agents` does not write it, and `brok integration exec` does not start it. Re-adding a registry entry shows the tools and scopes that are new since the last approval.

## Consequences

- One command gives every detected agent the same integration, with no token in any committed file.
- Secret grants stay consent, not protection (#421): a stdio server runs as the user.
- The registry has no live suspension: a removed entry stops new `add`s; already-added ones keep working until removed. Registry entries that are also Hub community proposals can use the activation endpoint of Hub ADR 0036 later.
- Codex keeps MCP servers in user settings, so brok prints the snippet instead of writing it.
