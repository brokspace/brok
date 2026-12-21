# Loopback HTTP endpoint

For editor plugins that cannot start processes, such as the Obsidian plugin, `brok run` can answer a small,
read-only HTTP API on `127.0.0.1`. It is off by default ([ADR 0050](adr/0050-opt-in-loopback-http-endpoint.md)).

## Switch it on

```bash
brok config set runtime.http.enabled true   # port 7710; change it with runtime.http.port
brok restart                                 # or `brok start`
brok daemon token                            # the token to paste into the plugin
```

Or for one run: `brok run --http-port 7710`. `brok status --json` shows `daemon.http.address` when it is on.

```yaml
runtime:
  http:
    enabled: true
    port: 7710
```

Only `127.0.0.1` is ever bound. `brok daemon token --rotate` replaces the token; plugins using the old one get
`401` until they get the new one.

## Requests

Every request needs `Authorization: Bearer <token>`.

```bash
TOKEN=$(brok daemon token)
curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:7710/v1/status
# {"api":1,"initialized":true,"version":"0.38.0","workspace":"/home/me/project"}

curl -s -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"query":"where is the retry policy","limit":8}' http://127.0.0.1:7710/v1/search
# the JSON of `brok search --json`
```

`POST /v1/search` takes `query` (required, up to 2048 bytes), `limit` (1 to 100, default `search.limit`) and
`scope` (`repository`, the default, or `workspace`).

| Status | Meaning |
|---|---|
| 400 | Malformed request or body |
| 401 | Missing or wrong token |
| 403 | `Origin` other than `app://obsidian.md`, or a `Host` that is not the loopback address |
| 404 / 405 | Unknown route or method |
| 413 / 431 | Body over 16 KiB or headers over 8 KiB |
| 503 | Too many requests at once |

Errors are `{"error": "..."}`. Browsers cannot use the endpoint: any other `Origin` is refused and gets no CORS
headers.
