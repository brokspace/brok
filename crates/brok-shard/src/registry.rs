//! Installed shards and `shards.lock`.
//!
//! ```text
//! .brokspace/shards/
//! ├── shards.lock          provenance of every installed shard
//! ├── brok-agent/
//! │   ├── shard.json
//! │   └── bin/brok-agent
//! └── .staging/            temporary install area
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use brok_core::WorkspacePaths;
use brok_sdk::ShardManifest;
use serde::{Deserialize, Serialize};

use crate::manifest::Declared;

/// Lock file name inside `.brokspace/shards/`.
pub const LOCK_FILE: &str = "shards.lock";
/// The newest lock format this brok reads and writes.
const LOCK_VERSION: u32 = 2;
/// What a lock without any Hub entry is written as: older versions of brok read it.
const LOCK_VERSION_PLAIN: u32 = 1;
pub(crate) const STAGING_DIR: &str = ".staging";

/// Where an installed shard came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ShardSource {
    /// A git repository.
    Git {
        /// Clone URL.
        url: String,
        /// Requested tag or branch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        /// Resolved commit.
        rev: String,
    },
    /// A local directory (shard development).
    Local {
        /// Absolute path.
        path: String,
    },
    /// A package of the Shard Hub, downloaded from the place the Hub lists and checked against its digest.
    Hub {
        /// The Hub API that was asked.
        url: String,
        /// `namespace/name`.
        package: String,
    },
    /// Shipped alongside `brok` (the system agent).
    Builtin,
}

impl std::fmt::Display for ShardSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Git { url, rev, .. } => write!(f, "{url}@{}", &rev[..rev.len().min(10)]),
            Self::Local { path } => write!(f, "{path}"),
            Self::Hub { package, .. } => write!(f, "hub:{package}"),
            Self::Builtin => f.write_str("builtin"),
        }
    }
}

/// One entry of `shards.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockEntry {
    /// Installed version.
    pub version: semver::Version,
    /// Provenance.
    pub source: ShardSource,
    /// SHA-256 of the installed executable.
    pub binary_sha256: String,
    /// Install time (seconds since the Unix epoch).
    pub installed_at: u64,
    /// What was checked and decided when a Hub package was installed. Only Hub installs have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<HubRecord>,
    /// The Pocket Contexts installed with the shard (ADR 0045). Only shards with `contexts` have them; the lock
    /// version does not change for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contexts: Vec<crate::contexts::PocketRecord>,
}

/// How one kind of permission is enforced on the machine that installed the shard, in the words of
/// [ADR 0030](../../../docs/adr/0030-landlock-for-shard-permissions.md): `enforced`, `not_enforced`, `unsupported`, or
/// `declared` (in the manifest, and the system enforces only a part of it: see `detail`). `enforced` is never written
/// for a permission that is only partly limited.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxRecord {
    /// `off`, `auto` or `strict`: the mode that was set when installing.
    pub mode: String,
    /// The whole shard.
    pub status: String,
    /// File system permissions.
    pub files: String,
    /// Network permission.
    pub network: String,
    /// Programs it may start (never enforced by name).
    pub process: String,
    /// The sentence `brok shard info` shows.
    pub detail: String,
}

/// The artifact a Hub install used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRecord {
    /// `github_releases` or `npm`.
    pub provider: String,
    /// The URL it was downloaded from.
    pub url: String,
    /// `sha256:<hex>` the Hub listed and brok computed (they are the same, or nothing was installed).
    pub digest: String,
    /// `os-arch`, for a platform specific artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
}

/// The install verdict, as shown when the shard was installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerdictRecord {
    /// `allow` or `warn` (`deny` is never installed).
    pub decision: String,
    /// `official` or `community`.
    pub tier: String,
    /// The ruleset id.
    pub ruleset: String,
    /// The ruleset version.
    pub ruleset_version: String,
    /// Codes of the reasons.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    /// The checker evidence verdict (`passed`, `failed`, `error`, `not_run`), when there was one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// Whether the user installed it although the verdict was `warn`.
    #[serde(default)]
    pub accepted_unverified: bool,
    /// When the person acknowledged that the Hub listed the package or version as quarantined (RFC 3339, UTC): the
    /// install was made with `--allow-quarantined` (ADR 0042). `decision` and `reasons` stay what the Hub said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quarantined_acknowledged: Option<String>,
}

/// What was checked about the signature and provenance of the artifact, locally (ADR 0034). `status` is `verified`
/// only when brok itself verified a Sigstore bundle against its pinned trust root; what the Hub says about signatures is
/// never recorded as verified here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttestationRecord {
    /// `verified`, `failed` (a bundle was given or found and did not verify; `reason` says why) or `not_checked`.
    pub status: String,
    /// Why it failed or was not checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The signer's identity (the workflow URL of the certificate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer: Option<String>,
    /// The OIDC issuer of the certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// `owner/repo` the certificate names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The commit the certificate names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The predicate types that verified (SLSA provenance, the checker's predicate, an SBOM).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub predicate_types: Vec<String>,
    /// Whether SLSA provenance verified and agreed with the certificate.
    #[serde(default)]
    pub provenance_verified: bool,
    /// When the transparency log recorded the signature (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_at: Option<i64>,
    /// Which trust root it was verified against: `sigstore-public-good 2026-12-10`, or `file sha256:...`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub trusted_root: String,
}

/// What the checker said about the package, as far as brok knows it (from the Hub's evidence, or from a verified
/// attestation of the checker's predicate, which is what `verified` says).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckerRecord {
    /// Checker version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The ruleset version the report was judged against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ruleset_version: Option<String>,
    /// `passed`, `failed`, `error` or `not_run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    /// Whether this came from a signed predicate that brok verified (and whose tree digest equals the artifact's),
    /// not only from the Hub's word.
    #[serde(default)]
    pub verified: bool,
}

/// What brok it was installed for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeRecord {
    /// The `brok` range of the manifest, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<String>,
    /// The version of brok that installed it (and found the range satisfied).
    pub brok: String,
}

/// The install verdict as this brok reproduced it from the public ruleset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalVerdictRecord {
    /// `allow`, `warn` or `deny`.
    pub decision: String,
    /// The ruleset version it was evaluated against.
    pub ruleset_version: String,
    /// Whether the Hub's decision was the same. A local `deny` the Hub did not give refuses the install.
    pub matches_hub: bool,
}

/// What the Hub recorded about the publisher when a package from a registry other than GitHub Releases was installed
/// (ADR 0038), and whether the user's policy, not the Hub, let it through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublisherRecord {
    /// The Hub verified who the publisher is.
    pub verified: bool,
    /// The Hub lists the publisher as trusted.
    pub trusted: bool,
    /// The install was accepted by `hub.allow_unverified_publishers`, although the Hub does not list the publisher as
    /// verified and trusted.
    #[serde(default)]
    pub accepted_by_policy: bool,
}

/// What `shards.lock` records of a Hub install (lock version 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubRecord {
    /// The Hub API.
    pub url: String,
    /// Publisher.
    pub namespace: String,
    /// Package.
    pub package: String,
    /// The version digest the Hub gave.
    pub version_digest: String,
    /// The downloaded artifact.
    pub artifact: ArtifactRecord,
    /// `tree-v1` digest of the artifact's files, as extracted.
    pub tree_hash: String,
    /// `tree-v1` digest of the folder that was installed (what `brok shard verify` compares).
    pub installed_tree_hash: String,
    /// What the manifest declared when it was approved: the lines the user read.
    pub declared_permissions: Vec<String>,
    /// What the system enforces of them.
    pub sandbox: SandboxRecord,
    /// The verdict that allowed the install.
    pub verdict: VerdictRecord,
    /// The commit the version was built from, as the Hub resolved it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_commit: Option<String>,
    /// What the checker said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checker: Option<CheckerRecord>,
    /// What brok it needs and what brok installed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeRecord>,
    /// The local verification of the signature and provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attestation: Option<AttestationRecord>,
    /// The verdict reproduced locally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_verdict: Option<LocalVerdictRecord>,
    /// The publisher, for an artifact from a registry other than GitHub Releases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<PublisherRecord>,
}

impl LockEntry {
    pub(crate) fn new(version: semver::Version, source: ShardSource, binary_sha256: String) -> Self {
        let installed_at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        Self { version, source, binary_sha256, installed_at, hub: None, contexts: Vec::new() }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LockFile {
    version: u32,
    shards: BTreeMap<String, LockEntry>,
}

impl LockFile {
    fn empty() -> Self {
        Self { version: LOCK_VERSION_PLAIN, shards: BTreeMap::new() }
    }
}

/// A shard present in the registry.
#[derive(Debug, Clone)]
pub struct InstalledShard {
    /// Its manifest.
    pub manifest: ShardManifest,
    /// Its directory.
    pub dir: PathBuf,
    /// Provenance, when recorded.
    pub lock: Option<LockEntry>,
    /// Secrets of the local store it asks for (`permissions.secrets`). It
    /// receives only those the user granted.
    pub secrets: Vec<String>,
    /// The command that runs the entrypoint (`runtime` in `shard.json` as a
    /// list), or empty when the entrypoint is a program itself.
    pub runtime: Vec<String>,
    /// Installed in the user's global registry (`~/.brokspace/shards/`), not in the workspace.
    pub global: bool,
}

impl InstalledShard {
    /// Absolute path of the executable, or of the file a runtime runs (`None`
    /// for skill-only shards).
    pub fn executable(&self) -> Option<PathBuf> {
        crate::launch::entrypoint_path(&self.manifest, &self.runtime, &self.dir)
    }

    /// What the user reads when approving the shard: its capabilities and what
    /// runs it.
    pub fn capability_report(&self) -> Vec<String> {
        crate::launch::capability_report(&self.manifest, &self.runtime)
    }

    /// Whether the shard has a process to run and its executable exists.
    pub fn is_runnable(&self) -> bool {
        self.executable().is_some_and(|path| path.is_file())
    }

    /// Absolute directories holding the shard's agent skills.
    pub fn skill_dirs(&self) -> Vec<PathBuf> {
        self.manifest.skills.iter().map(|dir| self.dir.join(dir)).collect()
    }

    /// Absolute directories holding the shard's Pocket Contexts (`contexts` in `shard.json`).
    pub fn context_dirs(&self) -> Vec<PathBuf> {
        self.manifest.contexts.iter().map(|dir| self.dir.join(dir)).collect()
    }
}

/// The shard registry of a workspace, or the user's global one.
#[derive(Debug, Clone)]
pub struct Registry {
    dir: PathBuf,
    root: PathBuf,
    global: bool,
}

impl Registry {
    /// Registry of the workspace described by `paths`.
    pub fn new(paths: &WorkspacePaths) -> Self {
        Self { dir: paths.shards.clone(), root: paths.root.clone(), global: false }
    }

    /// The user's global registry, `<Brokspace home>/shards/` (`$BROKSPACE_HOME`, else `~/.brokspace`). Skills,
    /// agent profiles and tools only: a shard with Pocket Contexts is refused here (ADR 0045).
    pub fn global() -> Result<Self> {
        let home = brok_core::state::home().context("no home directory for the global shard registry")?;
        Ok(Self { dir: home.join("shards"), root: home, global: true })
    }

    /// Whether this is the global registry.
    pub fn is_global(&self) -> bool {
        self.global
    }

    /// The shards a workspace sees: its own, then the global ones whose name it does not install itself. A
    /// workspace that is isolated, or sets `workspace.global_shards: false`, sees only its own. Sorted by name.
    pub fn visible(paths: &WorkspacePaths, config: &brok_core::config::BrokConfig) -> Result<Vec<InstalledShard>> {
        let mut shards = Self::new(paths).list()?;
        if !config.workspace.global_shards || brok_core::isolation::Isolation::read(paths, config).on() {
            return Ok(shards);
        }
        let Ok(global) = Self::global() else { return Ok(shards) };
        let global = global.list().unwrap_or_else(|e| {
            tracing::warn!(error = format!("{e:#}"), "ignoring the global shard registry");
            Vec::new()
        });
        for shard in global {
            // Contexts never come from the global scope, even when put there by hand.
            if !shard.manifest.contexts.is_empty() || shards.iter().any(|own| own.manifest.name == shard.manifest.name)
            {
                continue;
            }
            shards.push(shard);
        }
        shards.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
        Ok(shards)
    }

    /// Refuses a shard the scope of this registry cannot hold: Pocket Contexts stay per workspace (ADR 0045).
    pub fn check_scope(&self, manifest: &ShardManifest) -> Result<()> {
        anyhow::ensure!(
            !self.global || manifest.contexts.is_empty(),
            "`{}` has Pocket Contexts, which are installed per workspace only (ADR 0045): install it without \
             --global, in the workspace that needs it",
            manifest.name
        );
        Ok(())
    }

    /// Registry directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Every installed shard, sorted by name. Broken entries are skipped
    /// with a warning.
    pub fn list(&self) -> Result<Vec<InstalledShard>> {
        // Listing only reads: an unreadable lock must not hide the shards,
        // it just leaves them without provenance.
        let lock = self.read_lock().unwrap_or_else(|e| {
            tracing::warn!(error = format!("{e:#}"), "ignoring unreadable shards.lock");
            LockFile::empty()
        });
        let mut shards = Vec::new();
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return Ok(shards) };
        for entry in entries.flatten() {
            let dir = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if !dir.is_dir() || name.starts_with('.') {
                continue;
            }
            match crate::manifest::load(&dir) {
                Ok(Declared { manifest, secrets, runtime }) => {
                    let lock = lock.shards.get(&manifest.name).cloned();
                    shards.push(InstalledShard { manifest, dir, lock, secrets, runtime, global: self.global });
                }
                Err(e) => tracing::warn!(shard = %name, error = format!("{e:#}"), "ignoring broken shard"),
            }
        }
        shards.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
        Ok(shards)
    }

    /// Looks a shard up by name.
    pub fn get(&self, name: &str) -> Result<Option<InstalledShard>> {
        Ok(self.list()?.into_iter().find(|s| s.manifest.name == name))
    }

    /// Uninstalls a shard. Returns `false` when it was not installed.
    pub fn remove(&self, name: &str) -> Result<bool> {
        if !brok_sdk::manifest::is_valid_name(name) {
            return Ok(false);
        }
        let mut lock = self.read_lock()?;
        let dir = self.dir.join(name);
        brok_core::fsutil::not_out_of_project(&self.root, &dir)?;
        let existed = dir.exists();
        if existed {
            std::fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
        }
        let locked = lock.shards.remove(name).is_some();
        self.write_lock(&lock)?;
        Ok(existed || locked)
    }

    /// Moves a fully prepared shard directory into place and records it.
    pub(crate) fn commit(
        &self,
        prepared: &Path,
        manifest: ShardManifest,
        secrets: Vec<String>,
        runtime: Vec<String>,
        entry: LockEntry,
    ) -> Result<InstalledShard> {
        self.check_scope(&manifest)?;
        // Read the lock first: a lock that cannot be read or written back
        // safely must stop the install before anything is replaced.
        let mut lock = self.read_lock()?;
        let target = self.dir.join(&manifest.name);
        brok_core::fsutil::not_out_of_project(&self.root, &target)?;
        if target.exists() {
            std::fs::remove_dir_all(&target).with_context(|| format!("replacing {}", target.display()))?;
        }
        brok_core::fsutil::move_dir(prepared, &target)
            .with_context(|| format!("installing into {}", target.display()))?;
        lock.shards.insert(manifest.name.clone(), entry.clone());
        self.write_lock(&lock)?;
        Ok(InstalledShard { manifest, dir: target, lock: Some(entry), secrets, runtime, global: self.global })
    }

    pub(crate) fn staging_dir(&self) -> PathBuf {
        self.dir.join(STAGING_DIR)
    }

    /// A missing lock is an empty one. A lock that cannot be parsed, or that
    /// a newer brok wrote, is an error: writing over it would destroy the
    /// pinned hashes it holds.
    fn read_lock(&self) -> Result<LockFile> {
        let path = self.dir.join(LOCK_FILE);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(LockFile::empty()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        // The version alone first, so a newer format reports "upgrade", not a parse error.
        #[derive(Deserialize)]
        struct Header {
            version: u32,
        }
        let header: Header = serde_json::from_slice(&bytes).with_context(|| {
            format!("{} is not a valid lock file; fix or remove it (nothing was changed)", path.display())
        })?;
        anyhow::ensure!(
            header.version <= LOCK_VERSION,
            "{} has lock version {}, but this brok understands up to {LOCK_VERSION}: upgrade brok (nothing was changed)",
            path.display(),
            header.version
        );
        serde_json::from_slice(&bytes).with_context(|| {
            format!("{} is not a valid lock file; fix or remove it (nothing was changed)", path.display())
        })
    }

    fn write_lock(&self, lock: &LockFile) -> Result<()> {
        // Version 2 only when an entry needs it: a workspace that never installs from the Hub keeps a lock that
        // every brok reads. Older versions refuse a version 2 lock instead of reading it and dropping the Hub
        // records the next time they write.
        let version =
            if lock.shards.values().any(|entry| entry.hub.is_some()) { LOCK_VERSION } else { LOCK_VERSION_PLAIN };
        let json = serde_json::to_vec_pretty(&LockFile { version, shards: lock.shards.clone() })?;
        brok_core::fsutil::write_atomic(&self.dir.join(LOCK_FILE), &json)?;
        Ok(())
    }
}

#[cfg(test)]
mod lock_tests {
    use super::*;

    fn registry() -> (tempfile::TempDir, Registry) {
        let tmp = tempfile::tempdir().unwrap();
        let registry = Registry { dir: tmp.path().to_path_buf(), root: tmp.path().to_path_buf(), global: false };
        (tmp, registry)
    }

    fn put(registry: &Registry, content: &str) {
        std::fs::write(registry.dir.join(LOCK_FILE), content).unwrap();
    }

    #[test]
    fn a_missing_lock_is_empty() {
        let (_tmp, registry) = registry();
        assert!(registry.read_lock().unwrap().shards.is_empty());
        assert!(!registry.remove("nothing").unwrap());
    }

    #[test]
    fn a_damaged_lock_is_an_error_and_is_left_alone() {
        let (_tmp, registry) = registry();
        put(&registry, "{ not json <<<<<<< HEAD");
        let err = format!("{:#}", registry.read_lock().unwrap_err());
        assert!(err.contains("not a valid lock file"), "{err}");
        assert!(registry.remove("brok-agent").is_err());
        assert_eq!(std::fs::read_to_string(registry.dir.join(LOCK_FILE)).unwrap(), "{ not json <<<<<<< HEAD");
        // Listing is read-only and keeps working.
        assert!(registry.list().unwrap().is_empty());
    }

    #[test]
    fn a_newer_lock_asks_for_an_upgrade() {
        let (_tmp, registry) = registry();
        let newer = format!("{{\"version\": {}, \"shards\": {{}}, \"extra\": 1}}", LOCK_VERSION + 1);
        put(&registry, &newer);
        let err = format!("{:#}", registry.read_lock().unwrap_err());
        assert!(err.contains("upgrade brok"), "{err}");
        assert!(registry.remove("brok-agent").is_err());
        assert_eq!(std::fs::read_to_string(registry.dir.join(LOCK_FILE)).unwrap(), newer);
    }

    #[test]
    fn a_valid_lock_with_extra_fields_still_reads() {
        let (_tmp, registry) = registry();
        put(&registry, "{\"version\": 1, \"shards\": {}, \"future\": true}");
        assert!(registry.read_lock().is_ok());
    }
}
