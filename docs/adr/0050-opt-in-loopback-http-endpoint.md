# 0050. An opt-in, read-only HTTP endpoint on the loopback address

- **Status**: Accepted
- **Date**: 2026-12-21
- Issue: brokspace/brok#728 (asked for by brokspace/brok-obsidian#64)

## Context

Editors talk to brok by starting `brok` (`brok search --json`, `brok status --json`) or over `brok mcp` (stdio).
The bus is a Unix socket or a Windows named pipe with a session token. The Obsidian community store flags any
plugin that imports `child_process` ("Shell Execution"), and Obsidian's own `requestUrl` speaks HTTP(S) only, so
the Obsidian plugin had no way to reach brok without starting a process.

## Decision

1. **`brok run` can serve HTTP on `127.0.0.1`, off by default.** `runtime.http.enabled: true` (port
   `runtime.http.port`, default 7710) or `brok run --http-port <PORT>` switches it on. Only the loopback address is
   bound; binding anything else is refused, and connections from elsewhere are dropped.
2. **Two read-only routes, versioned under `/v1`.** `GET /v1/status` answers `version`, `api`, `initialized` and
   `workspace`. `POST /v1/search` takes `{"query", "limit", "scope"}` and answers the JSON of `brok search --json`,
   produced by the same function. No route writes anything.
3. **A bearer token per workspace.** 32 random bytes in hex, kept in `<state>/run/http.token` with owner-only
   permissions across restarts, printed by `brok daemon token` (`--rotate` replaces it) and never by
   `brok status --json`. It is compared in constant time.
4. **Browsers are kept out.** A request with an `Origin` other than `app://obsidian.md` is refused, and only that
   origin gets CORS headers; a `Host` that is not `127.0.0.1:<port>` or `localhost:<port>` is refused (DNS
   rebinding). Without the token nothing is answered anyway.
5. **Limits.** 8 KiB of headers, 16 KiB of body, no chunked bodies, 10 s to send a request, 90 s to answer, eight
   requests at once, one request per connection.
6. **`brok status --json`** reports `daemon.http.address` and `daemon.http.port` when it is switched on.

The request parser is `httparse`, already in the dependency tree through `hyper`; no HTTP server framework is
added.

## Consequences

- The Obsidian plugin can drop `child_process` and use `requestUrl` against a running brok; the user pastes the
  port and token once.
- Another local program of the same user that can read the token file can search the index, which it could
  already do by reading the index or running `brok`.
- New routes need their own decision; write routes are out of scope.
