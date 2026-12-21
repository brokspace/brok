# brok-pocket

Pocket Context (ADR 0045): parses, checks and compiles curated micro-contexts (Markdown or YAML notes, decisions and facts) into a deterministic `pocket.json`, and ranks their items for a task. No network, no workspace access.

`brok-pocket` is an internal building block of [brok](https://github.com/brokspace/brok),
the Brokspace CLI, published so that `brok-cli` can be installed from crates.io.
Its API follows brok's needs and has **no stability guarantee**: it can change in
any release, minor ones included. To use Brokspace, install the CLI
(`cargo install brok-cli`, or a release binary) instead of depending on this crate.
Shard authors want [`brok-sdk`](https://crates.io/crates/brok-sdk).

- Documentation: <https://brokspace.org/docs> and [brok/docs](https://github.com/brokspace/brok/tree/staging/docs)
- Source: [crates/brok-pocket](https://github.com/brokspace/brok/tree/staging/crates/brok-pocket)
- License: MIT
