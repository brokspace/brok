//! The shard activity log: a debugging aid, off unless `debug.shard_log` is
//! set. One JSON object per line in `.brokspace/audit/shards.jsonl`, saying
//! what brok itself did with a shard. It holds names, versions and granted
//! permissions, never payloads, file contents or the value of a variable.
//! File and network access are not recorded: brok does not enforce them
//! (ADR 0004), so it cannot know them.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::config::BrokConfig;
use crate::memory::{mask_secrets, now_rfc3339};
use crate::workspace::WorkspacePaths;

/// The log is moved aside when it passes this size.
const MAX_BYTES: u64 = 1024 * 1024;
/// How many earlier files are kept.
const KEPT: u32 = 3;

/// Where shard activity is written, and whether it is.
#[derive(Debug, Clone, Default)]
pub struct ActivityLog {
    dir: Option<PathBuf>,
}

/// The folder of the log, `.brokspace/audit/`.
pub fn log_dir(paths: &WorkspacePaths) -> PathBuf {
    paths.audit.clone()
}

impl ActivityLog {
    /// The log of a workspace; it writes nothing unless `debug.shard_log` is
    /// on.
    pub fn new(paths: &WorkspacePaths, config: &BrokConfig) -> Self {
        Self { dir: config.debug.shard_log.then(|| log_dir(paths)) }
    }

    /// The log of a workspace whatever `debug.shard_log` says: for the
    /// audit of secret reads, which hold names only and are always kept.
    pub fn always(paths: &WorkspacePaths) -> Self {
        Self { dir: Some(log_dir(paths)) }
    }

    /// A log that writes nothing.
    pub fn off() -> Self {
        Self::default()
    }

    /// Records that `event` happened to `shard`. `detail` is an object of
    /// names and numbers; strings in it are masked like memories. A log that
    /// cannot be written is a warning, never a failure.
    pub fn record(&self, event: &str, shard: &str, detail: Value) {
        let Some(dir) = &self.dir else { return };
        let mut line = json!({ "at": now_rfc3339(), "event": event, "shard": shard });
        if let (Some(line), Value::Object(detail)) = (line.as_object_mut(), masked(detail)) {
            line.extend(detail);
        }
        if let Err(error) = append(dir, &format!("{line}\n")) {
            tracing::warn!(%error, "cannot write the shard activity log");
        }
    }
}

fn masked(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(mask_secrets(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(masked).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, masked(v))).collect()),
        other => other,
    }
}

fn append(dir: &Path, line: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    // The folder ignores itself, so no tracked file of the repository changes.
    let ignore = dir.join(".gitignore");
    if !ignore.exists() && !ignore.is_symlink() {
        crate::fsutil::create_replacing(&ignore)?.write_all(b"*\n")?;
    }
    let path = dir.join("shards.jsonl");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() >= MAX_BYTES) {
        let numbered = |n: u32| dir.join(format!("shards.{n}.jsonl"));
        for n in (1..KEPT).rev() {
            // Missing files are expected until the log has rotated that often.
            let _ = std::fs::rename(numbered(n), numbered(n + 1));
        }
        std::fs::rename(&path, numbered(1))?;
    }
    // One write per line: lines of two processes do not interleave.
    crate::fsutil::open_append(&path)?.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(root: &Path) -> (WorkspacePaths, ActivityLog) {
        let paths = WorkspacePaths::new(root);
        let mut config = BrokConfig::default();
        config.debug.shard_log = true;
        let log = ActivityLog::new(&paths, &config);
        (paths, log)
    }

    #[test]
    fn nothing_is_written_while_off() {
        let dir = tempfile::tempdir().unwrap();
        let paths = WorkspacePaths::new(dir.path());
        ActivityLog::new(&paths, &BrokConfig::default()).record("started", "demo", json!({}));
        ActivityLog::off().record("started", "demo", json!({}));
        assert!(!log_dir(&paths).exists());
        assert!(!serde_yaml_ng::to_string(&BrokConfig::default()).unwrap().contains("debug"));
    }

    #[test]
    fn lines_are_json_masked_and_ignored_by_git() {
        let dir = tempfile::tempdir().unwrap();
        crate::git::run(dir.path(), &["init", "-q"]).unwrap();
        let (paths, log) = on(dir.path());
        log.record(
            "installed",
            "demo",
            json!({ "source": "https://user:hunter2secret@example.com/x.git", "env": ["API_KEY"] }),
        );
        let text = std::fs::read_to_string(log_dir(&paths).join("shards.jsonl")).unwrap();
        let line: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!((line["event"].as_str(), line["shard"].as_str()), (Some("installed"), Some("demo")));
        assert_eq!(line["env"][0], "API_KEY");
        assert!(!text.contains("hunter2secret"), "{text}");
        let status = crate::git::run(dir.path(), &["status", "--porcelain", "--untracked-files=all"]).unwrap();
        assert!(!status.contains("audit"), "{status}");
    }

    #[test]
    fn the_log_rotates_and_keeps_a_few_files() {
        let dir = tempfile::tempdir().unwrap();
        let (paths, log) = on(dir.path());
        let long = "x".repeat(64 * 1024);
        for _ in 0..90 {
            log.record("started", "demo", json!({ "note": long }));
        }
        let mut files: Vec<_> = std::fs::read_dir(log_dir(&paths))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();
        assert_eq!(files, [".gitignore", "shards.1.jsonl", "shards.2.jsonl", "shards.3.jsonl", "shards.jsonl"]);
    }
}
