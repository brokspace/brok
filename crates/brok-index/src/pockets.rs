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

/// Languages and paths of the workspace from its index manifests only, for `applies_to` outside a pack. `None` when
/// there is no index.
pub(crate) fn indexed_view(paths: &WorkspacePaths) -> Option<WorkspaceView> {
    let mut dirs = vec![paths.databases.join("cold")];
    if let Ok(entries) = std::fs::read_dir(paths.databases.join("hot")) {
        dirs.extend(entries.filter_map(Result::ok).map(|e| e.path()));
    }
    let mut files = Vec::new();
    let mut any = false;
    for dir in dirs {
        if let Ok(found) = crate::indexed_files(&dir) {
            any = true;
            files.extend(found);
        }
    }
    any.then(|| view(files.iter()))
}

/// Whether `pocket` applies: `applies_to` matches `view`, or, without a view, it is empty.
pub(crate) fn applies(pocket: &Installed, view: Option<&WorkspaceView>, disabled: &[String]) -> bool {
    if disabled.contains(&pocket.name()) {
        return false;
    }
    let at = &pocket.model.applies_to;
    let everywhere = at.languages.is_empty() && at.files.is_empty() && at.paths.is_empty();
    brok_pocket::preview(&pocket.model, view, "").active.unwrap_or(everywhere)
}

/// Whether the pocket `model` of `shard` applies to the workspace of `view` (from [`workspace_view`]), and why, as
/// `brok shard info --json` and `list --json` report it. `disabled` is `pack.pockets.disabled` of `brok.yml`.
pub fn pocket_status(
    shard: &str,
    model: &Pocket,
    view: Option<&WorkspaceView>,
    disabled: &[String],
) -> (bool, Vec<String>) {
    let name = format!("{shard}/{}", model.name);
    if disabled.contains(&name) {
        return (false, vec![format!("turned off by pack.pockets.disabled ({name})")]);
    }
    let at = &model.applies_to;
    let everywhere = at.languages.is_empty() && at.files.is_empty() && at.paths.is_empty();
    let preview = brok_pocket::preview(model, view, "");
    (preview.active.unwrap_or(everywhere), preview.reasons)
}

/// The workspace as `applies_to` sees it, from the index manifests; `None` without an index.
pub fn workspace_view(paths: &WorkspacePaths) -> Option<WorkspaceView> {
    indexed_view(paths)
}

/// The scope pocket hits are marked with.
pub const POCKET_SCOPE: &str = "pocket";

/// The prefix of the id of a pocket item hit and of its pack reference: `pocket:<shard>/<pocket>/<item>`.
pub const POCKET_PREFIX: &str = "pocket:";

/// Pocket items matching `query`, best first, at most `limit`, each scored at most `ceiling`: a pocket item never
/// outranks what it is listed with (ADR 0045). Each hit reads as a suggestion and names its pocket.
pub(crate) fn search(
    workspace: &brok_core::Workspace,
    query: &str,
    limit: usize,
    ceiling: f32,
) -> Vec<(brok_sdk::payload::SearchHit, brok_core::Knowledge)> {
    let (installed, _) = installed(workspace.paths());
    if installed.is_empty() || limit == 0 {
        return Vec::new();
    }
    let view = indexed_view(workspace.paths());
    let disabled = &workspace.config().pack.pockets.disabled;
    let mut bm25 = crate::bm25::Bm25Index::default();
    let mut items = Vec::new();
    for pocket in installed.iter().filter(|p| applies(p, view.as_ref(), disabled)) {
        for item in &pocket.model.items {
            let id = format!("{POCKET_PREFIX}{}/{}", pocket.name(), item.id);
            bm25.add(&items.len().to_string(), &id, &format!("{}\n{}\n{}", item.title, item.tags.join(" "), item.body));
            items.push((pocket, item, id));
        }
    }
    bm25.search_relevance(query, limit)
        .into_iter()
        .filter_map(|(slot, relevance)| {
            let (pocket, item, id) = items.get(slot.parse::<usize>().ok()?)?;
            let label = pocket.label();
            let mut content = format!(
                "[brok: suggestion, pocket {label}]\n# {}\n\n{}",
                item.title.replace(char::is_control, " "),
                brok_core::memory::mask_secrets(&item.body)
            );
            content = content.replace('\r', "");
            let mut knowledge = brok_core::Knowledge::default();
            knowledge.standing = Some(brok_core::knowledge::Standing::Suggestion);
            let hit = brok_sdk::payload::SearchHit {
                chunk_id: id.clone(),
                partition: POCKET_SCOPE.into(),
                path: format!("{POCKET_PREFIX}{label}/{}", item.id),
                language: "markdown".into(),
                kind: POCKET_SCOPE.into(),
                symbol: Some(item.title.clone()),
                signature: Some(format!("{} · {POCKET_SCOPE} {label} · suggestion", item.kind)),
                start_line: 1,
                end_line: u32::try_from(content.lines().count()).unwrap_or(u32::MAX).max(1),
                score: relevance.min(ceiling),
                content,
            };
            Some((hit, knowledge))
        })
        .collect()
}

/// `<shard>/<pocket>@<version>` of a pocket hit, from its path.
pub fn pocket_of_hit(hit: &brok_sdk::payload::SearchHit) -> Option<&str> {
    if hit.kind != POCKET_SCOPE {
        return None;
    }
    let rest = hit.path.strip_prefix(POCKET_PREFIX)?;
    Some(&rest[..rest.rfind('/')?])
}
