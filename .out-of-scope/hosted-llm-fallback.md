# A hosted model as the automatic fallback

`llm.fallback` must name a provider that runs on this machine (a localhost address). Requests to allow a hosted provider as the automatic fallback are declined.

## Why this is out of scope

The fallback answers when the configured model fails, for example when a hosted provider runs out of quota. It runs without you choosing it at that moment. If it could be hosted, a failure would silently send your code and questions to a second company you did not pick for that request. Keeping the fallback local means a failure can only move your data closer, never further away.

A hosted model is still one setting away: make it your default (`llm.default`) or pick it for one run with `-p <provider>`. Both are explicit choices.

## Prior requests

- Concepts review, 2026-12 (model setup, [#426](https://github.com/brokspace/brok/issues/426)).
