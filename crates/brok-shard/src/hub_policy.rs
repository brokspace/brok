//! The installation policy of the Shard Hub, reproduced locally from its public, versioned ruleset
//! (`rulesets/hub-policy.json`, also served by the Hub at `/api/v1/policy/ruleset`).
//!
//! The verdict is a pure function of recorded evidence: it holds no clock, network or environment, so the Hub, the CLI
//! and a laptop give the same answer for the same input. It says which published rules the evidence meets. It never
//! says a package is safe: a missing signal is "not verified", not "safe".
//!
//! [`policy_passed_for`] is the rule behind the `Hub Policy Passed` signal: a passing report about this very digest,
//! from a checker that is not older than the ruleset's minimum, judged against this ruleset version.

use semver::Version;
use serde::{Deserialize, Serialize};

const HUB_POLICY: &str = include_str!("../rulesets/hub-policy.json");

/// The public ruleset: its identity, the oldest checker it accepts and the tiers.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubRuleset {
    /// `hub-policy`.
    pub id: String,
    /// SemVer of the ruleset. Evidence judged against another version is not accepted as current.
    pub version: String,
    /// A checker older than this produced evidence the rules do not accept.
    pub min_checker_version: String,
    /// Which controls each tier requires (informational: the rules themselves are in [`evaluate`]).
    pub tiers: serde_json::Value,
    /// What each decision means.
    pub decisions: serde_json::Value,
}

impl HubRuleset {
    /// The ruleset that ships with this checker.
    pub fn bundled() -> Self {
        serde_json::from_str(HUB_POLICY).expect("rulesets/hub-policy.json is valid (tested)")
    }

    /// A ruleset read from a file, for example the answer of the Hub saved to disk.
    pub fn from_json(json: &str) -> Result<Self, String> {
        let ruleset: Self = serde_json::from_str(json).map_err(|e| e.to_string())?;
        for (name, v) in [("version", &ruleset.version), ("minCheckerVersion", &ruleset.min_checker_version)] {
            Version::parse(v).map_err(|_| format!("`{name}` is not a SemVer version: {v}"))?;
        }
        Ok(ruleset)
    }
}

/// How the Hub moderates a package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageModeration {
    /// Normal.
    #[default]
    Active,
    /// Suspended by the Hub.
    Suspended,
    /// Under review.
    Quarantined,
    /// Removed from the catalog.
    Delisted,
}

/// How the Hub moderates a version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionModeration {
    /// Normal.
    #[default]
    Active,
    /// Under review.
    Quarantined,
    /// Refused.
    Blocked,
}

/// The overall result of an analysis, as the Hub records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisVerdict {
    /// No analysis recorded.
    #[default]
    NotRun,
    /// Passed.
    Passed,
    /// Failed.
    Failed,
    /// Could not finish.
    Error,
}

/// The analysis evidence of a version.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Evidence {
    /// Result of the analysis.
    pub verdict: AnalysisVerdict,
    /// The digest the checker analysed.
    pub analyzed_digest: Option<String>,
    /// The checker's version.
    pub checker_version: Option<String>,
    /// The ruleset version the report was judged against.
    pub ruleset_version: Option<String>,
    /// Whether a signature over the artifact was verified.
    pub signature_verified: bool,
    /// Whether provenance of the artifact was verified.
    pub provenance_verified: bool,
    /// Whether `Hub Policy Passed` was recorded.
    pub policy_passed: bool,
}

/// Everything the verdict depends on. This is the shape of the Hub's install answer (extra fields are ignored).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PolicyInput {
    /// An official package.
    pub official: bool,
    /// Moderation of the package.
    pub package_moderation: PackageModeration,
    /// Moderation of the version.
    pub version_moderation: VersionModeration,
    /// The digest recorded when the version was published.
    pub digest: String,
    /// The digest of the artifact the caller holds, when it has one (a digest changed under the same version).
    pub observed_digest: Option<String>,
    /// The Hub's install answer lists `sources`; only how many matters here.
    #[serde(deserialize_with = "count", rename = "sources")]
    pub source_count: usize,
    /// The recorded evidence.
    pub evidence: Evidence,
}

fn count<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    Ok(Vec::<serde::de::IgnoredAny>::deserialize(d)?.len())
}

/// `allow`, `warn` or `deny`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// The evidence meets every rule of the tier.
    Allow,
    /// Installable only with an explicit warning and a local policy that allows it.
    Warn,
    /// Refused.
    Deny,
}

impl Decision {
    /// The word used in reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Warn => "warn",
            Self::Deny => "deny",
        }
    }
}

/// One reason of a verdict.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Reason {
    /// A stable code.
    pub code: String,
    /// `deny` refuses the install, `warn` asks for an explicit warning.
    pub severity: Decision,
    /// For a person; not part of the contract.
    #[serde(default)]
    pub message: String,
}

/// The verdict of a ruleset for an input.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Verdict {
    /// The ruleset that decided.
    pub ruleset: RulesetId,
    /// The decision.
    pub decision: Decision,
    /// `official` or `community`.
    pub tier: String,
    /// Why, in a stable order.
    pub reasons: Vec<Reason>,
}

/// A ruleset's identity.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RulesetId {
    /// `hub-policy`.
    pub id: String,
    /// Its version.
    pub version: String,
}

fn reason(code: &str, severity: Decision, message: &str) -> Reason {
    Reason { code: code.to_owned(), severity, message: message.to_owned() }
}

fn at_least(version: &str, minimum: &str) -> bool {
    match (Version::parse(version), Version::parse(minimum)) {
        (Ok(v), Ok(m)) => v >= m,
        _ => false,
    }
}

/// The verdict of `ruleset` for `input`.
pub fn evaluate(input: &PolicyInput, ruleset: &HubRuleset) -> Verdict {
    use Decision::{Deny, Warn};
    let mut reasons = Vec::new();
    let tier = if input.official { "official" } else { "community" };

    if input.version_moderation == VersionModeration::Blocked {
        reasons.push(reason("blocked", Deny, "This version is blocked."));
    }
    if input.version_moderation == VersionModeration::Quarantined
        || input.package_moderation == PackageModeration::Quarantined
    {
        reasons.push(reason("quarantined", Deny, "Quarantined pending review."));
    }
    if input.package_moderation == PackageModeration::Suspended {
        reasons.push(reason("suspended", Deny, "The package is suspended."));
    }
    if input.package_moderation == PackageModeration::Delisted {
        reasons.push(reason("delisted", Deny, "The package was removed from the catalog."));
    }
    if input.observed_digest.as_deref().is_some_and(|o| !o.is_empty() && o != input.digest) {
        reasons.push(reason(
            "digest_changed",
            Deny,
            "The artifact does not match the digest recorded for this version.",
        ));
    }
    if input.source_count == 0 {
        reasons.push(reason("no_sources", Deny, "No distribution source is recorded."));
    }

    let e = &input.evidence;
    match e.verdict {
        AnalysisVerdict::NotRun => {
            reasons.push(reason("no_analysis", Warn, "No analysis has been recorded for this version."))
        }
        AnalysisVerdict::Failed => {
            reasons.push(reason("analysis_failed", Warn, "The analysis reported failed controls."))
        }
        AnalysisVerdict::Error => reasons.push(reason("analysis_error", Warn, "The analysis could not complete.")),
        AnalysisVerdict::Passed => {}
    }
    if e.verdict != AnalysisVerdict::NotRun {
        if e.analyzed_digest.as_deref() != Some(input.digest.as_str()) {
            reasons.push(reason("analysis_digest_mismatch", Warn, "The analysis is about a different artifact."));
        }
        if !e.checker_version.as_deref().is_some_and(|v| at_least(v, &ruleset.min_checker_version)) {
            reasons.push(reason("checker_stale", Warn, "The analysis used a checker older than the ruleset accepts."));
        }
        if e.ruleset_version.as_deref() != Some(ruleset.version.as_str()) {
            reasons.push(reason("ruleset_unknown", Warn, "The analysis was judged against another ruleset version."));
        }
    }
    if input.official {
        if !e.signature_verified {
            reasons.push(reason("missing_signature", Deny, "Official packages require a verified signature."));
        }
        if !e.provenance_verified {
            reasons.push(reason("missing_provenance", Deny, "Official packages require verified provenance."));
        }
        if !e.policy_passed {
            reasons.push(reason("policy_not_passed", Deny, "Official packages require Hub Policy Passed."));
        }
    }

    let decision = if reasons.iter().any(|r| r.severity == Deny) {
        Deny
    } else if reasons.is_empty() {
        Decision::Allow
    } else {
        Warn
    };
    Verdict {
        ruleset: RulesetId { id: ruleset.id.clone(), version: ruleset.version.clone() },
        decision,
        tier: tier.to_owned(),
        reasons,
    }
}

/// A report as the Hub records it: what `Hub Policy Passed` is decided from.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportFacts {
    /// `passed`, `failed`, `not_run` or `error`.
    pub verdict: String,
    /// The digest the report is about.
    pub analyzed_digest: String,
    /// The checker's version.
    pub checker_version: String,
    /// The ruleset the report was judged against.
    pub ruleset_version: String,
}

/// Whether a report may claim `Hub Policy Passed` for the version with `version_digest`: a passing verdict about this
/// very digest, from a checker that is not older than the ruleset's minimum, against this ruleset version.
pub fn policy_passed_for(report: &ReportFacts, version_digest: &str, ruleset: &HubRuleset) -> bool {
    report.verdict == "passed"
        && report.analyzed_digest == version_digest
        && at_least(&report.checker_version, &ruleset.min_checker_version)
        && report.ruleset_version == ruleset.version
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundled_ruleset_reads() {
        let r = HubRuleset::bundled();
        assert_eq!((r.id.as_str(), r.version.as_str()), ("hub-policy", "1.0.0"));
        assert!(
            HubRuleset::from_json(
                "{\"id\":\"x\",\"version\":\"nope\",\"minCheckerVersion\":\"0.1.0\",\"tiers\":{},\"decisions\":{}}"
            )
            .is_err()
        );
    }
}
