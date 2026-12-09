//! What a memory records as engineering knowledge (ADR 0027): the `brok_` keys
//! of its front matter, and what brok works out from them.
//!
//! Shared memories arrive with a clone and agents save memories, so no key of a
//! file can say that the user confirmed it. brok computes the [`Standing`] from
//! where the file is, and what a file says can only lower it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use serde_yaml_ng::Value;

use crate::memory::{Memory, Scope, is_id, mask_reference};
use crate::signals::Signal;
use crate::workspace::dunce_canonicalize;

/// The version of these keys this brok knows. brok writes it only next to
/// another of them, and never replaces a file with a higher one.
pub const SCHEMA: u32 = 1;

pub(crate) const SCHEMA_KEY: &str = "brok_schema";
pub(crate) const ORIGIN_KEY: &str = "brok_origin";
pub(crate) const STATUS_KEY: &str = "brok_status";
pub(crate) const VERIFIED_KEY: &str = "brok_verified";
pub(crate) const SUPERSEDES_KEY: &str = "brok_supersedes";
pub(crate) const RELATES_KEY: &str = "brok_relates_to";
pub(crate) const EVIDENCE_KEY: &str = "brok_evidence";
/// The keys that say something about an item (all of them but the version).
pub(crate) const RECORD_KEYS: [&str; 6] =
    [ORIGIN_KEY, STATUS_KEY, VERIFIED_KEY, SUPERSEDES_KEY, RELATES_KEY, EVIDENCE_KEY];

/// `brok_origin` of what an agent or a heuristic wrote.
pub(crate) const INFERRED: &str = "inferred";
/// `brok_origin` of what was copied from a repository.
pub(crate) const REPOSITORY: &str = "repository";

/// Longest reference kept: a reference names something, it holds no content.
const MAX_REFERENCE_BYTES: usize = 1024;

/// How far an item can be relied on, worked out by brok. The order matters: an
/// item can retire another only with at least its standing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Standing {
    /// An agent or a heuristic wrote it, or the file cannot be trusted to say.
    Suggestion,
    /// It came with a repository.
    Repository,
    /// In a folder of yours, written or accepted by a person.
    Confirmed,
}

/// Where an item is in its life. The order matters: each asks for more caution
/// than the one before it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// In use.
    #[default]
    Active,
    /// Somebody should look at it again.
    NeedsReview,
    /// Out of date.
    Stale,
    /// Another item replaced it.
    Superseded,
}

impl Status {
    /// The value as it is written.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::NeedsReview => "needs-review",
            Self::Stale => "stale",
            Self::Superseded => "superseded",
        }
    }
}

/// The types of evidence brok writes. Others are kept and shown as they are.
pub const EVIDENCE_TYPES: [&str; 7] = ["file", "symbol", "commit", "pr", "test", "doc", "memory"];

/// Most evidence brok writes in one item, and checks when reading one.
pub const MAX_EVIDENCE: usize = 32;

/// Whether what a piece of evidence names is still there. Worked out when
/// reading, never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EvidenceState {
    /// It is where the reference says.
    Resolved,
    /// It was found somewhere else.
    Moved,
    /// It was not found, or brok does not look there.
    Unresolved,
}

/// What reading a piece of evidence found. Empty when brok did not check it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Resolution {
    /// Absent when brok did not or cannot check (`pr`, a type it does not know).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<EvidenceState>,
    /// Where it is now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// First line there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    /// Last line there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    /// Whether it differs from the fingerprint. Absent without one to compare.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed: Option<bool>,
    /// Why, when there is something to say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The hash of what is there now, when `changed` is true.
    #[serde(skip)]
    pub found: Option<String>,
    /// `unresolved` only because brok could not look, not because it is gone.
    #[serde(skip)]
    pub unknown: bool,
    /// A commit that is not in the history of the current branch.
    #[serde(skip)]
    pub off_branch: bool,
}

/// A link from an item to code, a commit or a document: `<type>:<target>`,
/// optionally followed by ` @<algorithm>:<hex>`. It names something and holds
/// none of its content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Evidence {
    /// `file`, `symbol`, `commit`, `pr`, `test`, `doc`, `memory`, or a type
    /// this brok does not know.
    #[serde(rename = "type")]
    pub kind: String,
    /// What it points at.
    pub target: String,
    /// `<algorithm>:<hex>` of what it pointed at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// What reading it found.
    #[serde(flatten)]
    pub resolution: Resolution,
}

impl Evidence {
    /// `<type>:<target>`, without the fingerprint.
    pub fn reference(&self) -> String {
        format!("{}:{}", self.kind, self.target)
    }

    /// The workspace path the target names, and what in it.
    pub fn parts(&self) -> (Option<&str>, Option<&str>) {
        parts(&self.kind, &self.target)
    }

    /// The reference and what reading it found, as text shows it.
    pub fn describe(&self) -> String {
        let found = &self.resolution;
        let place = found.path.as_deref().map(|path| match (found.start_line, found.end_line) {
            (Some(start), Some(end)) if end > start => format!("{path}:{start}-{end}"),
            (Some(start), _) => format!("{path}:{start}"),
            _ => path.to_owned(),
        });
        let mut said = Vec::new();
        match found.state {
            Some(EvidenceState::Resolved) => match place {
                // A file reference already says where.
                Some(place) if self.kind != "file" => said.push(format!("resolved at {place}")),
                _ => said.push("resolved".to_owned()),
            },
            Some(EvidenceState::Moved) => {
                said.push(place.map_or_else(|| "moved".to_owned(), |place| format!("moved to {place}")));
            }
            Some(EvidenceState::Unresolved) => said.push("unresolved".to_owned()),
            None => {}
        }
        if found.changed == Some(true) {
            said.push("changed since linked".to_owned());
        }
        said.extend(found.detail.clone());
        if said.is_empty() { self.reference() } else { format!("{} ({})", self.reference(), said.join(", ")) }
    }
}

/// The path and the fragment of a target: `src/a.rs#L1-2`, `src/a.rs#name`.
/// A symbol may be named alone.
fn parts<'t>(kind: &str, target: &'t str) -> (Option<&'t str>, Option<&'t str>) {
    match kind {
        // A `#` of a file name is not a range.
        "file" => match target.rsplit_once('#') {
            Some((path, range)) if lines_of(range).is_some() => (Some(path), Some(range)),
            _ => (Some(target), None),
        },
        "doc" | "test" => match target.split_once('#') {
            Some((path, fragment)) => (Some(path), Some(fragment)),
            None => (Some(target), None),
        },
        "symbol" => match target.split_once('#') {
            Some((path, name)) => (Some(path), Some(name)),
            None => (None, Some(target)),
        },
        _ => (None, None),
    }
}

/// The workspace path `<kind>:<target>` names, if it names one.
pub fn path_of<'t>(kind: &str, target: &'t str) -> Option<&'t str> {
    parts(kind, target).0
}

/// The first and last line of a range: `L10`, `L10-40` or `L10-L40`.
pub fn lines_of(range: &str) -> Option<(u32, u32)> {
    let range = range.strip_prefix('L')?;
    let (start, end) = match range.split_once('-') {
        Some((start, end)) => (start, end.strip_prefix('L').unwrap_or(end)),
        None => (range, range),
    };
    let number = |text: &str| text.bytes().all(|b| b.is_ascii_digit()).then(|| text.parse::<u32>().ok()).flatten();
    let (start, end) = (number(start)?, number(end)?);
    (start >= 1 && end >= start).then_some((start, end))
}

/// Whether `commit` is a hash of a commit, whole or abbreviated. Nothing else
/// is looked up: no name, and nothing git could take for an option.
pub fn is_commit_hash(commit: &str) -> bool {
    (4..=64).contains(&commit.len()) && commit.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Evidence as a person or an agent gives it, in the form brok writes:
/// `<type>:<target>`, with an optional ` @<algorithm>:<hex>`. A path alone,
/// also as `src/a.rs:10-40`, is a `file`. Errors say what is wrong.
pub fn normalize_evidence(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.len() > MAX_REFERENCE_BYTES || text.chars().any(char::is_control) {
        return Err("evidence is one line that names something, not a copy of it".into());
    }
    let (reference, fingerprint) = match FINGERPRINT.captures(text) {
        Some(found) => (found.get(1).map_or("", |m| m.as_str()), Some(found[2].to_owned())),
        None => (text, None),
    };
    // Said without the text, which may hold a secret.
    let wrong = |why: &str| Err(format!("evidence is not usable: {why}"));
    let (kind, target) = match reference.split_once(':') {
        Some((kind, target)) if EVIDENCE_TYPES.contains(&kind) => (kind, target.trim()),
        Some((kind, rest)) if TYPE_NAME.is_match(kind) && lines_of(&format!("L{rest}")).is_none() => {
            return wrong(&format!("the types are {}", EVIDENCE_TYPES.join(", ")));
        }
        _ => ("file", reference),
    };
    if target.is_empty() {
        return wrong("it names nothing");
    }
    let target = match kind {
        "file" => {
            let (path, range) = match RANGE.captures(target) {
                Some(found) => {
                    let end = found.get(3).map_or(&found[2], |m| m.as_str());
                    let Some((start, end)) = lines_of(&format!("L{}-{end}", &found[2])) else {
                        return wrong("a line range goes from 1 up, as `#L10-40`");
                    };
                    let range = if start == end { format!("#L{start}") } else { format!("#L{start}-{end}") };
                    (found.get(1).map_or("", |m| m.as_str()), range)
                }
                None => (target, String::new()),
            };
            format!("{}{range}", workspace_path(path)?)
        }
        "doc" | "test" | "symbol" => match target.split_once('#') {
            Some((_, "")) => return wrong("nothing follows `#`"),
            Some((path, fragment)) => format!("{}#{fragment}", workspace_path(path)?),
            None if kind != "symbol" => workspace_path(target)?,
            None if target.contains('/') => return wrong("a symbol in a file is `symbol:path#name`"),
            None => target.to_owned(),
        },
        "commit" if is_commit_hash(target) => target.to_ascii_lowercase(),
        "commit" => return wrong("a commit is its hash (`git rev-parse --short HEAD`)"),
        "memory" if parse_reference(target).is_some() => target.to_owned(),
        "memory" => return wrong("a memory is `memory:<id>` or `memory:<scope>:<id>`"),
        _ => target.to_owned(),
    };
    let fingerprint = fingerprint.map(|f| format!(" @{f}")).unwrap_or_default();
    Ok(mask_reference(&format!("{kind}:{target}{fingerprint}")))
}

/// A path of the workspace with `/`, without `.` segments.
fn workspace_path(path: &str) -> Result<String, String> {
    let path = path.trim().replace('\\', "/");
    let wrong = |why: &str| Err(format!("evidence is not usable: {why}"));
    if leaves_workspace(&path) {
        return wrong("a path is relative to the workspace: not absolute and without `..`");
    }
    if path.ends_with('/') {
        return wrong("a path names a file, not a folder");
    }
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty() && *part != ".").collect();
    if parts.is_empty() {
        return wrong("it names no file");
    }
    if parts.iter().any(|part| is_private_folder(part)) {
        return wrong("brok does not look into `.git` or `.brokspace`");
    }
    Ok(parts.join("/"))
}

/// Whether evidence never looks into a folder of this name.
pub fn is_private_folder(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git") || name.eq_ignore_ascii_case(crate::workspace::BROKSPACE_DIR)
}

/// What a path inside a root leads to ([`locate_within`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Within {
    /// It is there: with links followed, and as the names under the root.
    There(PathBuf, String),
    /// There is nothing at it.
    Missing,
    /// It does not stay inside, and why.
    Refused(&'static str),
}

/// Looks up `path` (with `/`) under `root`, which has its links followed. It
/// comes from a repository or an agent, so it is walked one folder at a time:
/// nothing past a link that leads out is even asked about, and nothing under
/// `.git` or `.brokspace` is reached.
pub fn locate_within(root: &Path, path: &str) -> Within {
    let outside = "it leads outside the workspace";
    let parts: Vec<&str> = path.split('/').collect();
    let plain = |part: &&str| {
        !matches!(*part, "" | "." | "..") && !part.contains(['\\', ':']) && !part.chars().any(char::is_control)
    };
    if !parts.iter().all(plain) {
        return Within::Refused("not a path inside the workspace");
    }
    // The names under the root, or `None` for a place brok does not look in.
    let inside = |real: &Path| -> Option<String> {
        let rest = real.strip_prefix(root).ok()?;
        let hidden = rest.components().any(|c| is_private_folder(&c.as_os_str().to_string_lossy()));
        (!hidden).then(|| rest.to_string_lossy().replace('\\', "/"))
    };
    let mut at = root.to_path_buf();
    for part in parts {
        if is_private_folder(part) {
            return Within::Refused("brok does not look into `.git` or `.brokspace`");
        }
        at.push(part);
        let Ok(metadata) = std::fs::symlink_metadata(&at) else { return Within::Missing };
        if metadata.file_type().is_symlink() {
            match dunce_canonicalize(&at) {
                Ok(real) if inside(&real).is_some() => at = real,
                _ => return Within::Refused(outside),
            }
        }
    }
    let Ok(real) = dunce_canonicalize(&at) else { return Within::Missing };
    match inside(&real) {
        Some(name) => Within::There(real, name),
        None => Within::Refused(outside),
    }
}

/// What a file says against itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Claim {
    #[default]
    None,
    Repository,
    Suggestion,
}

/// The knowledge fields of a memory. Session records and linked workspaces are
/// not knowledge items: they have no standing and none of the rest.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Knowledge {
    /// How far it can be relied on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standing: Option<Standing>,
    /// Where it is in its life: what the file states, or `superseded`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    /// When it was last confirmed (RFC 3339). Never shown for a suggestion.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified: Option<String>,
    /// Items this one replaces: `<id>` (same scope) or `<scope>:<id>`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<String>,
    /// Items that replace this one. Computed, never stored.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub superseded_by: Vec<String>,
    /// Related items.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub relates_to: Vec<String>,
    /// Links to code, commits and documents.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
    /// Why it should be looked at again, worked out when reading and not
    /// dismissed by the user. Filled by `brok_index`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<Signal>,
    /// When this user last checked it here (their own record, not the file).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_here: Option<String>,
    /// Suggestions that say they replace this one: nothing happens until a
    /// person accepts them.
    #[serde(skip)]
    pub proposed_by: Vec<String>,
    /// The front matter is invalid, so brok does not rewrite the file.
    #[serde(skip)]
    pub broken: bool,
    #[serde(skip)]
    pub(crate) claim: Claim,
    /// A value that decides the standing is not one brok writes.
    #[serde(skip)]
    doubtful: bool,
    /// The file is in a folder of the user, not of a repository.
    #[serde(skip)]
    own: bool,
    #[serde(skip)]
    stated: Status,
}

/// The values of the front matter that make up [`Knowledge`], as found.
#[derive(Debug, Default)]
pub(crate) struct Record {
    pub(crate) origin: Option<Value>,
    pub(crate) status: Option<Value>,
    pub(crate) verified: Option<Value>,
    pub(crate) supersedes: Option<Value>,
    pub(crate) relates_to: Option<Value>,
    pub(crate) evidence: Option<Value>,
    /// `source`, when it is text.
    pub(crate) source: Option<String>,
    /// `source` is something else.
    pub(crate) odd_source: Option<Value>,
}

/// Whether `source` is that of an agent writing over MCP.
pub fn is_agent_source(source: &str) -> bool {
    source.trim().eq_ignore_ascii_case("mcp")
}

fn mentions_agent(value: &Value) -> bool {
    match value {
        Value::String(text) => is_agent_source(text),
        Value::Sequence(items) => items.iter().any(mentions_agent),
        Value::Mapping(map) => map.iter().any(|(key, value)| mentions_agent(key) || mentions_agent(value)),
        Value::Tagged(tagged) => mentions_agent(&tagged.value),
        _ => false,
    }
}

impl Knowledge {
    /// Reads `record`, key by key: a bad value costs that key and is reported
    /// in `warnings`, and it never helps the file. The standing is that of a
    /// file that is not the user's, until [`Self::place`] says otherwise.
    pub(crate) fn read(record: &Record, broken: bool, item: bool, warnings: &mut Vec<String>) -> Self {
        let mut knowledge = Self { broken, ..Self::default() };
        let mut report = |text: &str| {
            if item && !broken {
                warnings.push(text.to_owned());
            }
        };
        let mut claim = Claim::None;
        if broken {
            claim = Claim::Suggestion;
            knowledge.doubtful = true;
            knowledge.stated = Status::NeedsReview;
        }
        match &record.origin {
            None => {}
            Some(Value::String(origin)) if origin == INFERRED => claim = Claim::Suggestion,
            Some(Value::String(origin)) if origin == REPOSITORY => claim = claim.max_of(Claim::Repository),
            Some(_) => {
                claim = Claim::Suggestion;
                knowledge.doubtful = true;
                report("brok_origin is not `inferred` or `repository`: the item counts as a suggestion");
            }
        }
        if record.source.as_deref().is_some_and(is_agent_source) {
            claim = Claim::Suggestion;
        }
        if let Some(odd) = &record.odd_source {
            report("source is not text");
            if mentions_agent(odd) {
                claim = Claim::Suggestion;
                knowledge.doubtful = true;
            }
        }
        knowledge.claim = claim;
        if !item {
            return knowledge;
        }
        knowledge.standing = Some(if claim == Claim::Suggestion { Standing::Suggestion } else { Standing::Repository });
        if broken {
            knowledge.status = Some(knowledge.stated);
            return knowledge;
        }

        knowledge.stated = match &record.status {
            None => Status::Active,
            Some(value) => match value.as_str() {
                Some("active") => Status::Active,
                Some("needs-review") => Status::NeedsReview,
                Some("stale") => Status::Stale,
                Some("superseded") => Status::Superseded,
                _ => {
                    report("brok_status is not `needs-review`, `stale` or `superseded`: read as needs-review");
                    Status::NeedsReview
                }
            },
        };
        knowledge.status = Some(knowledge.stated);
        if let Some(value) = record.verified.as_ref().filter(|v| !v.is_null()) {
            match value.as_str().filter(|date| DATE.is_match(date)) {
                Some(date) if claim != Claim::Suggestion => knowledge.verified = Some(date.to_owned()),
                Some(_) => {}
                None => report("brok_verified is not a date"),
            }
        }
        knowledge.supersedes = references(record.supersedes.as_ref(), SUPERSEDES_KEY, &mut report);
        knowledge.relates_to = references(record.relates_to.as_ref(), RELATES_KEY, &mut report);
        for (number, entry) in entries(record.evidence.as_ref(), EVIDENCE_KEY, &mut report) {
            match entry.and_then(|text| evidence(&text)) {
                Ok(link) => knowledge.evidence.push(link),
                Err(why) => report(&format!("brok_evidence entry {number} is ignored: {why}")),
            }
        }
        knowledge
    }

    /// Says whether the file is in a folder of the user. Only there can an
    /// item that claims nothing against itself be confirmed.
    pub(crate) fn place(&mut self, own: bool) {
        self.own = own;
        if self.standing.is_some() && self.claim == Claim::None {
            self.standing = Some(if own { Standing::Confirmed } else { Standing::Repository });
        }
    }

    /// As it is once a person has accepted it, before [`Self::place`].
    pub(crate) fn accept(&mut self) {
        self.claim = Claim::None;
        self.doubtful = false;
        self.standing = self.standing.map(|_| Standing::Repository);
    }

    /// For an item of a linked workspace or a member: it is not this one's, so
    /// it is never confirmed here.
    pub fn visiting(&mut self) {
        if self.standing == Some(Standing::Confirmed) {
            self.standing = Some(Standing::Repository);
        }
    }

    /// Whether an agent may write over the item: only over a suggestion, and
    /// only over one whose file says so the way brok writes it.
    pub(crate) fn agent_may_replace(&self) -> bool {
        self.standing == Some(Standing::Suggestion) && !self.doubtful && !self.broken
    }

    /// The status the file itself states.
    pub fn stated(&self) -> Status {
        self.stated
    }

    /// What a repository cannot retire: an item in a folder of the user that
    /// was not copied from a repository.
    fn yours(&self) -> bool {
        self.own && self.claim != Claim::Repository
    }

    /// What text shows next to an item. Only what asks for caution: a text is
    /// never said to be confirmed, so a note that imitates a mark can only make
    /// itself look weaker.
    pub fn cautions(&self) -> Vec<&'static str> {
        let suggestion = (self.standing == Some(Standing::Suggestion)).then_some("suggestion");
        let status = self.status.filter(|status| *status != Status::Active).map(Status::as_str);
        suggestion.into_iter().chain(status).collect()
    }
}

impl Claim {
    fn max_of(self, other: Self) -> Self {
        if self == Self::Suggestion { self } else { other }
    }
}

/// Works out which of `items`, all of one workspace, replace which. An item is
/// superseded by another that is not a suggestion and has at least its
/// standing, and a repository never retires what is yours. Nothing is stored.
pub fn relate(items: &mut [&mut Memory]) {
    let mut found: BTreeMap<(Scope, String), Vec<usize>> = BTreeMap::new();
    for (i, item) in items.iter_mut().enumerate() {
        item.knowledge.superseded_by.clear();
        item.knowledge.proposed_by.clear();
        item.knowledge.status = item.knowledge.standing.map(|_| item.knowledge.stated);
        found.entry((item.scope, item.id.clone())).or_default().push(i);
    }
    // (target, replacer's scope and id, whether it counts)
    let mut replaced = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let Some(standing) = item.knowledge.standing else { continue };
        for reference in &item.knowledge.supersedes {
            let Some((scope, id)) = parse_reference(reference) else { continue };
            let targets = found.get(&(scope.unwrap_or(item.scope), id.to_owned()));
            for &target in targets.into_iter().flatten() {
                let other = &items[target].knowledge;
                let Some(its) = other.standing.filter(|_| target != i) else { continue };
                let from = (item.scope, item.id.clone());
                if standing == Standing::Suggestion {
                    replaced.push((target, from, false));
                } else if standing >= its && !(standing == Standing::Repository && other.yours()) {
                    replaced.push((target, from, true));
                }
            }
        }
    }
    for (target, (scope, id), counts) in replaced {
        let item = &mut items[target];
        let reference = if scope == item.scope { id } else { format!("{}:{id}", scope.as_str()) };
        let list = if counts { &mut item.knowledge.superseded_by } else { &mut item.knowledge.proposed_by };
        if !list.contains(&reference) {
            list.push(reference);
        }
        if counts {
            item.knowledge.status = Some(Status::Superseded);
        }
    }
}

/// `<id>` (no scope: that of the item that holds the reference) or
/// `<scope>:<id>`.
pub fn parse_reference(text: &str) -> Option<(Option<Scope>, &str)> {
    let (scope, id) = match text.split_once(':') {
        Some((scope, id)) => (Some(scope.parse::<Scope>().ok()?), id),
        None => (None, text),
    };
    is_id(id).then_some((scope, id))
}

/// The entries of a list property, numbered from 1.
fn entries(
    value: Option<&Value>,
    key: &str,
    report: &mut impl FnMut(&str),
) -> Vec<(usize, Result<String, &'static str>)> {
    match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Sequence(items)) => items
            .iter()
            .enumerate()
            .map(|(i, item)| (i + 1, item.as_str().map(str::to_owned).ok_or("it is not text")))
            .collect(),
        Some(_) => {
            report(&format!("{key} is not a list"));
            Vec::new()
        }
    }
}

fn references(value: Option<&Value>, key: &str, report: &mut impl FnMut(&str)) -> Vec<String> {
    let mut references = Vec::new();
    for (number, entry) in entries(value, key, report) {
        match entry {
            // An id can have the shape of a token: such a one is not echoed.
            Ok(text) if parse_reference(&text).is_some() && mask_reference(&text) == text => references.push(text),
            _ => report(&format!("{key} entry {number} is ignored: it is not `<id>` or `<scope>:<id>`")),
        }
    }
    references
}

static DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\d{4}-\d{2}-\d{2}([T ]\d{2}:\d{2}(:\d{2}(\.\d+)?)?(Z|[+-]\d{2}:?\d{2})?)?$")
        .expect("valid date pattern")
});

static FINGERPRINT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*?) @([a-z0-9-]+:[0-9a-fA-F]+)$").expect("valid fingerprint pattern"));

static TYPE_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_-]*$").expect("valid type pattern"));

static RANGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*?)(?::|#L)(\d+)(?:-L?(\d+))?$").expect("valid range pattern"));

static EVIDENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([a-z][a-z0-9_-]*):(.+?)(?: @([a-z0-9-]+:[0-9a-fA-F]+))?$").expect("valid evidence pattern")
});

/// One evidence string. The reasons for refusing one never quote it.
fn evidence(text: &str) -> Result<Evidence, &'static str> {
    if text.len() > MAX_REFERENCE_BYTES || text.chars().any(char::is_control) {
        return Err("a reference is one line that names something, not a copy of it");
    }
    let masked = mask_reference(text);
    let found = EVIDENCE.captures(masked.trim()).ok_or("it is not `<type>:<target>`")?;
    let (kind, target) = (found[1].to_owned(), found[2].trim().to_owned());
    if target.is_empty() {
        return Err("it is not `<type>:<target>`");
    }
    let path = target.split('#').next().unwrap_or_default();
    // A symbol may be named alone.
    let names_a_path = match kind.as_str() {
        "file" | "test" | "doc" => true,
        "symbol" => target.contains('#') || path.contains('/'),
        _ => false,
    };
    if names_a_path && leaves_workspace(path) {
        return Err("a path is relative to the workspace: not absolute and without `..`");
    }
    let fingerprint = found.get(3).map(|f| f.as_str().to_owned());
    Ok(Evidence { kind, target, fingerprint, resolution: Resolution::default() })
}

fn leaves_workspace(path: &str) -> bool {
    path.starts_with(['/', '\\', '~'])
        || path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic()
        || path.split(['/', '\\']).any(|part| part == "..")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evidence_is_read_as_type_target_and_fingerprint() {
        let read = evidence("file:src/auth.rs#L10-40 @sha256:0aF9").unwrap();
        assert_eq!(
            (read.kind.as_str(), read.target.as_str(), read.fingerprint.as_deref()),
            ("file", "src/auth.rs#L10-40", Some("sha256:0aF9"))
        );
        for text in [
            "symbol:src/auth.rs#verify_token",
            "symbol:verify_token",
            "symbol:auth::TokenKind::Access",
            "commit:1a2b3c4",
            "pr:https://github.com/acme/shop/pull/12",
            "test:tests/auth.rs#rejects_expired_token",
            "doc:docs/My notes.md",
            "memory:shared:20261101-orders",
            "ticket:ABC-1",
        ] {
            let read = evidence(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            assert_eq!(format!("{}:{}", read.kind, read.target), text);
        }
        for text in [
            "",
            "no type",
            "file:",
            "File:src/a.rs",
            "file:/etc/passwd",
            "file:~/notes",
            "file:C:\\x",
            "file:\\\\server\\share",
            "doc:../outside.md",
            "test:a/../../b#t",
            "symbol:../a.rs#x",
            "file:a.rs\nfn main() {}",
        ] {
            assert!(evidence(text).is_err(), "{text:?}");
        }
        assert!(evidence(&format!("file:{}", "a".repeat(2000))).is_err());
    }

    #[test]
    fn secrets_in_evidence_are_masked() {
        let token = "ghp_notarealtokennotarealtokennotreal";
        for text in [format!("pr:https://bob:{token}@x.dev/1"), format!("doc:a.md#api_key={token}")] {
            let read = evidence(&text).unwrap();
            assert!(!read.target.contains("notareal"), "{}", read.target);
        }
    }

    #[test]
    fn evidence_is_written_in_one_form() {
        for (given, written) in [
            ("src/auth.rs", "file:src/auth.rs"),
            ("src/auth.rs:10-40", "file:src/auth.rs#L10-40"),
            ("file:src/auth.rs#L10-L40", "file:src/auth.rs#L10-40"),
            ("file:src/auth.rs:7", "file:src/auth.rs#L7"),
            ("./src\\auth.rs#L5-5", "file:src/auth.rs#L5"),
            ("Makefile:3", "file:Makefile#L3"),
            ("readme:3", "file:readme#L3"),
            ("docs/c#.md", "file:docs/c#.md"),
            ("symbol:verify_token", "symbol:verify_token"),
            ("symbol:auth::Kind::Access", "symbol:auth::Kind::Access"),
            ("symbol:./src/auth.rs#verify_token", "symbol:src/auth.rs#verify_token"),
            ("test:tests/auth.rs#rejects expired", "test:tests/auth.rs#rejects expired"),
            ("commit:1A2B3C4", "commit:1a2b3c4"),
            ("pr:acme/shop#12", "pr:acme/shop#12"),
            ("memory:shared:a-1", "memory:shared:a-1"),
            ("file:a.rs @sha256:0aF9", "file:a.rs @sha256:0aF9"),
        ] {
            let normal = normalize_evidence(given).unwrap_or_else(|e| panic!("{given}: {e}"));
            assert_eq!(normal, written, "{given}");
            assert_eq!(normalize_evidence(&normal).as_deref(), Ok(written), "stable: {given}");
            assert!(evidence(&normal).is_ok(), "{given}");
        }
        for given in [
            "",
            "file:",
            "ticket:ABC-1",
            "/etc/passwd",
            "~/notes",
            "C:\\x",
            "../outside.rs",
            "src/../../x",
            "file:.git/config",
            "doc:a/.Brokspace/memory/x.md",
            "src/",
            "src/a.rs:0",
            "src/a.rs:9-2",
            "symbol:src/a.rs",
            "symbol:a.rs#",
            "commit:HEAD",
            "commit:--output=x",
            "commit:abc",
            "memory:../x",
            "file:a.rs\nfn main() {}",
        ] {
            assert!(normalize_evidence(given).is_err(), "{given:?}");
        }
        let token = "ghp_notarealtokennotarealtokennotreal";
        let masked = normalize_evidence(&format!("pr:https://bob:{token}@x.dev/1")).unwrap();
        assert!(!masked.contains("notareal"), "{masked}");
        assert!(!normalize_evidence(&format!("{token}:x y")).unwrap_err().contains("notareal"));
    }

    #[test]
    fn references_are_an_id_with_an_optional_scope() {
        assert_eq!(parse_reference("a-1"), Some((None, "a-1")));
        assert_eq!(parse_reference("shared:a_1"), Some((Some(Scope::Shared), "a_1")));
        for text in ["", "a.md", "../a", "Shared:a", "link:a", "shared:", "a b", "shared:private:a"] {
            assert_eq!(parse_reference(text), None, "{text:?}");
        }
    }
}
