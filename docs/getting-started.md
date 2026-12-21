# Getting started with Brokspace

From zero to a productive workspace in about 15 minutes. Each step is short;
skip what you do not need.

**Prefer a visual interface?** Most people start in the editor: install the
Brokspace extension from the VS Code Marketplace, or from Open VSX in Cursor,
Devin Desktop (formerly Windsurf), Kiro and other VS Code based editors, then click the **Brokspace** button.
The sidebar walks you through the same steps with a checklist, downloads `brok`
if needed, and has chat, memory, **Import Skill**, shards and the level menu.
Everything below is the CLI path, which the extension uses under the hood.
This guide is the reference; for a shorter guided path, quickstarts and
cookbooks, see the user guide at [brokspace.org/docs](https://brokspace.org/docs/cli-tutorial).

1. [Install brok](#1-install-brok)
2. [Get a local LLM (optional)](#2-get-a-local-llm-optional)
3. [Set up your first workspace](#3-set-up-your-first-workspace)
4. [Use it every day](#4-use-it-every-day)
5. [Connect your coding agent](#5-connect-your-coding-agent)
6. [Configure](#6-configure)
7. [Skills](#7-skills)
8. [Shards](#8-shards)
9. [Troubleshooting](#9-troubleshooting)
10. [Update brok](#10-update-brok)
11. [Uninstall](#11-uninstall)

---

## 1. Install brok

**macOS / Linux**

```sh
curl -fsSL https://raw.githubusercontent.com/brokspace/brok/main/scripts/install.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/brokspace/brok/main/scripts/install.ps1 | iex
```

Both install two programs, `brok` and `brok-agent`, and check their
checksums. On Windows both need the
[Microsoft Visual C++ Redistributable](https://learn.microsoft.com/cpp/windows/latest-supported-vc-redist)
(x64): most machines have it, and the script says when it is missing
(`winget install --id Microsoft.VCRedist.2015+.x64`). Open a new terminal and
check:

```sh
brok --version
```

**Homebrew** (macOS and Linux):

```sh
brew install brokspace/brok/brok
brew install brokspace/brok/brok-agent   # optional, the default agent
```

**No internet access?** See [Installing without internet access](offline.md).

**APT** (Debian and Ubuntu, `amd64` and `arm64`; on `arm64` glibc 2.39 or
newer):

```sh
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://apt.brokspace.org/brokspace-archive-keyring.asc \
  | sudo gpg --dearmor -o /etc/apt/keyrings/brokspace.gpg
echo "deb [arch=amd64,arm64 signed-by=/etc/apt/keyrings/brokspace.gpg] https://apt.brokspace.org stable main" \
  | sudo tee /etc/apt/sources.list.d/brokspace.list
sudo apt update
sudo apt install brok brok-agent
```

Homebrew and APT are updated after a release, so they can be a version behind.

**Using the VS Code extension?** You can skip this step: if `brok` is missing,
the extension offers to download it (checked against its published SHA-256 and
kept in the extension's own folder). A `brok` installed here takes precedence.

**Company laptop blocks the script?** Download `brok-windows-x86_64.exe`
from the [brok release](https://github.com/brokspace/brok/releases/latest)
and `brok-agent-windows-x86_64.exe` from the
[agent release](https://github.com/brokspace/brok-agent/releases/latest),
rename them `brok.exe` and `brok-agent.exe`, put both in one folder and add
that folder to your `PATH`.

**Checking where a download was built.** Files of releases after 0.13.2
(brok-agent: after 0.5.3) carry a build provenance attestation. With the
[GitHub CLI](https://cli.github.com):

```sh
gh attestation verify brok-windows-x86_64.exe --repo brokspace/brok
gh attestation verify brok-agent-windows-x86_64.exe --repo brokspace/brok-agent
```

It confirms that the file was built by the repository's release workflow. It
is not code signing: Windows and macOS can still warn about the download.

**Prefer Cargo?** `cargo install brok-cli brok-agent` (needs a C compiler and
`protoc`), or, for a lighter build without local embeddings (text search
only), `cargo install brok-cli --no-default-features --features ast,wasm` and
`cargo install brok-agent`. On Linux with glibc older than 2.38
(Ubuntu 22.04 and older, Debian 12 and older) the full Cargo build fails to
link ONNX Runtime (`undefined symbol: __isoc23_strtol`): use the release
binary, Homebrew or APT above, which are built for glibc 2.31, or the
build without local embeddings.

---

## 2. Get a local LLM (optional)

Search works without any LLM. Answers (`brok ask`, `chat`, `review`,
`commit`) need one. A local model is free, private and works offline.

**Ollama** (recommended):

| OS | Install |
|---|---|
| Windows | `winget install Ollama.Ollama` |
| macOS | `brew install ollama` |
| Linux | `curl -fsSL https://ollama.com/install.sh \| sh` |

Pick the model for your machine:

| Your machine | Model | Download |
|---|---|---|
| 8 GB | `qwen2.5-coder:1.5b` | `ollama pull qwen2.5-coder:1.5b` |
| 16 GB, no GPU (most business laptops) | `qwen2.5-coder:3b` | `ollama pull qwen2.5-coder:3b` |
| 16 GB with a GPU (6 GB+) or Apple Silicon; 32 GB without a GPU | `qwen2.5-coder:7b` | `ollama pull qwen2.5-coder:7b` |
| A GPU with 12 GB+, or 32 GB with a GPU or Apple Silicon | `qwen2.5-coder:14b` | `ollama pull qwen2.5-coder:14b` |

Not sure? Skip the pull: `brok init` (next step) measures your machine and
offers to download the right one.

Small models (1.5b, 3b) are fine for questions (`ask`, `chat`); reviews and
commit messages are much better with 7b or larger. Without a GPU, a 7b
model takes a few minutes per review, which is why the table suggests 3b
there.

Prefer a graphical app? [LM Studio](https://lmstudio.ai) works too: download a
model, open **Developer / Local Server** and press **Start Server**. More in
[local-llm.md](local-llm.md).

Using a hosted model too? brok can [switch to your local one](local-llm.md#switching-to-a-local-model-when-a-hosted-one-runs-out)
when the hosted one is out of quota or rate limited.

---

## 3. Set up your first workspace

Go to your project (one repository, or a folder holding several) and run
(want a sample project first? clone
[example-nestjs](https://github.com/brokspace/example-nestjs)):

```sh
cd ~/code/my-project
brok init
```

It walks through six steps and asks before anything big:

| Step | What happens |
|---|---|
| 1. Workspace | Creates `.brokspace/` with a commented `brok.yml` |
| 2. Agent | Installs `brok-agent`, the helper that tracks changes and talks to the LLM |
| 3. Semantic search | Downloads the search model once (~140 MB, shared by all your projects) |
| 4. Local LLM | Finds Ollama / LM Studio and picks a model that fits your machine |
| 5. Index | Indexes your code (functions, classes and sections, not raw text). Keyword search works after a first quick pass; search by meaning follows, and stopping it keeps what is done |
| 6. Coding agents | Connects Claude Code, Cursor, VS Code or Codex (skills + search tool) |

Want no questions? `brok init --yes` accepts every recommendation, including
the agent files of step 6. Without a terminal and without `--yes`, nothing is
written into your project outside `.brokspace/`. To see what step 6 would
write: `brok setup agents --dry-run`.
Then check the result:

```sh
brok doctor
```

Every line is either ✓, or a `!` with the exact command that fixes it.

> Your next project is faster: the search model and your LLM choice are
> remembered, so `brok init` there takes seconds.

---

## 4. Use it every day

```sh
brok search "where do we validate tokens"     # find code by meaning or by name
brok ask "how does the refresh flow work?"    # an answer from your LLM, with sources
brok chat                                     # a conversation with follow-up questions
brok review                                   # AI review of your uncommitted changes
git add -p && brok commit                     # commit message written from the staged diff
```

**A repository that already has `.brokspace/`** (you cloned it) may ask to run a shard, to send a key or your
questions to a server, or to read folders outside itself. None of that happens until you approve it: brok says
what is waiting, and `brok trust` lists it and asks. See
[Where your keys, questions and files may go](configuration.md#where-your-keys-questions-and-files-may-go).

The first `ask`, `chat`, `review` or `commit` starts brok in the background.
From then on the index follows you: saved files, commits, pulls and branch
switches are picked up within seconds.

| You want to... | Run |
|---|---|
| Start / stop the background service | `brok start` / `brok stop` |
| Restart it after editing `brok.yml` | `brok restart` |
| Approve what a repository asks of your machine | `brok trust`, then `brok restart` |
| See what it is doing | `brok logs -f` |
| See what is indexed | `brok status` |
| Review only staged changes, or a branch | `brok review --staged` / `brok review --base main` |
| Review without a model: a report for people, scripts or CI | `brok review --report --format markdown` ([details](pr-intelligence/report.md#running-a-review)) |
| The same report, plus your model's findings as hypotheses | `brok review --report --with-model` ([what is sent where](pr-intelligence/report.md#model-review)) |
| The same review on every GitHub pull request | Two workflows to copy ([PR Intelligence guide](pr-intelligence/README.md#review-every-pull-request-on-github)) |
| Run the project's checks ([set them up](configuration.md#validation)) | `brok verify` |
| Just print a commit message | `brok commit --print` |
| Use a different model for one question | `brok ask -p anthropic "..."` |
| Show whole results, or JSON for scripts | `brok search "..." --full` / `--json` |
| Rebuild the index from scratch | `brok index --rebuild` |
| Search several repositories together | [Meta Workspace](meta-workspace.md): `brok workspace add <path or git URL>` |
| Keep a client's work apart from the rest | [`brok isolate`](memory.md#isolated-workspaces) |
| Hand a workspace over to someone | [`brok workspace export`](meta-workspace.md#handing-a-workspace-over) |
| Tab completion | `brok completions bash >> ~/.bashrc` (also zsh, fish, powershell) |

**About AI reviews.** With a local 7b model, `brok review` is a quick first
pass: it catches slips you would rather not push, but it also gets things
wrong (we have seen it invent a missing validation). Read its findings as
questions, not verdicts. For a review you want to rely on, use a 14b model
or a hosted one for that run: `brok review -p anthropic` (see
[Configure](#6-configure) for API keys).

Inside `brok chat`: `/skill grill-me` applies a skill to the conversation,
`/clear` forgets it, `/level` changes the [level](levels.md) for this
conversation, `/exit` leaves. Only the latest 12 turns are sent with each
question; once older ones are dropped, the first turn sent starts with a note
such as `[4 earlier turns not included]`, so the agent knows the conversation
started earlier.

---

## 5. Connect your coding agent

If you skipped step 6 of `brok init`:

```sh
brok setup agents
```

It detects your agents and, for each one, adds:

- a **search tool** (`brok_search`) through MCP, so the agent finds code by
  meaning before grepping;
- the **built-in skills**, such as `/ask-brok`, `/grill-me`, `/to-spec`,
  `tdd` and `code-review`.

| Agent | Files written |
|---|---|
| Claude Code | `.mcp.json`, `.claude/skills/` |
| Cursor | `.cursor/mcp.json`, `.agents/skills/` |
| VS Code / Copilot | `.vscode/mcp.json`, `.agents/skills/` |
| Codex | `.agents/skills/` (prints the MCP lines for `~/.codex/config.toml`) |

Commit these files and your whole team gets the same setup. In your agent,
start with `/ask-brok` and describe what you want to do.

---

## 6. Configure

Everything lives in **`.brokspace/brok.yml`**. Every key is optional and the
defaults are sensible. The settings people change most:

```yaml
llm:
  default: ollama                 # which provider `brok ask` uses
  providers:
    ollama:
      base_url: http://localhost:11434/v1
      model: qwen2.5-coder:7b
    anthropic:                    # hosted models: the key comes from an env var
      base_url: https://api.anthropic.com/v1
      model: claude-sonnet-5-5
      api_key_env: ANTHROPIC_API_KEY

embeddings:
  enabled: true                   # false = text search only, less memory

index:
  exclude:                        # .gitignore is always respected too
    - "**/node_modules/**"
    - "**/*.min.js"
    - "docs/archive/**"

shards:
  brok-agent:
    settings:
      review:                     # optional AI review of matching files on change (needs `brok trust`)
        enabled: false
        include: ["src/api/**"]
```

Easier ways to change things:

| Change | Command |
|---|---|
| Switch the local LLM or model | `brok setup llm` (or `brok setup llm --provider ollama --model llama3:8b`) |
| Connect more coding agents | `brok setup agents` |
| Share the index (Git LFS, S3, R2, MinIO) | `brok setup sync` |

After editing `brok.yml`, run `brok restart`. Every key is explained in
[configuration.md](configuration.md).

**API keys** are never written to files: export them in your shell
(`export ANTHROPIC_API_KEY=...`, or `$env:ANTHROPIC_API_KEY = "..."` in
PowerShell) and Brokspace reads them when needed. Secrets found in your code
are removed from the context before anything is sent to an LLM.

---

## 7. Skills

A skill is a small, reusable workflow for AI: a `SKILL.md` file with
instructions. Brokspace ships 23 of them.

```sh
brok skill list                                    # what is available
brok recommend                                     # which skills and shards fit this workspace
brok skill show tdd                                # read one
brok skill run code-review "the session handling"  # run one on your local LLM
```

**User-invoked** skills are started by you (type `/name` in your agent, e.g.
`/grill-me` before a big change). **Model-invoked** skills are picked by the
agent when the task fits (e.g. `tdd`, `code-review`).

Write your own:

```sh
brok skill new release-notes          # creates .brokspace/skills/release-notes/SKILL.md
brok skill export                     # refresh your coding agents with it
```

A workspace skill with the same name as a built-in one replaces it, so you
can tailor any built-in to your team. More in [skills.md](skills.md).

---

## 8. Shards

Shards are small programs that react to what happens in your workspace (a
file changed, a question was asked) and can publish their own events. The
agent you installed is one.

```sh
brok shard list                                             # what is installed
brok shard install https://github.com/someone/some-shard    # shows its permissions before installing
brok shard new my-shard                                     # start your own (Rust project)
brok shard new my-skills --skills-only                      # or just share skills, no code
brok shard new my-pockets --contexts-only                   # or Pocket Contexts (see pocket-context.md)
brok shard install --global namespace/name                  # skills and tools for every workspace
brok restart                                                # start new shards
brok bus tail                                               # watch events live while developing
```

Every shard lists the permissions it wants in `shard.json`, and you approve
them when installing. Guide: [shards.md](shards.md).

---

## 9. Troubleshooting

Start with `brok doctor`: it checks everything and prints the fix.

| Symptom | Fix |
|---|---|
| `no answer from the agent` | Start your LLM (open Ollama / LM Studio), then `brok doctor` |
| `ollama ... is not installed` | `ollama pull <model>` as shown by `brok doctor` |
| Answers take minutes | The model runs on your CPU. Normal for 7b on a laptop without a GPU (a review can take 3 to 5 minutes); for faster answers use 3b: `ollama pull qwen2.5-coder:3b`, then `brok setup llm --provider ollama --model qwen2.5-coder:3b` |
| Search misses recent code | `brok status`; if the daemon is stopped, `brok start` catches up |
| `another brok process is writing the index` | `brok` is running in the background and already indexes for you; skip `brok index`, or `brok stop` first |
| Results come back as text only | The search model is missing: `brok model download` |
| A `.env`, key or secrets file is not found | On purpose: files that hold credentials are [never indexed](configuration.md#index) |
| `provider returned HTTP 429` or "out of credit" | Wait, pick another model (`-p`), or set a [local fallback](local-llm.md#switching-to-a-local-model-when-a-hosted-one-runs-out) |
| Agent does not show the brok tools | `brok` must be on `PATH`; run `brok setup agents` and restart the agent |
| `... is not started`, `not used`, `withheld` or `not read: you have not approved` | `brok trust` shows what is waiting; approve what you recognise, then `brok restart` |
| Odd behavior after an upgrade | `brok restart`; if it persists, `brok index --rebuild` |
| Windows: errors about long paths | Enable long paths (`brok doctor` shows the command) or use a shorter folder |

Still stuck? Run `brok logs -n 100` and ask in
[Discussions](https://github.com/brokspace/brok/discussions), including the
output of `brok doctor`.

---

## 10. Update brok

```sh
brok upgrade --check    # is there a new version, and what changed?
brok upgrade            # shows what changed, asks, then upgrades
```

`brok upgrade` downloads the new `brok` and `brok-agent`, checks them
against the release checksums, swaps them in and restarts brok in every
workspace where it was running (each workspace's agent is refreshed on
that restart). `brok doctor` tells you when a new version is out.

Then run `brok skill export` in your workspaces so your coding agents get
the updated built-in skills.

**Coming from brok 0.15.0 or older?** Run `brok index --rebuild` in each workspace: those versions could
index files that hold credentials, and a rebuild removes their content from disk
([advisory](https://github.com/brokspace/brok/security/advisories/GHSA-mcpq-r36h-9ch9)). Change any
credential that may have reached a hosted model.

Installed another way? Upgrade the same way:

| Installed with | Upgrade with |
|---|---|
| Cargo | `cargo install brok-cli brok-agent` |
| Homebrew | `brew update && brew upgrade brok brok-agent` |
| APT | `sudo apt update && sudo apt install --only-upgrade brok brok-agent` |

Coming from brok 0.2.1 or older (no `upgrade` command yet)? Run the install
command from [step 1](#1-install-brok) again, once.

---

## 11. Uninstall

```sh
brok stop                    # in each workspace where it runs
```

Then delete:

- `~/.brokspace` (the indexes, memories and logs of your workspaces: **memories not shared through git are
  lost**);
- the `.brokspace/` folder of each workspace (plus `.agents/skills`,
  `.claude/skills` and the MCP files if you no longer want them);
- the shared model cache: `~/.cache/brokspace` (Linux),
  `~/Library/Caches/brokspace` (macOS), `%LOCALAPPDATA%\brokspace` (Windows);
- your defaults: `~/.config/brokspace` (Linux),
  `~/Library/Application Support/brokspace` (macOS), `%APPDATA%\brokspace`
  (Windows);
- the `brok` and `brok-agent` programs (`~/.local/bin`, or
  `%LOCALAPPDATA%\Programs\brok` on Windows; `cargo uninstall brok-cli brok-agent`
  if you used Cargo).
