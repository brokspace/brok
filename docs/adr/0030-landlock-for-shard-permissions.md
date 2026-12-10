# 0030. Landlock enforces shard file system permissions on Linux, opt in, with an honest status

- **Status**: Accepted
- **Date**: 2026-12-10
- Issue: brokspace/brok#6 (umbrella: brokspace/brok#97). Extends [0004](0004-advisory-filesystem-and-network-sandbox.md)
  where the user turns it on; builds on [0025](0025-optional-confinement-for-verify.md).

## Context

ADR 0004 left the file system and network permissions in `shard.json` declared, shown and exported, but not
enforced. ADR 0025 added the `landlock` crate and a way to limit a process without `unsafe` code: brok starts
itself (`brok __step`), the copy limits itself, and then becomes the program. Landlock is an allow list that a
process puts on itself and everything it starts, and cannot lift. ABI 1 (Linux 5.13) handles reading, running and
most writing; ABI 2 adds moving files between folders; ABI 3 (6.2) adds truncation; ABI 4 (6.7) adds TCP `bind` and
`connect`. Nothing in Landlock limits UDP, raw sockets or connections to Unix sockets by path in these ABIs.

Shards range from a native program with a few folders (brok-obsidian, brok-api-watch) to brok-agent, which reads the
whole workspace, uses the network and starts agent CLIs that need files of their own.

## Decision

1. **Opt in, off by default.** `runtime.shard_sandbox: off | auto | strict` in `brok.yml`, and `shards.<name>.sandbox`
   to override it for one shard. The default is `off`: the permissions stay declared, as in 0004, because a new
   default must not change what existing users see, and because the first-party shards have not all been measured
   under enforcement (brok-agent starts agent CLIs that need files its manifest does not declare). The key is not
   `shards.sandbox`, since `shards:` is a map of shard names. A later release may make `auto` the default once the
   shards that ship with brok run under it; that needs its own change and an entry in the changelog.
2. **`auto`** enforces what the system can and starts the shard anyway where it cannot, with one warning from
   `brok start` (not one per shard). **`strict`** does not start a shard whose declared file system permissions cannot
   be enforced (needs ABI 3), or whose `network: false` cannot be limited (needs ABI 4), and says why in the log. A
   limit that should work and fails to apply (the policy is applied in the child) is never ignored: the shard is not
   started, in `auto` too, and it is not restarted in a loop.
3. **How.** The supervisor starts `brok __shard <report> <policy> <program> <args>` with a guard variable; the
   helper creates the report file, applies the ruleset to itself with the highest of ABI 1 to 4 the kernel has (best
   effort: a right the kernel lacks is dropped), and `exec`s the shard. No `unsafe`. The policy is built in the
   parent from the manifest and the system, as plain data, so it is unit tested without a kernel.
4. **What a shard may do.**
   - Read and run: its installed folder, the system (`/usr`, `/lib*`, `/bin`, `/sbin`, `/nix/store`), the program
     that runs it (its `runtime`) with its folder and, when the folder is `bin` or `sbin`, its installation, but never
     a folder at or just under the user's home; the programs named in `process`.
   - Read only: a short list of files in `/etc` (certificates, name resolution, the dynamic loader, time zones,
     users and groups), a few devices, `/proc/<own pid>`, CPU and cgroup information, and the files that
     `SSL_CERT_FILE` and `SSL_CERT_DIR` name.
   - Read, not run: `filesystem.read` paths. Read and write, not run: `filesystem.write` paths (writing implies
     reading: a store that cannot be read back is not useful), `/dev/null`, a temporary folder of its own
     (`<state>/run/shard-tmp/<name>`, made by brok and set as `TMPDIR`), and the bus socket.
   - Everything else is denied, including the home, `/etc` as a whole, `/var`, `/opt`, other shards, the workspace
     state with the operator token, and the rest of the workspace.
5. **Paths.** Declared paths are relative to the workspace and resolved with links followed when the shard starts. One
   that leads out of the workspace is not granted and is logged (a repository could hold a link to `~/.ssh` under a
   declared name). A write path that does not exist is created, after its nearest existing parent is checked to be
   inside the workspace; a read path that does not exist is left out. Paths created later are not granted.
6. **Network.** `network: false` denies TCP `bind` and `connect` with ABI 4; `network: true` leaves the network alone.
   brok never calls the network `enforced`: with ABI 4 it is `partially enforced`, since UDP, raw sockets and Unix
   sockets are not covered, and without ABI 4 it is `not enforced`. Landlock's later ABIs (ioctl on devices, abstract
   Unix sockets, signals) are not used: brok uses only the rights it has tested, which keeps what runtimes such as
   Python and Java do with terminals and devices working.
7. **`process` is not enforced.** Landlock cannot limit programs by name. The listed programs are granted to run and
   read where they are found, and they and everything else a shard starts keep the shard's limits.
8. **Honest status**, per shard, from `os_sandbox::assess` and nowhere else: `enforced` (files enforced and the manifest
   grants network), `partially enforced` (older kernel, or `network: false` limited for TCP only),
   `not enforced (<why>)` (off, kernel older than 5.13, Landlock not enabled) and `unsupported (macOS, Windows)`; per
   permission `files`, `network` and `process`. It is shown in `brok shard info`, in the approval text of
   `brok shard install` and `brok trust`, in the `started` event of the activity log, and (only where the sandbox is on, so
   other output is unchanged) in `brok status` (`--json` has `sandbox` per shard) and `brok doctor`.
9. **A test per claim.** `crates/brok-shard/tests/sandbox.rs` starts real processes under the ruleset and shows reads,
   writes, truncation, removal, execution and TCP outside the grant failing with "permission denied", and the same
   operations inside it working. Tests that need Landlock are skipped with a message where the kernel has none, and
   fail on a GitHub Linux runner, which has it. The words for each kernel and the policy are unit tested without one.
10. **Other systems.** macOS and Windows compile the same code, report `unsupported`, and start shards as before (`auto`)
    or not at all (`strict`). Seatbelt and AppContainer are evaluated under brokspace/brok#97.

## What it does not protect against

Written next to the option in `docs/shards.md#os-sandbox-linux`: programs listed in `process` and what they need
(agent CLIs that read files outside the manifest fail under enforcement), UDP, raw sockets and Unix sockets (the
session D-Bus, the Docker socket and SSH agents are reachable), what the user hands the shard (token, secrets), hard
links, permission bits and owners, resource use, and a kernel bug. `no_new_privs` makes setuid programs fail.

## Consequences

- No behaviour change for anyone who does not set `runtime.shard_sandbox`. An older brok refuses the new key.
- A shard that reads or writes a path its manifest does not name will fail under enforcement with "permission
  denied": the fix is in the manifest, which is part of what `brok trust` fingerprints, or `sandbox: off` for that shard.
- `shards.lock` recording declared and enforced, scrubbing and renewed consent on a wider manifest, and the other
  platforms stay with brokspace/brok#97.

## Alternatives

- **`pre_exec` in the supervisor.** One process less, but needs `unsafe`, which the workspace denies; the helper
  is the pattern ADR 0025 already uses.
- **On by default.** Stronger, but breaks shards that start programs needing undeclared files and changes what users see.
- **Exempt shards that declare `process`.** Keeps brok-agent working, but a manifest could then opt out of the
  sandbox by listing a program. Left to the user with `sandbox: off`, in view in the status.
- **Grant `/etc` and `/opt` whole.** Simpler, and exposes configuration and credentials of the machine.
- **seccomp for the network.** Covers UDP, but filtering by address is not possible and it needs `unsafe` or a helper
  program; not part of this.
