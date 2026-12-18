//! What the consent step of an install is given, what it may answer, and why an install can be refused.
//!
//! A terminal prompt and `--yes` need only the display lines of a report (see [`crate::Consent::approve`]). An editor
//! needs the same facts as data (ADR 0041, section 7): the verdict with the Hub's and the locally reproduced decision,
//! the evidence, the digests, the publisher, what an update widens. [`ConsentRequest`] carries them, and
//! [`ConsentDecision`] is the answer, with the two extra approvals that are not decided up front in that mode.
//!
//! Every refusal that is a decision of brok's own, and not an accident, is a [`Refusal`] with a [`RefusalCode`], so a
//! caller that must say why (the editor protocol) does not parse messages. [`code_of`] maps any error of an install to
//! a code.

use std::fmt;

use brok_sdk::ShardManifest;

use crate::hub::HubError;
use crate::hub_install::DigestMismatch;
use crate::registry::ShardSource;

/// Why an install was refused, in the words of ADR 0041's `error` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalCode {
    /// The Hub lists another version digest than the pinned one.
    DigestMismatch,
    /// The Hub has no such package or version.
    NotFound,
    /// The package or the version is quarantined, suspended, delisted or blocked on the Hub.
    Moderated,
    /// The verdict is `deny` (the Hub's, or the one brok reproduced).
    Deny,
    /// A package from another registry whose publisher is not verified and trusted (ADR 0038).
    PublisherNotAllowed,
    /// The same or a newer version is installed.
    AlreadyInstalled,
    /// The name is installed from another source.
    OtherSource,
    /// The package has no program for this platform and asks brok to build it.
    BuildNeeded,
    /// The person said no, or did not answer.
    Declined,
    /// The Hub or the artifact's server did not answer, or not in a usable way.
    HubUnreachable,
    /// The Hub address comes from `hub.url` in `brok.yml`: not used by a link-driven install.
    HubNotDefault,
    /// The artifact is not what the Hub listed (SHA-256, tree hash, limits, attestation).
    ArtifactRejected,
    /// Anything else.
    Failed,
}

impl RefusalCode {
    /// The code as the protocol spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DigestMismatch => "digest_mismatch",
            Self::NotFound => "not_found",
            Self::Moderated => "moderated",
            Self::Deny => "deny",
            Self::PublisherNotAllowed => "publisher_not_allowed",
            Self::AlreadyInstalled => "already_installed",
            Self::OtherSource => "other_source",
            Self::BuildNeeded => "build_needed",
            Self::Declined => "declined",
            Self::HubUnreachable => "hub_unreachable",
            Self::HubNotDefault => "hub_not_default",
            Self::ArtifactRejected => "artifact_rejected",
            Self::Failed => "failed",
        }
    }
}

/// A refusal with its code. `Display` is the message for a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// What kind of refusal.
    pub code: RefusalCode,
    message: String,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refusal {}

/// An error that says its code.
pub fn refusal(code: RefusalCode, message: impl Into<String>) -> anyhow::Error {
    Refusal { code, message: message.into() }.into()
}

/// `Err(refusal)` unless `ok`.
pub(crate) fn ensure_or(ok: bool, code: RefusalCode, message: impl FnOnce() -> String) -> anyhow::Result<()> {
    if ok { Ok(()) } else { Err(refusal(code, message())) }
}

/// The code of an error of an install: its own, or the one of what went wrong underneath.
pub fn code_of(error: &anyhow::Error) -> RefusalCode {
    for cause in error.chain() {
        if let Some(refusal) = cause.downcast_ref::<Refusal>() {
            return refusal.code;
        }
        if cause.downcast_ref::<DigestMismatch>().is_some() {
            return RefusalCode::DigestMismatch;
        }
        if let Some(hub) = cause.downcast_ref::<HubError>() {
            return match hub {
                HubError::Api { code, status, .. } if code == "not_found" || *status == 404 => RefusalCode::NotFound,
                HubError::Api { .. } => RefusalCode::Failed,
                HubError::Redirected { .. } | HubError::Unreachable { .. } => RefusalCode::HubUnreachable,
            };
        }
    }
    RefusalCode::Failed
}

/// An approval that is not given up front but asked with the consent, in the order of the protocol's `needs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// The verdict is `warn`: the same switch as `--allow-unverified`.
    AllowUnverified,
    /// An update asks for more than the version the user approved: the same switch as `--accept-permission-changes`.
    AcceptPermissionChanges,
}

impl Need {
    /// The word of the protocol.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AllowUnverified => "allow_unverified",
            Self::AcceptPermissionChanges => "accept_permission_changes",
        }
    }
}

/// The answer of a consent step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConsentDecision {
    /// Install.
    pub approve: bool,
    /// The person accepts a `warn` verdict. Counts only when [`Need::AllowUnverified`] was asked.
    pub allow_unverified: bool,
    /// The person accepts a widening of the permissions. Counts only when [`Need::AcceptPermissionChanges`] was asked.
    pub accept_permission_changes: bool,
}

impl ConsentDecision {
    /// Yes, with no extra approval.
    pub fn approved() -> Self {
        Self { approve: true, ..Self::default() }
    }

    /// Whether `need` was given.
    pub fn grants(&self, need: Need) -> bool {
        match need {
            Need::AllowUnverified => self.allow_unverified,
            Need::AcceptPermissionChanges => self.accept_permission_changes,
        }
    }
}

/// What the Hub lists and brok found about a package, for the consent of a Hub install.
#[derive(Debug, Clone)]
pub struct HubConsent {
    /// The Hub API that was asked.
    pub url: String,
    /// `namespace/name`.
    pub package: String,
    /// The version that is being installed.
    pub version: String,
    /// The publisher.
    pub publisher: PublisherConsent,
    /// `--expect-digest` was given and matched.
    pub pinned: bool,
    /// The Hub lists the package or version as quarantined and the person passed `--allow-quarantined` (ADR 0042).
    /// The consent step of a terminal asks for its own confirmation; the editor protocol never gets here.
    pub quarantined: bool,
    /// The answer to the quarantine question also acknowledges the `warn` reasons listed beside it
    /// (`HubInstallOptions::guided_quarantine`, ADR 0042 amended): the terminal says so in its question.
    pub acknowledges_warnings: bool,
    /// The digests brok records in `shards.lock`.
    pub digests: DigestsConsent,
    /// The verdict.
    pub verdict: VerdictConsent,
    /// What was checked, and by whom.
    pub evidence: Vec<EvidenceConsent>,
}

/// The publisher, in the Hub's words (a field the Hub left out is false).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublisherConsent {
    /// The namespace.
    pub namespace: String,
    /// The Hub verified who the publisher is.
    pub verified: bool,
    /// The Hub lists the publisher as trusted.
    pub trusted: bool,
    /// The Hub lists the package as official.
    pub official: bool,
    /// No shard of this namespace is installed from a Hub in this workspace.
    pub first_in_workspace: bool,
}

/// The digests of an install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestsConsent {
    /// The version digest the Hub lists.
    pub version: String,
    /// The SHA-256 of the artifact brok downloaded.
    pub artifact: String,
    /// The tree hash brok computed.
    pub tree: String,
}

/// The verdict of an install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerdictConsent {
    /// The stricter of the Hub's and the local decision: `allow` or `warn` (`deny` never gets this far).
    pub decision: String,
    /// What the Hub said.
    pub hub_decision: String,
    /// What the public ruleset says about the same evidence, when brok has that ruleset.
    pub local_decision: Option<String>,
    /// The Hub's tier.
    pub tier: String,
    /// `hub-policy 1.0.0` and the like.
    pub ruleset: Option<String>,
    /// `(code, message)` of the Hub's reasons.
    pub reasons: Vec<(String, String)>,
}

/// One kind of evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceConsent {
    /// `checker`, `signature` or `provenance`.
    pub kind: &'static str,
    /// `passed`, `failed`, `verified`, `not_verified` or `missing`. Signature and provenance are `verified` only when
    /// brok verified them itself.
    pub status: &'static str,
    /// For a person.
    pub detail: Option<String>,
}

/// Everything a consent step is told.
#[derive(Debug, Clone, Copy)]
pub struct ConsentRequest<'a> {
    /// The shard that would be installed (the publisher's text).
    pub manifest: &'a ShardManifest,
    /// The lines a terminal prompt shows after the title, from the Hub, brok and the manifest.
    pub report: &'a [String],
    /// Where it comes from.
    pub provenance: &'a ShardSource,
    /// The Hub facts; `None` for git and path sources.
    pub hub: Option<&'a HubConsent>,
    /// The version an update replaces.
    pub installed: Option<&'a semver::Version>,
    /// What this version asks for beyond the one that was approved.
    pub widened: &'a [String],
    /// Approvals the answer must carry. Empty unless the caller asked for them to be decided here.
    pub needs: &'a [Need],
    /// The pocket contexts the shard ships, checked and rebuilt from their sources (ADR 0045). Empty for others.
    pub pockets: &'a [crate::contexts::CheckedPocket],
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::*;

    #[test]
    fn the_code_is_found_under_context_and_for_the_hub_errors() {
        let error = refusal(RefusalCode::Deny, "no").context("while installing");
        assert_eq!(code_of(&error), RefusalCode::Deny);
        let missing: anyhow::Error = HubError::Api {
            status: 404,
            code: "not_found".into(),
            message: "x".into(),
            request: None,
            retry_after: None,
        }
        .into();
        assert_eq!(code_of(&missing.context("asking")), RefusalCode::NotFound);
        let down: anyhow::Error = HubError::Unreachable { url: "u".into(), reason: "r".into() }.into();
        assert_eq!(code_of(&down), RefusalCode::HubUnreachable);
        let other: anyhow::Result<()> = Err(anyhow::anyhow!("something")).context("else");
        assert_eq!(code_of(&other.unwrap_err()), RefusalCode::Failed);
        for code in [RefusalCode::DigestMismatch, RefusalCode::HubNotDefault, RefusalCode::PublisherNotAllowed] {
            assert!(code.as_str().chars().all(|c| c.is_ascii_lowercase() || c == '_'));
        }
    }

    #[test]
    fn an_answer_grants_only_what_it_carries() {
        let answer = ConsentDecision { approve: true, allow_unverified: true, accept_permission_changes: false };
        assert!(answer.grants(Need::AllowUnverified) && !answer.grants(Need::AcceptPermissionChanges));
        assert!(!ConsentDecision::default().approve && ConsentDecision::approved().approve);
    }
}
