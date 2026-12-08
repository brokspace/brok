# More permissions for higher levels

A [level](../docs/levels.md) (`guided`, `copilot`, `autonomous`) never grants more permissions. Requests to let a higher level relax security rules, skip the shard consent prompt, widen a shard's grant or let an agent run destructive actions without asking are declined.

## Why this is out of scope

A level describes how the agent collaborates with you: how much it explains, when it stops for approval and how far it goes on its own. It is chosen per workspace or per conversation, often with one keystroke. Tying permissions to it would turn a convenience setting into a security switch that is easy to flip by accident, or to be talked into by a prompt.

Permissions already have one model: a shard gets only the capabilities its manifest declares and you consented to, and approvals for commands and outside access go through `brok trust` and `brok verify`. A level may narrow what an agent does, never widen it, so there is one place to reason about what can run.

If a workflow needs a capability, grant it explicitly through that model, where it is visible and reviewable.

## Prior requests

- Concepts review, 2026-12 (levels design, [#426](https://github.com/brokspace/brok/issues/426)).
