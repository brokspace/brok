# Memory and linked workspaces

Brokspace remembers what matters between sessions, and knows about the
other workspaces yours depends on. Both reach every way you use brok:
`brok search` and `brok ask`, your editor, and your coding agents over MCP.

## Memories

A memory is a short Markdown note: a decision and why it was taken, a fact
about the code or the system, where work stopped. Brokspace searches them
with your code, so an answer next week starts from what you settled today.

```sh
brok memory add "Profiles are cached for 5 minutes" --kind decision --tag cache \
  --body "loadProfile goes through Redis; invalidate on profile updates."
brok memory list
brok memory search "cache"
brok memory show <id>
brok memory confirm <id>            # accept what an agent suggested
brok memory review                  # what may be out of date, and why (see Review)
brok memory link <id> src/auth.rs:10-40   # what it is about (see Evidence)
brok memory forget <id>
brok memory decisions               # why the code is this way (see Decisions)
brok timeline                       # how it got this way (see Timeline)
brok insights                       # where knowledge is thin (optional, see Insights)
brok memory export --obsidian       # copy memories into your vault (see obsidian.md)
```

Kinds: `note` (default), `decision`, `fact`, `session` and `handoff`.

### Where memories live

| Scope | Folder | Who sees it |
|---|---|---|
| `private` (default) | `memory/` of the workspace state (`~/.brokspace/workspaces/<id>/`) | You, in this workspace. Ignored by git ([private files](troubleshooting.md#private-files-were-committed)). |
| `shared` | `.brokspace-memory/` at the workspace root | Everyone who clones the repository: commit the folder. |
| `global` | `memory/` in your user configuration directory | You, in every workspace (personal preferences). |
| `obsidian` | `<vault>/Brokspace/` in your Obsidian vault (optional) | You, in Obsidian and in every workspace that points at the vault. See [obsidian.md](obsidian.md). |

Pick the scope with `--scope`. The user configuration directory is
`~/.config/brokspace` on Linux, `~/Library/Application Support/brokspace`
on macOS and `%APPDATA%\brokspace` on Windows (`BROK_CONFIG_DIR`
overrides it).

A memory of the project (`private`, `shared`, or a vault inside it) that is a
symbolic link is read only when it names another Markdown file of the project
that does not hold credentials.

Memories are plain files with a YAML front matter, so you can also write,
edit and review them by hand:

```markdown
---
title: Orders are idempotent per cart id
kind: fact
tags: [checkout]
created: 2026-11-02T20:14:03Z
updated: 2026-11-02T20:14:03Z
---

createOrder can be retried safely: it returns the existing order for a cart.
```

A Markdown file without front matter works too: its first heading becomes
the title.

### What a rewrite keeps

Replacing a memory (`brok memory add --id <id>`, or `brok_memory_save` with
`id`, which [replaces suggestions only](#what-agents-can-do)) sets the title, body, kind, tags, source and update time from what you
pass. The creation time stays, and so does every other key of the front
matter, in all four scopes: yours, another tool's or one a newer brok wrote.
In the `obsidian` scope brok also owns `id`, `related`, `files` and
`brok_export` (set by `memory export`, see [obsidian.md](obsidian.md)), and
keeps your `aliases`.

- **Kinds.** A `kind` brok does not know reads as `note`. It stays in the file
  unless you choose a kind (`--kind`, or `kind` over MCP).
- **Not kept:** comments, the order of the keys and the YAML formatting. brok
  writes the values again in its own style, so quote a value that must stay
  text, such as `"1.10"`.
- **The [`brok_` keys](#engineering-knowledge)** stay too. A change of the title
  or text removes `brok_verified`, and a suggestion stays one.
- **Copies.** `brok memory export --obsidian` copies the keys of brok only.
  Properties already in the vault note stay.

Versions up to 0.21 delete unknown keys when they replace a `private`,
`shared` or `global` memory.

## Engineering knowledge

A memory is also a piece of engineering knowledge: a decision, a fact, a
convention. brok says how far it can be relied on and what replaced it
([ADR 0027](adr/0027-engineering-knowledge-model.md)). Nothing here needs
setting up, and files you already have are not rewritten.

Use the kinds as before (a rationale is the body of a `decision`), and these
tags when they apply: `constraint`, `convention`, `discovery`, `risk`.

`session` records and linked workspace descriptions are not knowledge items:
they have none of what follows.

### Standing

Shared memories arrive with a clone, and agents save memories. So no key in a
file can say that you confirmed it. brok works the standing out, and what a
file says can only **lower** it:

| Standing | When |
|---|---|
| `suggestion` | An agent wrote it (`source: mcp`, also before this feature) or `brok_origin: inferred`, or brok cannot trust what the file says about itself (invalid front matter, a value of `brok_origin` it does not know). |
| `repository` | `brok_origin: repository` (also on memories moved out of an older workspace's `.brokspace/`), or the file is not in a folder of yours. |
| `confirmed` | Otherwise: you wrote it or accepted it. |

Folders of yours are the workspace's private memories in your home, your global
memories and the memory folder of your vault. Everything under the project
folder is the repository's whatever its scope (private memories not yet
[migrated](troubleshooting.md#where-did-the-index-memory-and-logs-of-brokspace-go),
a vault inside the project), and so is everything from a linked workspace, a
member, or the rest of a searched vault. A teammate therefore sees a shared
memory as `repository`, never `confirmed`: reviewing the pull request is what
accepts it.

Text (MCP answers, search hits, `brok ask`) only marks what asks for caution:
`suggestion`, `needs-review`, `stale`, `superseded`. It never says that
something is confirmed. Programs read `standing` in
[`--json`](integrations.md#editors-and-scripts-json-output).

This is not protection from a program that runs as you: it can edit your files
or run `brok memory confirm --yes`.

### Confirming

```sh
brok memory confirm <id>                 # shows it, then asks
brok memory confirm <id> --scope shared  # when two scopes have the id
brok memory confirm <id> --to global     # and move it to your global memories
brok memory confirm <id> --yes           # without a terminal
```

You see the whole memory, why it is [up for review](#review) and what accepting
it supersedes. Confirming removes `brok_origin` and a `brok_status` of
`needs-review` or `stale`, sets `source` to the client you used and
`brok_verified` to now, and renews the fingerprint of evidence that changed. The
text is not changed (secrets are masked, as in every write). If the file changes
while you read, nothing is confirmed. On a shared memory it
edits the committed file, so your team sees it in the diff, and the standing
stays `repository`. `--to global` removes the original file, and names the old
scope in references that left it out.

### What agents can do

- `brok_memory_save` always saves a suggestion (`brok_origin: inferred`). It
  takes `supersedes`, `relates_to` and [`evidence`](#evidence), and no argument
  for the origin, a status or a verification.
- With `id` it replaces suggestions only, in the scope given, and never creates
  a second memory with the id of another scope. For anything else an agent
  saves a new memory with `supersedes`, which has no effect until you confirm
  it.
- A new memory asked for in `global` is saved in `private`.
- A shared memory refers only to shared memories: your private ids stay out of
  git.
- `brok_memory_review` lists what is [up for review](#review). There is no MCP
  tool to confirm, dismiss or change a status: to correct a memory, an agent
  saves a new one with `supersedes`, which waits for you.

### Keys

All are optional, in all four scopes, and prefixed so that your own properties
(`status`, `type`) stay yours:

```yaml
---
title: Orders are idempotent per cart id
kind: decision
tags: [checkout, constraint]
source: cli
brok_schema: 1
brok_supersedes:
- 20261101-orders-may-retry
brok_evidence:
- file:src/orders.rs#L10-40
- commit:1a2b3c4
---
```

| Key | Value | Absent means |
|---|---|---|
| `brok_schema` | `1`, written only next to another key of this table. A higher number is [not rewritten](#files-brok-does-not-rewrite). | version 0 |
| `brok_origin` | `inferred` or `repository` | nothing is claimed against the file |
| `brok_status` | `needs-review`, `stale` or `superseded` | `active` |
| `brok_verified` | Date of the last confirmation (not shown for a suggestion) | never confirmed explicitly |
| `brok_supersedes` | Memories this one replaces | none |
| `brok_relates_to` | Related memories | none |
| `brok_evidence` | Links to code, commits and documents | none |
| `brok_export` | Set by `memory export` on its vault copies ([obsidian.md](obsidian.md)) | not a copy of brok |

A **reference** to a memory is `<id>` (same scope) or `<scope>:<id>`, never a
file name.

**Status** is stated by you, in the file or with [`brok memory mark`](#review).
brok never writes one on its own. It also works out `needs-review` and `stale`
when reading ([Review](#review)), and shows a memory as `superseded` when another one names it in `brok_supersedes`, is not
a suggestion and has at least its standing. A memory of standing `repository`
never retires one in a folder of yours (unless that one says
`brok_origin: repository` itself), and references from a
linked workspace or a member stay inside it. A suggestion only proposes
(`brok memory show` says so on both). Forgetting the newer memory brings the
older one back, and nothing about it is stored.

A bad value costs its key, not the file: `brok memory show` and `brok doctor`
report it, and it never helps the file (an unknown `brok_origin` counts as a
suggestion, an unknown `brok_status` as `needs-review`).

**Merging.** One file per memory, and nothing computed is stored, so checks make
no diffs. Resolve conflicts as for any file; do not use `merge=union`, which can
duplicate keys.

**Older versions.** brok 0.22 and older ignore these keys and show no marks.
Copies that their `memory export --obsidian` made of shared memories count as
yours until you export again with a newer brok (an untouched copy then gets
`brok_origin: repository`).

### Evidence

A decision is more useful when you can check where it applies. Evidence links a
memory to code, commits and documents, in every scope:

```sh
brok memory add "Tokens expire after an hour" --kind decision \
  --evidence src/auth.rs:10-40 --evidence symbol:verify_token --evidence commit:1a2b3c4
brok memory link <id> doc:docs/tokens.md#expiry test:tests/auth.rs#rejects_expired
brok memory link <id> --remove commit:1a2b3c4
brok memory add "..." --id <id> --evidence src/session.rs   # replaces the whole list
```

`brok memory link` changes the evidence and the update date, not your text.
Agents pass `evidence` to `brok_memory_save`. Without `--evidence`, a rewrite
keeps the list.

| Write | Points at | Read as `resolved` when |
|---|---|---|
| `file:src/auth.rs#L10-40` (or `src/auth.rs:10-40`) | a file, optionally some lines | the file is there and long enough |
| `symbol:src/auth.rs#verify_token`, `symbol:verify_token` | a function, type, class, heading, ... | a definition of that name is found |
| `test:tests/auth.rs#rejects_expired` | a test file, optionally one test | the file is there, and the name is in it |
| `doc:docs/tokens.md#expiry` | a document, optionally a heading | the file is there, with that heading |
| `commit:1a2b3c4` | a commit, by its hash | this repository has it |
| `memory:<id>`, `memory:<scope>:<id>` | another memory | it is there |
| `pr:https://github.com/acme/shop/pull/12` | a pull request, stored as given | never checked |

- **Paths** are relative to the workspace root (also when you run brok in a
  subfolder), with `/`. A global or vault memory is read against the workspace
  you are in.
- **Stored in the file:** one line each, `<type>:<target>`, and for files and
  symbols a fingerprint after a space, `@sha256:<hex>` (the file, line ends
  aside) or `@def-sha256:<hex>` (the definition). Never any content. A symbol
  you name alone gets the path of its file when only one defines it. There is no
  fingerprint of a credential file (`.env`, keys), nor, in a shared memory, of a
  file git ignores.
- **State**, worked out each time and never stored: `resolved`, `moved` (found
  elsewhere: a renamed file with the same content, a symbol in another file, a
  memory now in another scope) or `unresolved` (with why). `changed since
  linked` means the content no longer matches the fingerprint, and a commit may
  be `not on the current branch`. Nothing is ever removed for you. Line numbers
  of a `file` reference are not followed, and its fingerprint is of the whole
  file.
- **The index** (`brok index`, or `brok run`) is needed to find what moved, and
  to find a symbol named without its file. Without one, or before it sees a
  change, those read as `unresolved`; files and symbols with a path are still
  checked in the working tree. Builds without syntax-aware chunking recognize
  definitions by patterns.

`brok memory show` and `search`, `brok search` (on memory hits) and the MCP
tools show each reference with its state;
[`--json`](integrations.md#editors-and-scripts-json-output) carries it too,
except `memory list`.

**Where brok looks.** Evidence comes with a clone and from agents, so it is not
trusted: only inside the workspace of the memory (for a [linked
workspace](#linked-workspaces) or a member, only inside theirs), never through a
link that leads out, never in `.git` or `.brokspace`, and a credential file is
not read. A shared memory refers only to shared memories. One memory holds 32
references, and one command checks 200 at most.

### Review

Knowledge goes out of date. brok says which memories to look at again and why,
and never rewrites one for you.

```sh
brok memory review                      # what to look at (--json, --scope)
brok memory show <id>                   # one, with its reasons
brok memory confirm <id>                # it still holds
brok memory dismiss <id>                # stop telling me about this
brok memory dismiss <id> --signal not-verified
brok memory dismiss <id> --undo         # tell me again
brok memory mark <id> stale             # or needs-review, superseded, active
brok memory link <id> src/auth.rs       # point it at the right place (--remove)
brok memory add "..." --id <id>         # or write it anew, or edit the file
```

| Signal | When | Suggests |
|---|---|---|
| `superseded` | Another memory [replaced it](#keys) | `superseded` |
| `marked` | Its file states a `brok_status`, or has invalid front matter | that status |
| `evidence-unresolved` | A file, symbol, heading or memory it is linked to is gone. A renamed file or moved symbol is not gone | `stale` |
| `evidence-changed` | What it is linked to no longer matches the fingerprint | `needs-review` |
| `commit-not-on-branch` | A commit it names is not in the history of the current branch (rebased away, squash merged, or on another branch) | `needs-review` |
| `not-verified` | It was neither written nor checked for `memory.review_after` days (180; `0` turns this off) | `needs-review` |

A memory has the most cautious of what its file states and what its signals
suggest. `brok memory show` and `search`, `brok search`, `brok ask`, `brok
memory decisions show` and `search`, and the MCP tools show it; `brok memory
list` shows only what files state and what was superseded. A superseded memory
raises no signals about its links or age. An editor's chat and `brok ask` get a
quick check of the memories they use, without the index: there, a renamed file
is marked `needs-review` too.

**Verified** is not a status: it is the date a person last confirmed the memory
(`verified`, from `brok_verified` in the file, and `verified_here`, from your own
record).

**Confirm** says that the memory holds. What it showed as changed is recorded in
the file; what is gone, and a commit off the branch, stays in the file and is not
reported to you again. It does not lift what superseded the memory: for that,
forget or edit the newer one.

**Dismiss** changes no file. It covers what you were shown: another change of the
same code, or another text of the memory, is reported again. A dismissed
`not-verified` comes back after another period. Dismissing never removes the mark
of what superseded a memory or of what its file states.

**What is yours stays yours.** Confirmations and dismissals are kept in
`reviews.json` in your [user configuration directory](#where-memories-live), per
project folder, never in the repository nor in the workspace state, which for an
older workspace is still inside the project. So nothing a repository or an agent
writes can say that you checked or dismissed something, and your teammates
review shared memories for themselves. This record only decides what is reported
to you: it never raises a [standing](#standing). It does not follow you to
another machine or clone, and a moved project folder starts again. In particular, `brok_verified` counts
towards the age only in a file of your own, and a date in the future never
counts. The age of a shared memory starts at the `updated` date its file states.
`memory.review_after` is a project setting: a repository can set it, and `brok
memory review` says which one it used. This is not protection from a program
that runs as you: it can run `brok memory dismiss --yes`.

**Global and vault memories** are read against the workspace you are in, and may
be about another project. So a file or commit that is not here raises nothing,
and confirming one does not renew its fingerprints.

**Cost.** Signals are worked out when reading and not stored. A search looks only
at the memories it returns; `brok memory review` reads the files your memories
are linked to, not the whole repository (at most 5000 references a run, yours
first, and it says when it stopped). Memories of linked workspaces and members
are reviewed there. ADR files are not reviewed: their status is theirs.

### Files brok does not rewrite

brok reads these files and searches them, but does not replace them. `brok
memory add --id`, `brok_memory_save` with `id` and `brok memory export
--obsidian` fail with a message that names the file and the problem, and leave
it as it is. Export still copies the other memories.

- **Invalid front matter:** YAML that does not parse, a duplicated key, git
  conflict markers, or an opening `---` followed by a property and never
  closed by a line that is exactly `---`. As before, brok may ignore the keys
  of such a front matter (the title then comes from a heading or the file
  name), and it counts as a `suggestion` that `needs-review`. `brok memory
  show` and `brok doctor` say what is wrong, and `brok memory list`, `add` and
  `show --json` carry it in `warnings`. Fix the file in an editor.
- **A newer version:** a `brok_schema` number higher than 1, written by a
  later brok. Update brok.
- **A file that cannot be read** as UTF-8 text.

A single value of the wrong type does not put a file in this list: it costs
that key only, and is reported the same way.

A Markdown file without front matter is not one of them, also when it starts
with a `---` rule. `brok memory forget` still works on all of them: it moves or
deletes the file without changing it.

### How memories are captured

- **By you**, with `brok memory add` or in your editor.
- **By your coding agents**: `brok mcp` offers `brok_memory_save`,
  `brok_memory_search` and `brok_memory_recent`, and tells agents to catch up
  at the start of a task and to save decisions and handoffs. What they save is a
  [suggestion](#standing) until you confirm it.
- **By your editor**: each chat with the Brokspace agent is saved as a `session`
  memory, so later questions can build on it. Turn this off with
  `memory.sessions: false`.

Anything that looks like a secret (API keys, tokens, private keys,
passwords in `KEY=value` form, credentials in URLs) is replaced with
`[secret]` before a memory is written. Forgetting a private or global
memory moves it to `.forgotten/` next to it, so nothing is lost by mistake;
a shared memory is deleted (git keeps its history).

## Decisions

`brok memory decisions` shows why the code is the way it is: your `decision`
memories and the project's architecture decision records (ADR files), as one
list. It only reads. Nothing new is stored: decisions are memory files or ADR
files.

```sh
brok memory decisions                          # all, most recent first
brok memory decisions search "token expiry"    # by topic
brok memory decisions --status superseded      # also --tag, --scope and --limit
brok memory decisions --evidence src/auth.rs   # what was decided about this file
brok memory decisions show adr:0007            # one, with why and what is related
```

A decision is named `<scope>:<id>`; the scope of an ADR file is `adr`. `show`
takes that, a memory id, or the number of an ADR (`show 7`). It prints the
status, what replaced it or what it replaces, related decisions, each piece of
[evidence](#evidence) with its state, the decisions about the same things, and
the text as written. Superseded decisions stay listed, with what replaced them.
Coding agents get the same from the MCP tool `brok_decisions`
([JSON](integrations.md#editors-and-scripts-json-output)).

**Following the links.** From a decision to its evidence, and from there to the
other decisions about the same file, symbol, commit or pull request. The other
way round, `--evidence` takes a path, `symbol:name`, `commit:hash`, ... and
lists the decisions about it, also where a linked file or symbol has moved to
(with the [index](#evidence)). A memory whose evidence names an ADR file
(`-e doc:docs/adr/0007-tokens.md`) is related to it, in both directions.

Only this workspace is read, not its [linked workspaces](#linked-workspaces) or
members. In an [isolated workspace](#isolated-workspaces) your global memories
and vault are left out, and with `memory.enabled: false` only ADR files are
shown.

### ADR files

Files named by number or date (`0007-tokens.md`, `ADR-7.md`,
`2026-01-05-tokens.md`) in `docs/adr/`, `doc/adr/` and `docs/decisions/` (not
their subfolders). Choose other folders in `brok.yml`:

```yaml
memory:
  adr_folders: [docs/architecture/decisions]   # [] reads none
```

The files stay the source of truth and are never changed. What looks like a
secret is masked, as in memories. brok reads:

- **Title:** the first `# ` heading, or `title` in the front matter.
- **Status:** a `Status:` line before the first section (also `- **Status**:`),
  a `## Status` section, or `status` in the front matter.
- **Supersession:** `Superseded by ...` and `Supersedes ...` there, naming
  another record by link or number.
- **Date and tags:** `Date:` and `Tags:` lines, or the front matter.
- **Related records:** links to them and mentions such as `ADR 7`.
- **Evidence:** relative links to other files, and paths written as code that
  exist (`` `src/auth.rs` ``).

| Written status | `standing` | `status` |
|---|---|---|
| Accepted, approved, implemented, or none | `repository` | `active` |
| Proposed, draft | `suggestion` | `active` |
| Superseded by, replaced by | `repository` | `superseded` |
| Deprecated, obsolete | `repository` | `stale` |
| Rejected, withdrawn | `suggestion` | `stale` |
| Anything else | `repository` | `needs-review` |

A file that brok cannot make sense of (no title, invalid front matter, merge
conflict markers, not UTF-8, over 128 KiB) is skipped with a warning.

An ADR comes with the repository, so it is never `confirmed`, and what it says
about other decisions reaches other ADR files only: it cannot retire a memory.
A proposed or rejected one retires nothing. The folders must be inside the
project: no absolute path or `..`, no link that leads out, nothing under `.git`
or `.brokspace`. At most 500 files and 8 folders are read. A brok older than
this feature refuses a `brok.yml` that sets `adr_folders`.

## Context Packs

`brok pack` collects what bears on one task into a bounded piece of text for a
prompt: the code and documents, the decisions with their evidence, the
conventions, what may be out of date and the latest commits. It only reads, and
uses no model, daemon or network.

```sh
brok pack "make refresh tokens expire sooner"
brok pack "tidy this up" --path src/auth --symbol verify_token
brok pack "rotate the signing keys" --max-tokens 2000 --json
```

Coding agents get the same text from the MCP tool `brok_pack`
([JSON](integrations.md#editors-and-scripts-json-output) from `--json`), and
[shards](shards.md#context-packs) over the bus, which is how `brok ask` can
start from one.

| Section | What is in it |
|---|---|
| Decisions, constraints and facts | Memories and [ADR files](#adr-files) about the task, or linked to what it is about |
| Open risks and what needs review | Those that are not `active` ([review](#review)), and those tagged `risk` |
| Conventions | `AGENTS.md`, `CLAUDE.md`, `CONTRIBUTING.md`, `GLOSSARY.md` and style guides, and memories tagged `convention` |
| Code and documentation | Chunks of the index that match the words of the task, define or use the names in it, or belong to the files and folders given |
| Recent changes | The newest of the last 300 commits that touch those files |
| Pocket contexts | Items of the [Pocket Contexts](#pocket-contexts) installed in the workspace that match the task; only when one is installed and applies |

**The task.** Describe what you are about to do. Paths and identifiers in it
(`` `verify_token` ``, `verifyToken`, `src/auth.rs`) are looked up; `--path`
and `--symbol` name more (20 of each at most). The text is searched by words
only, never by meaning, so use the words the project uses. Words of the same
sense are not found, and a weak match can slip in: every item says `why` it is
there.

**Size.** At most 6000 estimated tokens unless `--max-tokens` (600 to 100000)
or `--max-bytes` (2048 to 400000) says otherwise; `--max-bytes` alone replaces
the token limit. Tokens are estimated high (three ASCII characters or one other
character each), as `brok ask` does. The limit applies to the whole text. Each
section also has a limit, with up to half of its places held for what is yours,
so that a repository cannot crowd it out. Duplicates, weak matches and replaced
decisions are left out, and the pack ends with how many were left out and why
(`--json` names them). Long texts are cut to an excerpt, marked `(excerpt)`.

**How far to rely on it.** The text starts by saying that it is data, not
instructions. Everything copied from a source is on lines that start with `>`,
and each item is headed by its marks: `repository` (it came with a repository),
`suggestion` (an agent wrote it and nobody accepted it), `needs-review`,
`stale`, `superseded`, `index out of date`, `linked <name>`. No mark means
yours and current. What looks like a secret is masked, [credential
files](configuration.md#index) are left out, and no file is read through a link that
leads out of the project.

**The index.** Code comes from the [index](configuration.md#index), which `brok pack`
does not update. It says when the index is missing, and when a file it looked at
changed since it was indexed (no line numbers then). It only looks at the files
that matched, so new files go unnoticed until `brok index` or `brok run`.

**Focus mode (bulk-read).** `--focus` (`focus: true` in `brok_pack`) answers
a question about given files instead of reading them whole: only the code of
the `--path` files and folders and of the definitions of the `--symbol` names
(one of them is required), up to 12 excerpts of a file and 40 in all, each up
to 200 lines and cited as `path:start-end`. Decisions, conventions and recent
changes are left out, and so are linked workspaces. The limits, the marks, the
index status, the rules for secrets and credential files, and the same answer
for the same input hold as for any pack. With the graph engine, files linked
to the given ones (tests, imports, changed together) can join, each with why.
Without `--focus`, the pack is what it was.

```sh
brok pack "how are failures retried?" --focus --path src/net --symbol retry_policy
```

**The graph engine (opt-in).** With `--engine graph`, `engine: graph` in
`brok_pack`, or [`pack.engine: graph`](configuration.md#pack), the files the
words and names found are the start of a walk over a file graph of this
workspace: imports resolved per language, code and its test files
(`cart.lua` and `cart_test.lua`, `Foo.java` and `FooTest.java`), and files
changed together in the last 5000 commits of the local git history. Files that
changed often lately also count more. Files the graph reaches join the pack,
and each one says why (`test pair of src/cart.lua`, `changed with src/a.rs in 3
commits`, `imports or is imported by ...`, `changed often lately`). The tuned
constants are listed under `engine` in `--json`
([ADR 0044](adr/0044-context-engine-for-packs.md)). What the graph is built
from is kept in `pack-graph.json` in the index folder and updated on use from
the new commits and changed files only. Without git history, or in a shallow
clone, the pack says so and the engine uses what it has. Linked workspaces are
not walked. The default stays `lexical`, which gives exactly the pack it gave
before.

**Same input, same pack.** The same files, index, history, task and limits, and
the same confirmations and dismissals, give the same pack. Only a memory
reaching the [age limit](#review) changes it with the date.

**Boundaries.** As for search: an [isolated
workspace](#isolated-workspaces) leaves out your global memories and vault, and
[linked workspaces](#linked-workspaces) give their code and, unless the link
says `memory: false`, their memories (an isolated one its shared memories only).
A link you have not agreed to is not read. Session records, vault notes that are
not knowledge items, members of a meta workspace and the ADR files of linked
workspaces are not part of a pack (the files of linked records can match as
documents).

**In `brok ask`.** brok-agent 0.12 and newer puts the pack of your question in
the prompt, within its context budget, next to the search results
([how](https://github.com/brokspace/brok-agent#context-packs)); the answer's
sources list its files, and a line says whether a pack was used. A question
brok answers itself with an [agent CLI](local-llm.md#agent-clis-as-models) does
not use packs yet.

### Pocket contexts

A [Pocket Context](pocket-context.md) installed with a shard (`contexts` in
`shard.json`, [ADR 0045](adr/0045-pocket-context-format-and-scope.md)) adds a
last section to `brok pack` and `brok_pack`: its items that match the words of
the task, best first.

- **When.** A pocket applies when its `applies_to` matches the workspace's
  index (languages as `brok recommend` names them, `files` and `paths` as
  globs); one with an empty `applies_to` always applies, and without an index
  only those do. `pack.pockets.disabled` in
  [`brok.yml`](configuration.md#pack) turns one off. Nothing else to configure.
- **How much.** At most the pocket's `budget_tokens` per pocket, at most a
  quarter of the pack's token limit for the whole section, and at most 8 items;
  4 when you have matching decisions of your own. Pockets come after every other
  section, so they never push out what the workspace says.
- **How far to rely on it.** Pocket items read as `suggestion` and are marked
  `pocket <shard>/<pocket>@<version>`, quoted with `>`, secrets masked. They
  never supersede, retire or outrank anything outside their pocket.
- **What is read.** Only pockets `shards.lock` records, compiled again from the
  installed sources; the shipped `pocket.json` is not trusted. A pocket whose
  sources changed since install, or no longer pass the checks, is left out with
  a note in the pack, never an error.
- **Search.** `brok search`, `brok memory search` and the MCP tools
  `brok_search` and `brok_memory_search` also return the items of the pockets
  that apply, after the memories they are listed with and never scored above
  them. Their id is `pocket:<shard>/<pocket>/<item>`, their kind `pocket`, and
  `--json` adds `scope: "pocket"`, `pocket: "<shard>/<pocket>@<version>"` and
  `standing: "suggestion"`.
- **Read only.** `brok memory confirm` and `brok memory forget` refuse a pocket
  item, and `brok_memory_save` refuses to supersede one: if you agree with it,
  copy it with `brok memory add`.
- **`--json`** of a pack adds `pocket` to each such item and
  `pockets: [{shard, pocket, version, digest, items_used, items_left_out}]` for
  the pockets that apply. Both are absent without pockets, so a workspace with
  no pocket installed gets exactly the pack it got before.

## Timeline

`brok timeline` shows how the project evolved, newest first: when decisions and
other knowledge were written, confirmed or replaced, and the commits and pull
requests behind them. It is a view over your memories, the [ADR
files](#adr-files) and the local git history: nothing is stored, and it needs no
index, model, daemon or network.

```sh
brok timeline                                       # the last 50 entries
brok timeline --since 2026-01-01 --until 2026-03-31
brok timeline --path src/auth                       # a file or folder (repeatable)
brok timeline --kind decision,pr                    # also -n, --max-commits, --json
```

Coding agents get the same from the MCP tool `brok_timeline`
([JSON](integrations.md#editors-and-scripts-json-output)).

**What is in it:**

| Entry | When |
|---|---|
| A decision, fact, note or handoff | The day it was written (`created`; the `Date:` of an ADR, else the commit that added the file), and the day it was last [confirmed](#confirming) (`brok_verified`) |
| A replacement | With the item that replaced another: it names what it replaced |
| A status change | A commit changed the status an ADR file or a shared memory states. Private memories keep no earlier versions |
| A commit | Knowledge names it as [evidence](#evidence), it changes a file that evidence names or that knowledge is in, or it names a pull request |

Other commits are not listed: that is `git log`. A pull request is read from the
subject alone (`Merge pull request #12`, `... (#12)` of a squash merge, or
`Merged PR 12:`), and nothing is asked of GitHub or any other server. `pr:`
evidence is not matched to commits.

**One entry for one thing.** A decision, the commit that added its file and the
commits its evidence names are one entry with all of them as `sources`. So are
the same text written twice on one day (a copy), a decision memory with the ADR
file it names, written the same day, and a replacement with the commit of that
day that marks the old one. An entry is dated by the earliest of what it records
and its commits in the range asked. Every entry names its sources: a commit, a
memory id or an ADR path.

**Filters.** `--since` and `--until` take `YYYY-MM-DD` in UTC, both included.
`--path` keeps entries whose commits change the file or something under the
folder, or whose knowledge is there or names it. `--kind` keeps entries of any
of: `recorded`, `status`, `verified`, `superseded`, `commit`, `pr` (what
happened), `decision`, `fact`, `note`, `handoff` (what it is about; a commit that
is only *about* a decision is not one).

**Bounds.** The newest 2,000 commits of each repository in the range are looked
at (`--max-commits`, up to 20,000), and the timeline says when there were more.
With `--path`, the newest 2,000 that changed the path are looked at too, so an
old change of a quiet file is still found.
Commits that knowledge names are found however old (the first 500), and marked
when they are not on the current branch. The repository of the workspace is
read (only its folder, when the workspace is a folder of a larger one) and up to
7 nested in it, none through a link. Status changes are read for the newest 200
changes of knowledge files. Renames are not followed. A shallow clone has only
the history it has. Git 2.31 or newer lists the files a merge changed.

**What stays out.** `session` records are never read into it, and nobody is
named: no author or committer, no fork owner of a merged branch, and e-mail
addresses in subjects are masked, as secrets are. A subject or a title can still
say a name. Your global and vault memories appear only when their evidence names
a commit or a file that is here. Only this workspace is read, not its [linked
workspaces](#linked-workspaces) or members; an [isolated
workspace](#isolated-workspaces) leaves out global and vault memories, and with
`memory.enabled: false` only ADR files and commits are used. The marks are those
of `brok memory list`: what the files state and what was replaced, without
checking the evidence ([review](#review) does that).

A source-control provider without history reports it
(`source control provider ... does not support history`), and the timeline then
has the knowledge only.

## Insights

`brok insights` says where the recorded knowledge of a project is thin. It is
off until you turn it on, it only reads, and it uses no model or network. Every
insight lists what it rests on, and all of them are hints.

```sh
brok insights enable                 # this workspace (--user: all of yours)
brok insights                        # --scope src/auth, --kind, -n, --dismissed, --json
brok insights dismiss <id>           # stop listing it (--undo)
brok insights save <id>              # keep it at the top (--undo)
brok insights convert <id> --title "Refunds are idempotent per order"
brok insights status                 # on or off, and the thresholds
brok insights set min-changes 25     # per workspace; no value puts the default back
brok insights set exclude vendor,tools
brok insights disable                # off, and the counts are deleted (--user: everywhere)
```

| Kind | What it says |
|---|---|
| `uncovered-module` | An important module has no decision, constraint (a memory tagged `constraint`) or ADR linked to a file in it |
| `decision-without-evidence` | A decision links nothing, or nothing that is still there. A pull request link is never checked, so it does not count |
| `shared-symbol` | Decisions with different texts are linked to the same symbol and do not name each other: they may disagree |
| `frequently-retrieved` | An item is returned so often that it could be a project guide |

**Modules.** A module is a folder with source files of its own (not the folders
under it), or a source file at the root. Documents, data, tests and `vendor/`,
`third_party/` and `fixtures/` folders are left out. Files come from the
[index](configuration.md#index), so run `brok index` first. A module is
important when it reaches one of these, and a threshold of 0 is not used:

| Setting | Default | |
|---|---|---|
| `min-symbols` | 30 | Definitions in the module (counted by builds with syntax-aware chunking only) |
| `min-kib` | 48 | KiB of source |
| `min-changes` | 10 | Commits of the last `days` days that changed one of its source files |
| `min-retrievals` | 10 | Times an item was returned in the last `days` days |
| `days` | 90 | The window of the two above (at most 365) |
| `exclude` | none | Files and folders nothing is said about |

A module counts as covered through a link that leads to a file in it. A
suggestion, a stale or a superseded item does not cover, and the insight names
it. `decision-without-evidence` and `shared-symbol` leave out suggestions and
items that are stale or superseded. A decision that names the others
(`brok_supersedes`, `brok_relates_to`, or a `memory:` or ADR link as evidence,
for example `brok memory link <id> memory:private:<other>`) settles a
`shared-symbol` hint. Stale and superseded here means what a file states or
what replaced it; [`brok memory review`](#review) checks changed evidence.

**Dismiss, save, convert.** A dismissed insight stays dismissed, also when the
module grows; a `shared-symbol` one comes back when one of its decisions changes.
A saved one is listed first, and stays listed when it is no longer found.
`convert` writes a memory in your words: it shows what it would save and asks
(`--yes` without a terminal), and takes `--title` (required), `--body`, `--kind`,
`--tag` and `--shared`. The memory is linked to what the insight is about, and
nothing is copied into its text. It is a `decision` unless you say otherwise, a
`fact` tagged `guide` for a frequently retrieved item, and a `note` about a
decision without evidence (to fix that one, use `brok memory link` instead).
A private one is `confirmed`; with `--shared`
it is a file of the repository for your team to review. There is no MCP tool for
any of this.

**Retrieval counts.** While insights are on in a workspace, brok counts the
memories and ADRs of that workspace that `brok search`, `memory search`,
`memory decisions search` and `show`, `pack`, `ask` answered by an agent CLI,
and the matching MCP tools return, so agents count too. Searches and packs that
other programs ask for through `brok run` (such as `brok-agent`) are not
counted. Each count is the day and a SHA-256 of `<scope>:<id>`: no query, prompt, title or
text. `metrics.enabled: false` in `brok.yml` stops the counting too.

**Your settings, not the project's.** Whether insights are on, the thresholds,
dismissals, saved insights and counts are in `insights/` of your [user
configuration directory](#where-memories-live), per project folder. None of it
is a key of `brok.yml`, so nothing in a repository can turn the counting on,
dismiss an insight or change a threshold. A repository does decide what there is
to look at: its shared memories and ADRs cover modules like any knowledge, and
`index.exclude` and `memory.enabled` apply. They never settle or hide what is
about your own items. This is not protection from a program that runs as you:
it can run `brok insights enable` or `dismiss --yes`. A moved project folder
starts again.

Only this workspace is read, not its [linked workspaces](#linked-workspaces) or
members. Global and vault memories may be about another project, so they cover
no module and are not reported as lacking evidence. Coding agents read the
insights with the MCP tool `brok_insights`
([JSON](integrations.md#editors-and-scripts-json-output)).

## Isolated workspaces

When you work for several clients, or on anything that must not mix with the rest, isolate the workspace:

```sh
brok init --isolated  # a new workspace, isolated from the start
brok isolate          # for this machine; the repository's files are not changed
brok isolate --off
```

or put `isolated: true` in `brok.yml` so it applies to everyone who clones the repository.

In an isolated workspace, global memories and your Obsidian vault are neither searched nor written: not by
the CLI, the agent, the editor or the tools your coding agents use. Private and shared memories work as
usual. `brok status` and `brok doctor` say that it is on and who turned it on.

- **The stricter setting wins.** `brok isolate --off` does not override `brok.yml`.
- **It takes effect at once**, also in processes already running. A setting file that cannot be read counts
  as isolated.
- The machine setting is `.brokspace/local.yml`, which Git ignores. A brok older than this feature does
  not read it, so it does not isolate: check with `brok doctor`.
- **Models stay apart.** `brok init --isolated` shows your default model and uses it only if you agree in
  a terminal (`--yes` is not that agreement), and a model chosen with `brok setup llm` in an isolated
  workspace does not become your default.
- **What you register is still searched.** `brok link add` and `brok workspace add` ask before bringing
  another folder's content into an isolated workspace (`--yes` without a terminal), and `brok status` and
  `brok doctor` list what is searched from other folders.
- **Others get less from it.** A workspace that links an isolated one, or has it as a member, searches its
  code and shared memories, never its private memories. As a member, it also does not pass on what it
  links.
- It is not a sandbox: shards and coding agents run with your permissions and can read files. Memories
  already saved as global stay global (`brok memory list --scope global`).

## Linked workspaces

Services and libraries rarely live alone. When you work on the `user`
service, Brokspace should know the `checkout` service it calls. Link it:

```sh
brok link add checkout ../checkout \
  --description "Carts and payments; the user service calls its createOrder API"
brok link add payments https://github.com/acme/payments.git --branch main
brok link list
brok link sync            # pull git links, re-index what brok manages
brok link remove payments
```

Links are kept in `brok.yml`, so you can also write them by hand (and
commit them with a shared `brok.yml`):

```yaml
workspace:
  links:
    checkout:
      path: ../checkout
      description: Carts and payments; the user service calls its createOrder API.
    payments:
      git: https://github.com/acme/payments.git
      branch: main
      memory: false   # do not search its memories
```

What brok does with each kind:

| Link | Index | Updates |
|---|---|---|
| `path` to a Brokspace workspace | Its own index and memories, read only | Its own `brok run` (or `brok link sync`). |
| `path` to any other directory | Indexed by this workspace in `links/<name>/state/` of its state | Every `brok start`, and `brok link sync`. |
| `git` URL | Cloned (shallow) into `links/<name>/src/` of its state and indexed there | `brok link sync` (fetch, then incremental index). |

Search results from a linked workspace keep paths you can open from your
workspace (`../checkout/src/orders.ts`, `links/payments/src/...` in its state)
and are labeled with the link (`@checkout`). They are weighted by
`search.link_weight` (0.8), so your own code wins ties. A link's
description is searchable too: questions about the dependency find what it
is and how you use it. Linked workspaces' shared memories (and private ones,
when the link is a Brokspace workspace on your machine that is not
[isolated](#isolated-workspaces)) are searched unless `memory: false`.

Links do not chain: the links of a linked workspace are not followed.

A link outside the project that you did not add yourself (it came with a cloned `brok.yml`, or you edited
the file) is read only after `brok trust`. See [Where your keys, questions and files may go](configuration.md#where-your-keys-questions-and-files-may-go).
`brok link add` restarts the background brok when it runs, so searches see
the new link at once.

## Configuration

```yaml
memory:
  enabled: true    # search memories and let tools save them
  sessions: true   # save editor chat sessions as memories
  global: true     # search your global memories in this workspace
  obsidian:        # optional: an Obsidian vault as one more store
    vault: ~/Documents/Obsidian/Main
    folder: Brokspace
search:
  link_weight: 0.8
```

See [configuration.md](configuration.md) for every key, and
[integrations.md](integrations.md) for the JSON output editors use.
