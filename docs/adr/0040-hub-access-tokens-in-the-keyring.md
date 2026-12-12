# 0040. Hub access tokens live in the keyring, per Hub, and go nowhere a repository points

- **Status**: Accepted (maintainer decision of 2026-12-11)
- **Date**: 2026-12-11
- Issue: brokspace/brok#555 (epic brokspace/brok#101). Builds on [0033](0033-shard-hub-client-and-lock-version-2.md) and [0038](0038-third-party-registries-need-verified-and-trusted-publishers.md).

Nothing changes for anyone who does not use `brok hub` or `hub.url`: search, info and install need no token and send none.

## Context

`brok shard publish` read a token from `BROK_HUB_TOKEN` and nothing else. The Hub now issues access tokens (`bhub_` and
43 characters, scopes `read` and `publish`, always with an expiry, revocable, stored only as a hash). The CLI needs a way
to sign in that does not leak the token and cannot be turned against the person who uses it.

## Decision

- **Commands**: `brok hub login | logout | whoami | status`, each with `--json` (schema 1). `brok shard search | info |
  install | update | verify | publish` stay the canonical names for catalog work.
- **Input**: the token is read from a hidden prompt, from standard input (`--with-token`) or from a named variable
  (`--token-env NAME`). It is never an argument: a command-line value is visible to other users and kept in history.
  It must look like a Hub token and is verified with `GET /me` before it is stored, so a typo never replaces a good token.
- **Storage**: the existing secret store (`brok secret`): the OS keyring, else the encrypted file, never `brok.yml`,
  global scope, one entry per Hub named `hub-token.<host>[_<port>]`. A token stored for one Hub is never sent to another.
- **Environment**: `BROK_HUB_TOKEN` wins over the store, for CI.
- **Where the URL came from decides whether a token may go there**: `--hub` > `BROK_HUB_URL` > `hub.url` in `brok.yml` >
  built-in default. `brok.yml` is a file in a repository; whoever controls it must not be able to make `BROK_HUB_TOKEN`
  travel to a server of their choice. A Hub from `brok.yml` therefore gets no environment token (brok stops and says
  so, with `--hub` as the way to mean it). `Hub::new` holds no token at all; the caller attaches one explicitly.
- **No redirect with credentials**: requests that carry a token use a client that follows none, and a redirect is an
  error ("answered with a redirect"), so a Hub, or something in front of it, cannot move the token to another origin.
  Reads without a token still follow redirects that stay https. The URL is https, except for this machine.
- **Secrets never in output**: not in messages, `--json`, logs or errors. Errors name the token's page on the Hub, not
  the token.
- **Exit codes**: `0` worked, `1` did not (not signed in, token refused, Hub unreachable), `2` usage error.
  `status` exits `1` when the Hub does not answer or a stored token is rejected.

## Consequences

- `publish` now finds a stored token. `--dry-run` touches no credential store.
- `logout` removes the local copy only; the token lives until it expires or is revoked on the Hub, and the command says so.
- A repository that sets `hub.url` can read the catalog through its Hub, but cannot make brok send it a credential.
- `brok hub search | info | install (add) | update | verify | publish | versions` are aliases of the `brok shard` commands (arguments are rewritten before parsing, so there is one implementation); `brok shard versions` is new. `brok shard` stays canonical.
