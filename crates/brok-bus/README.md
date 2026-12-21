# brok-bus

The local event bus: an asynchronous, local-only pub/sub broker over Unix domain sockets or Windows named pipes, with session-token authentication and the topic capabilities each shard manifest declares enforced.

`brok-bus` is an internal building block of [brok](https://github.com/brokspace/brok),
the Brokspace CLI, published so that `brok-cli` can be installed from crates.io.
Its API follows brok's needs and has **no stability guarantee**: it can change in
any release, minor ones included. To use Brokspace, install the CLI
(`cargo install brok-cli`, or a release binary) instead of depending on this crate.
Shard authors want [`brok-sdk`](https://crates.io/crates/brok-sdk).

- Documentation: <https://brokspace.org/docs> and [brok/docs](https://github.com/brokspace/brok/tree/staging/docs)
- Source: [crates/brok-bus](https://github.com/brokspace/brok/tree/staging/crates/brok-bus)
- License: MIT
