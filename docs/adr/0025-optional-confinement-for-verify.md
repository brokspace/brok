# 0025. Optional OS confinement for `brok verify`: write limits with Landlock on Linux

- **Status**: Proposed
- **Date**: 2026-12-07
- Issue: brokspace/brok#422 (related: brokspace/brok#6, brokspace/brok#97)

## Context

brokspace/brok#422 asks for optional, opt-in OS confinement of verify commands and skill scripts, reusing the
brok-shard confinement layer and reporting what is really enforced. Reading the source:

- **There is no OS confinement layer to reuse yet.** brok-shard enforces a scrubbed environment, the bus topics and
  the working directory. File system and network permissions are declared, not enforced
  ([0004](0004-advisory-filesystem-and-network-sandbox.md)); Landlock for shards (brokspace/brok#6) and the
  per-permission status (brokspace/brok#97) are not built.
- **`brok verify` starts each step with the user's environment and permissions**
  (`crates/brok-core/src/verify/run.rs`). Approval is consent, not a sandbox
  ([0019](0019-validation-profiles-and-approval.md)).
- **brok runs no skill script.** `brok skill run` sends a skill's instructions to a model that has no tools
  ([0022](0022-orchestration-boundary.md)). Scripts in a skill folder are run by the coding agent the skill was
  exported to, with that agent's permissions. brok starts no process it could confine.
- **Landlock** is the unprivileged Linux mechanism: a process restricts itself and everything it starts, and cannot
  take it back. It needs kernel 5.13 or newer with Landlock enabled. ABI 1 limits reading, writing and running files
  under chosen folders; ABI 3 (6.2) adds truncation; ABI 4 (6.7) adds TCP connect and bind. It is an allow list: it
  cannot take one folder out of an allowed tree.

This record chooses a mechanism, adds a dependency and changes what a security claim of brok can say, so nothing is
implemented until it is accepted.

## Decision

1. **Opt-in, off by default.** `brok verify --confine`, or `confine` on a profile in `brok.yml`
   (`validation.profiles.<name>.confine`). A repository can only ask for confinement or list extra writable folders;
   both are part of the profile that is hashed, listed and approved under ADR 0019, so adding a folder asks again.
   Approval itself does not change.
2. **First version: limit writes only.** A confined step, and every process it starts, may write only to the
   workspace, a temporary folder created for the run (set as `TMPDIR`), `/dev`, the user cache folder
   (`XDG_CACHE_HOME` or `~/.cache`), and the folders listed in `confine.write`. Reading and running files stay
   unrestricted. Folders such as `~/.cargo` or `~/.npm` that a toolchain writes to are listed by the profile; brok
   never adds a folder that holds programs on `PATH`.
3. **Linux only, with the `landlock` crate** (a Linux-only dependency). brok starts a hidden subcommand of itself
   that restricts its own process and then replaces itself with the step's program. No `unsafe` code, no external
   tool. The code lives in brok-shard, where brokspace/brok#6 can reuse it.
4. **Honest status**, in the text output and in `brok verify --json`, per kind of access, with the words of
   brokspace/brok#97:
   - `enforced`: the kernel applied this limit to the step.
   - `not_enforced`: brok does not limit this. In the first version that is reading and the network, on every
     platform.
   - `unsupported`: this platform or kernel cannot: macOS, Windows and Linux without Landlock.

   Below ABI 3 a confined process can still truncate files outside the allowed folders, so `write` is reported as
   `not_enforced` there.
5. **Best effort by default.** When the limit cannot be applied, the steps run and the output says `unsupported`.
   `--require-confinement` does not run a step unless `write` is `enforced`, and the result is `incomplete` (exit 3).
6. **Skill scripts are left out** until brok runs them. The documentation says that a coding agent runs them with its
   own permissions.
7. **A test per claim.** `write: enforced` is reported only where a CI test shows a step failing to write outside the
   allowed folders. The documentation calls this a write limit, never a sandbox.

## What it would not protect against

The documentation has to say all of this next to the option:

- Reading anything the user can read, including SSH keys, tokens and other repositories, and sending it over the
  network. The environment, with any key in it, is passed on as today.
- A command that deliberately gets out: it can still talk to local sockets. Through the session D-Bus it can ask
  systemd to start an unconfined process, and the Docker socket is as good as root. Keyrings and SSH or GPG agents are
  reachable the same way.
- Damage inside the workspace, which is writable: source files, `.git` (a hook planted there runs later without any
  limit) and the cache folder shared with other projects.
- Changes that Landlock does not cover, such as permissions, owners, extended attributes and timestamps of files the
  user owns.

It is a guard against a check that writes where it should not by mistake, or by a careless dependency script. It is
not a way to run code you do not trust.

## Consequences

- A new Linux-only dependency, `landlock` (MIT or Apache-2.0), and one hidden subcommand.
- Programs that need to gain privileges (`sudo`, other setuid programs) fail in a confined step, because Landlock
  requires `no_new_privs`.
- Toolchains need their cache folders listed; a missing one shows as "permission denied" in the step output.
- An older brok that meets `confine` stops with its unknown-field error, as for `validation`.
- ADR 0004 and shard permissions do not change. brokspace/brok#6 needs its own record.

## Alternatives

- **Limit reads as well.** It would protect secrets from a step, but Landlock needs every readable folder listed
  (system libraries, toolchains, caches), which differs per machine and language, and the open network and sockets
  above would remain.
- **Limit TCP too** (`network: false`, ABI 4). Easy to add later; it does not cover UDP, DNS over UDP or local
  sockets, so it would be easy to read as more than it is.
- **Also scrub the environment** with the allow list shards get. It is the one enforced layer that exists today and
  works on every platform, but it breaks checks that rely on their variables, and it protects no file.
- **bubblewrap or containers.** Stronger isolation, but an external program that may be missing, needs user
  namespaces that some distributions restrict, and has no equivalent on macOS or Windows.
- **A general `brok confine -- <command>` wrapper**, which a user or a coding agent could put in front of a skill
  script. Possible on top of this decision; it is not part of it.
- **macOS `sandbox-exec` and Windows AppContainer.** `sandbox-exec` is deprecated and AppContainer needs the program
  prepared for it; both report `unsupported` until evaluated under brokspace/brok#97.

## Open questions for the maintainer

1. Is the `landlock` dependency acceptable?
2. Writes only first, or reads or TCP in the same step?
3. Best effort by default, or refuse to run when a profile asks for confinement that cannot be applied?
4. Drop skill scripts from brokspace/brok#422, or ask for the wrapper command?
