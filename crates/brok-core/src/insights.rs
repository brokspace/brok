//! What the user decides about insights, and the retrieval counts behind one
//! of them (brokspace/brok#375).
//!
//! Everything here is the user's, kept in `insights/` of their configuration
//! directory, per workspace folder: whether insights are on, their thresholds,
//! what was dismissed or saved, and how often a knowledge item was returned.
//! None of it is read from `brok.yml`, a memory or any other file of a project:
//! a repository must not be able to turn on a record of what its user does,
//! nor to dismiss what would be said about it. The workspace state is not used
//! either, because that of an older workspace is still inside the project.
//!
//! A retrieval is one line, the day and the SHA-256 of `<scope>:<id>`: no
//! query, prompt, title, text or time of day. It is recorded only where
//! insights are on and `metrics.enabled` is not false.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{CoreError, Result};
use crate::workspace::Workspace;

const VERSION: u32 = 1;
const SETTINGS: &str = "settings.json";
const RETRIEVALS: &str = "retrievals";
/// Longest window of days that thresholds can ask for.
pub const MAX_DAYS: u32 = 365;
/// Most paths excluded from insights.
const MAX_EXCLUDED: usize = 100;
/// Most dismissals, and most saved insights, kept for a workspace.
const MAX_KEPT: usize = 1_000;
/// A retrieval log is cut back when it grows past this.
const MAX_LOG: u64 = 1024 * 1024;

/// What makes something worth saying. 0 turns the criterion off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Thresholds {
    /// A module with this many definitions is important.
    pub min_symbols: u32,
    /// So is one with this much source, in KiB.
    pub min_kib: u32,
    /// So is one that this many commits of the window changed.
    pub min_changes: u32,
    /// An item returned this often in the window could become a guide.
    pub min_retrievals: u32,
    /// The window of commits and retrievals, in days.
    pub days: u32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self { min_symbols: 30, min_kib: 48, min_changes: 10, min_retrievals: 10, days: 90 }
    }
}

impl Thresholds {
    /// The names [`Self::set`] takes.
    pub const NAMES: [&'static str; 5] = ["min-symbols", "min-kib", "min-changes", "min-retrievals", "days"];

    fn set(&mut self, name: &str, value: Option<u32>) -> std::result::Result<(), String> {
        let default = Self::default();
        let (slot, fallback) = match name {
            "min-symbols" => (&mut self.min_symbols, default.min_symbols),
            "min-kib" => (&mut self.min_kib, default.min_kib),
            "min-changes" => (&mut self.min_changes, default.min_changes),
            "min-retrievals" => (&mut self.min_retrievals, default.min_retrievals),
            "days" => (&mut self.days, default.days),
            _ => return Err(format!("unknown setting `{name}` ({}, exclude)", Self::NAMES.join(", "))),
        };
        let value = value.unwrap_or(fallback);
        if name == "days" && !(1..=MAX_DAYS).contains(&value) {
            return Err(format!("days is between 1 and {MAX_DAYS}"));
        }
        *slot = value;
        Ok(())
    }
}

/// An insight the user kept to come back to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// Its kind.
    pub kind: String,
    /// What it is about.
    pub subject: String,
    /// When it was saved (RFC 3339).
    pub at: String,
}

/// What is kept for one workspace folder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceInsights {
    /// Whether insights are on here; absent follows the user default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// What makes something worth saying here.
    pub thresholds: Thresholds,
    /// Files and folders nothing is said about.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    /// Ids of dismissed insights, and when (RFC 3339).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub dismissed: BTreeMap<String, String>,
    /// Saved insights, by id.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub saved: BTreeMap<String, Saved>,
}

impl WorkspaceInsights {
    /// Changes a threshold or the excluded paths (comma separated); `None`
    /// puts the default back.
    pub fn set(&mut self, name: &str, value: Option<&str>) -> std::result::Result<(), String> {
        if name == "exclude" {
            let mut paths = Vec::new();
            for given in value.unwrap_or_default().split(',') {
                let path = given.trim().trim_start_matches("./").trim_end_matches('/').replace('\\', "/");
                if path.is_empty() {
                    continue;
                }
                if path.starts_with('/') || path.split('/').any(|part| part == "..") || path.contains(':') {
                    return Err("an excluded path is relative to the workspace root".into());
                }
                paths.push(path);
            }
            if paths.len() > MAX_EXCLUDED {
                return Err(format!("exclude at most {MAX_EXCLUDED} paths"));
            }
            self.exclude = paths;
            return Ok(());
        }
        let number = value
            .map(|value| value.trim().parse::<u32>().map_err(|_| format!("`{name}` is a number (0 turns it off)")))
            .transpose()?;
        self.thresholds.set(name, number)
    }

    /// Remembers that `id` was dismissed.
    pub fn dismiss(&mut self, id: &str, now: &str) {
        self.dismissed.insert(id.to_owned(), now.to_owned());
        keep_newest(&mut self.dismissed, |at| at.clone());
    }

    /// Keeps an insight.
    pub fn save(&mut self, id: &str, saved: Saved) {
        self.saved.insert(id.to_owned(), saved);
        keep_newest(&mut self.saved, |saved| saved.at.clone());
    }
}

fn keep_newest<V>(map: &mut BTreeMap<String, V>, at: impl Fn(&V) -> String) {
    while map.len() > MAX_KEPT {
        let Some(oldest) = map.iter().min_by_key(|(_, value)| at(value)).map(|(key, _)| key.clone()) else { return };
        map.remove(&oldest);
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    version: u32,
    /// The default of every workspace of this user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    /// By workspace root.
    #[serde(default)]
    workspaces: BTreeMap<String, WorkspaceInsights>,
}

/// How often an item was returned in a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retrieved {
    /// Times.
    pub count: u32,
    /// The first day counted (`YYYY-MM-DD`).
    pub since: String,
}

/// The user's record about insights.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsightStore {
    dir: PathBuf,
}

impl InsightStore {
    /// `insights/` of the user configuration directory; `None` without one.
    pub fn user() -> Option<Self> {
        crate::user::config_dir().map(|dir| Self::at(dir.join("insights")))
    }

    /// A record kept in `dir`.
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The settings of the workspace at `root`, and whether insights are on
    /// there. A file that cannot be read turns them off.
    pub fn settings(&self, root: &Path) -> (bool, WorkspaceInsights) {
        let Some(mut file) = self.read() else { return (false, WorkspaceInsights::default()) };
        let settings = file.workspaces.remove(&crate::trust::key(root)).unwrap_or_default();
        (settings.enabled.or(file.enabled).unwrap_or(false), settings)
    }

    /// Changes what is kept for the workspace at `root`.
    pub fn update(&self, root: &Path, change: impl FnOnce(&mut WorkspaceInsights)) -> Result<()> {
        self.change(|file| change(file.workspaces.entry(crate::trust::key(root)).or_default()))
    }

    /// Turns insights on or off for the workspace at `root`, or with
    /// `everywhere` for every workspace of the user. Turning them off deletes
    /// what was counted.
    pub fn switch(&self, root: &Path, on: bool, everywhere: bool) -> Result<()> {
        let key = crate::trust::key(root);
        self.change(|file| {
            if everywhere {
                file.enabled = Some(on);
                if !on {
                    file.workspaces.values_mut().for_each(|workspace| workspace.enabled = None);
                }
            } else {
                file.workspaces.entry(key).or_default().enabled = Some(on);
            }
        })?;
        if !on {
            let gone = if everywhere { self.dir.join(RETRIEVALS) } else { self.log(root) };
            let removed = if everywhere { std::fs::remove_dir_all(&gone) } else { std::fs::remove_file(&gone) };
            if let Err(e) = removed
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(CoreError::io(&gone, e));
            }
        }
        Ok(())
    }

    fn change(&self, change: impl FnOnce(&mut File)) -> Result<()> {
        let path = self.dir.join(SETTINGS);
        let mut file = self.read().ok_or_else(|| {
            CoreError::Config(format!(
                "{} cannot be read, or a newer brok wrote it: nothing was changed. Update brok, or move the file away",
                path.display()
            ))
        })?;
        file.version = VERSION;
        change(&mut file);
        let json = serde_json::to_vec_pretty(&file).map_err(|e| CoreError::Config(e.to_string()))?;
        std::fs::create_dir_all(&self.dir).map_err(|e| CoreError::io(&self.dir, e))?;
        crate::fsutil::write_atomic(&path, &json)
    }

    /// Empty when there is no file, `None` when there is one this brok cannot read.
    fn read(&self) -> Option<File> {
        match std::fs::read(self.dir.join(SETTINGS)) {
            Ok(bytes) => serde_json::from_slice::<File>(&bytes).ok().filter(|file| file.version == VERSION),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(File::default()),
            Err(_) => None,
        }
    }

    fn log(&self, root: &Path) -> PathBuf {
        let name = hash(&crate::trust::key(root));
        self.dir.join(RETRIEVALS).join(format!("{}.log", &name[..32]))
    }

    /// Counts one retrieval of each of `references` (`<scope>:<id>`) today.
    fn count(&self, root: &Path, references: &BTreeSet<String>, today: &str) -> std::io::Result<()> {
        let path = self.log(root);
        let lines: String = references.iter().map(|r| format!("{today} {}\n", hash(r))).collect();
        std::fs::create_dir_all(self.dir.join(RETRIEVALS))?;
        crate::fsutil::open_append(&path)?.write_all(lines.as_bytes())?;
        if std::fs::metadata(&path)?.len() > MAX_LOG {
            let text = std::fs::read_to_string(&path)?;
            let cutoff = day_before(MAX_DAYS);
            let mut kept: Vec<&str> = text.lines().filter(|line| *line >= cutoff.as_str()).collect();
            // About half of the limit, the newest.
            let most = usize::try_from(MAX_LOG / 2 / 76).unwrap_or(usize::MAX);
            kept.drain(..kept.len().saturating_sub(most));
            let text: String = kept.iter().map(|line| format!("{line}\n")).collect();
            crate::fsutil::write_atomic(&path, text.as_bytes()).map_err(std::io::Error::other)?;
        }
        Ok(())
    }

    /// What was returned in the last `days` days, by [`retrieval_key`].
    pub fn retrievals(&self, root: &Path, days: u32) -> BTreeMap<String, Retrieved> {
        let cutoff = day_before(days);
        let mut found: BTreeMap<String, Retrieved> = BTreeMap::new();
        let Ok(text) = std::fs::read_to_string(self.log(root)) else { return found };
        for line in text.lines() {
            let Some((day, item)) = line.split_once(' ') else { continue };
            if day.len() != 10 || day < cutoff.as_str() || item.len() != 64 {
                continue;
            }
            let entry = found.entry(item.to_owned()).or_insert_with(|| Retrieved { count: 0, since: day.to_owned() });
            entry.count = entry.count.saturating_add(1);
            if day < entry.since.as_str() {
                entry.since = day.to_owned();
            }
        }
        found
    }
}

/// What the retrievals of `<scope>:<id>` are counted under.
pub fn retrieval_key(reference: &str) -> String {
    hash(reference)
}

fn hash(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

fn day_before(days: u32) -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let then = secs.saturating_sub(u64::from(days) * 86_400);
    crate::memory::rfc3339_at(UNIX_EPOCH + Duration::from_secs(then)).chars().take(10).collect()
}

/// Counts that the knowledge items `references` (`<scope>:<id>`) of
/// `workspace` were returned to whoever searched or asked for a pack. Does
/// nothing unless the user turned insights on here, and never fails.
pub fn record_retrieved(workspace: &Workspace, references: impl IntoIterator<Item = String>) {
    if !workspace.config().metrics.enabled {
        return;
    }
    let Some(store) = InsightStore::user() else { return };
    let (on, settings) = store.settings(workspace.root());
    if !on || settings.thresholds.min_retrievals == 0 {
        return;
    }
    let references: BTreeSet<String> = references.into_iter().collect();
    if references.is_empty() {
        return;
    }
    if let Err(e) = store.count(workspace.root(), &references, &day_before(0)) {
        tracing::debug!(error = %e, "retrievals not counted");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, InsightStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = InsightStore::at(dir.path().join("config").join("insights"));
        (dir, store)
    }

    #[test]
    fn off_until_the_user_turns_them_on() {
        let (dir, store) = store();
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        assert!(!store.settings(&one).0);
        store.switch(&one, true, false).unwrap();
        assert!(store.settings(&one).0 && !store.settings(&two).0, "per workspace");
        store.switch(&one, true, true).unwrap();
        assert!(store.settings(&two).0);
        store.switch(&two, false, false).unwrap();
        assert!(store.settings(&one).0 && !store.settings(&two).0);
        store.switch(&one, false, true).unwrap();
        assert!(!store.settings(&one).0 && !store.settings(&two).0, "off everywhere");
    }

    #[test]
    fn retrievals_hold_no_text_and_go_with_the_switch() {
        let (dir, store) = store();
        let root = dir.path();
        let refs: BTreeSet<String> = ["private:20261101-secret-plan".to_owned()].into();
        store.switch(root, true, false).unwrap();
        store.count(root, &refs, &day_before(0)).unwrap();
        store.count(root, &refs, &day_before(0)).unwrap();
        store.count(root, &refs, "2001-01-01").unwrap();
        let text = std::fs::read_to_string(store.log(root)).unwrap();
        assert!(!text.contains("secret") && !text.contains("private"), "{text}");
        let found = store.retrievals(root, 90);
        assert_eq!(found[&retrieval_key("private:20261101-secret-plan")].count, 2);
        assert!(store.retrievals(&root.join("other"), 90).is_empty());
        store.switch(root, false, false).unwrap();
        assert!(!store.log(root).exists());
    }

    #[test]
    fn a_long_log_is_cut_back() {
        let (dir, store) = store();
        let root = dir.path();
        let refs: BTreeSet<String> = (0..2_000).map(|n| format!("private:{n}")).collect();
        for _ in 0..8 {
            store.count(root, &refs, &day_before(0)).unwrap();
        }
        assert!(std::fs::metadata(store.log(root)).unwrap().len() <= MAX_LOG);
    }

    #[test]
    fn a_file_brok_cannot_read_turns_them_off_and_stays() {
        let (dir, store) = store();
        let root = dir.path();
        store.switch(root, true, true).unwrap();
        for text in ["{\"version\": 2, \"enabled\": true}", "not json"] {
            std::fs::write(store.dir.join(SETTINGS), text).unwrap();
            assert!(!store.settings(root).0);
            assert!(store.update(root, |_| {}).is_err());
            assert_eq!(std::fs::read_to_string(store.dir.join(SETTINGS)).unwrap(), text);
        }
    }

    #[test]
    fn thresholds_and_excluded_paths() {
        let mut settings = WorkspaceInsights::default();
        settings.set("min-symbols", Some("5")).unwrap();
        assert_eq!(settings.thresholds.min_symbols, 5);
        settings.set("min-symbols", None).unwrap();
        assert_eq!(settings.thresholds, Thresholds::default());
        settings.set("exclude", Some("./vendor/, src\\gen")).unwrap();
        assert_eq!(settings.exclude, ["vendor", "src/gen"]);
        for (name, value) in [("days", "0"), ("min-kib", "big"), ("exclude", "../x"), ("nope", "1")] {
            assert!(settings.set(name, Some(value)).is_err(), "{name}={value}");
        }
    }
}
