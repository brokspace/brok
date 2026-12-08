//! The evidence of memories (ADR 0027): whether what each reference names is
//! still there, and the fingerprint it gets when it is written.
//!
//! Evidence comes with a clone and from agents, so it is untrusted. A path is
//! looked up only inside the root of the workspace its memory belongs to (a
//! linked workspace's own, for its memories): no `..`, no link that leads out,
//! nothing under `.git` or `.brokspace`, and a credential file is never read.
//! A commit is a hash and nothing else. The work of one call is bounded
//! ([`Budget`]), and nothing is stored or removed.
//!
//! The working tree answers. The index only says where else to look, for a
//! renamed file (the same content) or a symbol that moved, so without one
//! those read as `unresolved`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use brok_core::fsutil::is_credential_file;
use brok_core::knowledge::{
    Evidence, EvidenceState, MAX_EVIDENCE, Resolution, Within, is_commit_hash, lines_of, locate_within,
    normalize_evidence, parse_reference,
};
use brok_core::memory::Scope;
use brok_core::review::definition_name;
use brok_core::workspace::dunce_canonicalize;
use brok_core::{Link, MemoryDirs, Workspace, git};
use sha2::{Digest, Sha256};

use crate::bm25::Bm25Index;
use crate::chunk::{Chunk, ChunkOptions, chunk_file};
use crate::partition_index::{FileRecord, indexed};

/// Fingerprint of a whole file, with `\r\n` read as `\n`.
const FILE_HASH: &str = "sha256";
/// Fingerprint of a definition as the syntax-aware chunker cuts it.
const DEFINITION_HASH: &str = "def-sha256";
/// Files read as a possible new place of one reference.
const MAX_CANDIDATES: usize = 25;
/// Chunk ids looked at for one symbol and partition.
const MAX_POSTINGS: usize = 500;

/// What one call may spend, so that many or large references cost no more.
pub(crate) struct Budget {
    references: usize,
    bytes: u64,
    /// References left unchecked because nothing was left to spend.
    pub(crate) skipped: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self { references: 200, bytes: 32 * 1024 * 1024, skipped: 0 }
    }
}

impl Budget {
    /// For the marks of one search, which must stay quick.
    pub(crate) fn search() -> Self {
        Self { references: 64, bytes: 8 * 1024 * 1024, skipped: 0 }
    }

    /// For a review of every memory, which a person asks for.
    pub(crate) fn review() -> Self {
        Self { references: 5_000, bytes: 256 * 1024 * 1024, skipped: 0 }
    }
}

/// A definition of a file.
struct Definition {
    name: String,
    parent: Option<String>,
    start: u32,
    end: u32,
    /// `None` when only a pattern found it.
    hash: Option<String>,
}

/// What a path of the workspace leads to.
enum Located {
    File { real: PathBuf, credential: bool },
    Missing,
    Refused(&'static str),
}

/// One partition of the index: its files and its terms.
struct Part {
    files: BTreeMap<String, FileRecord>,
    terms: Bm25Index,
}

/// Looks up evidence in one workspace.
pub(crate) struct Resolver {
    /// The boundary, with links followed. `None` when it is not there.
    root: Option<PathBuf>,
    databases: Option<PathBuf>,
    max_file_bytes: u64,
    /// Put before the paths found (a linked workspace).
    prefix: String,
    /// Whether commits are looked up.
    git: bool,
    /// The memories its `memory:` references can name.
    memories: BTreeSet<(Scope, String)>,
    commits: HashMap<String, bool>,
    /// Those of them that are not in the history of the current branch.
    off_branch: HashSet<String>,
    /// Git cannot say what is in the history (a shallow clone, no commit yet).
    history_unknown: bool,
    index: Option<Rc<Vec<Part>>>,
    definitions: HashMap<String, Rc<Vec<Definition>>>,
}

impl Resolver {
    /// For the memories of `workspace`.
    pub(crate) fn of(workspace: &Workspace, memories: BTreeSet<(Scope, String)>) -> Self {
        let root = dunce_canonicalize(workspace.root()).ok();
        Self {
            root,
            databases: Some(workspace.paths().databases.clone()),
            max_file_bytes: workspace.config().index.max_file_kb.saturating_mul(1024),
            prefix: String::new(),
            git: true,
            memories,
            commits: HashMap::new(),
            off_branch: HashSet::new(),
            history_unknown: false,
            index: None,
            definitions: HashMap::new(),
        }
    }

    /// For the memories of `link`: they are looked up in its sources only.
    pub(crate) fn linked(parent: &Workspace, link: &Link, prefix: &str, memories: BTreeSet<(Scope, String)>) -> Self {
        let root = dunce_canonicalize(&link.root).ok();
        // A repository that merely encloses the folder is not the link's.
        let git = root.as_deref().is_some_and(|root| git::work_tree(root) == Some(root));
        let databases = link.workspace(parent.config()).ok().map(|w| w.paths().databases.clone());
        Self { root, databases, prefix: prefix.to_owned(), git, ..Self::of(parent, memories) }
    }

    /// Without the index: nothing is looked for elsewhere, and nothing large
    /// is loaded.
    pub(crate) fn without_index(mut self) -> Self {
        self.databases = None;
        self
    }

    /// Fills the resolution of the evidence of each memory.
    pub(crate) fn resolve(&mut self, items: Vec<(Scope, &mut Vec<Evidence>)>, budget: &mut Budget) {
        self.look_up_commits(&items, budget.references);
        for (scope, evidence) in items {
            for (n, link) in evidence.iter_mut().enumerate() {
                if n >= MAX_EVIDENCE || budget.references == 0 {
                    link.resolution = said("not checked: too many references");
                    budget.skipped += 1;
                    continue;
                }
                budget.references -= 1;
                link.resolution = self.one(scope, link, budget);
            }
        }
    }

    /// Asks git once about every commit named.
    fn look_up_commits(&mut self, items: &[(Scope, &mut Vec<Evidence>)], most: usize) {
        let hashes: BTreeSet<&str> = items
            .iter()
            .flat_map(|(_, evidence)| evidence.iter().take(MAX_EVIDENCE))
            .filter(|link| link.kind == "commit" && is_commit_hash(&link.target))
            .map(|link| link.target.as_str())
            .take(most)
            .collect();
        let hashes: Vec<&str> = hashes.into_iter().collect();
        let Some(root) = self.root.as_deref().filter(|_| self.git && !hashes.is_empty()) else { return };
        if let Some(known) = git::commits_known(root, &hashes) {
            self.commits = hashes.iter().map(|hash| (*hash).to_owned()).zip(known).collect();
        } else {
            return;
        }
        match git::commits_off_branch(root, &hashes) {
            Some(off) => {
                let off = hashes.iter().zip(off).filter(|(_, off)| *off == Some(true));
                self.off_branch = off.map(|(hash, _)| (*hash).to_owned()).collect();
            }
            None => self.history_unknown = true,
        }
    }

    fn one(&mut self, scope: Scope, link: &Evidence, budget: &mut Budget) -> Resolution {
        let fingerprint = link.fingerprint.as_deref().and_then(|f| f.split_once(':'));
        let (path, fragment) = link.parts();
        match link.kind.as_str() {
            "file" => self.file(path.unwrap_or_default(), fragment.and_then(lines_of), fingerprint, budget),
            "doc" => self.doc(path.unwrap_or_default(), fragment, fingerprint, budget),
            "test" => match fragment {
                Some(name) => self.test(path.unwrap_or_default(), name, fingerprint, budget),
                None => self.file(path.unwrap_or_default(), None, fingerprint, budget),
            },
            "symbol" => self.symbol(path, fragment.unwrap_or_default(), fingerprint, budget),
            "commit" if !is_commit_hash(&link.target) => unresolved("a commit is named by its hash"),
            "commit" => match self.commits.get(&link.target) {
                Some(true) => {
                    let off_branch = self.off_branch.contains(&link.target);
                    Resolution {
                        state: Some(EvidenceState::Resolved),
                        detail: off_branch.then(|| "not on the current branch".to_owned()),
                        off_branch,
                        ..Resolution::default()
                    }
                }
                Some(false) => Resolution { unknown: self.history_unknown, ..unresolved("no such commit here") },
                None => Resolution { unknown: true, ..unresolved("no git repository to look in") },
            },
            "memory" => self.memory(scope, &link.target),
            _ => Resolution::default(),
        }
    }

    fn memory(&self, scope: Scope, target: &str) -> Resolution {
        let Some((named, id)) = parse_reference(target) else { return unresolved("not `<id>` or `<scope>:<id>`") };
        let wanted = named.unwrap_or(scope);
        let allowed = |other: Scope| scope != Scope::Shared || other == Scope::Shared;
        if !allowed(wanted) {
            return unresolved("a shared memory refers only to shared memories");
        }
        if self.memories.contains(&(wanted, id.to_owned())) {
            return Resolution { state: Some(EvidenceState::Resolved), ..Resolution::default() };
        }
        let elsewhere = self.memories.iter().find(|(other, found)| found == id && allowed(*other));
        match elsewhere {
            Some((other, _)) => Resolution {
                state: Some(EvidenceState::Moved),
                detail: Some(format!("now a {} memory", other.as_str())),
                ..Resolution::default()
            },
            None => unresolved("no such memory"),
        }
    }

    fn file(
        &mut self,
        path: &str,
        lines: Option<(u32, u32)>,
        fingerprint: Option<(&str, &str)>,
        budget: &mut Budget,
    ) -> Resolution {
        match self.locate(path) {
            Located::Refused(why) => unresolved(why),
            Located::Missing => self.renamed(path, lines, fingerprint, budget),
            Located::File { credential: true, .. } => Resolution {
                detail: Some("a credential file: brok does not read it".into()),
                ..self.at(EvidenceState::Resolved, path, None)
            },
            Located::File { real, .. } => match self.read(&real, budget) {
                Err(why) => Resolution { detail: Some(why.into()), ..self.at(EvidenceState::Resolved, path, lines) },
                Ok(bytes) => {
                    let count = u32::try_from(String::from_utf8_lossy(&bytes).lines().count()).unwrap_or(u32::MAX);
                    if lines.is_some_and(|(_, end)| end > count) {
                        return unresolved(&format!("the file has {count} lines"));
                    }
                    let wanted = fingerprint.filter(|f| f.0 == FILE_HASH).map(|f| f.1);
                    let now = wanted.map(|_| hash(&bytes));
                    compared(self.at(EvidenceState::Resolved, path, lines), wanted, now.as_deref())
                }
            },
        }
    }

    /// A file that is not at `path`: one of the index with the same content.
    fn renamed(
        &mut self,
        path: &str,
        lines: Option<(u32, u32)>,
        fingerprint: Option<(&str, &str)>,
        budget: &mut Budget,
    ) -> Resolution {
        let Some((FILE_HASH, wanted)) = fingerprint else { return unresolved("no such file") };
        let wanted = wanted.to_ascii_lowercase();
        // Every empty file has the same content.
        if wanted == hash(b"") {
            return unresolved("no such file");
        }
        let index = self.index();
        if index.is_empty() {
            return unresolved("no such file, and no index to look for a rename in: run `brok index`");
        }
        let files = || index.iter().flat_map(|part| part.files.iter());
        let name = path.rsplit('/').next().unwrap_or(path);
        // The index hashes the bytes: a file of the same name may differ in line ends only.
        let same = files().filter(|(_, record)| record.hash == wanted);
        let named = files().filter(|(other, record)| record.hash != wanted && other.rsplit('/').next() == Some(name));
        let candidates: Vec<&String> =
            same.chain(named).map(|(other, _)| other).filter(|other| *other != path).take(MAX_CANDIDATES).collect();
        for other in candidates {
            let Located::File { real, credential: false } = self.locate(other) else { continue };
            if self.read(&real, budget).is_ok_and(|bytes| hash(&bytes) == wanted) {
                return self.at(EvidenceState::Moved, other, lines);
            }
        }
        unresolved("no such file")
    }

    fn doc(
        &mut self,
        path: &str,
        heading: Option<&str>,
        fingerprint: Option<(&str, &str)>,
        budget: &mut Budget,
    ) -> Resolution {
        let found = self.file(path, None, fingerprint, budget);
        let (Some(heading), Some(EvidenceState::Resolved | EvidenceState::Moved)) = (heading, found.state) else {
            return found;
        };
        let current = found.path.as_deref().and_then(|p| p.strip_prefix(&self.prefix)).unwrap_or(path).to_owned();
        let Located::File { real, credential: false } = self.locate(&current) else { return found };
        let Ok(bytes) = self.read(&real, budget) else { return found };
        match heading_line(&String::from_utf8_lossy(&bytes), heading) {
            Some(line) => Resolution { start_line: Some(line), end_line: Some(line), ..found },
            None => unresolved("the document has no such heading"),
        }
    }

    fn test(&mut self, path: &str, name: &str, fingerprint: Option<(&str, &str)>, budget: &mut Budget) -> Resolution {
        let file = self.file(path, None, fingerprint, budget);
        if file.state == Some(EvidenceState::Resolved) {
            let Located::File { real, credential: false } = self.locate(path) else { return file };
            if self.definitions_of(path, &real, budget).is_none() {
                return file;
            }
            if let Some(found) = self.definition_in(path, name, None, budget) {
                return Resolution { changed: file.changed, found: file.found, ..found };
            }
            // Many test frameworks name a test with a string.
            let Ok(bytes) = self.read(&real, budget) else { return file };
            let text = String::from_utf8_lossy(&bytes);
            if let Some(at) = text.lines().position(|line| line.contains(name)) {
                let line = u32::try_from(at + 1).unwrap_or(u32::MAX);
                return Resolution {
                    changed: file.changed,
                    found: file.found,
                    ..self.at(EvidenceState::Resolved, path, Some((line, line)))
                };
            }
        } else if file.state == Some(EvidenceState::Moved) {
            return file;
        }
        self.moved_definition(path, name, None, budget)
    }

    fn symbol(
        &mut self,
        path: Option<&str>,
        name: &str,
        fingerprint: Option<(&str, &str)>,
        budget: &mut Budget,
    ) -> Resolution {
        let fingerprint = fingerprint.filter(|f| f.0 == DEFINITION_HASH).map(|f| f.1);
        if let Some(path) = path {
            let mut unread = false;
            match self.locate(path) {
                Located::Refused(why) => return unresolved(why),
                Located::File { credential: true, .. } => {
                    return Resolution { unknown: true, ..unresolved("a credential file: brok does not read it") };
                }
                Located::File { real, .. } => {
                    if let Some(found) = self.definition_in(path, name, fingerprint, budget) {
                        return found;
                    }
                    unread = self.definitions_of(path, &real, budget).is_none();
                }
                Located::Missing => {}
            }
            let found = self.moved_definition(path, name, fingerprint, budget);
            let unknown = unread && found.state == Some(EvidenceState::Unresolved);
            return Resolution { unknown, ..found };
        }
        let (found, why, looked) = self.elsewhere(name, None, budget);
        let Some(best) = pick(&found, fingerprint).or_else(|| found.first()) else {
            return Resolution { unknown: !looked, ..unresolved(why) };
        };
        let detail = (found.len() > 1).then(|| format!("{} definitions have this name", found.len()));
        let at = Resolution { detail, ..self.at(EvidenceState::Resolved, &best.0, Some(best.2)) };
        compared(at, fingerprint, best.1.as_deref())
    }

    /// The definition `name` of the file at `path`.
    fn definition_in(
        &mut self,
        path: &str,
        name: &str,
        fingerprint: Option<&str>,
        budget: &mut Budget,
    ) -> Option<Resolution> {
        let Located::File { real, credential: false } = self.locate(path) else { return None };
        let definitions = self.definitions_of(path, &real, budget)?;
        let found: Vec<Place> = matching(&definitions, path, name)
            .into_iter()
            .map(|d| (path.to_owned(), d.hash.clone(), (d.start, d.end)))
            .collect();
        let best = pick(&found, fingerprint).or_else(|| found.first())?;
        Some(compared(self.at(EvidenceState::Resolved, path, Some(best.2)), fingerprint, best.1.as_deref()))
    }

    /// A definition that is not in `path` any more.
    fn moved_definition(
        &mut self,
        path: &str,
        name: &str,
        fingerprint: Option<&str>,
        budget: &mut Budget,
    ) -> Resolution {
        let (found, why, _) = self.elsewhere(name, Some(path), budget);
        let best = pick(&found, fingerprint).or(match found.as_slice() {
            [only] => Some(only),
            _ => None,
        });
        match best {
            Some(best) => {
                compared(self.at(EvidenceState::Moved, &best.0, Some(best.2)), fingerprint, best.1.as_deref())
            }
            None if found.is_empty() => unresolved(why),
            None => unresolved(&format!("{} other definitions have this name", found.len())),
        }
    }

    /// The definitions named `name` in the files the index says mention it,
    /// what to say when there is none, and whether all of those were read.
    fn elsewhere(&mut self, name: &str, not: Option<&str>, budget: &mut Budget) -> (Vec<Place>, &'static str, bool) {
        let index = self.index();
        if index.is_empty() {
            return (Vec::new(), "not found, and no index to look elsewhere in: run `brok index`", false);
        }
        let Some(term) = Bm25Index::term_of(leaf(name).0) else {
            return (Vec::new(), "not found, and the name cannot be looked up elsewhere: give its file", false);
        };
        let paths: BTreeSet<String> = index
            .iter()
            .flat_map(|part| part.terms.with_term(&term, MAX_POSTINGS).0)
            .map(|(_, path)| path)
            .filter(|path| not != Some(path.as_str()))
            .collect();
        let mut found = Vec::new();
        let mut looked = paths.len() <= MAX_CANDIDATES;
        for path in paths.into_iter().take(MAX_CANDIDATES) {
            let Located::File { real, credential: false } = self.locate(&path) else { continue };
            let Some(definitions) = self.definitions_of(&path, &real, budget) else {
                looked = false;
                continue;
            };
            found.extend(
                matching(&definitions, &path, name)
                    .into_iter()
                    .map(|d| (path.clone(), d.hash.clone(), (d.start, d.end))),
            );
        }
        (found, "no definition of that name was found", looked)
    }

    fn definitions_of(&mut self, path: &str, real: &Path, budget: &mut Budget) -> Option<Rc<Vec<Definition>>> {
        if let Some(known) = self.definitions.get(path) {
            return Some(known.clone());
        }
        let bytes = self.read(real, budget).ok()?;
        let text = String::from_utf8(lf(&bytes)).ok().filter(|text| !text.contains('\0'))?;
        let found = Rc::new(definitions(path, &text));
        self.definitions.insert(path.to_owned(), found.clone());
        Some(found)
    }

    fn at(&self, state: EvidenceState, path: &str, lines: Option<(u32, u32)>) -> Resolution {
        Resolution {
            state: Some(state),
            path: Some(format!("{}{path}", self.prefix)),
            start_line: lines.map(|l| l.0),
            end_line: lines.map(|l| l.1),
            ..Resolution::default()
        }
    }

    /// The file at `path`, inside the root only ([`locate_within`]).
    fn locate(&self, path: &str) -> Located {
        let Some(root) = self.root.as_deref() else { return Located::Missing };
        match locate_within(root, path) {
            Within::Missing => Located::Missing,
            Within::Refused(why) => Located::Refused(why),
            Within::There(real, _) if !real.is_file() => Located::Refused("not a file"),
            Within::There(real, real_name) => {
                let credential = is_credential_file(path) || is_credential_file(&real_name);
                Located::File { real, credential }
            }
        }
    }

    /// The content of a file, with `\r\n` as `\n`.
    fn read(&self, real: &Path, budget: &mut Budget) -> Result<Vec<u8>, &'static str> {
        let max = self.max_file_bytes.min(budget.bytes);
        let mut bytes = Vec::new();
        std::fs::File::open(real)
            .and_then(|file| file.take(max.saturating_add(1)).read_to_end(&mut bytes))
            .map_err(|_| "the file cannot be read")?;
        let read = bytes.len() as u64;
        if read > max {
            return Err("too large to compare");
        }
        budget.bytes -= read;
        Ok(lf(&bytes))
    }

    /// The index, read once. Empty when there is none.
    fn index(&mut self) -> Rc<Vec<Part>> {
        if let Some(index) = &self.index {
            return index.clone();
        }
        let mut dirs = Vec::new();
        if let Some(databases) = &self.databases {
            dirs.push(databases.join("cold"));
            if let Ok(entries) = std::fs::read_dir(databases.join("hot")) {
                dirs.extend(entries.filter_map(Result::ok).map(|entry| entry.path()));
            }
        }
        dirs.sort();
        let parts: Vec<Part> =
            dirs.iter().filter_map(|dir| indexed(dir)).map(|(files, terms)| Part { files, terms }).collect();
        let parts = Rc::new(parts);
        self.index = Some(parts.clone());
        parts
    }
}

/// A definition found: path, hash and lines.
type Place = (String, Option<String>, (u32, u32));

/// The one whose content is what was fingerprinted.
fn pick<'p>(found: &'p [Place], fingerprint: Option<&str>) -> Option<&'p Place> {
    let wanted = fingerprint?;
    found.iter().find(|place| place.1.as_deref().is_some_and(|hash| hash.eq_ignore_ascii_case(wanted)))
}

fn changed(fingerprint: Option<&str>, now: Option<&str>) -> Option<bool> {
    Some(!fingerprint?.eq_ignore_ascii_case(now?))
}

/// `found`, saying whether what is there differs from what was fingerprinted.
fn compared(mut found: Resolution, wanted: Option<&str>, now: Option<&str>) -> Resolution {
    found.changed = changed(wanted, now);
    found.found = now.filter(|_| found.changed == Some(true)).map(str::to_owned);
    found
}

fn unresolved(why: &str) -> Resolution {
    Resolution { state: Some(EvidenceState::Unresolved), detail: Some(why.to_owned()), ..Resolution::default() }
}

fn said(detail: &str) -> Resolution {
    Resolution { detail: Some(detail.to_owned()), ..Resolution::default() }
}

fn lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for (i, &byte) in bytes.iter().enumerate() {
        if byte != b'\r' || bytes.get(i + 1) != Some(&b'\n') {
            out.push(byte);
        }
    }
    out
}

fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// The line of the Markdown heading `wanted`, given as its text or as its
/// anchor (`my-heading`).
fn heading_line(text: &str, wanted: &str) -> Option<u32> {
    let slug = |title: &str| -> String {
        title
            .to_lowercase()
            .chars()
            .filter_map(|c| match c {
                ' ' | '-' => Some('-'),
                c if c.is_alphanumeric() || c == '_' => Some(c),
                _ => None,
            })
            .collect()
    };
    let wanted = wanted.trim().to_lowercase();
    let mut fenced = false;
    for (i, line) in text.lines().enumerate() {
        let line = line.trim_start();
        if line.starts_with("```") || line.starts_with("~~~") {
            fenced = !fenced;
        } else if !fenced && line.starts_with('#') {
            let title = line.trim_start_matches('#').trim();
            if title.to_lowercase() == wanted || slug(title) == wanted {
                return u32::try_from(i + 1).ok();
            }
        }
    }
    None
}

/// `Type::name` or `Type.name` as the name and what encloses it.
fn leaf(name: &str) -> (&str, Option<&str>) {
    let cut = name.rfind("::").map(|i| (i, 2)).or_else(|| name.rfind('.').map(|i| (i, 1)));
    match cut {
        Some((at, width)) if at + width < name.len() && at > 0 => {
            let parent = &name[..at];
            let parent = parent.rsplit(['.', ':']).next().unwrap_or(parent);
            (&name[at + width..], Some(parent))
        }
        _ => (name, None),
    }
}

/// The definitions `name` names. A qualified name also matches by what
/// encloses it, or by the name of the file.
fn matching<'d>(definitions: &'d [Definition], path: &str, name: &str) -> Vec<&'d Definition> {
    let whole: Vec<&Definition> = definitions.iter().filter(|d| d.name == name).collect();
    let (short, Some(parent)) = leaf(name) else { return whole };
    if !whole.is_empty() {
        return whole;
    }
    let file = path.rsplit('/').next().and_then(|file| file.split('.').next());
    definitions
        .iter()
        .filter(|d| d.name == short)
        .filter(|d| {
            let encloses = d
                .parent
                .as_deref()
                .is_some_and(|p| p.split("::").chain(p.split(" for ")).any(|segment| segment == parent));
            // A pattern says nothing of what encloses a definition.
            encloses || file == Some(parent) || d.hash.is_none()
        })
        .collect()
}

/// Every definition of a file, whatever its size, from the chunker. Where it
/// finds no names (a build without syntax-aware chunking), lines that look
/// like definitions stand in.
fn definitions(path: &str, text: &str) -> Vec<Definition> {
    let mut found: Vec<Definition> = Vec::new();
    // A set, not a scan: a file can hold tens of thousands of definitions.
    let mut seen: HashSet<(String, Option<String>, u32)> = HashSet::new();
    // Whole definitions first, then those a container holds.
    for max_lines in [usize::MAX, 1] {
        let mut merged: Vec<Chunk> = Vec::new();
        for chunk in chunk_file(path, text, "", ChunkOptions { max_lines }) {
            if let Some(last) = merged.last_mut()
                && (&last.symbol, &last.parent, last.kind) == (&chunk.symbol, &chunk.parent, chunk.kind)
                && text.get(last.end_byte as usize..chunk.start_byte as usize).is_some_and(|gap| gap.trim().is_empty())
            {
                last.end_byte = chunk.end_byte;
                last.end_line = chunk.end_line;
                continue;
            }
            merged.push(chunk);
        }
        for chunk in merged {
            let Some(name) = chunk.symbol else { continue };
            if !seen.insert((name.clone(), chunk.parent.clone(), chunk.start_line)) {
                continue;
            }
            let content = text.get(chunk.start_byte as usize..chunk.end_byte as usize).unwrap_or_default();
            let hash = Some(hash(content.trim().as_bytes()));
            found.push(Definition { name, parent: chunk.parent, start: chunk.start_line, end: chunk.end_line, hash });
        }
    }
    let named: BTreeSet<String> = found.iter().map(|d| d.name.clone()).collect();
    for (i, line) in text.lines().enumerate() {
        let Some(name) = definition_name(line).filter(|name| !named.contains(*name)) else { continue };
        let at = u32::try_from(i + 1).unwrap_or(u32::MAX);
        found.push(Definition { name: name.to_owned(), parent: None, start: at, end: at, hash: None });
    }
    found
}

/// The memories `dirs` holds that a `memory:` reference can name.
pub(crate) fn known(dirs: &MemoryDirs) -> BTreeSet<(Scope, String)> {
    dirs.list().into_iter().filter(|m| m.knowledge.standing.is_some()).map(|m| (m.scope, m.id)).collect()
}

/// Evidence about to be written in `scope` of `workspace`, in the form brok
/// writes, each with the fingerprint of what it names now. A symbol named
/// alone is pinned to the file that defines it when only one does. Fails on
/// what is not evidence or leads outside the workspace; what is not found is
/// kept as given.
pub fn prepare_evidence(workspace: &Workspace, scope: Scope, entries: &[String]) -> Result<Vec<String>, String> {
    if entries.len() > MAX_EVIDENCE {
        return Err(format!("a memory holds at most {MAX_EVIDENCE} pieces of evidence"));
    }
    let mut resolver = Resolver::of(workspace, BTreeSet::new());
    let mut budget = Budget::default();
    entries.iter().map(|entry| resolver.prepare(scope, entry, &mut budget)).collect()
}

impl Resolver {
    fn prepare(&mut self, scope: Scope, entry: &str, budget: &mut Budget) -> Result<String, String> {
        let normal = normalize_evidence(entry)?;
        let (reference, mut fingerprint) = match normal.split_once(" @") {
            Some((reference, fingerprint)) => (reference.to_owned(), Some(fingerprint.to_owned())),
            None => (normal.clone(), None),
        };
        let Some((kind, target)) = reference.split_once(':') else { return Ok(normal) };
        let (kind, mut target) = (kind.to_owned(), target.to_owned());
        let link = Evidence {
            kind: kind.clone(),
            target: target.clone(),
            fingerprint: None,
            resolution: Resolution::default(),
        };
        let (path, fragment) = link.parts();
        if let Some(path) = path
            && let Located::Refused(why) = self.locate(path)
        {
            return Err(format!("evidence `{reference}` is not usable: {why}"));
        }
        if fingerprint.is_none() {
            match (kind.as_str(), path, fragment) {
                ("file" | "doc" | "test", Some(path), _) => {
                    if let Some(bytes) = self.fingerprinted(scope, path, budget) {
                        fingerprint = Some(format!("{FILE_HASH}:{}", hash(&bytes)));
                    }
                }
                ("symbol", path, Some(name)) => {
                    let found = match path {
                        Some(path) => match self.locate(path) {
                            Located::File { real, credential: false } => self
                                .definitions_of(path, &real, budget)
                                .and_then(|all| matching(&all, path, name).first().map(|d| d.hash.clone()))
                                .map(|hash| (path.to_owned(), hash)),
                            _ => None,
                        },
                        None => match self.elsewhere(name, None, budget).0.as_slice() {
                            [(path, hash, _)] => Some((path.clone(), hash.clone())),
                            _ => None,
                        },
                    };
                    if let Some((path, hash)) = found {
                        target = format!("{path}#{name}");
                        let shown = self.fingerprinted(scope, &path, budget).is_some();
                        fingerprint = hash.filter(|_| shown).map(|hash| format!("{DEFINITION_HASH}:{hash}"));
                    }
                }
                _ => {}
            }
        }
        let fingerprint = fingerprint.map(|f| format!(" @{f}")).unwrap_or_default();
        Ok(format!("{kind}:{target}{fingerprint}"))
    }

    /// `<type>:<target>` with the fingerprint found when `link` was read, to
    /// write in `scope` in place of the one that no longer matches. Without it
    /// where a fingerprint may not be written.
    pub(crate) fn renewed(&mut self, scope: Scope, link: &Evidence, budget: &mut Budget) -> Option<String> {
        if link.resolution.state != Some(EvidenceState::Resolved) {
            return None;
        }
        let (algorithm, _) = link.fingerprint.as_deref()?.split_once(':')?;
        let found = link.resolution.found.as_deref()?;
        let path = link.parts().0.or(link.resolution.path.as_deref())?;
        let written = self.fingerprinted(scope, path, budget).is_some();
        let fingerprint = if written { format!(" @{algorithm}:{found}") } else { String::new() };
        Some(format!("{}{fingerprint}", link.reference()))
    }

    /// The content of the file at `path`, when a fingerprint of it may be
    /// written. A committed one says nothing of a file git ignores.
    fn fingerprinted(&mut self, scope: Scope, path: &str, budget: &mut Budget) -> Option<Vec<u8>> {
        let Located::File { real, credential: false } = self.locate(path) else { return None };
        let ignored = scope == Scope::Shared
            && self.root.as_deref().and_then(git::work_tree).is_some()
            && !git::would_commit(&real);
        if ignored {
            return None;
        }
        self.read(&real, budget).ok()
    }
}
