//! The decision explorer (`brok memory decisions`, `brok_decisions`): the
//! `decision` memories of a workspace and its architecture decision records
//! ([`brok_core::adr`]), as one list. Nothing is stored: it is read from the
//! files each time.
//!
//! A decision is named `<scope>:<id>`, where the scope of a record is `adr`.
//! It can be followed to what it is about (its evidence) and from there to the
//! decisions linked to the same thing, and the other way round: what decisions
//! are about a file, a symbol or a commit.
//!
//! Only this workspace is read: not its linked workspaces or members. What a
//! file of the repository names in another scope is not linked back, so it
//! cannot attach itself to your own decisions.

use std::collections::BTreeMap;
use std::path::PathBuf;

use brok_core::adr::{self, Adr};
use brok_core::knowledge::{Evidence, Standing, Status, normalize_evidence, parse_reference};
use brok_core::memory::{Kind, Memory, Scope};
use brok_core::signals::Signal;
use brok_core::{MemoryDirs, Workspace};
use serde::Serialize;

use crate::bm25::Bm25Index;
use crate::evidence::{Budget, Resolver, known};
use crate::signals::Assessor;

/// Most decisions listed as sharing evidence with one.
const MAX_SHARING: usize = 20;

/// Where a decision is: a memory scope, or an ADR file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DecisionScope {
    /// A `decision` memory.
    Memory(Scope),
    /// An architecture decision record of the project.
    Adr,
}

impl DecisionScope {
    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Memory(scope) => scope.as_str(),
            Self::Adr => "adr",
        }
    }
}

impl std::str::FromStr for DecisionScope {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "adr" => Ok(Self::Adr),
            other => other
                .parse()
                .map(Self::Memory)
                .map_err(|_| format!("unknown scope `{other}` (private, shared, global, obsidian or adr)")),
        }
    }
}

impl Serialize for DecisionScope {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// The status a name stands for.
pub fn parse_status(name: &str) -> Result<Status, String> {
    [Status::Active, Status::NeedsReview, Status::Stale, Status::Superseded]
        .into_iter()
        .find(|status| status.as_str() == name)
        .ok_or_else(|| format!("unknown status `{name}` (active, needs-review, stale or superseded)"))
}

/// A decision linked to the same thing as another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Sharing {
    /// The other decision.
    #[serde(rename = "ref")]
    pub reference: String,
    /// Its references to what they share.
    pub evidence: Vec<String>,
}

/// One decision.
#[derive(Debug, Clone, Serialize)]
pub struct Decision {
    /// `<scope>:<id>`.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The memory id, or the name of the record file without `.md`.
    pub id: String,
    /// Where it is.
    pub scope: DecisionScope,
    /// One line.
    pub title: String,
    /// Labels.
    pub tags: Vec<String>,
    /// RFC 3339 for a memory, `YYYY-MM-DD` for a record; may be empty.
    pub created: String,
    /// As `created`.
    pub updated: String,
    /// Who wrote a memory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The file.
    pub path: PathBuf,
    /// How far it can be relied on.
    pub standing: Standing,
    /// Where it is in its life.
    pub status: Status,
    /// The status as a record writes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stated_status: Option<String>,
    /// When a memory was last confirmed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified: Option<String>,
    /// What it replaces.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<String>,
    /// What replaces it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub superseded_by: Vec<String>,
    /// Suggestions that say they replace it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub proposed_by: Vec<String>,
    /// What it names as related.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub relates_to: Vec<String>,
    /// Decisions that name it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub related_by: Vec<String>,
    /// What it is about. Looked up by [`decision`] and by a search.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
    /// Why a decision memory should be reviewed ([`decision`] and a search).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<Signal>,
    /// Decisions about the same things ([`decision`] only).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shares_evidence: Vec<Sharing>,
    /// Why, as written ([`decision`] only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// The part of `body` about what else was considered, when it has a
    /// section for it ([`decision`] only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alternatives: Option<String>,
    /// How well it matches a search.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f32>,
    /// What is odd about the file.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(skip)]
    number: Option<u32>,
    /// The path of a record in the workspace.
    #[serde(skip)]
    record: Option<String>,
}

/// What to list. Every field narrows the result.
#[derive(Debug, Clone, Default)]
pub struct DecisionQuery {
    /// Words to search for: the result is ordered by how well it matches.
    pub text: Option<String>,
    /// A tag it has.
    pub tag: Option<String>,
    /// Where it is.
    pub scope: Option<DecisionScope>,
    /// Where it is in its life.
    pub status: Option<Status>,
    /// What it is about, as evidence is written (`src/a.rs`, `symbol:name`,
    /// `commit:1a2b3c4`).
    pub evidence: Option<String>,
    /// At most this many.
    pub limit: Option<usize>,
}

/// A list of decisions.
#[derive(Debug, Clone, Serialize)]
pub struct Decisions {
    /// Most recent first, or best match first.
    pub decisions: Vec<Decision>,
    /// How many matched, before `limit`.
    pub total: usize,
    /// Records and folders that were not read.
    pub warnings: Vec<String>,
}

/// The decisions of `workspace` that match `query`, without their text. Fails
/// only on evidence that names nothing in the workspace.
pub fn decisions(workspace: &Workspace, query: &DecisionQuery) -> Result<Decisions, String> {
    let wanted = query.evidence.as_deref().map(wanted).transpose()?;
    let (mut found, warnings) = load(workspace);
    found.retain(|d| {
        query.scope.is_none_or(|scope| scope == d.scope)
            && query.status.is_none_or(|status| status == d.status)
            && query.tag.as_deref().is_none_or(|tag| d.tags.iter().any(|t| t.eq_ignore_ascii_case(tag.trim())))
    });
    if let Some(wanted) = wanted {
        // Only what has a fingerprint or names a symbol can be found elsewhere.
        let mut resolver = resolver(workspace);
        let mut budget = Budget::default();
        found.retain(|d| {
            if d.evidence.iter().any(|link| touches(link, &wanted)) {
                return true;
            }
            let mut movable: Vec<Evidence> =
                d.evidence.iter().filter(|link| link.fingerprint.is_some() || link.kind == "symbol").cloned().collect();
            resolver.resolve(vec![(scope_of(d), &mut movable)], &mut budget);
            movable.iter().any(|link| touches(link, &wanted))
        });
    }
    let text = query.text.as_deref().map(str::trim).filter(|text| !text.is_empty());
    if let Some(text) = text {
        let mut index = Bm25Index::default();
        for (i, d) in found.iter().enumerate() {
            let body = d.body.as_deref().unwrap_or_default();
            let words = format!("{}\n{}\n{}\n{body}", d.title, d.tags.join(" "), d.id);
            index.add(&i.to_string(), &d.reference, &words);
        }
        let ranked = index.search_relevance(text, found.len());
        let mut matching: Vec<Option<Decision>> = found.into_iter().map(Some).collect();
        found = ranked
            .into_iter()
            .filter_map(|(i, score)| {
                let mut d = matching.get_mut(i.parse::<usize>().ok()?)?.take()?;
                d.score = Some(score);
                Some(d)
            })
            .collect();
    }
    let total = found.len();
    found.truncate(query.limit.unwrap_or(usize::MAX));
    if text.is_some() {
        let mut resolver = resolver(workspace);
        let mut budget = Budget::default();
        let items = found.iter_mut().map(|d| (scope_of(d), &mut d.evidence)).collect();
        resolver.resolve(items, &mut budget);
        // Not after filtering by status: what is listed must keep matching it.
        if query.status.is_none() {
            check(workspace, &mut found);
        }
    }
    for d in &mut found {
        d.body = None;
        d.alternatives = None;
    }
    Ok(Decisions { decisions: found, total, warnings })
}

/// A decision with its text, its evidence looked up and the decisions about the
/// same things, and what was not read while looking for it.
///
/// `name` is `<scope>:<id>`, an id (private first, then shared, global,
/// obsidian and adr) or the number of a record.
pub fn decision(
    workspace: &Workspace,
    name: &str,
    scope: Option<DecisionScope>,
) -> Result<(Decision, Vec<String>), String> {
    let (all, warnings) = load(workspace);
    // The one asked for may be a file that was not read.
    let at = position(&all, name, scope).map_err(|missing| match warnings.as_slice() {
        [] => missing,
        warnings => format!("{missing}\nnot read: {}", warnings.join("; ")),
    })?;
    let mut found = all[at].clone();
    resolver(workspace).resolve(vec![(scope_of(&found), &mut found.evidence)], &mut Budget::default());
    check(workspace, std::slice::from_mut(&mut found));
    let records: Vec<&str> = all.iter().filter_map(|d| d.record.as_deref()).collect();
    // A record named as evidence is a relation, shown as one.
    let shareable =
        |link: &&Evidence| link.kind != "memory" && link.parts().0.is_none_or(|path| !records.contains(&path));
    let mine: Vec<&Evidence> = found.evidence.iter().filter(shareable).collect();
    let mut sharing = Vec::new();
    for (i, other) in all.iter().enumerate() {
        if i == at || sharing.len() == MAX_SHARING {
            continue;
        }
        let evidence: Vec<String> = other
            .evidence
            .iter()
            .filter(shareable)
            .filter(|theirs| mine.iter().any(|m| touches(theirs, &broad(m)) || touches(m, &broad(theirs))))
            .map(Evidence::reference)
            .collect();
        if !evidence.is_empty() {
            sharing.push(Sharing { reference: other.reference.clone(), evidence });
        }
    }
    found.shares_evidence = sharing;
    Ok((found, warnings))
}

fn position(all: &[Decision], name: &str, scope: Option<DecisionScope>) -> Result<usize, String> {
    let name = name.trim();
    let (named, id) = match name.split_once(':') {
        Some((prefix, id)) => match prefix.parse::<DecisionScope>() {
            Ok(prefix) => (Some(prefix), id),
            Err(_) => (None, name),
        },
        None => (None, name),
    };
    let missing = || format!("no decision `{name}` (see `brok memory decisions`)");
    if named.zip(scope).is_some_and(|(named, scope)| named != scope) {
        return Err(missing());
    }
    let scope = named.or(scope);
    let within = |d: &Decision| scope.is_none_or(|scope| scope == d.scope);
    let by_id = all.iter().enumerate().filter(|(_, d)| within(d) && d.id == id).min_by_key(|(_, d)| d.scope);
    if let Some((i, _)) = by_id {
        return Ok(i);
    }
    let number: u32 = id.parse().map_err(|_| missing())?;
    let numbered: Vec<usize> = (0..all.len()).filter(|&i| within(&all[i]) && all[i].number == Some(number)).collect();
    match numbered.as_slice() {
        [only] => Ok(*only),
        [] => Err(missing()),
        several => {
            let names: Vec<&str> = several.iter().map(|&i| all[i].reference.as_str()).collect();
            Err(format!("more than one record has number {number}: {}", names.join(", ")))
        }
    }
}

/// Marks the decision memories of `found`, their evidence looked up, that
/// should be reviewed. Records are files of the project and say it themselves.
fn check(workspace: &Workspace, found: &mut [Decision]) {
    if !workspace.config().memory.enabled || !found.iter().any(|d| d.record.is_none()) {
        return;
    }
    let assessor = Assessor::of(workspace);
    let memories = MemoryDirs::of(workspace.paths(), workspace.config()).list();
    for decision in found {
        let DecisionScope::Memory(scope) = decision.scope else { continue };
        let Some(memory) = memories.iter().find(|m| m.scope == scope && m.path == decision.path) else { continue };
        let mut memory = memory.clone();
        memory.knowledge.evidence.clone_from(&decision.evidence);
        assessor.apply(&mut memory, false);
        decision.status = memory.knowledge.status.unwrap_or(decision.status);
        decision.signals = memory.knowledge.signals;
    }
}

fn scope_of(decision: &Decision) -> Scope {
    match decision.scope {
        DecisionScope::Memory(scope) => scope,
        // A record names no memory.
        DecisionScope::Adr => Scope::Shared,
    }
}

fn resolver(workspace: &Workspace) -> Resolver {
    let dirs = MemoryDirs::of(workspace.paths(), workspace.config());
    let memories = if workspace.config().memory.enabled { known(&dirs) } else { Default::default() };
    Resolver::of(workspace, memories)
}

/// Every decision of `workspace` with its text, most recent first, and what was
/// not read.
fn load(workspace: &Workspace) -> (Vec<Decision>, Vec<String>) {
    let mut all = Vec::new();
    // `memory.enabled: false` leaves the records, which are files of the project.
    if workspace.config().memory.enabled {
        let dirs = MemoryDirs::of(workspace.paths(), workspace.config());
        all.extend(dirs.list().into_iter().filter(|m| m.kind == Kind::Decision).filter_map(of_memory));
    }
    let records = adr::read(workspace.paths(), workspace.config());
    all.extend(records.adrs.into_iter().map(of_record));
    all.sort_by(|a, b| {
        let day = |d: &Decision| d.updated.get(..10).unwrap_or(&d.updated).to_owned();
        day(b)
            .cmp(&day(a))
            .then_with(|| b.updated.cmp(&a.updated))
            .then_with(|| b.number.cmp(&a.number))
            .then_with(|| a.reference.cmp(&b.reference))
    });
    link(&mut all);
    (all, records.warnings)
}

fn of_memory(memory: Memory) -> Option<Decision> {
    let knowledge = memory.knowledge;
    let (standing, status) = (knowledge.standing?, knowledge.status?);
    let scope = memory.scope;
    let full = |references: Vec<String>| -> Vec<String> {
        references
            .into_iter()
            .map(|r| match parse_reference(&r) {
                Some((None, id)) => format!("{}:{id}", scope.as_str()),
                _ => r,
            })
            .collect()
    };
    Some(Decision {
        reference: format!("{}:{}", scope.as_str(), memory.id),
        alternatives: adr::alternatives(&memory.body),
        id: memory.id,
        scope: DecisionScope::Memory(scope),
        title: memory.title,
        tags: memory.tags,
        created: memory.created,
        updated: memory.updated,
        source: memory.source,
        path: memory.path,
        standing,
        status,
        stated_status: None,
        verified: knowledge.verified,
        supersedes: full(knowledge.supersedes),
        superseded_by: full(knowledge.superseded_by),
        proposed_by: full(knowledge.proposed_by),
        relates_to: full(knowledge.relates_to),
        related_by: Vec::new(),
        evidence: knowledge.evidence,
        signals: Vec::new(),
        shares_evidence: Vec::new(),
        body: Some(memory.body),
        score: None,
        warnings: memory.warnings,
        number: None,
        record: None,
    })
}

fn of_record(adr: Adr) -> Decision {
    let full = |ids: Vec<String>| -> Vec<String> { ids.into_iter().map(|id| format!("adr:{id}")).collect() };
    Decision {
        reference: format!("adr:{}", adr.id),
        alternatives: adr::alternatives(&adr.body),
        id: adr.id,
        scope: DecisionScope::Adr,
        title: adr.title,
        tags: adr.tags,
        created: adr.date.clone(),
        updated: adr.date,
        source: None,
        path: adr.file,
        standing: adr.standing,
        status: adr.status,
        stated_status: adr.stated,
        verified: None,
        supersedes: full(adr.supersedes),
        superseded_by: full(adr.superseded_by),
        proposed_by: full(adr.proposed_by),
        relates_to: full(adr.relates_to),
        related_by: Vec::new(),
        evidence: adr.evidence,
        signals: Vec::new(),
        shares_evidence: Vec::new(),
        body: Some(adr.body),
        score: None,
        warnings: adr.warnings,
        number: adr.number,
        record: Some(adr.path),
    }
}

/// Follows what each decision names to the others: a memory named as evidence
/// or a record linked as a document is related, and every relation is seen from
/// both ends. A file of the repository links only to files of the repository.
fn link(all: &mut [Decision]) {
    let by_reference: BTreeMap<String, usize> = all.iter().enumerate().map(|(i, d)| (d.reference.clone(), i)).collect();
    let records: BTreeMap<String, usize> =
        all.iter().enumerate().filter_map(|(i, d)| d.record.clone().map(|path| (path, i))).collect();
    let committed = |scope| matches!(scope, DecisionScope::Memory(Scope::Shared) | DecisionScope::Adr);
    let mut edges = Vec::new();
    for (from, d) in all.iter().enumerate() {
        let allowed = |to: usize| to != from && (!committed(d.scope) || committed(all[to].scope));
        for link in &d.evidence {
            let named = match link.kind.as_str() {
                "memory" => parse_reference(&link.target).and_then(|(scope, id)| {
                    let scope = DecisionScope::Memory(scope.unwrap_or_else(|| scope_of(d)));
                    by_reference.get(&format!("{}:{id}", scope.as_str()))
                }),
                _ => link.parts().0.and_then(|path| records.get(path)),
            };
            if let Some(&to) = named.filter(|&&to| allowed(to)) {
                edges.push((from, to, true));
            }
        }
        for reference in &d.relates_to {
            if let Some(&to) = by_reference.get(reference).filter(|&&to| allowed(to)) {
                edges.push((from, to, false));
            }
        }
    }
    for (from, to, from_evidence) in edges {
        let (source, target) = (all[from].reference.clone(), all[to].reference.clone());
        let replaces = all[from].supersedes.contains(&target) || all[from].superseded_by.contains(&target);
        if replaces {
            continue;
        }
        if from_evidence && !all[from].relates_to.contains(&target) {
            all[from].relates_to.push(target);
        }
        if !all[to].related_by.contains(&source) {
            all[to].related_by.push(source);
        }
    }
}

/// What a person asks about, as a piece of evidence.
fn wanted(text: &str) -> Result<Evidence, String> {
    let normal = normalize_evidence(text)?;
    let reference = normal.split(" @").next().unwrap_or(&normal);
    let (kind, target) = reference.split_once(':').ok_or("evidence is not usable: it names nothing")?;
    Ok(Evidence { kind: kind.to_owned(), target: target.to_owned(), fingerprint: None, resolution: Default::default() })
}

/// What two decisions can share: a whole file rather than some of its lines or
/// a heading, and otherwise the thing itself.
fn broad(link: &Evidence) -> Evidence {
    match (link.kind.as_str(), link.parts().0) {
        ("file" | "doc" | "test", Some(path)) => {
            Evidence { kind: "file".into(), target: path.to_owned(), fingerprint: None, resolution: Default::default() }
        }
        _ => link.clone(),
    }
}

/// Whether `link` is about what `wanted` names: where it says it is, or where it
/// was found.
pub(crate) fn touches(link: &Evidence, wanted: &Evidence) -> bool {
    let (path, fragment) = link.parts();
    let found = link.resolution.path.as_deref();
    let (wanted_path, wanted_fragment) = wanted.parts();
    let there = |wanted: &str| path == Some(wanted) || found == Some(wanted);
    match wanted.kind.as_str() {
        "file" => wanted_path.is_some_and(there),
        "doc" | "test" => {
            wanted_path.is_some_and(there) && wanted_fragment.is_none_or(|wanted| fragment == Some(wanted))
        }
        "symbol" => {
            matches!(link.kind.as_str(), "symbol" | "test")
                && fragment == wanted_fragment
                && wanted_path.is_none_or(there)
        }
        // Either hash may be the shorter one.
        "commit" => {
            let (a, b) = (link.target.to_ascii_lowercase(), wanted.target.to_ascii_lowercase());
            link.kind == "commit" && (a.starts_with(&b) || b.starts_with(&a))
        }
        _ => link.kind == wanted.kind && link.target == wanted.target,
    }
}
