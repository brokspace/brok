# Skills, shards, the Hub and Pocket Contexts

## Skills

- `brok skill list` (`--json`), `brok skill show <name>`.
- `brok skill run <name> "<input>"`: run a skill on the configured LLM through brok-agent
  (`-p, --provider`, `--level`, `--json`, `--events v1`, `--allow-writes`).
- `brok skill new <name>` (`--user-invoked`, `--dir`): scaffold one in `.brokspace/skills/`.
- `brok skill import <repo-or-folder>` (`-s, --skill`, `--all`, `-y, --yes`): copy skills in, then check them.
- `brok skill export --agent <id> [--skill <name>] [--global] [--dry-run]`:
  install skills into an agent's folder (see integrations-and-setup.md).
- `brok recommend`: Quick Skills and shards that fit this workspace (installs nothing).

## Shards and the Shard Hub

- `brok shard search "<words>"` (`--type shard|agent|skill|context|integration`, `--json`).
- `brok shard info <ns/name>`, `brok shard versions <ns/name>`.
- `brok shard install <ns/name[@version] | git-url | path>`: shows the permissions
  it asks for and needs the user's approval. `--global` for every workspace
  (skills, agent profiles and tools only). Never add `--yes`,
  `--allow-unverified` or `--allow-quarantined` on your own.
- `brok shard list`, `brok shard update [name] --check`, `brok shard verify`, `brok shard remove <name>`.
- `brok shard new <name> --skills-only` creates a skill shard.
- Hub account: `brok hub status`, `brok hub whoami`, `brok hub login` (the user
  types the token; never ask them to paste it to you).

## Pocket Contexts

Small curated topic contexts that ship in shards.

- `brok pocket new <name>`: scaffold `contexts/<name>/POCKET.md`.
- `brok pocket check [path]`, `brok pocket build [path]` (`--json`).
- `brok pocket preview <dir> "<task>"`: what a Context Pack would take, installs nothing.
