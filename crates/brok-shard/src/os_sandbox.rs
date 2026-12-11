//! What the operating system enforces of a shard's permissions
//! ([ADR 0030](https://github.com/brokspace/brok/blob/staging/docs/adr/0030-landlock-for-shard-permissions.md)).
//!
//! On Linux a shard can be started with a [Landlock](https://landlock.io)
//! ruleset: it may read and write only what its `shard.json` declares, plus
//! what any program needs to run, and (with Landlock ABI 4) it may not open TCP
//! connections unless `network` is `true`. Nothing else is enforced by the
//! system: topics and the environment are enforced by brok as before, and what
//! `process` lists is not enforced at all. [`Status`] says which is which, and
//! the text it produces is the only place that may say "enforced".
//!
//! brok does not use `unsafe` code, so the ruleset is not applied between
//! `fork` and `exec`. The shard is started through brok itself
//! (`brok __shard`, [`main`]), which limits its own process and then becomes
//! the shard, as `brok verify` does for a confined step (ADR 0025). The limit
//! is inherited by everything the shard starts and cannot be lifted.
//!
//! Where it cannot work (older kernel, Landlock off, macOS, Windows) the
//! outcome depends on the mode ([`ShardSandbox`]): `auto` starts the shard as
//! before and says so once; `strict` does not start it.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use brok_core::resources::ShardSandbox;
use brok_core::workspace::dunce_canonicalize;
use brok_sdk::ShardManifest;
use serde::{Deserialize, Serialize};

use crate::launch::{Launch, find_on_path};

/// The hidden argument that makes brok start a shard in its sandbox.
pub const COMMAND: &str = "__shard";
/// Set by brok for [`COMMAND`] only, to the path of its report, so that the
/// command is not a way to run a program by writing `brok` in front of it.
pub const GUARD: &str = "BROK_SHARD_SANDBOX";

/// Folders every program needs to run, read-only: system libraries, the
/// dynamic loader, and the runtimes the distribution installs. Not `/etc`,
/// `/home`, `/var`, `/opt` or `/root`.
#[cfg(target_os = "linux")]
const SYSTEM_EXEC: &[&str] =
    &["/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/nix/store", "/run/current-system/sw"];

/// The few files of `/etc` that name resolution, certificates, the dynamic
/// loader and time zones read, and a little of `/proc` and `/sys` that
/// runtimes read to size themselves. Read-only.
#[cfg(target_os = "linux")]
const SYSTEM_READ: &[&str] = &[
    "/etc/ssl",
    "/etc/pki",
    "/etc/ca-certificates",
    "/etc/resolv.conf",
    "/etc/hosts",
    "/etc/host.conf",
    "/etc/nsswitch.conf",
    "/etc/gai.conf",
    "/etc/services",
    "/etc/protocols",
    "/etc/localtime",
    "/etc/timezone",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/ld.so.preload",
    "/etc/passwd",
    "/etc/group",
    "/etc/os-release",
    "/etc/alternatives",
    "/dev/urandom",
    "/dev/random",
    "/dev/zero",
    "/proc/cpuinfo",
    "/proc/meminfo",
    "/sys/devices/system/cpu",
    "/sys/fs/cgroup",
];

/// Written by every program: the bit bucket.
#[cfg(target_os = "linux")]
const SYSTEM_WRITE: &[&str] = &["/dev/null"];

#[cfg(not(target_os = "linux"))]
const SYSTEM_EXEC: &[&str] = &[];
#[cfg(not(target_os = "linux"))]
const SYSTEM_READ: &[&str] = &[];
#[cfg(not(target_os = "linux"))]
const SYSTEM_WRITE: &[&str] = &[];

/// What this system can enforce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Support {
    /// Linux with Landlock: the highest ABI brok uses that the kernel has
    /// (1 to 4). ABI 3 limits all file writing and ABI 4 adds TCP.
    Landlock {
        /// 1 (Linux 5.13) to 4 (Linux 6.7).
        abi: u8,
    },
    /// Linux without a usable Landlock.
    Missing {
        /// Why, for the user.
        reason: String,
    },
    /// Not Linux.
    Unsupported {
        /// The system, as a person names it.
        os: &'static str,
    },
}

impl Support {
    /// What the running system supports.
    pub fn detect() -> Self {
        detect()
    }

    /// The Landlock ABI, when there is one.
    pub fn abi(&self) -> Option<u8> {
        match self {
            Self::Landlock { abi } => Some(*abi),
            _ => None,
        }
    }
}

#[cfg(target_os = "linux")]
fn detect() -> Support {
    match linux::abi() {
        0 => Support::Missing { reason: missing_reason() },
        abi => Support::Landlock { abi },
    }
}

#[cfg(not(target_os = "linux"))]
fn detect() -> Support {
    let os = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        other => other,
    };
    Support::Unsupported { os: if os.is_empty() { "this system" } else { os } }
}

/// Why Landlock is not there, from the kernel's own words.
#[cfg(target_os = "linux")]
fn missing_reason() -> String {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let release = release.trim();
    let mut parts = release.split(|c: char| !c.is_ascii_digit());
    let (major, minor) =
        (parts.next().and_then(|n| n.parse::<u32>().ok()), parts.next().and_then(|n| n.parse::<u32>().ok()));
    match (major, minor) {
        (Some(major), Some(minor)) if (major, minor) < (5, 13) => {
            format!("kernel {release} is older than 5.13, the first with Landlock")
        }
        _ => "Landlock is not enabled on this kernel (it is not in the active security modules: add `landlock` to the `lsm=` boot parameter)".to_owned(),
    }
}

/// How well one permission is enforced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// The system enforces it, and a test shows access failing.
    Enforced,
    /// The system enforces a part of it; the notes say which.
    Partial,
    /// Nothing enforces it.
    NotEnforced,
    /// This system cannot enforce it.
    Unsupported,
    /// Granted by the manifest: there is nothing to enforce.
    Allowed,
}

impl Level {
    /// The word for a person.
    pub const fn words(self) -> &'static str {
        match self {
            Self::Enforced => "enforced",
            Self::Partial => "partially enforced",
            Self::NotEnforced => "not enforced",
            Self::Unsupported => "unsupported",
            Self::Allowed => "allowed",
        }
    }
}

/// What the system enforces of one shard's permissions, honestly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    /// `off`, `auto` or `strict`.
    pub mode: &'static str,
    /// `landlock` when a limit is applied.
    pub mechanism: Option<&'static str>,
    /// The Landlock ABI in use.
    pub abi: Option<u8>,
    /// `filesystem.read` and `filesystem.write`: by path.
    pub files: Level,
    /// `network`: only TCP can be limited.
    pub network: Level,
    /// `process`: never limited by name.
    pub process: Level,
    /// Why not, or what is left out.
    pub reason: Option<String>,
}

impl Status {
    /// One word for the whole shard: `enforced` only when the file system is
    /// and the network is either granted or limited as far as the system can.
    /// Network and programs never make it `enforced` by themselves.
    pub fn overall(&self) -> Level {
        match self.files {
            Level::Unsupported => Level::Unsupported,
            Level::NotEnforced => Level::NotEnforced,
            Level::Enforced if self.network == Level::Allowed => Level::Enforced,
            _ => Level::Partial,
        }
    }

    /// `enforced`, `partially enforced`, `not enforced (why)` or `unsupported (why)`.
    pub fn headline(&self) -> String {
        let words = self.overall().words();
        match (&self.reason, self.overall()) {
            (Some(reason), Level::NotEnforced | Level::Unsupported) => format!("{words} ({reason})"),
            _ => match self.abi {
                Some(abi) => format!("{words} (Landlock ABI {abi})"),
                None => words.to_owned(),
            },
        }
    }

    /// The lines for `brok shard info` and the approval text. They never call
    /// a permission enforced that is not.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![format!("os sandbox:     {}", self.headline())];
        if matches!(self.overall(), Level::NotEnforced | Level::Unsupported) {
            lines
                .push("                 the permissions above are declared and shown for consent, not enforced".into());
            return lines;
        }
        let network = match self.network {
            Level::Allowed => "allowed by the manifest".to_owned(),
            Level::Partial => "TCP connect and bind denied; UDP, raw and local sockets are not limited".to_owned(),
            level => level.words().to_owned(),
        };
        let files = match self.files {
            Level::Enforced => "enforced for reading and writing, by path".to_owned(),
            Level::Partial => "reading enforced; writing partly (an older kernel cannot stop truncating)".to_owned(),
            level => level.words().to_owned(),
        };
        lines.push(format!("  files:         {files}"));
        lines.push(format!("  network:       {network}"));
        lines.push("  programs:      not enforced (what `run programs` lists is declared; programs it starts get the same limits)".into());
        lines
    }
}

/// What the system enforces for `manifest` under `mode`.
pub fn assess(manifest: &ShardManifest, mode: ShardSandbox, support: &Support) -> Status {
    let wants_network = manifest.permissions.network;
    let allowed_or = |level| if wants_network { Level::Allowed } else { level };
    let status = |files, network, reason: Option<String>, abi, mechanism| Status {
        mode: mode.name(),
        mechanism,
        abi,
        files,
        network,
        process: Level::NotEnforced,
        reason,
    };
    if mode == ShardSandbox::Off {
        let reason =
            "off: set runtime.shard_sandbox to auto in brok.yml to enforce them where the system can".to_owned();
        return status(Level::NotEnforced, allowed_or(Level::NotEnforced), Some(reason), None, None);
    }
    match support {
        Support::Unsupported { os } => {
            let reason = format!("{os} has no sandbox in brok yet");
            status(Level::Unsupported, allowed_or(Level::Unsupported), Some(reason), None, None)
        }
        Support::Missing { reason } => {
            status(Level::NotEnforced, allowed_or(Level::NotEnforced), Some(reason.clone()), None, None)
        }
        Support::Landlock { abi } => {
            let files = match abi {
                3.. => Level::Enforced,
                _ => Level::Partial,
            };
            let network = allowed_or(if *abi >= 4 { Level::Partial } else { Level::NotEnforced });
            let reason = (network == Level::NotEnforced)
                .then(|| "TCP limits need Landlock ABI 4 (Linux 6.7): network is declared only".to_owned());
            status(files, network, reason, Some(*abi), Some("landlock"))
        }
    }
}

/// Whether a shard may start in `mode` given what is enforced: `strict` wants
/// every file system permission enforced, and the network limited where it is
/// denied. Anything else starts.
pub fn may_start(mode: ShardSandbox, status: &Status) -> Result<(), String> {
    if mode != ShardSandbox::Strict {
        return Ok(());
    }
    let files_ok = status.files == Level::Enforced;
    let network_ok = matches!(status.network, Level::Allowed | Level::Partial);
    if files_ok && network_ok {
        return Ok(());
    }
    let why = status.reason.clone().unwrap_or_else(|| {
        if files_ok {
            "network limits need Landlock ABI 4 (Linux 6.7)".into()
        } else {
            "file limits need Landlock ABI 3 (Linux 6.2)".into()
        }
    });
    Err(format!("the shard sandbox is `strict` and this system cannot enforce the shard's permissions: {why}"))
}

/// The one warning `auto` gives when it cannot enforce anything here.
pub fn startup_notice(mode: ShardSandbox, support: &Support) -> Option<String> {
    if mode == ShardSandbox::Off {
        return None;
    }
    match support {
        Support::Landlock { abi } if *abi >= 3 => None,
        Support::Landlock { abi } => Some(format!(
            "shard sandbox: this kernel has Landlock ABI {abi}, so file writes are only partly limited (Linux 6.2 limits them fully, 6.7 adds TCP)"
        )),
        Support::Missing { reason } => Some(format!(
            "shard sandbox: shards run with the permissions you have, not limited by the system: {reason}"
        )),
        Support::Unsupported { os } => Some(format!(
            "shard sandbox: {os} has no sandbox in brok yet: shards run with the permissions you have, not limited by the system"
        )),
    }
}

/// What the supervisor needs to start shards in their sandbox.
#[derive(Debug, Clone)]
pub struct Setup {
    /// The mode for this shard.
    pub mode: ShardSandbox,
    /// What the system supports ([`Support::detect`], once per `brok run`).
    pub support: Support,
    /// The program that starts the shard in its sandbox: brok itself.
    pub helper: PathBuf,
    /// Where each shard gets a temporary folder of its own.
    pub scratch_root: PathBuf,
    /// The bus endpoint.
    pub endpoint: String,
}

/// What a shard is allowed once it runs, as absolute paths with links
/// resolved. Everything else on the file system is denied, and so is TCP when
/// `block_tcp` is set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    /// Read and run: the shard's folder, system libraries, its runtime.
    pub exec: Vec<PathBuf>,
    /// Read only.
    pub read: Vec<PathBuf>,
    /// Read and write (and make, remove, rename, truncate), never run.
    pub write: Vec<PathBuf>,
    /// Deny TCP connect and bind (`network: false`).
    pub block_tcp: bool,
}

/// What [`build_policy`] needs to know.
#[derive(Debug)]
pub struct Inputs<'a> {
    /// The shard's manifest.
    pub manifest: &'a ShardManifest,
    /// Where the shard is installed.
    pub shard_dir: &'a Path,
    /// The workspace root: `filesystem` paths are relative to it.
    pub workspace_root: &'a Path,
    /// The bus endpoint (a socket path on Unix).
    pub endpoint: &'a str,
    /// A folder only this shard writes, made if missing; `TMPDIR` points to it.
    pub scratch: &'a Path,
    /// The program that runs the shard, when a runtime does.
    pub runtime: Option<&'a Path>,
    /// The shard's `PATH`, where `process` names are looked up.
    pub path: Option<&'a OsStr>,
    /// More files to read, such as the certificates its environment names.
    pub extra_read: Vec<PathBuf>,
    /// The user's home, so that no folder of it is granted wholesale.
    pub home: Option<PathBuf>,
}

/// The policy for a shard, and what was left out of it and why.
#[derive(Debug, Default)]
pub struct Plan {
    /// What to apply.
    pub policy: Policy,
    /// Declared paths that are not granted: a link that leads out of the
    /// workspace, a path that does not exist.
    pub notes: Vec<String>,
}

/// Builds the policy of a shard from its manifest.
///
/// `filesystem` paths are resolved against the workspace with links resolved
/// and are granted only when they stay inside it: a repository could hold a
/// link to `~/.ssh` under a declared name. A declared write path that does not
/// exist is created (inside the workspace), a read path that does not exist is
/// left out and noted. A write path is also readable.
pub fn build_policy(inputs: &Inputs<'_>) -> Plan {
    let mut plan = Plan::default();
    let permissions = &inputs.manifest.permissions;
    plan.policy.block_tcp = !permissions.network;
    let policy = &mut plan.policy;

    let existing = |list: &[&str]| list.iter().map(PathBuf::from).filter(|p| p.exists()).collect::<Vec<_>>();
    policy.exec.extend(existing(SYSTEM_EXEC));
    policy.read.extend(existing(SYSTEM_READ));
    policy.write.extend(existing(SYSTEM_WRITE));
    policy.read.extend(inputs.extra_read.iter().filter(|p| p.exists()).cloned());

    // The shard's own folder, to run and read; never to write.
    policy.exec.extend(dunce_canonicalize(inputs.shard_dir).ok());
    // Its runtime, and the programs it may start.
    let mut programs: Vec<PathBuf> = inputs.runtime.map(Path::to_path_buf).into_iter().collect();
    programs.extend(
        permissions
            .process
            .iter()
            .filter_map(|name| (!name.contains(['/', '\\'])).then(|| find_on_path(name, inputs.path, false)).flatten()),
    );
    for program in programs {
        policy.exec.extend(program_grants(&program, inputs.home.as_deref()));
    }

    // A folder of its own for temporary files.
    if std::fs::create_dir_all(inputs.scratch).is_ok() {
        policy.write.extend(dunce_canonicalize(inputs.scratch).ok());
    }
    // The bus: connecting to a socket does not need a right before Landlock
    // ABI 9, which brok does not use, but the rule says what the shard may open.
    if cfg!(unix) && Path::new(inputs.endpoint).exists() {
        policy.write.push(PathBuf::from(inputs.endpoint));
    }

    let Ok(root) = dunce_canonicalize(inputs.workspace_root) else {
        plan.notes.push("the workspace root cannot be resolved: no workspace path is granted".into());
        return finish(plan);
    };
    for entry in &permissions.filesystem.read {
        match declared(&root, entry, false) {
            Ok(path) => plan.policy.read.push(path),
            Err(why) => plan.notes.push(format!("read {entry}: {why}")),
        }
    }
    for entry in &permissions.filesystem.write {
        match declared(&root, entry, true) {
            Ok(path) => plan.policy.write.push(path),
            Err(why) => plan.notes.push(format!("write {entry}: {why}")),
        }
    }
    finish(plan)
}

fn finish(mut plan: Plan) -> Plan {
    for list in [&mut plan.policy.exec, &mut plan.policy.read, &mut plan.policy.write] {
        list.sort();
        list.dedup();
    }
    plan
}

/// A declared workspace-relative path, resolved: inside `root` after links, or
/// why not. With `create`, a missing path is made, once its nearest existing
/// parent is known to be inside `root`.
fn declared(root: &Path, entry: &str, create: bool) -> Result<PathBuf, String> {
    let joined = root.join(entry.trim_start_matches("./"));
    if create && !joined.exists() {
        let parent = joined
            .ancestors()
            .find(|ancestor| ancestor.exists())
            .and_then(|ancestor| dunce_canonicalize(ancestor).ok())
            .ok_or("it cannot be created")?;
        if !parent.starts_with(root) {
            return Err("a link leads out of the workspace".into());
        }
        std::fs::create_dir_all(&joined).map_err(|e| format!("it cannot be created: {e}"))?;
    }
    let real = dunce_canonicalize(&joined).map_err(|_| "it does not exist".to_owned())?;
    if real.starts_with(root) { Ok(real) } else { Err("a link leads out of the workspace".into()) }
}

/// What a program that is found on `PATH` needs to run: its folder, and the
/// installation it belongs to (`<prefix>/bin/node` wants `<prefix>/lib`), but
/// never a folder at or just under the home, such as `~/.cargo` or `~/.local`,
/// which hold more than one tool's files.
fn program_grants(program: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let Ok(real) = dunce_canonicalize(program) else { return Vec::new() };
    let mut grants = Vec::new();
    if let Some(folder) = real.parent() {
        grants.push(folder.to_path_buf());
        let is_bin = folder.file_name().is_some_and(|name| name == "bin" || name == "sbin");
        if let Some(prefix) = folder.parent().filter(|_| is_bin) {
            let near_home = home.is_some_and(|home| home.starts_with(prefix) || prefix.parent() == Some(home));
            if prefix.components().count() > 2 && !near_home {
                grants.push(prefix.to_path_buf());
            }
        }
    }
    grants
}

/// The program and arguments that start the shard in its sandbox:
/// `<helper> __shard <report> <policy> <program> <args>`. `report` is where
/// the helper says why it could not start the shard; the caller sets
/// [`GUARD`] to it in the helper's environment.
pub fn wrap(launch: &Launch, helper: &Path, report: &Path, policy: &Policy) -> Launch {
    let json = serde_json::to_string(policy).expect("a policy is plain data");
    let mut args: Vec<OsString> = vec![COMMAND.into(), report.into(), json.into(), launch.program.clone().into()];
    args.extend(launch.args.iter().cloned());
    Launch { program: helper.to_path_buf(), args }
}

/// `brok __shard <report> <policy> <program> <args>`: limits this process and
/// becomes the program. What keeps the shard from starting is written to
/// `<report>`, which is opened before any limit applies.
pub fn main(args: Vec<OsString>) -> ExitCode {
    use std::io::Write as _;
    let mut args = args.into_iter();
    let report = args.next();
    if report.is_none() || std::env::var_os(GUARD) != report {
        eprintln!("`brok {COMMAND}` is how `brok run` starts a shard in its sandbox, not a command to run");
        return ExitCode::from(2);
    }
    let Some(mut report) = report.and_then(|path| std::fs::File::create(path).ok()) else {
        eprintln!("brok: cannot write the report of this shard's sandbox");
        return ExitCode::from(126);
    };
    let reason = start(args);
    let _ = report.write_all(reason.as_bytes());
    ExitCode::from(126)
}

/// Returns only why the shard did not start.
fn start(mut args: impl Iterator<Item = OsString>) -> String {
    let Some(policy) = args.next().and_then(|json| serde_json::from_slice::<Policy>(json.as_encoded_bytes()).ok())
    else {
        return "brok started this shard with a policy it cannot read".into();
    };
    let Some(program) = args.next() else { return "brok started this shard without a program".into() };
    exec(&policy, &program, args)
}

#[cfg(target_os = "linux")]
fn exec(policy: &Policy, program: &OsStr, args: impl Iterator<Item = OsString>) -> String {
    use std::os::unix::process::CommandExt as _;
    if let Err(reason) = linux::restrict(policy) {
        return reason;
    }
    let error = std::process::Command::new(program).args(args).env_remove(GUARD).exec();
    format!("cannot start `{}`: {error}", Path::new(program).display())
}

#[cfg(not(target_os = "linux"))]
fn exec(_: &Policy, _: &OsStr, _: impl Iterator<Item = OsString>) -> String {
    "the shard sandbox needs Linux".into()
}

#[cfg(target_os = "linux")]
mod linux {
    use landlock::{
        ABI, Access, AccessFs, AccessNet, BitFlags, CompatLevel, Compatible as _, PathBeneath, PathFd, Ruleset,
        RulesetAttr as _, RulesetCreated, RulesetCreatedAttr as _, RulesetStatus,
    };

    use super::*;

    /// The highest ABI brok uses that the kernel has: 4, 3, 2, 1 or 0. Creating a
    /// ruleset limits nothing.
    pub fn abi() -> u8 {
        let fs = |abi| {
            Ruleset::default()
                .set_compatibility(CompatLevel::HardRequirement)
                .handle_access(AccessFs::from_all(abi))
                .and_then(Ruleset::create)
                .is_ok()
        };
        let net = Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessNet::from_all(ABI::V4))
            .and_then(Ruleset::create)
            .is_ok();
        if net && fs(ABI::V3) {
            4
        } else if fs(ABI::V3) {
            3
        } else if fs(ABI::V2) {
            2
        } else if fs(ABI::V1) {
            1
        } else {
            0
        }
    }

    fn allow(created: RulesetCreated, path: &Path, access: BitFlags<AccessFs>) -> Result<RulesetCreated, String> {
        // A path that is gone, or that the user cannot reach, grants nothing.
        let Ok(meta) = std::fs::metadata(path) else { return Ok(created) };
        let access = if meta.is_dir() { access } else { access & AccessFs::from_file(ABI::V3) };
        let failed = |e: &dyn std::fmt::Display| format!("cannot allow {}: {e}", path.display());
        let fd = PathFd::new(path).map_err(|e| failed(&e))?;
        created.add_rule(PathBeneath::new(fd, access)).map_err(|e| failed(&e))
    }

    /// Limits the calling thread, and all it starts, to `policy`.
    pub fn restrict(policy: &Policy) -> Result<(), String> {
        let failed = |e: &dyn std::fmt::Display| format!("cannot apply the sandbox: {e}");
        // Best effort: what the kernel lacks is left out, and `abi()` told the
        // caller what that is.
        let mut ruleset = Ruleset::default().handle_access(AccessFs::from_all(ABI::V3)).map_err(|e| failed(&e))?;
        if policy.block_tcp {
            ruleset = ruleset.handle_access(AccessNet::from_all(ABI::V4)).map_err(|e| failed(&e))?;
        }
        let mut created = ruleset.create().map_err(|e| failed(&e))?;

        let read = AccessFs::ReadFile | AccessFs::ReadDir;
        let exec = read | AccessFs::Execute;
        let write = AccessFs::from_write(ABI::V3) | read;
        for (paths, access) in [(&policy.exec, exec), (&policy.read, read), (&policy.write, write)] {
            for path in paths {
                created = allow(created, path, access)?;
            }
        }
        // What the process itself reads of `/proc`.
        created = allow(created, &PathBuf::from(format!("/proc/{}", std::process::id())), read)?;

        let status = created.restrict_self().map_err(|e| failed(&e))?;
        if status.ruleset == RulesetStatus::NotEnforced {
            return Err(failed(&"the kernel did not apply it"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(permissions: serde_json::Value) -> ShardManifest {
        let json = serde_json::json!({
            "name": "demo-shard", "version": "0.1.0", "entrypoint": "bin/demo", "permissions": permissions,
        });
        ShardManifest::from_json(&json.to_string()).unwrap()
    }

    fn landlock(abi: u8) -> Support {
        Support::Landlock { abi }
    }

    #[test]
    fn off_says_declared_not_enforced() {
        let status = assess(&manifest(serde_json::json!({})), ShardSandbox::Off, &landlock(4));
        assert_eq!(status.overall(), Level::NotEnforced);
        assert!(status.headline().starts_with("not enforced (off"), "{}", status.headline());
        assert_eq!(status.mechanism, None);
    }

    #[test]
    fn every_kernel_gets_the_words_it_earns() {
        let denied = manifest(serde_json::json!({}));
        let granted = manifest(serde_json::json!({ "network": true }));
        let auto = ShardSandbox::Auto;

        // ABI 4: files enforced, but TCP only: never the word `enforced` for a shard without network.
        let status = assess(&denied, auto, &landlock(4));
        assert_eq!((status.files, status.network, status.overall()), (Level::Enforced, Level::Partial, Level::Partial));
        assert_eq!(assess(&granted, auto, &landlock(4)).overall(), Level::Enforced);
        // ABI 3: no network limit, said so.
        let status = assess(&denied, auto, &landlock(3));
        assert_eq!((status.files, status.network), (Level::Enforced, Level::NotEnforced));
        assert!(status.reason.as_deref().unwrap().contains("ABI 4"));
        // ABI 1 and 2: writing is only partly limited.
        assert_eq!(assess(&granted, auto, &landlock(2)).overall(), Level::Partial);
        assert_eq!(assess(&granted, auto, &landlock(1)).files, Level::Partial);
        // No Landlock.
        let missing = Support::Missing { reason: "kernel 5.4.0 is older than 5.13, the first with Landlock".into() };
        let status = assess(&granted, auto, &missing);
        assert_eq!(status.overall(), Level::NotEnforced);
        assert!(status.headline().starts_with("not enforced (kernel 5.4.0"), "{}", status.headline());
        // Not Linux.
        let status = assess(&denied, auto, &Support::Unsupported { os: "macOS" });
        assert_eq!(status.overall(), Level::Unsupported);
        assert_eq!(status.headline(), "unsupported (macOS has no sandbox in brok yet)");
        // `process` is never enforced, whatever the system.
        assert_eq!(assess(&denied, auto, &landlock(4)).process, Level::NotEnforced);
    }

    #[test]
    fn the_text_does_not_call_the_network_enforced() {
        let lines = assess(&manifest(serde_json::json!({})), ShardSandbox::Auto, &landlock(4)).lines().join("\n");
        assert!(lines.contains("partially enforced (Landlock ABI 4)"), "{lines}");
        assert!(lines.contains("UDP, raw and local sockets are not limited"), "{lines}");
        assert!(lines.contains("programs:      not enforced"), "{lines}");
        let off = assess(&manifest(serde_json::json!({})), ShardSandbox::Off, &landlock(4)).lines().join("\n");
        assert!(off.contains("declared and shown for consent, not enforced"), "{off}");
    }

    #[test]
    fn strict_refuses_what_it_cannot_enforce() {
        let denied = manifest(serde_json::json!({}));
        let granted = manifest(serde_json::json!({ "network": true }));
        let strict = ShardSandbox::Strict;
        assert!(may_start(strict, &assess(&denied, strict, &landlock(4))).is_ok());
        assert!(may_start(strict, &assess(&granted, strict, &landlock(3))).is_ok());
        let no_tcp = may_start(strict, &assess(&denied, strict, &landlock(3))).unwrap_err();
        assert!(no_tcp.contains("ABI 4"), "{no_tcp}");
        assert!(may_start(strict, &assess(&granted, strict, &landlock(2))).is_err());
        let missing = Support::Missing { reason: "no".into() };
        assert!(may_start(strict, &assess(&granted, strict, &missing)).is_err());
        assert!(may_start(strict, &assess(&granted, strict, &Support::Unsupported { os: "Windows" })).is_err());
        // Anything else starts the shard, enforced or not.
        for mode in [ShardSandbox::Off, ShardSandbox::Auto] {
            assert!(may_start(mode, &assess(&denied, mode, &missing)).is_ok());
        }
    }

    #[test]
    fn auto_warns_once_where_it_cannot_do_it_all() {
        let missing = Support::Missing { reason: "kernel 5.4.0 is older than 5.13".into() };
        assert_eq!(startup_notice(ShardSandbox::Off, &missing), None);
        assert!(startup_notice(ShardSandbox::Auto, &missing).unwrap().contains("not limited by the system"));
        assert!(
            startup_notice(ShardSandbox::Auto, &Support::Unsupported { os: "Windows" }).unwrap().contains("Windows")
        );
        assert!(startup_notice(ShardSandbox::Auto, &landlock(2)).unwrap().contains("partly"));
        assert_eq!(startup_notice(ShardSandbox::Auto, &landlock(3)), None);
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        shard: PathBuf,
        scratch: PathBuf,
        outside: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let base = dunce_canonicalize(dir.path()).unwrap();
        let (root, shard, outside) = (base.join("ws"), base.join("shard"), base.join("outside"));
        for folder in [&root, &shard, &outside, &root.join("src"), &root.join("docs")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        Fixture { scratch: base.join("scratch"), _dir: dir, root, shard, outside }
    }

    fn plan(f: &Fixture, permissions: serde_json::Value) -> Plan {
        let manifest = manifest(permissions);
        build_policy(&Inputs {
            manifest: &manifest,
            shard_dir: &f.shard,
            workspace_root: &f.root,
            endpoint: "/nonexistent/brok.sock",
            scratch: &f.scratch,
            runtime: None,
            path: None,
            extra_read: Vec::new(),
            home: None,
        })
    }

    #[test]
    fn declared_paths_become_rules_and_nothing_else_of_the_workspace() {
        let f = fixture();
        let plan = plan(&f, serde_json::json!({ "filesystem": { "read": ["src/"], "write": ["out/data"] } }));
        let policy = &plan.policy;
        assert!(policy.read.contains(&f.root.join("src")));
        assert!(!policy.read.contains(&f.root.join("docs")) && !policy.read.contains(&f.root));
        // A write path is made, and is not run.
        assert!(policy.write.contains(&f.root.join("out/data")));
        assert!(f.root.join("out/data").is_dir());
        assert!(!policy.exec.contains(&f.root.join("src")));
        // Its own folder is run and its scratch folder written, never the other way round.
        assert!(policy.exec.contains(&f.shard) && !policy.write.contains(&f.shard));
        assert!(policy.write.contains(&f.scratch) && !policy.exec.contains(&f.scratch));
        assert!(policy.block_tcp);
        assert!(plan.notes.is_empty(), "{:?}", plan.notes);
        // The lists are sorted and without repeats.
        assert!(policy.exec.windows(2).all(|pair| pair[0] < pair[1]));
    }

    /// The shards that ship with brok, the examples and the template declare
    /// paths that all resolve: nothing they ask for is left out of the policy.
    #[test]
    fn the_manifests_of_the_known_shards_resolve_completely() {
        let examples = [
            include_str!("../../../examples/shards/python/shard.json"),
            include_str!("../../../examples/shards/typescript/shard.json"),
            include_str!("../../../examples/shards/java/shard.json"),
        ];
        // As published in brok-agent, brok-obsidian, brok-api-watch and brok-shard-template.
        let published = [
            r#"{"filesystem":{"read":["."],"write":[]},"network":true,"process":["git","claude","codex"],"env":["*_API_KEY"]}"#,
            r#"{"filesystem":{"read":[".brokspace"],"write":[".brokspace/shards-data/brok-obsidian"]},"network":true,"env":["OBSIDIAN_API_KEY"]}"#,
            r#"{"filesystem":{"read":["."],"write":[".brokspace/reports"]},"network":false}"#,
            r#"{"filesystem":{"read":["."],"write":[]},"network":false}"#,
        ];
        let permissions: Vec<serde_json::Value> = examples
            .iter()
            .map(|text| serde_json::from_str::<serde_json::Value>(text).unwrap()["permissions"].clone())
            .chain(published.iter().map(|text| serde_json::from_str(text).unwrap()))
            .collect();
        for permissions in permissions {
            let f = fixture();
            std::fs::create_dir_all(f.root.join(".brokspace")).unwrap();
            let plan = plan(&f, permissions.clone());
            assert!(plan.notes.is_empty(), "{permissions}: {:?}", plan.notes);
            for entry in permissions["filesystem"]["read"].as_array().into_iter().flatten() {
                let granted = f.root.join(entry.as_str().unwrap().trim_start_matches("./"));
                let granted = dunce_canonicalize(&granted).unwrap();
                assert!(plan.policy.read.contains(&granted), "{permissions}: {granted:?}");
            }
        }
    }

    #[test]
    fn network_true_leaves_tcp_alone() {
        let f = fixture();
        assert!(!plan(&f, serde_json::json!({ "network": true })).policy.block_tcp);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_workspace_grants_nothing() {
        let f = fixture();
        std::os::unix::fs::symlink(&f.outside, f.root.join("sneaky")).unwrap();
        std::os::unix::fs::symlink(&f.outside, f.root.join("doors")).unwrap();
        let plan =
            plan(&f, serde_json::json!({ "filesystem": { "read": ["sneaky"], "write": ["doors/new", "missing"] } }));
        assert!(!plan.policy.read.iter().chain(&plan.policy.write).any(|p| p.starts_with(&f.outside)));
        assert!(!f.outside.join("new").exists(), "nothing was made outside the workspace");
        assert_eq!(plan.notes.len(), 2, "{:?}", plan.notes);
        assert!(plan.notes[0].contains("leads out of the workspace"), "{:?}", plan.notes);
        // `missing` is made and granted: it is inside the workspace.
        assert!(plan.policy.write.contains(&f.root.join("missing")));
    }

    #[test]
    fn a_missing_read_path_is_noted() {
        let f = fixture();
        let plan = plan(&f, serde_json::json!({ "filesystem": { "read": ["nothing-here"] } }));
        assert!(plan.notes.iter().any(|note| note.contains("does not exist")), "{:?}", plan.notes);
    }

    #[cfg(unix)]
    #[test]
    fn a_runtime_gets_its_installation_but_not_a_folder_of_the_home() {
        let f = fixture();
        let home = f.root.join("home/user");
        let make = |dir: &Path| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("tool"), "x").unwrap();
            dir.join("tool")
        };
        let versioned = make(&f.root.join("home/user/.nvm/versions/node/v20/bin"));
        let dotted = make(&f.root.join("home/user/.cargo/bin"));
        let grants = program_grants(&versioned, Some(&home));
        assert!(grants.contains(&f.root.join("home/user/.nvm/versions/node/v20")), "{grants:?}");
        let grants = program_grants(&dotted, Some(&home));
        assert_eq!(grants, vec![f.root.join("home/user/.cargo/bin")], "only the folder of the program");
    }

    #[test]
    fn the_wrapper_passes_the_program_and_its_arguments_on() {
        let launch = Launch { program: "/shards/demo/bin/demo".into(), args: vec!["--fast".into()] };
        let policy = Policy { block_tcp: true, ..Policy::default() };
        let wrapped = wrap(&launch, Path::new("/usr/bin/brok"), Path::new("/logs/demo.report"), &policy);
        assert_eq!(wrapped.program, Path::new("/usr/bin/brok"));
        assert_eq!(wrapped.args[0], COMMAND);
        assert_eq!(wrapped.args[1], "/logs/demo.report");
        let back: Policy = serde_json::from_slice(wrapped.args[2].as_encoded_bytes()).unwrap();
        assert_eq!(back, policy);
        assert_eq!(wrapped.args[3..], ["/shards/demo/bin/demo", "--fast"]);
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn other_systems_say_unsupported() {
        assert!(matches!(Support::detect(), Support::Unsupported { .. }));
    }
}
