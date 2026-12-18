//! Installing, updating and verifying shards from the Shard Hub: the steps around [`crate::install`]'s checks.
//!
//! Order of an install, and what stops it:
//!
//! 1. ask the Hub for the version, its sources and its verdict; refuse a version whose digest is not the one pinned
//!    with `--expect-digest`; refuse a package or version that is suspended, delisted or blocked, and a `deny`
//!    verdict, whatever flag is given; refuse a quarantined one unless `--allow-quarantined` is given and the
//!    quarantine is its only reason (ADR 0042: the person is then asked to confirm); refuse `warn` without
//!    `--allow-unverified`; refuse an artifact from a registry other than GitHub Releases unless its publisher is
//!    verified and trusted on the Hub (or named by `hub.allow_unverified_publishers`, ADR 0038);
//! 2. download the artifact for this platform, outside the workspace's shards, and refuse it unless its SHA-256 is the
//!    one the Hub listed;
//! 3. read it as an archive that can hold only plain files and folders (see [`crate::archive`]), and compute its
//!    [tree hash](crate::treehash);
//! 4. ask the Hub again with the digest that was computed (a digest that changed after publication is refused, and so
//!    is one other than the pinned digest);
//! 5. the checks of every install: `shard.json` valid, named like the package, compatible, no link, and the
//!    capabilities shown with the verdict for approval. A `build` command is not run unless `--allow-build`;
//!    `postinstall` and package scripts are never run (npm tarballs are only read, never installed with npm).

use anyhow::{Context, Result, bail, ensure};
use brok_core::resources::ShardSandbox;
use brok_sdk::ShardManifest;
use sha2::{Digest, Sha256};

use crate::archive::{ArchiveLimits, extract_archive, package_root};
use crate::consent::{
    DigestsConsent, EvidenceConsent, HubConsent, PublisherConsent, RefusalCode, VerdictConsent, ensure_or, refusal,
};
use crate::hub::{self, Coordinate, Gate, Hub, InstallInfo};
use crate::hub_policy::{
    self, AnalysisVerdict, Decision, HubRuleset, PackageModeration, PolicyInput, VersionModeration,
};
use crate::install::{Folder, HubContext, InstallOptions, InstallOutcome, Staging, install_from, staging_id};
use crate::os_sandbox::{self, Level, Support};
use crate::registry::{
    ArtifactRecord, CheckerRecord, HubRecord, InstalledShard, LocalVerdictRecord, Registry, SandboxRecord, ShardSource,
    VerdictRecord,
};
use crate::treehash::{self, Limits};

/// What to do when installing from the Hub.
#[derive(Debug, Clone)]
pub struct HubInstallOptions {
    /// Reinstall the same version, or replace a shard that came from somewhere else.
    pub force: bool,
    /// Install although the Hub's verdict is `warn` (a missing signal means "not verified", never "safe").
    pub allow_unverified: bool,
    /// Run the `build` command of the manifest when the package has no program for this platform.
    pub allow_build: bool,
    /// An update may ask for more permissions than the version the user approved.
    pub allow_widening: bool,
    /// The sandbox mode of the workspace, recorded in `shards.lock`.
    pub sandbox: ShardSandbox,
    /// Limits of the artifact.
    pub limits: ArchiveLimits,
    /// Local verification of the signature and provenance (off unless asked for; ADR 0034).
    pub attest: crate::attestation::AttestOptions,
    /// Namespaces whose packages may come from a registry other than GitHub Releases without being verified and
    /// trusted on the Hub (`hub.allow_unverified_publishers`, ADR 0038). Empty unless the user's policy says so.
    pub allow_unverified_publishers: Vec<String>,
    /// `--expect-digest`: install only if the Hub's version digest is this one (`sha256:` and 64 lower case hex
    /// digits), at the first lookup and again at the second. The coordinate must name a version.
    pub expect_digest: Option<String>,
    /// Do not refuse a `warn` verdict or a widening of the permissions up front: the consent step is asked for them
    /// (`Consent::decide` with `ConsentRequest::needs`) and the answer carries the choice. `allow_unverified` and
    /// `allow_widening` are not read then. `deny`, moderation and every other refusal stay before the consent.
    pub ask_approvals: bool,
    /// `--allow-quarantined`: a package or version the Hub lists as quarantined may be installed when that is the
    /// only reason it is refused (ADR 0042). Ignored together with `ask_approvals`: the editor protocol has no such
    /// confirmation. The consent step is told ([`HubConsent::quarantined`]) and must ask for it.
    pub allow_quarantined: bool,
    /// The quarantine is acknowledged by the flags alone (`--yes --allow-quarantined`), with no typed confirmation:
    /// the report says so.
    pub acknowledge_by_flags: bool,
    /// A person at a terminal answers the quarantine with one typed question (ADR 0042, amended): the refusals say
    /// how to go on in a terminal, and with `allow_quarantined` that answer also acknowledges the `warn` reasons
    /// beside the quarantine, so `--allow-unverified` is not asked for separately. Only for a
    /// [`crate::Consent`] that shows the report and asks that question (the terminal prompt); never together with
    /// `ask_approvals` or `acknowledge_by_flags`, and it covers nothing for a package that is not quarantined.
    pub guided_quarantine: bool,
}

impl Default for HubInstallOptions {
    fn default() -> Self {
        Self {
            force: false,
            allow_unverified: false,
            allow_build: false,
            allow_widening: false,
            sandbox: ShardSandbox::Off,
            limits: ArchiveLimits::default(),
            attest: crate::attestation::AttestOptions::default(),
            allow_unverified_publishers: Vec::new(),
            expect_digest: None,
            ask_approvals: false,
            allow_quarantined: false,
            acknowledge_by_flags: false,
            guided_quarantine: false,
        }
    }
}

/// Where a pinned digest was compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinStage {
    /// The first lookup, before anything was downloaded.
    FirstLookup,
    /// The lookup every install makes once the artifact is downloaded and hashed.
    SecondLookup,
}

/// The Hub lists another version digest than the one that was pinned with `--expect-digest`. Nothing was downloaded
/// (first lookup) or installed. A caller that needs the cause downcasts the error to this type.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "{package} is refused: the Hub lists the version digest {listed}, not the {expected} you pinned with \
     --expect-digest{}. Nothing was installed. Look at the package page again, or install without --expect-digest",
    match .stage {
        PinStage::FirstLookup => "",
        PinStage::SecondLookup => " (it changed while the package was being installed)",
    }
)]
pub struct DigestMismatch {
    /// `namespace/name@version`.
    pub package: String,
    /// The digest that was pinned.
    pub expected: String,
    /// The digest the Hub lists.
    pub listed: String,
    /// Which lookup noticed.
    pub stage: PinStage,
}

/// Refuses `info` unless its version digest is the pinned one (when one was given).
fn check_pin(options: &HubInstallOptions, info: &InstallInfo, stage: PinStage) -> Result<()> {
    let Some(expected) = &options.expect_digest else { return Ok(()) };
    if &info.digest == expected {
        return Ok(());
    }
    Err(DigestMismatch {
        package: format!("{}/{}@{}", info.namespace, info.name, info.version),
        expected: expected.clone(),
        listed: info.digest.clone(),
        stage,
    }
    .into())
}

/// An install from the Hub and what the Hub said about it.
#[derive(Debug, Clone)]
pub struct HubOutcome {
    /// The install.
    pub outcome: InstallOutcome,
    /// The verdict and the sources the install was based on.
    pub info: InstallInfo,
}

fn level_word(level: Level) -> &'static str {
    match level {
        Level::Enforced => "enforced",
        Level::NotEnforced => "not_enforced",
        Level::Unsupported => "unsupported",
        // Part of it is limited, or the manifest grants it: declared, never `enforced`.
        Level::Partial | Level::Allowed => "declared",
    }
}

/// What the system enforces of the manifest's permissions now, in the words of `shards.lock`.
pub fn sandbox_record(manifest: &ShardManifest, mode: ShardSandbox) -> SandboxRecord {
    if !manifest.has_process() {
        return SandboxRecord {
            mode: mode.name().to_owned(),
            status: "declared".into(),
            files: "declared".into(),
            network: "declared".into(),
            process: "declared".into(),
            detail: "skills only: there is no process to limit".into(),
        };
    }
    let status = os_sandbox::assess(manifest, mode, &Support::detect());
    SandboxRecord {
        mode: mode.name().to_owned(),
        status: level_word(status.overall()).to_owned(),
        files: level_word(status.files).to_owned(),
        network: level_word(status.network).to_owned(),
        process: level_word(status.process).to_owned(),
        detail: status.headline(),
    }
}

fn evidence_line(info: &InstallInfo) -> String {
    let e = &info.evidence;
    let flag = |on: bool, what: &str| if on { format!("{what} verified") } else { format!("{what} not verified") };
    let checked = match (&e.verdict, &e.checker_version) {
        (Some(verdict), Some(checker)) if verdict != "not_run" => {
            format!("checker {checker} (ruleset {}): {verdict}", e.ruleset_version.as_deref().unwrap_or("?"))
        }
        _ => "no checker result".to_owned(),
    };
    format!("{checked}; {}; {}", flag(e.signature_verified, "signature"), flag(e.provenance_verified, "provenance"))
}

fn verdict_record(info: &InstallInfo, accepted_unverified: bool, quarantined_acknowledged: bool) -> VerdictRecord {
    VerdictRecord {
        decision: info.policy.decision.clone(),
        tier: info.policy.tier.clone(),
        ruleset: info.policy.ruleset.id.clone(),
        ruleset_version: info.policy.ruleset.version.clone(),
        reasons: info.policy.reasons.iter().map(|r| r.code.clone()).collect(),
        evidence: info.evidence.verdict.clone(),
        accepted_unverified,
        quarantined_acknowledged: quarantined_acknowledged.then(brok_core::memory::now_rfc3339),
    }
}

/// Whether no shard of the Hub namespace `namespace` is installed from a Hub in this workspace yet: the first
/// package of a publisher is the one a person has the least reason to know. A shard that came from git or a folder
/// does not count.
pub fn first_in_workspace(registry: &Registry, namespace: &str) -> Result<bool> {
    Ok(!registry.list()?.iter().any(|shard| {
        shard.lock.as_ref().and_then(|lock| lock.hub.as_ref()).is_some_and(|hub| hub.namespace == namespace)
    }))
}

/// Installs `coordinate` from `hub`.
pub async fn install_from_hub(
    registry: &Registry,
    hub: &Hub,
    coordinate: &Coordinate,
    options: HubInstallOptions,
    consent: &dyn crate::Consent,
    log: &(dyn Fn(&str) + Sync),
) -> Result<HubOutcome> {
    log(&format!("asking the Hub about {coordinate}"));
    let info = hub.install_info(coordinate, None).await?;
    check_answer(&info, coordinate)?;
    // Refused here, before anything is downloaded.
    check_pin(&options, &info, PinStage::FirstLookup)?;
    let allow_quarantined = options.allow_quarantined && !options.ask_approvals;
    // The one typed question of a terminal covers the `warn` reasons beside a quarantine (ADR 0042, amended).
    let guided = options.guided_quarantine && !options.ask_approvals && !options.acknowledge_by_flags;
    // An editor cannot carry the acknowledgement either: its refusal sends the person to a terminal, too.
    let terminal_next = options.guided_quarantine || options.ask_approvals;
    let covers_warnings = |info: &InstallInfo| guided && allow_quarantined && hub::is_quarantined(info);
    let first = hub::gate_with(
        &info,
        options.allow_unverified || options.ask_approvals || covers_warnings(&info),
        allow_quarantined,
        terminal_next,
    )?;
    let source = hub::pick_source(&info.sources, &hub::platform_names())?.clone();
    // Also before anything is downloaded: whose package it is, when it comes from a third party registry.
    hub::gate_publisher(&info, &source, &options.allow_unverified_publishers)?;
    let expected = hub::parse_digest(&source.digest)?;

    let staging = Staging(registry.staging_dir().join(staging_id()));
    std::fs::create_dir_all(&staging.0).with_context(|| format!("creating {}", staging.0.display()))?;
    let archive = staging.0.join("artifact");
    log(&format!("downloading {} ({})", source.reference, source.provider));
    hub.download(&source.reference, &source.digest, options.limits.max_compressed, &archive)
        .await
        .map_err(download_refusal)?;
    // Computed from the file that was written, not from what the transport said.
    let actual = format!("sha256:{}", hex::encode(Sha256::digest(std::fs::read(&archive)?)));
    ensure_or(actual == format!("sha256:{expected}"), RefusalCode::ArtifactRejected, || {
        "the artifact does not match its digest".to_owned()
    })?;

    let extracted = staging.0.join("extracted");
    let root = extract_archive(&archive, &extracted, &options.limits)
        .and_then(|_| package_root(&extracted))
        .map_err(|e| refusal(RefusalCode::ArtifactRejected, format!("{e:#}")))?;
    let tree_hash = treehash::hash_dir(&root, &Limits::default())
        .map_err(|e| refusal(RefusalCode::ArtifactRejected, format!("the artifact cannot be hashed: {e}")))?
        .to_string();

    // The Hub once more, with the digest that was computed: a version that was changed after publication is refused,
    // and so is a verdict that moved while the artifact was downloaded.
    let pinned = Coordinate { version: Some(info.version.parse()?), ..coordinate.clone() };
    let last = hub.install_info(&pinned, Some(&actual)).await?;
    check_answer(&last, &pinned)?;
    check_pin(&options, &last, PinStage::SecondLookup)?;
    ensure_or(last.digest == info.digest && last.sources.contains(&source), RefusalCode::ArtifactRejected, || {
        format!("the Hub's description of {coordinate} changed while it was being installed: nothing was installed")
    })?;
    let gated = hub::gate_with(
        &last,
        options.allow_unverified || options.ask_approvals || covers_warnings(&last),
        allow_quarantined,
        terminal_next,
    )?;
    // Decided on the second answer, the one the install is based on. The gate refused it unless it was acknowledged.
    let quarantined = hub::is_quarantined(&last);
    // The warnings beside the quarantine are acknowledged by the typed answer: nothing is recorded unless it is given.
    let typed_covers_warnings = covers_warnings(&last);
    let warnings_accepted = options.allow_unverified || typed_covers_warnings;
    let publisher_gate = hub::gate_publisher(&last, &source, &options.allow_unverified_publishers)?;
    // With the approvals asked at the consent, nothing is accepted until the answer says so.
    let mut accepted = !options.ask_approvals
        && (matches!(gated, Gate::AcceptedUnverified(_)) || matches!(first, Gate::AcceptedUnverified(_)));

    // The signature and provenance, verified here when asked for; then the Hub's verdict reproduced from the public
    // ruleset. The stricter of the two wins: a local `deny` the Hub did not give refuses the install.
    let attested = crate::attestation::check(&options.attest, &last, &source, &actual, &tree_hash)
        .await
        .map_err(|e| refusal(RefusalCode::ArtifactRejected, format!("{e:#}")))?;
    let local = local_verdict(&last, attested.as_ref());
    let mut local_record = None;
    let mut local_lines = Vec::new();
    let mut local_only_warnings: Vec<String> = Vec::new();
    match &local {
        Some(verdict) => {
            let hub_decision = last.policy.decision.as_str();
            let same = verdict.decision.as_str() == hub_decision;
            local_record = Some(LocalVerdictRecord {
                decision: verdict.decision.as_str().to_owned(),
                ruleset_version: verdict.ruleset.version.clone(),
                matches_hub: same,
            });
            let codes = || verdict.reasons.iter().map(|r| r.code.as_str()).collect::<Vec<_>>().join(", ");
            // With the quarantine acknowledged, the public ruleset may say `deny` for that reason alone. Another deny
            // reason, or a warn the Hub did not give, is judged as always.
            let local_other_deny = quarantined
                && verdict.reasons.iter().any(|r| r.severity == Decision::Deny && r.code != "quarantined");
            let local_warns = quarantined && verdict.reasons.iter().any(|r| r.severity == Decision::Warn);
            let hub_warns = last.policy.reasons.iter().any(|r| r.severity == "warn");
            if local_other_deny {
                return Err(refusal(
                    RefusalCode::Deny,
                    format!(
                        "the Hub lists {} as quarantined, but the public ruleset {} {} applied to the same evidence \
                         also says `deny` for another reason ({}): --allow-quarantined opens only the quarantine, \
                         nothing was installed",
                        coordinate,
                        verdict.ruleset.id,
                        verdict.ruleset.version,
                        codes()
                    ),
                ));
            }
            if local_warns && !hub_warns && !warnings_accepted {
                bail!(
                    "the Hub lists {coordinate} as quarantined, and the public ruleset {} {} applied to the same \
                     evidence also says `warn` ({}): nothing was installed. Next step: accept the warnings too by \
                     adding --allow-unverified, or run it in a terminal without --yes to be asked once about both:\n  brok shard install {}/{}@{} --yes --allow-quarantined --allow-unverified",
                    verdict.ruleset.id,
                    verdict.ruleset.version,
                    codes(),
                    last.namespace,
                    last.name,
                    last.version
                );
            }
            if local_warns {
                accepted = true;
                // The typed answer covers these warnings too, so they are shown with it (the Hub's own are in the
                // report already).
                if typed_covers_warnings {
                    local_only_warnings.extend(
                        verdict
                            .reasons
                            .iter()
                            .filter(|r| r.severity == Decision::Warn)
                            .filter(|r| !last.policy.reasons.iter().any(|h| h.code == r.code))
                            .map(|r| format!("{} ({})", r.message, r.code)),
                    );
                }
            }
            match (verdict.decision, hub_decision) {
                (Decision::Deny, "deny") if quarantined => {}
                (Decision::Deny, "allow" | "warn") => {
                    return Err(refusal(
                        RefusalCode::Deny,
                        format!(
                            "the Hub says `{hub_decision}` but the public ruleset {} {} applied to the same evidence \
                             says `deny` ({}): refused, nothing was installed",
                            verdict.ruleset.id,
                            verdict.ruleset.version,
                            codes()
                        ),
                    ));
                }
                (Decision::Warn, "allow") if !warnings_accepted && !options.ask_approvals => bail!(
                    "the Hub says `allow` but the public ruleset {} {} applied to the same evidence says `warn` ({}): \
                     install with --allow-unverified to accept that, nothing was installed",
                    verdict.ruleset.id,
                    verdict.ruleset.version,
                    codes()
                ),
                (Decision::Warn, "allow") => accepted = !options.ask_approvals,
                _ => {}
            }
            if !same {
                local_lines.push(format!(
                    "warning: this brok reproduced the verdict `{}` from the public ruleset, the Hub said `{hub_decision}`",
                    verdict.decision.as_str()
                ));
            }
        }
        None => local_lines.push(format!(
            "note: the Hub judged with ruleset {} {}, this brok knows hub-policy {}: the verdict was not reproduced locally",
            last.policy.ruleset.id,
            last.policy.ruleset.version,
            HubRuleset::bundled().version
        )),
    }

    let mut report = Vec::new();
    if quarantined {
        report.extend(quarantine_lines(
            &last,
            options.acknowledge_by_flags,
            typed_covers_warnings.then_some(local_only_warnings.as_slice()),
        ));
    }
    report.push(format!("hub package:     {}/{} {}", last.namespace, last.name, last.version));
    if options.expect_digest.is_some() {
        report.push(format!("pinned:          the Hub lists the digest you gave ({})", last.digest));
    }
    report.extend([
        format!(
            "install verdict: {} ({}, {} {})",
            last.policy.decision, last.policy.tier, last.policy.ruleset.id, last.policy.ruleset.version
        ),
        format!("evidence:        {}", evidence_line(&last)),
        format!("artifact:        {actual} from {}", source.reference),
        format!("tree hash:       {tree_hash}"),
    ]);
    // Always said, whatever registry the artifact comes from: the Hub's word about the publisher, not a safety claim.
    report.push(format!(
        "publisher:       {} ({}) on the Hub{}",
        last.namespace,
        last.publisher_words(),
        if publisher_gate == hub::PublisherGate::NotRequired {
            String::new()
        } else {
            format!("; the artifact comes from {}", source.provider)
        }
    ));
    let first_in_workspace = first_in_workspace(registry, &last.namespace)?;
    if first_in_workspace {
        report.push(format!(
            "                 first package of {} installed from the Hub in this workspace",
            last.namespace
        ));
    }
    match publisher_gate {
        hub::PublisherGate::NotRequired | hub::PublisherGate::VerifiedAndTrusted => {}
        hub::PublisherGate::AllowedByPolicy => report.push(format!(
            "warning: {} is NOT a verified and trusted publisher on the Hub; hub.allow_unverified_publishers in brok.yml lets its {} package through",
            last.namespace, source.provider
        )),
    }
    // With the typed answer covering them, the warnings are in the quarantine block above, not a second approval.
    if let (Gate::AcceptedUnverified(reasons), false) = (&gated, typed_covers_warnings) {
        report.push(if options.ask_approvals {
            "warning: this package is NOT verified by the Hub's policy; installing it needs your separate approval"
                .into()
        } else {
            "warning: this package is NOT verified by the Hub's policy; you accepted that with --allow-unverified"
                .into()
        });
        report.extend(reasons.iter().map(|r| format!("warning:   {} ({})", r.message, r.code)));
    }
    if let Some(attested) = &attested {
        report.extend(attested.lines.clone());
    }
    report.extend(local_lines);
    report.push("note: a verdict says which published rules the evidence meets, not that the package is safe".into());

    let consent_facts = HubConsent {
        url: hub.base_url(),
        package: format!("{}/{}", last.namespace, last.name),
        version: last.version.clone(),
        publisher: PublisherConsent {
            namespace: last.namespace.clone(),
            verified: last.publisher.verified,
            trusted: last.publisher.trusted,
            official: last.official,
            first_in_workspace,
        },
        pinned: options.expect_digest.is_some(),
        quarantined,
        acknowledges_warnings: typed_covers_warnings
            && (!hub::warnings_beside_quarantine(&last).is_empty() || !local_only_warnings.is_empty()),
        digests: DigestsConsent { version: last.digest.clone(), artifact: actual.clone(), tree: tree_hash.clone() },
        verdict: VerdictConsent {
            // `deny` was refused above: what is left is `allow` or `warn`, and `warn` is the stricter.
            decision: if quarantined {
                // The quarantine is shown on its own; what is left of the verdict is `allow` or `warn`.
                let warns = last.policy.reasons.iter().any(|r| r.severity == "warn")
                    || local.as_ref().is_some_and(|v| v.reasons.iter().any(|r| r.severity == Decision::Warn));
                if warns { "warn" } else { "allow" }.to_owned()
            } else if last.policy.decision == "warn" || local.as_ref().is_some_and(|v| v.decision == Decision::Warn) {
                "warn".to_owned()
            } else {
                last.policy.decision.clone()
            },
            hub_decision: last.policy.decision.clone(),
            local_decision: local.as_ref().map(|v| v.decision.as_str().to_owned()),
            tier: last.policy.tier.clone(),
            ruleset: Some(format!("{} {}", last.policy.ruleset.id, last.policy.ruleset.version)),
            reasons: last.policy.reasons.iter().map(|r| (r.code.clone(), r.message.clone())).collect(),
        },
        evidence: evidence_consent(&last, attested.as_ref()),
    };
    let previous = registry.get(&last.name)?.and_then(|shard| shard.lock?.hub.map(|h| h.declared_permissions));
    let record = HubRecord {
        url: hub.base_url(),
        namespace: last.namespace.clone(),
        package: last.name.clone(),
        version_digest: last.digest.clone(),
        artifact: ArtifactRecord {
            provider: source.provider.clone(),
            url: source.reference.clone(),
            digest: actual,
            platform: source.platform.clone(),
        },
        tree_hash,
        installed_tree_hash: String::new(),
        declared_permissions: Vec::new(),
        sandbox: SandboxRecord {
            mode: String::new(),
            status: String::new(),
            files: String::new(),
            network: String::new(),
            process: String::new(),
            detail: String::new(),
        },
        verdict: verdict_record(&last, accepted, quarantined),
        source_commit: last.commit_sha.clone().filter(|c| !c.is_empty()),
        checker: attested.as_ref().and_then(|a| a.checker.clone()).or_else(|| hub_checker(&last)),
        runtime: None,
        attestation: attested.as_ref().map(|a| a.record.clone()),
        local_verdict: local_record,
        publisher: (publisher_gate != hub::PublisherGate::NotRequired).then(|| crate::registry::PublisherRecord {
            verified: last.publisher.verified,
            trusted: last.publisher.trusted,
            accepted_by_policy: publisher_gate == hub::PublisherGate::AllowedByPolicy,
        }),
    };
    let context = HubContext {
        expect_name: last.name.clone(),
        report,
        previous_declared: previous,
        allow_widening: options.allow_widening,
        ask_approvals: options.ask_approvals,
        consent: consent_facts,
        allow_build: options.allow_build,
        sandbox: options.sandbox,
        record,
    };
    let folder = Folder {
        src: root,
        provenance: ShardSource::Hub { url: hub.base_url(), package: format!("{}/{}", last.namespace, last.name) },
        cloned: true,
    };
    let outcome =
        install_from(registry, &staging, folder, InstallOptions { force: options.force }, consent, log, Some(context))
            .await?;
    Ok(HubOutcome { outcome, info: last })
}

/// The warning a quarantined package is shown with, ahead of everything else in the report. `covers` is set when the
/// typed answer also acknowledges the warnings beside the quarantine (ADR 0042, amended): then they are listed here,
/// in the same block, with the warnings only the local ruleset found (`covers`).
fn quarantine_lines(info: &InstallInfo, flags_only: bool, covers: Option<&[String]>) -> Vec<String> {
    let what = if info.package_moderation == "quarantined" { "package" } else { "version" };
    let mut lines = vec![
        format!(
            "warning: QUARANTINED: the Hub's moderators are reviewing this {what} and have not found it safe. It may \
             be removed or blocked after the review."
        ),
        "warning: you are installing it on your own responsibility; --allow-quarantined opens only this one refusal"
            .to_owned(),
    ];
    lines.extend(
        info.policy
            .reasons
            .iter()
            .filter(|r| r.code == "quarantined")
            .map(|r| format!("warning:   {} ({})", r.message, r.code)),
    );
    if let Some(local_only) = covers {
        let mut warnings: Vec<String> =
            hub::warnings_beside_quarantine(info).iter().map(|r| format!("{} ({})", r.message, r.code)).collect();
        warnings.extend(local_only.iter().cloned());
        if !warnings.is_empty() {
            lines.push(
                "warning: it is also NOT verified by the Hub's policy (a missing signal means \"not verified\", never \
                 \"safe\"):"
                    .to_owned(),
            );
            lines.extend(warnings.into_iter().map(|w| format!("warning:   {w}")));
            lines.push(
                "warning: the one answer below acknowledges the quarantine and these warnings together; nothing else"
                    .to_owned(),
            );
        }
    }
    if flags_only {
        lines.push("warning: acknowledged with --yes --allow-quarantined, without the typed confirmation".to_owned());
    }
    lines.push(format!("warning: see {}", hub::QUARANTINE_DOCS));
    lines
}

/// A failed download is the Hub's server not answering, or an artifact that is too big or does not match.
fn download_refusal(error: anyhow::Error) -> anyhow::Error {
    let unreachable = error.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|e| e.is_connect() || e.is_timeout() || e.is_request() || e.is_body() || e.is_decode())
    });
    let code = if unreachable { RefusalCode::HubUnreachable } else { RefusalCode::ArtifactRejected };
    refusal(code, format!("{error:#}"))
}

/// The evidence the consent step shows. A signature or provenance is `verified` only when brok verified it here.
fn evidence_consent(info: &InstallInfo, attested: Option<&crate::attestation::Checked>) -> Vec<EvidenceConsent> {
    let e = &info.evidence;
    let checker = match e.verdict.as_deref() {
        Some("passed") => ("passed", true),
        Some("failed" | "error") => ("failed", true),
        _ => ("missing", false),
    };
    let signature = match attested {
        Some(a) if a.signature_verified => ("verified", a.record.signer.clone()),
        Some(a) if a.record.status == "failed" => ("failed", a.record.reason.clone()),
        _ => ("not_verified", None),
    };
    let provenance = match attested {
        Some(a) if a.provenance_verified => ("verified", a.record.commit.clone()),
        Some(a) if a.record.status == "failed" => ("failed", a.record.reason.clone()),
        _ => ("not_verified", None),
    };
    vec![
        EvidenceConsent {
            kind: "checker",
            status: checker.0,
            detail: checker.1.then(|| {
                format!(
                    "checker {} (ruleset {}), as the Hub reported it",
                    e.checker_version.as_deref().unwrap_or("?"),
                    e.ruleset_version.as_deref().unwrap_or("?")
                )
            }),
        },
        EvidenceConsent { kind: "signature", status: signature.0, detail: signature.1 },
        EvidenceConsent { kind: "provenance", status: provenance.0, detail: provenance.1 },
    ]
}

/// What the Hub's evidence says about the checker, as the Hub's word (not `verified`).
fn hub_checker(info: &InstallInfo) -> Option<CheckerRecord> {
    let e = &info.evidence;
    (e.verdict.as_deref().is_some_and(|v| v != "not_run") || e.checker_version.is_some()).then(|| CheckerRecord {
        version: e.checker_version.clone(),
        ruleset_version: e.ruleset_version.clone(),
        verdict: e.verdict.clone(),
        verified: false,
    })
}

/// The verdict of the public `hub-policy` ruleset for what the Hub recorded and brok observed, or `None` when the Hub
/// judged with a ruleset this brok does not have. With a local verification of the attestation, the signature and
/// provenance are the local results; without one they are the Hub's claims, as before.
fn local_verdict(info: &InstallInfo, attested: Option<&crate::attestation::Checked>) -> Option<hub_policy::Verdict> {
    let ruleset = HubRuleset::bundled();
    if info.policy.ruleset.id != ruleset.id || info.policy.ruleset.version != ruleset.version {
        return None;
    }
    let e = &info.evidence;
    let (signature, provenance) = match attested {
        Some(a) => (a.signature_verified, a.provenance_verified),
        None => (e.signature_verified, e.provenance_verified),
    };
    let input = PolicyInput {
        official: info.official,
        // A word this brok does not know is treated as the most restrictive one.
        package_moderation: match info.package_moderation.as_str() {
            "active" | "" => PackageModeration::Active,
            "suspended" => PackageModeration::Suspended,
            "delisted" => PackageModeration::Delisted,
            _ => PackageModeration::Quarantined,
        },
        version_moderation: match info.version_moderation.as_str() {
            "active" | "" => VersionModeration::Active,
            "blocked" => VersionModeration::Blocked,
            _ => VersionModeration::Quarantined,
        },
        digest: info.digest.clone(),
        observed_digest: None,
        source_count: info.sources.len(),
        evidence: hub_policy::Evidence {
            verdict: match e.verdict.as_deref() {
                Some("passed") => AnalysisVerdict::Passed,
                Some("failed") => AnalysisVerdict::Failed,
                Some("error") => AnalysisVerdict::Error,
                _ => AnalysisVerdict::NotRun,
            },
            analyzed_digest: e.analyzed_digest.clone(),
            checker_version: e.checker_version.clone(),
            ruleset_version: e.ruleset_version.clone(),
            signature_verified: signature,
            provenance_verified: provenance,
            policy_passed: e.policy_passed,
        },
    };
    // The artifact digest is checked against the Hub's list separately (it is the SHA-256 of the file brok holds), so
    // `digest_changed` is not asked here: it would compare it with the *version* digest, which differs for versions
    // with one artifact per platform.
    Some(hub_policy::evaluate(&input, &ruleset))
}

fn check_answer(info: &InstallInfo, asked: &Coordinate) -> Result<()> {
    ensure!(
        info.namespace == asked.namespace && info.name == asked.name,
        "the Hub answered about {}/{} when {}/{} was asked: refused",
        info.namespace,
        info.name,
        asked.namespace,
        asked.name
    );
    let version: semver::Version =
        info.version.parse().with_context(|| format!("the Hub gave `{}` as a version", info.version))?;
    if let Some(wanted) = &asked.version {
        ensure!(&version == wanted, "the Hub answered with version {version} when {wanted} was asked: refused");
    }
    Ok(())
}

/// One thing `brok shard verify` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Whether it is a problem (`false`: a note).
    pub problem: bool,
    /// For a person.
    pub message: String,
}

/// Checks the installed files against `shards.lock`, offline: the executable, the pocket contexts, the tree hash of the
/// folder and the permissions that were approved. Shards that did not come from the Hub have only the executable and
/// the pockets to check.
pub fn verify_installed(shard: &InstalledShard) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut add = |problem: bool, message: String| findings.push(Finding { problem, message });
    let name = &shard.manifest.name;
    let Some(lock) = &shard.lock else {
        add(true, format!("{name} has no entry in shards.lock: there is nothing to check it against"));
        return findings;
    };
    if let Some(executable) = shard.executable() {
        match std::fs::read(&executable) {
            Ok(bytes) if hex::encode(Sha256::digest(&bytes)) == lock.binary_sha256 => {
                add(false, "the executable matches shards.lock".into());
            }
            Ok(_) => {
                add(true, format!("{} does not match the SHA-256 in shards.lock: it was changed", executable.display()))
            }
            Err(e) => add(true, format!("cannot read {}: {e}", executable.display())),
        }
    }
    if !shard.manifest.contexts.is_empty() || !lock.contexts.is_empty() {
        for (problem, message) in crate::contexts::verify(&shard.dir, &shard.manifest.contexts, &lock.contexts) {
            add(problem, message);
        }
    }
    let Some(hub) = &lock.hub else {
        add(false, format!("{name} was not installed from the Hub: there is no tree hash or verdict to check"));
        return findings;
    };
    match treehash::hash_dir(&shard.dir, &Limits::default()) {
        Ok(digest) if digest.to_string() == hub.installed_tree_hash => {
            add(false, format!("the installed files match their tree hash ({})", hub.installed_tree_hash));
        }
        Ok(digest) => add(
            true,
            format!(
                "the files in {} are not the ones that were installed (tree hash {digest}, shards.lock has {}). A shard \
                 that writes into its own folder causes this too; reinstall with --force to be sure",
                shard.dir.display(),
                hub.installed_tree_hash
            ),
        ),
        Err(e) => add(true, format!("the installed files cannot be hashed: {e}")),
    }
    let now = shard.manifest.capability_report();
    let widened = hub::permissions_widened(&hub.declared_permissions, &now);
    if widened.is_empty() {
        add(false, "the permissions are the ones that were approved".into());
    } else {
        add(true, format!("the manifest asks for more than was approved: {}", widened.join("; ")));
    }
    if hub.verdict.accepted_unverified {
        add(
            false,
            if hub.verdict.quarantined_acknowledged.is_some() {
                "its `warn` reasons were accepted together with the quarantine when it was installed (--allow-unverified, or the one typed confirmation)"
            } else {
                "it was installed with --allow-unverified: the Hub's policy had said `warn`"
            }
            .into(),
        );
    }
    if let Some(at) = &hub.verdict.quarantined_acknowledged {
        add(
            false,
            format!(
                "it was installed while the Hub listed it as quarantined (reviewed by moderators, not found safe), \
                 which you acknowledged with --allow-quarantined at {at}"
            ),
        );
    }
    match &hub.attestation {
        Some(a) if a.status == "verified" => add(
            false,
            format!(
                "the signature was verified locally when it was installed (signed by {})",
                a.signer.as_deref().unwrap_or("?")
            ),
        ),
        Some(a) => add(
            false,
            format!(
                "the signature was not verified when it was installed: {}",
                a.reason.as_deref().unwrap_or("not checked")
            ),
        ),
        None => add(false, "the signature and provenance were not checked locally when it was installed".into()),
    }
    findings
}

/// Asks the Hub for the version that is installed and reports what changed since: moderation, a verdict that is now
/// `deny`, a digest that is no longer the one that was installed.
pub async fn verify_online(hub: &Hub, shard: &InstalledShard) -> Result<Vec<Finding>> {
    let record = shard
        .lock
        .as_ref()
        .and_then(|lock| lock.hub.as_ref())
        .with_context(|| format!("{} was not installed from the Hub", shard.manifest.name))?;
    let coordinate = Coordinate {
        namespace: record.namespace.clone(),
        name: record.package.clone(),
        version: Some(shard.manifest.version.clone()),
    };
    let info = hub.install_info(&coordinate, Some(&record.artifact.digest)).await?;
    let mut findings = Vec::new();
    if hub::is_quarantined(&info) {
        let acknowledged = record.verdict.quarantined_acknowledged.as_deref();
        findings.push(Finding {
            problem: true,
            message: format!(
                "the Hub lists this version as quarantined: its moderators are reviewing it and have not found it \
                 safe{}. Remove it (brok shard remove) or wait for the review; see {}",
                acknowledged
                    .map(|at| format!(" (you acknowledged the quarantine at install time, {at})"))
                    .unwrap_or_default(),
                hub::QUARANTINE_DOCS
            ),
        });
    }
    match hub::gate(&info, true, true) {
        Ok(_) if hub::is_quarantined(&info) => {}
        Ok(_) if info.policy.decision == "allow" => {
            findings.push(Finding { problem: false, message: "the Hub's policy still allows it".into() })
        }
        Ok(_) => findings.push(Finding {
            problem: false,
            message: format!(
                "the Hub's policy says `{}` for this version: {}",
                info.policy.decision,
                info.policy.reasons.iter().map(|r| r.code.as_str()).collect::<Vec<_>>().join(", ")
            ),
        }),
        Err(e) => findings.push(Finding { problem: true, message: format!("{e:#}") }),
    }
    if info.digest != record.version_digest {
        findings.push(Finding {
            problem: true,
            message: format!(
                "the Hub now lists digest {} for this version, not {}",
                info.digest, record.version_digest
            ),
        });
    }
    Ok(findings)
}

/// The version `brok shard update` would install, or `None` when the installed one is the newest the Hub lists
/// (or newer).
pub async fn newer_version(hub: &Hub, shard: &InstalledShard) -> Result<Option<(Coordinate, InstallInfo)>> {
    let Some(record) = shard.lock.as_ref().and_then(|lock| lock.hub.as_ref()) else { return Ok(None) };
    let latest = Coordinate { namespace: record.namespace.clone(), name: record.package.clone(), version: None };
    let info = hub.install_info(&latest, None).await?;
    check_answer(&info, &latest)?;
    let version: semver::Version = info.version.parse()?;
    if version <= shard.manifest.version {
        return Ok(None);
    }
    Ok(Some((Coordinate { version: Some(version), ..latest }, info)))
}
