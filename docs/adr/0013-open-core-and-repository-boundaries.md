# 0013. Open core and repository boundaries

- **Status**: Accepted
- **Date**: 2026-11-22

## Context

Trust requires that the rules behind "Hub Policy Passed" can be read and reproduced. Commercial sustainability requires a place for organization-specific features.

## Decision

Public: `brok`, `brok-sdk`, the `shard.json` schema, templates, `brok-shard-check` and its baseline ruleset, the CI action, the Hub public API and client, and the Hub frontend, migrations, RLS policies and Edge Functions. Private: enterprise modules (SSO/SCIM, organization policy, audit export, private registries and mirrors, air-gapped deployment), internal operations tooling, production topology, and anything holding secrets or personal data. Secrets are never in Git, in any repository.

Enterprise modules consume **stable public contracts** (the SDK, the provider contract, the policy and result schemas) and never fork the core. A contract change that an enterprise module needs is made in the public repository first.

Repositories are created when ownership, cadence or lifecycle demands it, smallest set first: start `shard-hub` and `brok-shard-check` as public repositories (different release cadences, own CI and secrets); keep the GitHub Action as a directory of `brok-shard-check` until it needs its own versioned releases; create the private repositories only when the first enterprise or operations code exists.

Licensing stays `MIT OR Apache-2.0` for Rust code and for the new public repositories unless a maintainer and legal review decide otherwise. Update 2026-12-11: the maintainer decided on `MIT` only for `brok`, `brok-agent`, `brok-api-watch`, `brok-shard-check`, `brok-sdk` and `website` (releases up to v0.26.0 of `brok` remain available under `MIT OR Apache-2.0`). The Brokspace name and logo are governed by a separate policy, so a fork may use the code but not impersonate an official publisher.

This is technical guidance, not legal advice.

## Consequences

- See the license audit and the repository plan in [the Phase 0 report](../hub/phase-0.md).
- Contributions are accepted under the project license with no CLA or sign-off (inbound = outbound, see the organization `CONTRIBUTING.md`). Revisit before accepting outside contributions to a private commercial module: that needs its own terms.
- The name and logo policy is public in the organization `TRADEMARKS.md`.
