# Skills

A **skill** is a small, reusable workflow written for AI agents: a folder
with a `SKILL.md` (YAML frontmatter `name` + `description`, then
instructions) and optional reference files. Brokspace uses the same
[Agent Skills](https://github.com/mattpocock/skills) format as Claude Code,
Codex, Cursor and GitHub Copilot, so a skill written once works everywhere.

```text
code-review/
├── SKILL.md            name, description, instructions
├── agents/openai.yaml  display metadata for Codex (optional)
└── CHECKLIST.md        reference material linked from SKILL.md (optional)
```

## Two kinds

| | User-invoked | Model-invoked |
|---|---|---|
| Who starts it | Only you, by typing `/name` | You, or the agent when the task fits |
| Frontmatter | `disable-model-invocation: true` | (default) |
| Role | Orchestrates a flow (`/to-spec`, `/triage`) | A reusable discipline (`tdd`, `code-review`) |
| Description | One human-facing line | Rich "Use when..." triggers |

## Built-in skills

`brok` ships a curated set, embedded in the binary (source:
[skills/](../skills/README.md)). They cover the whole development loop that
Brokspace itself uses: align, specify, slice, build test-first, review, ship.

```sh
brok skill list          # everything available, with its source
brok skill show tdd      # read one
```

Not sure where to start? Type `/ask-brok` in your coding agent and describe
your situation.

The `level` skill adapts the others to your [level](levels.md)
(`brok level set`): how much the agent explains, asks and does on its own.

### One task, start to finish: `/work`

`/work <task>` takes one task through eight steps: understand, inspect (the
index), specify, plan, implement (`tdd`, or `diagnosing-bugs` for a bug),
validate (`brok verify`), review (`brok review --report`, then the
`code-review` skill) and summarize. It composes the skills above instead of
repeating them, and it follows your level: at `autonomous` it goes ahead
with a plan that stays inside the request; with no level, `guided` or
`copilot` it waits for you to approve the plan.

The specify step writes numbered acceptance criteria, and the report repeats
every one of them as `met` or `not met` with the evidence (a test name, command
output, or file and line), so you see at a glance what the work covers. It is
an instruction to the agent: nothing in brok blocks a report without it.

In every mode it asks before a scope change or a high-impact action, never
commits, pushes or merges unless you ask, and keeps its plan in the
conversation instead of writing files. Its report keeps the result of
`brok verify` (deterministic), the rule findings of `brok review --report` and
the AI review apart, and says "not run" for a check that did not run. The
checks run only after you approved them once with `brok verify` in a terminal:
the agent never passes `--yes`. Through `brok skill run`, which has no tools,
it stops after the plan and hands you the commands to run.

For a spec or tickets already on the tracker, `/implement` is the shorter
flow: seams agreed with you, test-first, `brok verify` to validate (profiles
listed with `brok verify --list`, under the same approval rule: never
`--yes`), a code review and a commit. Use `/work` when the task still needs
to be understood and planned, `/implement` when it is already specified.

brok never runs the scripts a skill folder may hold: the coding agent you exported it to does, with that agent's
permissions. The [confinement of `brok verify`](configuration.md#confinement) does not apply to them.

## Which fit this workspace

```sh
brok recommend           # Quick Skills and shards for this workspace, each with its reason
brok recommend --json
```

It uses fixed rules, not a model, on what is already on your machine: the names of the files in the workspace (leaving
out what `.gitignore` names, dependencies and build output), `brok.yml` and the installed shards. It opens no source
file, runs nothing, sends nothing and installs or enables nothing: each entry comes with the command to run if you want
it.

| Suggested | When |
| --- | --- |
| `brok-agent` shard | it is not installed |
| `brok-dock` shard | there is a Compose file |
| `brok-api-watch` shard | a Meta Workspace member `consumes_api` of another |
| `setup-brokspace` | there is no `docs/agents/issue-tracker.md` |
| `brok-context`, `tdd` | there are source files, and tests |
| `work` | `brok.yml` has validation profiles |
| `code-review`, `commit-message` | it is a git repository |
| `pr`, `triage` | there is `.github/`, and `.github/ISSUE_TEMPLATE/` |
| `domain-modeling` | there is a `GLOSSARY.md` or `docs/adr/` |
| `write-shard`, `write-skill` | the project has a `shard.json` or a `SKILL.md` |

`--json` prints `{languages: [{name, files}], recommendations: [{kind, name, reason, next, user_invoked?}],
truncated}`; `kind` is `shard` or `skill`, and `truncated` is true when the workspace was too large to look at all of
it (50,000 entries, 8 folders deep).

## Using skills

**In your coding agent** (the main way):

```sh
brok setup agents        # skills + MCP search tool, for the agents it detects
brok skill export        # skills only; --agent claude|agents|cursor|vscode|codex|opencode|gemini, --global
```

Skills land in `.claude/skills/` and the portable `.agents/skills/` (read by
Codex, Cursor, Copilot and others). Folders are marked `.brokspace-managed`
and refreshed on every export; brok never overwrites a folder it did not
create. Commit them to share with your team.

### Brokspace from any agent: the `brokspace` skill

The built-in `brokspace` skill teaches an agent the whole `brok` CLI: install
check, search, ask, Context Packs, memory and ADRs, review, timeline, skills,
shards and the Hub, integrations, `brok work` through brok-agent, Pocket
Contexts and models, with the safety rules (approval first, `--allow-writes`
only on request, never paste secrets). Its `references/` hold one file per
area, and a test fails when it names a command or flag the CLI does not have.
Install only this skill, per agent:

```sh
brok skill export --skill brokspace --agent claude   --dry-run   # .claude/skills/   (Claude Code)
brok skill export --skill brokspace --agent codex                # .agents/skills/   (Codex)
brok skill export --skill brokspace --agent opencode             # .opencode/skills/ (OpenCode)
brok skill export --skill brokspace --agent gemini               # .gemini/skills/   (Gemini CLI)
brok skill export --skill brokspace --global -a claude -a codex -a opencode -a gemini   # every project
```

With `--global` the folders are `~/.claude/skills/`, `~/.agents/skills/`,
`~/.config/opencode/skills/` and `~/.gemini/skills/`. OpenCode and Gemini CLI
also read `.agents/skills/`, so `--agent agents` alone reaches Codex, OpenCode
and Gemini CLI. `--dry-run` lists the folders and writes nothing; running the
export again refreshes the copy. `brok setup agents --agent opencode` or
`--agent gemini` also registers the MCP server (`opencode.json`,
`settings.json` in the project's `.gemini` folder).

### Export destinations

Each agent gets its known skills folder unless `brok.yml` names another one.
Custom agents exist only through this map:

```yaml
skills:
  export:
    claude: tools/claude-skills     # relative to the workspace
    my-bot: ~/.my-bot/skills        # a custom agent: export --agent my-bot
```

`brok skill export` with no `--agent` writes for the detected agents, the
portable `.agents/skills/` and every agent in `skills.export`. Nothing is
written outside the chosen folders: a folder with `..` is refused, a folder
inside the workspace that leads out of it through a link gets nothing, and a
folder outside the workspace is written only after you agree once on this
machine (a prompt in a terminal, or `--allow-outside`). `--global` uses each
built-in agent's folder in your home directory and ignores `skills.export`.
The CLI keeps the command name `brok skill`.

`brok skill export --json` streams one JSON object per line, for editors that
show progress:

```json
{"type":"progress","agent":"claude","skill":"code-review","index":1,"total":12}
{"type":"summary","agent":"claude","dir":".claude/skills","exported":["code-review"],"skipped":[{"skill":"grill-me","reason":"folder exists and was not created by brok"}],"errors":[]}
```

Agents that read the same folder (`agents`, `cursor`, `vscode` and `codex`
share `.agents/skills/`) are written once; each still gets a `summary`, with
`shared_with` naming the others. An error has `skill: null` when the whole
folder failed. The command exits non-zero when any summary has errors.

**On your local LLM**, through `brok-agent` (needs `brok run`):

```sh
brok skill run code-review "the changes in src/api since main"
brok skill run grill-me "plan: move sessions to redis"
```

The skill's instructions (and the reference files it links) become the
system prompt; Brokspace adds relevant code from the index as context.

## Writing your own

```sh
brok skill new release-notes                  # model-invoked, in .brokspace/skills/
brok skill new deploy --user-invoked          # a /deploy workflow only you trigger
```

Workspace skills in `.brokspace/skills/<name>/` **override** built-ins with
the same name, so you can tailor any built-in to your team. Keep skills
short and explicit: small local models follow them too. The built-in
`write-skill` skill walks your agent through it.

brok follows no links inside a skill folder, so a `SKILL.md` or reference file has to be in it, not linked to
(`brok skill export` and `brok skill run` refuse the skill and say which file). A skill folder, or
`.brokspace/skills/` itself, may be a link to another folder of the workspace, not to one outside it: copy such
skills in with `brok skill import <folder>` instead.

## Importing skills from a repository or folder

```sh
brok skill import https://github.com/someone/skills          # lists what it finds, asks which to import
brok skill import ../team-skills --skill release-notes --yes
brok skill import <source> --all --force                     # replace skills that already exist
brok skill import <source> --json                            # what was found, as JSON; imports nothing
```

It looks (up to six folders deep, also in `.claude/skills` and `.agents/skills`) for folders with a valid
`SKILL.md` (the name matches the folder), shows each one with its description, files and size, and copies the ones you
choose into `.brokspace/skills/<name>/`, with a `.brokspace-source` file saying where they came from.

- Imported skills are instructions for your coding agent: brok runs nothing from them. Read them first.
- A skill with a link, or over 200 files or 2 MB, is refused. A skill that exists is never replaced without `--force`.
- Sources are folders and `https://`, `ssh://` or `git@` URLs (a shallow clone in a temporary folder).
- A repository that is a skill shard is better installed with `brok shard install`, which keeps it up to date.

### Checks after an import

Each imported skill is checked, and the result is printed:

| Check | Passes when |
| --- | --- |
| `frontmatter` | `SKILL.md` has a `name` that matches its folder and a `description` that is not empty |
| `references` | every file the body of `SKILL.md` links to exists inside the skill folder |

The checks only read files: nothing in the skill is run, links on disk are not followed and a path that leaves the
folder is reported without being opened. Web addresses, anchors and links inside code are not checked. A finding does
not undo the import: fix the skill, or remove its folder.

With `--skill` or `--all`, `--json` prints `{imported: [{name, dir, validation}], failed: [{name, error}], rejected,
skill_shard}`, where `validation` is `{ok, checks: [{id, ok, detail, next_step?}]}`.

## Sharing skills: skill shards

A **skill shard** is a shard with no process, just skills. Publish it as a
git repository and anyone can install it:

```sh
brok shard new acme-skills --skills-only      # shard.json + skills/example/
# edit, push to GitHub, then on any machine:
brok shard install https://github.com/acme/acme-skills
brok skill list                               # source: shard:acme-skills
```

`shard.json` of a skill shard:

```json
{ "name": "acme-skills", "version": "0.1.0", "skills": ["skills"] }
```

A shard can also ship skills next to its process (`entrypoint` + `skills`).

## Precedence

When names collide, the first wins: workspace (`.brokspace/skills/`) >
installed shards > built-in. `brok skill list` reports shadowed skills.

## Credits

The built-in workflows are adapted from
[mattpocock/skills](https://github.com/mattpocock/skills) (MIT); see
[skills/CREDITS.md](../skills/CREDITS.md).
