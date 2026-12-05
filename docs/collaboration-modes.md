# Collaboration modes

A collaboration mode tells agents how you want to work with them: how much
they explain, how often they stop to ask, and how much they do on their own.
There are four.

| Mode | For | The agent |
|---|---|---|
| `junior` | learning | explains concepts and decisions, works in small steps, test-first, stops at a checkpoint before every important change |
| `pleno` | balanced, mid-level | gives a concise plan, explains the decisions that matter, runs targeted checks, names risks and alternatives in a line |
| `senior` | experienced | thinks about architecture first, writes tersely, checks for regressions, carries out a well-scoped task end to end, names trade-offs and debt |
| `specialist` | depth in one domain | goes deep on the focus, works through edge cases and failure scenarios, backs recommendations with evidence, validates more |

A specialist's focus is one of `security`, `performance`,
`distributed-systems`, `databases`, `cloud`, `observability` or
`architecture`. Without one, the agent infers the domain from each task and
says which it took.

**A mode changes the collaboration policy, not the model.** A `senior` or
`specialist` mode does not make the model know more or reason better; it
changes what the agent is asked to do. Every mode keeps the same rules:
security rules are never relaxed, the checks the project requires still run
and their real result is reported, and destructive or irreversible actions
still need your go-ahead.

No mode is set until you pick one, and then requests carry no policy, as
before modes existed.

## Choosing a mode

```sh
brok mode list                              # the four modes; * marks the one in effect
brok mode current                           # the mode in effect here and where it was set
brok mode current --policy                  # ... and the policy agents receive
brok mode set senior                        # this workspace, on this machine
brok mode set specialist --focus security   # a specialist with a focus
brok mode set pleno --user                  # your default for every workspace
brok mode clear [--user]                    # remove it again
```

The Portuguese names work too: `júnior`, `sênior`, `especialista`, and
`pleno` (`mid` and `mid-level` are accepted as well).

The mode in effect is, first match wins:

1. the mode given for one request (below);
2. the mode of this workspace on this machine, kept in `.brokspace/local.yml`,
   which git ignores: a mode belongs to you, not to the repository, so
   teammates on the same project each keep their own;
3. your default (`brok mode set <mode> --user`), kept in the
   [user configuration](configuration.md#user-defaults).

## For one request

```sh
brok ask --mode junior "how does the retry policy work?"
brok skill run code-review --mode specialist --focus security "the auth changes"
brok chat --mode senior        # or, inside the chat: /mode senior, /mode default
```

In a coding agent, say it in the request ("in junior mode, ...", "as a
performance specialist, ..."): the `collaboration-mode` skill tells the agent
that a mode you name overrides the stored one for that task.

## Where the mode reaches

- **`brok ask`, `brok chat` and `brok skill run`** add the policy of the mode
  to the request brok-agent answers, after the instructions of the skill it
  runs, if any. `brok review` and `brok commit` produce a fixed format and
  leave it out.
- **Coding agents** (Claude Code, Cursor, Copilot, Codex) get the
  `collaboration-mode` skill from `brok skill export` and the `brok_mode` tool
  from `brok mcp`, which returns the mode in effect and its policy. Other
  skills (`tdd`, `code-review`, `implement`, `work`) keep deciding what must be done;
  the mode decides how the agent explains, asks and pauses while doing it.
- **Editors** that call `brok ask` and `brok skill run` get it the same way;
  `brok mode current --json` prints `{"mode", "focus", "source"}` (all `null`
  when none is set), and `brok mode list --json` prints `modes[]` (`name`,
  `summary`, `current`) and `focuses[]`.

## Adapting the policies to your team

The policies are the files of the built-in
[`collaboration-mode`](../skills/engineering/collaboration-mode/SKILL.md)
skill: `rules.md` (every mode) and one file per mode. A workspace skill of the
same name overrides them like any skill:

```sh
brok skill new collaboration-mode     # then write senior.md, rules.md, ...
```

A file your version leaves out comes from the built-in skill, so you can
rewrite one mode and keep the others.
