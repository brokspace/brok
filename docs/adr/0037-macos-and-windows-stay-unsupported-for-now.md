# 0037. macOS and Windows: no shard sandbox yet, and what a future one must prove

- **Status**: Accepted (takes effect when the pull request that carries it is merged; an agent wrote it, so the maintainer's review of that pull request is what accepts it)
- **Date**: 2026-12-10
- Issue: brokspace/brok#97 (umbrella). Extends [0004](0004-advisory-filesystem-and-network-sandbox.md) and [0030](0030-landlock-for-shard-permissions.md). Changes no behavior.

## Context

Issue #97 asks to evaluate Seatbelt or the App Sandbox on macOS and AppContainer or Job Objects on Windows, and says a
permission is `enforced` only with a platform-specific test. Landlock (0030) covers Linux. `shards.lock` records
declared and enforced per Hub install (0033), an update that asks for more needs renewed consent (0033), and the
words `enforced`, `partially enforced`, `not enforced` and `unsupported` are in use (0030).

This evaluation was made **from the platforms' documentation and design, not by running experiments on a Mac or a
Windows machine**. It is a reason to keep the status `unsupported`, not a measured result.

## Decision

macOS and Windows keep the status `unsupported (<system>)`. Declared permissions there are shown for consent and not
enforced, and no document may call them a sandbox. What was found:

| System | Mechanism | What it could do | Why it is not shipped |
|---|---|---|---|
| macOS | Seatbelt profiles (`sandbox-exec`) | Limit file reads and writes, network, process execution per process, inherited by children | `sandbox-exec` is deprecated by Apple and its profile language is not a documented, stable interface: a feature built on it can break with a macOS update. |
| macOS | App Sandbox | Entitlement based sandbox | Needs entitlements embedded in a code-signed executable of the app itself. brok cannot sign or re-sign a shard binary it installs. |
| Windows | AppContainer | Deny-by-default files and network for a process | Needs a profile per shard, an ACL grant on every path it may use, and a loopback exemption for the local bus (AppContainers cannot reach `localhost` by default). All of it is machine wide state that brok would have to create and clean up. |
| Windows | Job Objects | Kill-on-close, process count, CPU and memory limits | They limit **resources**, not files or network. They belong to #96 (resource limits), and would not change a permission's status. |

A sandbox for either system is accepted when all of these hold, which is the issue's rule applied:

1. It is off by default (`runtime.shard_sandbox: off`), like Linux.
2. A test running on that system's CI runner shows a shard failing to read, write or connect outside its grant, as
   `crates/brok-shard/tests/sandbox.rs` does for Landlock.
3. It reports `enforced`, `partially enforced` or `not enforced (<why>)` with the existing words, per permission, and
   `partially enforced` whenever a class of access (UDP, local sockets) is not limited.
4. `shards.lock` records the status it had when installed, as now.

## Consequences

- Users on macOS and Windows rely on consent at install, the scrubbed environment, topic ACLs and the checker's evidence
  (the Hub verdict), as before. `brok shard info` says `unsupported (macos)` or `unsupported (windows)`.
- Status words are covered by the unit tests of `os_sandbox` (no system but Linux with Landlock gets `enforced`); the
  per-platform integration test of the acceptance criteria exists for Linux only, because there is nothing else to test.
- Revisit when Apple documents a supported way to sandbox a child process, or when a Windows design that does not need
  per-shard machine state is chosen.
