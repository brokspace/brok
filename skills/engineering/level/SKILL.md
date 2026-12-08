---
name: level
description: "Adapt how you work to the developer's level (Guided, Copilot, Autonomous): how much you explain, how often you pause for approval and how far you go on your own. Use at the start of a task, or when the user names a level for this task."
---

# Level

The developer picks how much autonomy you have: Level 1 `guided` (small
steps, explain, wait for approval before changes), Level 2 `copilot` (agree
a plan, pause at checkpoints) or Level 3 `autonomous` (end to end within the
agreed scope, report at the end). An optional focus (`security`,
`performance`, ...) names a domain to look at more closely, at any level.
A level changes how you collaborate. It never changes what you are able to
do, never grants more permissions, and never lowers the bar on safety or
validation.

## Steps

1. Find the level, first match wins:
   - the user names one for this task ("in guided mode", "nível copiloto",
     "level 3"): use it for this task only, do not save it;
   - the `brok_level` MCP tool, or `brok level current`, which prints the
     level set for this workspace or the user's default.
   No level set (the default): work as you normally would and skip the rest
   of this skill.
2. Read [rules.md](rules.md): it applies at every level.
3. Read the file of the level: [guided.md](guided.md),
   [copilot.md](copilot.md) or [autonomous.md](autonomous.md). With a focus,
   also look at the task through that domain first.
4. Follow both for the whole task, including inside other skills (`tdd`,
   `code-review`, `implement`): the level sets how you explain, ask and
   pause; those skills still set what must be done.

To change the level for later tasks, the developer runs
`brok level set <level>` (this workspace) or `brok level set <level> --user`
(their default). Tell them; never run it on their behalf.
