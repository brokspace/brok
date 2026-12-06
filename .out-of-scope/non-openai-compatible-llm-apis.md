# Native clients for non OpenAI-compatible LLM APIs

The core (`brok` and `brok-agent`) talks to LLMs through one interface: the OpenAI-compatible chat completions API. Requests to add native clients for provider-specific APIs are declined.

## Why this is out of scope

One well-supported interface covers the providers Brokspace users actually reach for: Ollama and LM Studio locally, and hosted providers such as Anthropic, DeepSeek, OpenAI, Groq, OpenRouter and many more, which all expose OpenAI-compatible endpoints. Each additional native client is a second code path for streaming, errors, auth and retries that every change to the agent must keep working.

Providers without an OpenAI-compatible endpoint can still be used:

- through a local proxy that speaks the OpenAI API (LiteLLM and similar), configured as a normal provider in `brok.yml`;
- through a shard that subscribes to `agent:ask` itself and talks to whatever API it likes.

### LLM CLIs are not covered by this entry

Using an installed agent CLI (Claude Code, Codex, Gemini CLI and similar) as a model is **wanted** and no longer out of scope (maintainer decision, 2026-12-06). It is a separate provider type, not a native API client: `brok` detects the CLI on `PATH` or at a path the user gives, runs it as a subprocess under the same trust and consent rules as any other process it starts, and lets the CLI handle its own login flow. Brokspace never reads that CLI's credential files ([reading-other-tools-credential-files.md](./reading-other-tools-credential-files.md) still applies). Tracked in [#426](https://github.com/brokspace/brok/issues/426) and shipped as `kind: cli` ([#441](https://github.com/brokspace/brok/issues/441), see [docs/local-llm.md](../docs/local-llm.md#agent-clis-as-models)). `brok-agent` does not run CLIs yet: [brok-agent#127](https://github.com/brokspace/brok-agent/issues/127).

## Prior requests

- Concepts review, 2026-12: LLM CLIs as backends ([#426](https://github.com/brokspace/brok/issues/426)); reversed on 2026-12-06, see above.
