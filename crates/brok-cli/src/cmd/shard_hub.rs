//! `brok shard search | info | install | update | verify | publish` for the Shard Hub (`submit` is in `shard_submit`).
//!
//! The Hub is an index and a source of trust evidence. Nothing it says is taken as proof: brok downloads the artifact
//! from the place the Hub lists, checks its digest, reads it as an archive of plain files, shows the permissions with
//! the Hub's verdict and asks, and records all of it in `shards.lock`. See `docs/shards.md` and ADR 0033.

use anyhow::{Context, Result, bail, ensure};
use brok_core::Workspace;
use brok_core::activity::ActivityLog;
use brok_shard::hub::{Coordinate, Hub, HubError, InstallInfo, PackageSummary, Search, Trust};
use brok_shard::hub_install::{self, HubInstallOptions};
use brok_shard::registry::HubRecord;
use brok_shard::{AutoApprove, Consent, InstalledShard, Registry};
use console::style;
use serde_json::{Value, json};

use super::shard::{Command, Prompt};
use crate::ui;

/// Which Hub to ask.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct HubFlags {
    /// The Shard Hub API (default: `BROK_HUB_URL`, else https://hub.brokspace.org/api/v1).
    #[arg(long, value_name = "URL")]
    pub hub: Option<String>,
}

/// Local verification of the signature and provenance of a Hub artifact (off unless one of these is given).
#[derive(Debug, Clone, Default, clap::Args)]
pub struct AttestFlags {
    /// Hub only: verify this Sigstore bundle (or a `.intoto.jsonl` with several) against the artifact, offline, with a
    /// pinned trust root.
    #[arg(long, value_name = "FILE")]
    pub attestation: Option<std::path::PathBuf>,
    /// Hub only: read the artifact's attestations from GitHub's public API (a network read) and verify them.
    #[arg(long)]
    pub verify_attestation: bool,
    /// Hub only: refuse the install unless an attestation of the artifact verified.
    #[arg(long)]
    pub require_attestation: bool,
    /// Hub only: pin this Sigstore `trusted_root.json` instead of the public-good root compiled into brok.
    #[arg(long, value_name = "FILE")]
    pub trusted_root: Option<std::path::PathBuf>,
    /// Hub only: the `owner/repo` that must have signed (for an npm package; GitHub releases use their own repository).
    #[arg(long, value_name = "OWNER/REPO")]
    pub attestation_repository: Option<String>,
}

impl AttestFlags {
    fn given(&self) -> bool {
        self.attestation.is_some()
            || self.verify_attestation
            || self.require_attestation
            || self.trusted_root.is_some()
            || self.attestation_repository.is_some()
    }

    /// For the flags of `brok shard install` on a source that is not a Hub package.
    pub fn refuse_for_other_sources(&self) -> Result<()> {
        ensure!(
            !self.given(),
            "--attestation, --verify-attestation, --require-attestation, --trusted-root and --attestation-repository are for packages of the Shard Hub (namespace/name)"
        );
        Ok(())
    }
}

/// The switches of an install or update.
#[derive(Debug, Clone)]
pub struct Flags {
    pub attest: AttestFlags,
    /// `--expect-digest` (install only).
    pub expect_digest: Option<String>,
    pub yes: bool,
    pub force: bool,
    pub allow_unverified: bool,
    /// `--allow-quarantined` (install only, ADR 0042).
    pub allow_quarantined: bool,
    pub allow_build: bool,
    pub accept_permission_changes: bool,
}

/// `--expect-digest`: `sha256:` and 64 lower case hex digits, the Hub's own spelling of a version digest.
pub fn parse_pin(text: &str) -> std::result::Result<String, String> {
    match brok_shard::hub::parse_digest(text) {
        Ok(_) if text.len() == "sha256:".len() + 64 => Ok(text.to_owned()),
        _ => Err(format!("`{text}` is not a digest: write sha256: and 64 lower case hex digits")),
    }
}

/// `--expect-digest` pins one published version: the source must be `namespace/name@X.Y.Z` of a Hub, not a path, a
/// git URL or `latest`. A usage error (exit 2).
pub fn check_pin_source(source: &str) -> Result<()> {
    let is_hub = Coordinate::looks_like(source) && !std::path::Path::new(source).is_dir();
    if !is_hub {
        return Err(super::UsageError(
            "--expect-digest is for packages of the Shard Hub (namespace/name@version), not for a git URL or a directory".into(),
        )
        .into());
    }
    if Coordinate::parse(source)?.version.is_none() {
        return Err(super::UsageError(
            "--expect-digest needs the version the digest belongs to: write namespace/name@X.Y.Z (not `latest`)".into(),
        )
        .into());
    }
    Ok(())
}

/// Where the Hub URL came from. It decides whether a token may go there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UrlSource {
    /// `--hub`.
    Flag,
    /// `BROK_HUB_URL`.
    Env,
    /// `hub.url` in `brok.yml`: a file in the repository, so never trusted with `BROK_HUB_TOKEN`.
    Config,
    /// The address built into brok.
    Default,
}

impl UrlSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Flag => "from --hub",
            Self::Env => "from BROK_HUB_URL",
            Self::Config => "from hub.url in brok.yml",
            Self::Default => "the default",
        }
    }
}

/// The Hub a command talks to.
#[derive(Debug, Clone)]
pub struct Target {
    pub url: String,
    pub source: UrlSource,
}

/// `--hub`, else `BROK_HUB_URL`, else `hub.url` of the workspace we are in, else the built-in address.
pub fn target(flags: &HubFlags) -> Target {
    let cwd = std::env::current_dir().unwrap_or_default();
    resolve_target(&cwd, flags.hub.as_deref(), std::env::var(brok_shard::hub::ENV_URL).ok().as_deref())
}

/// [`target`] for the workspace at `cwd` (what `-C` selected), not the process's current directory.
pub fn target_in(cwd: &std::path::Path, flags: &HubFlags) -> Target {
    resolve_target(cwd, flags.hub.as_deref(), std::env::var(brok_shard::hub::ENV_URL).ok().as_deref())
}

fn resolve_target(cwd: &std::path::Path, flag: Option<&str>, env: Option<&str>) -> Target {
    if let Some(url) = flag {
        return Target { url: url.to_owned(), source: UrlSource::Flag };
    }
    if let Some(url) = env.filter(|v| !v.trim().is_empty()) {
        return Target { url: url.to_owned(), source: UrlSource::Env };
    }
    if let Some(url) = Workspace::discover(cwd).ok().and_then(|w| w.config().hub.url.clone()) {
        return Target { url, source: UrlSource::Config };
    }
    Target { url: brok_shard::hub::DEFAULT_URL.to_owned(), source: UrlSource::Default }
}

/// A token and where it was found.
#[derive(Debug, Clone)]
pub struct Credential {
    pub token: String,
    pub source: TokenSource,
}

/// Where a token came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenSource {
    /// `BROK_HUB_TOKEN`.
    Env,
    /// Stored by `brok hub login`.
    Stored,
}

impl TokenSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Env => "the environment (BROK_HUB_TOKEN)",
            Self::Stored => "this machine's keyring or encrypted file",
        }
    }
}

/// The name of the stored token of one Hub: `hub-token.<host>` (and `_<port>`), a valid secret name.
pub fn secret_name(url: &str) -> Result<String> {
    let parsed = reqwest::Url::parse(url).with_context(|| format!("`{url}` is not a URL"))?;
    let host = parsed.host_str().context("the Hub URL has no host")?;
    let mut name = format!("hub-token.{}", host.to_ascii_lowercase());
    if let Some(port) = parsed.port() {
        name.push_str(&format!("_{port}"));
    }
    let name: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_') { c } else { '_' }).collect();
    ensure!(brok_core::secrets::valid_name(&name), "the Hub URL is too long to name a stored token");
    Ok(name)
}

/// The token to send to `target`. `BROK_HUB_TOKEN` wins, except for a Hub named in `brok.yml`: a repository must not
/// be able to point your credentials elsewhere, so that case is refused in words. Otherwise the token `brok hub login`
/// stored for exactly this Hub, if any.
pub fn credential(target: &Target, store: &brok_core::secrets::SecretStore) -> Result<Option<Credential>> {
    let env = std::env::var(brok_shard::hub::ENV_TOKEN).ok().filter(|t| !t.trim().is_empty());
    if let Some(token) = env {
        ensure!(
            target.source != UrlSource::Config,
            "{} is set, but the Hub {} comes from hub.url in brok.yml, a file in this repository, and a token from your \
             environment is not sent where a repository points. If you mean this Hub, say so: add `--hub {}`.",
            brok_shard::hub::ENV_TOKEN,
            target.url,
            target.url
        );
        return Ok(Some(Credential { token: token.trim().to_owned(), source: TokenSource::Env }));
    }
    let name = secret_name(&target.url)?;
    Ok(store
        .get(&brok_core::secrets::SecretScope::Global, &name)?
        .map(|token| Credential { token, source: TokenSource::Stored }))
}

/// A Hub failure in words that say what to do next.
pub fn explain(error: anyhow::Error, target: &Target, hub: &Hub) -> anyhow::Error {
    let site = hub.site_url();
    match error.downcast_ref::<HubError>() {
        Some(HubError::Api { status: 401, .. }) => anyhow::anyhow!(
            "the Hub at {} does not accept this token: it is invalid, expired or revoked. Create a new one on {site}/dashboard/tokens and run `brok hub login`.",
            target.url
        ),
        Some(HubError::Api { code, message, .. }) if code == "insufficient_scope" => anyhow::anyhow!(
            "this token is not allowed to do that ({message}). Create a token with the scope it needs on {site}/dashboard/tokens and run `brok hub login`."
        ),
        Some(HubError::Api { code, .. }) if code == "session_required" => {
            anyhow::anyhow!("the Hub wants a signed-in browser session for this, not an access token: open {site}")
        }
        Some(HubError::Api { status: 429, .. }) => {
            anyhow::anyhow!("the Hub is rate limiting this client: wait a minute and try again ({error})")
        }
        Some(HubError::Unreachable { reason, .. }) => anyhow::anyhow!(
            "cannot reach the Hub at {}: {reason}. Check your network and the Hub URL (`brok hub status`); nothing was changed.",
            target.url
        ),
        _ => error,
    }
}

fn client(flags: &HubFlags) -> Result<Hub> {
    let target = target(flags);
    if target.source == UrlSource::Config {
        ui::note(&format!("Hub {} (from hub.url in brok.yml)", ui::printable(&target.url)));
    }
    Hub::new(Some(&target.url))
}

/// The Hub and the token to publish with, or the words saying how to get one.
fn authenticated_client(flags: &HubFlags) -> Result<(Hub, Target)> {
    let target = target(flags);
    let store = brok_core::secrets::SecretStore::open()?;
    let credential = credential(&target, &store)?;
    let hub = Hub::with_token(&target.url, credential.map(|c| c.token))?;
    Ok((hub, target))
}

/// `trust` as a few words: what the Hub has evidence for, never "safe".
fn trust_words(trust: &Trust) -> String {
    if trust.blocked {
        return "BLOCKED".to_owned();
    }
    if trust.quarantined {
        return "QUARANTINED".to_owned();
    }
    let present: Vec<&str> = trust.signals.iter().filter(|s| s.present).map(|s| s.key.as_str()).collect();
    match (trust.unverified, present.is_empty()) {
        (true, _) | (_, true) => "unverified".to_owned(),
        _ => present.join(", "),
    }
}

fn summary_line(p: &PackageSummary) -> String {
    format!(
        "{}  {}  [{}]  {}",
        style(format!("{}/{}", ui::printable(&p.namespace), ui::printable(&p.name))).cyan().bold(),
        ui::printable(p.latest_version.as_deref().unwrap_or("-")),
        ui::printable(&p.content_types.join(",")),
        ui::printable(&trust_words(&p.trust)),
    )
}

pub async fn search(command: Command) -> Result<()> {
    let Command::Search { query, types, limit, cursor, json, hub } = command else { unreachable!() };
    ensure!((1..=50).contains(&limit), "--limit is between 1 and 50");
    let hub = client(&hub)?;
    let page = hub
        .search(&Search { query: Some(query.join(" ")), types, limit: Some(limit), cursor })
        .await
        .with_context(|| format!("searching {}", hub.base_url()))?;
    if json {
        println!("{}", ui::printable_json(&serde_json::to_string_pretty(&page)?));
        return Ok(());
    }
    if page.items.is_empty() {
        println!("No packages found.");
    }
    for package in &page.items {
        println!("{}", summary_line(package));
        if !package.description.is_empty() {
            println!("    {}", style(ui::printable(&package.description)).dim());
        }
    }
    if !page.items.is_empty() {
        ui::hint(
            "`brok shard info namespace/name` shows the verdict and what was checked; the trust words are signals the Hub has evidence for, not a promise that a package is safe.",
        );
    }
    if let Some(next) = &page.next_cursor {
        ui::hint(&format!("more results: add --cursor {}", ui::printable(next)));
    }
    Ok(())
}

fn print_verdict(info: &InstallInfo) {
    let policy = &info.policy;
    println!(
        "verdict:     {} ({}, {} {})",
        ui::printable(&policy.decision),
        ui::printable(&policy.tier),
        ui::printable(&policy.ruleset.id),
        ui::printable(&policy.ruleset.version)
    );
    for reason in &policy.reasons {
        println!(
            "             {} ({}): {}",
            ui::printable(&reason.severity),
            ui::printable(&reason.code),
            ui::printable(&reason.message)
        );
    }
    let e = &info.evidence;
    println!(
        "evidence:    checker {} ruleset {}: {}; signature {}; provenance {}",
        ui::printable(e.checker_version.as_deref().unwrap_or("-")),
        ui::printable(e.ruleset_version.as_deref().unwrap_or("-")),
        ui::printable(e.verdict.as_deref().unwrap_or("not run")),
        if e.signature_verified { "verified" } else { "not verified" },
        if e.provenance_verified { "verified" } else { "not verified" },
    );
    println!(
        "publisher:   {} ({}): the Hub's word about who published it, not a claim that it is safe",
        ui::printable(&info.namespace),
        ui::printable(&info.publisher_words())
    );
    println!(
        "moderation:  package {}, version {}",
        ui::printable(&info.package_moderation),
        ui::printable(&info.version_moderation)
    );
}

/// `brok shard versions namespace/name`: every published version, newest first.
pub async fn versions(name: &str, json: bool, flags: &HubFlags) -> Result<()> {
    let coordinate = Coordinate::parse(name)?;
    ensure!(
        coordinate.version.is_none(),
        "give the package without a version: `{}/{}`",
        coordinate.namespace,
        coordinate.name
    );
    let hub = client(flags)?;
    let package = hub.package(&coordinate.namespace, &coordinate.name).await?;
    if json {
        let list: Vec<Value> = package
            .versions
            .iter()
            .map(|v| {
                serde_json::json!({
                    "version": v.version, "published_at": v.published_at, "digest": v.digest, "tags": v.tags,
                    "moderation": v.moderation, "runtime_compat": v.runtime_compat,
                })
            })
            .collect();
        let out = serde_json::json!({
            "schema": 1, "namespace": coordinate.namespace, "name": coordinate.name, "versions": list,
        });
        println!("{}", ui::printable_json(&serde_json::to_string_pretty(&out)?));
        return Ok(());
    }
    if package.versions.is_empty() {
        println!(
            "{}/{} has no published version.",
            ui::printable(&coordinate.namespace),
            ui::printable(&coordinate.name)
        );
        return Ok(());
    }
    for v in &package.versions {
        let tags = if v.tags.is_empty() { String::new() } else { format!("  [{}]", v.tags.join(", ")) };
        let state = match v.moderation.as_deref() {
            Some(m) if m != "active" => format!("  ({m})"),
            _ => String::new(),
        };
        println!(
            "{:<14} {}{}{}",
            ui::printable(&v.version),
            ui::printable(v.published_at.as_deref().map(|d| d.get(..10).unwrap_or(d)).unwrap_or("-")),
            ui::printable(&tags),
            ui::printable(&state)
        );
    }
    Ok(())
}

pub async fn info(name: &str, flags: &HubFlags) -> Result<()> {
    let coordinate = Coordinate::parse(name)?;
    let hub = client(flags)?;
    let package = hub.package(&coordinate.namespace, &coordinate.name).await?;
    println!("{}", summary_line(&package.summary));
    if !package.summary.description.is_empty() {
        println!("{}", ui::printable(&package.summary.description));
    }
    for (label, value) in [
        ("license", package.summary.license.as_deref()),
        ("homepage", package.homepage.as_deref()),
        ("repository", package.repository_url.as_deref()),
    ] {
        if let Some(value) = value {
            println!("{label:<12} {}", ui::printable(value));
        }
    }
    for line in pocket_lines(package.latest.as_ref()) {
        println!("{}", ui::printable(&line));
    }
    let versions: Vec<_> = package.versions.iter().take(10).map(|v| v.version.as_str()).collect();
    println!("versions:    {}", ui::printable(&versions.join(", ")));
    println!();
    match hub.install_info(&coordinate, None).await {
        Ok(install) => {
            println!(
                "{}",
                style(format!("{} {}", ui::printable(&install.name), ui::printable(&install.version))).bold()
            );
            print_verdict(&install);
            for source in &install.sources {
                println!(
                    "artifact:    {} {} {}{}",
                    ui::printable(&source.provider),
                    ui::printable(&source.reference),
                    ui::printable(&source.digest),
                    source.platform.as_deref().map(|p| format!(" ({})", ui::printable(p))).unwrap_or_default()
                );
            }
            println!();
            if brok_shard::hub::is_quarantined(&install) {
                println!(
                    "{}",
                    style("QUARANTINED: the Hub's moderators are reviewing this and have not found it safe.")
                        .yellow()
                        .bold()
                );
                ui::hint(&format!(
                    "refused by default. If you accept the risk, run this in a terminal: brok shard install {}/{}@{} --allow-quarantined (it asks you once to type the package name, which also acknowledges any warnings it lists; see {})",
                    install.namespace,
                    install.name,
                    install.version,
                    brok_shard::hub::QUARANTINE_DOCS
                ));
            } else {
                ui::hint(&format!(
                    "install: brok shard install {}/{}@{}",
                    install.namespace, install.name, install.version
                ));
            }
            ui::hint(
                "The permissions are shown, from the downloaded files, when you install. A verdict says which published rules the evidence meets; it is not a claim that the package is safe.",
            );
        }
        Err(e) => println!("No installable version: {}", ui::printable(&format!("{e:#}"))),
    }
    Ok(())
}

pub(super) fn options(workspace: &Workspace, flags: &Flags, interactive: bool) -> HubInstallOptions {
    HubInstallOptions {
        force: flags.force,
        allow_unverified: flags.allow_unverified,
        allow_unverified_publishers: workspace.config().hub.allow_unverified_publishers.clone(),
        allow_build: flags.allow_build,
        allow_quarantined: flags.allow_quarantined,
        // `--yes --allow-quarantined`: no terminal question, and the report says so.
        acknowledge_by_flags: flags.allow_quarantined && flags.yes,
        // In a terminal with no `--yes` (with `--allow-quarantined`), the typed question also acknowledges the warnings beside the quarantine
        // (ADR 0042, amended): one question, no second flag. `--yes` keeps both flags explicit.
        guided_quarantine: !flags.yes && interactive,
        expect_digest: flags.expect_digest.clone(),
        // A person at the prompt reads the change; `--yes` does not approve it.
        allow_widening: flags.accept_permission_changes || (!flags.yes && interactive),
        sandbox: workspace.config().runtime.shard_sandbox,
        attest: brok_shard::attestation::AttestOptions {
            bundle: flags.attest.attestation.clone(),
            fetch_github: flags.attest.verify_attestation,
            require: flags.attest.require_attestation,
            trusted_root: flags.attest.trusted_root.clone(),
            repository: flags.attest.attestation_repository.clone(),
            github_api: None,
        },
        ..HubInstallOptions::default()
    }
}

pub async fn install(
    workspace: &Workspace,
    registry: &Registry,
    activity: &ActivityLog,
    flags: &HubFlags,
    source: &str,
    switches: Flags,
) -> Result<()> {
    let coordinate = Coordinate::parse(source)?;
    let hub = client(flags)?;
    let report = Some(target(flags));
    let prompt = Prompt { mode: workspace.config().runtime.shard_sandbox };
    let consent: &dyn Consent = if switches.yes {
        &AutoApprove
    } else if ui::interactive() {
        &prompt
    } else {
        bail!("not a terminal: pass --yes to approve the package's capabilities");
    };
    let options = options(workspace, &switches, ui::interactive());
    install_one(
        workspace,
        registry,
        activity,
        &hub,
        &coordinate,
        options,
        consent,
        if switches.yes { "--yes" } else { "asked" },
        report.as_ref(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn install_one(
    workspace: &Workspace,
    registry: &Registry,
    activity: &ActivityLog,
    hub: &Hub,
    coordinate: &Coordinate,
    options: HubInstallOptions,
    consent: &dyn Consent,
    approval: &str,
    report: Option<&Target>,
) -> Result<()> {
    let options_pinned = options.expect_digest.is_some();
    let done = hub_install::install_from_hub(registry, hub, coordinate, options, consent, &|line| ui::step(line))
        .await
        .inspect_err(|e| {
            activity.record(
                "install_failed",
                &coordinate.name,
                json!({ "hub": hub.base_url(), "error": format!("{e:#}") }),
            )
        })?;
    let record = done.outcome.shard.lock.as_ref().and_then(|l| l.hub.as_ref());
    let extra = activity_extra(record, options_pinned);
    super::shard::finish_install(workspace, activity, &done.outcome, approval, extra)?;
    if let Some(target) = report
        && report_install(workspace, target, hub, &done.info, "cli").await
    {
        ui::hint(&format!(
            "rate it: brok shard vote {}/{}@{} up|down",
            ui::printable(&done.info.namespace),
            ui::printable(&done.info.name),
            ui::printable(&done.info.version)
        ));
    }
    if let Some(record) = record {
        ui::hint(&format!(
            "verdict {} ({}); artifact {}; permissions {}",
            ui::printable(&record.verdict.decision),
            ui::printable(&record.verdict.tier),
            ui::printable(&record.artifact.digest),
            ui::printable(&record.sandbox.detail)
        ));
    }
    Ok(())
}

/// Turns off install reports to the Hub when set to `0`, `false`, `no` or `off`.
pub const ENV_REPORT: &str = "BROK_HUB_REPORT_INSTALLS";

/// Why install reports are off, if they are: the first of `BROK_HUB_REPORT_INSTALLS`, the user configuration
/// (`brok hub reports off`) and `hub.report_installs` in `brok.yml` that turns them off. Any off wins; there is no
/// way for one of them to turn on what another turned off (brokspace/brok#600).
pub(super) fn reports_off_by(workspace_config: Option<&brok_core::BrokConfig>) -> Option<&'static str> {
    let env_off = std::env::var(ENV_REPORT)
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"));
    if env_off {
        return Some("env");
    }
    let user = brok_core::user::UserConfig::load();
    if user.hub.and_then(|hub| hub.report_installs) == Some(false) {
        return Some("user");
    }
    workspace_config.filter(|config| config.hub.report_installs == Some(false)).map(|_| "brok.yml")
}

/// Whether an install from `target` is reported to it (Hub ADR 0025, brokspace/brok#600): not when the Hub comes
/// from `hub.url` in `brok.yml` (a repository does not choose where brok reports, as for one-click installs, ADR
/// 0041), nor when [`ENV_REPORT`], the user configuration or `hub.report_installs: false` turns it off.
pub(super) fn reporting(workspace: &Workspace, target: &Target) -> bool {
    target.source != UrlSource::Config && reports_off_by(Some(workspace.config())).is_none()
}

/// The Hub to report an update to: `url`, when it is the Hub brok would use anyway without `brok.yml` choosing it.
fn report_target(flags: &HubFlags, url: &str) -> Option<Target> {
    let target = target(flags);
    (target.url.trim_end_matches('/') == url.trim_end_matches('/')).then_some(target)
}

/// Tells the Hub about a verified install, best effort: a failure is one line on stderr and never fails the install.
/// The receipt the Hub returns is a bearer secret, kept in the local secret store (keyring or encrypted file), never
/// in `shards.lock`, which a repository may commit. Returns whether a receipt is kept, so a vote is possible.
pub(super) async fn report_install(
    workspace: &Workspace,
    target: &Target,
    hub: &Hub,
    info: &InstallInfo,
    client: &str,
) -> bool {
    if !reporting(workspace, target) {
        return false;
    }
    let report = match hub.report_install(&info.namespace, &info.name, &info.version, client).await {
        Ok(report) => report,
        Err(e) => {
            ui::note(&format!(
                "the install was not reported to the Hub ({}); nothing else changes",
                ui::printable(&format!("{e:#}"))
            ));
            return false;
        }
    };
    let Some(receipt) = report.receipt.filter(|r| r.starts_with("bhr1.") && r.len() < 1024) else { return false };
    let name = brok_shard::hub::receipt_name(&hub.base_url(), &info.namespace, &info.name, &info.version);
    let stored = brok_core::secrets::SecretStore::open()
        .and_then(|store| store.set(&brok_core::secrets::SecretScope::Global, &name, &receipt).map(|_| ()));
    if let Err(e) = stored {
        ui::note(&format!("the Hub's voting receipt was not kept ({e}); you cannot vote on this version from here"));
        return false;
    }
    true
}

/// `brok shard vote namespace/name@X.Y.Z up|down|none`: with the receipt kept when that version was installed.
pub async fn vote(coordinate: &str, vote: &str, json_out: bool, flags: &HubFlags) -> Result<()> {
    ensure!(matches!(vote, "up" | "down" | "none"), "the vote is `up`, `down` or `none` (to take it back)");
    let coordinate = Coordinate::parse(coordinate)?;
    let version = coordinate
        .version
        .as_ref()
        .context("name the exact version you installed: namespace/name@X.Y.Z (`brok shard info <shard>` shows it)")?
        .to_string();
    let target = target(flags);
    let hub = Hub::new(Some(&target.url))?;
    let name = brok_shard::hub::receipt_name(&hub.base_url(), &coordinate.namespace, &coordinate.name, &version);
    let store = brok_core::secrets::SecretStore::open()?;
    let receipt = store.get(&brok_core::secrets::SecretScope::Global, &name)?.with_context(|| {
        format!(
            "no voting receipt for {coordinate} from {} on this machine: only an install from that Hub with install              reports on gives one (`brok shard install {}/{}@{version}`)",
            target.url, coordinate.namespace, coordinate.name
        )
    })?;
    let result =
        hub.vote(&coordinate.namespace, &coordinate.name, &version, &receipt, vote).await.map_err(|e| match e
            .downcast_ref::<HubError>()
        {
            Some(HubError::Api { status: 401, .. }) => anyhow::anyhow!(
                "the Hub no longer accepts the receipt of this install (it expires 180 days after the install, or the \
                 Hub replaced its key): install the version again to vote"
            ),
            Some(HubError::Api { code, .. }) if code == "votes_unconfigured" => {
                anyhow::anyhow!("this Hub does not take votes yet")
            }
            _ => explain(e, &target, &hub),
        })?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "schema": 1, "vote": result.vote, "stats": result.stats }))?
        );
    } else {
        ui::success(&format!(
            "vote {} recorded for {coordinate}: {} installs, {} up, {} down",
            ui::printable(&result.vote),
            result.stats.installs,
            result.stats.upvotes,
            result.stats.downvotes
        ));
    }
    Ok(())
}

/// What the activity log records of a Hub install, besides what every install records.
pub(super) fn activity_extra(record: Option<&HubRecord>, pinned: bool) -> Value {
    json!({ "hub": record.map(|r| json!({
        "url": r.url,
        "package": format!("{}/{}", r.namespace, r.package),
        "artifact": r.artifact.digest,
        "tree_hash": r.tree_hash,
        "decision": r.verdict.decision,
        "accepted_unverified": r.verdict.accepted_unverified,
        "quarantined_acknowledged": r.verdict.quarantined_acknowledged,
        "sandbox": r.sandbox.status,
        "pinned": pinned,
    })) })
}

/// The Hub records of the installed shards, for `update` and `verify`.
fn hub_shards(registry: &Registry, name: Option<&str>) -> Result<Vec<InstalledShard>> {
    let shards = registry.list()?;
    if let Some(name) = name {
        let Some(shard) = shards.into_iter().find(|s| s.manifest.name == name) else {
            bail!("shard `{name}` is not installed");
        };
        return Ok(vec![shard]);
    }
    Ok(shards)
}

fn hub_record(shard: &InstalledShard) -> Option<&HubRecord> {
    shard.lock.as_ref()?.hub.as_ref()
}

pub async fn update(
    workspace: &Workspace,
    registry: &Registry,
    activity: &ActivityLog,
    flags: &HubFlags,
    name: Option<&str>,
    check: bool,
    switches: Flags,
) -> Result<()> {
    let mut targets = hub_shards(registry, name)?;
    if name.is_some() {
        ensure!(
            targets.iter().all(|s| hub_record(s).is_some()),
            "`{}` was not installed from the Shard Hub: update it the way it was installed",
            name.unwrap_or_default()
        );
    } else {
        targets.retain(|s| hub_record(s).is_some());
    }
    if targets.is_empty() {
        println!("No shards installed from the Shard Hub.");
        return Ok(());
    }
    let prompt = Prompt { mode: workspace.config().runtime.shard_sandbox };
    let mut failures = 0;
    for shard in targets {
        let record = hub_record(&shard).expect("filtered above");
        // The Hub it came from, unless one is named.
        let hub = Hub::new(Some(flags.hub.as_deref().unwrap_or(&record.url)))?;
        let label = ui::printable(&shard.manifest.name);
        let newer = match hub_install::newer_version(&hub, &shard).await {
            Ok(newer) => newer,
            Err(e) => {
                ui::warn(&format!("{label}: cannot ask the Hub: {e:#}"));
                failures += 1;
                continue;
            }
        };
        let Some((coordinate, info)) = newer else {
            println!("{label} {} is up to date", shard.manifest.version);
            continue;
        };
        if check {
            println!(
                "{label} {} -> {} (verdict {}, {})",
                shard.manifest.version,
                ui::printable(&info.version),
                ui::printable(&info.policy.decision),
                ui::printable(&info.policy.tier)
            );
            continue;
        }
        let consent: &dyn Consent = if switches.yes {
            &AutoApprove
        } else if ui::interactive() {
            &prompt
        } else {
            bail!("not a terminal: pass --yes to approve updates");
        };
        let approval = if switches.yes { "--yes" } else { "asked" };
        let report = report_target(flags, &hub.base_url());
        let result = install_one(
            workspace,
            registry,
            activity,
            &hub,
            &coordinate,
            options(workspace, &switches, ui::interactive()),
            consent,
            approval,
            report.as_ref(),
        )
        .await;
        if let Err(e) = result {
            ui::warn(&format!("{label}: not updated: {e:#}"));
            failures += 1;
        }
    }
    ensure!(failures == 0, "{failures} update(s) did not happen; nothing was changed for them");
    Ok(())
}

pub async fn verify(
    registry: &Registry,
    flags: &HubFlags,
    name: Option<&str>,
    online: bool,
    as_json: bool,
) -> Result<()> {
    let shards = hub_shards(registry, name)?;
    if shards.is_empty() {
        println!("No shards installed.");
        return Ok(());
    }
    let mut problems = 0;
    let mut out = Vec::new();
    for shard in &shards {
        let mut findings = hub_install::verify_installed(shard);
        if online {
            match hub_record(shard) {
                Some(record) => {
                    let hub = Hub::new(Some(flags.hub.as_deref().unwrap_or(&record.url)))?;
                    match hub_install::verify_online(&hub, shard).await {
                        Ok(more) => findings.extend(more),
                        Err(e) => findings.push(hub_install::Finding {
                            problem: true,
                            message: format!("cannot ask the Hub: {e:#}"),
                        }),
                    }
                }
                None => findings.push(hub_install::Finding {
                    problem: false,
                    message: "not installed from the Hub: nothing to ask it".into(),
                }),
            }
        }
        problems += findings.iter().filter(|f| f.problem).count();
        if as_json {
            out.push(json!({
                "shard": shard.manifest.name,
                "version": shard.manifest.version.to_string(),
                "ok": findings.iter().all(|f| !f.problem),
                "findings": findings.iter().map(|f| json!({ "problem": f.problem, "message": f.message })).collect::<Vec<_>>(),
            }));
        } else {
            println!("{} {}", style(ui::printable(&shard.manifest.name)).cyan().bold(), shard.manifest.version);
            for finding in &findings {
                let mark = if finding.problem { style("✗").red() } else { style("✓").green() };
                println!("  {mark} {}", ui::printable(&finding.message));
            }
        }
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&Value::Array(out))?);
    }
    ensure!(problems == 0, "{problems} problem(s) found");
    Ok(())
}

/// What `brok shard info` adds for a shard that came from the Hub.
pub fn print_record(hub: &HubRecord) {
    println!(
        "hub:     {}/{} at {}",
        ui::printable(&hub.namespace),
        ui::printable(&hub.package),
        ui::printable(&hub.url)
    );
    println!("artifact {} ({})", ui::printable(&hub.artifact.digest), ui::printable(&hub.artifact.provider));
    println!("tree:    {}", ui::printable(&hub.tree_hash));
    println!(
        "verdict: {} ({}, {} {}){}",
        ui::printable(&hub.verdict.decision),
        ui::printable(&hub.verdict.tier),
        ui::printable(&hub.verdict.ruleset),
        ui::printable(&hub.verdict.ruleset_version),
        match (hub.verdict.accepted_unverified, hub.verdict.quarantined_acknowledged.is_some()) {
            (true, true) => ", warnings accepted together with the quarantine",
            (true, false) => ", installed with --allow-unverified",
            _ => "",
        }
    );
    if let Some(at) = &hub.verdict.quarantined_acknowledged {
        println!(
            "         installed while quarantined on the Hub (under review, not found safe); acknowledged at {} with --allow-quarantined",
            ui::printable(at)
        );
    }
    match &hub.attestation {
        Some(a) if a.status == "verified" => println!(
            "signed:  verified when installed: {} (commit {}){}",
            ui::printable(a.signer.as_deref().unwrap_or("?")),
            ui::printable(a.commit.as_deref().unwrap_or("not stated")),
            if a.provenance_verified { ", build provenance verified" } else { ", no build provenance" }
        ),
        Some(a) => println!("signed:  NOT verified ({})", ui::printable(a.reason.as_deref().unwrap_or("not checked"))),
        None => println!("signed:  not checked locally (use --verify-attestation when installing)"),
    }
    if let Some(checker) = &hub.checker {
        println!(
            "checker: {} (ruleset {}): {}{}",
            ui::printable(checker.version.as_deref().unwrap_or("?")),
            ui::printable(checker.ruleset_version.as_deref().unwrap_or("?")),
            ui::printable(checker.verdict.as_deref().unwrap_or("?")),
            if checker.verified { ", from a signed statement" } else { ", as the Hub reported it" }
        );
    }
    if let Some(commit) = &hub.source_commit {
        println!("commit:  {}", ui::printable(commit));
    }
    if let Some(runtime) = &hub.runtime {
        println!(
            "brok:    {} installed it; the shard asks for {}",
            ui::printable(&runtime.brok),
            ui::printable(runtime.requires.as_deref().unwrap_or("any version"))
        );
    }
    if let Some(publisher) = &hub.publisher {
        println!(
            "publisher: {}{}",
            match (publisher.verified, publisher.trusted) {
                (true, true) => "verified and trusted on the Hub",
                (true, false) => "verified, not trusted on the Hub",
                (false, true) => "trusted, not verified on the Hub",
                (false, false) => "neither verified nor trusted on the Hub",
            },
            if publisher.accepted_by_policy { ", installed through hub.allow_unverified_publishers" } else { "" }
        );
    }
    if let Some(local) = &hub.local_verdict {
        println!(
            "policy:  reproduced locally as `{}` (hub-policy {}){}",
            ui::printable(&local.decision),
            ui::printable(&local.ruleset_version),
            if local.matches_hub { "" } else { ", NOT the Hub's decision" }
        );
    }
    println!(
        "sandbox: {} when installed (files {}, network {}, programs {}); {}",
        ui::printable(&hub.sandbox.status),
        ui::printable(&hub.sandbox.files),
        ui::printable(&hub.sandbox.network),
        ui::printable(&hub.sandbox.process),
        ui::printable(&hub.sandbox.detail)
    );
}

/// `github:owner/repo`, `npm:package`, `crates:name`, `pypi:name`, `maven:group:artifact` or `go:module/path`, as the Hub's
/// provider and external id. The Hub checks the id for its provider: the shape of a name is the registry's.
fn parse_source(text: &str) -> Result<(&'static str, String)> {
    let (provider, id) = text
        .split_once(':')
        .with_context(|| format!("`{text}` is not `provider:id` (github, npm, crates, pypi, maven or go)"))?;
    ensure!(!id.is_empty() && !id.contains(char::is_whitespace), "`{text}` has no valid name after the colon");
    match provider {
        "github" => {
            ensure!(
                id.split('/').count() == 2 && id.split('/').all(|p| !p.is_empty()),
                "a GitHub source is `github:owner/repository`"
            );
            Ok(("github_releases", id.to_owned()))
        }
        "npm" => Ok(("npm", id.to_owned())),
        "crates" => Ok(("crates_io", id.to_owned())),
        "pypi" => Ok(("pypi", id.to_owned())),
        "maven" => Ok(("maven", id.to_owned())),
        "go" => Ok(("go", id.to_owned())),
        other => bail!("unknown source `{other}`: use github, npm, crates, pypi, maven or go"),
    }
}

/// The Hub type a shard is published as: `shard` when it runs a process, `context` for a contexts-only shard (ADR
/// 0045), `skill` otherwise.
fn content_type(manifest: &brok_sdk::ShardManifest) -> &'static str {
    if manifest.has_process() {
        "shard"
    } else if !manifest.contexts.is_empty() && manifest.skills.is_empty() {
        "context"
    } else {
        "skill"
    }
}

/// What the Hub shows for a stored type; an unknown one (from a newer Hub) is shown as the raw value.
fn type_label(value: &str) -> &str {
    match value {
        "skill" => "Agent Skills",
        "agent" => "Agent Profile",
        "shard" => "Agent Tools",
        "context" => "Pocket Context",
        "integration" => "Connectors",
        other => other,
    }
}

/// The pockets the Hub lists for the latest version (`latest.pockets`), one line each; nothing when it sends none.
fn pocket_lines(latest: Option<&Value>) -> Vec<String> {
    let Some(pockets) = latest.and_then(|l| l.get("pockets")).and_then(Value::as_array) else { return Vec::new() };
    pockets
        .iter()
        .filter_map(|p| {
            let name = p.get("name")?.as_str()?;
            let topics: Vec<&str> =
                p.get("topics").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
            let number = |key: &str| p.get(key).and_then(Value::as_u64).map_or("?".to_owned(), |n| n.to_string());
            let topics = if topics.is_empty() { String::new() } else { format!(", topics: {}", topics.join(", ")) };
            Some(format!(
                "pocket:      {name} ({} items, ~{} tokens, budget {}{topics})",
                number("items"),
                number("tokens"),
                number("budgetTokens")
            ))
        })
        .collect()
}

pub async fn publish(command: Command) -> Result<()> {
    let Command::Publish {
        path,
        namespace,
        source,
        new,
        package_type,
        categories,
        license,
        accept_terms,
        tags,
        dry_run,
        yes,
        hub: flags,
    } = command
    else {
        unreachable!()
    };
    let (provider, external_id) = parse_source(&source)?;
    ensure!(
        Coordinate::looks_like(&format!("{namespace}/xx")),
        "`{namespace}` is not a publisher namespace (lowercase letters, digits and single dashes)"
    );
    for tag in &tags {
        ensure!(
            ["latest", "stable", "beta"].contains(&tag.as_str()),
            "`{tag}` is not a version tag (latest, stable, beta)"
        );
    }
    // The same static checks as `brok shard new`: nothing in the folder is run.
    let report = brok_skills::check::shard(&path, None);
    ui::validation(&path.display().to_string(), &report);
    ensure!(report.ok, "the shard does not pass its checks: fix them before publishing");
    let declared = brok_shard::manifest::load(&path)?;
    let manifest = &declared.manifest;
    let raw: Value =
        serde_json::from_str(std::fs::read_to_string(path.join("shard.json"))?.trim_start_matches('\u{feff}'))?;
    let readme = ["README.md", "readme.md"]
        .iter()
        .find_map(|name| std::fs::read_to_string(path.join(name)).ok())
        .map(|text| text.chars().take(100_000).collect::<String>());
    // A contexts shard publishes only pockets that pass `brok pocket check` and match their shipped models.
    let pockets = if manifest.contexts.is_empty() {
        Vec::new()
    } else {
        brok_shard::contexts::check(&path, &manifest.contexts)
            .context("the pocket contexts do not pass `brok pocket check`: fix them before publishing")?
    };
    let content_type = match package_type.as_deref() {
        Some(t) => {
            ensure!(
                PACKAGE_TYPES.contains(&t),
                "`{t}` is not a package type (shard, skill, agent, context, integration)"
            );
            t
        }
        None => content_type(manifest),
    };
    ensure!(categories.len() <= 3, "at most 3 categories (got {})", categories.len());

    let mut package = json!({
        "name": manifest.name,
        "displayName": manifest.name.chars().take(80).collect::<String>(),
        "description": manifest.description.chars().take(500).collect::<String>(),
        "contentTypes": [content_type],
    });
    if let Some(license) = license.as_ref().or(manifest.license.as_ref()) {
        package["license"] = json!(license);
    }
    if !categories.is_empty() {
        package["categories"] = json!(categories);
    }
    if provider == "github_releases" {
        package["repository"] = json!(external_id);
    }
    let mut version = json!({
        "version": manifest.version.to_string(),
        "source": { "provider": provider, "externalId": external_id },
        "meta": { "manifest": raw },
    });
    // A shard without permissions (skills only) sends no `permissions` key: the Hub accepts an absent key, not null.
    if let Some(permissions) = raw.get("permissions").filter(|p| !p.is_null()) {
        version["meta"]["permissions"] = permissions.clone();
    }
    if !tags.is_empty() {
        version["tags"] = json!(tags);
    }
    if let Some(readme) = readme {
        version["meta"]["readme"] = json!(readme);
    }

    // A local dry run needs no token and touches no credential store; the Hub's checks of --new need one.
    let (hub, target) = if dry_run && !new { (client(&flags)?, target(&flags)) } else { authenticated_client(&flags)? };
    println!();
    println!("Publishing {}/{} {}", ui::printable(&namespace), ui::printable(&manifest.name), manifest.version);
    println!("  to:          {}", ui::printable(&hub.base_url()));
    println!("  artifact:    {} {}", provider, ui::printable(&external_id));
    println!("  type:        {content_type} ({})", type_label(content_type));
    for line in manifest.capability_report() {
        println!("  {}", ui::printable(&line));
    }
    for pocket in &pockets {
        println!("  {}", ui::printable(&pocket.consent_line()));
    }
    ui::hint(
        "The Hub resolves the artifact from the source and checks every digest itself; permissions are checked against your manifest when people install it.",
    );
    if new {
        let mut wizard = package;
        for (key, value) in version.as_object().into_iter().flatten() {
            wizard[key] = value.clone();
        }
        return publish_new(&hub, &target, &namespace, &manifest.name, wizard, dry_run, yes, accept_terms).await;
    }
    if dry_run {
        println!(
            "\npublish version: POST packages/{namespace}/{}/versions\n{}",
            manifest.name,
            ui::printable_json(&serde_json::to_string_pretty(&version)?)
        );
        println!("\n--dry-run: nothing was sent.");
        ui::hint(
            "A real publish needs a Hub access token with the `publish` scope (`brok hub login`). To list a public GitHub repository without an account, use `brok shard submit <github-url>`.",
        );
        return Ok(());
    }
    if !hub.has_token() {
        // Said before the confirmation, with the way that needs no account. The request would fail the same way.
        ui::hint(
            "Publishing as an account needs a Hub access token: run `brok hub login`, or set BROK_HUB_TOKEN for a script. No account? List a public GitHub repository as a Community package with `brok shard submit <github-url>`.",
        );
    }
    if !yes {
        ensure!(ui::interactive(), "not a terminal: pass --yes to publish");
        let go = dialoguer::Confirm::new()
            .with_prompt("Publish this version? It cannot be changed afterwards")
            .default(false)
            .interact()?;
        ensure!(go, "publishing cancelled");
    }
    let result = hub.publish_version(&namespace, &manifest.name, &version).await.map_err(|e| {
        let not_found = matches!(e.downcast_ref::<HubError>(), Some(HubError::Api { code, .. }) if code == "not_found");
        let e = explain(e, &target, &hub);
        if not_found {
            e.context(format!(
                "the Hub has no package {namespace}/{} yet: to create it with its first version, run the same command again with --new",
                manifest.name
            ))
        } else {
            e
        }
    });
    let result = result.context("publishing the version")?;
    ui::success(&format!(
        "Published {namespace}/{} {} (digest {})",
        manifest.name,
        manifest.version,
        ui::printable(result.get("digest").and_then(Value::as_str).unwrap_or("not reported"))
    ));
    for warning in result.get("warnings").and_then(Value::as_array).into_iter().flatten() {
        ui::warn(&format!(
            "the Hub flagged {}: {}",
            ui::printable(warning["tool"].as_str().unwrap_or("?")),
            ui::printable(&warning["reasons"].to_string())
        ));
    }
    Ok(())
}

/// The types a package can be published as (`contentTypes`).
const PACKAGE_TYPES: [&str; 5] = ["shard", "skill", "agent", "context", "integration"];

/// The three acknowledgements a first publish needs, as the Hub names them, with what each one means.
const TERMS: [(&str, &str); 3] = [
    ("alpha", "The Hub is in Beta: it may change or remove the listing"),
    ("immutable", "A published version cannot be replaced or changed"),
    ("rights", "You have the right to publish this under its license"),
];

/// One check of a first publish in plain words: `name: passed`, `release: FAILED, release not found (tag v1.0.0)`.
fn check_line(check: &Value) -> String {
    let id = check.get("id").and_then(Value::as_str).unwrap_or("check");
    let what = match id {
        "name" => "Name",
        "type" => "Type",
        "categories" => "Categories",
        "license" => "License",
        "source" => "Repository",
        "release" => "Release",
        "descriptor" => "Connector descriptor",
        "permissions" => "Permissions",
        "version" => "Version",
        other => other,
    };
    let status = match check.get("status").and_then(Value::as_str).unwrap_or("") {
        "pass" => "passed",
        "warn" => "warning",
        "fail" => "FAILED",
        "skipped" => "skipped",
        other => other,
    };
    let code = check.get("code").and_then(Value::as_str).unwrap_or("").replace('_', " ");
    let params: Vec<String> = check
        .get("params")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(k, v)| format!("{k} {}", v.as_str().map_or_else(|| v.to_string(), str::to_owned)))
        .collect();
    let mut line = format!("{what}: {status}");
    if !code.is_empty() && status != "passed" {
        line.push_str(&format!(", {code}"));
    }
    if !params.is_empty() {
        line.push_str(&format!(" ({})", params.join(", ")));
    }
    ui::printable(&line).to_string()
}

fn print_flags(warnings: &Value) {
    for warning in warnings.as_array().into_iter().flatten() {
        ui::warn(&format!(
            "the Hub flagged {}: {}",
            ui::printable(warning["tool"].as_str().unwrap_or("?")),
            ui::printable(&warning["reasons"].to_string())
        ));
    }
}

/// `--new`: the Hub's checks (`validate`), then, unless `dry_run`, the terms and the all-or-nothing first publish.
#[allow(clippy::too_many_arguments)]
async fn publish_new(
    hub: &Hub,
    target: &Target,
    namespace: &str,
    name: &str,
    mut wizard: Value,
    dry_run: bool,
    yes: bool,
    accept_terms: bool,
) -> Result<()> {
    let checked = hub
        .validate_new_package(namespace, &wizard)
        .await
        .map_err(|e| explain(e, target, hub))
        .context("checking the new package on the Hub")?;
    println!("\nChecks on the Hub:");
    let checks = checked.get("checks").and_then(Value::as_array).cloned().unwrap_or_default();
    for check in &checks {
        println!("  {}", check_line(check));
        for detail in check.get("details").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            println!("      {}", ui::printable(detail));
        }
    }
    if let Some(digest) = checked.get("digest").and_then(Value::as_str) {
        println!("  digest:      {}", ui::printable(digest));
    }
    print_flags(&checked["warnings"]);
    let ok = checked.get("ok").and_then(Value::as_bool).unwrap_or(false);
    ensure!(ok, "the Hub's checks failed: fix what is marked FAILED and run the command again (nothing was created)");
    let warned = checks.iter().any(|c| c.get("status").and_then(Value::as_str) == Some("warn"))
        || checked.get("warnings").and_then(Value::as_array).is_some_and(|w| !w.is_empty());
    if dry_run {
        ui::success(&format!("{namespace}/{name} passes the Hub's checks"));
        println!("--dry-run: nothing was created.");
        return Ok(());
    }

    let mut acknowledgements = serde_json::Map::new();
    if accept_terms {
        for (key, _) in TERMS {
            acknowledgements.insert(key.to_owned(), json!(true));
        }
    } else {
        ensure!(
            ui::interactive(),
            "not a terminal: a first publish needs the three terms accepted, pass --accept-terms (--yes does not accept them)"
        );
        for (key, words) in TERMS {
            let accepted =
                dialoguer::Confirm::new().with_prompt(format!("{words}. Accept?")).default(false).interact()?;
            ensure!(accepted, "publishing cancelled: the term `{key}` was not accepted");
            acknowledgements.insert(key.to_owned(), json!(true));
        }
    }
    wizard["acknowledgements"] = Value::Object(acknowledgements);
    if !yes {
        ensure!(ui::interactive(), "not a terminal: pass --yes to publish");
        let prompt = if warned {
            "Create the package and publish this version despite the warnings above? It cannot be changed afterwards"
        } else {
            "Create the package and publish this version? It cannot be changed afterwards"
        };
        let go = dialoguer::Confirm::new().with_prompt(prompt).default(false).interact()?;
        ensure!(go, "publishing cancelled");
    }
    if warned {
        wizard["reviewedWarnings"] = json!(true);
    }
    let result = hub
        .publish_new_package(namespace, &wizard)
        .await
        .map_err(|e| explain(e, target, hub))
        .context("creating the package and publishing its first version")?;
    ui::success(&format!(
        "Created {namespace}/{name} and published {} (digest {})",
        ui::printable(result.get("version").and_then(Value::as_str).unwrap_or("?")),
        ui::printable(result.get("digest").and_then(Value::as_str).unwrap_or("not reported"))
    ));
    print_flags(&result["warnings"]);
    Ok(())
}

#[cfg(test)]
mod credential_tests {
    use super::*;

    #[test]
    fn the_url_comes_from_the_flag_then_the_environment_then_brok_yml_then_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let nowhere = resolve_target(dir.path(), None, None);
        assert_eq!((nowhere.url.as_str(), nowhere.source), (brok_shard::hub::DEFAULT_URL, UrlSource::Default));
        let flag = resolve_target(dir.path(), Some("https://a.example/api/v1"), Some("https://b.example/api/v1"));
        assert_eq!((flag.url.as_str(), flag.source), ("https://a.example/api/v1", UrlSource::Flag));
        let env = resolve_target(dir.path(), None, Some("https://b.example/api/v1"));
        assert_eq!(env.source, UrlSource::Env);
        assert_eq!(resolve_target(dir.path(), None, Some("  ")).source, UrlSource::Default);
    }

    #[test]
    fn a_stored_token_belongs_to_one_hub() {
        let a = secret_name("https://hub.brokspace.org/api/v1").unwrap();
        assert_eq!(a, "hub-token.hub.brokspace.org");
        assert_eq!(secret_name("HTTPS://Hub.Brokspace.Org/other").unwrap(), a);
        assert_eq!(secret_name("http://127.0.0.1:8080/api/v1").unwrap(), "hub-token.127.0.0.1_8080");
        assert!(brok_core::secrets::valid_name(&secret_name("http://[::1]:3000/api/v1").unwrap()));
        assert_ne!(a, secret_name("https://hub.example.com/api/v1").unwrap());
        assert!(secret_name("not a url").is_err());
    }

    #[test]
    fn the_stored_token_of_another_hub_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let store = brok_core::secrets::SecretStore::at(dir.path(), false);
        let mine = Target { url: "https://hub.example.com/api/v1".into(), source: UrlSource::Flag };
        let other = Target { url: "https://evil.example/api/v1".into(), source: UrlSource::Config };
        store
            .set(
                &brok_core::secrets::SecretScope::Global,
                &secret_name(&mine.url).unwrap(),
                "bhub_secretsecretsecretsecret",
            )
            .unwrap();
        if std::env::var_os(brok_shard::hub::ENV_TOKEN).is_none() {
            assert!(credential(&mine, &store).unwrap().is_some_and(|c| c.source == TokenSource::Stored));
            assert!(credential(&other, &store).unwrap().is_none());
        }
    }
}
