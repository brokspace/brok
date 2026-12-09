# Local LLM setup

Brokspace answers questions (`brok ask`) and runs skills (`brok skill run`)
with any OpenAI-compatible model. Running it locally keeps everything
**free, private and offline**. Search and indexing never need an LLM.

## The short version

```sh
brok setup llm      # also part of `brok init`
```

It:

1. reads your RAM (and NVIDIA GPU memory) and picks a model size from the
   table below;
2. looks for a running **Ollama** (`localhost:11434`) or **LM Studio**
   (`localhost:1234`) server;
3. uses a model you already have, or offers to download the recommended one
   (`ollama pull`);
4. writes the choice to `.brokspace/brok.yml` (`llm.default`).

Nothing installed yet? It prints the one-line install for your OS. Run it,
then `brok setup llm` again. `brok doctor` tells you at any time whether the
model is reachable.

## What your machine can run

Sizes are for 4-bit quantized models (`Q4_K_M`), the best balance between
speed and quality.

| Model size | Memory and GPU | Typical hardware | Recommended (Ollama) |
|---|---|---|---|
| 1B to 3B | 8 GB | Office laptops, entry-level Macs | `qwen2.5-coder:1.5b`, `llama3.2:3b` |
| 3B | 16 GB, no GPU | Business laptops with integrated graphics | `qwen2.5-coder:3b`, `llama3.2:3b` |
| **7B to 9B** (sweet spot) | 16 GB with a GPU (6 GB+) or Apple Silicon; 32 GB without a GPU | Gaming laptops, M1/M2/M3 Macs, desktops | `qwen2.5-coder:7b`, `llama3:8b`, `deepseek-r1:8b` |
| 14B to 32B | A GPU with 12 GB+, or 32 GB with a GPU or Apple Silicon | Workstations, Mac Pro/Max with 32 GB+ | `qwen2.5-coder:14b`, `deepseek-r1:32b` |

Without a GPU the model runs on the processor: memory decides what fits,
but speed decides what is pleasant. A laptop CPU reads a long prompt into a
7B model at about 15 tokens per second, so a review takes 3 to 5 minutes;
a 3B model is about twice as fast. That is why machines without a GPU get
one size smaller. Only NVIDIA GPUs and Apple Silicon are detected; with
another GPU that Ollama supports, pick the row for your GPU memory.

What to expect: 1B to 3B models answer questions about your code well
enough (`brok ask`, `brok chat`), but they lose track of longer skills, so
`brok review`, `brok commit` and most `brok skill run` workflows are much
better with 7B or larger. Even at 7B, a review is a first pass that can be
wrong; 14B and hosted models (`brok review -p anthropic`) review much
better, and commit messages are already good at 7B.

`brok setup llm` applies exactly this table. Override it any time:

```sh
brok setup llm --provider ollama --model llama3:8b
```

## Option 1: Ollama (recommended, terminal friendly)

| OS | Install |
|---|---|
| Windows | `winget install Ollama.Ollama` or the installer from [ollama.com](https://ollama.com) |
| macOS | `brew install ollama` or the app from [ollama.com](https://ollama.com) |
| Linux | `curl -fsSL https://ollama.com/install.sh \| sh` |

```sh
ollama pull qwen2.5-coder:7b     # or let `brok setup llm` do it
brok setup llm
```

## Option 2: LM Studio (graphical)

1. Download it from [lmstudio.ai](https://lmstudio.ai) (Windows `.exe`,
   macOS `.dmg` for Apple Silicon or Intel, Linux `.AppImage`:
   `chmod +x LM_Studio-*.AppImage && ./LM_Studio-*.AppImage`).
2. Search for `Qwen2.5-Coder-7B` (or the size from the table), pick a
   `Q4_K_M` or `Q5_K_M` file and download it.
3. Open the **Developer / Local Server** tab, load the model and press
   **Start Server** (it listens on `http://localhost:1234`).
4. Run `brok setup llm`: it finds the server and lets you pick the model.

## Hosted models

Prefer a hosted model for some questions? Export its key and choose it per
request; the providers are preconfigured in `brok.yml`:

```sh
export ANTHROPIC_API_KEY=...        # PowerShell: $env:ANTHROPIC_API_KEY = "..."
brok ask -p anthropic "explain the retry policy"
```

`brok setup llm` looks for these key variables and, for each one that is
set, asks whether to add the provider to `brok.yml` (with `api_key_env`
naming the variable). `brok.yml` is usually committed, so nothing is added
without a yes; with `--yes` or without a terminal it only prints how to add
it (`brok setup llm --provider <name>`). With no local server running, it also
offers them as the default; local stays the default otherwise, and `--yes`
never picks a hosted model. An entry you already edited keeps its base URL
and model. `brok doctor` lists them as `hosted llm`, inside a workspace or
not.

| Variable | Provider | Base URL |
|---|---|---|
| `OPENAI_API_KEY` | `openai` | `https://api.openai.com/v1` |
| `ANTHROPIC_API_KEY` | `anthropic` | `https://api.anthropic.com/v1` |
| `DEEPSEEK_API_KEY` | `deepseek` | `https://api.deepseek.com/v1` |
| `GROQ_API_KEY` | `groq` | `https://api.groq.com/openai/v1` |
| `OPENROUTER_API_KEY` | `openrouter` | `https://openrouter.ai/api/v1` |
| `GEMINI_API_KEY` | `gemini` | `https://generativelanguage.googleapis.com/v1beta/openai` |
| `MISTRAL_API_KEY` | `mistral` | `https://api.mistral.ai/v1` |

Only environment variables are checked: brok never reads another tool's
configuration or credential files. Keys are never stored in `brok.yml`, and
secrets found in retrieved code are redacted before any prompt leaves your
machine.

## Model catalog and connection check

```sh
brok llm models --json [--provider <id>]   # [{id, kind, default, model, source, models, error?}]
brok llm check --json                      # [{id, kind: "api"|"cli", ok, latency_ms?, error?, note?}]
```

`brok llm models` asks each configured provider for its models (`GET /models`: Ollama lists its pulled tags this way). When a provider cannot list them, `source` is `suggested` and `models` holds the configured model plus the names brok knows for that hosted provider or agent CLI; any other name may be typed in. `brok llm check` reports whether each provider answers and how fast; Providers are queried at the same time, each with a 5 second limit. For an agent CLI it only finds the executable and never starts it or reads its login, so `ok` comes with `note: "login not verified"`; its `models` are always suggestions, by design, since listing them would mean starting the CLI. `default` only says which provider `llm.default` names: check `error` to see whether it can be used (for example while it awaits `brok trust`). With `--json`, failures before any provider is queried (an unknown `--provider`, a workspace that does not load) exit non-zero with a plain message on stderr.

API keys are read only from the variable named in `api_key_env`, sent only to that provider's server and never printed. A provider that only the repository's `brok.yml` names is not contacted until `brok trust` approves it. Local providers work offline.

**Default model.** `brok setup llm` picks Ollama when it is running, otherwise the first local server it detects (LM Studio). A hosted provider or an agent CLI becomes the default only when you choose it.

## Agent CLIs as models

An agent CLI you already use and are logged in to (Claude Code, Codex, Gemini CLI, Qwen Code) can answer `brok ask`, `brok chat` and Quick Skills (`brok skill run`):

```sh
brok setup llm --detect              # lists the CLIs on PATH, their version and how to log in
brok setup llm --detect --json       # [{id, name, path, version, models, login, login_command}]
brok setup llm --cli claude          # makes it the default (add --model sonnet, or --path <executable>)
```

```yaml
llm:
  default: claude
  providers:
    claude: { kind: cli, command: claude, model: sonnet }
    codex:  { kind: cli, command: codex, model: "", path: /opt/codex/bin/codex }
```

How it works and what it never does:

- brok runs the CLI as a subprocess, outside the workspace (see below), with the question, the retrieved context and the Quick Skill instructions on stdin, and streams what it prints (`brok ask --json` emits the usual `chunk` and `done` events). It stops a CLI that writes nothing for 10 minutes, or goes silent for 3 minutes once answering. On Windows the npm `.cmd` shims are found too, and a stopped CLI is stopped with everything it started.
- **Secrets are masked first.** As with any other provider, secrets found in the retrieved code, the earlier turns and the Quick Skill instructions are masked before the prompt reaches the CLI, which sends it to its vendor.
- **The CLI handles its own login.** brok never opens its credential or configuration files, and does not pass it an API key. `login` in `--detect` is `ok` or `needed` only when the CLI can say so itself (`codex login status`); otherwise it is `unknown`. When an answer fails, brok shows the end of what the CLI wrote and its login command.
- **It answers, and nothing else.** An agent CLI takes settings from the folder it starts in (hooks and MCP servers that run commands, variables that send its API key elsewhere) and has tools of its own, while the prompt holds repository text that can try to steer it. So brok never starts it in the repository, but in an empty folder of yours (`brokspace/agent-cli` in your cache folder, `~/.cache` on Linux), and turns its tools off: no Claude Code tools or MCP servers, only your own Claude Code settings, and no `@path` in the prompt attaches a file; Codex without its shell, image and web tools, in its read-only sandbox; Gemini CLI and Qwen Code in the `default` approval mode with no built-in tools or extensions. The answer comes from what brok sends: the CLI cannot read further files of the repository.
- The CLI's **own** settings, those in your home directory, still apply, with its login and hooks. Your Codex MCP servers still start. Settings and keys that a project supplied (`.claude/`, `.codex/`, `.gemini/`, `.qwen/`, `.mcp.json`, `.env`, `CLAUDE.md`, `AGENTS.md`) are not read: put what you need in your own configuration or environment.
- `args` go before brok's own arguments, and `brok trust` shows them in the full command line. A relative path in them is relative to the folder the CLI runs in, so give absolute ones. Gemini CLI and Qwen Code refuse `--yolo` next to brok's `--approval-mode`.
- Tested with Claude Code 2.0.31 to 2.1.337 (older ones stop with `unknown option`), Codex 0.174, Gemini CLI 0.72 and Qwen Code 0.29. Keep the CLI up to date: older Codex releases may keep a tool that reads files.
- The CLI sends your question to its own vendor: it is a hosted model, so it can never be `llm.fallback`, and when it fails (out of quota, rate limited, logged out) brok reports the error and does **not** switch to `llm.fallback`.
- A CLI provider that only the repository's `brok.yml` names is a program brok would start: like a shard, it waits for `brok trust`, and changing its `command`, `path` or `args` asks again. Changing only its `model` does not, so `model` is only ever a name: one that starts with `-` or holds control characters is refused, and it reaches the CLI as a single `--model=<name>` argument. `path` must be absolute, and brok does not run a CLI that lies inside the workspace, since an approval covers the command line, not the file's contents.
- `brok setup llm --cli` records your approval and makes the CLI `llm.default`, replacing whatever was the default (Ollama or the first local model found): you chose it.
- brok always pipes the prompt on stdin, so Gemini CLI and Qwen Code run headless; Claude Code gets `-p --output-format text` and Codex `exec -`, each with the options above.
- An empty `model` (or `default`) keeps the CLI's own default model; the suggestions in `--detect` may lag behind what the CLI accepts. `brok ask`, `brok chat`, Quick Skills and commit messages run the CLI from brok itself, which answers without a workflow.
- brok-agent 0.10 or newer also receives the CLI providers you approved, and runs them for what reaches it: [a shard's questions](shards.md#a-model-per-shard), named runs, workflows and, with `review.enabled` (which stays off until you approve it with `brok trust`), the pre-indexation review when its provider (or `llm.default`) is a CLI. It runs them the same way, with their tools off, and accepts only a few `args` ([its README](https://github.com/brokspace/brok-agent#agent-clis-as-models)). Other shards receive `llm` without CLIs (a `default`, role or fallback that named one is dropped).

## Using the same model elsewhere

- **Aider**: `aider --model ollama/qwen2.5-coder:7b` inside your git
  repository (`pip install aider-chat`, Python 3.10 to 3.12).
- **Coding agents** (Claude Code, Cursor, VS Code, Codex): `brok setup agents`
  gives them the Brokspace search tool and skills; see
  [integrations.md](integrations.md).

## Performance tips

- **Apple Silicon**: memory is unified, so a 16 GB Mac runs 7B/8B models fast.
- **NVIDIA / AMD GPUs**: enable full GPU offload in LM Studio or Ollama.
- **Storage**: keep models on an SSD; loading from a spinning disk is painfully slow.
- **Smaller is often better** for interactive use: a fast 7B beats a slow
  14B for everyday questions; switch per request with `-p`.

## Several models for one answer

Optional and off by default (brok-agent 0.7 or newer). Name the models for the roles, turn orchestration on,
and pick a workflow per question:

```sh
brok config set llm.roles.reviewer ollama           # a role is an alias for a provider
brok config set llm.roles.primary hosted
brok config set shards.brok-agent.settings.orchestration.enabled true
brok restart

brok ask --workflow review "why is the build slow?"  # hosted drafts, ollama checks it and writes the answer
brok ask --workflow panel  "how should we split this module?"
```

`review`: the `primary` model drafts, the `reviewer` model checks the draft against the same code and writes the
final answer. `panel`: the `primary`, `planner` and `reviewer` models (different providers) answer at once and
the `synthesizer` model merges them, saying where they disagree. Each step is a call to a model you
configured, so a workflow costs several answers: `orchestration.max_model_calls` (default 4) refuses one that
would cost more. A role that is not set uses `llm.default`. The agent settings, including rules and roles that
may only run on this machine, are in the [brok-agent README](https://github.com/brokspace/brok-agent#configuration).

`brok ask` prints the steps on stderr, and `--json` adds `"steps": [{"role", "provider", "model", "ok"}]` to the
`done` event (no text). If the review step fails you get the draft, marked as not reviewed. Why the agent picked
a provider is in its log (`brok logs`).

### Only local models

The quick start needs two models on this machine and no key. With Ollama:

```yaml
# .brokspace/brok.yml
llm:
  default: drafter
  providers:
    drafter: { base_url: http://localhost:11434/v1, model: qwen2.5-coder:7b }
    checker: { base_url: http://localhost:11434/v1, model: llama3.1:8b }
  roles:
    reviewer: checker
shards:
  brok-agent:
    settings:
      orchestration:
        enabled: true
        local_only_roles: [primary, reviewer]   # never served by a hosted provider
```

### Adding a hosted model

Any OpenAI-compatible endpoint works. The key stays in your environment; the file holds only the name of the
variable, and the values below are placeholders:

```yaml
llm:
  providers:
    hosted: { base_url: https://llm.example.com/v1, model: example-model, api_key_env: HOSTED_LLM_KEY }
  roles:
    primary: hosted
```

A hosted provider receives, for every step it serves, the question and the retrieved code, with secrets detected in
the code
redacted. It is only used when you name it as a provider or role.

### Limits and what is not there

- A step that exceeds `orchestration.timeout_seconds` (default 120) fails: a draft that fails ends the run, a
  panel member that fails is left out, and a failed review gives you the draft marked as not reviewed.
- A panel asks at most `orchestration.max_parallel` models at once (default 2) and needs two different providers.
- There is no `auto` workflow, no tool or shell execution by models, no workflow language and no APIs other than
  OpenAI-compatible ones. Nothing is trained.
- Closing the `brok ask` that is waiting stops the calls still running.

### The experimental local classifier

brok-agent 0.8 has an optional model that guesses the kind of question and may pick one of your roles. It is off
by default and **not in the released binaries**: you build the agent with `--features onnx`.

| | |
|---|---|
| Model and license | [`intfloat/multilingual-e5-small`](https://huggingface.co/intfloat/multilingual-e5-small), MIT |
| Install and update | Download the files of the pinned revision by hand; they are checksum verified. Only a new agent version changes the revision |
| Offline | It never downloads anything and runs on your CPU |
| Resources (default int8) | 135 MB on disk, about 430 MB of memory, a few milliseconds per question |
| When it does not help | Unsure, missing, damaged or slow: the question is routed as without it |
| What it never overrides | `--provider`, your rules and `local_only_roles` |
| Tokens and cost | No saving is claimed: it makes the same calls with the same prompts, to a model that may cost more |

It abstains on most questions, and whether its choices give better answers is not measured. Setup, checksums and
results: [the classifier](https://github.com/brokspace/brok-agent/blob/main/docs/task-classifier.md) and
[its evaluation](https://github.com/brokspace/brok-agent/blob/main/docs/task-classifier-evaluation.md).

## Switching to a local model when a hosted one runs out

Name a model on this machine as the fallback (brok-agent 0.6 or newer):

```sh
brok setup llm                                     # set up both models first
brok config set llm.fallback ollama
brok config set llm.providers.ollama.max_input_tokens 6000   # optional
brok restart
```

Or name several, tried in order. Each one is a provider of `llm.providers` on a loopback address:

```yaml
llm:
  default: anthropic
  fallback: [lmstudio, ollama]
```

The next model of the list is asked when the one before it, before its answer starts:

| It | Means |
|---|---|
| is out of quota or rate limited | HTTP 429 or 402, or an "out of credit" or "rate limit" message |
| cannot be reached | The connection fails or closes without a response, or HTTP 502 or 503 |
| times out | The server sends nothing for 120 seconds, or HTTP 408 or 504 |

Any other error (a wrong key, a model that is not installed, HTTP 500) is reported and ends the question. The
last model of the list is waited for as long as before. When a fallback answers, brok says so:

```text
Answered by the fallback `ollama` (qwen2.5-coder:7b): `anthropic` did not answer (out of quota, rate limited, unreachable or timed out)
```

`--json` adds `"fallback_from": "anthropic"` to the `done` event. `brok doctor` checks that each fallback can
be reached and has its model.

The list, and switching on an unreachable or slow server, need a brok-agent newer than 0.10.0. An older one
uses the first name only, and only on quota and rate limit errors.

- It is off until you set it, and only providers on a loopback address can be fallbacks: brok never sends
  your question to another hosted service on its own.
- An answer that already started is not restarted.
- The prompt is rebuilt to fit the local model: `max_input_tokens` of the provider, or 6000 estimated tokens.
  Match it to the context your model server actually uses.
- It covers brok's own answers (`ask`, `chat`, `review`, `commit`, skills and the editor), not the models used
  by coding agents or other tools. [Workflows](#several-models-for-one-answer) and agent CLIs do not switch.
