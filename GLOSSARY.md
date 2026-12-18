# Brokspace

A local-first platform that indexes a development workspace, runs small event-driven **Shards** on a local **Bus**, and connects the workspace to coding agents and LLMs through **Integrations** and **Skills**. This glossary is the shared language for code, docs, issues and agent sessions across every Brokspace repository.

## Language

### Workspace and index

**Workspace**:
A directory tree (usually a git repository, possibly with nested submodules) that `brok init` has prepared. Its root is the directory holding the **Brokspace dir**.
_Avoid_: project, repo (when you mean the whole tree including submodules)

**Brokspace dir**:
The `.brokspace/` directory at the **Workspace** root: `brok.yml`, model cache, databases, installed **Shards**, runtime state and logs.
_Avoid_: config folder, data dir

**Partition**:
An independently stored slice of the **Index**, cut along git submodule boundaries. The root repository is the **Cold partition**; each submodule is a **Hot partition** with its own small database.
_Avoid_: shard (a shard is a process, never a slice of the index), segment

**Cold partition**:
The **Partition** of the root repository, stored under `databases/cold/`. Searched with reduced weight when the user works inside a submodule.

**Hot partition**:
The **Partition** of one git submodule, stored under `databases/hot/<id>/`. Edits inside a submodule only rewrite its hot partition.

**Snapshot**:
The state of the **Index** at one moment, as `brok sync` publishes it: a manifest naming every file of every **Partition** by SHA-256. Published snapshots never change.
_Avoid_: dump, export

**Generation**:
The number of a **Snapshot** in the history of a workspace in the bucket, from 1. The remote head is the one `manifest.json` names.
_Avoid_: version (that word is for formats and releases), revision

**Chunk**:
The retrieval unit of the **Index**: one function, method, class, impl block, Markdown section or text block, with its path, line range, symbol, parent and signature.
_Avoid_: snippet, fragment, document

**Index**:
All **Partitions** of a **Workspace**: chunk store plus BM25 index plus the file manifest that makes indexing incremental.
_Avoid_: database (when you mean the whole index), vector store

**Hybrid search**:
Search that fuses BM25 text ranking and vector ranking with Reciprocal Rank Fusion. Degrades to BM25 only when embeddings are off.
_Avoid_: semantic search (that is only the vector half)

### Bus and events

**Bus**:
The local event broker started by `brok run`, reachable over a Unix socket or Windows named pipe. Authenticates every connection and enforces **Grants**.
_Avoid_: message queue, broker (in prose), daemon (the daemon is `brok run`, which hosts the bus)

**Event**:
One message on the **Bus**: an id, a **Topic**, an optional correlation id, the authenticated source and a JSON **Payload**.
_Avoid_: message, notification

**Topic**:
The routing key of an **Event**, written `namespace:name` (`file:changed`, `agent:ask.chunk`). The `system:` namespace is reserved for the runtime.

**Topic pattern**:
An exact **Topic** or a prefix ending in `*` (`file:*`, `agent:ask.*`, `*`), used in subscriptions and **Manifests**.
_Avoid_: wildcard topic, filter

**Payload**:
The typed body of an **Event**. Well-known payloads live in `brok_sdk::payload`; shards define their own with the `Payload` trait.

**Request and reply**:
An **Event** published as a request; any **Event** carrying its id as correlation id is a reply and is delivered only to the requester.

### Shards and skills

**Shard**:
A standalone program, written by anyone, that joins the **Bus**, reacts to **Events** and publishes new ones. Described by a **Manifest** and installed with `brok shard install`.
_Avoid_: plugin, extension, agent (unless it is the **System shard**), worker

**System shard**:
The default **Shard** that ships with Brokspace: `brok-agent` (change tracking, pre-indexation review, RAG answers).
_Avoid_: core agent, built-in agent

**Skill shard**:
A **Shard** that contributes **Skills** (its **Manifest** lists `skills` directories). It may have no entrypoint at all, in which case it never runs as a process.

**Pocket Context**:
A small, curated set of notes, decisions and facts about a stack, a domain or a team practice, shipped in a **Shard** whose **Manifest** lists `contexts` folders: `contexts/<pocket>/POCKET.md` and `items/<id>.md` or `.yml`. Size limits are part of the format (ADR 0045). Created and checked with `brok pocket`.
_Avoid_: knowledge base, context shard (for one pocket)

**Micro-context model**:
The `pocket.json` that `brok pocket build` compiles from a **Pocket Context**'s sources: normalized items with estimated tokens, BM25 terms and links, and the `tree-v1` digest of the sources. Deterministic; it holds no embeddings and is not a trained model.
_Avoid_: pocket model weights, embedding file

**Manifest**:
The `shard.json` file declaring a **Shard**'s identity, entrypoint, **Capabilities**, topic permissions, skills, build command and release binaries.
_Avoid_: config, package.json, descriptor

**Capability**:
A permission a **Shard** requests in its **Manifest**: topics to publish and subscribe, files to read and write, network, programs, environment variables. Shown to the user for consent at install time.
_Avoid_: scope, privilege

**Grant**:
What the **Bus** actually allows a session to do, derived from a **Manifest** (for shards) or built in (for the **Operator** and runtime services).

**Operator**:
The local user acting through the `brok` CLI. Its **Grant** covers every non-system **Topic**.
_Avoid_: admin, root, user (when you mean the bus identity)

**Skill**:
A reusable instruction set for an agent in the Agent Skills format: a folder with a `SKILL.md` (frontmatter `name` and `description`) and optional reference files. Built-in skills ship inside `brok`; more come from **Skill shards** or the workspace's own `.brokspace/skills/`. Skills run in coding agents (after `brok skill export`) or through the **System shard** with `brok skill run`.
Shown as **Quick Skills** in user-facing text (editor extension, docs headings and translations); CLI command names such as `brok skill` stay unchanged.
_Avoid_: prompt, recipe, command, template

**User-invoked skill**:
A **Skill** reachable only when a human types its name (`/to-spec`). Orchestrates a flow. Never invoked by another skill.

**Model-invoked skill**:
A **Skill** an agent may reach for on its own when the task fits (`tdd`, `brok-context`). Holds a reusable discipline.

### Integrations

**Integration**:
A connection between Brokspace and a tool outside it: coding agents (through **Skills** and the MCP server), local or hosted LLM **Providers**, git, object storage.
_Avoid_: connector, adapter (in prose)

**Provider**:
An OpenAI-compatible chat completions endpoint configured under `llm.providers` in `brok.yml`: Ollama, LM Studio, Anthropic, DeepSeek, and others.
_Avoid_: model (a provider serves models), backend, vendor

**Level**:
How much autonomy the developer gives agents: Level 1 `guided`, Level 2 `copilot` or Level 3 `autonomous`, with an optional focus domain; no level is the default. Set with `brok level`. A level changes the collaboration policy only, never security rules or permissions.
_Avoid_: mode, collaboration mode (the 0.21.0 name), role

**MCP server**:
`brok mcp`, the stdio Model Context Protocol server that exposes **Hybrid search** and workspace status to coding agents as tools.

**Brokspace Hub**:
The catalog of what extends Brokspace, an **Alpha** version. It has two areas: **Shards** (Agent Skills, Agent Profile, Agent Tools and, coming soon, Pocket Context) and **Integrations** (Connectors: official remote MCP servers). Browsing and installing need no login; login is for developers who publish. See [docs/shards.md](docs/shards.md#brokspace-hub).
_Avoid_: "Shard Hub" for the product (older ADR titles keep the name)

**Skill pack**:
A Hub package of the Agent Skills type. It may carry one sub-type: `workflow` (skills run in order as one procedure) or `bundle` (a curated set of independent skills installed together); a plain skill pack has none. Categories come from the Hub's official tree; publishers only suggest them.
_Avoid_: "bundle" for a **Context Pack**

**Agent profile**:
A packaged agent: a Hub package of the `agent` content type (UI label Agent Profile), declared in `shard.json` with the optional `agents` field (directories whose subfolders each hold an `AGENT.md`, brok-sdk). An agent runtime loads it as a role; it runs no shard tools.
_Avoid_: "agent" alone for the package

### Memory

**Evidence**:
A typed reference from a memory to what it is about (file, symbol, commit, pull request, test, document or another memory). It holds no content; whether it still resolves is worked out when reading (see [docs/memory.md](docs/memory.md#evidence)).
_Avoid_: "link" (that is a linked workspace)

**Review signal**:
A reason to look at a memory again (superseded, marked, evidence gone or changed, commit off the branch, not verified for long), worked out when reading and never stored. What the user dismisses or confirms is kept in their configuration directory (see [docs/memory.md](docs/memory.md#review)).
_Avoid_: "review" alone for this (that is `brok review`, of a pull request)

**Decision**:
What was decided and why: a memory of kind `decision`, or an **ADR** file. Both are explored with `brok memory decisions`; there is no separate decision store.

**Context Pack**:
What bears on one task, collected within a size limit from the index, memories, ADRs and git, each item with its source, **Evidence** and standing. Built by `brok pack` or `brok_pack`, with no model; it is not stored.
_Avoid_: "context" alone, "bundle"

**Timeline**:
How a workspace evolved, newest first: **Decisions** and other knowledge, and the commits and pull requests behind them, each entry with its sources. Shown by `brok timeline` or `brok_timeline`; a view over the files and the git history, not a stored event log.
_Avoid_: "history" alone (that is git's), "activity" (that is metrics)

**Insight**:
A hint about where recorded knowledge is thin (a module with no **Decision** or constraint, a decision with no evidence that resolves, two about one symbol, an item returned often), with what it rests on. Optional and off until the user turns it on; shown by `brok insights` or `brok_insights`, and only the user dismisses, saves or converts one.
_Avoid_: "finding" (that is review's), "signal" (that is `brok memory review`'s)

**ADR**:
An architecture decision record: a Markdown file in the project (`docs/adr/NNNN-title.md`). The file is the source of truth; brok reads it and never writes it.

## Relationships

- A **Workspace** has one **Brokspace dir** and one **Index**.
- An **Index** has exactly one **Cold partition** and zero or more **Hot partitions**.
- A **Partition** holds many **Chunks**; a **Chunk** belongs to exactly one **Partition**.
- The **Bus** carries **Events**; every **Event** has one **Topic** and one **Payload**.
- A **Shard** has one **Manifest**; its **Grant** is derived from the **Manifest**'s **Capabilities**.
- A **Skill shard** provides one or more **Skills**; a **Skill** is either **User-invoked** or **Model-invoked**.
- The **System shard** answers questions using one **Provider** at a time.

## Flagged ambiguities

- "shard" was once used for slices of the index. Resolved: a slice of the index is a **Partition**; **Shard** always means a process on the **Bus**.
- "agent" means three different things in the wild: the **System shard** (`brok-agent`), a coding agent (Claude Code, Codex, Cursor, Copilot) and an LLM. Resolved: say **System shard**, "coding agent" or **Provider** / model explicitly.
- "plugin" is avoided: Brokspace extensions are **Shards** (processes) or **Skills** (instructions), and the distinction matters for security and installation.
- "mode" was the 0.21.0 name (junior, pleno, senior, specialist) for what is now a **Level**. Resolved: say **Level**; `brok mode` and `--mode` remain hidden aliases.
- "connector" is avoided for a link to an outside tool. Resolved: say **Integration**. The one exception is the **Brokspace Hub**, whose Integrations area lists **Connectors**: official remote MCP servers.
- In the **Brokspace Hub**, "Shards" is an area that holds skills, agent profiles and tools, and only the "Agent Tools" type is a **Shard** in the sense above (a process on the **Bus**). Say "Hub area" or "Hub type" when you mean the catalog.
- "semantic search" is only the vector half of **Hybrid search**; use "hybrid search" for what `brok search` does.
