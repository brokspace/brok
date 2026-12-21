# Troubleshooting, metrics and bug reports

When something is slow, wrong or broken, four commands tell you why, and a
fifth reports it with everything a maintainer needs.

| Command | Answers |
|---|---|
| `brok doctor` | Is everything installed and reachable? Each problem comes with the command that fixes it. |
| `brok status` | What is indexed, linked and running right now. |
| `brok logs -f` | What the background brok is doing (indexing, the agent, shards). |
| `brok stats` | How searches, answers and indexing performed lately, and what failed. |
| `brok bug` | A report with all of the above, secrets masked, and a prefilled issue. |

Add `-v` (or `-vv`) to any command for more detail on stderr, and `--json` to
`doctor`, `status` and `stats` for scripts and editors.

The text of a model's answer, of `brok.yml`, of the logs and of a commit message that `brok commit` proposes
is shown with control, bidi and invisible characters written as `\u{..}` (for example `\u{1b}` for the escape
character), so it cannot move the cursor, retitle the window or write to the clipboard. If you see such a
sequence in `brok logs` or in an answer, a file, a shard or a model put the character there. With `--json` the
same characters are `\uXXXX` escapes inside the JSON strings: a program reads the same values.

## Common problems

| Symptom | Likely cause | Fix |
|---|---|---|
| Windows: `brok` or `brok-agent` ends at once with no output (exit code `-1073741515`) | The Microsoft Visual C++ Redistributable (x64) is missing | `winget install --id Microsoft.VCRedist.2015+.x64`, then open a new terminal |
| A shard with a `runtime` does not start: the log says the runtime "is not on PATH" (or, on Windows, `python` opens the Microsoft Store) | `brok` reads the `PATH` it was started with, and looks for a program: on Windows `python3` is `python`, and the `.cmd` shims of npm are not found | Install the runtime (Python 3, Node, a JDK), turn off the Store aliases for `python` on Windows, open a new terminal and run `brok restart`. See [Scripts and runtimes](shards.md#on-windows) |
| `brok ask` says "no answer from the agent" | The LLM is not running or not reachable | Start Ollama or LM Studio; `brok doctor` shows the URL brok tries |
| Answers are slow to start | A large local model on the CPU | `brok stats` shows the time to the first words; pick a smaller model with `brok setup llm` |
| Search misses recent edits | The background brok is stopped | `brok start` (it follows your edits); or `brok index` |
| Search only matches words | Embeddings are off or the model is missing | `brok model download`, then `brok index` |
| A `.env`, key or secrets file is not in the results | brok never indexes [files that hold credentials](configuration.md#index) | Nothing to do |
| An API route or a table is not found as one result | The index was built before brok 0.16 | `brok index --rebuild` |
| `provider returned HTTP 429`, or "out of credit" | The hosted model's quota or rate limit | Wait, use `-p <provider>`, or set a [local fallback](local-llm.md#switching-to-a-local-model-when-a-hosted-one-runs-out) |
| Results from a linked workspace are missing | The link is not indexed | `brok link list`, then `brok link sync <name>` |
| Memories are not found | Memory is off | `brok config get memory`; `brok config set memory.enabled true` |
| A workspace search skips a member | It is not cloned or indexed yet, its directory is missing, or its index is unreadable | `brok workspace status`, then `brok workspace sync <id>` (for a member with a Brokspace of its own, `brok index` in it); see [Concepts](concepts.md#when-a-provider-or-member-is-unavailable) |
| "index made with LanceDB, which this brok cannot read" | Made by brok 0.17 or earlier | `brok index --rebuild`; for what brok indexes itself, `brok workspace sync --rebuild` (members) or `brok link sync --rebuild` (links) |
| `... is not started`, `not used`, `withheld` or `not read: you have not approved` | The workspace asks for something you have not agreed to on this machine. Since brok 0.20.1 and 0.20.2 this includes setups you made yourself | [`brok trust`](configuration.md#where-your-keys-questions-and-files-may-go) lists it and asks; then `brok restart` |
| `brok chat` seems to forget the start of a long conversation | Only the latest 12 turns are sent; the agent is told how many earlier turns were left out | `/clear` and restate what matters, or save it with `brok memory add` |
| "another brok process is writing the index" | `brok run` is indexing | Wait, or `brok stop` before `brok index --rebuild` |
| `brok sync`: "the environment variable ... is not set" | The credentials are read from the variables named in `sync.remote`, never from `brok.yml` | Export them (in CI, from a secret); see [configuration.md](configuration.md#sync) |
| `brok sync`: "a brok process is writing the index" | `brok run` or `brok index` holds the index while a push or pull needs a still copy | `brok stop`, then run the command again; `brok sync status` works meanwhile |
| `brok sync push` or `pull` says "conflict" | The remote and this machine both changed, or this machine never synced with that bucket | `brok sync plan` shows both sides; `pull --force` keeps the remote (the old index goes to `cache/sync/backup-*`), `push --force` keeps this one |
| `brok sync pull`: "was embedded with ..." or "newer brok" | The snapshot does not match `embeddings` or `index.store` in `brok.yml`, or this brok is older | Align the setting named in the message, or `brok upgrade`; nothing local was changed |

## Metrics

brok records how long searches, answers and indexing take, and which
commands failed, in `metrics/` of the workspace state (`brok status` or `brok doctor` shows where; one JSON line per event, one file
per month). They stay on your machine: nothing is sent anywhere, unless you switch on the
[OpenTelemetry export](shards.md#sending-it-to-an-opentelemetry-collector-opt-in) of `brok run`, which is off by default.

```sh
brok stats            # the last 7 days
brok stats --days 30
brok stats --json     # for scripts and editors
brok usage            # tokens in and out per model (what the provider reported)
brok usage --json     # per model and per day, for editors
```

```text
Last 7 days
  search    412 searches · p50 38 ms · p95 210 ms · 6 with no results · 40 used linked workspaces · 51 found memories
  answers   37 answers · p50 14.2 s · p95 41.0 s · 2 failed · first words 3.1 s · ollama/qwen2.5-coder:7b (35)
  index     88 runs · p50 180 ms · p95 2.4 s · 1204 files indexed · last 2026-11-03 10:12
  errors    3 · ask (2), link (1)
    2026-11-03 09:58 ask: no answer from the agent. Check `brok doctor`...
```

What is recorded, by event:

| Event | Fields |
|---|---|
| `search` | duration, hits, whether embeddings were used, hits from linked workspaces, memories |
| `answer` | duration, time to the first words, provider and model, skill, success, number of earlier turns, and when the provider reported them the tokens of the prompt and of the answer (`input_tokens`, `output_tokens`; counts only), and whether an agent CLI answered |
| `index` | duration, files scanned, indexed and removed, chunks, full run or live update |
| `error` | the command and the first line of its message (secrets masked) |

`brok usage` adds the tokens up. Providers report counts at the end of an answer and not all do: an
answer from an agent CLI, or from a provider that reports none, counts as an answer and adds no
tokens, so `brok usage` says "tokens not reported" for it instead of a zero. brok knows no prices
and shows no cost.

An answer can lose its workspace context: with `context.max_input_tokens` set, a long system prompt, skill, question or history can
leave no room for the code the index found, and the agent sends none. That used to be silent. Now `brok ask` prints a line on
stderr, the `done` event of `--json` has `context_dropped`, the answer is recorded with the tokens left out, `brok usage` shows how
many answers had no context, and `brok status` says so for the last 7 days. The agent logs the same as a `context_dropped` warning
(`brok logs`). Counts only. The cure is a larger `context.max_input_tokens`, a shorter skill or history, or fewer reserved
output tokens.

Queries, answers and file contents are never recorded. `brok run` adds a `shard-run` event per run of a shard (name, outcome, run time, and on Linux peak memory and CPU), shown by `brok shard metrics` ([shards.md](shards.md#what-a-shard-uses-brok-shard-metrics)). Turn metrics off with
`brok config set metrics.enabled false`; months older than
`metrics.retention_days` (90) are deleted when brok starts.

## Reporting a bug

```sh
brok bug
brok bug --title "review hangs on large diffs" --repo brok-agent
```

`brok bug` asks for a one-line summary, then builds a report with:

- brok's version and backends, the OS, the LLM (local or hosted, never its
  key), the embedding model, links, memory and daemon state;
- the output of `brok doctor`;
- the last 7 days of metrics, with the latest errors;
- the last 60 lines of the log and your `brok.yml`.

Secrets are masked and your home directory shows as `~`. The report is
printed and saved to `.brokspace/reports/` (to your Brokspace home when the repository opted that folder into git
and you have not approved it with `brok trust`); read it before you share it.
brok then opens the repository's bug form with the summary and diagnostics
filled in. Nothing is sent until you submit the issue on GitHub; attach the
report file for the log and the configuration.

| `--repo` | For problems with |
|---|---|
| `brok` (default) | The CLI, indexing, search, memory, links, MCP |
| `brok-agent` | Answers, reviews, commit messages, skills on your LLM |
| `ide` | Brokspace IDE (discontinued: editor extensions replace it) |

Editors call `brok bug --json` (with `--title`, `--what-happened`,
`--context` for their own versions) and open the returned `url` themselves.
Security issues never go in a public issue: see the repository's security
policy.

## Where did the index, memory and logs of `.brokspace/` go?

From brok 0.19 the project's `.brokspace/` keeps only its configuration (`brok.yml`, `skills/`, `local.yml`, `.gitignore`
and an `id`). What brok generates on your machine is in `~/.brokspace/workspaces/<id>/` (`$BROKSPACE_HOME` changes the
folder; the `id` file in the project says which one). `brok doctor` prints it, `brok logs` and `brok storage` show paths
in it.

A workspace of an older brok in a git repository moves there by itself the first time a command runs, if no brok is
running in it. If one is, the command says so and the workspace keeps working where it is: `brok stop`, then any command (or `brok migrate`;
`brok migrate --dry-run` shows what moves). Things to know:

- **Nothing is deleted before it is copied whole**, and a move that was interrupted is finished by the next command.
- **A folder without git moves only when you ask** (`brok migrate`, with `--yes` without a terminal): nothing there
  tells your own state from files that came with a download.
- **"Nothing was moved"** names what brok will not move: a link in `.brokspace/` that leads somewhere else, a
  submodule, or files git cannot be asked about (git missing, or a repository of another user: see git's
  `safe.directory`). Fix what it names, then run `brok migrate`. The workspace keeps working where it is meanwhile.
- **Moved memories are not confirmed**: brok cannot know who wrote a file in the project, so it adds
  `brok_origin: repository` to each. Read them and run `brok memory confirm <id>` for those that are yours.
- **`.brokspace` linking out of the project** is refused by every command: replace the link with a real folder
  (`BROKSPACE_HOME` puts the state on another disk).
- **A folder of `.brokspace/` that is a link leading out of the project and that the repository committed** (for
  example `run`, `logs` or `memory`) is not followed: brok does not use it, move it or write through it. While the
  state is in the project, commands stop and name the link; remove it from the repository. With the state under the
  Brokspace home the link is left alone. A link you made yourself (the folder is ignored by git) stays as it is.
- **Git keeps its folders**: a folder git tracks (a team that commits `shards/`), one your `.gitignore` opts in with
  `!/memory/`, and the index when you chose Git LFS (`brok setup sync`) stay in `.brokspace/`.
- **Mixed versions**: a brok older than 0.19 on a migrated project starts an empty state in `.brokspace/`. Update
  everyone who uses the workspace; `BROKSPACE_NO_MIGRATE=1` keeps a workspace where it is meanwhile.
- **A project you deleted** leaves its folder in `~/.brokspace/workspaces/`; it holds a `workspace.json` that names the
  project. `brok gc` lists it and removes what brok can make again (see below); its memories stay.
- **A read only home** (some containers and CI) cannot hold the state: point `BROKSPACE_HOME` at a writable folder, or
  brok keeps the state in the project as before.

## A workspace takes too much space

Run `brok storage` (or `brok storage --json`). It shows the size of each kind of data and of each
partition's index, the embedding models shared by your workspaces, and what looks left over:

- the index of a submodule or nested repository that is not part of the workspace now (it is reused if
  the repository comes back);
- chunk store generations that were replaced;
- temporary files older than an hour;
- model downloads that stopped over an hour ago, and in the workspace's own model folder, models or
  variants the configuration does not use;
- the state of workspaces whose project folder is gone (its parent folder must still exist, so a
  project on a disk that is not plugged in does not count).

`brok storage` only reads. `brok gc` shows the same list and what removing it would free, and removes
nothing. `brok gc --apply` removes it after asking; `brok gc --yes` does not ask (scripts), and
`brok gc --json` prints the plan, or with `--yes` what was removed and what was kept.

What `brok gc` never removes: memories (private, shared, global), `brok.yml` and the rest of the
project's `.brokspace/`, sources, shard data, member clones, and any folder that holds an Obsidian vault.
Of a workspace whose project is gone it removes `databases/`, `cache/`, `logs/`, `metrics/`, `run/`,
`links/` and `shards/`, and the whole folder only when nothing else is in it. It is safe to run while
brok works:

- it takes the index lock first, so while `brok run` or `brok index` writes the index, index files are
  kept and the output says to `brok stop` first;
- it measures again just before removing and leaves what changed since the plan;
- a workspace whose brok is running is skipped;
- a file another program holds open (Windows does not delete those, and antivirus scanners hold new
  files for a moment) is retried for a moment, then kept and reported.

`brok doctor` shows the size of the workspace and what `brok gc` can free, and warns above the limits
in `storage:` of `brok.yml` (see [configuration.md](configuration.md#storage)). To rebuild an index
from scratch, use `brok index --rebuild`. Old versions kept inside a LanceDB store are not reported as
left over.

### An index made with LanceDB

Releases before 0.18 made new indexes with LanceDB, and 0.18 and later builds do not include it. A brok
without LanceDB that meets such an index says so and changes nothing; `brok search` still finds by words.
To use it as it is, install a build that has it: `cargo install brok-cli --features lancedb` (needs `protoc`
and a C++ toolchain; set `index.store: lancedb` to also make new indexes with it). To convert it, run
`brok index --rebuild`: the index is made again in the built-in store, which embeds every file again (minutes
to hours, depending on the size and the model). The built-in store searches exactly up to about 100 000
chunks (15 000 source files); `brok status` says when an index is larger.

Indexes created by brok 0.10 or earlier keep `float32` vectors, which take twice the space of the
`float16` ones new indexes use. `brok index --rebuild` converts the index; it embeds every file again.

## Indexing uses gigabytes of memory

With semantic search, memory grows steeply with `embeddings.batch_size`. `brok doctor` warns about it. Workspaces created by brok
0.9 or earlier have `batch_size: 16` written in `brok.yml`, which can take more than 3 GB. Lower it
and restart brok (the index does not need rebuilding):

```sh
brok config set embeddings.batch_size 1
brok restart
```

On a machine that is short of memory for other reasons (an IDE, containers, a local model), choose the `low`
[resource profile](configuration.md#runtime): `brok config set runtime.resource_profile low`. Indexing takes longer, and
the embedding model is loaded only while it is needed.

## Private files were committed

brok 0.10 and earlier did not tell git to ignore `.brokspace/memory/`, `metrics/`, `members/`,
`links/`, `shards-data/` or `reports/`, so `git add .` could commit private memories, saved chats,
error messages, clones of other repositories, shard data and bug reports. Newer versions add the ignore
rules the first time you run any command in the workspace. An ignore rule does not remove what git
already tracks:

1. `brok doctor` lists tracked private files (or run `git ls-files .brokspace`).
2. Untrack them, keeping your local copies: `git rm -r --cached .brokspace/memory .brokspace/metrics`
   (the folders `doctor` names), then commit and push.
3. They remain in earlier commits. If any held a secret, change that secret. To remove them from
   history as well, rewrite it with a tool such as `git filter-repo` and coordinate with everyone who
   has a clone.

To share one of these folders on purpose, add a rule such as `!/memory/` to `.brokspace/.gitignore`.
Shared memories belong in `.brokspace-memory/`.

The rule is not enough for private memories, usage metrics, the clones and indexes of linked workspaces
and members, and the runtime files (`run/`, which holds the session token and process id), `logs/`, `audit/` and
`reports/`: a repository you cloned can carry it too. Each person agrees once with `brok trust`. Until then
brok reads the memories already there, refuses to save one that git would commit, and keeps the rest under
the Brokspace home. `brok bug` then saves its report in your Brokspace home instead of `.brokspace/reports/`.

If you shared one of `run/`, `logs/`, `audit/` or `reports/` on purpose, run `brok trust` once more to approve it.
A running brok keeps its runtime files where it started: run `brok restart` afterwards to apply the approval. `brok stop` and `brok restart` find it in either place, and `brok start` says so instead of starting a second one.

## Search finds words but not meaning

While a workspace is first being indexed, results come from keywords only: vectors are still being
computed. `brok status` shows the share embedded and how many chunks wait, and `brok doctor` warns.
Leave `brok index` or `brok init` running, or leave brok running (`brok start`), and search by meaning
turns on when 95% of a partition is done. Interrupting is safe: the next run continues.


## `cargo install brok-cli` fails with `undefined symbol: __isoc23_strtol`

The prebuilt ONNX Runtime that the `ort` crate downloads needs glibc 2.38 and
the GCC 13 C++ library. On older Linux (Ubuntu 22.04 and older, Debian 12 and
older) linking fails with `__isoc23_strtol`, `__libc_single_threaded` or
`std::to_chars` errors. Install the release binary, Homebrew or APT package
instead (built for glibc 2.31), or build without local embeddings:
`cargo install brok-cli --no-default-features --features ast,wasm`.
