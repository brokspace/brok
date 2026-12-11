# 0025. Confining `brok verify`: a WebAssembly sandbox everywhere, a Landlock write limit on Linux

- **Status**: Accepted
- **Date**: 2026-12-07
- Issue: brokspace/brok#422 (related: brokspace/brok#6, brokspace/brok#97)

The first version of this record (Proposed, the same day) had the Landlock limit only. The maintainer asked for
WebAssembly (WASI) instead; since WebAssembly cannot confine a native program such as `cargo` or `npm`, both were
chosen, each for what it can do.

## Context

brokspace/brok#422 asks for optional, opt-in confinement of verify commands and skill scripts, reporting what is
really enforced.

- **`brok verify` starts each step with the user's environment and permissions**. Approval is consent, not a sandbox
  ([0019](0019-validation-profiles-and-approval.md)).
- **There was no confinement layer to reuse.** Shard file system and network permissions are declared, not enforced
  ([0004](0004-advisory-filesystem-and-network-sandbox.md)).
- **brok runs no skill script.** `brok skill run` sends a skill's instructions to a model that has no tools
  ([0022](0022-orchestration-boundary.md)). Scripts in a skill folder are run by the coding agent the skill was
  exported to, with that agent's permissions.
- **WebAssembly** runs a module compiled for it inside a runtime that gives it only what the host hands over: with
  WASI, a list of folders. It works the same on Linux, macOS and Windows, and does nothing for native programs.
- **Landlock** is the unprivileged Linux mechanism for native programs: a process restricts itself and everything it
  starts, and cannot take it back. It is an allow list. ABI 3 (Linux 6.2) is the first that covers all writing,
  truncation included.

## Decision

1. **Two mechanisms.** A step whose `command` ends in `.wasm` is a WASI module and runs in Wasmtime. Every other step
   is a native program, which `--confine` or `confine` in the profile limits with Landlock on Linux.
2. **Opt-in for native programs, off by default.** `brok verify --confine`, or `validation.profiles.<name>.confine`
   in `brok.yml` (`confine: {}`, or `confine: {write: [...]}`). A repository can only ask for confinement or list
   extra writable folders. Both are part of the profile that is hashed, listed and approved under ADR 0019, so adding
   a folder asks again; a profile without `confine` keeps its old hash. The flags only tighten and are not approved.
3. **Native programs: writes only.** A limited step, and every process it starts, may write only to the workspace, a
   temporary folder made for the run (set as `TMPDIR`, removed after it), `/dev`, the user cache folder
   (`XDG_CACHE_HOME` or `~/.cache`, created if missing) and the folders in `confine.write`. Reading, running files and
   the network stay unlimited, and the environment is passed on as before. brok never adds a folder such as `~/.cargo`
   by itself.
4. **Modules: always sandboxed**, with or without `--confine`, since they cannot run outside the runtime. A module can
   read and write exactly these folders, and nothing else on the machine:

   | In the module | On the machine |
   |---|---|
   | `.` (relative paths) | the workspace, `.brokspace/` and `.git` included |
   | `/brok-tmp` (`TMPDIR`) | the temporary folder of the run, shared with the other steps |
   | `/brok-cache` (`XDG_CACHE_HOME`) | `<user cache folder>/brokspace/wasm/<id of the workspace>` |
   | `/brok-write/<n>` | the n-th folder of `confine.write`, counted from 0 |

   Reading cannot be narrower than writing: the runtime needs to read a folder to create a file in it. For that reason
   a module gets its own part of the cache folder, not the whole of it with other programs' data, and no `/dev`.
   There is no network (WASI preview 1 has no way to open a connection, and brok adds none), no other program, no
   standard input, and none of the user's environment: only the two variables above, so that no key or token reaches a
   module that did not need it. Clocks and random numbers are available. Arguments are the step's `args`.
5. **What counts as a module.** The extension of `command`, in any case. The file is relative to the workspace (or
   absolute) and is never looked up on `PATH`, and brok never starts it as a native program, not even where the
   system could. Only WASI preview 1 command modules (`wasm32-wasip1`) are run; a component, another file or a module
   that imports anything else is `unavailable`.
6. **The module's contents are not part of the approval**, as a script's are not (ADR 0019): the command line is. A
   module that changed after the approval still has no more than the folders above.
7. **Resource limits.** The step's `timeout_secs`, compilation included: the module runs in a child `brok` process,
   which is ended like any step, also when it waits inside the runtime. At most 1 GiB of memory, one linear memory,
   and a module file of at most 128 MiB. There is no limit on disk space.
8. **Paths and links.** The runtime resolves every path inside the folder it started from: `..` and links that lead
   out of it are refused, and a module cannot create an absolute link. (A module built with the WASI C library takes
   an absolute path that names none of the folders above as one inside the workspace.) A folder of `confine.write`
   must be absolute or start with `~/` (a path relative to the workspace could be a link in the repository that leads
   anywhere), is resolved when the run starts, is shown with where it leads, and is not added when it does not exist
   or lies inside the workspace.
9. **Honest status**, per step, in the text output and in `brok verify --json` (`steps[].confinement`), with the words
   of brokspace/brok#97:

   | | `mechanism` | `write` | `read` | `network` |
   |---|---|---|---|---|
   | Module, any platform | `wasi` | `enforced` | `enforced` | `enforced` |
   | Native, Linux with Landlock ABI 3 or newer | `landlock` | `enforced` | `not_enforced` | `not_enforced` |
   | Native: older kernel, no Landlock, macOS, Windows | none | `unsupported` | `not_enforced` | `not_enforced` |
   | Module, brok built without the `wasm` feature | none | `unsupported` | `unsupported` | `unsupported` |

   Below ABI 3 nothing is applied: a limit that lets files be truncated is not reported as one, and ABI 1 would also
   break moving files between folders.
10. **Best effort by default.** When a native command cannot be limited it runs and the output says `unsupported`.
    `--require-confinement` does not run it, and the result is `incomplete` (exit 3) even if the step is optional.
    A module that cannot be sandboxed never runs. When a limit that should work fails to apply, the step is
    `unavailable`, not run without it.
11. **Skill scripts are left out** until brok runs them. A coding agent runs them with its own permissions.
12. **A test per claim.** `enforced` is reported only where a test in CI shows the access failing:
    `crates/brok-cli/tests/confine.rs`.

## How it is built

- brok starts a confined step as `brok __step`, which limits its own process and then becomes the program, or runs
  the module. The hidden subcommand refuses to run unless brok set it up, so that a rule allowing `brok` commands does
  not allow any program with them; it is not a security boundary. No `unsafe` code and no external tool.
- The code is in `brok-shard` (`confine`), where brokspace/brok#6 can reuse the Landlock part.
- Wasmtime sits behind the `wasm` cargo feature, which is on by default
  ([0002](0002-native-backends-behind-cargo-features.md)): it needs a C compiler. The `landlock` crate is a
  Linux-only dependency of every build.
- Wasmtime and wasmtime-wasi come from the 36 line, which has long-term support and builds with brok's minimum Rust
  version. Its patch releases carry the security fixes and have to be taken. Wasmtime is used directly, not through
  Extism, which adds a plugin protocol brok has no use for.

## What it does not protect against

The documentation says all of this next to the option.

For native commands:

- Reading anything the user can read, including SSH keys, tokens and other repositories, and sending it over the
  network. The environment, with any key in it, is passed on.
- A command that deliberately gets out: it can still talk to local sockets. Through the session D-Bus it can ask
  systemd to start an unconfined process, and the Docker socket is as good as root. Keyrings and SSH or GPG agents are
  reachable the same way.
- Changes that Landlock does not cover, such as permissions, owners, extended attributes and timestamps of files the
  user owns.

For both:

- Damage inside the workspace, which is writable: source files, scripts that a later step runs without limits, and
  `.git` (a hook planted there runs later with the user's permissions). The same goes for what is left in a cache
  folder.
- A hard link in a writable folder is the same file as the one it was linked from (some package managers make them):
  writing one changes both.
- Filling the disk.

For modules, the sandbox is the runtime: a bug in Wasmtime could break it. A module can read everything in the
workspace, secrets in it too, and print them to the step's output.

The write limit is a guard against a check that writes where it should not by mistake, or by a careless dependency
script. It is not a way to run native code you do not trust.

## Consequences

- New dependencies: `landlock` (MIT or Apache-2.0); `wasmtime`, `wasmtime-wasi` and Cranelift (Apache-2.0 with LLVM
  exception). They make the binary and the build noticeably larger.
- Programs that need to gain privileges (`sudo`, other setuid programs) fail in a limited step, because Landlock
  requires `no_new_privs`.
- Toolchains need their folders listed; a missing one shows as "permission denied" in the step output. Tools that
  write to `/tmp` instead of `TMPDIR` fail too.
- A module is compiled on every run.
- An older brok that meets `confine` stops with its unknown-field error, as for `validation`. It would start a `.wasm`
  command as a program.
- ADR 0004 and shard permissions do not change. brokspace/brok#6 has its own record, [0030](0030-landlock-for-shard-permissions.md).

## Alternatives

- **Only WebAssembly.** It cannot confine the native tools nearly every check uses.
- **Only Landlock.** Nothing on macOS or Windows.
- **Extism** instead of Wasmtime: a plugin framework on top of it; a check is a program, not a plugin.
- **Limit reads of native commands as well.** Landlock needs every readable folder listed (system libraries,
  toolchains, caches), which differs per machine and language, and the open network and sockets would remain.
- **Limit TCP too** (ABI 4). Easy to add later; it does not cover UDP or local sockets.
- **bubblewrap or containers.** Stronger isolation, but an external program that may be missing, needs user
  namespaces that some distributions restrict, and has no equivalent on macOS or Windows.
- **A general `brok confine -- <command>` wrapper** for skill scripts. Possible on top of this; not part of it.
- **macOS `sandbox-exec` and Windows AppContainer.** `sandbox-exec` is deprecated and AppContainer needs the program
  prepared for it; both stay `unsupported` until evaluated under brokspace/brok#97.
