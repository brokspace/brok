//! Shards that ship Pocket Contexts (`contexts` in `shard.json`, ADR 0045).
//!
//! A pocket is installed only when its sources pass the checks of `brok-pocket` and the `pocket.json` it ships, if
//! any, is exactly the model rebuilt from those sources: the model then always matches the reviewed sources. Install
//! writes the rebuilt model, and `shards.lock` records each pocket's source digest, which `brok shard verify` checks
//! again. Nothing here runs a process or asks for a capability.

use std::path::Path;

use anyhow::{Result, bail};
use brok_core::fsutil::{path_without_links, refuse_link, refuse_links_under};
use brok_pocket::{MODEL_FILE, Pocket};
use serde::{Deserialize, Serialize};

/// One pocket of an installed shard, as `shards.lock` records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PocketRecord {
    /// The pocket name (its folder).
    pub name: String,
    /// Its folder, relative to the shard, with `/`.
    pub path: String,
    /// `tree-v1` digest of its normalized sources (`source_digest` of `pocket.json`).
    pub source_digest: String,
    /// The compiler that built the installed `pocket.json`.
    pub compiler: String,
}

/// A pocket that passed the checks: where it is in the shard and its rebuilt model.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckedPocket {
    /// Its folder, relative to the shard, with `/`.
    pub path: String,
    /// The model rebuilt from its sources.
    pub model: Pocket,
}

impl CheckedPocket {
    /// What `shards.lock` records of it.
    pub fn record(&self) -> PocketRecord {
        PocketRecord {
            name: self.model.name.clone(),
            path: self.path.clone(),
            source_digest: self.model.source_digest.clone(),
            compiler: self.model.compiler.clone(),
        }
    }

    /// The line the consent step shows for it.
    pub fn consent_line(&self) -> String {
        let m = &self.model;
        let topics = if m.topics.is_empty() { String::new() } else { format!(", topics: {}", m.topics.join(", ")) };
        format!(
            "pocket:          {} ({} items, ~{} tokens, budget {}{topics})",
            m.name, m.stats.items, m.stats.tokens, m.budget_tokens
        )
    }
}

/// Checks every pocket of the shard in `dir` that declares `contexts`, writing nothing. Fails, naming the file and
/// what is wrong, when a contexts folder is or holds a link, when any pocket breaks a rule or a limit of ADR 0045, or
/// when a shipped `pocket.json` is not the model rebuilt from its sources.
pub fn check(dir: &Path, contexts: &[String]) -> Result<Vec<CheckedPocket>> {
    for root in contexts {
        let missing = || format!("contexts directory `{root}` declared in shard.json does not exist");
        if std::fs::symlink_metadata(dir.join(root)).is_err() {
            bail!(missing());
        }
        let folder = path_without_links(dir, Path::new(root))?;
        if !folder.is_dir() {
            bail!(missing());
        }
        refuse_links_under(&folder)?;
    }
    let report = brok_pocket::check_dir(dir);
    if !report.is_ok() {
        let problems: Vec<String> = report
            .all_problems()
            .map(|p| if p.path.is_empty() { p.message.clone() } else { format!("{}: {}", p.path, p.message) })
            .collect();
        bail!("the pocket contexts do not pass the checks (nothing was installed):\n  {}", problems.join("\n  "));
    }
    let mut checked = Vec::new();
    for pocket in report.pockets {
        let Some(model) = pocket.model else { bail!("pocket `{}` did not compile: refused", pocket.name) };
        let shipped = dir.join(&pocket.path).join(MODEL_FILE);
        let shown = format!("{}/{MODEL_FILE}", pocket.path);
        if std::fs::symlink_metadata(&shipped).is_ok() {
            refuse_link(&shipped)?;
            let bytes = std::fs::read(&shipped)?;
            match serde_json::from_slice::<Pocket>(&bytes) {
                Ok(found) if found == model => {}
                Ok(found) => bail!(
                    "pocket `{}`: {shown} is not the model of its sources (it says source digest {}, the sources \
                     rebuild to {}{}). Run `brok pocket build` in the shard and ship the result: refused",
                    model.name,
                    found.source_digest,
                    model.source_digest,
                    if found.source_digest == model.source_digest { ", but its content differs" } else { "" }
                ),
                Err(e) => bail!(
                    "pocket `{}`: {shown} is not a pocket model ({e}). Run `brok pocket build` in the shard and ship \
                     the result: refused",
                    model.name
                ),
            }
        }
        checked.push(CheckedPocket { path: pocket.path, model });
    }
    Ok(checked)
}

/// Writes the rebuilt `pocket.json` of each pocket into the prepared copy of the shard in `dir`.
pub(crate) fn write_models(dir: &Path, pockets: &[CheckedPocket]) -> Result<()> {
    for pocket in pockets {
        std::fs::write(dir.join(&pocket.path).join(MODEL_FILE), pocket.model.to_json())?;
    }
    Ok(())
}

/// What `brok shard verify` finds of the pockets of the shard in `dir` against `recorded` (from `shards.lock`):
/// `(problem, message)` pairs.
pub fn verify(dir: &Path, contexts: &[String], recorded: &[PocketRecord]) -> Vec<(bool, String)> {
    let mut findings = Vec::new();
    let pockets = match check(dir, contexts) {
        Ok(pockets) => pockets,
        Err(e) => {
            findings.push((true, format!("{e:#}")));
            return findings;
        }
    };
    let found: Vec<PocketRecord> = pockets.iter().map(CheckedPocket::record).collect();
    for record in recorded {
        match found.iter().find(|f| f.path == record.path) {
            Some(now) if now.source_digest == record.source_digest => {}
            Some(now) => findings.push((
                true,
                format!(
                    "pocket `{}` changed since it was installed (source digest {}, shards.lock has {}): reinstall \
                     with --force",
                    record.name, now.source_digest, record.source_digest
                ),
            )),
            None => findings.push((true, format!("pocket `{}` ({}) is missing", record.name, record.path))),
        }
    }
    for now in &found {
        if !recorded.iter().any(|r| r.path == now.path) {
            findings.push((true, format!("pocket `{}` ({}) is not in shards.lock", now.name, now.path)));
        }
    }
    if findings.is_empty() {
        findings.push((false, format!("the {} pocket(s) match their sources and shards.lock", found.len())));
    }
    findings
}
