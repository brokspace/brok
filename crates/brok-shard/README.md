# brok-shard

Shards, the mini-agents that join the bus: installing from Brokspace Hub with offline attestation checks, the registry of installed shards, the OS sandbox and the process supervisor.

`brok-shard` is an internal building block of [brok](https://github.com/brokspace/brok),
the Brokspace CLI, published so that `brok-cli` can be installed from crates.io.
Its API follows brok's needs and has **no stability guarantee**: it can change in
any release, minor ones included. To use Brokspace, install the CLI
(`cargo install brok-cli`, or a release binary) instead of depending on this crate.
Shard authors want [`brok-sdk`](https://crates.io/crates/brok-sdk).

- Documentation: <https://brokspace.org/docs> and [brok/docs](https://github.com/brokspace/brok/tree/staging/docs)
- Source: [crates/brok-shard](https://github.com/brokspace/brok/tree/staging/crates/brok-shard)
- License: MIT
