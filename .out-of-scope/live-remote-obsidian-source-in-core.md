# A live Obsidian vault source inside brok (Local REST API)

Reading a remote Obsidian vault from the core binary at search time, through the community Local REST API plugin, is declined. A vault on another machine is read by the `brok-obsidian` shard, which mirrors it into a local read-only folder that brok searches like any vault.

## Why this is out of scope

- It puts network code, an API key that can change and delete notes, and a third-party API in the core binary ([SCOPE.md](../SCOPE.md): domain behaviour belongs in shards).
- Every search would depend on the other machine being online, and a second code path would rank notes differently from a local vault.
- The mirror gives the same results as a local vault, keeps the last copy searchable offline, and keeps the key in the shard, read from an environment variable.

The full reasoning, the threat model and the alternatives are in [ADR 0016](../docs/adr/0016-remote-obsidian-vaults-by-mirroring.md). The maintainer confirmed the decision on 2026-12-11.

## Prior requests

- [#104](https://github.com/brokspace/brok/issues/104): Obsidian: remote vault through the Local REST API plugin (no local copy). Delivered as the mirror shard; the live source was not built.
