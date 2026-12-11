# Obsidian: memory and second brain

Brokspace memories are Markdown notes with a YAML front matter, and an
[Obsidian](https://obsidian.md) vault is a folder of Markdown notes. So an
Obsidian vault can be one more place Brokspace remembers things, and the
notes brok and your coding agents write show up in Obsidian next to the
rest of your thinking: graph, backlinks, search, Dataview, mobile.

Use it as an **optional** memory: nothing changes until you point brok at a
vault, and the default `private`, `shared` and `global` scopes keep working.

```text
  you / coding agent ──▶ brok memory add --scope obsidian ──▶ <vault>/Brokspace/*.md
                                                                      │
  brok search / brok ask / MCP  ◀── searched with your code ◀─────────┘
                                                                      │
  Obsidian (desktop, mobile, Sync)  ◀── same files ───────────────────┘
```

## Set it up (local vault)

A vault is any folder you opened in Obsidian (it contains a `.obsidian/`
folder). Tell brok where it is:

```sh
brok config set memory.obsidian.vault ~/Documents/Obsidian/Main
```

or in `brok.yml`:

```yaml
memory:
  obsidian:
    vault: ~/Documents/Obsidian/Main   # absolute, ~/... or relative to the workspace
    folder: Brokspace                   # where brok reads and writes, inside the vault
```

Then save to it with the `obsidian` scope:

```sh
brok memory add "Orders are idempotent per cart id" --kind decision --tag checkout \
  --scope obsidian --body "createOrder returns the existing order for a cart."
brok memory list --scope obsidian
brok memory search "idempotent"        # searches the vault folder with your code
```

Open Obsidian: the note is in `Brokspace/`, with its `kind`, `tags`,
`created` and `updated` as Obsidian properties.

What brok does and does not do with the vault:

| | |
|---|---|
| Writes | Only `<vault>/<folder>/` (default `Brokspace/`). |
| Reads | That folder; the whole vault only with `memory.obsidian.search: vault` (see [searching the whole vault](#searching-the-whole-vault)). Notes you add or edit by hand are searchable too. |
| Never touches | The rest of your vault (read only at most), and `.obsidian/` (your settings and plugins, never read). |
| Never creates | The vault itself. If `vault` does not exist, brok stops with an error instead of creating a lookalike folder (see [cloud vaults](#cloud-vaults)). |
| Forgetting | `brok memory forget` moves the note to `Brokspace/.forgotten/`, which Obsidian hides. Nothing is deleted. |
| Secrets | API keys, tokens, private keys and passwords are replaced with `[secret]` before a note is written, like every other scope. This matters more here: a vault is often synced to a cloud service. |

`folder` must be a relative path inside the vault (`Brokspace`,
`Work/Brokspace`): no `..`, no absolute path, no hidden folder.

A vault outside the project folder is read and written only after you approve it once with `brok trust`
in that workspace. The approval covers the settings that decide what is read and written: the `folder`, `read_only`,
`names` and, with `search: vault`, the whole vault and its `exclude` list (`brok trust` prints them). When `brok.yml`
changes one of them, brok asks again and reads or writes nothing in the vault until you approve. If you approved a
vault with `search: vault`, a `folder` other than `Brokspace` or `read_only: true` before this check existed, run
`brok trust` once more. An approval of the default setup (the `Brokspace` folder, writable) stays valid.

A vault **inside** the project folder is read as it is, and written only after the same `brok trust`:
`brok.yml` and the folder both belong to the repository, so your private memories would land in its
working tree and could be committed. A `read_only` copy needs nothing. Links committed in such a vault
are not followed out of the project unless you approve where they lead.

## Readable names, links and export

```yaml
memory:
  obsidian:
    vault: ~/Documents/Obsidian/Main
    names: title          # id (default) or title
```

With `names: title` a new note is `Use Redis.md` instead of `20261122-use-redis.md`. Characters that a system or Obsidian refuse are removed, and a taken name gets a number. The memory keeps its id in the `id` property (and in `aliases`, so `[[20261122-use-redis]]` still resolves), so you can **rename or retitle the file** and brok keeps updating the same note. Existing notes are not renamed, and properties you add are kept when brok rewrites a note ([what a rewrite keeps](memory.md#what-a-rewrite-keeps)). A note with invalid front matter, or from a newer `brok_schema`, is never rewritten, by a save or by export ([files brok does not rewrite](memory.md#files-brok-does-not-rewrite)).

Every note brok writes to the vault also gets, when there is something to say:

| Property | Content |
|---|---|
| `related` | Up to 5 `[[wikilinks]]` to memories in the folder whose title the note mentions, or that share two tags. Obsidian draws them in the graph. Links are made when a note is written, toward notes that already exist. |
| `files` | Workspace files of the note, for Dataview: those of its [evidence](memory.md#evidence) first, then those the text mentions (`src/auth.rs`). Derived: edit `brok_evidence`, not this list. |

To bring the memories you already have into the vault:

```sh
brok memory export --obsidian
```

It copies the private and shared memories (not session records), keeping ids and dates, with secrets masked. Running it again only writes what changed since; a note in the vault that is newer is left alone.

Export replaces only its own copies, and only while you have not edited them. It marks each with a `brok_export` property; a note you wrote, one saved with `--scope obsidian`, or a copy whose title, kind, tags, source, text or `brok_` knowledge keys you changed (confirming it counts) is kept and listed (`kept` in `--json`). Rename or delete it to export that memory again. Properties you add do not count as an edit. Copies made by brok 0.21 or older are marked the next time you export while they still match their memory; one whose memory changed before that is kept.

Saving by id (`--scope obsidian --id a`) never replaces a file `a.md` whose `id` property says something else.

## Knowledge properties

The [`brok_` keys](memory.md#engineering-knowledge) are ordinary text and list properties in Obsidian. A note in the memory folder with none of them, written by you, is `confirmed`; what an agent saves is a `suggestion` until you run `brok memory confirm`. Notes elsewhere in the vault are never `confirmed`, and in a vault that several workspaces use, an agent's suggestion is marked in each.

A copy made by export never stands higher than its source: a copy of a shared memory gets `brok_origin: repository`, a copy of a suggestion `brok_origin: inferred`, and status, evidence and references are carried over. Confirm a copy to make it yours; export then leaves it alone.

A note written by hand without an `id` property is known by its file name, so renaming it leaves references to it unresolved, and only names made of letters, digits, `-` and `_` can be referred to.

## A read-only vault

```yaml
memory:
  obsidian:
    vault: .brokspace/shards-data/brok-obsidian/vault   # a copy another tool keeps
    search: vault
    read_only: true
```

With `read_only: true` brok reads every note and never writes: saving to the `obsidian` scope and `memory export --obsidian` are refused with an explanation. Use it for a copy that something else keeps up to date, such as the mirror of a remote vault made by the [brok-obsidian](https://github.com/brokspace/brok-obsidian) shard, where anything brok wrote would be overwritten by the next sync.

## A remote vault

For a vault that lives on another machine or device and that none of the sync methods below bring here, the
[brok-obsidian](https://github.com/brokspace/brok-obsidian) shard reads it through the community
[Local REST API](https://github.com/coddingtonbear/obsidian-local-rest-api) plugin and **mirrors it into a
local, read-only folder** that brok searches like any other vault (the setup is in the shard's README; its
mirror is the vault shown in [a read-only vault](#a-read-only-vault)). Nothing changes for you until you
install it: brok itself makes no network request for a vault and has no setting for an API key.

Why a mirror and not a live connection (the decision and the threat model are in
[ADR 0016](adr/0016-remote-obsidian-vaults-by-mirroring.md)):

| | Mirror (the shard) | A live source inside brok (not built) |
|---|---|---|
| Notes found, ranked and shown | Exactly as for a local vault: paths, titles, tags, wikilinks, secrets masked | A second code path with its own ranking |
| Vault offline | The last copy is still searched | Every search waits for the other machine or fails |
| The API key (it can change and delete notes) | In the shard, from an environment variable, never in `brok.yml`; the shard sends only `GET` | In the core binary |
| Approval | The shard's permissions at install, and `brok trust` for the folder as for any vault | A new network target for `brok trust` |
| Cost | A copy of the notes under `.brokspace/` on this machine (use the shard's `exclude`) | None |

The maintainer confirmed on 2026-12-11 that the mirror stays and a live source inside brok is not pursued ([why it is out of scope](https://github.com/brokspace/brok/blob/staging/.out-of-scope/live-remote-obsidian-source-in-core.md)).

The shard trusts only the certificate authority you give it (no option to skip verification), refuses
redirects and other hosts, and bounds time, notes and bytes. It has not been run against the real plugin on a
release yet.

## Searching the whole vault

Off by default. To let search, `brok ask` and your agents read every note of the vault:

```sh
brok config set memory.obsidian.search vault
```

```yaml
memory:
  obsidian:
    vault: ~/Documents/Obsidian/Main
    search: vault                    # folder (default) or vault
    exclude: [Private, "Journal/2024"]
```

- **Read only.** brok writes nowhere but `folder`. `memory list` and `memory forget` keep working on memories, not on your other notes.
- **Skipped:** hidden folders (`.obsidian/`, `.trash/`), everything in `exclude` (folders, files or globs such as `*.excalidraw.md`, relative to the vault), symbolic links, files that are not Markdown and notes larger than `index.max_file_kb`.
- **Found by:** the file name (spaces and accents included), the text, the `tags` and `aliases` properties, inline `#tags` and `[[wikilinks]]`. Results show the note's full path, so you can open it.
- **Secrets** in notes are replaced with `[secret]` in results, which may be sent to your LLM. Still, exclude folders that you do not want an LLM to see.
- **Size budget:** up to 20,000 notes or 64 MB of text, 8,000 characters per note; brok logs a warning when a vault is larger. A generated vault of 10,000 notes (40 MB) answered `brok memory search` in under a second using about 50 MB of memory on a laptop.
- Vault notes are ranked together with your memories.

## Cloud vaults

Obsidian has no network API for notes: a "cloud vault" is a **local folder
that a sync client keeps up to date**. brok works with that folder, so every
sync method works the same way: point `memory.obsidian.vault` at the local
copy.

| How the vault syncs | What to point `vault` at | Notes |
|---|---|---|
| **Obsidian Sync** (official, paid) | The vault folder on this machine | Notes brok writes are uploaded when the Obsidian app syncs. Keep Obsidian open, or open it before you expect the notes on another device. |
| **iCloud Drive** | `~/Library/Mobile Documents/iCloud~md~obsidian/Documents/<vault>` (macOS) | Make sure the folder is downloaded ("Keep downloaded"), or notes may be placeholders. |
| **Dropbox, OneDrive, Google Drive** (desktop clients) | The vault folder inside the synced directory | Wait for the client to finish the first sync before you rely on it. |
| **Syncthing** | The vault folder | Peer to peer, no cloud account. |
| **Git** (for example the Obsidian Git plugin) | The vault repository | Commit and push as you do for code. A vault in a team repository is a shared second brain. |

Things to know:

- **A missing vault is an error, not a new folder.** If the sync folder is on
  a drive that is not mounted (or the client is signed out), brok refuses to
  save with `no Obsidian vault: ... (is the vault's sync folder mounted?)`.
  Reading is the same: its notes are simply not searched until it is back.
- **Conflicts** are resolved by your sync tool. Two devices editing the same
  note produce a conflict copy; brok treats it as one more note. brok writes
  each memory to its own file, so conflicts only happen
  when you edit the same note in two places.
- **Windows and WSL**: use the Windows path in `brok.yml` when brok runs on
  Windows (`C:/Users/you/Obsidian/Main`), and `/mnt/c/Users/you/Obsidian/Main`
  when it runs in WSL. Avoid putting the vault inside a Linux-only path
  Obsidian on Windows cannot see.
- **A vault on another machine or device** that no sync client brings here:
  see [a remote vault](#a-remote-vault).

## A second brain with your coding agents

Your agents read and write memories over MCP (`brok_memory_save`,
`brok_memory_search`, `brok_memory_recent`). The `scope` argument accepts
`obsidian` once a vault is configured, so an agent can save a decision
straight into your second brain. Tell it when to do that, for example in
`AGENTS.md` or `CLAUDE.md`:

```markdown
When we settle an architecture decision, save it with `brok_memory_save`
using `scope: "obsidian"` and `kind: "decision"`. Keep everything else
in the default private scope.
```

What an agent saves is a [suggestion](memory.md#standing): run `brok memory
confirm <id>` for the ones you agree with.

Practical ways to use the vault together with Brokspace:

- **Decision log.** Decisions the agents and you take land in
  `Brokspace/` with `kind: decision`. A Dataview table keeps a living log:

  ````markdown
  ```dataview
  TABLE kind, tags, brok_origin, updated
  FROM "Brokspace"
  WHERE kind = "decision"
  SORT updated DESC
  ```
  ````

- **Link ideas to memories.** Add `[[wikilinks]]` in a note's body, or link
  to a Brokspace note from a daily note. Obsidian's backlinks and graph show
  how decisions relate. brok indexes the note's text, links included, so a
  search for the linked name finds the memory.
- **Hand-written notes count.** A note you write in `Brokspace/` (with or
  without front matter) is searchable by `brok search`, `brok ask` and your
  agents. Without front matter, its first heading becomes its title.
- **Handoffs between tools.** End a session with
  `brok memory add "Where I stopped" --kind handoff --scope obsidian`, then
  pick it up from the phone or another machine.
- **One vault, many workspaces.** Every workspace can point at the same
  vault. Use a different `folder` per workspace (`Brokspace/shop`,
  `Brokspace/payments`) to keep them apart, or one folder to share.

## Configuration

```yaml
memory:
  obsidian:
    vault: ~/Documents/Obsidian/Main
    folder: Brokspace
```

| Key | Default | Description |
|---|---|---|
| `memory.obsidian.vault` | unset (off) | The vault folder. Must exist. |
| `memory.obsidian.folder` | `Brokspace` | Folder inside the vault for brok's notes. |
| `memory.obsidian.search` | `folder` | `folder`: search only that folder. `vault`: search every note, read only. |
| `memory.obsidian.names` | `id` | `id` or `title`: how new notes are named. |
| `memory.obsidian.read_only` | `false` | Never write into the vault (needs `search: vault`). |
| `memory.obsidian.exclude` | `[]` | Folders, files or globs of the vault never searched in `vault` mode. |

Memory must be on (`memory.enabled: true`, the default). See
[memory.md](memory.md) for the other scopes and [configuration.md](configuration.md)
for every key.

## Search from inside Obsidian

The [Brokspace plugin for Obsidian](https://github.com/brokspace/brok-obsidian/tree/staging/plugin) adds the
command "Search Brokspace" to the vault: it runs `brok search --json` on this computer (the
[JSON contract](integrations.md#editors-and-scripts-json-output)) and opens a result that is a note of the
vault. Desktop only, read only, no network. It is not released yet and not in the community plugin store; the
plugin's README has the install steps.

## Not yet

These are not implemented:

- Saving memories to a vault on another machine: the remote vault is read only.
- A live search of a remote vault without a local copy (see [a remote vault](#a-remote-vault) for why not).
- The Obsidian plugin in the community plugin store, and for mobile Obsidian.
