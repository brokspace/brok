# Integrations, agents, secrets and trust

## Connect this agent to Brokspace

- `brok setup agents --dry-run`: the files it would write. Then
  `brok setup agents --agent <id>` (asks) writes the skills and the MCP entry.
  Ids: claude, agents, cursor, vscode, codex, opencode, gemini.
- `brok setup agents --status`, `--enable <id>`, `--disable <id>` (removes only what brok added).
- `brok skill export --agent <id> --skill brokspace [--global] [--dry-run]`:
  only this skill, into the agent's skills folder:

  | Agent | Project | `--global` |
  |---|---|---|
  | claude | `.claude/skills/` | `~/.claude/skills/` |
  | codex (and `agents`) | `.agents/skills/` | `~/.agents/skills/` |
  | opencode | `.opencode/skills/` | `~/.config/opencode/skills/` |
  | gemini | `.gemini/skills/` | `~/.gemini/skills/` |

  `--global` also works outside a brok workspace (no `brok init` needed); it then
  exports the built-in skills only.

- `brok mcp` serves the Brokspace tools over stdio; `brok mcp status` reports
  whether agents can start it.

## MCP integrations

- `brok integration list` (`--json`).
- `brok integration add <name>`: from the Hub's vetted registry; or by hand with
  `--url <https-url>` (`--transport streamable-http|sse`, `--token-env <VAR>`) or
  `--command <program> -- <args>` (`--env VAR=secret:name`). Needs the user's approval,
  then writes it into every agent's MCP file (`-a, --agent`).
- `brok integration remove <name>`.

## Secrets

- `brok secret set <NAME>`: the user types the value in a hidden prompt (`--global`).
- `brok secret list` shows names only. `brok secret grant` / `brok secret revoke`.
- Never read, echo or pass a secret value yourself.

## Trust and levels

- `brok trust`: approve what the repository's files ask of the machine. The user decides.
- `brok level current`, `brok level list`, `brok level set <guided|copilot|autonomous>`.
