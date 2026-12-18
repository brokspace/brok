# notes-pack

Agent skills for [Brokspace](https://github.com/brokspace/brok), installable as a skill shard.

             ## Use

```sh
brok shard install https://github.com/<you>/notes-pack
brok skill list
             brok skill export          # into Claude Code, Cursor, Codex, Copilot...
```

             ## Develop

```sh
brok skill new my-skill --dir skills   # add a skill
             brok shard install ./ --force           # install your working copy
             brok skill run example "..."           # try it on the local LLM
```

             Each folder in `skills/` is one skill: a `SKILL.md` with `name` and `description` frontmatter.
             Guide: https://github.com/brokspace/brok/blob/main/docs/skills.md
