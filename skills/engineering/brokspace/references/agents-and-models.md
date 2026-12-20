# Ask, chat, work and models (brok-agent)

`brok-agent` is the default shard; `brok init` installs it and `brok start`
runs it in the background. `brok ask`, `brok chat`, `brok skill run`,
`brok review` and `brok work` start it when needed. It has no CLI of its own.

## Ask

`brok ask "<question>"`: an answer from the index and the configured LLM.

- `-p, --provider <name>` (from `llm.providers`), `-c, --context <N>` chunks.
- `-w, --workflow single|review|panel`, `--level`, `--focus`.
- `--history <FILE>`: earlier turns as JSON.
- `--json`: events, one per line. `--json --events v1` adds `step` events.
- `--allow-writes` (with `--events v1`): the agent may ask to run a tool that
  writes; brok prints `approval_required` and waits for the answer on stdin.
  Only with the user's request, and relay each approval to the user.

`brok chat` (`-s, --skill`, `-p, --provider`) is interactive: for the user's terminal, not for you.

## Work: hand a task to a coding agent

`brok work` sends a task to an agent-execution provider (Claude Code, Codex,
Gemini CLI, Qwen Code) configured in brok-agent. Nothing is changed: it
returns a plan, or an answer with `--read-only`.

- `brok work --providers`: list the providers.
- `brok work "<task>"` (`-p, --provider`, `--model`, `--timeout <s>`, `--json`).
- `--repo <id>`: Meta Workspace members; `--connector <name>`: integrations (read-only tools).
- `--accept-advisory-scope`: needed for agents only told which repositories to use.

## Models

- `brok llm check`, `brok llm models` (`--provider`, `--json`).
- `brok setup llm` (`--detect`, `--cli claude|codex|gemini|qwen`, `--provider`, `--model`): asks.
- `brok model status`, `brok model download [model]`: the embedding model.
- `brok usage`: tokens reported per model and day.
