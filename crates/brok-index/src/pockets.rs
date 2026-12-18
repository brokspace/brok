//! The pocket partition (ADR 0045, brokspace/brok#616): the Pocket Contexts installed in a workspace, read for a
//! Context Pack.
//!
//! Only pockets `shards.lock` records are read, compiled again from their installed sources, and only when those
//! still have the source digest recorded at install: a pocket edited in place after install is left out with a note. Each pocket is BM25 over its
//! compiled terms (`brok_pocket::preview`), so nothing is stored: the partition is the installed models themselves,
//! and installing, updating or removing a shard changes it. A workspace with no installed pocket reads nothing more
//! than `shards.lock`, and its packs are what they were before pockets existed.

use std::collections::BTreeSet;
use std::path::Path;

use brok_core::WorkspacePaths;
use brok_pocket::{Pocket, WorkspaceView, limits};
use serde::Deserialize;

/// `shards.lock`, only what pockets need of it.
#[derive(Deserialize)]
struct Lock {
    #[serde(default)]
    shards: std::collections::BTreeMap<String, Entry>,
}

#[derive(Deserialize)]
struct Entry {
    version: String,
    #[serde(default)]
    contexts: Vec<Record>,
}

#[derive(Deserialize)]
struct Record {
    name: String,
    path: String,
    source_digest: String,
}

/// One installed pocket.
#[derive(Debug, Clone)]
pub(crate) struct Installed {
    /// The shard it came with.
    pub shard: String,
    /// The version of that shard.
    pub version: String,
    /// Its compiled model.
    pub model: Pocket,
}

impl Installed {
    /// `<shard>/<pocket>`, as `pack.pockets.disabled` names it.
    pub fn name(&self) -> String {
        format!("{}/{}", self.shard, self.model.name)
    }

    /// `<shard>/<pocket>@<version>`, as every line about its items says.
    pub fn label(&self) -> String {
        format!("{}@{}", self.name(), self.version)
    }

    /// Its most tokens in a pack.
    pub fn budget(&self) -> u32 {
        self.model.budget_tokens.min(limits::BUDGET_MAX)
    }
}

/// The installed pockets, sorted by shard and pocket, with a note for each one left out.
pub(crate) fn installed(paths: &WorkspacePaths) -> (Vec<Installed>, Vec<String>) {
    let mut notes = Vec::new();
    let lock_file = paths.shards.join("shards.lock");
    let Ok(bytes) = std::fs::read(&lock_file) else { return (Vec::new(), notes) };
    let Ok(lock) = serde_json::from_slice::<Lock>(&bytes) else {
        // `brok shard` reports an unreadable lock: a pack only goes without pockets.
        return (Vec::new(), notes);
    };
    let mut pockets = Vec::new();
    for (shard, entry) in lock.shards {
        for record in entry.contexts {
            let shown = format!("{shard}/{}", record.name);
            match read(&paths.shard_dir(&shard), &record) {
                Ok(model) => pockets.push(Installed { shard: shard.clone(), version: entry.version.clone(), model }),
                Err(why) => notes.push(format!("pocket `{shown}` is left out: {why}")),
            }
        }
    }
    (pockets, notes)
}

/// The pocket `record` names, compiled again from its installed sources: the shipped `pocket.json` is not trusted,
/// and sources edited since install no longer have the digest `shards.lock` recorded.
fn read(shard_dir: &Path, record: &Record) -> Result<Pocket, String> {
    if record.path.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
        return Err("its path in shards.lock leaves the shard".into());
    }
    let dir = shard_dir.join(&record.path);
    if !std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
        return Err("its folder is missing: reinstall the shard".into());
    }
    let (files, problems) = brok_pocket::read_pocket(&dir);
    let model = if problems.is_empty() { brok_pocket::compile(&record.name, &files).ok() } else { None };
    let Some(model) = model else {
        return Err("its sources no longer pass the checks: run `brok shard verify`".into());
    };
    if model.source_digest != record.source_digest {
        return Err("its sources changed since it was installed: reinstall the shard with --force".into());
    }
    Ok(model)
}

/// What `applies_to` is checked against: the indexed paths and their languages.
pub(crate) fn view<'a>(files: impl Iterator<Item = &'a String>) -> WorkspaceView {
    let files: BTreeSet<String> = files.cloned().collect();
    let languages = files.iter().filter_map(|f| brok_skills::recommend::language_of(f)).map(str::to_owned).collect();
    WorkspaceView { languages, files: files.into_iter().collect() }
}
