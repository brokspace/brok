//! Which items of a pocket a Context Pack would take for a task: whether the pocket applies to the workspace
//! (`applies_to`), then its items ranked by BM25 over the task and kept while they fit `budget_tokens`.

use std::collections::{BTreeMap, BTreeSet};

use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::Serialize;

use crate::model::Pocket;

/// What is known of the workspace, read from its index.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceView {
    /// Languages of the indexed files, named as `brok recommend` names them.
    pub languages: BTreeSet<String>,
    /// Indexed paths, workspace relative with `/`.
    pub files: Vec<String>,
}

/// The result of [`preview`].
#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    /// The pocket name.
    pub pocket: String,
    /// Whether `applies_to` matches the workspace; `None` when there is no workspace index to tell.
    pub active: Option<bool>,
    /// Why it is active or not.
    pub reasons: Vec<String>,
    /// Items a pack would take, best first.
    pub items: Vec<Picked>,
    /// Their estimated tokens.
    pub tokens: u32,
    /// The pocket's budget.
    pub budget_tokens: u32,
}

/// One item a pack would take.
#[derive(Debug, Clone, Serialize)]
pub struct Picked {
    /// Item id.
    pub id: String,
    /// Item title.
    pub title: String,
    /// BM25 score for the task, rounded to 3 decimals.
    pub score: f64,
    /// Estimated tokens.
    pub tokens: u32,
}

/// Ranks the items of `pocket` for `task`. With a workspace, also says whether the pocket applies to it: every
/// non-empty list of `applies_to` must match at least once (`languages` a detected language, `files` and `paths` an
/// indexed path; a `files` glob without `/` matches a file name in any folder).
pub fn preview(pocket: &Pocket, workspace: Option<&WorkspaceView>, task: &str) -> Preview {
    let (active, reasons) = match workspace {
        None => (None, vec!["no workspace index: applies_to was not checked".to_owned()]),
        Some(view) => applies(pocket, view),
    };
    let query: BTreeSet<String> = crate::text::tokenize(task).collect();
    let n = pocket.items.len() as f64;
    let mut df: BTreeMap<&str, f64> = BTreeMap::new();
    for item in &pocket.items {
        for term in item.terms.keys() {
            if query.contains(term) {
                *df.entry(term.as_str()).or_default() += 1.0;
            }
        }
    }
    let mut scored: Vec<(f64, &crate::Item)> = pocket
        .items
        .iter()
        .map(|item| {
            let score: f64 = df
                .iter()
                .filter_map(|(term, df)| {
                    let tf = f64::from(*item.terms.get(*term)?);
                    let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
                    Some((1.0 + tf.ln()) * idf)
                })
                .sum();
            ((score * 1000.0).round() / 1000.0, item)
        })
        .filter(|(score, _)| *score > 0.0)
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
    let mut tokens = 0;
    let mut items = Vec::new();
    for (score, item) in scored {
        if tokens + item.tokens > pocket.budget_tokens {
            continue;
        }
        tokens += item.tokens;
        items.push(Picked { id: item.id.clone(), title: item.title.clone(), score, tokens: item.tokens });
    }
    Preview { pocket: pocket.name.clone(), active, reasons, items, tokens, budget_tokens: pocket.budget_tokens }
}

fn applies(pocket: &Pocket, view: &WorkspaceView) -> (Option<bool>, Vec<String>) {
    let at = &pocket.applies_to;
    let mut reasons = Vec::new();
    let mut active = true;
    if at.languages.is_empty() && at.files.is_empty() && at.paths.is_empty() {
        reasons.push("applies_to is empty: always applies".to_owned());
    }
    if !at.languages.is_empty() {
        let hits: Vec<&String> =
            at.languages.iter().filter(|l| view.languages.iter().any(|v| v.eq_ignore_ascii_case(l))).collect();
        if hits.is_empty() {
            active = false;
            reasons.push(format!("no file in {}", at.languages.join(", ")));
        } else {
            reasons.push(format!("languages: {}", hits.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
        }
    }
    for (what, globs, by_name) in [("files", &at.files, true), ("paths", &at.paths, false)] {
        if globs.is_empty() {
            continue;
        }
        let hit = matcher(globs).and_then(|(full, names)| {
            view.files.iter().find(|path| {
                let name = path.rsplit('/').next().unwrap_or(path);
                full.is_match(path.as_str()) || names.is_match(if by_name { name } else { path.as_str() })
            })
        });
        match hit {
            Some(path) => reasons.push(format!("{what}: {path}")),
            None => {
                active = false;
                reasons.push(format!("{what}: no indexed path matches {}", globs.join(", ")));
            }
        }
    }
    (Some(active), reasons)
}

/// Globs with a `/` match full paths; the others also match file names.
fn matcher(globs: &[String]) -> Option<(GlobSet, GlobSet)> {
    let (mut full, mut names) = (GlobSetBuilder::new(), GlobSetBuilder::new());
    for glob in globs {
        let compiled = Glob::new(glob).ok()?;
        if glob.contains('/') {
            full.add(compiled);
        } else {
            names.add(compiled);
        }
    }
    Some((full.build().ok()?, names.build().ok()?))
}
