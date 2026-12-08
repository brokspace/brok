//! Knowledge coverage and discovery insights (brokspace/brok#375, `brok
//! insights`, `brok_insights`): which important modules no decision or
//! constraint is about, which decisions point at nothing, which decisions are
//! about the same symbol, and which items are returned so often that they
//! could be a guide.
//!
//! Optional, and off until the user turns them on ([`brok_core::insights`]).
//! They are read from the index, the knowledge items, the local git history
//! and the user's own retrieval counts, with no model or network. Nothing here
//! writes a file, and every insight says what it rests on. They are hints.
//!
//! Only this workspace is read: not its linked workspaces or members (ADR
//! 0020). Global and vault memories may be about another project, so they
//! neither cover a module nor are reported as lacking evidence.
//!
//! What a repository can do: add shared memories and ADR files, which count as
//! the knowledge they are. It cannot turn insights on, dismiss one or change a
//! threshold, and its files never reconcile or relate what is yours.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use brok_core::adr;
use brok_core::fsutil::{is_credential_file, metadata_without_links};
use brok_core::insights::{InsightStore, Thresholds, WorkspaceInsights, retrieval_key};
use brok_core::knowledge::{Evidence, EvidenceState, Standing, Status, parse_reference};
use brok_core::memory::{Kind, NewMemory, Scope, mask_secrets};
use brok_core::provider::{HistoryQuery, ProviderError, default_source_control};
use brok_core::review::is_test_path;
use brok_core::signals::text_digest;
use brok_core::workspace::dunce_canonicalize;
use brok_core::{MemoryDirs, Workspace, git};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::chunk::ChunkKind;
use crate::context::open_partitions;
use crate::evidence::{Budget, Resolver, known, prepare_evidence};
use crate::language::Language;
use crate::pack::given_path;

/// Version of the JSON shape: it grows when a field is removed or changes
/// meaning, not when one is added.
pub const INSIGHTS_SCHEMA: u32 = 1;
/// What an insight can be about.
pub const INSIGHT_KINDS: [&str; 4] =
    ["uncovered-module", "decision-without-evidence", "shared-symbol", "frequently-retrieved"];
/// Insights of each kind listed when no limit is given.
pub const DEFAULT_INSIGHTS_PER_KIND: usize = 10;

const UNCOVERED: &str = INSIGHT_KINDS[0];
const NO_EVIDENCE: &str = INSIGHT_KINDS[1];
const SHARED_SYMBOL: &str = INSIGHT_KINDS[2];
const RETRIEVED: &str = INSIGHT_KINDS[3];

/// Chunks read to count definitions.
const MAX_CHUNKS: usize = 200_000;
/// Chunk ids read at a time.
const CHUNK_BATCH: usize = 1_000;
/// Commits of each repository looked at.
const MAX_COMMITS: usize = 2_000;
/// Repositories whose history is read.
const MAX_REPOSITORIES: usize = 8;
/// Files, items and references named by one insight.
const MAX_NAMED: usize = 8;
/// Files a converted module insight is linked to.
const MAX_LINKED: usize = 3;
/// Decisions compared for one symbol, yours first: comparing is by pairs.
const MAX_GROUP: usize = 50;
/// Characters of a title or a path in a line of evidence.
const MAX_TEXT: usize = 200;

/// What to list.
#[derive(Debug, Clone, Default)]
pub struct InsightRequest {
    /// Only about this file or folder, from the workspace root.
    pub scope: Option<String>,
    /// Only these [`INSIGHT_KINDS`].
    pub kinds: Vec<String>,
    /// Most of each kind ([`DEFAULT_INSIGHTS_PER_KIND`]).
    pub limit: Option<usize>,
    /// Also the dismissed ones.
    pub dismissed: bool,
}

/// One hint, with what it rests on.
#[derive(Debug, Clone, Serialize)]
pub struct Insight {
    /// What `dismiss`, `save` and `convert` take.
    pub id: String,
    /// One of [`INSIGHT_KINDS`].
    pub kind: String,
    /// The module, the symbol or the item (`<scope>:<id>`) it is about.
    pub subject: String,
    /// In words.
    pub title: String,
    /// What it rests on, line by line.
    pub evidence: Vec<String>,
    /// The knowledge items involved (`<scope>:<id>`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<String>,
    /// The user kept it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub saved: bool,
    /// The user dismissed it (listed only when asked).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dismissed: bool,
    /// A saved insight that is no longer found.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
    /// Evidence an item made from it is linked to.
    #[serde(skip)]
    links: Vec<String>,
}

/// The insights of a workspace.
#[derive(Debug, Clone, Serialize)]
pub struct Insights {
    /// [`INSIGHTS_SCHEMA`].
    pub schema: u32,
    /// Whether the user turned insights on here. Nothing is looked at when not.
    pub enabled: bool,
    /// By kind, the most telling first.
    pub insights: Vec<Insight>,
    /// How many there are, before the limit.
    pub total: usize,
    /// The thresholds used.
    pub thresholds: Thresholds,
    /// What could not be done.
    pub notes: Vec<String>,
}

/// The insights of `workspace`, as the user's settings ask. Fails only on a
/// request that cannot be answered.
pub async fn insights(workspace: &Workspace, request: &InsightRequest) -> Result<Insights, String> {
    for kind in &request.kinds {
        if !INSIGHT_KINDS.contains(&kind.as_str()) {
            return Err(format!("a kind is one of {}", INSIGHT_KINDS.join(", ")));
        }
    }
    let (enabled, settings) = InsightStore::user().map(|store| store.settings(workspace.root())).unwrap_or_default();
    let mut found = Insights {
        schema: INSIGHTS_SCHEMA,
        enabled,
        insights: Vec::new(),
        total: 0,
        thresholds: settings.thresholds,
        notes: Vec::new(),
    };
    if !enabled {
        found.notes.push("insights are off: only you turn them on, with `brok insights enable`".into());
        return Ok(found);
    }
    let root = dunce_canonicalize(workspace.root()).map_err(|e| format!("the workspace cannot be read: {e}"))?;
    let scope = match request.scope.as_deref().map(str::trim) {
        None | Some("" | "." | "./") => None,
        Some(given) => Some(given_path(workspace.root(), &root, given)?),
    };
    let wanted = |kind: &str| request.kinds.is_empty() || request.kinds.iter().any(|k| k == kind);
    let ask = Ask { root: &root, scope, exclude: &settings.exclude, thresholds: settings.thresholds };

    let items = items(workspace, &mut found.notes);
    let mut all = Vec::new();
    if wanted(UNCOVERED) {
        all.extend(uncovered(workspace, &ask, &items, &mut found.notes).await);
    }
    if wanted(NO_EVIDENCE) {
        all.extend(without_evidence(&ask, &items));
    }
    if wanted(SHARED_SYMBOL) {
        all.extend(shared_symbols(&ask, &items));
    }
    if wanted(RETRIEVED) {
        all.extend(retrieved(workspace, &ask, &items, &mut found.notes));
    }
    // A saved one that was not found again is still the user's to see.
    if ask.scope.is_none() {
        for (id, saved) in &settings.saved {
            if wanted(&saved.kind) && !all.iter().any(|insight| &insight.id == id) {
                all.push(Insight {
                    id: id.clone(),
                    kind: saved.kind.clone(),
                    subject: saved.subject.clone(),
                    title: format!("Saved insight about `{}`, no longer found", saved.subject),
                    evidence: vec![format!("saved on {}", saved.at.get(..10).unwrap_or_default())],
                    items: Vec::new(),
                    saved: false,
                    dismissed: false,
                    gone: true,
                    links: Vec::new(),
                });
            }
        }
    }
    mark(&mut all, &settings);
    if !request.dismissed {
        all.retain(|insight| !insight.dismissed);
    }
    found.total = all.len();
    let limit = request.limit.unwrap_or(DEFAULT_INSIGHTS_PER_KIND).max(1);
    for kind in INSIGHT_KINDS {
        let mut of_kind: Vec<Insight> = all.iter().filter(|insight| insight.kind == kind).cloned().collect();
        // Saved ones first: a limit does not hide what the user kept.
        of_kind.sort_by_key(|insight| !insight.saved);
        of_kind.truncate(limit);
        found.insights.extend(of_kind);
    }
    Ok(found)
}

fn mark(all: &mut [Insight], settings: &WorkspaceInsights) {
    for insight in all {
        insight.dismissed = settings.dismissed.contains_key(&insight.id);
        insight.saved = settings.saved.contains_key(&insight.id);
    }
}

/// What narrows a request.
struct Ask<'a> {
    root: &'a Path,
    scope: Option<String>,
    exclude: &'a [String],
    thresholds: Thresholds,
}

impl Ask<'_> {
    fn excluded(&self, path: &str) -> bool {
        self.exclude.iter().any(|folder| is_under(path, folder))
    }

    /// Whether something at `paths` is asked about: one of them is in the
    /// scope, and they are not all excluded.
    fn concerns<'p>(&self, paths: impl IntoIterator<Item = &'p str>) -> bool {
        let paths: Vec<&str> = paths.into_iter().collect();
        if !paths.is_empty() && paths.iter().all(|path| self.excluded(path)) {
            return false;
        }
        self.scope.as_deref().is_none_or(|scope| paths.iter().any(|path| is_under(path, scope)))
    }
}

fn is_under(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// A knowledge item of the workspace: a memory or a record.
struct Item {
    reference: String,
    /// `None` for an ADR file.
    scope: Option<Scope>,
    id: String,
    kind: Kind,
    title: String,
    /// Of the title and text.
    text: String,
    tags: Vec<String>,
    standing: Standing,
    status: Status,
    /// The path of a record in the workspace.
    record: Option<String>,
    evidence: Vec<Evidence>,
    /// References it names, as `<scope>:<id>` or `adr:<id>`.
    names: BTreeSet<String>,
}

impl Item {
    /// A file of the repository, whatever it says.
    fn committed(&self) -> bool {
        matches!(self.scope, None | Some(Scope::Shared))
    }

    /// Global and vault memories may be about another project.
    fn here(&self) -> bool {
        !matches!(self.scope, Some(Scope::Global | Scope::Obsidian))
    }

    /// Accepted and not replaced or gone out of date.
    fn holds(&self) -> bool {
        self.standing != Standing::Suggestion && matches!(self.status, Status::Active | Status::NeedsReview)
    }

    fn constrains(&self) -> bool {
        self.kind == Kind::Decision || self.tags.iter().any(|tag| tag.eq_ignore_ascii_case("constraint"))
    }

    /// The paths of the workspace it is about or in.
    fn paths(&self) -> impl Iterator<Item = &str> {
        let linked = self.evidence.iter().filter_map(|link| link.resolution.path.as_deref().or(link.parts().0));
        linked.chain(self.record.as_deref())
    }

    /// Whether this one says something about `other`. A file of the repository
    /// says nothing about what is yours.
    fn relates(&self, other: &Item) -> bool {
        if self.committed() && !other.committed() {
            return false;
        }
        self.names.contains(&other.reference)
            || other.record.as_deref().is_some_and(|record| self.paths().any(|path| path == record))
    }
}

/// The knowledge of the workspace, its evidence looked up, yours first so that
/// what a repository links cannot use up what checking yours takes.
fn items(workspace: &Workspace, notes: &mut Vec<String>) -> Vec<Item> {
    let config = workspace.config();
    let dirs = MemoryDirs::of(workspace.paths(), config);
    let mut items = Vec::new();
    if config.memory.enabled {
        for memory in dirs.list() {
            let knowledge = memory.knowledge;
            let (Some(standing), Some(status)) = (knowledge.standing, knowledge.status) else { continue };
            let scope = memory.scope;
            let full = |reference: &String| match parse_reference(reference) {
                Some((None, id)) => format!("{}:{id}", scope.as_str()),
                _ => reference.clone(),
            };
            let mut names: BTreeSet<String> = knowledge
                .supersedes
                .iter()
                .chain(&knowledge.superseded_by)
                .chain(&knowledge.relates_to)
                .map(full)
                .collect();
            let linked = knowledge.evidence.iter().filter(|link| link.kind == "memory");
            names.extend(linked.map(|link| full(&link.target)));
            items.push(Item {
                reference: format!("{}:{}", scope.as_str(), memory.id),
                scope: Some(scope),
                id: memory.id,
                kind: memory.kind,
                text: text_digest(&memory.title, &memory.body),
                title: clip(&memory.title),
                tags: memory.tags,
                standing,
                status,
                record: None,
                evidence: knowledge.evidence,
                names,
            });
        }
    } else {
        notes.push("memory is off in this workspace (memory.enabled): only ADR files are used".into());
    }
    let records = adr::read(workspace.paths(), config);
    notes.extend(records.warnings.iter().take(5).map(|warning| clip(warning)));
    for record in records.adrs {
        let names = record.supersedes.iter().chain(&record.superseded_by).chain(&record.relates_to);
        items.push(Item {
            reference: format!("adr:{}", record.id),
            scope: None,
            kind: Kind::Decision,
            text: text_digest(&record.title, &record.body),
            title: clip(&record.title),
            tags: record.tags,
            standing: record.standing,
            status: record.status,
            record: Some(record.path),
            evidence: record.evidence,
            names: names.map(|id| format!("adr:{id}")).collect(),
            id: record.id,
        });
    }
    items.sort_by(|a, b| (a.committed(), &a.reference).cmp(&(b.committed(), &b.reference)));

    let memories = if config.memory.enabled { known(&dirs) } else { BTreeSet::new() };
    let mut resolver = Resolver::of(workspace, memories);
    let mut budget = Budget::review();
    let evidence = items
        .iter_mut()
        .filter(|item| item.here() && !item.evidence.is_empty())
        .map(|item| (item.scope.unwrap_or(Scope::Shared), &mut item.evidence))
        .collect();
    resolver.resolve(evidence, &mut budget);
    if budget.skipped > 0 {
        notes.push(format!("{} pieces of evidence were not checked: too many for one run", budget.skipped));
    }
    items
}

fn insight(
    kind: &str,
    subject: &str,
    seen: &[&str],
    title: String,
    evidence: Vec<String>,
    items: Vec<String>,
    links: Vec<String>,
) -> Insight {
    let mut digest = Sha256::new();
    for part in [kind, subject].iter().chain(seen) {
        digest.update(part.len().to_le_bytes());
        digest.update(part.as_bytes());
    }
    Insight {
        id: hex::encode(digest.finalize()).chars().take(12).collect(),
        kind: kind.to_owned(),
        subject: subject.to_owned(),
        title,
        evidence,
        items,
        saved: false,
        dismissed: false,
        gone: false,
        links,
    }
}

/// A folder with source files of its own, or a source file of the root.
#[derive(Default)]
struct Module {
    /// Path, size and definitions of each file.
    files: Vec<(String, u64, usize)>,
    commits: usize,
}

fn module_of(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(folder, _)| folder)
}

/// Whether `path` is program source, as opposed to documents, data and tests.
fn is_source(path: &str) -> bool {
    let language = Language::detect(Path::new(path));
    let code = language.ast.is_some()
        || matches!(language.id, "c" | "cpp" | "kotlin" | "swift" | "scala" | "ruby" | "php" | "vue" | "svelte");
    code && !is_test_path(path) && !path.split('/').any(|part| matches!(part, "vendor" | "third_party" | "fixtures"))
}

/// The source files of the index that are still there, by module.
async fn modules(workspace: &Workspace, ask: &Ask<'_>, notes: &mut Vec<String>) -> BTreeMap<String, Module> {
    let mut modules: BTreeMap<String, Module> = BTreeMap::new();
    if crate::needs_conversion(&workspace.paths().databases) {
        notes.push("the index was made with LanceDB, which this brok cannot read: run `brok index --rebuild`".into());
        return modules;
    }
    let (parts, failed) = open_partitions(workspace).await;
    notes.extend(failed);
    if parts.iter().all(|part| part.files().is_empty()) {
        notes.push("there is no index, so no module is looked at: run `brok index`".into());
        return modules;
    }
    let mut read = 0;
    for part in &parts {
        // The definitions of each file, read from the store in batches.
        let mut definitions: BTreeMap<String, usize> = BTreeMap::new();
        let mut ids: Vec<String> = Vec::new();
        let mut files = Vec::new();
        for (path, record) in part.files() {
            if !is_source(path)
                || ask.excluded(path)
                || is_credential_file(path)
                || !metadata_without_links(ask.root, &ask.root.join(path)).is_ok_and(|m| m.is_file())
            {
                continue;
            }
            files.push((path.clone(), record.size));
            if ask.thresholds.min_symbols > 0 && read < MAX_CHUNKS {
                let chunks = part.bm25.of_path(path);
                read += chunks.len();
                ids.extend(chunks);
            }
        }
        for batch in ids.chunks(CHUNK_BATCH) {
            let Ok(chunks) = part.store.get(batch).await else {
                notes.push("some definitions could not be read from the index".into());
                break;
            };
            for chunk in chunks {
                let defines = !matches!(
                    chunk.kind,
                    ChunkKind::Preamble | ChunkKind::Section | ChunkKind::Block | ChunkKind::Impl
                );
                if defines && chunk.symbol.is_some() {
                    *definitions.entry(chunk.path).or_default() += 1;
                }
            }
        }
        for (path, size) in files {
            let count = definitions.get(&path).copied().unwrap_or_default();
            modules.entry(module_of(&path).to_owned()).or_default().files.push((path, size, count));
        }
    }
    if read >= MAX_CHUNKS {
        notes.push(format!("definitions are counted in the first {MAX_CHUNKS} chunks of the index"));
    }
    modules
}

/// Counts the commits of the window that changed each module.
fn changes(ask: &Ask<'_>, modules: &mut BTreeMap<String, Module>, notes: &mut Vec<String>) {
    if ask.thresholds.min_changes == 0 || modules.is_empty() {
        return;
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let since = i64::try_from(now).unwrap_or(i64::MAX) - i64::from(ask.thresholds.days) * 86_400;
    let source = default_source_control();
    // The module of each source file.
    let sources: BTreeMap<String, String> = modules
        .iter()
        .flat_map(|(name, module)| module.files.iter().map(move |file| (file.0.clone(), name.clone())))
        .collect();
    let mut repositories = vec![String::new()];
    repositories.extend(git::nested_for_history(ask.root, 4).into_iter().map(|path| format!("{path}/")));
    repositories.truncate(MAX_REPOSITORIES);
    for prefix in repositories {
        if prefix.is_empty() && git::work_tree(ask.root).is_none() {
            continue;
        }
        let query = HistoryQuery { since: Some(since), limit: MAX_COMMITS, ..HistoryQuery::default() };
        let history = match source.history(&ask.root.join(&prefix), &query) {
            Ok(history) => history,
            Err(error @ ProviderError::Unsupported { .. }) => {
                notes.push(format!("{error}, so change frequency is not used"));
                return;
            }
            Err(ProviderError::Failed(_)) => {
                notes.push("some of the git history could not be read".into());
                continue;
            }
        };
        if history.truncated {
            notes.push(format!("change frequency counts the newest {MAX_COMMITS} commits of each repository"));
        }
        for revision in history.revisions.iter().filter(|revision| revision.parents.len() < 2) {
            // Of its source files only: a manifest next to them does not count.
            let changed = revision.changes.iter().map(|(_, path)| format!("{prefix}{path}"));
            let touched: BTreeSet<&String> = changed.filter_map(|path| sources.get(&path)).collect();
            for module in touched {
                if let Some(module) = modules.get_mut(module) {
                    module.commits += 1;
                }
            }
        }
    }
}

/// Important modules that no decision, constraint or record is about.
async fn uncovered(workspace: &Workspace, ask: &Ask<'_>, items: &[Item], notes: &mut Vec<String>) -> Vec<Insight> {
    let mut modules = modules(workspace, ask, notes).await;
    changes(ask, &mut modules, notes);
    // What is linked to each module, by items that count and by those that do not.
    let mut covered: BTreeSet<&str> = BTreeSet::new();
    let mut other: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for item in items.iter().filter(|item| item.here() && item.constrains()) {
        // Only a link that leads to a file covers the module that file is
        // directly in: not a folder, a missing file or the folders above.
        for link in &item.evidence {
            let Some(path) = link.resolution.path.as_deref().filter(|_| leads_somewhere(link)) else { continue };
            let Some((name, _)) = modules.get_key_value(module_of(path)) else { continue };
            if item.holds() {
                covered.insert(name);
            } else {
                other.entry(name).or_default().insert(&item.reference);
            }
        }
    }
    let thresholds = ask.thresholds;
    let mut important: Vec<(&String, &Module, u64, usize)> = modules
        .iter()
        .filter(|(name, _)| !covered.contains(name.as_str()))
        .filter(|(name, _)| {
            ask.scope.as_deref().is_none_or(|scope| {
                // A file of the scope asks about its folder.
                is_under(name, scope) || (module_of(scope) == name.as_str() && ask.root.join(scope).is_file())
            })
        })
        .map(|(name, module)| {
            let bytes: u64 = module.files.iter().map(|f| f.1).sum();
            let symbols: usize = module.files.iter().map(|f| f.2).sum();
            (name, module, bytes, symbols)
        })
        .filter(|(_, module, bytes, symbols)| {
            let reaches = |least: u32, value: u64| least > 0 && value >= u64::from(least);
            reaches(thresholds.min_symbols, *symbols as u64)
                || reaches(thresholds.min_kib, bytes / 1024)
                || reaches(thresholds.min_changes, module.commits as u64)
        })
        .collect();
    important.sort_by(|a, b| (b.1.commits, b.3, b.2).cmp(&(a.1.commits, a.3, a.2)).then_with(|| a.0.cmp(b.0)));
    important
        .into_iter()
        .map(|(name, module, bytes, symbols)| {
            let mut files = module.files.clone();
            files.sort_by(|a, b| (b.1, &a.0).cmp(&(a.1, &b.0)));
            let largest: Vec<String> = files.iter().take(MAX_LINKED).map(|f| clip(&f.0)).collect();
            let count = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
            let mut size = format!("index: {}, {} KiB", count(files.len(), "source file"), bytes.div_ceil(1024));
            // A build without syntax-aware chunking counts none.
            if symbols > 0 {
                size.push_str(&format!(", {}", count(symbols, "definition")));
            }
            let mut evidence = vec![size];
            if thresholds.min_changes > 0 {
                let changed = count(module.commits, "commit");
                evidence.push(format!("git: changed by {changed} in the last {} days", thresholds.days));
            }
            evidence.push(format!("largest: {}", largest.join(", ")));
            evidence.push("no accepted decision, constraint or ADR in effect links a file in it".into());
            if let Some(items) = other.get(name.as_str()) {
                let named: Vec<&str> = items.iter().take(MAX_NAMED).copied().collect();
                evidence.push(format!("linked only by suggested, stale or replaced items: {}", named.join(", ")));
            }
            let links = files.iter().take(MAX_LINKED).map(|f| format!("file:{}", f.0)).collect();
            let title = format!("`{}` has no decision or constraint", clip(name));
            insight(UNCOVERED, name, &[], title, evidence, Vec::new(), links)
        })
        .collect()
}

fn leads_somewhere(link: &Evidence) -> bool {
    matches!(link.resolution.state, Some(EvidenceState::Resolved | EvidenceState::Moved))
}

/// Decisions none of whose links leads anywhere.
fn without_evidence(ask: &Ask<'_>, items: &[Item]) -> Vec<Insight> {
    items
        .iter()
        .filter(|item| item.here() && item.kind == Kind::Decision && item.holds())
        .filter(|item| {
            // What was not looked at, or could not be, says nothing.
            let unknown = |link: &Evidence| {
                link.resolution.unknown || (link.resolution.state.is_none() && link.resolution.detail.is_some())
            };
            !item.evidence.iter().any(|link| leads_somewhere(link) || unknown(link))
        })
        .filter(|item| ask.concerns(item.paths()))
        .map(|item| {
            let mut evidence = vec![described(item)];
            if item.evidence.is_empty() {
                evidence.push("it links no evidence".into());
            }
            evidence.extend(item.evidence.iter().take(MAX_NAMED).map(|link| match link.resolution.state {
                None => format!("{} (brok does not check it)", clip(&link.reference())),
                Some(_) => clip(&link.describe()),
            }));
            let title = format!("Decision `{}` has no evidence that resolves", item.title);
            let items = vec![item.reference.clone()];
            insight(NO_EVIDENCE, &item.reference, &[], title, evidence, items, related(item))
        })
        .collect()
}

/// Symbols that several decisions with different texts are linked to, without
/// saying anything about each other.
fn shared_symbols(ask: &Ask<'_>, items: &[Item]) -> Vec<Insight> {
    let mut symbols: BTreeMap<(String, String), Vec<&Item>> = BTreeMap::new();
    for item in items.iter().filter(|item| item.here() && item.kind == Kind::Decision && item.holds()) {
        for link in item.evidence.iter().filter(|link| link.kind == "symbol") {
            if !leads_somewhere(link) {
                continue;
            }
            let (path, name) = link.parts();
            let (Some(path), Some(name)) = (link.resolution.path.as_deref().or(path), name) else { continue };
            let there = symbols.entry((path.to_owned(), name.to_owned())).or_default();
            if there.len() < MAX_GROUP && !there.iter().any(|other| other.reference == item.reference) {
                there.push(item);
            }
        }
    }
    symbols
        .into_iter()
        .filter(|((path, _), _)| ask.concerns([path.as_str()]))
        .filter_map(|((path, name), decisions)| {
            // One of each text: a copy says nothing different.
            let mut texts = BTreeSet::new();
            let decisions: Vec<&Item> = decisions.into_iter().filter(|d| texts.insert(d.text.as_str())).collect();
            // One that names all the others has weighed them.
            let weighed = decisions
                .iter()
                .any(|one| decisions.iter().all(|other| one.reference == other.reference || one.relates(other)));
            if decisions.len() < 2 || weighed {
                return None;
            }
            let apart = decisions
                .iter()
                .enumerate()
                .any(|(i, a)| decisions.iter().skip(i + 1).any(|b| !a.relates(b) && !b.relates(a)));
            if !apart {
                return None;
            }
            let subject = format!("symbol:{path}#{name}");
            let mut seen: Vec<String> = decisions.iter().map(|d| format!("{} {}", d.reference, d.text)).collect();
            seen.sort();
            let seen: Vec<&str> = seen.iter().map(String::as_str).collect();
            let mut evidence: Vec<String> = decisions.iter().take(MAX_NAMED).map(|d| described(d)).collect();
            evidence.push(format!("each links {}, and they do not name each other", clip(&subject)));
            evidence.push("a hint, not a verdict: they may agree".into());
            let title = format!("{} decisions are about `{}` in `{}`", decisions.len(), clip(&name), clip(&path));
            let items = decisions.iter().map(|d| d.reference.clone()).collect();
            let mut links = vec![subject.clone()];
            links.extend(decisions.iter().take(MAX_NAMED).flat_map(|d| related(d)));
            Some(insight(SHARED_SYMBOL, &subject, &seen, title, evidence, items, links))
        })
        .collect()
}

/// Items returned often enough to be worth writing a guide from.
fn retrieved(workspace: &Workspace, ask: &Ask<'_>, items: &[Item], notes: &mut Vec<String>) -> Vec<Insight> {
    let least = ask.thresholds.min_retrievals;
    if least == 0 {
        return Vec::new();
    }
    if !workspace.config().metrics.enabled {
        notes.push("retrievals are not counted: metrics.enabled is false in brok.yml".into());
    }
    let Some(store) = InsightStore::user() else { return Vec::new() };
    let counts = store.retrievals(workspace.root(), ask.thresholds.days);
    let mut often: Vec<(u32, &str, &Item)> = items
        .iter()
        .filter(|item| item.status != Status::Superseded)
        .filter_map(|item| {
            let counted = counts.get(&retrieval_key(&item.reference))?;
            (counted.count >= least).then_some((counted.count, counted.since.as_str(), item))
        })
        .filter(|(_, _, item)| ask.concerns(item.paths()))
        .collect();
    often.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.reference.cmp(&b.2.reference)));
    often
        .into_iter()
        .map(|(count, since, item)| {
            let evidence = vec![
                format!("returned {count} times since {since} by searches, answers and packs, counted on this machine"),
                described(item),
            ];
            let title = format!("`{}` is returned often: it could be a project guide", item.title);
            let items = vec![item.reference.clone()];
            insight(RETRIEVED, &item.reference, &[], title, evidence, items, related(item))
        })
        .collect()
}

/// An item in one line, with what asks for caution.
fn described(item: &Item) -> String {
    let status = match item.status {
        Status::Active => String::new(),
        status => format!(" [{}]", status.as_str()),
    };
    let suggestion = if item.standing == Standing::Suggestion { " [suggestion]" } else { "" };
    let at = item.record.as_deref().map(|path| format!(" ({})", clip(path))).unwrap_or_default();
    format!("{}: {}{at}{suggestion}{status}", item.reference, item.title)
}

/// How a new item refers to `item`: a record by its file, a memory by its id.
fn related(item: &Item) -> Vec<String> {
    match (&item.record, item.scope) {
        (Some(path), _) => vec![format!("doc:{path}")],
        (None, Some(scope)) => vec![format!("memory:{}:{}", scope.as_str(), item.id)],
        (None, None) => Vec::new(),
    }
}

fn clip(text: &str) -> String {
    let text = mask_secrets(&text.replace(char::is_control, " "));
    match text.char_indices().nth(MAX_TEXT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

/// The knowledge item a person writes from an insight.
#[derive(Debug, Clone)]
pub struct Conversion {
    /// Their statement.
    pub title: String,
    /// The details.
    pub body: String,
    /// What it records; by the kind of insight when not chosen.
    pub kind: Option<Kind>,
    /// Labels.
    pub tags: Vec<String>,
    /// Where it is saved.
    pub scope: Scope,
}

/// What converting `insight` would save, for the user to accept. The text is
/// theirs only: nothing of an item or a file is copied into it. It is linked to
/// what the insight is about; a shared one to nothing that is private.
pub fn insight_draft(workspace: &Workspace, insight: &Insight, given: Conversion) -> Result<NewMemory, String> {
    if insight.gone {
        return Err("this insight is no longer found, so there is nothing to link a new item to".into());
    }
    let shared = given.scope == Scope::Shared;
    let mut evidence = Vec::new();
    let mut relates_to = Vec::new();
    for link in &insight.links {
        match link.strip_prefix("memory:") {
            Some(reference) if !shared || reference.starts_with("shared:") => relates_to.push(reference.to_owned()),
            Some(_) => {}
            None => evidence.push(link.clone()),
        }
    }
    evidence.dedup();
    evidence.truncate(brok_core::knowledge::MAX_EVIDENCE);
    // A decision written about one with no evidence would have none either.
    let kind = given.kind.unwrap_or(match insight.kind.as_str() {
        RETRIEVED => Kind::Fact,
        NO_EVIDENCE => Kind::Note,
        _ => Kind::Decision,
    });
    let mut tags = given.tags;
    if insight.kind == RETRIEVED && !tags.iter().any(|tag| tag == "guide") {
        tags.push("guide".into());
    }
    Ok(NewMemory {
        title: given.title,
        body: given.body,
        kind: Some(kind),
        tags,
        evidence: Some(prepare_evidence(workspace, given.scope, &evidence)?),
        relates_to: Some(relates_to),
        ..NewMemory::default()
    })
}
