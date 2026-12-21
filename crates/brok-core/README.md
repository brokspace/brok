# brok-core

Workspace discovery, the `.brokspace/` layout, `brok.yml` configuration, the hot/cold partition topology, memories, linked workspaces and local metrics.

`brok-core` is an internal building block of [brok](https://github.com/brokspace/brok),
the Brokspace CLI, published so that `brok-cli` can be installed from crates.io.
Its API follows brok's needs and has **no stability guarantee**: it can change in
any release, minor ones included. To use Brokspace, install the CLI
(`cargo install brok-cli`, or a release binary) instead of depending on this crate.
Shard authors want [`brok-sdk`](https://crates.io/crates/brok-sdk).

- Documentation: <https://brokspace.org/docs> and [brok/docs](https://github.com/brokspace/brok/tree/staging/docs)
- Source: [crates/brok-core](https://github.com/brokspace/brok/tree/staging/crates/brok-core)
- License: MIT
