# 0036. Enterprise boundary: a list of public contracts, a deprecation policy and a sample consumer

- **Status**: Accepted (takes effect when the pull request that carries it is merged; an agent wrote it, so the maintainer's review of that pull request is what accepts it; the numbers in the policy are a proposal for the maintainer to change)
- **Date**: 2026-12-10
- Issue: brokspace/brok#100 (epic brokspace/brok#101). Applies [0013](0013-open-core-and-repository-boundaries.md).

## Context

ADR 0013 says enterprise modules consume stable public contracts and never fork the core, but it does not say which
contracts, what "stable" means, or how a module can know it is not using an internal. The issue asks for the extension
points and versioned contracts to be documented, for a deprecation policy, and for a sample module that consumes only
public contracts in CI. It also says to decide after Phase 3: this changes no behavior and adds no private code, so it
only writes down what the shipped parts already do.

## Decision

1. [`docs/enterprise-boundary.md`](../enterprise-boundary.md) is the list. Anything not in it is internal.
2. The policy: additive changes any time; a breaking change needs a new version marker and the old one is kept for two
   minor releases and 90 days, whichever is longer, unless it is a security problem; deprecations are announced in the
   CHANGELOG; a reader ignores what it does not know and refuses a version it does not know.
3. No plugin loading is added to the brok process. A private module is a separate program using the command line, the
   documented files and the bus, which keeps a module's failures and licenses out of brok and keeps the surface small.
4. `crates/brok-cli/tests/enterprise_contract.rs` is the sample consumer, run by CI with the other tests: it starts the
   binary, reads only documented outputs, tolerates unknown fields and imports no brok crate.

## Consequences

- The sample covers `usage --json` and `shard verify --json`, not every row of the table. Rows are added to the test when
  a module needs them; the table says which are contracts either way.
- Two minor releases and 90 days is a choice, not a measurement of how fast any consumer updates. Change it here.
- A contract that is in the table but has no schema file (the `--json` outputs) is only as precise as its documentation.
  Publishing JSON Schemas for them is the next step if a consumer needs one.
