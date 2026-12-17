//! Reading pockets from disk: one pocket folder, a contexts folder or a shard with `"contexts"` in `shard.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::model::Pocket;
use crate::{ITEMS_DIR, MODEL_FILE, POCKET_FILE, Problem, codes, limits};

/// What checking a folder found.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    /// The pockets, in path order.
    pub pockets: Vec<PocketReport>,
    /// Problems that belong to no single pocket (no pockets, too many, a folder without `POCKET.md`).
    pub problems: Vec<Problem>,
}

/// One pocket of a [`Report`].
#[derive(Debug, Clone, Serialize)]
pub struct PocketReport {
    /// The pocket name (its folder).
    pub name: String,
    /// Its folder, relative to the folder checked, with `/` (`""` when a pocket folder itself was checked).
    pub path: String,
    /// The compiled model when the pocket has no problem.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<Pocket>,
    /// Its problems, paths relative to the folder checked.
    pub problems: Vec<Problem>,
}

impl Report {
    /// Whether nothing is wrong.
    pub fn is_ok(&self) -> bool {
        self.problems.is_empty() && self.pockets.iter().all(|p| p.problems.is_empty())
    }

    /// Every problem, shard-level first.
    pub fn all_problems(&self) -> impl Iterator<Item = &Problem> {
        self.problems.iter().chain(self.pockets.iter().flat_map(|p| p.problems.iter()))
    }
}

/// Reads the sources of the pocket in `dir`: `POCKET.md` and the files of `items/`, paths relative to `dir`. Problems
/// are what cannot be a source (links, folders inside `items/`, other files); `pocket.json` is skipped.
pub fn read_pocket(dir: &Path) -> (BTreeMap<String, Vec<u8>>, Vec<Problem>) {
    let mut files = BTreeMap::new();
    let mut problems = Vec::new();
    collect(dir, "", &mut files, &mut problems);
    (files, problems)
}

fn collect(dir: &Path, prefix: &str, files: &mut BTreeMap<String, Vec<u8>>, problems: &mut Vec<Problem>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            problems.push(Problem::new(codes::IO, prefix.trim_end_matches('/'), format!("cannot read: {e}")));
            return;
        }
    };
    let mut names: Vec<_> = entries.filter_map(Result::ok).collect();
    names.sort_by_key(|e| e.file_name());
    for entry in names {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            problems.push(Problem::new(codes::UNEXPECTED_FILE, prefix, "a file name that is not UTF-8: rename it"));
            continue;
        };
        let rel = format!("{prefix}{name}");
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            problems.push(Problem::new(codes::IO, &rel, "cannot read its metadata"));
            continue;
        };
        if prefix.is_empty() && name == MODEL_FILE {
            continue;
        }
        let expected = if prefix.is_empty() {
            (name == POCKET_FILE && meta.is_file()) || (name == ITEMS_DIR && meta.is_dir())
        } else {
            meta.is_file()
        };
        if !expected {
            problems.push(Problem::new(
                codes::UNEXPECTED_FILE,
                &rel,
                "a pocket holds POCKET.md, pocket.json and files in items/ only (no links, no subfolders): remove it",
            ));
            continue;
        }
        if meta.is_dir() {
            collect(&entry.path(), &format!("{rel}/"), files, problems);
        } else {
            match std::fs::read(entry.path()) {
                Ok(bytes) => {
                    files.insert(rel, bytes);
                }
                Err(e) => problems.push(Problem::new(codes::IO, &rel, format!("cannot read: {e}"))),
            }
        }
    }
}

/// Finds the pocket folders below `dir`: `dir` itself when it holds `POCKET.md`, else the folders of each contexts
/// folder `shard.json` declares, else the folders of `dir/contexts`, else the folders of `dir`. Returns (path relative to `dir`, folder).
fn locate(dir: &Path, problems: &mut Vec<Problem>) -> Vec<(String, PathBuf)> {
    if dir.join(POCKET_FILE).is_file() {
        return vec![(String::new(), dir.to_path_buf())];
    }
    let mut roots = Vec::new();
    let manifest = dir.join("shard.json");
    if manifest.is_file() {
        let declared = std::fs::read(&manifest)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|json| json.get("contexts").cloned());
        match declared {
            Some(serde_json::Value::Array(values)) => {
                for value in values {
                    match value.as_str().map(|s| s.trim_end_matches('/')) {
                        Some(root)
                            if !root.is_empty()
                                && !root.starts_with('/')
                                && !root.contains('\\')
                                && root.split('/').all(|c| !c.is_empty() && c != "." && c != "..") =>
                        {
                            roots.push(root.to_owned());
                        }
                        _ => problems.push(Problem::new(
                            codes::INVALID_FIELD,
                            "shard.json",
                            "`contexts` lists folders relative to the shard, such as `[\"contexts\"]`",
                        )),
                    }
                }
            }
            _ => {
                problems.push(Problem::new(
                    codes::NO_POCKETS,
                    "shard.json",
                    "shard.json declares no `contexts`: add `\"contexts\": [\"contexts\"]`",
                ));
                return Vec::new();
            }
        }
    } else if dir.join("contexts").is_dir() {
        roots.push("contexts".to_owned());
    } else {
        // A contexts folder itself: its folders are the pockets.
        roots.push(String::new());
    }
    let mut found = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(dir.join(&root)) else {
            problems.push(Problem::new(codes::IO, &root, "cannot read this contexts folder"));
            continue;
        };
        let mut folders: Vec<_> = entries
            .filter_map(Result::ok)
            .filter(|e| std::fs::symlink_metadata(e.path()).is_ok_and(|m| m.is_dir()))
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .filter(|name| !name.starts_with('.'))
            .collect();
        folders.sort();
        for name in folders {
            let rel = join(&root, &name);
            let path = dir.join(&root).join(&name);
            if path.join(POCKET_FILE).is_file() {
                found.push((rel, path));
            } else if !root.is_empty() {
                problems.push(Problem::new(
                    codes::MISSING_POCKET_MD,
                    &rel,
                    "a folder of a contexts folder without POCKET.md: add one or move the folder",
                ));
            }
        }
    }
    if found.is_empty() {
        problems.push(Problem::new(
            codes::NO_POCKETS,
            "",
            "no pocket here: pass a pocket folder (with POCKET.md), or a shard with contexts (`brok pocket new`)",
        ));
    } else if found.len() > limits::POCKETS_PER_SHARD {
        problems.push(Problem::new(
            codes::TOO_MANY_POCKETS,
            "",
            format!("{} pockets, over {}: move some to another shard", found.len(), limits::POCKETS_PER_SHARD),
        ));
    }
    found
}

/// Checks and compiles every pocket in `dir` (a pocket, a contexts folder or a shard), writing nothing.
pub fn check_dir(dir: &Path) -> Report {
    let mut report = Report::default();
    for (rel, path) in locate(dir, &mut report.problems) {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
        let (files, mut problems) = read_pocket(&path);
        let model = match crate::compile(&name, &files) {
            Ok(model) => Some(model).filter(|_| problems.is_empty()),
            Err(found) => {
                problems.extend(found);
                None
            }
        };
        for problem in &mut problems {
            problem.path = join(&rel, &problem.path);
        }
        report.pockets.push(PocketReport { name, path: rel, model, problems });
    }
    report
}

/// [`check_dir`], then, when nothing is wrong, writes each `pocket.json`. Writes nothing when anything is wrong.
pub fn build_dir(dir: &Path) -> std::io::Result<Report> {
    let report = check_dir(dir);
    if report.is_ok() {
        for pocket in &report.pockets {
            if let Some(model) = &pocket.model {
                let target = dir.join(&pocket.path).join(MODEL_FILE);
                let json = model.to_json();
                // Same bytes: leave the file (and its time) alone.
                if std::fs::read(&target).ok().as_deref() != Some(json.as_bytes()) {
                    std::fs::write(&target, json)?;
                }
            }
        }
    }
    Ok(report)
}

fn join(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.to_owned(),
        (_, true) => a.to_owned(),
        _ => format!("{a}/{b}"),
    }
}
