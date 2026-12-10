//! The accepted findings baseline of `brok review`
//! ([ADR 0031](https://github.com/brokspace/brok/blob/staging/docs/adr/0031-review-gate-accepted-findings-baseline.md),
//! brokspace/brok#497).
//!
//! A repository can commit a list of findings a person looked at and
//! accepted, typically made-up credentials in tests. A review marks the
//! findings on that list as suppressed (`suppression.source: baseline`):
//! they stay in the report, count nowhere and never fail the gate. Every
//! other finding stays active.
//!
//! - **Where it is read from**: the commit the review is based on, as git
//!   objects ([`Baseline::read_committed`]), never the head being reviewed and
//!   never the working tree, so a change cannot accept its own findings.
//! - **What identifies a finding**: not [`Finding::fingerprint`]. That one
//!   hashes the *masked* evidence, so two different secrets on a line with the
//!   same shape have one value, and a replaced secret would inherit the
//!   suppression of the one it replaces. The baseline binds an entry to the
//!   rule, the file and the text of the added line (the whole block for a
//!   private key), hashed with a random per-file salt and stretched
//!   ([`Baseline::fingerprint`]). Line numbers are not part of it, so moving
//!   code does not break a match.
//! - **What is stored**: the fingerprint, the rule, the path and a reason.
//!   Never a value, never the text of a line.
//! - **What goes wrong**: a baseline that cannot be read, parsed or validated
//!   accepts nothing, and the run says so ([`apply_trusted`]).

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::analyze::{clip, git};
use super::diff::{ChangeKind, Diff, DiffFile};
use super::report::{
    AnalyzerRun, AnalyzerStatus, Finding, FindingKind, Report, Summary, Suppression, SuppressionSource, check_path,
};
use crate::memory::mask_secrets;

/// Where the baseline is, relative to the top of the repository. Next to
/// `brok.yml`, which `brok init` commits: `.brokspace/.gitignore` does not
/// ignore it.
pub const BASELINE_PATH: &str = ".brokspace/review-baseline.json";
/// The version of the file's format this brok reads and writes.
pub const BASELINE_VERSION: u32 = 1;
/// A baseline larger than this is refused, before it is parsed.
pub const MAX_BASELINE_BYTES: u64 = 1024 * 1024;
/// A baseline with more entries is refused.
pub const MAX_ENTRIES: usize = 5_000;
/// Characters of a reason.
pub const MAX_REASON_CHARS: usize = 300;
/// Id of the analyzer entry a report gets when a baseline was read.
pub const BASELINE_ANALYZER: &str = "baseline";
/// The rules a baseline can accept: values that look like secrets. A credential
/// file is never accepted (its content is not read), and neither is a model's
/// finding or any other rule.
pub const RULES: [&str; 2] = ["secrets/secret-value", "secrets/private-key"];

/// Hash rounds that make guessing a value from an entry cost time.
const STRETCH_ROUNDS: u32 = 4_096;
/// Lines of a private key block that identify it.
const MAX_KEY_LINES: usize = 200;
const DOMAIN: &[u8] = b"brok-review-baseline/v1";
const FINGERPRINT_PREFIX: &str = "sha256:";

/// The file `.brokspace/review-baseline.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Baseline {
    /// [`BASELINE_VERSION`]. A newer file is refused: it may mean something
    /// this brok does not know.
    pub version: u32,
    /// 16 random bytes in lowercase hex, made when the file is created and
    /// kept by every update. It makes the fingerprints of one repository
    /// useless for another and rules out precomputed tables of guesses.
    pub salt: String,
    /// The accepted findings, in the order of [`Baseline::to_json`].
    pub findings: Vec<Entry>,
}

/// One accepted finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Entry {
    /// `sha256:` and 64 lowercase hex digits: [`Baseline::fingerprint`].
    pub fingerprint: String,
    /// The rule of the finding: one of [`RULES`].
    pub rule: String,
    /// The file, relative to the top of the repository, with `/`. For a
    /// renamed file the finding is also matched against the old path.
    pub path: String,
    /// Why it was accepted. A made-up value, not a real one; not a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Why a baseline cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum BaselineError {
    /// Not JSON, an unknown field, or a field of the wrong type.
    #[error("the baseline is not a valid baseline file: {0}")]
    Json(#[from] serde_json::Error),
    /// Written by a newer brok.
    #[error("baseline version {0} is not supported (this brok reads version {BASELINE_VERSION}): upgrade brok")]
    Unsupported(u32),
    /// A value breaks a rule of the format.
    #[error("invalid baseline: {0}")]
    Invalid(String),
    /// It could not be read from git.
    #[error("cannot read the baseline: {0}")]
    Read(String),
}

/// A finding that a baseline can hold, and what would stand for it there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// What names it on a command line: 12 hex digits that depend only on the
    /// rule, the file and the text, not on the salt, so that the same finding
    /// has the same id in a preview and in the run that accepts it, even
    /// before a baseline (and its salt) exists. Never stored and never in a
    /// report. See [`candidate_id`].
    pub id: String,
    /// The entry's fingerprint under the salt of the baseline asked.
    pub fingerprint: String,
    /// `secrets/secret-value` or `secrets/private-key`.
    pub rule_id: String,
    /// The file, on the new side.
    pub path: String,
    /// The line of the finding.
    pub line: Option<u32>,
    /// The masked evidence of the finding.
    pub evidence: Vec<String>,
    /// Whether the baseline already holds it.
    pub accepted: bool,
}

/// What [`Baseline::apply`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// Findings marked as suppressed.
    pub suppressed: usize,
    /// Fingerprints of the entries that matched a finding.
    pub matched: BTreeSet<String>,
}

impl Baseline {
    /// A baseline with no entries and a new random salt.
    ///
    /// # Errors
    ///
    /// [`BaselineError::Read`] when the system has no random numbers.
    pub fn new() -> Result<Self, BaselineError> {
        let mut salt = [0u8; 16];
        getrandom::fill(&mut salt).map_err(|e| BaselineError::Read(format!("no random numbers: {e}")))?;
        Ok(Self { version: BASELINE_VERSION, salt: hex::encode(salt), findings: Vec::new() })
    }

    /// Reads and validates a baseline. Strict: an unknown field, a repeated
    /// key, an entry that breaks a rule or a file over [`MAX_BASELINE_BYTES`]
    /// is an error, and so is a version this brok does not know.
    ///
    /// # Errors
    ///
    /// [`BaselineError`] says what is wrong.
    pub fn parse(text: &str) -> Result<Self, BaselineError> {
        if text.len() as u64 > MAX_BASELINE_BYTES {
            return Err(BaselineError::Invalid(format!("larger than {MAX_BASELINE_BYTES} bytes")));
        }
        #[derive(Deserialize)]
        struct Version {
            version: u32,
        }
        let version: Version = serde_json::from_str(text)?;
        if version.version > BASELINE_VERSION {
            return Err(BaselineError::Unsupported(version.version));
        }
        let baseline: Self = serde_json::from_str(text)?;
        baseline.validate()?;
        Ok(baseline)
    }

    /// Checks what serde cannot: version, salt, entry count, fingerprints,
    /// rules, paths, reasons and duplicates.
    ///
    /// # Errors
    ///
    /// [`BaselineError::Invalid`] with the first rule broken.
    pub fn validate(&self) -> Result<(), BaselineError> {
        let invalid = |m: String| Err(BaselineError::Invalid(m));
        if self.version == 0 {
            return invalid("version must be 1 or more".into());
        }
        if self.version > BASELINE_VERSION {
            return Err(BaselineError::Unsupported(self.version));
        }
        if self.salt.len() != 32 || !is_lower_hex(&self.salt) {
            return invalid("salt must be 32 lowercase hex digits".into());
        }
        if self.findings.len() > MAX_ENTRIES {
            return invalid(format!("{} entries, over the limit of {MAX_ENTRIES}", self.findings.len()));
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, entry) in self.findings.iter().enumerate() {
            let at = |m: &str| BaselineError::Invalid(format!("entry {i} ({}): {m}", clip(&entry.path, 80)));
            let valid_fingerprint = entry
                .fingerprint
                .strip_prefix(FINGERPRINT_PREFIX)
                .is_some_and(|digits| digits.len() == 64 && is_lower_hex(digits));
            if !valid_fingerprint {
                return Err(at("fingerprint must be `sha256:` and 64 lowercase hex digits"));
            }
            if !RULES.contains(&entry.rule.as_str()) {
                return Err(at(&format!("rule must be one of {}", RULES.join(", "))));
            }
            check_path(&entry.path).map_err(|e| at(&e.to_string()))?;
            if let Some(reason) = &entry.reason {
                check_reason(reason).map_err(|m| at(&m))?;
            }
            if let Some(first) = seen.insert(entry.fingerprint.as_str(), i) {
                return invalid(format!("entries {first} and {i} have the same fingerprint {}", entry.fingerprint));
            }
        }
        Ok(())
    }

    /// The file as brok writes it: entries by path, rule and fingerprint,
    /// two-space indent, a newline at the end. The same baseline is always the
    /// same bytes.
    pub fn to_json(&self) -> String {
        let mut canonical = self.clone();
        canonical.findings.sort_by(|a, b| (&a.path, &a.rule, &a.fingerprint).cmp(&(&b.path, &b.rule, &b.fingerprint)));
        // A struct of strings and numbers cannot fail to serialize.
        serde_json::to_string_pretty(&canonical).unwrap_or_default() + "\n"
    }

    /// Whether `text` is exactly what [`Baseline::to_json`] writes for it.
    pub fn is_canonical(&self, text: &str) -> bool {
        self.to_json() == text
    }

    /// The baseline in `commit`, read from git objects: `Ok(None)` when the
    /// commit has no baseline file. Nothing is checked out and the working
    /// tree is not read.
    ///
    /// # Errors
    ///
    /// [`BaselineError`] when the file is there and cannot be used: not a
    /// regular file, too large, unreadable, or invalid.
    pub fn read_committed(root: &Path, commit: &str) -> Result<Option<Self>, BaselineError> {
        let read = |m: String| BaselineError::Read(m);
        let listed = git(root, &["ls-tree", "-z", commit, "--", BASELINE_PATH]).map_err(read)?;
        let listed = String::from_utf8_lossy(&listed);
        let Some(line) = listed.split('\0').find(|l| !l.is_empty()) else { return Ok(None) };
        // `<mode> SP <type> SP <object> TAB <path>`
        let (meta, name) = line.split_once('\t').ok_or_else(|| read(format!("unexpected git output {line:?}")))?;
        let mut parts = meta.split(' ');
        let (mode, kind, object) = (parts.next(), parts.next(), parts.next().unwrap_or_default());
        if name != BASELINE_PATH || kind != Some("blob") || !matches!(mode, Some("100644" | "100755")) {
            return Err(read(format!("{BASELINE_PATH} is not a regular file in {commit}")));
        }
        if !object.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(read(format!("unexpected object id {object:?}")));
        }
        let size = git(root, &["cat-file", "-s", object]).map_err(read)?;
        let size: u64 = String::from_utf8_lossy(&size).trim().parse().map_err(|_| read("unreadable size".into()))?;
        if size > MAX_BASELINE_BYTES {
            return Err(BaselineError::Invalid(format!("larger than {MAX_BASELINE_BYTES} bytes")));
        }
        let bytes = git(root, &["cat-file", "blob", object]).map_err(read)?;
        let text = String::from_utf8(bytes).map_err(|_| BaselineError::Invalid("not UTF-8".into()))?;
        Self::parse(&text).map(Some)
    }

    /// The fingerprint of a finding of `rule` in `path` whose added text is
    /// `block`: SHA-256 over the rule, the path and the trimmed lines of the
    /// block, then [`STRETCH_ROUNDS`] rounds of SHA-256 salted with this
    /// baseline's salt. The line number is not part of it.
    ///
    /// What it protects: nothing in the file reveals a value without a guess
    /// per entry that costs the rounds, and no table built for another
    /// repository applies. What it does not: a value anyone can guess (a
    /// word, `hunter2`) can still be confirmed by someone who has the file
    /// and tries. A baseline is for made-up values, which are in the
    /// repository anyway.
    pub fn fingerprint(&self, rule: &str, path: &str, block: &str) -> String {
        self.stretch(&digest(rule, path, block))
    }

    fn stretch(&self, digest: &[u8; 32]) -> String {
        let salt = hex::decode(&self.salt).unwrap_or_default();
        format!("{FINGERPRINT_PREFIX}{}", hex::encode(stretched(DOMAIN, &salt, digest)))
    }

    /// Marks the findings of `report` that this baseline accepts as
    /// suppressed (`source: baseline`, with the entry's reason) and counts the
    /// rest again. A finding matches an entry with the same rule and path (the
    /// old path too, for a renamed file) and the same added text. Only
    /// observed findings of [`RULES`] can match: a model's never does.
    pub fn apply(&self, report: &mut Report, diff: &Diff) -> Applied {
        let mut applied = Applied::default();
        let mut by_place: HashMap<(&str, &str), HashMap<&str, &Entry>> = HashMap::new();
        for entry in &self.findings {
            by_place.entry((entry.rule.as_str(), entry.path.as_str())).or_default().insert(&entry.fingerprint, entry);
        }
        if by_place.is_empty() {
            return applied;
        }
        let files: HashMap<&str, &DiffFile> = diff.files.iter().map(|f| (f.path.as_str(), f)).collect();
        for finding in &mut report.findings {
            if finding.suppression.is_some() || !holds(finding) {
                continue;
            }
            let Some(file) = files.get(finding.location.path.as_str()) else { continue };
            let Some(block) = block_of(finding, file) else { continue };
            let found = places(file).into_iter().find_map(|path| {
                let entries = by_place.get(&(finding.rule_id.as_str(), path))?;
                let fingerprint = self.stretch(&digest(&finding.rule_id, path, &block));
                entries.get(fingerprint.as_str()).copied()
            });
            if let Some(entry) = found {
                finding.suppression =
                    Some(Suppression { source: SuppressionSource::Baseline, reason: entry.reason.clone() });
                applied.suppressed += 1;
                applied.matched.insert(entry.fingerprint.clone());
            }
        }
        report.summary = Summary::of(&report.findings, report.summary.files);
        applied
    }

    /// Every finding of `report` that a baseline can hold, with the
    /// fingerprint it would have under this baseline's salt, and whether this
    /// baseline holds it already. Findings that cannot be fingerprinted (their
    /// line is not in the diff) are left out.
    pub fn candidates(&self, report: &Report, diff: &Diff) -> Vec<Candidate> {
        let held: BTreeSet<&str> = self.findings.iter().map(|e| e.fingerprint.as_str()).collect();
        let files: HashMap<&str, &DiffFile> = diff.files.iter().map(|f| (f.path.as_str(), f)).collect();
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for finding in report.findings.iter().filter(|f| holds(f)) {
            let Some(file) = files.get(finding.location.path.as_str()) else { continue };
            let Some(block) = block_of(finding, file) else { continue };
            // Both names of a renamed file stand for the same finding.
            let accepted_fingerprint = places(file)
                .into_iter()
                .map(|path| self.fingerprint(&finding.rule_id, path, &block))
                .find(|fp| held.contains(fp.as_str()));
            let fingerprint = accepted_fingerprint
                .clone()
                .unwrap_or_else(|| self.fingerprint(&finding.rule_id, &finding.location.path, &block));
            if !seen.insert(fingerprint.clone()) {
                continue;
            }
            out.push(Candidate {
                id: candidate_id(&finding.rule_id, &finding.location.path, &block),
                fingerprint,
                rule_id: finding.rule_id.clone(),
                path: finding.location.path.clone(),
                line: finding.location.start_line,
                evidence: finding.evidence.clone(),
                accepted: accepted_fingerprint.is_some(),
            });
        }
        out
    }

    /// Adds `candidate` with an optional reason.
    ///
    /// # Errors
    ///
    /// [`BaselineError::Invalid`] when it is already there, the reason breaks
    /// the rules of a reason, or the baseline would be over [`MAX_ENTRIES`].
    pub fn add(&mut self, candidate: &Candidate, reason: Option<&str>) -> Result<(), BaselineError> {
        let reason = reason.map(str::trim).filter(|r| !r.is_empty()).map(str::to_owned);
        if let Some(reason) = &reason {
            check_reason(reason).map_err(|m| BaselineError::Invalid(format!("reason: {m}")))?;
        }
        if self.findings.iter().any(|e| e.fingerprint == candidate.fingerprint) {
            return Err(BaselineError::Invalid(format!("{} is already accepted", candidate.fingerprint)));
        }
        if self.findings.len() >= MAX_ENTRIES {
            return Err(BaselineError::Invalid(format!("over the limit of {MAX_ENTRIES} entries")));
        }
        self.findings.push(Entry {
            fingerprint: candidate.fingerprint.clone(),
            rule: candidate.rule_id.clone(),
            path: candidate.path.clone(),
            reason,
        });
        Ok(())
    }

    /// Removes the entry with this fingerprint; whether there was one.
    pub fn remove(&mut self, fingerprint: &str) -> bool {
        let before = self.findings.len();
        self.findings.retain(|e| e.fingerprint != fingerprint);
        self.findings.len() != before
    }
}

/// Reads the baseline of `base` (the commit the review is based on, never the
/// head) and applies it to `report`. Without a baseline file the report is
/// untouched. With one, an analyzer `baseline` is added: `ran`, or `failed`
/// when the file cannot be used, and then nothing is accepted and the run is
/// [`super::RunStatus::Incomplete`] (exit code 3 unless a finding fails it).
///
/// Returns the findings suppressed.
pub fn apply_trusted(report: &mut Report, diff: &Diff, root: &Path, base: Option<&str>) -> usize {
    let started = Instant::now();
    let Some(base) = base else { return 0 };
    let (status, message, suppressed) = match Baseline::read_committed(root, base) {
        Ok(None) => return 0,
        Ok(Some(baseline)) => {
            let applied = baseline.apply(report, diff);
            (AnalyzerStatus::Ran, None, applied.suppressed)
        }
        Err(e) => (
            AnalyzerStatus::Failed,
            Some(format!(
                "{BASELINE_PATH} in the base revision cannot be used, so no finding is accepted: {}. Run `brok review baseline check --at <base>` to see why.",
                clip(&e.to_string(), 300)
            )),
            0,
        ),
    };
    report.analyzers.push(AnalyzerRun {
        id: BASELINE_ANALYZER.into(),
        required: true,
        status,
        message,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    });
    report.status = Report::status_of(&report.analyzers, report.files.iter().all(|f| f.analyzed));
    suppressed
}

/// Whether a baseline can hold this finding.
fn holds(finding: &Finding) -> bool {
    finding.kind == FindingKind::Observed && RULES.contains(&finding.rule_id.as_str())
}

/// The paths an entry for this file may carry: the file's own, and its old
/// one when git saw it renamed (not copied: a copy is a new place).
fn places(file: &DiffFile) -> Vec<&str> {
    let mut places = vec![file.path.as_str()];
    if file.change == ChangeKind::Renamed
        && let Some(old) = &file.old_path
    {
        places.push(old.as_str());
    }
    places
}

/// The added text a finding is about: its line, trimmed; for a private key
/// the block up to the `END` line, each line trimmed. `None` when the
/// finding's line is not an added line of the diff.
fn block_of(finding: &Finding, file: &DiffFile) -> Option<String> {
    let line = finding.location.start_line?;
    let at = file.added.binary_search_by_key(&line, |(n, _)| *n).ok()?;
    if finding.rule_id != "secrets/private-key" {
        return Some(file.added[at].1.trim().to_owned());
    }
    let mut lines = Vec::new();
    for (expected, (n, text)) in (line..).zip(file.added[at..].iter().take(MAX_KEY_LINES)) {
        if *n != expected {
            break;
        }
        lines.push(text.trim());
        if text.contains("-----END ") && text.contains("PRIVATE KEY-----") {
            break;
        }
    }
    Some(lines.join("\n"))
}

/// [`STRETCH_ROUNDS`] rounds of salted SHA-256 over `digest`.
fn stretched(domain: &[u8], salt: &[u8], digest: &[u8; 32]) -> [u8; 32] {
    let mut hash: [u8; 32] =
        Sha256::new().chain_update(domain).chain_update(salt).chain_update(digest).finalize().into();
    for _ in 0..STRETCH_ROUNDS {
        hash = Sha256::new().chain_update(hash).chain_update(salt).chain_update(digest).finalize().into();
    }
    hash
}

/// The id of a finding on a command line: the first 12 hex digits of a
/// stretched hash of the same material as the fingerprint under a fixed
/// domain instead of a salt. It lets a person name a finding in one run that
/// was listed in another, before any baseline exists. It is not stored, and a
/// preview that is published lets someone confirm a guess of the line, so it
/// is for the terminal and for scripts of the maintainer, not for logs.
pub fn candidate_id(rule: &str, path: &str, block: &str) -> String {
    hex::encode(stretched(b"brok-review-baseline/v1/id", &[], &digest(rule, path, block)))[..12].to_owned()
}

fn digest(rule: &str, path: &str, block: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(DOMAIN);
    for part in [rule, path, block] {
        hash.update(u64::try_from(part.len()).unwrap_or(u64::MAX).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().into()
}

fn is_lower_hex(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A reason is one line of plain text that does not look like a secret.
fn check_reason(reason: &str) -> Result<(), String> {
    if reason.trim().is_empty() || reason.chars().count() > MAX_REASON_CHARS {
        return Err(format!("a reason has 1 to {MAX_REASON_CHARS} characters"));
    }
    if reason.chars().any(char::is_control) {
        return Err("a reason is one line without control characters".into());
    }
    if mask_secrets(reason) != reason {
        return Err("a reason must not hold something that looks like a secret".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
