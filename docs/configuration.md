# Configuration reference

`brok init` writes `.brokspace/brok.yml` with comments (commands that change
the file, like `brok setup llm`, keep them; comments you add yourself are
dropped when brok rewrites the file). Every key is optional;
missing keys take the defaults below. Unknown keys are rejected with a
"did you mean" style error, so typos never go unnoticed.

Changes take effect on the next command (or after restarting `brok run`).
`brok config get [key]`, `brok config set <key> <value>` and `brok config
unset <key>` read and change the file from scripts and editors, with the
same validation.

Changing `embeddings.model`, `embeddings.dimensions` or setting `index.store` to a store other than the
index has triggers a rebuild of the affected partitions on the next `brok index`. With `auto`, an index made
with LanceDB is left alone: `brok status` and `brok doctor` say so, and `brok index --rebuild` converts it to
the built-in store (embedding everything again). Switching between `auto` or `arrow` and `qdrant` rebuilds
nothing, embeds nothing and deletes nothing, on this machine or on the server.

## Editor validation

A JSON Schema of `brok.yml`, generated from brok's config types, is published at
<https://raw.githubusercontent.com/brokspace/brok/staging/docs/brok.schema.json>
([`docs/brok.schema.json`](brok.schema.json)). `brok init` starts the file with a header that
editors using the YAML language server (VS Code's YAML extension, Neovim, Helix, Zed) pick up for
completion and validation:

```yaml
# yaml-language-server: $schema=https://raw.githubusercontent.com/brokspace/brok/staging/docs/brok.schema.json
```

Add that line to an older `brok.yml` to get the same. `brok config schema` prints the schema of the
brok you run, which works offline and matches that version exactly. The published file follows the
default branch, so it can describe keys newer than your release; a key your brok does not know is
still rejected when brok loads the file. CI fails when the committed schema is out of date; after
changing a config type, run `BROK_UPDATE_SCHEMA=1 cargo test -p brok-core config`.

The schema checks the shape of the file (keys, types, defaults). Rules that depend on values, such as
`version` being 1, `llm.default` naming a configured provider or `llm.roles` using known role names, are
still checked by `brok config` and when brok loads the file.


## `isolated`

`isolated: true` keeps a workspace apart from your other ones: global memories and your Obsidian vault
are neither read nor written in it ([Isolated workspaces](memory.md#isolated-workspaces)). It applies to
everyone who uses the repository; `brok isolate` does it for your machine only. A brok older than this
key stops on it.

## `workspace`

| Key | Default | Description |
|---|---|---|
| `submodules` | `true` | Index git submodules and git repositories nested in the workspace (up to 4 levels, e.g. a folder of repos) as independent *hot* partitions. |
| `global_shards` | `true` | See the shards installed with `brok shard install --global` (skills, agent profiles, tools). `false` keeps this workspace to its own shards. An isolated workspace never sees them. See [install scope](shards.md#install-scope). |
| `links` | `{}` | Workspaces this one depends on, by name: their code and memories are searched too. Manage them with `brok link`; see [memory.md](memory.md#linked-workspaces). |

Each `links.<name>` entry:

| Key | Default | Description |
|---|---|---|
| `path` | | A directory, absolute or relative to this workspace's root. Set `path` or `git`. |
| `git` | | A git URL, cloned into `links/<name>/src/` of the workspace state by `brok link sync`. |
| `branch` | remote default | Branch of a `git` link. |
| `description` | | What it is and how this workspace uses it; searched, so the LLM learns about the dependency. |
| `memory` | `true` | Also search its memories. |

## `index`

Files that hold credentials are never indexed, whatever the patterns say: `.env` and `.env.*` (except
`.env.example`, `.env.sample` and `.env.template`), private keys and key stores (`id_rsa*` and the like,
`*.pem`, `*.key`, `*.p12`, `*.pfx`, `*.jks`, `*.keystore`, `*.kdbx`, `*.asc`, `*.gpg`), `.npmrc`, `.netrc`,
`.pypirc`, `.git-credentials`, `credentials`, `credentials.json` and `secrets.json`/`.yml`/`.yaml`. This goes by
file name: a secret written inside another file is indexed with it. `brok review` and `brok commit` leave changes
to these files out of what the model sees, and say so. After upgrading from brok 0.15.0 or older, run
`brok index --rebuild` to remove their earlier content from disk.

| Key | Default | Description |
|---|---|---|
| `include` | `["**/*"]` | Globs (relative to the workspace root) of files to index. |
| `exclude` | `.git`, `.brokspace`, `target`, `node_modules`, `dist`, `build`, lock files (`*.lock`, `pnpm-lock.yaml`, `package-lock.json`, `npm-shrinkwrap.json`, `go.sum`), `*.min.js` | Globs to skip. `.gitignore` files are always honored on top of this, also when one changed file is indexed. |
| `max_file_kb` | `512` | Larger files are skipped. Binary files (NUL bytes) and non UTF-8 files are always skipped, and symbolic links are never followed. |
| `max_chunk_lines` | `120` | A syntactic unit longer than this is split: containers into members, other nodes at line boundaries. |
| `store` | `auto` | `auto` (a new index uses the built-in store, `arrow`; an index made with LanceDB keeps it while this build has it), `lancedb` (needs a build with LanceDB: `cargo install brok-cli --features lancedb`) or `arrow` (memory-mapped Arrow IPC, exact vector search below `ann_threshold` chunks, an approximate index above it, see `ann`). `qdrant`: the built-in store plus a search copy of the vectors on a Qdrant server **you connect on this machine** with `brok store connect`; without that connection it behaves as `arrow` and nothing leaves the machine. See [the vector server](vector-server.md). |
| `ann` | `auto` | Approximate vector index of the built-in store ([ADR 0029](adr/0029-ann-vector-index-for-the-built-in-store.md)). `auto`: a partition with at least `ann_threshold` chunks gets an HNSW graph file next to each big segment (`seg-*.ann`) and searches through them; smaller partitions search exactly, as before. `off`: always exact (graph files already written are left unused). A missing or damaged graph file never breaks a search: that segment is searched exactly. `brok status` and `brok doctor` show whether it is in use and its measured recall. Not used by LanceDB, which has its own index. |
| `ann_threshold` | `100000` | Live chunks of a partition from which `ann: auto` builds and uses graphs. Graphs are built by the next write or `brok index` after the partition passes it (about 0.4 ms per vector on four cores: some minutes for 400 000 chunks, once). |
| `low_priority` | `true` | Background indexing (reading, chunking, embedding) runs on its own threads at low OS priority: nice 10 and best-effort I/O level 7 on Linux, background QoS on macOS, below normal on Windows. Searches keep normal priority. `false` turns it off. |
| `adaptive` | `true` | Adapts indexing to the machine between batches: on battery, with less than 15% of memory available, or while other programs use most of the CPU, batches shrink to the limits of the `low` profile; with less than 5% (or 256 MiB) available, indexing waits up to 5 seconds for memory and goes on with a quarter of those batches. A container's memory limit counts where there is one. What a platform cannot report counts as no pressure. Results are the same; only the pace changes. `false`: the resource profile alone decides. |
| `max_parallel_files` | by [profile](#runtime) | Files read and chunked at the same time: a number of at least 1, or `auto` (every core). |
| `max_inflight_bytes` | by [profile](#runtime) | Bytes of files read and chunked before they are written. A batch of files ends before the file that would pass it, and the next one is read only after the batch is written, so memory stays bounded; a file larger than the whole budget is indexed alone, never skipped and never blocking. Memory is about 3 to 4 times this, as the text exists as bytes, a string and chunks. `0` turns the budget off. |

## `runtime`

| Key | Default | Description |
|---|---|---|
| `resource_profile` | `balanced` | How much of the machine indexing may use: `low`, `balanced` or `fast`. |
| `shard_sandbox` | `off` | Whether the OS enforces the file system and network permissions of shards: `off`, `auto` (Landlock on Linux 5.13+, one warning where it cannot) or `strict` (no shard starts that cannot be enforced). `shards.<name>.sandbox` overrides it for one shard. What is and is not limited: [shards.md](shards.md#os-sandbox-linux). A brok older than this key refuses it. |
| `telemetry.otlp` | off | Opt-in export of the supervisor's metrics and spans to an OpenTelemetry collector: `enabled`, `endpoint`, `signals` (`metrics`, `traces`), `interval_seconds`, `headers_env`. Nothing is sent unless `enabled: true` and the endpoint is valid (`https`, or this machine). What is exported, and what never is: [shards.md](shards.md#sending-it-to-an-opentelemetry-collector-opt-in). |

A profile only fills in what `index:` and `embeddings:` leave out: **a key you set always wins**, and a
file without `runtime` indexes as brok always did. Results do not depend on the profile: the same files give
the same chunks, ids and search results (the profile changes memory and time, never what is indexed). The one exception is the order of chunks that
score exactly the same, which follows how the store was written and could already differ between runs.

| | `low` | `balanced` (default) | `fast` |
|---|---|---|---|
| Files chunked at once (`index.max_parallel_files`) | 2 | every core | every core |
| Bytes in flight (`index.max_inflight_bytes`) | 8 MiB | no byte limit | no byte limit |
| Files per batch | 64 | 512 | 1024 |
| Written to disk during a run, after | 16 MiB of files | once, at the end | once, at the end |
| Chunks embedded and appended per group | 64 | 256 | 512 |
| Chunks embedded between two saves, at most | 512 | 4096 | 4096 |
| Texts per inference batch (`embeddings.batch_size`) | 1 | 1 | 1, or 4 on a GPU (`cuda`, `coreml`, `directml`) |
| Threads of the embedding model (`embeddings.threads`) | 2 | the machine's, at most 8 | the machine's, at most 8 |
| Model loaded (`embeddings.preload`) | when a text needs it | when a text needs it | when a text needs it |
| Model freed after (`embeddings.unload_after_secs`) | 300 s without use | 300 s without use | never |

`balanced` is the behaviour before profiles existed, and a test keeps it so, except that the embedding model is loaded when a text first needs it and freed after 5 minutes idle ([ADR 0049](adr/0049-embedding-model-loaded-on-demand-by-default.md)): commands that need no vector and an idle daemon use about 230 MB less, and the first search after a pause waits about 0.2 s for the model. `embeddings.preload: true` loads it at start and keeps it, as before. `low` is for a laptop that
shares its memory with an IDE, containers or a local model: indexing takes longer. Measurements are in
[benchmarks](benchmarks.md#resource-profiles). `brok status` and `brok doctor` show the profile in use.
The background `brok run` reads it at start (`brok restart` after changing it). An older brok does not know
the `runtime` section and refuses a file that has one.

## `embeddings`

| Key | Default | Description |
|---|---|---|
| `enabled` | `true` | `false` runs on BM25 text search only: no download, minimal memory. |
| `model` | `nomic-embed-text-v1.5` | `nomic-embed-text-v1.5`: English, ~140 MB, ~0.4 GB, faster. `qwen3-embedding-0.6b` (opt-in, `brok init --model qwen3-embedding-0.6b`): multilingual and code aware, ~625 MB download, ~1.2 GB in memory. Changing it embeds the index again at the next `brok index`; `brok status` and `brok doctor` warn until then (ADR 0048). |
| `variant` | `quantized` | `quantized` (int8) or `full` (fp32, ~550 MB, nomic only). |
| `dimensions` | `768` | Matryoshka truncation. nomic: `64`, `128`, `256`, `512` or `768`; qwen3: 32 to 1024. 768 is what every index so far stores. |
| `device` | `auto` | `auto`, `cpu`, `cuda`, `coreml`, `directml` (GPU devices need the matching build feature). |
| `batch_size` | `1` (by [profile](#runtime)) | Texts per inference batch. Memory grows steeply with it and a CPU gains no speed ([measurements](benchmarks.md#embedding-batch-size)); GPU builds may want more. |
| `threads` | by [profile](#runtime) | Threads the model uses: a number of at least 1, or `auto` (the machine's, at most 8). |
| `unload_after_secs` | by [profile](#runtime) | Frees the model after this many seconds without a text to embed, and loads it again with the next one (a few seconds). The model is then also loaded when first needed instead of at start, so opening the index or finding nothing changed does not load it. `0` keeps the model once loaded. Off with `fast`. |
| `preload` | `false` | `true` loads the model when brok starts and keeps it (the behaviour before [ADR 0049](adr/0049-embedding-model-loaded-on-demand-by-default.md)), unless `unload_after_secs` is also set. |

Model files are downloaded once per user and shared by every workspace:
`~/.cache/brokspace/models` (Linux), `~/Library/Caches/brokspace/models`
(macOS), `%LOCALAPPDATA%\brokspace\models` (Windows). Set `BROK_MODELS_DIR`
to use another directory. A copy inside `cache/models/` of the workspace state (from
older versions) keeps working.

## User defaults

`brok setup llm` also stores your LLM choice in the user configuration
(`~/.config/brokspace/config.yml`, `~/Library/Application Support/brokspace/`
or `%APPDATA%\brokspace\`; override with `BROK_CONFIG_DIR`). `brok init`
applies it to every new workspace, so you choose a model once per machine. An
[isolated workspace](memory.md#isolated-workspaces) neither takes it without your agreement nor changes it.

The same file keeps your default [level](levels.md) under `level`
(`brok level set <level> --user`), used by every workspace that sets none
(`brok level set <level>` sets one for a workspace on this machine, in its
git-ignored `.brokspace/local.yml`, never in `brok.yml`). A brok older than
levels reads a user configuration holding one as unreadable and ignores it.

`brok hub reports off` writes `hub: {report_installs: false}` there: no install
is reported to the Shard Hub from any workspace of yours, whatever `brok.yml`
says ([Install counts and votes](shards.md#install-counts-and-votes)). `brok hub
reports on` removes it, and `brok hub reports` shows the effective setting. A
brok older than this key reads the file as unreadable and ignores it (your LLM
and level defaults too), as for `level`.

## `search`

| Key | Default | Description |
|---|---|---|
| `limit` | `8` | Default number of results. |
| `cold_weight` | `0.85` | Score multiplier for partitions other than the one you run the command from. |
| `link_weight` | `0.8` | Score multiplier for results from linked workspaces. |

## `pack`

Context Packs (`brok pack`, [memory.md](memory.md#context-packs)). Absent while the defaults apply.

| Key | Default | Description |
|---|---|---|
| `engine` | `lexical` | How `brok pack` and `brok_pack` pick code. `lexical`: the words and names of the task. `graph`: also a walk over imports, test pairs and files changed together in the local git history, with recent changes counted more ([Context Packs](memory.md#context-packs), [ADR 0044](adr/0044-context-engine-for-packs.md)). `--engine` overrides it for one pack. |
| `pockets.disabled` | `[]` | Installed [Pocket Contexts](memory.md#pocket-contexts) that never enter a pack, as `<shard>/<pocket>`. Any other installed pocket is used when its `applies_to` matches. |

## `memory`

| Key | Default | Description |
|---|---|---|
| `enabled` | `true` | Search memories with the code and let `brok memory`, editor extensions and MCP tools save them. |
| `sessions` | `true` | Save chats with the Brokspace agent in your editor as `session` memories. |
| `global` | `true` | Search your global memories (every workspace) here too. |
| `obsidian.vault` | unset | Folder of an Obsidian vault to use as one more memory store (`--scope obsidian`). Local or cloud-synced; it must exist. See [obsidian.md](obsidian.md). |
| `obsidian.folder` | `Brokspace` | Folder inside the vault where brok reads and writes memories (relative, no `..`). |
| `obsidian.search` | `folder` | `vault` also searches every note of the vault, read only. See [obsidian.md](obsidian.md#searching-the-whole-vault). |
| `obsidian.names` | `id` | `title` names new notes after their title (`Use Redis.md`). See [obsidian.md](obsidian.md#readable-names-links-and-export). |
| `obsidian.read_only` | `false` | Never write into the vault, for a mirrored copy. Needs `search: vault`. |
| `obsidian.exclude` | `[]` | Folders, files or globs of the vault never searched. |
| `adr_folders` | `docs/adr`, `doc/adr`, `docs/decisions` | Folders of the project whose ADR files `brok memory decisions` reads, relative to the workspace root; `[]` reads none. See [ADR files](memory.md#adr-files). An older brok refuses a `brok.yml` with this key. |
| `review_after` | `180` | Days after which a memory that was neither written nor checked is up for [review](memory.md#review); `0` turns it off. An older brok refuses a `brok.yml` with this key. |

See [memory.md](memory.md) for where memories live and how they are captured.

## `metrics`

| Key | Default | Description |
|---|---|---|
| `enabled` | `true` | Record timings and counts of searches, answers, indexing and errors in `metrics/` of the workspace state. They never leave the machine; `brok stats` shows them, and `brok usage` the tokens the providers reported. |
| `retention_days` | `90` | Older months are deleted when brok starts (1 to 3650). |

See [troubleshooting.md](troubleshooting.md#metrics) for what is recorded.

[Insights](memory.md#insights) are not a key of `brok.yml`: each user turns them on with `brok insights enable`. `metrics.enabled: false` also stops their retrieval counts.

## `storage`

When `brok doctor` and `brok storage` warn about disk use. Both keys are in MiB; 0 turns a warning off.

| Key | Default | Description |
|---|---|---|
| `warn_above_mb` | `5120` | Warn when this workspace keeps more (its state and shared memories; the embedding models shared by all workspaces are not counted). |
| `warn_reclaimable_mb` | `1024` | Warn when `brok gc` could free more. |

```yaml
storage:
  warn_above_mb: 10240
  warn_reclaimable_mb: 0   # never warn about leftovers
```

See [troubleshooting.md](troubleshooting.md#a-workspace-takes-too-much-space) for what counts and what `brok gc` removes.

## `validation`

The project's checks, run by `brok verify`
([ADR 0019](adr/0019-validation-profiles-and-approval.md)). Without this section, `brok.yml` and every
other command behave as before.

```yaml
validation:
  profiles:
    default:
      steps:
        - name: format
          command: cargo
          args: [fmt, --check]
          paths: ["**/*.rs", rustfmt.toml]
        - name: tests
          command: cargo
          args: [test]
          timeout_secs: 900
```

| Key | Description |
|---|---|
| `profiles.<name>.steps` | Checks, run in order. `default` is used when no profile is named. |
| `name` | Name shown in results, unique in its profile. |
| `command` / `args` | One program and its arguments. There is no shell: no pipes, `&&` or variable expansion. A `command` ending in `.wasm` is a [WebAssembly module](#webassembly-steps). |
| `paths` | Globs relative to the workspace that make the step apply when only changed or staged files are checked. Empty: it always applies. |
| `timeout_secs` | Default 600, at most 86400. |
| `required` | Default `true`. An optional step never changes the overall result. |
| `profiles.<name>.confine` | Optional. Asks to [limit what the steps may write](#confinement): `{}`, or `{write: [folders]}`. |

A brok older than this section stops on it as an unknown key.

### Running the checks

```sh
brok verify                      # the default profile
brok verify --profile release
brok verify --changed            # only steps whose paths match what is not committed
brok verify --staged             # only steps whose paths match what is staged
brok verify --list               # show the commands, run nothing
brok verify --yes                # for CI: approve this run only
brok verify --yes --json         # the result as JSON
brok verify --confine            # limit what native commands may write (Linux)
brok verify --require-confinement   # and run none that cannot be limited
```

`brok.yml` comes with the repository, so `brok verify` shows the commands and asks before it runs them.
Your answer is kept in your user configuration directory (`approvals.json`) for that folder and that
profile, until the profile changes. Without a terminal, unapproved commands do not run.

Approval is not a sandbox: unless a [limit](#confinement) says otherwise, the checks run with your permissions and
environment, and approving `./scripts/test.sh` approves that command line, not what the script contains. Read them
before you approve a repository you do not trust.

| Result | Meaning | Exit code |
|---|---|---:|
| passed | every required step passed | 0 |
| partial | all that applied passed, and some steps were skipped | 0 |
| failed | a required step failed or ran out of time | 1 |
| incomplete | a required step could not start, or did not run; or `--require-confinement` held a step back | 3 |

With `--changed` or `--staged` (both need Git), a step with `paths` runs only when one of them matches a
changed path; `*` stays inside a folder and `**` crosses folders. Deleted files and both names of a
renamed file count. Steps without `paths` always run, and a changed submodule or nested repository
selects every step. `--staged` only chooses the steps: they run on the files as they are on disk, and
brok says so when those differ from what is staged.

Every step that applies runs, in order, even after one fails. When a step runs out of time, or you press Ctrl+C, the
step and the processes it started are ended. The end of a failed step's output is shown, with what
looks like a secret masked. On Windows, commands such as `npm` are found as `npm.cmd`.

### Confinement

Optional ([ADR 0025](adr/0025-optional-confinement-for-verify.md)). What it can do depends on what a step runs and
where:

| Step | Platform | Writing | Reading | Network |
|---|---|---|---|---|
| Native command | Linux 6.2 or newer with Landlock | limited, when asked | not limited | not limited |
| Native command | older Linux, macOS, Windows | `unsupported` | not limited | not limited |
| [`.wasm` module](#webassembly-steps) | Linux, macOS, Windows | limited, always | limited, always | none, always |

`brok review --report --verify` runs the checks under the same limits and says so on standard error; its report
does not carry the per-step status.

#### Write limit for native commands

Ask for it with `--confine`, or in the profile, where it is part of what you approve:

```yaml
validation:
  profiles:
    default:
      confine:                 # `confine: {}` asks without adding folders
        write: [~/.cargo]      # absolute, or starting with ~/
      steps:
        - name: tests
          command: cargo
          args: [test]
```

A limited command, and everything it starts, may write only to:

- the workspace;
- a temporary folder made for the run, set as `TMPDIR` and removed afterwards;
- `/dev`;
- your cache folder (`XDG_CACHE_HOME`, else `~/.cache`);
- the folders in `confine.write` that exist.

Toolchains write elsewhere too: list their folders (`~/.cargo`, `~/.npm`). A denied write shows as "permission
denied" in the step's output. Tools that write to `/tmp` instead of `TMPDIR`, and `sudo` or other setuid programs,
fail in a limited step.

**This is a write limit, not a sandbox.** It guards against a check, or a dependency's script, that writes where it
should not. It does not make code you do not trust safe to run:

- the command can read everything you can read (SSH keys, tokens, other repositories), send it over the network, and
  gets your environment with any key in it;
- it can talk to local sockets, and through them get out: the Docker socket, or systemd over D-Bus;
- it can change anything in the workspace, including scripts that run later and `.git` hooks;
- permissions, owners and timestamps of your files are not covered.

Where the limit cannot be applied (macOS, Windows, Linux older than 6.2 or without Landlock) the commands run with
your permissions and the output says `unsupported`. `--require-confinement` does not run them instead, and the
result is `incomplete`.

#### WebAssembly steps

A step whose `command` ends in `.wasm` is a WASI preview 1 module (what `wasm32-wasip1`, TinyGo or the WASI SDK
build), run by brok's own runtime on every platform:

```yaml
        - name: licenses
          command: tools/check-licenses.wasm   # relative to the workspace
          args: [--report, /brok-tmp/licenses.txt]
```

It is always sandboxed, with or without `--confine`. It can read **and write** these folders and no others:

| In the module | On your machine |
|---|---|
| relative paths | the workspace |
| `/brok-tmp` (`TMPDIR`) | the temporary folder of the run |
| `/brok-cache` (`XDG_CACHE_HOME`) | a folder of its own for this workspace, under `brokspace/wasm/` in your cache folder |
| `/brok-write/0`, `/brok-write/1`, ... | the folders of `confine.write`, in the order listed |

It has no network, cannot start programs, and gets none of your environment variables. `..` and links that lead out
of these folders are refused, and no path names anything outside them. It may use at most 1 GiB of memory and a module file of 128 MiB;
`timeout_secs` applies, compilation included.

The limits of the sandbox: the module can read anything in the workspace (a `.env` file too) and print it; what it
writes in the workspace, such as a script or a `.git` hook, may be run later without limits; and the sandbox is only
as good as the runtime, so keep brok up to date. As with a script, you approve the command line, not the module's
contents.

A component (`wasm32-wasip2`), or a module that needs anything but WASI preview 1, is `unavailable`. So is every
module in a brok built without the `wasm` feature.

### JSON output

`--json` prints one document on standard output, and nothing else there. It never asks: commands that are
not approved do not run, and the result is `incomplete`. A problem with the command itself (no such
profile, invalid `brok.yml`, `--changed` outside Git) prints an error and no document, with exit code 1.

```json
{
  "schema_version": 1,
  "profile": "default",
  "scope": "all",
  "result": "failed",
  "approved": true,
  "unstaged_changes": false,
  "steps": [
    {
      "name": "tests",
      "command": ["cargo", "test"],
      "required": true,
      "status": "failed",
      "exit_code": 101,
      "timed_out": false,
      "duration_ms": 5210,
      "output": "..."
    }
  ]
}
```

| Field | Values |
|---|---|
| `scope` | `all`, `changed`, `staged` |
| `result` | `passed`, `partial`, `failed`, `incomplete` |
| `steps[].status` | `passed`, `failed`, `skipped`, `unavailable`, `not_run` |
| `steps[].output` | The last 16 KB the step printed, secrets masked; for `unavailable`, why |
| `steps[].confinement` | Only for a `.wasm` step, or when confinement was asked for, and only when the step ran or was held back for want of it |

```json
"confinement": { "mechanism": "landlock", "write": "enforced", "read": "not_enforced", "network": "not_enforced" }
```

`mechanism` is `landlock`, `wasi` or `null`; `write`, `read` and `network` are `enforced`, `not_enforced` (brok does
not limit it) or `unsupported` (asked for, and this platform, kernel or build cannot).

Later versions add fields; any other change raises `schema_version`. Masking is a precaution, not a
guarantee: treat a saved report like the build log it came from.

### In CI

Commit `.brokspace/brok.yml`, install brok, and approve the run with `--yes`. With GitHub Actions:

```yaml
name: Verify
on: [pull_request]

permissions:
  contents: read

jobs:
  verify:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
      - name: Install brok
        run: curl -fsSL https://raw.githubusercontent.com/brokspace/brok/main/scripts/install.sh | sh
      - name: Run the checks
        run: |
          set -o pipefail
          "$HOME/.local/bin/brok" verify --yes --json | tee verify.json
```

The tools your steps call (`cargo`, `npm`, ...) must be installed in the job, as for any build. Run every
step in CI: a fresh checkout has nothing uncommitted, so `--changed` would skip each step with `paths`.

`--yes` runs the commands of the branch being tested. As with any job that runs a contributor's code, give
it no secrets: use `pull_request`, not `pull_request_target`.

## `review`

Settings of `brok review --report` ([the review report](pr-intelligence/report.md)). A brok older than this
key stops on it.

`review.context` bounds the code around a change that the report takes from the index
([Context](pr-intelligence/report.md#context)):

| Key | Default | Description |
|---|---|---|
| `max_symbols` | `20` | Changed symbols looked up, in the order of the diff. |
| `max_items` | `40` | Items in all. |
| `max_items_per_symbol` | `6` | Items per symbol. |
| `max_bytes` | `32768` | Bytes of all the excerpts. |
| `max_ms` | `3000` | Time for the whole lookup, in milliseconds. |
| `exclude` | `[]` | Globs (relative to the workspace root) of files never used as context, on top of `index.exclude`. |

What a limit leaves out is counted in the report, and the context is then `partial`.

`review.model` is for `brok review --report --with-model` ([Model review](pr-intelligence/report.md#model-review)):

| Key | Default | Description |
|---|---|---|
| `timeout_secs` | `600` | Seconds to wait for the model's whole answer. Then the `model` analyzer is `failed` and the rest of the report is kept. A 7B model on a laptop CPU can take minutes to read the prompt. |

The provider is `--provider`, else `llm.roles.reviewer`, else `llm.default`; one that does not run on this
machine is used only when named by `--provider` or `llm.roles.reviewer`.

There is no `brok.yml` key for the accepted findings baseline: it is a file of its own,
`.brokspace/review-baseline.json` (committed, next to `brok.yml`), kept with `brok review baseline` and read by a
review from its base revision. See [Accept known findings](pr-intelligence/README.md#accept-known-findings-the-baseline).

## `llm`

OpenAI-compatible chat completion endpoints used by `brok-agent`.

```yaml
llm:
  default: ollama
  providers:
    ollama:   { base_url: http://localhost:11434/v1, model: qwen2.5-coder:7b }
    lmstudio: { base_url: http://localhost:1234/v1,  model: qwen2.5-coder-7b-instruct }
    anthropic:
      base_url: https://api.anthropic.com/v1
      model: claude-sonnet-5-5
      api_key_env: ANTHROPIC_API_KEY
      max_tokens: 2048
```

| Key | Description |
|---|---|
| `default` | Provider used unless `brok ask --provider` says otherwise. Must exist in `providers`. |
| `providers.<name>.base_url` | URL up to and including `/v1`. |
| `providers.<name>.model` | Model name as the provider expects it. For `kind: cli` it may not start with `-` or hold control characters. |
| `providers.<name>.api_key_env` | **Name** of the environment variable holding the key. Keys never go in this file. |
| `providers.<name>.api_key_secret` | **Name** of a secret stored with `brok secret set <name>`, used when `api_key_env` is unset or empty. The workspace's own secret wins over a global one. See [Secrets](#secrets). |
| `providers.<name>.temperature` / `max_tokens` | Optional sampling settings. |
| `providers.<name>.max_input_tokens` | Estimated tokens a prompt for this model may use. The smaller of this and `shards.brok-agent.settings.context.max_input_tokens` applies. |
| `providers.<name>.kind` | `openai` (the default: an OpenAI-compatible endpoint) or `cli`: an installed agent CLI that brok runs as a subprocess. See [Agent CLIs as models](local-llm.md#agent-clis-as-models). |
| `providers.<name>.command` | `kind: cli`: `claude` (Claude Code), `codex`, `gemini` (Gemini CLI) or `qwen` (Qwen Code). |
| `providers.<name>.path` | `kind: cli`: the absolute path of the executable (or its folder) when it is not on `PATH`, outside the workspace. |
| `providers.<name>.args` | `kind: cli`: extra arguments placed before brok's own. The CLI does not run in the workspace, so give absolute paths. |
| `fallback` | Provider **on this machine**, or an ordered list of them, that answers when the provider asked is out of quota or rate limited, unreachable or too slow to respond. Off unless set. See [Switching to a local model](local-llm.md#switching-to-a-local-model-when-a-hosted-one-runs-out). |

| `roles.<role>` | Names the provider a model workflow uses for a role: `primary`, `planner`, `reviewer` or `synthesizer` ([ADR 0022](adr/0022-orchestration-boundary.md)). A role is only an alias for an entry of `providers`; one that is not set uses `default`. brok-agent 0.7 or newer reads roles when its orchestration is on ([several models for one answer](local-llm.md#several-models-for-one-answer)); `brok config set llm.roles.reviewer ollama` checks the name and the provider. |
| `roles.shard:<name>` | Names the provider, an agent CLI included, that answers the questions one shard asks (`agent:ask`) and the named runs it starts, whether orchestration is on or not. See [A model per shard](shards.md#a-model-per-shard). |

### Where your keys, questions and files may go

`brok.yml` can come with a repository, so a key is not handed to shards just because the file names it.
It is without asking when the server is on this machine (`localhost`, `127.0.0.1`, `[::1]`), when it is the
company that issued the key over HTTPS (for example `ANTHROPIC_API_KEY` to `api.anthropic.com`), or when
the same server and variable are in your own defaults (`brok setup llm`). Otherwise brok withholds the
variable and says so; `brok trust` shows where it would go and lets you approve it for this workspace.

The same applies to the server itself, with or without a key: brok-agent only receives providers that run on
this machine, belong to one of those companies, are in your own defaults, or that you approved. A server
elsewhere on your network is asked about once.

And to what is read: a link, a Meta Workspace member or an Obsidian vault **outside the project folder**, or
a git link to a repository on this machine, is not read until you approve it with `brok trust`. Adding it
with `brok link add` or `brok workspace add` is that approval. Git repositories on other machines need none.
An Obsidian vault **inside** the project folder is not written until you approve it the same way (see
[obsidian.md](obsidian.md)), and a change of the settings it was approved with (its folder, `read_only`, `search: vault`
and the excludes) asks again.

The review of changed files by a model (`shards.brok-agent.settings.review.enabled: true` in `brok.yml`) sends every
changed file that matches `include` to a model, which may be a hosted one. It stays off until you approve it with
`brok trust`, which shows the files it covers, the limit per file and the provider; changing any `review` setting asks
again. If you turned the review on in a repository before, run `brok trust` once more and then `brok restart`.

The same goes for the private files brok writes: when a repository's `.gitignore` opts `memory/`, `metrics/`,
`links/`, `members/`, `run/`, `logs/`, `audit/` or `reports/` of `.brokspace/` into git, brok keeps them under your
Brokspace home until you approve that with `brok trust`. A folder of `.brokspace/` that the repository committed as a
link leading out of the project is never followed.

A local-only setup, and one that adds a hosted model for the roles that need it (the key stays in the environment):

```yaml
llm:                                   # everything on this machine
  default: ollama
  providers:
    ollama: { base_url: http://localhost:11434/v1, model: qwen2.5-coder:7b }
  roles: { reviewer: ollama }

llm:                                   # a hosted model for planning and synthesis only
  default: ollama
  providers:
    ollama: { base_url: http://localhost:11434/v1, model: qwen2.5-coder:7b }
    hosted: { base_url: https://llm.example.com/v1, model: example-model, api_key_env: HOSTED_LLM_KEY }
  roles: { planner: hosted, reviewer: ollama, synthesizer: hosted }
```

A brok older than the `fallback`, `max_input_tokens` and `roles` keys stops on them, and one without the
fallback list stops on a list (one name is read by both).

### Secrets

API keys can live in the local secret store instead of your shell profile:

```sh
brok secret set anthropic            # this workspace; the value is read from a hidden prompt
brok secret set anthropic --global   # every workspace
printf %s "$KEY" | brok secret set anthropic   # from stdin, for scripts (one final line break is dropped)
brok secret list                     # names, scopes and store, never values (--json too)
brok secret rm anthropic [--global]
```

```yaml
llm:
  providers:
    anthropic: { base_url: https://api.anthropic.com/v1, model: claude-sonnet-5-5, api_key_secret: anthropic }
```

- **Where values go.** The OS keyring: macOS Keychain, Windows Credential Manager, the Secret Service on Linux. Where none answers (a headless Linux machine, CI), an encrypted file in the user configuration directory (`secrets/` under `$BROK_CONFIG_DIR` or the OS default), readable only by you. `BROK_SECRET_STORE=file` always uses the file. The file's key sits next to it: it keeps values out of plain-text backups and greps, not away from programs running as you.
- **What is in the clear.** Only names, scopes and the store used (`secrets/index.json`). Values are never written to `brok.yml`, logs, memory or exports, and `brok secret` never prints them. Besides the usual pattern masking, any stored value brok has read is masked by value (6 characters or more) in memories, the shard activity log and `brok bug` reports. Values are never passed as arguments, so they stay out of your shell history.
- **Order.** `api_key_env` first when that variable is set, then the workspace secret, then the global one.
- **Consent.** A `brok.yml` that sends a secret to a server asks once in `brok trust`, even for a well-known server, because a global secret was not stored for that repository.
- **Grant it to brok-agent.** brok-agent receives the secret only after `brok secret grant <name> --to brok-agent` in that workspace (`brok secret grants` lists grants, `brok secret revoke` takes one back), then `brok restart`. Until then `brok doctor` and the readiness check report the provider as missing its key and say which command fixes it. A grant is consent, not protection: see [Secrets in shards.md](shards.md#secrets).
- A value that should end in a line break cannot come from stdin: one final line break is dropped.
- A keyring that does not answer within 10 seconds (for example a locked Secret Service over SSH) is skipped and the encrypted file is used.
- brok never reads another tool's credential store.

## `sync`

Where the index is mirrored, configured with `brok setup sync` and used by [`brok sync`](integrations.md#sharing-the-index-brok-sync).

```yaml
sync:
  backend: r2            # none | s3 | r2 | minio | git-lfs
  remote:
    bucket: team-brok
    prefix: brokspace            # key prefix inside the bucket
    region: auto                 # S3 region; `auto` for R2
    endpoint: https://<account-id>.r2.cloudflarestorage.com
    workspace: acme-platform     # name of this workspace in the bucket
    access_key_env: R2_ACCESS_KEY_ID
    secret_key_env: R2_SECRET_ACCESS_KEY
```

| Key | Description |
|---|---|
| `backend` | `none`, `s3`, `r2`, `minio` or `git-lfs`. |
| `remote.bucket` / `prefix` / `region` / `endpoint` | Object storage coordinates. `endpoint` is required for R2 and MinIO (`https://<account-id>.r2.cloudflarestorage.com`, `http://host:9000`) and unset for AWS S3. Everything is stored under `<prefix>/workspaces/<workspace>/`. |
| `remote.workspace` | The name of this workspace in the bucket: 3 to 64 lowercase letters, digits, `-` or `_`. Everyone who shares an index uses the same name, so `brok setup sync` writes it to `brok.yml` (default: the id of the clone that ran it) and you commit the file. Unset: the id of this clone, which only this machine knows. |
| `remote.access_key_env` / `secret_key_env` | Names of the variables holding the credentials (default `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY`). |
| `remote.session_token_env` | Optional name of a variable holding a session token, for temporary credentials (STS, a CI identity). |

**Credentials are never stored.** `brok.yml` only names the environment variables, and a value that is not a variable
name (a key pasted by mistake) is refused when the file is read, without being echoed. brok reads the variables when a
`brok sync` command runs, never writes them anywhere and never prints them; a missing one is reported by name. brok does
not read `~/.aws`, instance metadata or any other tool's credential store.

`git-lfs` tracks `.brokspace/databases/**` with Git LFS and stops ignoring it,
so the index travels with the repository (it stays in `.brokspace/databases/` of the project, the one folder of state that does).
`brok sync` does not apply to it.

The object storage backends are driven by `brok sync push | pull | status | plan | history | restore`: see
[integrations.md](integrations.md#sharing-the-index-brok-sync) for the commands, and
[ADR 0032](adr/0032-index-synchronization-protocol.md) for the protocol. The index can only be pulled into a workspace
whose `embeddings` and `index.store` settings match the ones it was built with.

## `debug`

| Key | Description |
|---|---|
| `shard_log` | Default `false`. Record what brok does with shards in `audit/` of the workspace state ([Activity log](shards.md#activity-log-debugging)). A brok older than this key stops on it. |

## `hub`

| Key | Description |
|---|---|
| `url` | Default unset (the built-in Hub address). The Hub API brok talks to, for example `https://hub.example.com/api/v1`; https only, or http for this machine. `--hub` and `BROK_HUB_URL` win over it. A Hub named here is used to read the catalog and install, and **never receives `BROK_HUB_TOKEN`**: a file in a repository must not be able to send your credentials elsewhere (pass `--hub <url>` to say you mean it). A token stored by `brok hub login` is kept per Hub and goes only to that Hub. Never put a token here. See [Brokspace Hub](shards.md#signing-in-brok-hub) and [ADR 0040](adr/0040-hub-access-tokens-in-the-keyring.md). A brok older than this key stops on it. |
| `allow_unverified_publishers` | Default `[]`. Publisher namespaces whose packages may be installed from a registry other than GitHub Releases (npm, crates.io, PyPI, Maven Central, Go) although the Hub does not list them as verified and trusted. There is no wildcard and no flag for it. A package that comes through it is shown with a warning before you approve it and is recorded in `shards.lock`. See [Brokspace Hub](shards.md#brokspace-hub) and [ADR 0038](adr/0038-third-party-registries-need-verified-and-trusted-publishers.md). A brok older than this key stops on it. |
| `report_installs` | Default on. `false` stops `brok shard install` from telling the Hub about a verified install (package, exact version and client kind only), which also means no receipt to vote with. `BROK_HUB_REPORT_INSTALLS=0` and `brok hub reports off` (your user configuration) do the same for you alone; any of the three set to off wins, and `true` here cannot turn on what you turned off. Never sent to a Hub named by `url` here. See [Install counts and votes](shards.md#install-counts-and-votes). A brok older than this key stops on it. |

## `shards`

```yaml
shards:
  brok-agent:
    enabled: true          # brok run starts it (shards not listed are enabled)
    settings:              # free-form, handed to the shard when it connects
      watch_interval_secs: 5
```

Each shard documents its own `settings`. For `brok-agent` see its
[README](https://github.com/brokspace/brok-agent#settings).

## Environment variables

| Variable | Used by | Purpose |
|---|---|---|
| `RUST_LOG` | all | Log filter, e.g. `RUST_LOG=brok_index=debug`. |
| `NO_COLOR` | CLI | Disable colors. |
| `BROK_MODELS_DIR` | CLI | Embedding model cache (default: the OS cache directory). |
| `BROK_CONFIG_DIR` | CLI | User defaults directory (default: the OS config directory). |
| `BROK_HUB_REPORT_INSTALLS` | CLI | `0`, `false`, `no` or `off`: no install is reported to the Shard Hub. Any off wins over `hub.report_installs` and `brok hub reports`. |
| `BROK_*` (others) | shards | Set by `brok run` for shard processes; reserved. |
