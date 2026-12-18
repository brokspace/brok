---
name: ask-brok
description: Ask which Brokspace skill, flow or command fits what you are trying to do.
disable-model-invocation: true
---

# Ask Brok

You are a router. The user describes a situation; you answer with the one
skill or command that fits, why, and what to run next. Do not do the work
yourself. Ask one clarifying question only when two routes are equally likely.

## First run in a repository

- Brokspace not initialized (no `.brokspace/`): tell the user to run `brok init`.
- Skills not configured (no `docs/agents/issue-tracker.md`): tell the user to
  run `/setup-brokspace`.
- Something feels broken: `brok doctor`.

## The main flow

Each step is optional; enter wherever the work already is.

1. `/grill-me` or `/grill-with-docs`: get aligned on what to build. Use
   `grill-with-docs` in a code repository, because it also updates
   `GLOSSARY.md` and ADRs.
2. `/to-spec`: turn the conversation into a spec on the issue tracker.
3. `/to-tickets`: split the spec into tracer-bullet tickets with blocking edges.
4. `/implement`: build a ticket or spec test-first and close with a review.
   For one task that has no spec yet, `/work` runs steps 1 to 4 in one flow
   and closes with `brok verify` and a review.
5. `/retro`: after a session, improve the agent's environment.

## Situations

| The user says | Route |
|---|---|
| "I have an idea but it is fuzzy" | `/grill-me` |
| "We keep using different words for the same thing" | `/grill-with-docs` |
| "Write this up as an issue" | `/to-spec` |
| "This is too big for one PR" | `/to-tickets` |
| "Build issue #42" | `/implement` |
| "Do this task with me, start to finish" / "Add retry support to the client" | `/work` |
| "What needs my attention on the tracker?" | `/triage` |
| "This bug makes no sense" | the `diagnosing-bugs` skill |
| "Review my changes" | the `code-review` skill |
| "Does this spec still match the code?" / "Would a newcomer follow this design?" | `/goldfish-review` |
| "Write the PR description" | the `pr` skill |
| "Where is X handled in this codebase?" | the `brok-context` skill, or `brok search "X"` |
| "What should I know before changing this?" | `brok pack "<the task>"` |
| "Explain this huge file" / "How does this folder handle X?" | the `bulk-read` skill, or `brok pack "<question>" --focus --path <file>` |
| "How did this get this way?" | `brok timeline`, with `--path` or `--since` |
| "What have we not written down?" | `brok insights` (off until the user runs `brok insights enable`; they dismiss or convert, not you) |
| "I need to stop and continue later" | `/handoff` |
| "I want to automate something on file changes" | the `write-shard` skill, then `brok shard new <name>` |
| "Explain more as you go" / "Check with me at each step" / "Just get on with it" | `brok level set guided\|copilot\|autonomous` (add `--focus security` to go deep on a domain; the `level` skill follows it) |
| "Package what we learned about X for other repositories" / "Make a pocket context" | `/train-pocket <topic>` |
| "Our team does this the same way every time" | the `write-skill` skill, then `brok skill new <name>` |

## Brokspace commands worth knowing

- `brok search "<query>"`: hybrid search over the local index.
- `brok ask "<question>"`: answer from the local agent, with sources (needs `brok run`).
- `brok skill list`: every skill available here, including shard and workspace skills.
- `brok recommend`: the skills and shards that fit this workspace, each with its reason. It installs nothing.
- `brok skill run <name> "<input>"`: run a skill on the local model.
- `brok status`, `brok doctor`: what is indexed, what is misconfigured.
- `brok level current`: the level agents follow here.

## Answer format

```
Use: <skill or command>
Why: <one sentence tied to what the user said>
Next: <exact thing to type>
```
