---
name: collaboration-mode
description: "Deprecated: use the level skill. Kept for one release so that agents and prompts written for brok 0.21.0 still work; removed in brok 0.23.0."
---

# Collaboration mode (deprecated)

Collaboration modes became levels in brok 0.22.0. Call the Skill tool with
"level" and follow it instead. The old modes map to levels:
`junior` is `guided`, `pleno` is `copilot`, and `senior` and `specialist`
are `autonomous` (a specialist's focus is kept as the level's focus).
`brok mode`, `--mode`, `/mode` and the `brok_mode` MCP tool still work
until brok 0.23.0, as deprecated aliases of `brok level`, `--level`,
`/level` and `brok_level`.
