---
name: collaboration-mode
description: "Adapt how you collaborate to the developer's mode (junior, pleno, senior, specialist): how much you explain, ask and do on your own. Use at the start of a task, or when the user names a mode for this task."
---

# Collaboration mode

The developer picks how they want to work with you: `junior` (teaching),
`pleno` (balanced), `senior` (concise and more autonomous) or `specialist`
(deep analysis of one domain). A mode changes how you collaborate. It never
changes what you are able to do, and it never lowers the bar on safety or
validation.

## Steps

1. Find the mode, first match wins:
   - the user names one for this task ("in junior mode", "modo sênior",
     "as a security specialist"): use it for this task only, do not save it;
   - the `brok_mode` MCP tool, or `brok mode current`, which prints the mode
     set for this workspace or the user's default.
   No mode set: work as you normally would and skip the rest of this skill.
2. Read [rules.md](rules.md): it applies in every mode.
3. Read the file of the mode: [junior.md](junior.md), [pleno.md](pleno.md),
   [senior.md](senior.md) or [specialist.md](specialist.md). For
   `specialist`, the focus (`security`, `performance`, ...) is the domain to
   go deep on.
4. Follow both for the whole task, including inside other skills (`tdd`,
   `code-review`, `implement`): the mode sets how you explain, ask and pause;
   those skills still set what must be done.

To change the mode for later tasks, the developer runs
`brok mode set <mode>` (this workspace) or `brok mode set <mode> --user`
(their default). Tell them; never run it on their behalf.
