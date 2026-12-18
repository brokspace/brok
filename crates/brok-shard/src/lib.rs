//! Shards: standalone mini-agents that join the Brokspace event bus.
//!
//! - [`hub`], [`hub_install`], [`archive`], [`treehash`]: installing from the Shard Hub, checked end to end;
//! - [`attest`], [`attestation`], [`hub_policy`]: offline verification of Sigstore attestations and the Hub's install
//!   policy reproduced locally (ADR 0034);
//! - [`contexts`]: shards that ship Pocket Contexts, checked and rebuilt on install (ADR 0045);
//! - [`confine`]: what confines the steps of `brok verify`;
//! - [`registry`]: what is installed in `.brokspace/shards/`, and from where;
//! - [`install`]: git/local installation with capability consent and
//!   checksum-verified releases;
//! - [`launch`]: how a shard is started, as a program or through a `runtime`;
//! - [`manifest`]: `shard.json` with the secrets and the `runtime` a shard declares;
//! - [`sandbox`]: the scrubbed environment shards run in;
//! - [`os_sandbox`]: what the operating system enforces of a shard's permissions (Landlock);
//! - [`supervisor`]: process lifecycle for `brok run`;
//! - [`usage`]: what a shard process uses, recorded locally as `shard-run` metrics events.

#![warn(missing_docs)]

pub mod archive;
pub mod attest;
pub mod attestation;
pub mod confine;
pub mod consent;
pub mod contexts;
pub mod hub;
pub mod hub_install;
pub mod hub_policy;
pub mod install;
pub mod launch;
pub mod manifest;
pub mod os_sandbox;
pub mod registry;
pub mod sandbox;
pub mod supervisor;
pub mod telemetry;
pub mod treehash;
pub mod usage;

pub use install::{AutoApprove, Consent, InstallMethod, InstallOptions, InstallOutcome, InstallSource, install};
pub use registry::{InstalledShard, LockEntry, Registry, ShardSource};
pub use sandbox::SandboxEnv;
pub use supervisor::{LaunchSpec, supervise};

/// Name of the default system shard.
pub const SYSTEM_AGENT: &str = "brok-agent";

/// Finds an executable named `name` next to the running `brok` binary or
/// on `PATH`.
pub fn find_executable(name: &str) -> Option<std::path::PathBuf> {
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() };
    let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.join(&file)));
    beside
        .into_iter()
        .chain(
            std::env::var_os("PATH")
                .into_iter()
                .flat_map(|path| std::env::split_paths(&path).map(|dir| dir.join(&file)).collect::<Vec<_>>()),
        )
        .find(|candidate| candidate.is_file())
}
