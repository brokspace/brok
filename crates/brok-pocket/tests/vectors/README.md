# Pocket Context test vectors

Shared by brok (`brok-pocket`), brok-shard-check and the Hub (ADR 0045). Every implementation must give the same
results.

- `valid/<pocket>/`: sources of a pocket and the `pocket.json` they compile to, byte for byte.
- `invalid/<case>/`: a pocket folder, a contexts folder or a shard; `invalid/<case>.json` lists the problem codes
  (sorted, each once) that checking it must report, and no others.

Files are stored byte for byte (`.gitattributes`). Regenerate the expected `pocket.json` files with
`BROK_POCKET_BLESS=1 cargo test -p brok-pocket --test vectors` only when the format changes on purpose.
