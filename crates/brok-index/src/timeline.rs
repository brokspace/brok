//! The project timeline (brokspace/brok#374, `brok timeline`, `brok_timeline`):
//! how a workspace evolved, as one list read from its commits, its knowledge
//! (memories) and its decision records ([`brok_core::adr`]).
//!
//! Nothing is stored and nothing leaves the machine. Commits come from the
//! `history` of the source-control contract (ADR 0015), a bounded number of
//! them; a provider without it leaves a timeline of knowledge only, and the
//! timeline says so. Session records are never read into it.
//!
//! **What is in it.** A knowledge item when it was written, confirmed or
//! replaced; a change of the status a committed record or shared memory states,
//! read from the versions of the file; and the commits that knowledge points
//! at, that change what it points at or the file it is in, or that name a pull
//! request. What several sources say about one thing is one entry with all of
//! them: a decision, the commit that added its file and the commits its
//! evidence names.
//!
//! Only this workspace is read: not its linked workspaces or members (ADR
//! 0020). Your global and vault memories take part only when their evidence
//! names a commit or a file that is here.
//!
//! Subjects, titles and paths are untrusted text: secrets and addresses are
//! masked here, and whoever prints them escapes what a terminal would act on.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use brok_core::adr;
use brok_core::fsutil::is_credential_file;
use brok_core::knowledge::{Standing, Status, Within, locate_within, parse_reference};
use brok_core::memory::{self, Kind, Memory, Scope, mask_secrets, now_rfc3339};
use brok_core::provider::{
    ChangeKind, History, HistoryQuery, ProviderError, Revision, RevisionSummary, SourceControl, default_source_control,
};
use brok_core::workspace::dunce_canonicalize;
use brok_core::{MemoryDirs, Workspace, git};
use regex::Regex;
use serde::Serialize;

use crate::pack::given_path;

/// Version of the JSON shape of a timeline: it grows when a field is removed or
/// changes meaning, not when one is added.
pub const TIMELINE_SCHEMA: u32 = 1;
/// Entries listed when no limit is given.
pub const DEFAULT_TIMELINE_ENTRIES: usize = 50;
/// The limits on entries that can be asked for.
pub const TIMELINE_ENTRIES: std::ops::RangeInclusive<usize> = 1..=1_000;
/// Commits of each repository looked at when no limit is given.
pub const DEFAULT_TIMELINE_COMMITS: usize = 2_000;
/// The limits on commits that can be asked for.
pub const TIMELINE_COMMITS: std::ops::RangeInclusive<usize> = 1..=20_000;
/// What entries can be filtered by: what happened, and what it is about.
pub const TIMELINE_KINDS: [&str; 10] =
    ["recorded", "status", "verified", "superseded", "commit", "pr", "decision", "fact", "note", "handoff"];

/// Repositories (the workspace's and those nested in it) whose history is read.
const MAX_REPOSITORIES: usize = 8;
/// Commits named by evidence that are looked up.
const MAX_REFERENCED: usize = 500;
/// Versions of committed knowledge files read to see how their status changed.
const MAX_VERSIONS: usize = 200;
/// Largest version read.
const MAX_VERSION_BYTES: u64 = 128 * 1024;
/// Paths a request may name.
const MAX_GIVEN: usize = 20;
/// Sources, references and files listed in one entry.
const MAX_SOURCES: usize = 20;
const MAX_FILES: usize = 5;
/// Characters of a title or a subject.
const MAX_TITLE: usize = 200;

/// What to list. Every field narrows the result.
#[derive(Debug, Clone, Default)]
pub struct TimelineRequest {
    /// From this day on (`YYYY-MM-DD`, UTC).
    pub since: Option<String>,
    /// Up to and including this day.
    pub until: Option<String>,
    /// Only what concerns one of these files or folders.
    pub paths: Vec<String>,
    /// Only entries of one of these [`TIMELINE_KINDS`].
    pub kinds: Vec<String>,
    /// Most entries ([`DEFAULT_TIMELINE_ENTRIES`]).
    pub limit: Option<usize>,
    /// Most commits of each repository looked at ([`DEFAULT_TIMELINE_COMMITS`]).
    pub max_commits: Option<usize>,
}

/// Where something in the timeline comes from.
#[derive(Debug, Clone, Serialize)]
pub struct TimelineSource {
    /// `commit`, `memory` or `adr`.
    #[serde(rename = "type")]
    pub kind: &'static str,
    /// `commit:<hash>`, `<scope>:<id>` or `adr:<id>`.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The subject of the commit or the title of the item.
    pub title: String,
    /// `YYYY-MM-DD`, UTC; may be empty for an item.
    pub date: String,
    /// The whole identifier of a commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// The memory or record file: relative to the workspace when inside it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// How far an item can be relied on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standing: Option<Standing>,
    /// Where it is in its life, now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    /// A commit that is not on the current branch.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub off_branch: bool,
}

/// A change of the status a committed file states.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusChange {
    /// As it was written before; empty when it stated none.
    pub from: String,
    /// As it was written after.
    pub to: String,
}

/// One thing that happened.
#[derive(Debug, Clone, Serialize)]
pub struct TimelineEntry {
    /// `YYYY-MM-DD`, UTC: the earliest of what it records and its commits in
    /// the range asked.
    pub date: String,
    /// What happened and what it is about ([`TIMELINE_KINDS`]).
    pub kinds: Vec<&'static str>,
    /// The title of the knowledge item, or the subject of the commit.
    pub title: String,
    /// Where it comes from, the one that gives the title first.
    pub sources: Vec<TimelineSource>,
    /// Sources not listed.
    #[serde(skip_serializing_if = "is_zero")]
    pub more_sources: usize,
    /// Of the item that gives the title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standing: Option<Standing>,
    /// Of the item that gives the title, now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    /// Items a commit is about: it changes what they point at or their file, or
    /// they name it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub about: Vec<String>,
    /// Items this one replaced.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<String>,
    /// How the stated status changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<StatusChange>,
    /// The pull request a commit names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
    /// Some of the files its commits changed, those the entry is about first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Files not listed.
    #[serde(skip_serializing_if = "is_zero")]
    pub more_files: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Whether the commits of a timeline were read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryState {
    /// They were.
    #[default]
    Read,
    /// The source control of the workspace has no history.
    Unsupported,
    /// The workspace is in no repository.
    None,
    /// Some or all of it could not be read.
    Failed,
}

/// How much of the history is behind a timeline.
#[derive(Debug, Clone, Default, Serialize)]
pub struct TimelineHistory {
    /// Whether it was read.
    pub state: HistoryState,
    /// Repositories read.
    pub repositories: usize,
    /// Commits looked at.
    pub commits: usize,
    /// There are older commits in the range that were not looked at.
    pub truncated: bool,
    /// A shallow clone: older history is not there.
    pub shallow: bool,
}

/// The timeline of a workspace.
#[derive(Debug, Clone, Serialize)]
pub struct Timeline {
    /// [`TIMELINE_SCHEMA`].
    pub schema: u32,
    /// As asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// As asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// Newest first.
    pub entries: Vec<TimelineEntry>,
    /// How many matched, before the limit.
    pub total: usize,
    /// How much of the history was read.
    pub history: TimelineHistory,
    /// What could not be done.
    pub notes: Vec<String>,
}

/// The timeline of `workspace` for `request`. Fails only on a request that
/// cannot be answered: what cannot be read is said in the notes.
pub fn timeline(workspace: &Workspace, request: &TimelineRequest) -> Result<Timeline, String> {
    timeline_with(workspace, request, default_source_control().as_ref())
}

/// [`timeline`] with a given source-control provider.
pub fn timeline_with(
    workspace: &Workspace,
    request: &TimelineRequest,
    source: &dyn SourceControl,
) -> Result<Timeline, String> {
    let asked = Asked::of(workspace, request)?;
    let root = dunce_canonicalize(workspace.root()).map_err(|e| format!("the workspace cannot be read: {e}"))?;
    let mut notes = Vec::new();
    let items = items(workspace, &root, &mut notes);
    let read = commits(source, &root, &asked, &items, &mut notes);
    let by_id: BTreeMap<&str, usize> =
        read.commits.iter().enumerate().map(|(i, c)| (c.revision.id.0.as_str(), i)).collect();
    // A hash that could name two commits names neither.
    let found = |hash: &String| {
        let mut starting = by_id.range(hash.as_str()..).take_while(|(id, _)| id.starts_with(hash.as_str()));
        starting.next().map(|(_, &i)| i).filter(|_| starting.next().is_none())
    };
    // Global and vault memories belong to no project: only one that points at
    // something here is about this one.
    let items: Vec<Item> = items
        .into_iter()
        .filter(|item| {
            !item.elsewhere
                || item.commits.iter().any(|hash| found(hash).is_some())
                || item.evidence.iter().any(|path| matches!(locate_within(&root, path), Within::There(..)))
        })
        .collect();
    let named: Vec<Vec<usize>> = items
        .iter()
        .map(|item| item.commits.iter().filter_map(found).collect::<BTreeSet<_>>().into_iter().collect())
        .collect();
    let committed = Committed::of(&items, &read.commits);
    let changes = status_changes(source, &root, &items, &committed, &read, &mut notes);
    let mut entries = build(&asked, &items, &named, &committed, changes, &read.commits, &mut notes);

    entries.retain(|draft| {
        (asked.kinds.is_empty() || draft.entry.kinds.iter().any(|kind| asked.kinds.contains(kind)))
            && (asked.paths.is_empty() || draft.concerns.iter().any(|path| under(path, &asked.paths)))
    });
    entries.sort_by(|a, b| {
        b.entry
            .date
            .cmp(&a.entry.date)
            .then_with(|| b.time.cmp(&a.time))
            .then_with(|| a.order.cmp(&b.order))
            .then_with(|| a.entry.title.cmp(&b.entry.title))
    });
    let total = entries.len();
    entries.truncate(asked.limit);
    Ok(Timeline {
        schema: TIMELINE_SCHEMA,
        since: request.since.clone().map(|date| date.trim().to_owned()),
        until: request.until.clone().map(|date| date.trim().to_owned()),
        entries: entries.into_iter().map(|draft| draft.entry).collect(),
        total,
        history: read.history,
        notes,
    })
}

/// A checked request.
struct Asked {
    since: Option<i64>,
    until: Option<i64>,
    paths: Vec<String>,
    kinds: Vec<&'static str>,
    limit: usize,
    max_commits: usize,
}

impl Asked {
    fn of(workspace: &Workspace, request: &TimelineRequest) -> Result<Self, String> {
        let day = |given: &Option<String>, name: &str| {
            let Some(given) = given.as_deref().map(str::trim) else { return Ok(None) };
            seconds_of(given)
                .filter(|_| given.len() == 10)
                .map(Some)
                .ok_or_else(|| format!("`{name}` is a date as YYYY-MM-DD"))
        };
        let since = day(&request.since, "since")?;
        let until = day(&request.until, "until")?.map(|start| start + 86_399);
        if since.zip(until).is_some_and(|(since, until)| since > until) {
            return Err("`since` is after `until`".into());
        }
        if request.paths.len() > MAX_GIVEN {
            return Err(format!("give at most {MAX_GIVEN} paths"));
        }
        let root = dunce_canonicalize(workspace.root()).map_err(|e| format!("the workspace cannot be read: {e}"))?;
        let mut paths = Vec::new();
        for path in &request.paths {
            // The workspace itself: nothing to narrow.
            if matches!(path.trim(), "." | "./") {
                paths.clear();
                break;
            }
            paths.push(given_path(workspace.root(), &root, path)?);
        }
        let kinds = request
            .kinds
            .iter()
            .map(|given| {
                let known = TIMELINE_KINDS.iter().find(|kind| **kind == given.trim());
                known.copied().ok_or_else(|| format!("a kind is one of {}", TIMELINE_KINDS.join(", ")))
            })
            .collect::<Result<_, _>>()?;
        let within = |given: Option<usize>, default, range: std::ops::RangeInclusive<usize>, name| {
            let value = given.unwrap_or(default);
            range
                .contains(&value)
                .then_some(value)
                .ok_or_else(|| format!("{name} must be between {} and {}", range.start(), range.end()))
        };
        Ok(Self {
            since,
            until,
            paths,
            kinds,
            limit: within(request.limit, DEFAULT_TIMELINE_ENTRIES, TIMELINE_ENTRIES, "limit")?,
            max_commits: within(request.max_commits, DEFAULT_TIMELINE_COMMITS, TIMELINE_COMMITS, "max_commits")?,
        })
    }

    fn holds(&self, time: i64) -> bool {
        self.since.is_none_or(|since| time >= since) && self.until.is_none_or(|until| time <= until)
    }
}

/// Midnight UTC of the date `text` starts with (`YYYY-MM-DD`), in seconds.
fn seconds_of(text: &str) -> Option<i64> {
    let date = text.get(..10)?.as_bytes();
    let digits = |range: std::ops::Range<usize>| {
        let part = date.get(range)?;
        part.iter().all(u8::is_ascii_digit).then(|| std::str::from_utf8(part).ok()?.parse::<i64>().ok()).flatten()
    };
    if date[4] != b'-' || date[7] != b'-' {
        return None;
    }
    let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=12).contains(&month) || day < 1 || day > days[usize::try_from(month - 1).ok()?] {
        return None;
    }
    // Civil date to days (Howard Hinnant's algorithm).
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400)
}

/// The day of a time in seconds, `YYYY-MM-DD` in UTC.
fn date_of(time: i64) -> String {
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(u64::try_from(time).unwrap_or(0));
    memory::rfc3339_at(time).chars().take(10).collect()
}

/// A decision, memory or record.
struct Item {
    reference: String,
    source: &'static str,
    /// `decision`, `fact`, `note` or `handoff`.
    kind: &'static str,
    title: String,
    standing: Standing,
    status: Status,
    /// As shown.
    path: String,
    /// Its path in the workspace, when it is a file of the project.
    file: Option<String>,
    /// When it was written, in seconds.
    created: Option<i64>,
    /// When it was last confirmed.
    verified: Option<i64>,
    superseded_by: Vec<String>,
    /// Hashes its evidence names.
    commits: Vec<String>,
    /// Files its evidence names.
    evidence: Vec<String>,
    /// A global or vault memory: not part of this project by itself.
    elsewhere: bool,
    /// The same text under two names is one thing.
    text: (String, String),
}

/// A time as a memory or a record writes it, never one in the future.
fn written(text: &str, today: i64) -> Option<i64> {
    let start = seconds_of(text)?;
    let digits = |range: std::ops::Range<usize>| text.get(range).and_then(|part| part.parse::<i64>().ok());
    // `YYYY-MM-DDTHH:MM:SS`: only to order what happened on one day.
    let of_day = match (digits(11..13), digits(14..16), digits(17..19)) {
        (Some(h @ 0..24), Some(m @ 0..60), Some(s @ 0..61)) => h * 3_600 + m * 60 + s,
        _ => 0,
    };
    (start <= today).then_some(start + of_day)
}

/// The knowledge of the workspace: memories, but no session record, and ADRs.
fn items(workspace: &Workspace, root: &Path, notes: &mut Vec<String>) -> Vec<Item> {
    let today = seconds_of(&now_rfc3339()).unwrap_or(i64::MAX);
    let mut items = Vec::new();
    let config = workspace.config();
    if config.memory.enabled {
        for memory in MemoryDirs::of(workspace.paths(), config).list() {
            items.extend(of_memory(memory, workspace.root(), root, today));
        }
    } else {
        notes.push("memory is off in this workspace (memory.enabled): only ADR files and commits are used".into());
    }
    let records = adr::read(workspace.paths(), config);
    for warning in records.warnings.iter().take(5) {
        notes.push(clip(&mask_secrets(warning)));
    }
    for adr in records.adrs {
        let text = (clip(&adr.title), adr.body.clone());
        items.push(Item {
            reference: format!("adr:{}", adr.id),
            source: "adr",
            kind: "decision",
            title: clip(&mask_secrets(&adr.title)),
            standing: adr.standing,
            status: adr.status,
            path: adr.path.clone(),
            file: Some(adr.path.clone()),
            created: written(&adr.date, today),
            verified: None,
            superseded_by: adr.superseded_by.iter().map(|id| format!("adr:{id}")).collect(),
            commits: commit_evidence(&adr.evidence),
            evidence: file_evidence(&adr.evidence),
            elsewhere: false,
            text,
        });
    }
    items
}

fn of_memory(memory: Memory, given_root: &Path, root: &Path, today: i64) -> Option<Item> {
    let kind = match memory.kind {
        Kind::Decision => "decision",
        Kind::Fact => "fact",
        Kind::Note => "note",
        Kind::Handoff => "handoff",
        // What an agent and a person said to each other is not history.
        Kind::Session | Kind::Link => return None,
    };
    let knowledge = memory.knowledge;
    let (standing, status) = (knowledge.standing?, knowledge.status?);
    let inside = memory.path.strip_prefix(given_root).or_else(|_| memory.path.strip_prefix(root)).ok();
    let file = inside.map(|path| path.to_string_lossy().replace('\\', "/"));
    let path = file.clone().unwrap_or_else(|| memory.path.to_string_lossy().replace('\\', "/"));
    let scope = memory.scope;
    let full = |reference: String| match parse_reference(&reference) {
        Some((None, id)) => format!("{}:{id}", scope.as_str()),
        _ => reference,
    };
    Some(Item {
        reference: format!("{}:{}", scope.as_str(), memory.id),
        source: "memory",
        kind,
        title: clip(&mask_secrets(&memory.title)),
        standing,
        status,
        path,
        file,
        created: written(&memory.created, today),
        verified: knowledge.verified.as_deref().and_then(|date| written(date, today)),
        superseded_by: knowledge.superseded_by.into_iter().map(full).collect(),
        commits: commit_evidence(&knowledge.evidence),
        evidence: file_evidence(&knowledge.evidence),
        elsewhere: matches!(scope, Scope::Global | Scope::Obsidian),
        text: (memory.title, memory.body),
    })
}

fn commit_evidence(evidence: &[brok_core::knowledge::Evidence]) -> Vec<String> {
    evidence
        .iter()
        .take(brok_core::knowledge::MAX_EVIDENCE)
        .filter(|link| link.kind == "commit" && brok_core::knowledge::is_commit_hash(&link.target))
        .map(|link| link.target.to_ascii_lowercase())
        .collect()
}

fn file_evidence(evidence: &[brok_core::knowledge::Evidence]) -> Vec<String> {
    evidence
        .iter()
        .take(brok_core::knowledge::MAX_EVIDENCE)
        .filter_map(|link| link.parts().0)
        .filter(|path| !is_credential_file(path))
        .map(str::to_owned)
        .collect()
}

/// One commit of a repository of the workspace.
struct Commit {
    revision: RevisionSummary,
    /// Where its repository is in the workspace: empty, or ending in `/`.
    prefix: String,
    /// What it changed, as paths of the workspace.
    changes: Vec<(ChangeKind, String)>,
    /// Looked at in the range, not only because evidence names it.
    walked: bool,
}

impl Commit {
    fn time(&self) -> i64 {
        self.revision.committed
    }

    fn subject(&self) -> String {
        let summary = &self.revision.summary;
        // The branch of a fork starts with the name of its owner.
        let summary = match MERGED.captures(summary) {
            Some(found) => format!("Merge pull request #{}", &found[1]),
            None => summary.clone(),
        };
        clip(&ADDRESS.replace_all(&mask_secrets(&summary), "[address]"))
    }

    fn pr(&self) -> Option<u64> {
        let summary = &self.revision.summary;
        let found = MERGED.captures(summary).or_else(|| SQUASHED.captures(summary));
        let found = found.or_else(|| AZURE.captures(summary))?;
        found[1].parse().ok()
    }

    fn is_merge(&self) -> bool {
        self.revision.parents.len() > 1
    }
}

static MERGED: LazyLock<Regex> = LazyLock::new(|| regex(r"^Merge pull request #(\d{1,9})\b"));
static SQUASHED: LazyLock<Regex> = LazyLock::new(|| regex(r"\(#(\d{1,9})\)\s*$"));
static AZURE: LazyLock<Regex> = LazyLock::new(|| regex(r"^Merged PR (\d{1,9}):"));
static ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| regex(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}"));

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a constant pattern")
}

/// The commits behind a timeline.
#[derive(Default)]
struct Read {
    /// Newest first, repository by repository.
    commits: Vec<Commit>,
    history: TimelineHistory,
}

/// The commits of the workspace's repository and of those nested in it: the
/// ones in the range, and the ones evidence names.
fn commits(source: &dyn SourceControl, root: &Path, asked: &Asked, items: &[Item], notes: &mut Vec<String>) -> Read {
    let mut read = Read::default();
    // The prefix in the workspace and the folder of each repository.
    let mut repositories: Vec<(String, PathBuf)> = vec![(String::new(), root.to_path_buf())];
    let nested = git::nested_for_history(root, 4);
    repositories.extend(nested.into_iter().map(|path| (format!("{path}/"), root.join(path))));
    // A folder of repositories is not one itself.
    let outside = git::work_tree(root).is_none();
    if repositories.len() > MAX_REPOSITORIES {
        notes.push(format!("only {MAX_REPOSITORIES} repositories are read, of {}", repositories.len()));
        repositories.truncate(MAX_REPOSITORIES);
        read.history.truncated = true;
    }

    // Yours first: what a repository names does not crowd out what you do.
    let mut named: Vec<&Item> = items.iter().collect();
    named.sort_by_key(|item| std::cmp::Reverse(item.standing));
    let mut seen = BTreeSet::new();
    let referenced: Vec<Revision> = named
        .iter()
        .flat_map(|item| &item.commits)
        .filter(|hash| seen.insert(hash.as_str()))
        .map(|hash| Revision(hash.clone()))
        .collect();
    if referenced.len() > MAX_REFERENCED {
        notes.push(format!("only {MAX_REFERENCED} of the commits that knowledge names are looked up"));
    }
    let referenced = &referenced[..referenced.len().min(MAX_REFERENCED)];

    let mut ids = BTreeSet::new();
    let mut take = |read: &mut Read, history: History, prefix: &str, walked: bool| {
        for revision in history.revisions {
            if !ids.insert(revision.id.0.clone()) {
                continue;
            }
            let changes = revision
                .changes
                .iter()
                .map(|(kind, path)| (*kind, format!("{prefix}{path}")))
                .filter(|(_, path)| !is_credential_file(path))
                .collect();
            read.commits.push(Commit { revision, prefix: prefix.to_owned(), changes, walked });
        }
    };
    for (prefix, dir) in &repositories {
        let query = HistoryQuery {
            since: asked.since,
            until: asked.until,
            limit: asked.max_commits,
            ..HistoryQuery::default()
        };
        let walked = match source.history(dir, &query) {
            Ok(history) => history,
            Err(error @ ProviderError::Unsupported { .. }) => {
                read.history.state = HistoryState::Unsupported;
                notes.push(format!("{error}, so there are no commits in this timeline"));
                return read;
            }
            Err(ProviderError::Failed(_)) if prefix.is_empty() && outside => continue,
            Err(ProviderError::Failed(_)) => {
                read.history.state = HistoryState::Failed;
                let name = if prefix.is_empty() { "the workspace" } else { prefix.as_str() };
                notes.push(format!("the history of {name} could not be read"));
                continue;
            }
        };
        read.history.repositories += 1;
        read.history.truncated |= walked.truncated;
        read.history.shallow |= walked.shallow;
        let more = walked.truncated;
        take(&mut read, walked, prefix, true);
        // A quiet file of a busy repository: its own commits reach further.
        let paths = paths_in(&asked.paths, prefix);
        if more && !paths.is_empty() {
            match source.history(dir, &HistoryQuery { paths, ..query.clone() }) {
                Ok(history) => take(&mut read, history, prefix, true),
                Err(_) => notes.push("the older commits of the paths could not be read".into()),
            }
        }
        if !referenced.is_empty() {
            let query = HistoryQuery { only: referenced.to_vec(), ..HistoryQuery::default() };
            match source.history(dir, &query) {
                Ok(history) => take(&mut read, history, prefix, false),
                Err(_) => notes.push("the commits that knowledge names could not be looked up".into()),
            }
        }
    }
    read.history.commits = read.commits.iter().filter(|commit| commit.walked).count();
    if read.history.repositories == 0 && read.history.state == HistoryState::Read {
        read.history.state = HistoryState::None;
        notes.push("this workspace is not a git repository, so there are no commits".into());
    }
    if read.history.truncated {
        notes.push(format!(
            "only the newest {} commits of each repository are looked at: narrow the dates, or raise the limit \
             (--max-commits)",
            asked.max_commits
        ));
    }
    if read.history.shallow {
        notes.push("this is a shallow clone: older history is not here".into());
    }
    read
}

/// The paths of `asked` inside the repository at `prefix`, as it names them.
/// None when nothing narrows it: no path asked, or one that holds it whole.
fn paths_in(asked: &[String], prefix: &str) -> Vec<String> {
    let repository = prefix.trim_end_matches('/');
    if !prefix.is_empty() && asked.iter().any(|path| under(repository, std::slice::from_ref(path))) {
        return Vec::new();
    }
    asked.iter().filter_map(|path| path.strip_prefix(prefix)).map(str::to_owned).collect()
}

/// What commits did to the files knowledge is in.
#[derive(Default)]
struct Committed {
    /// The commit that added the file of an item (the oldest seen).
    added: BTreeMap<usize, usize>,
    /// Commits that changed it, newest first.
    modified: Vec<(usize, usize)>,
}

impl Committed {
    fn of(items: &[Item], commits: &[Commit]) -> Self {
        let files: BTreeMap<&str, usize> =
            items.iter().enumerate().filter_map(|(i, item)| Some((item.file.as_deref()?, i))).collect();
        let mut committed = Self::default();
        for (c, commit) in commits.iter().enumerate() {
            // What a merge brings was seen in the commits it merges.
            if commit.is_merge() {
                continue;
            }
            for (kind, path) in &commit.changes {
                let Some(&item) = files.get(path.as_str()) else { continue };
                match kind {
                    ChangeKind::Added => {
                        let older = |old: &usize| commits[*old].time() <= commit.time();
                        if !committed.added.get(&item).is_some_and(older) {
                            committed.added.insert(item, c);
                        }
                    }
                    ChangeKind::Modified => committed.modified.push((item, c)),
                    _ => {}
                }
            }
        }
        committed.modified.sort_by_key(|(item, c)| (std::cmp::Reverse(commits[*c].time()), *item));
        committed
    }
}

/// The commits that changed the status a knowledge file states, as `(item,
/// commit, change)`, read from the two versions of the file.
fn status_changes(
    source: &dyn SourceControl,
    root: &Path,
    items: &[Item],
    committed: &Committed,
    read: &Read,
    notes: &mut Vec<String>,
) -> Vec<(usize, usize, StatusChange)> {
    // Per repository, the versions before and after.
    let mut asked: BTreeMap<&str, Vec<(usize, usize)>> = BTreeMap::new();
    let mut versions = 0;
    for &(item, c) in &committed.modified {
        if read.commits[c].revision.parents.is_empty() {
            continue;
        }
        if versions == MAX_VERSIONS {
            notes.push(format!("status changes are read for the newest {MAX_VERSIONS} changes of knowledge files"));
            break;
        }
        versions += 1;
        asked.entry(read.commits[c].prefix.as_str()).or_default().push((item, c));
    }
    let mut found = Vec::new();
    for (prefix, changes) in asked {
        let files: Vec<(Revision, String)> = changes
            .iter()
            .flat_map(|&(item, c)| {
                let revision = &read.commits[c].revision;
                let path = items[item].file.as_deref().unwrap_or_default();
                let path = path.strip_prefix(prefix).unwrap_or(path).to_owned();
                [(revision.parents[0].clone(), path.clone()), (revision.id.clone(), path)]
            })
            .collect();
        let Ok(texts) = source.contents_at(&root.join(prefix), &files, MAX_VERSION_BYTES) else {
            notes.push("earlier versions of knowledge files could not be read".into());
            continue;
        };
        for (&(item, c), pair) in changes.iter().zip(texts.chunks(2)) {
            let [Some(before), Some(after)] = pair else { continue };
            let status = |text: &str| match items[item].source {
                "adr" => adr::stated_status(text),
                _ => memory::stated_status(text).map(str::to_owned),
            };
            let (Some(from), Some(to)) = (status(before), status(after)) else { continue };
            if from != to {
                found.push((item, c, StatusChange { from: clip(&from), to: clip(&to) }));
            }
        }
    }
    found
}

/// An entry being put together.
struct Draft {
    entry: TimelineEntry,
    time: i64,
    /// Knowledge before commits of the same moment.
    order: u8,
    /// The items it is of, by index.
    items: Vec<usize>,
    /// Its commits, by index.
    commits: Vec<usize>,
    /// Items a commit is about, by index.
    about: Vec<usize>,
    /// Everything it can be found by with a path.
    concerns: BTreeSet<String>,
}

impl Draft {
    fn new(time: i64, order: u8) -> Self {
        let entry = TimelineEntry {
            date: date_of(time),
            kinds: Vec::new(),
            title: String::new(),
            sources: Vec::new(),
            more_sources: 0,
            standing: None,
            status: None,
            about: Vec::new(),
            supersedes: Vec::new(),
            change: None,
            pr: None,
            files: Vec::new(),
            more_files: 0,
        };
        let (items, commits, about, concerns) = Default::default();
        Self { entry, time, order, items, commits, about, concerns }
    }

    fn kind(&mut self, kind: &'static str) {
        if !self.entry.kinds.contains(&kind) {
            self.entry.kinds.push(kind);
        }
    }
}

/// The entries of the range: knowledge first, so that its commits are not
/// listed again on their own.
fn build(
    asked: &Asked,
    items: &[Item],
    named: &[Vec<usize>],
    committed: &Committed,
    changes: Vec<(usize, usize, StatusChange)>,
    commits: &[Commit],
    notes: &mut Vec<String>,
) -> Vec<Draft> {
    let in_range = |c: &usize| asked.holds(commits[*c].time());
    let by_reference: BTreeMap<&str, usize> =
        items.iter().enumerate().map(|(i, item)| (item.reference.as_str(), i)).collect();

    // When each item was written: what it says, or the commit that added it.
    let written: Vec<Option<i64>> = items
        .iter()
        .enumerate()
        .map(|(i, item)| item.created.or_else(|| committed.added.get(&i).map(|&c| commits[c].time())))
        .collect();
    let undated = written.iter().filter(|time| time.is_none()).count();
    if undated > 0 {
        notes.push(format!("{undated} items state no date, and no commit looked at adds them"));
    }

    let mut drafts: Vec<Draft> = Vec::new();
    // The entry that records each item.
    let mut recorded: BTreeMap<usize, usize> = BTreeMap::new();
    // Yours first: it gives an entry of several its title.
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| {
        let key = |i: usize| (std::cmp::Reverse(items[i].standing), items[i].source != "adr", &items[i].reference);
        key(a).cmp(&key(b))
    });
    for &i in &order {
        let Some(time) = written[i].filter(|time| asked.holds(*time)) else { continue };
        let item = &items[i];
        // The same thing written down twice on the same day: a copy, or a
        // decision memory that names the record of it.
        let day = date_of(time);
        let twin = drafts.iter().position(|draft| {
            draft.entry.date == day
                && draft.items.iter().any(|&other| {
                    let other = &items[other];
                    other.text == item.text || names_record(item, other) || names_record(other, item)
                })
        });
        let at = match twin {
            Some(at) => {
                drafts[at].time = drafts[at].time.min(time);
                at
            }
            None => {
                drafts.push(Draft::new(time, 0));
                drafts.len() - 1
            }
        };
        drafts[at].items.push(i);
        drafts[at].kind("recorded");
        recorded.insert(i, at);
        let own = committed.added.get(&i).copied();
        let linked = named[i].iter().copied().chain(own).filter(&in_range);
        for c in linked {
            if !drafts[at].commits.contains(&c) {
                drafts[at].commits.push(c);
            }
        }
    }

    // What an item replaced is said where the replacement is recorded.
    for (old, item) in items.iter().enumerate() {
        for by in &item.superseded_by {
            let Some(&at) = by_reference.get(by.as_str()).and_then(|new| recorded.get(new)) else { continue };
            let draft = &mut drafts[at];
            if !draft.entry.supersedes.contains(&item.reference) && !draft.items.contains(&old) {
                draft.entry.supersedes.push(item.reference.clone());
                draft.kind("superseded");
            }
        }
    }

    for (i, c, change) in changes {
        if !in_range(&c) {
            continue;
        }
        // A replacement and the commit that marks the old one say one thing:
        // the commit that adds it, or one of the same day.
        let superseded = change.to.to_ascii_lowercase().contains("superseded");
        let day = date_of(commits[c].time());
        let told = drafts.iter_mut().find(|draft| {
            draft.entry.supersedes.contains(&items[i].reference)
                && (draft.commits.contains(&c) || (superseded && draft.entry.date == day))
        });
        if let Some(draft) = told {
            if !draft.commits.contains(&c) {
                draft.commits.push(c);
            }
            continue;
        }
        let mut draft = Draft::new(commits[c].time(), 0);
        draft.items.push(i);
        draft.commits.push(c);
        draft.kind("status");
        if superseded {
            draft.kind("superseded");
        }
        draft.entry.change = Some(change);
        drafts.push(draft);
    }

    for (i, item) in items.iter().enumerate() {
        let Some(time) = item.verified.filter(|time| asked.holds(*time)) else { continue };
        match recorded.get(&i).copied().filter(|&at| drafts[at].entry.date == date_of(time)) {
            Some(at) => drafts[at].kind("verified"),
            None => {
                let mut draft = Draft::new(time, 0);
                draft.items.push(i);
                draft.kind("verified");
                // The commit that wrote the confirmation into the file.
                let wrote = committed.modified.iter().find(|&&(item, c)| {
                    item == i
                        && date_of(commits[c].time()) == date_of(time)
                        && !drafts.iter().any(|draft| draft.commits.contains(&c))
                });
                draft.commits.extend(wrote.map(|&(_, c)| c));
                drafts.push(draft);
            }
        }
    }

    // The commits that are not part of an entry yet.
    let used: BTreeSet<usize> = drafts.iter().flat_map(|draft| draft.commits.iter().copied()).collect();
    let mut by_file: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, item) in items.iter().enumerate() {
        for path in item.evidence.iter().map(String::as_str).chain(item.file.as_deref()) {
            by_file.entry(path).or_default().push(i);
        }
    }
    let mut referred: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, found) in named.iter().enumerate() {
        for &c in found {
            referred.entry(c).or_default().push(i);
        }
    }
    for (c, commit) in commits.iter().enumerate() {
        let names = referred.get(&c);
        if used.contains(&c) || !in_range(&c) {
            continue;
        }
        let mut about: BTreeSet<usize> = names.into_iter().flatten().copied().collect();
        // A merge repeats what its commits changed: it counts when it names a
        // pull request.
        if commit.walked && !commit.is_merge() {
            about.extend(commit.changes.iter().filter_map(|(_, path)| by_file.get(path.as_str())).flatten());
        }
        let pr = commit.pr().filter(|_| commit.walked);
        if about.is_empty() && pr.is_none() {
            continue;
        }
        let mut draft = Draft::new(commit.time(), 1);
        draft.commits.push(c);
        draft.kind("commit");
        draft.entry.about = about.iter().take(MAX_SOURCES).map(|&i| items[i].reference.clone()).collect();
        draft.about = about.iter().copied().collect();
        for &i in &about {
            draft.concerns.extend(items[i].evidence.iter().cloned());
        }
        drafts.push(draft);
    }

    for draft in &mut drafts {
        finish(draft, items, &by_reference, &written, commits);
    }
    drafts
}

/// Whether `item` names the file of the record `other` as its evidence.
fn names_record(item: &Item, other: &Item) -> bool {
    item.source == "memory" && item.kind == "decision" && other.source == "adr" && item.evidence.contains(&other.path)
}

/// Fills an entry from its items and commits.
fn finish(
    draft: &mut Draft,
    items: &[Item],
    by_reference: &BTreeMap<&str, usize>,
    written: &[Option<i64>],
    commits: &[Commit],
) {
    draft.commits.sort_by_key(|&c| (commits[c].time(), c));
    if let Some(&first) = draft.commits.first() {
        // The date of the earliest source in the range.
        if commits[first].time() < draft.time {
            draft.time = commits[first].time();
            draft.entry.date = date_of(draft.time);
        }
    }
    let mut sources = Vec::new();
    // What replaced something is a source of it too.
    let replaced = draft.entry.supersedes.iter().filter_map(|r| by_reference.get(r.as_str()).copied());
    for i in draft.items.clone().into_iter().chain(replaced) {
        let item = &items[i];
        sources.push(TimelineSource {
            kind: item.source,
            reference: item.reference.clone(),
            title: item.title.clone(),
            date: written[i].map(date_of).unwrap_or_default(),
            revision: None,
            path: Some(item.path.clone()),
            standing: Some(item.standing),
            status: Some(item.status),
            off_branch: false,
        });
    }
    let mut changed: Vec<String> = Vec::new();
    for &c in &draft.commits {
        let commit = &commits[c];
        let short: String = commit.revision.id.0.chars().take(12).collect();
        sources.push(TimelineSource {
            kind: "commit",
            reference: format!("commit:{short}"),
            title: commit.subject(),
            date: date_of(commit.time()),
            revision: Some(commit.revision.id.0.clone()),
            path: None,
            standing: None,
            status: None,
            off_branch: commit.revision.off_branch,
        });
        changed.extend(commit.changes.iter().map(|(_, path)| path.clone()));
    }
    if let Some(pr) = draft.commits.iter().find_map(|&c| commits[c].pr()) {
        draft.entry.pr = Some(pr);
        draft.kind("pr");
    }
    if !draft.commits.is_empty() {
        draft.kind("commit");
    }
    match draft.items.first() {
        Some(&primary) => {
            let item = &items[primary];
            draft.entry.title = item.title.clone();
            draft.entry.standing = Some(item.standing);
            draft.entry.status = Some(item.status);
        }
        None => draft.entry.title = draft.commits.first().map(|&c| commits[c].subject()).unwrap_or_default(),
    }
    for i in draft.items.clone() {
        let item = &items[i];
        draft.kind(item.kind);
        draft.concerns.extend(item.evidence.iter().cloned());
        draft.concerns.extend(item.file.clone());
    }
    draft.concerns.extend(changed.iter().cloned());
    // What the entry is about first, then the rest.
    changed.sort();
    changed.dedup();
    let own: BTreeSet<&str> = draft
        .items
        .iter()
        .chain(&draft.about)
        .flat_map(|&i| items[i].evidence.iter().map(String::as_str).chain(items[i].file.as_deref()))
        .collect();
    changed.sort_by_key(|path| !own.contains(path.as_str()));
    draft.entry.more_files = changed.len().saturating_sub(MAX_FILES);
    changed.truncate(MAX_FILES);
    draft.entry.files = changed;
    draft.entry.more_sources = sources.len().saturating_sub(MAX_SOURCES);
    sources.truncate(MAX_SOURCES);
    draft.entry.sources = sources;
}

/// Whether `path` is one of `paths` or under one of them.
fn under(path: &str, paths: &[String]) -> bool {
    paths.iter().any(|wanted| path.strip_prefix(wanted).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
}

/// One line of at most [`MAX_TITLE`] characters.
fn clip(text: &str) -> String {
    let line: String = text.trim().chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if line.chars().count() <= MAX_TITLE {
        return line;
    }
    format!("{}…", line.chars().take(MAX_TITLE).collect::<String>().trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_checked_and_round_trip() {
        for date in ["1970-01-01", "2000-02-29", "2026-12-31", "2027-03-01"] {
            assert_eq!(date_of(seconds_of(date).unwrap()), date);
        }
        for bad in ["2026-13-01", "2026-02-29", "2026-1-01", "-n 5", "yesterday", "2026/01/01", "２０２６-01-01"] {
            assert_eq!(seconds_of(bad), None, "{bad}");
        }
        assert_eq!(written("2026-01-02T03:04:05Z", i64::MAX), seconds_of("2026-01-02").map(|d| d + 11_045));
        assert_eq!(written("2999-01-01", 0), None, "the future has not happened");
    }

    #[test]
    fn subjects_name_pull_requests_and_nobody() {
        let commit = |summary: &str| Commit {
            revision: RevisionSummary {
                id: Revision("a".repeat(40)),
                parents: Vec::new(),
                committed: 0,
                summary: summary.into(),
                changes: Vec::new(),
                off_branch: false,
            },
            prefix: String::new(),
            changes: Vec::new(),
            walked: true,
        };
        let merge = commit("Merge pull request #12 from someone/branch");
        assert_eq!((merge.pr(), merge.subject()), (Some(12), "Merge pull request #12".into()));
        assert_eq!(commit("feat: x (#7)").pr(), Some(7));
        assert_eq!(commit("Merged PR 9: x").pr(), Some(9));
        assert_eq!(commit("see (#7) and more").pr(), None);
        assert_eq!(
            commit("thanks jane.doe+x@mail.example.org, @types/node 1.2@3").subject(),
            "thanks [address], @types/node 1.2@3"
        );
    }
}
