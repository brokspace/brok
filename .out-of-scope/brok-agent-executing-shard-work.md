# brok-agent executing shard work

`brok-agent`, the System shard, answers questions through one provider. Requests to make it execute tools or carry out work on behalf of other shards (run commands, edit files, call another shard's capabilities as an agent loop) are declined.

## Why this is out of scope

[ADR 0022](../docs/adr/0022-orchestration-boundary.md) draws the orchestration boundary: brok-agent produces answers and bounded runs, and tool execution stays with the coding agent or the shard that owns the capability. An agent that executes shard work would hold the union of every shard's permissions, which defeats per-shard grants and consent, and it would make every model answer a possible action.

Coding agents already execute work with Brokspace context through MCP and skills, and a shard can do its own work with the permissions it declared. This can be reopened only with a new ADR that describes a real use case and keeps permissions per shard.

## Prior requests

- Concepts review, 2026-12 (runs and orchestration, [#426](https://github.com/brokspace/brok/issues/426)).
