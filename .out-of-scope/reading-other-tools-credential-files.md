# Reading other tools' credential files

Brokspace does not read the credential or configuration files of other tools (for example another CLI's token store, a cloud SDK's credentials file or an editor's saved keys) to find an API key for you. Requests to auto-import keys that way are declined.

## Why this is out of scope

Those files belong to the tool that wrote them and to the trust you gave it. A program that quietly reads them breaks that trust model: it takes a secret you never handed to Brokspace, possibly with wider scope than you would choose, and it makes Brokspace one more process that sweeps the home directory for secrets. Brokspace also never indexes files that hold credentials, and reading them for setup would contradict that rule.

What Brokspace does instead: `brok.yml` holds no secrets, only the **name** of an environment variable (`api_key_env`), and setup may detect that a well-known variable such as `ANTHROPIC_API_KEY` is set. You stay the one who decides which key reaches Brokspace.

## Prior requests

- Concepts review, 2026-12 (model setup, [#426](https://github.com/brokspace/brok/issues/426)).
