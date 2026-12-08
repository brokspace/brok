//! Review signals: why a memory should be looked at again, and what the user
//! decided about it.
//!
//! A signal is worked out each time something is read and is never stored. What
//! the user decides (dismissing a signal, or having checked a memory) carries
//! their authority, so it is kept in their configuration directory, like the
//! approvals of `brok trust`, and never in a memory file or anything else of a
//! repository: no committed file can say that a signal was dismissed or that
//! the user checked it. A decision counts only for the text of the memory the
//! user saw and for the change they saw, so a different one is reported again.
//! None of it raises the standing of a memory (ADR 0027).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{CoreError, Result};
use crate::knowledge::Status;

/// Days after which a memory nobody wrote or checked is reported, when
/// `memory.review_after` is not set.
pub const REVIEW_AFTER_DAYS: u32 = 180;

const VERSION: u32 = 1;
/// Most dismissals kept for one memory.
const MAX_DISMISSED: usize = 256;

/// Why a memory should be looked at again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignalKind {
    /// Another memory replaced it.
    Superseded,
    /// Its own file says `needs-review`, `stale` or `superseded`.
    Marked,
    /// Something it is linked to is gone.
    EvidenceUnresolved,
    /// Something it is linked to changed since it was linked.
    EvidenceChanged,
    /// A commit it names is not in the history of the current branch.
    CommitNotOnBranch,
    /// Nobody wrote or checked it for `memory.review_after` days.
    NotVerified,
}

impl SignalKind {
    /// The value as it is written.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Superseded => "superseded",
            Self::Marked => "marked",
            Self::EvidenceUnresolved => "evidence-unresolved",
            Self::EvidenceChanged => "evidence-changed",
            Self::CommitNotOnBranch => "commit-not-on-branch",
            Self::NotVerified => "not-verified",
        }
    }
}

impl std::str::FromStr for SignalKind {
    type Err = String;

    fn from_str(name: &str) -> std::result::Result<Self, Self::Err> {
        let all = [
            Self::Superseded,
            Self::Marked,
            Self::EvidenceUnresolved,
            Self::EvidenceChanged,
            Self::CommitNotOnBranch,
            Self::NotVerified,
        ];
        all.into_iter()
            .find(|kind| kind.as_str() == name)
            .ok_or_else(|| format!("unknown signal `{name}` ({})", all.map(SignalKind::as_str).join(", ")))
    }
}

/// One reason to review a memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Signal {
    /// What was noticed.
    pub kind: SignalKind,
    /// The status it suggests.
    pub status: Status,
    /// In words.
    pub reason: String,
    /// The reference that triggered it: `file:src/a.rs`, `memory:shared:id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// What was found there (a hash, a status), so that a dismissal covers
    /// this and not the next change.
    #[serde(skip)]
    pub observed: String,
}

impl Signal {
    /// What a dismissal of this signal is recorded under, for the memory whose
    /// text has the digest `text`.
    pub fn key(&self, text: &str) -> String {
        let evidence = self.evidence.as_deref().unwrap_or_default();
        hash(&[self.kind.as_str(), evidence, &self.observed, text])
    }
}

/// The digest of the text of a memory: what the user read when they decided.
pub fn text_digest(title: &str, body: &str) -> String {
    hash(&[title, body])
}

fn hash(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update(part.len().to_le_bytes());
        digest.update(part.as_bytes());
    }
    hex::encode(digest.finalize())
}

/// The day a date starts with (`2026-01-31`, also followed by a time), counted
/// from 1970-01-01. `None` when it is not one.
pub fn day_of(date: &str) -> Option<i64> {
    let date = date.get(..10)?;
    let mut parts = date.split('-');
    let mut number = |digits: usize| -> Option<i64> {
        let part = parts.next()?;
        (part.len() == digits && part.bytes().all(|b| b.is_ascii_digit())).then(|| part.parse().ok()).flatten()
    };
    let (year, month, day) = (number(4)?, number(2)?, number(2)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Civil date to days (Howard Hinnant's algorithm).
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// What the user decided about one memory, in one workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemRecord {
    /// When they last checked it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified: Option<Checked>,
    /// [`Signal::key`] of what they dismissed, and when (RFC 3339).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dismissed: BTreeMap<String, String>,
}

/// The user checked a memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checked {
    /// When (RFC 3339).
    pub at: String,
    /// [`text_digest`] of what they read.
    pub text: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    version: u32,
    /// Workspace root → `<scope>:<id>` → what was decided.
    #[serde(default)]
    workspaces: BTreeMap<String, BTreeMap<String, ItemRecord>>,
}

/// The user's record of their reviews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewLog {
    path: PathBuf,
}

impl ReviewLog {
    /// `reviews.json` of the user configuration directory; `None` without one.
    pub fn user() -> Option<Self> {
        crate::user::config_dir().map(|dir| Self::at(dir.join("reviews.json")))
    }

    /// A record kept in `path`.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// What was decided in the workspace at `root`, by `<scope>:<id>`. A file
    /// that cannot be read says nothing, so everything is reported again.
    pub fn items(&self, root: &Path) -> BTreeMap<String, ItemRecord> {
        self.read().unwrap_or_default().workspaces.remove(&crate::trust::key(root)).unwrap_or_default()
    }

    /// Changes what was decided about `item`. Fails, and changes nothing, when
    /// the file is there but this brok cannot read it.
    pub fn update(&self, root: &Path, item: &str, change: impl FnOnce(&mut ItemRecord)) -> Result<()> {
        let mut file = self.read().ok_or_else(|| {
            CoreError::Config(format!(
                "{} cannot be read, or a newer brok wrote it: nothing was recorded. Update brok, or move the file away",
                self.path.display()
            ))
        })?;
        file.version = VERSION;
        let items = file.workspaces.entry(crate::trust::key(root)).or_default();
        let record = items.entry(item.to_owned()).or_default();
        change(record);
        while record.dismissed.len() > MAX_DISMISSED {
            let oldest = record.dismissed.iter().min_by(|a, b| a.1.cmp(b.1)).map(|(key, _)| key.clone());
            if let Some(key) = oldest {
                record.dismissed.remove(&key);
            }
        }
        if *record == ItemRecord::default() {
            items.remove(item);
        }
        let json = serde_json::to_vec_pretty(&file).map_err(|e| CoreError::Config(e.to_string()))?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| CoreError::io(dir, e))?;
        }
        crate::fsutil::write_atomic(&self.path, &json)
    }

    /// Empty when there is no file, `None` when there is one this brok cannot read.
    fn read(&self) -> Option<File> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice::<File>(&bytes).ok().filter(|file| file.version == VERSION),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(File::default()),
            Err(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_counted_from_1970() {
        assert_eq!(day_of("1970-01-01"), Some(0));
        assert_eq!(day_of("2000-03-01T10:00:00Z"), Some(11_017));
        assert_eq!(day_of(&crate::memory::rfc3339_at(std::time::UNIX_EPOCH)), Some(0));
        for text in ["", "soon", "2026-13-01", "2026-1-01", "+026-01-01"] {
            assert_eq!(day_of(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_record_brok_cannot_read_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let log = ReviewLog::at(dir.path().join("nested").join("reviews.json"));
        let root = dir.path();
        log.update(root, "private:a", |r| {
            r.dismissed.insert("k".into(), "2026-01-01".into());
        })
        .unwrap();
        assert_eq!(log.items(root)["private:a"].dismissed.len(), 1);
        assert!(log.items(&root.join("other")).is_empty(), "per workspace");
        log.update(root, "private:a", |r| r.dismissed.clear()).unwrap();
        assert!(log.items(root).is_empty());
        for text in ["{\"version\": 2}", "not json"] {
            std::fs::write(&log.path, text).unwrap();
            assert!(log.items(root).is_empty());
            assert!(log.update(root, "private:a", |_| {}).is_err());
            assert_eq!(std::fs::read_to_string(&log.path).unwrap(), text);
        }
    }

    #[test]
    fn a_dismissal_covers_one_change_of_one_text() {
        let signal = |observed: &str| Signal {
            kind: SignalKind::EvidenceChanged,
            status: Status::NeedsReview,
            reason: String::new(),
            evidence: Some("file:a.rs".into()),
            observed: observed.into(),
        };
        let text = text_digest("title", "body");
        assert_eq!(signal("1").key(&text), signal("1").key(&text));
        assert_ne!(signal("1").key(&text), signal("2").key(&text));
        assert_ne!(signal("1").key(&text), signal("1").key(&text_digest("title", "other")));
        assert_ne!(text_digest("ab", "c"), text_digest("a", "bc"));
    }
}
