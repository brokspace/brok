# my-shard

Watches the build

A [Brokspace](https://github.com/brokspace/brok) shard, created by `brok shard new --template rust-minimal`.

## Develop

```sh
cargo test
brok shard install ./ --force   # builds it and asks you to approve its permissions
brok restart && brok bus tail
```

| File | What to change |
| --- | --- |
| `src/main.rs` | `handle`: what the shard does with each event |
| `src/payload.rs` | the events it publishes, one type per topic |
| `shard.json` | topics and permissions; it starts with none |
