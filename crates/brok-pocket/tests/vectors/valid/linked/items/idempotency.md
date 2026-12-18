---
title: Writes take an idempotency key
kind: fact
tags: [constraint, api]
relates_to:
  paths: ["src/api/**"]
  symbols: [create_order]
  items: [outbox]
---

POST endpoints accept an `Idempotency-Key` header and return the stored response on a repeat.
See [the outbox](outbox.yml) and [RFC](https://example.org/rfc).
