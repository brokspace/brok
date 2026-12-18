//! Memory search: BM25 over the memory files of a workspace (private,
//! shared, global) and of its linked workspaces, plus one entry per linked
//! workspace that has a description.
//!
//! Memories are few and small, so they are not stored in the chunk store:
//! the folders are read when they change (their modification times and
//! sizes are compared on every search) and indexed in memory. A whole
//! Obsidian vault (`memory.obsidian.search: vault`) is searched the same way,
//! read only and within a size budget (see `vault`).
//!
//! A hit that asks for caution says so (ADR 0027): `suggestion`,
//! `needs-review`, `stale` or `superseded` in its signature and on the first
//! line of its content. Which items replace which is worked out per workspace,
//! and what comes from a linked workspace or a member is never confirmed here.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use brok_core::isolation::Isolation;
use brok_core::knowledge::{Evidence, Knowledge, relate};
use brok_core::memory::{Kind, Memory, Scope, is_within, load_dir, obsidian_vault, place};
use brok_core::{Link, MemoryDirs, Workspace};
use brok_sdk::payload::SearchHit;

use crate::bm25::Bm25Index;
use crate::evidence::{Budget, Resolver};
use crate::signals::Assessor;
use crate::vault::Vault;

/// Characters of a memory returned in a search hit.
const MAX_HIT_CHARS: usize = 4_000;

/// One folder of memories.
#[derive(Debug, Clone)]
struct Folder {
    dir: PathBuf,
    scope: Scope,
    /// Name of the linked workspace, `None` for this workspace.
    origin: Option<String>,
    /// How paths in this folder are shown (prefix of the file name).
    shown_as: String,
    /// Where its notes must be (see [`MemoryDirs::obsidian_within`]).
    within: Option<PathBuf>,
    /// The root of the workspace it belongs to: what is under it is that
    /// repository's.
    project: PathBuf,
}

/// A searchable memory.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub(crate) memory: Memory,
    pub(crate) origin: Option<String>,
    pub(crate) path: String,
    /// A memory of this workspace's own folders: the ones that are reviewed.
    pub(crate) mine: bool,
}

struct Loaded {
    stamp: Vec<(u64, u64)>,
    entries: Vec<Entry>,
    bm25: Bm25Index,
}

/// The memories visible from a workspace.
pub(crate) struct MemorySearch {
    workspace: Workspace,
    links: Vec<(Link, String)>,
    state: Mutex<State>,
}

/// What is searched, and what was read from it.
struct State {
    sources: Sources,
    loaded: Option<Loaded>,
}

/// Where the memories come from.
struct Sources {
    /// Who was isolated when these were chosen (see [`isolation_of`]).
    isolation: Vec<bool>,
    folders: Vec<Folder>,
    vault: Option<Vault>,
    links: Vec<Entry>,
    /// A member searched by another workspace.
    visited: bool,
}

impl MemorySearch {
    /// The memories of `workspace` and of the linked workspaces in `links`
    /// (with the path prefix their files are shown with).
    pub(crate) fn new(workspace: &Workspace, links: &[(Link, String)]) -> Self {
        let state = Mutex::new(State { sources: Sources::of(workspace, links), loaded: None });
        Self { workspace: workspace.clone(), links: links.to_vec(), state }
    }
}

impl Sources {
    fn of(workspace: &Workspace, links: &[(Link, String)]) -> Self {
        let isolation = isolation_of(workspace, links);
        let shielded = workspace.shielded();
        let root = workspace.root();
        let mut folders = Vec::new();
        let dirs = MemoryDirs::of(workspace.paths(), workspace.config());
        for (scope, dir) in dirs.all() {
            // An isolated workspace searched by another gives its shared ones only.
            if shielded && scope != Scope::Shared {
                continue;
            }
            let shown_as = brok_core::fsutil::to_workspace_relative(root, dir)
                .unwrap_or_else(|| dir.to_string_lossy().replace('\\', "/"));
            let within = dirs.obsidian_within.clone().filter(|_| scope == Scope::Obsidian);
            let project = root.to_path_buf();
            folders.push(Folder { dir: dir.to_path_buf(), scope, origin: None, shown_as, within, project });
        }

        let mut link_entries = Vec::new();
        // Nor what it links: that is not its own to give.
        let links = if shielded { &[] } else { links };
        for (link, prefix) in links {
            if link.config.memory && link.blocked.is_none() {
                let mut add = |dir: PathBuf, scope: Scope, rel: &str| {
                    folders.push(Folder {
                        dir,
                        scope,
                        origin: Some(link.name.clone()),
                        shown_as: format!("{prefix}{rel}"),
                        within: None,
                        project: link.root.clone(),
                    });
                };
                add(link.root.join(brok_core::workspace::SHARED_MEMORY_DIR), Scope::Shared, ".brokspace-memory");
                // Never the private memories of a workspace that is isolated.
                if link.index() == brok_core::links::LinkIndex::Own && !brok_core::isolation::of_directory(&link.root) {
                    add(brok_core::WorkspacePaths::new(&link.root).memory, Scope::Private, ".brokspace/memory");
                }
            }
            if let Some(description) = link.config.description.as_deref().filter(|d| !d.trim().is_empty()) {
                let location = match &link.config.git {
                    Some(url) => format!("git {url}, cloned in {}", prefix.trim_end_matches('/')),
                    None => prefix.trim_end_matches('/').to_owned(),
                };
                let memory = Memory {
                    id: format!("link-{}", link.name),
                    title: format!("Linked workspace `{}`", link.name),
                    kind: Kind::Link,
                    scope: Scope::Shared,
                    tags: vec!["link".into(), link.name.clone()],
                    created: String::new(),
                    updated: String::new(),
                    source: Some("brok.yml".into()),
                    body: format!(
                        "{description}\n\nThis workspace depends on `{}` ({location}); search results from it are \
                         prefixed with `{prefix}`.",
                        link.name
                    ),
                    path: workspace.paths().config_file.clone(),
                    knowledge: Knowledge::default(),
                    warnings: Vec::new(),
                };
                let path = brok_core::fsutil::to_workspace_relative(root, &workspace.paths().config_file)
                    .unwrap_or_else(|| ".brokspace/brok.yml".into());
                link_entries.push(Entry { memory, origin: Some(link.name.clone()), path, mine: false });
            }
        }
        let vault = obsidian_vault(workspace.paths(), workspace.config()).map(|root| {
            let config = workspace.config();
            // Notes of the memory folder are already loaded as memories.
            let mut exclude = config.memory.obsidian.exclude.clone();
            // In a read-only vault there is no memory folder, so every note is read.
            if !config.memory.obsidian.read_only {
                exclude.push(config.memory.obsidian.folder.clone());
            }
            Vault::new(root, exclude, config.index.max_file_kb * 1024)
        });
        Self { isolation, folders, vault, links: link_entries, visited: workspace.is_visited() }
    }
}

/// Whether this workspace, and then each linked one, is isolated: what is
/// searched depends on it.
fn isolation_of(workspace: &Workspace, links: &[(Link, String)]) -> Vec<bool> {
    std::iter::once(Isolation::read(workspace.paths(), workspace.config()).on())
        .chain(links.iter().map(|(link, _)| brok_core::isolation::of_directory(&link.root)))
        .collect()
}

impl MemorySearch {
    /// The best memories for `query`, scored by their relevance (0 to 1,
    /// see `Bm25Index::search_relevance`). Those that should be reviewed say
    /// so, from a quick look at what they are linked to.
    pub(crate) fn search(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        let mut found = self.search_detailed(query, limit);
        self.check(&mut found, true);
        with_pockets(&self.workspace, query, limit, &mut found);
        found.into_iter().map(|(hit, _)| hit).collect()
    }

    /// [`Self::search`], with the knowledge fields of each hit.
    fn search_detailed(&self, query: &str, limit: usize) -> Vec<(SearchHit, Knowledge)> {
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = &mut *guard;
        // Isolation turned on or off while this process runs counts at once.
        if state.sources.isolation != isolation_of(&self.workspace, &self.links) {
            *state = State { sources: Sources::of(&self.workspace, &self.links), loaded: None };
        }
        let stamp = state.sources.stamp();
        if state.loaded.as_ref().is_none_or(|loaded| loaded.stamp != stamp) {
            state.loaded = Some(state.sources.load(stamp));
        }
        let Some(loaded) = state.loaded.as_ref() else { return Vec::new() };
        loaded
            .bm25
            .search_relevance(query, limit)
            .into_iter()
            .filter_map(|(id, relevance)| {
                let entry = &loaded.entries[id.parse::<usize>().ok()?];
                Some((hit(entry, relevance), entry.memory.knowledge.clone()))
            })
            .collect()
    }

    /// Every knowledge item that is searched (no sessions, linked workspace
    /// descriptions or other notes of a vault), in an order that does not
    /// depend on how folders are listed.
    pub(crate) fn items(&self) -> Vec<Entry> {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let stamp = state.sources.stamp();
        let loaded = state.sources.load(stamp);
        let mut items: Vec<Entry> =
            loaded.entries.iter().filter(|entry| entry.memory.knowledge.standing.is_some()).cloned().collect();
        items.sort_by_cached_key(chunk_id);
        state.loaded = Some(loaded);
        items
    }

    /// The knowledge of each of `entries` (from [`Self::items`]) with its
    /// evidence looked up and, for those of this workspace, what should be
    /// reviewed. Evidence is checked in the order given.
    pub(crate) fn assess(&self, entries: &[&Entry]) -> Vec<Knowledge> {
        let mut found: Vec<(SearchHit, Knowledge)> =
            entries.iter().map(|entry| (hit(entry, 0.0), entry.memory.knowledge.clone())).collect();
        self.check(&mut found, false);
        found.into_iter().map(|(_, knowledge)| knowledge).collect()
    }

    /// Looks up the evidence of `found`, each in the workspace its memory
    /// belongs to, and marks those of this workspace that should be reviewed.
    /// Only what was found is looked at. A `quick` check is for the memories of
    /// this workspace, without the index.
    fn check(&self, found: &mut [(SearchHit, Knowledge)], quick: bool) {
        let guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(loaded) = guard.loaded.as_ref() else { return };
        if found.is_empty() {
            return;
        }
        let mut budget = if quick { Budget::search() } else { Budget::default() };
        let entries: HashMap<String, &Entry> = loaded.entries.iter().map(|e| (chunk_id(e), e)).collect();
        let mut origins: BTreeMap<Option<&str>, Vec<(Scope, &mut Vec<Evidence>)>> = BTreeMap::new();
        for (hit, knowledge) in found.iter_mut() {
            let Some(entry) = entries.get(&hit.chunk_id).filter(|_| !knowledge.evidence.is_empty()) else { continue };
            if quick && !entry.mine {
                continue;
            }
            let items = origins.entry(entry.origin.as_deref()).or_default();
            items.push((entry.memory.scope, &mut knowledge.evidence));
        }
        for (origin, items) in origins {
            let known = loaded
                .entries
                .iter()
                .filter(|e| e.origin.as_deref() == origin && e.memory.knowledge.standing.is_some())
                .map(|e| (e.memory.scope, e.memory.id.clone()))
                .collect();
            let mut resolver = match origin {
                None if quick => Resolver::of(&self.workspace, known).without_index(),
                None => Resolver::of(&self.workspace, known),
                Some(name) => match self.links.iter().find(|(link, _)| link.name == name) {
                    Some((link, prefix)) => Resolver::linked(&self.workspace, link, prefix, known),
                    None => continue,
                },
            };
            resolver.resolve(items, &mut budget);
        }
        if !self.workspace.config().memory.enabled {
            return;
        }
        let assessor = Assessor::of(&self.workspace);
        for (hit_found, knowledge) in found {
            let Some(entry) = entries.get(&hit_found.chunk_id).filter(|entry| entry.mine) else { continue };
            let mut memory = entry.memory.clone();
            memory.knowledge = knowledge.clone();
            assessor.apply(&mut memory, quick);
            *knowledge = memory.knowledge.clone();
            let score = hit_found.score;
            *hit_found = hit(&Entry { memory, ..(*entry).clone() }, score);
        }
    }
}

impl Sources {
    /// Modification time and entry count of every folder.
    fn stamp(&self) -> Vec<(u64, u64)> {
        self.folders
            .iter()
            .map(|folder| {
                let modified = std::fs::metadata(&folder.dir)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
                let count = std::fs::read_dir(&folder.dir).map_or(0, |entries| entries.count() as u64);
                (modified, count)
            })
            .chain(self.vault.as_ref().map(Vault::stamp))
            .collect()
    }

    fn load(&self, stamp: Vec<(u64, u64)>) -> Loaded {
        let mut entries: Vec<Entry> = Vec::new();
        for folder in &self.folders {
            let within = folder.within.as_deref();
            for mut memory in load_dir(&folder.dir, folder.scope) {
                if within.is_some_and(|root| !is_within(&memory.path, root)) {
                    continue;
                }
                place(&mut memory, &folder.project);
                let file = memory.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let path = format!("{}/{file}", folder.shown_as.trim_end_matches('/'));
                let mine = folder.origin.is_none() && !self.visited;
                entries.push(Entry { memory, origin: folder.origin.clone(), path, mine });
            }
        }
        // References stay inside their workspace.
        let mut workspaces: BTreeMap<Option<String>, Vec<&mut Memory>> = BTreeMap::new();
        for entry in &mut entries {
            workspaces.entry(entry.origin.clone()).or_default().push(&mut entry.memory);
        }
        for (origin, mut memories) in workspaces {
            relate(&mut memories);
            if origin.is_some() || self.visited {
                memories.into_iter().for_each(|memory| memory.knowledge.visiting());
            }
        }
        // The other notes of a vault are not items: they keep what they state.
        if let Some(vault) = &self.vault {
            entries.extend(vault.load().into_iter().map(|(memory, relative)| {
                let path = format!("{}/{relative}", vault.shown_as());
                Entry { memory, origin: None, path, mine: false }
            }));
        }
        entries.extend(self.links.iter().cloned());
        entries.sort_by(|a, b| b.memory.updated.cmp(&a.memory.updated));
        let mut bm25 = Bm25Index::default();
        for (i, entry) in entries.iter().enumerate() {
            let memory = &entry.memory;
            let text =
                format!("{}\n{}\n{}\n{}", memory.title, memory.tags.join(" "), memory.kind.as_str(), memory.body);
            bm25.add(&i.to_string(), &entry.path, &text);
        }
        Loaded { stamp, entries, bm25 }
    }
}

/// A memory as a search hit (`kind: "memory"`, the title as symbol).
pub(crate) fn hit(entry: &Entry, score: f32) -> SearchHit {
    let memory = &entry.memory;
    let cautions = memory.knowledge.cautions().join(", ");
    let mut content = format!("# {}\n\n{}", one_line(&memory.title), memory.body);
    if !cautions.is_empty() {
        content = format!("[brok: {cautions}]\n{content}");
    }
    if content.chars().count() > MAX_HIT_CHARS {
        content = content.chars().take(MAX_HIT_CHARS).collect::<String>() + "\n…";
    }
    let partition = match &entry.origin {
        Some(name) => format!("@{name}/memory"),
        None => "memory".into(),
    };
    let mut signature = format!("{} · {}", memory.kind.as_str(), memory.scope.as_str());
    if !memory.updated.is_empty() {
        signature.push_str(&format!(" · {}", one_line(memory.updated.get(..10).unwrap_or(&memory.updated))));
    }
    if !cautions.is_empty() {
        signature.push_str(&format!(" · {cautions}"));
    }
    SearchHit {
        chunk_id: chunk_id(entry),
        partition,
        path: entry.path.clone(),
        language: "markdown".into(),
        kind: "memory".into(),
        symbol: Some(memory.title.clone()),
        signature: Some(signature),
        start_line: 1,
        end_line: u32::try_from(content.lines().count()).unwrap_or(u32::MAX).max(1),
        score,
        content,
    }
}

/// The id of the hit of a memory.
fn chunk_id(entry: &Entry) -> String {
    let memory = &entry.memory;
    format!("memory:{}:{}:{}", entry.origin.as_deref().unwrap_or(""), memory.scope.as_str(), memory.id)
}

/// A title that cannot start lines of its own in the text of a hit.
fn one_line(text: &str) -> String {
    text.replace(char::is_control, " ")
}

/// Searches the memories of `workspace` and of its linked workspaces,
/// without opening the index (`brok memory search`).
pub fn search_memories(workspace: &Workspace, query: &str, limit: usize) -> Vec<SearchHit> {
    MemorySearch::new(workspace, &shown_links(workspace)).search(query, limit)
}

/// [`search_memories`], with the knowledge fields (standing, status, ...) of
/// each hit, which [`SearchHit`] does not carry. Its evidence is looked up.
pub fn search_memories_detailed(workspace: &Workspace, query: &str, limit: usize) -> Vec<(SearchHit, Knowledge)> {
    let search = MemorySearch::new(workspace, &shown_links(workspace));
    let mut found = search.search_detailed(query, limit);
    search.check(&mut found, false);
    with_pockets(workspace, query, limit, &mut found);
    found
}

/// Adds the items of installed pockets that match `query` to the places `found` leaves within `limit`, after it and
/// never scored above it: a pocket item never outranks a memory (ADR 0045).
fn with_pockets(workspace: &Workspace, query: &str, limit: usize, found: &mut Vec<(SearchHit, Knowledge)>) {
    let ceiling = found.iter().map(|(hit, _)| hit.score).fold(1.0_f32, f32::min);
    let more = crate::pockets::search(workspace, query, limit.saturating_sub(found.len()), ceiling);
    found.extend(more);
}

/// The memory hits of a search of `workspace`, checked: each one that should be
/// reviewed says so in its signature and content, and the evidence of those that
/// have some is returned by [`SearchHit::chunk_id`]. [`SearchHit`] does not
/// carry it, and the search may have run in another process.
pub fn check_memory_hits(workspace: &Workspace, hits: &mut [SearchHit]) -> HashMap<String, Vec<Evidence>> {
    let wanted: HashSet<&str> = hits.iter().filter(|h| h.kind == "memory").map(|h| h.chunk_id.as_str()).collect();
    if wanted.is_empty() {
        return HashMap::new();
    }
    let search = MemorySearch::new(workspace, &shown_links(workspace));
    let mut found: Vec<(SearchHit, Knowledge)> = {
        let mut state = search.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // A whole vault is read again only for a hit that is not a memory file.
        let vault = state.sources.vault.take();
        let mut loaded = state.sources.load(Vec::new());
        let ids: HashSet<String> = loaded.entries.iter().map(chunk_id).collect();
        if vault.is_some() && !wanted.iter().all(|id| ids.contains(*id)) {
            state.sources.vault = vault;
            loaded = state.sources.load(Vec::new());
        }
        let found = loaded
            .entries
            .iter()
            .filter(|e| wanted.contains(chunk_id(e).as_str()))
            .map(|e| (hit(e, 0.0), e.memory.knowledge.clone()))
            .collect();
        state.loaded = Some(loaded);
        found
    };
    search.check(&mut found, false);
    let mut evidence = HashMap::new();
    for (checked, knowledge) in found {
        for hit in hits.iter_mut().filter(|hit| hit.chunk_id == checked.chunk_id) {
            hit.signature.clone_from(&checked.signature);
            hit.content.clone_from(&checked.content);
            hit.end_line = checked.end_line;
        }
        if !knowledge.evidence.is_empty() {
            evidence.insert(checked.chunk_id, knowledge.evidence);
        }
    }
    evidence
}

pub(crate) fn shown_links(workspace: &Workspace) -> Vec<(Link, String)> {
    Link::all(workspace).into_iter().map(|link| (link.clone(), crate::links::prefix(&link, workspace))).collect()
}
