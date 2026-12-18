//! `brok shard install`.
//!
//! 1. fetch the sources (shallow `git clone`, or a local directory),
//! 2. load and validate `shard.json`, check `brok` version compatibility,
//! 3. show the requested capabilities and ask for consent,
//! 4. obtain the executable: checksum-pinned release for this platform,
//!    else the manifest's build command, else a prebuilt entrypoint,
//! 5. atomically move the result into `.brokspace/shards/<name>/` and record
//!    its provenance in `shards.lock`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use brok_core::fsutil::{path_without_links, read_dir_without_links, refuse_link, refuse_links_under};
use brok_sdk::ShardManifest;
use brok_sdk::manifest::{MANIFEST_FILE, current_platform};
use futures::StreamExt;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::consent::{ConsentDecision, ConsentRequest, HubConsent, Need, RefusalCode, ensure_or, refusal};
use crate::launch::{capability_report, entrypoint_path, with_exe_suffix};
use crate::manifest::Declared;
use crate::registry::{InstalledShard, LockEntry, Registry, ShardSource};

/// Version of `brok` checked against manifests' `brok` requirement.
pub const BROK_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where to install a shard from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallSource {
    /// A git repository, optionally at a tag or branch.
    Git {
        /// Clone URL.
        url: String,
        /// Tag or branch.
        tag: Option<String>,
    },
    /// A local directory.
    Local(PathBuf),
}

impl InstallSource {
    /// Interprets a CLI argument: an existing directory is a local source,
    /// anything else a git URL.
    pub fn parse(spec: &str, tag: Option<String>) -> Self {
        let path = Path::new(spec);
        if path.is_dir() { Self::Local(path.to_path_buf()) } else { Self::Git { url: spec.to_owned(), tag } }
    }
}

/// Install options.
#[derive(Debug, Clone, Copy, Default)]
pub struct InstallOptions {
    /// Reinstall even if the same or a newer version is installed.
    pub force: bool,
}

/// Asks the user to approve a shard's capabilities.
pub trait Consent {
    /// Returns `true` to proceed. `report` lists capabilities and actions.
    fn approve(&self, manifest: &ShardManifest, report: &[String]) -> bool;

    /// The structured form of the same question: what the editor protocol shows (ADR 0041) and what it may answer.
    /// The default asks [`Consent::approve`] and grants nothing else, which is what a terminal prompt and `--yes` do.
    /// A consent step that is given [`ConsentRequest::needs`] must answer them here.
    fn decide(&self, request: &ConsentRequest<'_>) -> ConsentDecision {
        ConsentDecision { approve: self.approve(request.manifest, request.report), ..ConsentDecision::default() }
    }
}

/// Approves everything (`--yes`).
#[derive(Debug, Clone, Copy)]
pub struct AutoApprove;

impl Consent for AutoApprove {
    fn approve(&self, _: &ShardManifest, _: &[String]) -> bool {
        true
    }
}

/// How the executable was obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallMethod {
    /// Downloaded release asset (checksum verified).
    Release,
    /// Built from source.
    Build,
    /// Shipped prebuilt in the repository.
    Prebuilt,
    /// Skill-only shard: nothing to execute.
    SkillsOnly,
    /// Contexts-only shard (Pocket Contexts, no skills): nothing to execute.
    ContextsOnly,
}

/// Result of a successful install.
#[derive(Debug, Clone)]
pub struct InstallOutcome {
    /// The installed shard.
    pub shard: InstalledShard,
    /// Previously installed version, if any.
    pub replaced: Option<semver::Version>,
    /// How the executable was obtained.
    pub method: InstallMethod,
}

/// Short random directory name: staging paths must stay well under Windows'
/// path length limit even in deep workspaces.
pub(crate) fn staging_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_owned()
}

/// Deletes the staging directory on every exit path.
pub(crate) struct Staging(pub(crate) PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Installs a shard. `log` receives human readable progress lines.
pub async fn install(
    registry: &Registry,
    source: InstallSource,
    options: InstallOptions,
    consent: &dyn Consent,
    log: &(dyn Fn(&str) + Sync),
) -> Result<InstallOutcome> {
    let staging = Staging(registry.staging_dir().join(staging_id()));
    std::fs::create_dir_all(&staging.0).with_context(|| format!("creating {}", staging.0.display()))?;

    let (src, provenance) = match &source {
        InstallSource::Git { url, tag } => {
            validate_git_url(url)?;
            let checkout = staging.0.join("src");
            log(&format!("cloning {url}{}", tag.as_deref().map(|t| format!(" ({t})")).unwrap_or_default()));
            clone(url, tag.as_deref(), &checkout).await?;
            let rev = git_output(&checkout, &["rev-parse", "HEAD"]).await?;
            (checkout, ShardSource::Git { url: url.clone(), tag: tag.clone(), rev })
        }
        InstallSource::Local(path) => {
            let path = brok_core::workspace::dunce_canonicalize(path)?;
            let provenance = ShardSource::Local { path: path.to_string_lossy().into_owned() };
            (path, provenance)
        }
    };
    let cloned = matches!(source, InstallSource::Git { .. });
    install_from(registry, &staging, Folder { src, provenance, cloned }, options, consent, log, None).await
}

/// A folder to install from, and where it came from.
pub(crate) struct Folder {
    pub(crate) src: PathBuf,
    pub(crate) provenance: ShardSource,
    /// Every link in it is the shard's own (a clone), not the developer's.
    pub(crate) cloned: bool,
}

/// What a Hub install adds to the checks of every install.
pub(crate) struct HubContext {
    /// The name the package has on the Hub: the shard must be called that.
    pub(crate) expect_name: String,
    /// Shown with the permissions: the verdict, the evidence, the artifact.
    pub(crate) report: Vec<String>,
    /// What the user approved of the version being replaced, when it came from the Hub.
    pub(crate) previous_declared: Option<Vec<String>>,
    /// The new version may ask for more than the one that was approved.
    pub(crate) allow_widening: bool,
    /// A `warn` verdict and a widening are not refused up front: the consent step is asked for them
    /// ([`ConsentRequest::needs`]).
    pub(crate) ask_approvals: bool,
    /// What the consent step is told about the package.
    pub(crate) consent: HubConsent,
    /// A `build` command of the manifest may run.
    pub(crate) allow_build: bool,
    /// The sandbox mode, for the record.
    pub(crate) sandbox: brok_core::resources::ShardSandbox,
    /// What `shards.lock` records, but for what is only known here.
    pub(crate) record: crate::registry::HubRecord,
}

/// Everything after the sources are in a folder: the same for a clone, a directory and a Hub package.
pub(crate) async fn install_from(
    registry: &Registry,
    staging: &Staging,
    folder: Folder,
    options: InstallOptions,
    consent: &dyn Consent,
    log: &(dyn Fn(&str) + Sync),
    mut hub: Option<HubContext>,
) -> Result<InstallOutcome> {
    let Folder { src, provenance, cloned } = folder;
    // Nothing brok takes out of a shard may be a link: the installed copy would
    // hold whatever it points to on this machine. Checked before the user is
    // asked, so a refused shard runs and downloads nothing.
    refuse_link(&src.join(MANIFEST_FILE))?;
    let Declared { manifest, secrets, runtime } = crate::manifest::load(&src)?;
    check_compatible(&manifest)?;
    registry.check_scope(&manifest)?;
    if let Some(hub) = &hub {
        ensure!(
            manifest.name == hub.expect_name,
            "the package is `{}` on the Hub but its shard.json is named `{}`: refused",
            hub.expect_name,
            manifest.name
        );
        ensure!(
            manifest.name != crate::SYSTEM_AGENT,
            "`{}` is brok's own system agent: it is not installed from the Hub",
            manifest.name
        );
    }

    let existing = registry.get(&manifest.name)?;
    if let Some(existing) = &existing
        && existing.manifest.version >= manifest.version
        && !options.force
    {
        return Err(refusal(
            RefusalCode::AlreadyInstalled,
            format!(
                "{} {} is already installed (found {}); use --force to reinstall",
                manifest.name, existing.manifest.version, manifest.version
            ),
        ));
    }

    if let (Some(hub), Some(existing)) = (&hub, &existing) {
        let wanted = format!("{}/{}", hub.record.namespace, hub.record.package);
        let same = existing
            .lock
            .as_ref()
            .is_some_and(|lock| matches!(&lock.source, ShardSource::Hub { package, .. } if *package == wanted));
        ensure_or(same || options.force, RefusalCode::OtherSource, || {
            format!(
                "{} is already installed from {}: installing the Hub package over it needs --force",
                manifest.name,
                existing.lock.as_ref().map_or_else(|| "an unknown source".to_owned(), |lock| lock.source.to_string())
            )
        })?;
    }

    for dir in &manifest.skills {
        refuse_links_under(&skills_folder(&src, dir)?)?;
    }
    // Pockets are checked and rebuilt before anyone is asked: an invalid or tampered pocket installs nothing.
    let pockets =
        if manifest.contexts.is_empty() { Vec::new() } else { crate::contexts::check(&src, &manifest.contexts)? };
    let plan = plan(&manifest, &runtime, &src);
    if let (Some(hub), Plan::Build(command)) = (&hub, &plan) {
        ensure_or(hub.allow_build, RefusalCode::BuildNeeded, || {
            format!(
                "this package ships no program for this platform and asks brok to build it with `{}`. brok does not \
                 run the build commands of Hub packages unless you pass --allow-build",
                command.join(" ")
            )
        })?;
    }
    match &plan {
        Plan::Prebuilt(path) => {
            path_without_links(&src, path.strip_prefix(&src).unwrap_or(path))?;
        }
        Plan::Build(_) => {
            let artifact = &manifest.build.as_ref().expect("build plan").artifact;
            refuse_shipped_link(&src, artifact, &runtime, cloned)?;
        }
        _ => {}
    }
    let mut report = capability_report(&manifest, &runtime);
    let mut widened = Vec::new();
    let mut needs = Vec::new();
    if let Some(hub) = &hub {
        widened = hub
            .previous_declared
            .as_deref()
            .map(|old| crate::hub::permissions_widened(old, &manifest.capability_report()))
            .unwrap_or_default();
        if !widened.is_empty() && !hub.ask_approvals {
            ensure!(
                hub.allow_widening,
                "{} {} asks for more than the version you approved ({}). Nothing was changed. Run the update in a \
                 terminal to read and approve the change, or pass --accept-permission-changes",
                manifest.name,
                manifest.version,
                widened.join("; ")
            );
        }
        if hub.ask_approvals {
            if hub.consent.verdict.decision == "warn" {
                needs.push(Need::AllowUnverified);
            }
            if !widened.is_empty() {
                needs.push(Need::AcceptPermissionChanges);
            }
        }
        let mut lines = hub.report.clone();
        if !widened.is_empty() {
            lines.push("warning: this version asks for MORE than the one you approved:".to_owned());
            lines.extend(widened.iter().map(|line| format!("warning:   {line}")));
        }
        lines.extend(report);
        report = lines;
    }
    if !secrets.is_empty() {
        report.push(format!(
            "secrets:         {} (approving grants them; consent, not protection: see `brok secret grants`)",
            secrets.join(", ")
        ));
    }
    report.extend(pockets.iter().map(crate::contexts::CheckedPocket::consent_line));
    report.push(match &plan {
        Plan::Release(asset) => format!("will download:   {}", asset.url),
        Plan::Build(command) => format!("will run:        {} (in {})", command.join(" "), src.display()),
        Plan::Prebuilt(path) => format!("will copy:       {}", path.display()),
        Plan::SkillsOnly if manifest.skills.is_empty() => {
            format!("will copy:       contexts from {}", src.display())
        }
        Plan::SkillsOnly => format!("will copy:       skills from {}", src.display()),
        Plan::Missing => "no executable available for this platform".to_owned(),
    });
    let request = ConsentRequest {
        manifest: &manifest,
        report: &report,
        provenance: &provenance,
        hub: hub.as_ref().map(|h| &h.consent),
        installed: existing.as_ref().map(|e| &e.manifest.version),
        widened: &widened,
        needs: &needs,
        pockets: &pockets,
    };
    let decision = consent.decide(&request);
    if !decision.approve {
        return Err(refusal(RefusalCode::Declined, "installation cancelled"));
    }
    if let Some(missing) = needs.iter().find(|need| !decision.grants(**need)) {
        return Err(refusal(
            RefusalCode::Declined,
            format!("installation cancelled: the approval `{}` was not given", missing.as_str()),
        ));
    }
    if let Some(hub) = hub.as_mut()
        && needs.contains(&Need::AllowUnverified)
    {
        // The same record as `--allow-unverified`.
        hub.record.verdict.accepted_unverified = true;
    }

    let prepared = staging.0.join("install");
    std::fs::create_dir_all(&prepared)?;
    std::fs::copy(src.join(MANIFEST_FILE), prepared.join(MANIFEST_FILE))?;
    for dir in &manifest.skills {
        // Walked again: the folder may have changed while the user was asked.
        brok_core::fsutil::copy_dir(&skills_folder(&src, dir)?, &prepared.join(dir))?;
    }
    if !pockets.is_empty() {
        for dir in &manifest.contexts {
            let folder = path_without_links(&src, Path::new(dir))?;
            brok_core::fsutil::copy_dir(&folder, &prepared.join(dir))?;
        }
        // Checked again on the copy: the sources may have changed while the user was asked. Only what was approved
        // is installed.
        let copied = crate::contexts::check(&prepared, &manifest.contexts)?;
        ensure!(
            copied == pockets,
            "the pocket contexts changed while you were asked: nothing was installed, run the install again"
        );
        crate::contexts::write_models(&prepared, &pockets)?;
    }

    let executable = entrypoint_path(&manifest, &runtime, &prepared);
    if let Some(executable) = &executable {
        std::fs::create_dir_all(executable.parent().unwrap_or(&prepared))?;
    }
    let method = match (plan, &executable) {
        (Plan::Release(asset), Some(executable)) => {
            log(&format!("downloading {}", asset.url));
            download_verified(&asset.url, &asset.sha256, executable).await?;
            InstallMethod::Release
        }
        (Plan::Build(command), Some(executable)) => {
            log(&format!("building with `{}`", command.join(" ")));
            run_build(&command, &src).await?;
            let artifact = with_exe_suffix(src.join(&manifest.build.as_ref().expect("build plan").artifact), &runtime);
            std::fs::copy(&artifact, executable)
                .with_context(|| format!("build did not produce {}", artifact.display()))?;
            InstallMethod::Build
        }
        (Plan::Prebuilt(path), Some(executable)) => {
            std::fs::copy(&path, executable)?;
            InstallMethod::Prebuilt
        }
        (Plan::SkillsOnly, _) if manifest.skills.is_empty() => InstallMethod::ContextsOnly,
        (Plan::SkillsOnly, _) => InstallMethod::SkillsOnly,
        _ => bail!(
            "{} has no release for {}, no build command and no prebuilt `{}`",
            manifest.name,
            current_platform(),
            manifest.entrypoint.as_deref().unwrap_or_default()
        ),
    };

    let sha256 = match &executable {
        Some(executable) => {
            make_executable(executable)?;
            hex::encode(Sha256::digest(std::fs::read(executable)?))
        }
        None => content_hash(&prepared)?,
    };
    let mut entry = LockEntry::new(manifest.version.clone(), provenance, sha256);
    entry.contexts = pockets.iter().map(crate::contexts::CheckedPocket::record).collect();
    if let Some(hub) = hub.take() {
        let mut record = hub.record;
        record.installed_tree_hash = crate::treehash::hash_dir(&prepared, &crate::treehash::Limits::default())
            .map_err(|e| anyhow::anyhow!("hashing the installed files: {e}"))?
            .to_string();
        record.declared_permissions = manifest.capability_report();
        record.runtime = Some(crate::registry::RuntimeRecord {
            requires: manifest.brok.as_ref().map(ToString::to_string),
            brok: BROK_VERSION.to_owned(),
        });
        record.sandbox = crate::hub_install::sandbox_record(&manifest, hub.sandbox);
        entry.hub = Some(record);
    }
    let shard = registry.commit(&prepared, manifest, secrets, runtime, entry)?;
    Ok(InstallOutcome { shard, replaced: existing.map(|e| e.manifest.version), method })
}

/// The skills folder `shard.json` declares, reached without any link.
fn skills_folder(src: &Path, dir: &str) -> Result<PathBuf> {
    let missing = || format!("skills directory `{dir}` declared in shard.json does not exist");
    ensure!(std::fs::symlink_metadata(src.join(dir)).is_ok(), missing());
    let folder = path_without_links(src, Path::new(dir))?;
    ensure!(folder.is_dir(), missing());
    Ok(folder)
}

/// Refuses a build artifact the shard itself ships as a link, which a build
/// that writes nothing would turn into a copy of its target. In a clone every
/// link is the shard's, so none may be on the way; in a local folder the
/// developer may keep `target/` elsewhere, so only the artifact is checked.
fn refuse_shipped_link(src: &Path, artifact: &str, runtime: &[String], cloned: bool) -> Result<()> {
    let artifact = with_exe_suffix(PathBuf::from(artifact), runtime);
    if cloned {
        let mut path = src.to_path_buf();
        for component in artifact.components() {
            path.push(component);
            refuse_link(&path)?;
        }
    }
    refuse_link(&src.join(artifact))?;
    Ok(())
}

/// Fails unless this brok is one the shard says it works with (`brok` in
/// `shard.json`; a shard that says nothing is accepted).
pub fn check_compatible(manifest: &ShardManifest) -> Result<()> {
    let Some(requirement) = &manifest.brok else { return Ok(()) };
    let current = semver::Version::parse(BROK_VERSION)?;
    ensure!(
        requirement.matches(&current),
        "{} {} requires brok {requirement}, this is brok {current}",
        manifest.name,
        manifest.version
    );
    Ok(())
}

/// SHA-256 over every file of a directory, in path order (skill-only shards).
/// A link is an error, never followed.
fn content_hash(dir: &Path) -> Result<String> {
    fn collect(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        for (path, is_dir) in read_dir_without_links(dir)? {
            if is_dir { collect(&path, out)? } else { out.push(path) }
        }
        Ok(())
    }
    let mut files = Vec::new();
    collect(dir, &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    for file in files {
        hasher.update(file.strip_prefix(dir).unwrap_or(&file).to_string_lossy().replace('\\', "/").as_bytes());
        hasher.update(std::fs::read(&file)?);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Installs a locally available executable as the given manifest (used by
/// `brok init` for the bundled system agent).
pub fn install_builtin(registry: &Registry, manifest: ShardManifest, binary: &Path) -> Result<InstalledShard> {
    manifest.validate()?;
    check_compatible(&manifest).context("run `brok upgrade`, which installs versions that work together")?;
    let staging = Staging(registry.staging_dir().join(staging_id()));
    let prepared = staging.0.join("install");
    let executable = manifest.entrypoint_path(&prepared).context("a builtin shard must have an entrypoint")?;
    std::fs::create_dir_all(executable.parent().unwrap_or(&prepared))?;
    std::fs::write(prepared.join(MANIFEST_FILE), manifest.to_json_pretty())?;
    std::fs::copy(binary, &executable).with_context(|| format!("copying {}", binary.display()))?;
    make_executable(&executable)?;
    let sha256 = hex::encode(Sha256::digest(std::fs::read(&executable)?));
    let entry = LockEntry::new(manifest.version.clone(), ShardSource::Builtin, sha256);
    registry.commit(&prepared, manifest, Vec::new(), Vec::new(), entry)
}

enum Plan<'m> {
    Release(&'m brok_sdk::manifest::ReleaseAsset),
    Build(Vec<String>),
    Prebuilt(PathBuf),
    SkillsOnly,
    Missing,
}

fn plan<'m>(manifest: &'m ShardManifest, runtime: &[String], src: &Path) -> Plan<'m> {
    let Some(prebuilt) = entrypoint_path(manifest, runtime, src) else { return Plan::SkillsOnly };
    if let Some(asset) = manifest.releases.get(&current_platform()) {
        return Plan::Release(asset);
    }
    if let Some(build) = &manifest.build {
        return Plan::Build(build.command.clone());
    }
    if prebuilt.is_file() { Plan::Prebuilt(prebuilt) } else { Plan::Missing }
}

/// Only remote transports that authenticate the server, plus local paths.
pub fn validate_git_url(url: &str) -> Result<()> {
    ensure!(!url.starts_with('-'), "invalid repository URL `{url}`");
    let allowed = ["https://", "ssh://", "git@", "file://"];
    ensure!(
        allowed.iter().any(|prefix| url.starts_with(prefix)),
        "unsupported repository URL `{url}` (use https://, ssh://, git@host:path or a local directory)"
    );
    Ok(())
}

async fn clone(url: &str, tag: Option<&str>, into: &Path) -> Result<()> {
    let mut command = tokio::process::Command::new("git");
    // Deep workspaces exceed Windows' 260 character limit inside .git.
    command.args(["-c", "core.longpaths=true", "clone", "--depth", "1", "--quiet"]);
    if let Some(tag) = tag {
        ensure!(!tag.starts_with('-'), "invalid tag `{tag}`");
        command.args(["--branch", tag]);
    }
    let output = command.arg("--").arg(url).arg(into).output().await.context("cannot run git")?;
    ensure!(output.status.success(), "git clone failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    Ok(())
}

async fn git_output(dir: &Path, args: &[&str]) -> Result<String> {
    let output = tokio::process::Command::new("git").arg("-C").arg(dir).args(args).output().await?;
    ensure!(output.status.success(), "git {} failed", args.join(" "));
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

async fn run_build(command: &[String], dir: &Path) -> Result<()> {
    let (program, args) = command.split_first().context("empty build command")?;
    let status = tokio::process::Command::new(program)
        .args(args)
        .current_dir(dir)
        .status()
        .await
        .with_context(|| format!("cannot run `{program}`"))?;
    ensure!(status.success(), "build command failed ({status})");
    Ok(())
}

/// Downloads `url` to `target` (through `target.part`), failing unless its
/// SHA-256 matches. `target` is only written once the checksum is good.
pub async fn download_verified(url: &str, expected_sha256: &str, target: &Path) -> Result<()> {
    let response = reqwest::get(url).await?.error_for_status()?;
    let partial = target.with_extension("part");
    let mut file = tokio::fs::File::from_std(brok_core::fsutil::create_replacing(&partial)?);
    let mut hasher = Sha256::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
    }
    file.sync_all().await?;
    drop(file);
    let actual = hex::encode(hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected_sha256) {
        let _ = tokio::fs::remove_file(&partial).await;
        bail!("checksum mismatch for {url}: expected {expected_sha256}, got {actual}");
    }
    tokio::fs::rename(&partial, target).await?;
    Ok(())
}

fn make_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_url_policy() {
        assert!(validate_git_url("https://github.com/brokspace/brok-agent").is_ok());
        assert!(validate_git_url("git@github.com:brokspace/brok-agent.git").is_ok());
        assert!(validate_git_url("http://insecure.example/x").is_err());
        assert!(validate_git_url("--upload-pack=evil").is_err());
    }
}
