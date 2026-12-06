# Levels

A level tells agents how much autonomy you give them: how much they explain,
how often they stop for your approval, and how far they go on their own.
There are three, and a default with none.

| Level | Name | The agent |
|---|---|---|
| default | none set | works as it normally would; requests carry no policy |
| 1 | `guided` (beginner) | works in small steps, explains, asks often, waits for your approval before each change |
| 2 | `copilot` (checkpoints) | agrees a plan with you first, then pauses at checkpoints: after the plan, before a risky or wide change, before finishing |
| 3 | `autonomous` (full-scale creation) | carries the task out end to end within the agreed scope and reports at the end |

An optional **focus** names a domain to look at more closely, at any level:
`security`, `performance`, `distributed-systems`, `databases`, `cloud`,
`observability` or `architecture`.

**A level changes the collaboration policy, not the model or its
permissions.** Every level, and the default, keeps the same rules:

- security rules are never relaxed;
- a level never grants more permissions, to a shard or anything else;
- the checks the project requires run through `brok verify` and their real
  result is reported;
- destructive or irreversible actions still need your go-ahead;
- the agent answers in the language you write in.

## Choosing a level

```sh
brok level list                              # the levels; * marks the one in effect
brok level current                           # the level in effect here and where it was set
brok level current --policy                  # ... and the policy agents receive
brok level set copilot                       # this workspace, on this machine
brok level set autonomous --focus security   # with a focus
brok level set guided --user                 # your default for every workspace
brok level clear [--user]                    # back to the default
```

`1`, `2` and `3` work as names, and so do the Portuguese `guiado`,
`copiloto` and `autônomo` (or `autonomo`).

The level in effect is, first match wins:

1. the level given for one request (below);
2. the level of this workspace on this machine, kept under `level` in
   `.brokspace/local.yml`, which git ignores: a level belongs to you, not to
   the repository, so teammates on the same project each keep their own;
3. your default (`brok level set <level> --user`), kept under `level` in the
   [user configuration](configuration.md#user-defaults).

## For one request

```sh
brok ask --level guided "how does the retry policy work?"
brok skill run code-review --level copilot --focus security "the auth changes"
brok chat --level autonomous     # or, inside the chat: /level 3, /level default
```

In a coding agent, say it in the request ("at the guided level, ...",
"nível copiloto, ..."): the `level` skill tells the agent that a level you
name overrides the stored one for that task.

## Where the level reaches

- **`brok ask`, `brok chat` and `brok skill run`** add the policy of the
  level to the request brok-agent answers, after the instructions of the
  skill it runs, if any. `brok review` and `brok commit` produce a fixed
  format and leave it out.
- **Coding agents** (Claude Code, Cursor, Copilot, Codex) get the `level`
  skill from `brok skill export` and the `brok_level` tool from `brok mcp`,
  which returns the level in effect and its policy. Other skills (`tdd`,
  `code-review`, `implement`, `work`) keep deciding what must be done; the
  level decides how the agent explains, asks and pauses while doing it. In
  `/work` and `/implement`, `autonomous` may go ahead with a plan that stays
  inside the request; the default, `guided` and `copilot` wait for you to
  approve the plan.
- **Editors** that call `brok ask` and `brok skill run` get it the same way;
  `brok level current --json` prints `{"level", "number", "focus",
  "source"}` (all `null` when none is set), and `brok level list --json`
  prints `levels[]` (`name`, `number`, `summary`, `current`) and
  `focuses[]`.

## Adapting the policies to your team

The policies are the files of the built-in
[`level`](../skills/engineering/level/SKILL.md) skill: `rules.md` (every
level) and `guided.md`, `copilot.md`, `autonomous.md`. A workspace skill of
the same name overrides them like any skill:

```sh
brok skill new level     # then write copilot.md, rules.md, ...
```

A file your version leaves out comes from the built-in skill, so you can
rewrite one level and keep the others.
