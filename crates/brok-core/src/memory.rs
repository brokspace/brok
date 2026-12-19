//! Memories: what Brokspace remembers between sessions.
//!
//! A memory is a Markdown file with a YAML front matter (title, kind, tags,
//! dates, source), so it can be read, edited and reviewed like any other
//! note. The files are the source of truth; search indexes them on the fly.
//! Replacing a memory changes the keys brok owns and carries every other one
//! over (ADR 0027), so a newer brok, Obsidian or a person can add their own.
//! A file brok does not fully understand (invalid front matter, or a newer
//! `brok_schema`) is read but never replaced. How far a memory can be relied
//! on is worked out from where its file is ([`crate::knowledge`]), and an
//! agent writes only suggestions.
//!
//! ```text
//! <state>/memory/<id>.md            private: this workspace, never committed
//! <root>/.brokspace-memory/<id>.md   shared: committed, the team gets it with git
//! <config dir>/memory/<id>.md        global: yours, in every workspace
//! <vault>/<folder>/<id>.md           obsidian: a folder of your Obsidian vault
//! ```
//!
//! `<state>` is the workspace state in the user home,
//! `~/.brokspace/workspaces/<id>/` (ADR 0023).
//!
//! Forgetting a private or global memory moves it to `.forgotten/` next to
//! it (nothing is lost by mistake); a shared one is deleted, git keeps its
//! history. Secrets (API keys, tokens, private keys, passwords) are masked
//! before anything is written.
//!
//! The vault is the user's, while `brok.yml` and the shared memories are the
//! repository's. So export replaces only notes it wrote and nobody edited
//! since, and a vault inside the project is written only after the user agreed.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{BrokConfig, ObsidianNames};
use crate::error::{CoreError, Result};
use crate::isolation::Isolation;
use crate::knowledge::{
    self, Claim, EVIDENCE_KEY, INFERRED, Knowledge, MAX_EVIDENCE, ORIGIN_KEY, RECORD_KEYS, RELATES_KEY, REPOSITORY,
    Record, SCHEMA, SCHEMA_KEY, STATUS_KEY, SUPERSEDES_KEY, Standing, Status, VERIFIED_KEY, is_agent_source,
};
use crate::workspace::WorkspacePaths;

/// Folder, next to the memories, where forgotten ones are moved.
pub const FORGOTTEN_DIR: &str = ".forgotten";
/// Longest body kept, in bytes (a memory is a note, not a document).
pub const MAX_BODY_BYTES: usize = 64 * 1024;

/// Where a memory lives, which decides who sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// This workspace, on this machine.
    Private,
    /// This workspace, for everyone who clones it.
    Shared,
    /// Every workspace of this user.
    Global,
    /// A folder of the user's Obsidian vault (`memory.obsidian`).
    Obsidian,
}

impl Scope {
    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Shared => "shared",
            Self::Global => "global",
            Self::Obsidian => "obsidian",
        }
    }
}

impl std::str::FromStr for Scope {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "private" => Ok(Self::Private),
            "shared" => Ok(Self::Shared),
            "global" => Ok(Self::Global),
            "obsidian" => Ok(Self::Obsidian),
            other => Err(format!("unknown scope `{other}` (private, shared, global or obsidian)")),
        }
    }
}

/// What a memory records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Anything worth keeping.
    #[default]
    Note,
    /// A decision and why it was taken.
    Decision,
    /// A fact about the code, the system or the team.
    Fact,
    /// A summary of a working session (saved by editor extensions).
    Session,
    /// Where work stopped and what comes next.
    Handoff,
    /// A linked workspace (from `workspace.links`, never a file).
    Link,
}

impl Kind {
    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Decision => "decision",
            Self::Fact => "fact",
            Self::Session => "session",
            Self::Handoff => "handoff",
            Self::Link => "link",
        }
    }
}

impl std::str::FromStr for Kind {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "note" => Ok(Self::Note),
            "decision" => Ok(Self::Decision),
            "fact" => Ok(Self::Fact),
            "session" => Ok(Self::Session),
            "handoff" => Ok(Self::Handoff),
            other => Err(format!("unknown kind `{other}` (note, decision, fact, session or handoff)")),
        }
    }
}

/// Longest file name (without `.md`) made from a title.
const MAX_NAME_CHARS: usize = 80;
/// Titles shorter than this are too common to count as a mention.
const MIN_MENTION_CHARS: usize = 8;
/// Most related memories linked from one note.
const MAX_RELATED: usize = 5;
/// Most mentioned files listed in one note.
const MAX_FILES: usize = 10;

/// What `export_to_obsidian` did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Export {
    /// Notes created or updated.
    pub written: usize,
    /// Notes already up to date.
    pub unchanged: usize,
    /// Notes left alone although the memory is newer: export did not write
    /// them, or they were edited since.
    pub kept: Vec<PathBuf>,
}

/// A memory a person is asked to accept ([`MemoryDirs::review`]).
#[derive(Debug, Clone)]
pub struct Review {
    /// As it is now.
    pub memory: Memory,
    /// What it supersedes once accepted.
    pub replaces: Vec<Memory>,
    /// It also moves to the global memories.
    pub to_global: bool,
    /// Evidence that changed, as it was found when shown (`<type>:<target>`,
    /// with its new fingerprint): accepting writes these in its place.
    pub renew: Vec<String>,
    /// The file as shown.
    text: String,
}

/// A memory being copied into the vault by `export_to_obsidian`.
struct Copied {
    created: String,
    updated: String,
    /// The folder it comes from, hashed (see [`short_hash`]).
    origin: String,
    /// The `brok_` keys of the copy: what the source records, and a claim that
    /// keeps the copy from standing higher than the source does.
    record: BTreeMap<String, serde_yaml_ng::Value>,
    /// That of the source.
    standing: Option<Standing>,
}

/// One memory.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Memory {
    /// Unique within its scope: the file name without `.md`, or the `id` property of an Obsidian note.
    pub id: String,
    /// One line summary.
    pub title: String,
    /// What it records.
    pub kind: Kind,
    /// Where it lives.
    pub scope: Scope,
    /// Free-form labels.
    pub tags: Vec<String>,
    /// Creation time (RFC 3339, UTC).
    pub created: String,
    /// Last change (RFC 3339, UTC).
    pub updated: String,
    /// Who wrote it (`cli`, `ide`, `mcp`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Markdown body.
    pub body: String,
    /// The file.
    pub path: PathBuf,
    /// Standing, status and the other fields of ADR 0027.
    #[serde(flatten)]
    pub knowledge: Knowledge,
    /// What is wrong with the file. brok does not rewrite one whose front
    /// matter is invalid ([`Knowledge::broken`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// What to remember.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewMemory {
    /// Replaces the memory with this id in the same scope (keeping its
    /// creation time) instead of creating one.
    pub id: Option<String>,
    /// One line summary.
    pub title: String,
    /// Markdown body.
    pub body: String,
    /// What it records. `None` means the caller did not choose: a note, or
    /// the kind of the replaced memory when it is one brok does not know.
    pub kind: Option<Kind>,
    /// Free-form labels.
    pub tags: Vec<String>,
    /// Who writes it. `mcp` is an agent: what it writes is a suggestion.
    pub source: Option<String>,
    /// References of items this one replaces. `None` keeps those of the
    /// replaced memory.
    pub supersedes: Option<Vec<String>>,
    /// References of related items. `None` keeps those of the replaced memory.
    pub relates_to: Option<Vec<String>>,
    /// Links to code, commits and documents ([`knowledge::normalize_evidence`]).
    /// `None` keeps those of the replaced memory.
    pub evidence: Option<Vec<String>>,
}

/// Front matter as brok writes it.
#[derive(Debug, Serialize)]
struct Front {
    title: String,
    /// A [`Kind`], or a value brok does not know, carried over.
    kind: serde_yaml_ng::Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    created: String,
    updated: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    /// Kept in Obsidian notes, whose file may be named after the title or renamed by the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    /// Other names of an Obsidian note, so `[[id]]` links reach it.
    #[serde(skip_serializing_if = "serde_yaml_ng::Value::is_null")]
    aliases: serde_yaml_ng::Value,
    /// Wikilinks to related memories (Obsidian draws them in the graph).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    related: Vec<String>,
    /// Workspace files the note mentions.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    files: Vec<String>,
    /// Set by export on its copies, `<origin>-<content>` (two short hashes):
    /// while the content still matches, export may replace the note.
    #[serde(skip_serializing_if = "Option::is_none")]
    brok_export: Option<String>,
    /// Keys brok does not own in this scope: kept when it rewrites the file.
    #[serde(flatten)]
    extra: BTreeMap<String, serde_yaml_ng::Value>,
}

/// The front matter keys brok reads. The others are skipped, so no value of
/// theirs can make it ignore these.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Known {
    title: String,
    #[serde(deserialize_with = "kind_or_note")]
    kind: Kind,
    tags: Vec<String>,
    created: String,
    updated: String,
    source: Option<String>,
    /// Only meant in Obsidian notes; elsewhere it is the user's, in any shape.
    #[serde(deserialize_with = "text_or_none")]
    id: Option<String>,
    #[serde(deserialize_with = "present")]
    brok_origin: Option<serde_yaml_ng::Value>,
    #[serde(deserialize_with = "present")]
    brok_status: Option<serde_yaml_ng::Value>,
    #[serde(deserialize_with = "present")]
    brok_verified: Option<serde_yaml_ng::Value>,
    #[serde(deserialize_with = "present")]
    brok_supersedes: Option<serde_yaml_ng::Value>,
    #[serde(deserialize_with = "present")]
    brok_relates_to: Option<serde_yaml_ng::Value>,
    #[serde(deserialize_with = "present")]
    brok_evidence: Option<serde_yaml_ng::Value>,
    /// `source` when it is not text.
    #[serde(skip)]
    odd_source: Option<serde_yaml_ng::Value>,
    /// Keys read one by one that had a value brok cannot use.
    #[serde(skip)]
    bad: Vec<&'static str>,
    /// The front matter could not be read at all, so it says nothing of itself.
    #[serde(skip)]
    unread: bool,
}

/// A key with an empty value is there, unlike a missing one.
fn present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<serde_yaml_ng::Value>, D::Error> {
    serde_yaml_ng::Value::deserialize(deserializer).map(Some)
}

/// A kind brok does not know reads as a note.
fn kind_or_note<'de, D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Kind, D::Error> {
    Ok(Kind::deserialize(serde_yaml_ng::Value::deserialize(deserializer)?).unwrap_or_default())
}

fn text_or_none<'de, D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Option<String>, D::Error> {
    Ok(scalar(&serde_yaml_ng::Value::deserialize(deserializer)?))
}

fn scalar(value: &serde_yaml_ng::Value) -> Option<String> {
    use serde_yaml_ng::Value;
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The keys of a front matter. When one has a value of the wrong type, they are
/// read one by one: it costs that key, not the file.
fn known(yaml: &str) -> Known {
    use serde_yaml_ng::Value;
    if let Ok(known) = serde_yaml_ng::from_str::<Known>(yaml) {
        return known;
    }
    let map = match serde_yaml_ng::from_str::<Value>(yaml) {
        Ok(Value::Mapping(map)) => map,
        // A list or a line of text has no keys.
        Ok(_) => return Known::default(),
        Err(_) => return Known { unread: true, ..Known::default() },
    };
    let mut known = Known::default();
    let take = |key: &str| map.get(key).cloned();
    for (key, field) in [("title", &mut known.title), ("created", &mut known.created), ("updated", &mut known.updated)]
    {
        match take(key) {
            None | Some(Value::Null) => {}
            Some(value) => match scalar(&value) {
                Some(text) => *field = text,
                None => known.bad.push(key),
            },
        }
    }
    known.kind = take("kind").and_then(|kind| Kind::deserialize(kind).ok()).unwrap_or_default();
    match take("tags") {
        // Text is how Obsidian accepts tags too: not read here, as before.
        None | Some(Value::Null | Value::String(_)) => {}
        Some(value) => match Vec::<String>::deserialize(value) {
            Ok(tags) => known.tags = tags,
            Err(_) => known.bad.push("tags"),
        },
    }
    match take("source") {
        None | Some(Value::Null) => {}
        Some(value) => match scalar(&value) {
            Some(text) => known.source = Some(text),
            None => known.odd_source = Some(value),
        },
    }
    known.id = take("id").as_ref().and_then(scalar);
    known.brok_origin = take(ORIGIN_KEY);
    known.brok_status = take(STATUS_KEY);
    known.brok_verified = take(VERIFIED_KEY);
    known.brok_supersedes = take(SUPERSEDES_KEY);
    known.brok_relates_to = take(RELATES_KEY);
    known.brok_evidence = take(EVIDENCE_KEY);
    known
}

/// The [`Knowledge`] of a front matter, adding what is wrong with its keys to
/// `warnings`. `item` is false for a session record.
fn knowledge_of(front: &mut Known, broken: bool, item: bool, warnings: &mut Vec<String>) -> Knowledge {
    if !broken {
        warnings.extend(front.bad.iter().map(|key| format!("{key} has a value brok cannot read")));
    }
    let record = Record {
        origin: front.brok_origin.take(),
        status: front.brok_status.take(),
        verified: front.brok_verified.take(),
        supersedes: front.brok_supersedes.take(),
        relates_to: front.brok_relates_to.take(),
        evidence: front.brok_evidence.take(),
        source: front.source.clone(),
        odd_source: front.odd_source.take(),
    };
    Knowledge::read(&record, broken || front.unread, item, warnings)
}

/// The status the text of a memory file states, for a version of it read from
/// history: `active` when it states none, `needs-review` for a value brok does
/// not know, `None` when its front matter is not valid.
pub fn stated_status(text: &str) -> Option<&'static str> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n");
    if front_matter_problem(&text).is_some() {
        return None;
    }
    let status = split_front_matter(&text).and_then(|(yaml, _)| known(yaml).brok_status);
    let Some(status) = status else { return Some(Status::Active.as_str()) };
    let named = [Status::Active, Status::Stale, Status::Superseded]
        .into_iter()
        .find(|named| status.as_str() == Some(named.as_str()));
    Some(named.unwrap_or(Status::NeedsReview).as_str())
}

/// The memory folders of a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryDirs {
    /// The workspace root. What is under it is the repository's, whatever the
    /// scope, so nothing there is ever confirmed.
    pub project: PathBuf,
    /// `memory/` of the workspace state (`~/.brokspace/workspaces/<id>/`).
    pub private: PathBuf,
    /// `private` is in the project and the user has not agreed (`brok trust`)
    /// that git commits what is saved there.
    pub private_unapproved: bool,
    /// `.brokspace-memory/`
    pub shared: PathBuf,
    /// `<config dir>/memory/`, when global memories are enabled.
    pub global: Option<PathBuf>,
    /// `<vault>/<folder>/`, when an Obsidian vault is configured and exists.
    pub obsidian: Option<PathBuf>,
    /// How new notes in the vault are named (`memory.obsidian.names`).
    pub obsidian_names: ObsidianNames,
    /// The vault is configured as read only, so the `obsidian` scope cannot be written.
    pub obsidian_read_only: bool,
    /// The workspace is isolated: no global memories and no vault.
    pub isolated: bool,
    /// For a vault inside the project, where its notes must be: the repository
    /// can commit links, which do not lead brok anywhere else.
    pub obsidian_within: Option<PathBuf>,
    /// A folder of the vault that the user has not agreed to (`brok trust`):
    /// the `obsidian` scope is not written until then.
    pub obsidian_unapproved: Option<String>,
}

impl MemoryDirs {
    /// The folders of a workspace, as configured.
    pub fn of(paths: &WorkspacePaths, config: &BrokConfig) -> Self {
        let isolated = Isolation::read(paths, config).on();
        Self {
            isolated,
            project: paths.root.clone(),
            private: paths.memory.clone(),
            private_unapproved: crate::state::unapproved_folder(paths, "memory").is_some_and(|f| f == paths.memory),
            shared: paths.shared_memory.clone(),
            global: (config.memory.global && !isolated).then(global_dir).flatten(),
            obsidian: obsidian_dir(paths, config),
            obsidian_names: config.memory.obsidian.names,
            obsidian_read_only: config.memory.obsidian.read_only,
            obsidian_within: obsidian_within(paths, config),
            obsidian_unapproved: unapproved_vault(paths, config),
        }
    }

    /// Folder of a scope.
    pub fn dir(&self, scope: Scope) -> Result<&Path> {
        match scope {
            Scope::Private => Ok(&self.private),
            Scope::Shared => Ok(&self.shared),
            Scope::Global | Scope::Obsidian if self.isolated => Err(CoreError::Config(
                "this workspace is isolated: global memories and the Obsidian vault are off (`brok status` says who \
                 turned it on); save to the private or shared scope"
                    .into(),
            )),
            Scope::Global => self.global.as_deref().ok_or_else(|| {
                CoreError::Config("global memories are off (memory.global) or the config directory is unknown".into())
            }),
            Scope::Obsidian if self.obsidian_read_only => Err(CoreError::Config(
                "the Obsidian vault is read only (memory.obsidian.read_only): save to another scope, or write in Obsidian"
                    .into(),
            )),
            Scope::Obsidian if self.obsidian_unapproved.is_some() => Err(CoreError::Config(format!(
                "you have not approved {} as the Obsidian vault of brok.yml on this machine, so nothing is written \
                 there: run `brok trust` to see what it asks for",
                self.obsidian_unapproved.as_deref().unwrap_or_default()
            ))),
            Scope::Obsidian => self.obsidian.as_deref().ok_or_else(|| {
                CoreError::Config(
                    "no Obsidian vault: set memory.obsidian.vault in brok.yml to an existing vault folder \
                     (is the vault's sync folder mounted?)"
                        .into(),
                )
            }),
        }
    }

    /// Every folder with its scope.
    pub fn all(&self) -> Vec<(Scope, &Path)> {
        let mut dirs = vec![(Scope::Private, self.private.as_path()), (Scope::Shared, self.shared.as_path())];
        if let Some(global) = &self.global {
            dirs.push((Scope::Global, global.as_path()));
        }
        if let Some(obsidian) = &self.obsidian {
            dirs.push((Scope::Obsidian, obsidian.as_path()));
        }
        dirs
    }

    /// Every memory, most recently updated first.
    pub fn list(&self) -> Vec<Memory> {
        let mut memories: Vec<Memory> = self.all().into_iter().flat_map(|(scope, dir)| self.load(scope, dir)).collect();
        knowledge::relate(&mut memories.iter_mut().collect::<Vec<_>>());
        memories.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
        memories
    }

    /// The memory with `id`, in `scope` or, when none is given, the first
    /// scope that has it (private, shared, global).
    pub fn find(&self, id: &str, scope: Option<Scope>) -> Option<Memory> {
        if !is_id(id) {
            return None;
        }
        self.matches(id, scope).into_iter().next().map(|found| self.related(found))
    }

    /// The memory with `id` of each scope that has one.
    fn matches(&self, id: &str, scope: Option<Scope>) -> Vec<Memory> {
        self.all()
            .into_iter()
            .filter(|(s, _)| scope.is_none_or(|wanted| wanted == *s))
            .filter_map(|(s, dir)| self.find_here(dir, s, id))
            .collect()
    }

    /// `memory` with what the others say about it.
    fn related(&self, memory: Memory) -> Memory {
        self.list().into_iter().find(|m| m.scope == memory.scope && m.path == memory.path).unwrap_or(memory)
    }

    /// [`load_dir`], without what a link takes out of a vault of the project.
    fn load(&self, scope: Scope, dir: &Path) -> Vec<Memory> {
        let mut memories = load_dir(dir, scope);
        memories.retain(|memory| self.stays(scope, &memory.path));
        for memory in &mut memories {
            place(memory, &self.project);
        }
        memories
    }

    fn find_here(&self, dir: &Path, scope: Scope, id: &str) -> Option<Memory> {
        let mut found = find_in(dir, scope, id).filter(|memory| self.stays(scope, &memory.path))?;
        place(&mut found, &self.project);
        Some(found)
    }

    fn stays(&self, scope: Scope, path: &Path) -> bool {
        scope != Scope::Obsidian || self.obsidian_within.as_deref().is_none_or(|root| is_within(path, root))
    }

    /// Saves a memory in `scope`: a new one, or a replacement when `new.id`
    /// names an existing one. A replacement keeps the front matter keys brok
    /// does not own (not their comments or order). It fails, and changes
    /// nothing, when the file to replace cannot be read, has invalid front
    /// matter or comes from a newer `brok_schema` ([`CoreError::ProtectedMemory`]).
    ///
    /// An agent (source `mcp`) writes suggestions. It replaces only
    /// suggestions, and what it asks to add to the global memories goes to the
    /// private ones: the returned memory says where it is.
    pub fn save(&self, mut scope: Scope, new: NewMemory) -> Result<Memory> {
        if new.source.as_deref().is_some_and(is_agent_source) {
            let id = new.id.as_deref().filter(|id| is_id(id));
            let in_global = |id| !self.matches(id, Some(Scope::Global)).is_empty();
            if scope == Scope::Global && !id.is_some_and(in_global) {
                scope = Scope::Private;
            }
            // An id of another scope would shadow that memory, not replace it.
            if let Some(id) = id {
                let found = self.matches(id, None);
                if !found.is_empty() && !found.iter().any(|m| m.scope == scope) {
                    let there: Vec<&str> = found.iter().map(|m| m.scope.as_str()).collect();
                    return Err(CoreError::ProtectedMemory(format!(
                        "nothing was saved: `{id}` is a memory of the {} scope, not of {}. Pass that scope to replace \
                         it, or leave `id` out",
                        there.join(" and "),
                        scope.as_str()
                    )));
                }
            }
        }
        let saved = self.write(scope, new, None)?.ok_or_else(|| {
            CoreError::Config(
                "a file in the vault already has that name and is another note: use another id, or rename it".into(),
            )
        })?;
        Ok(self.related(saved))
    }

    /// `save`, or a copy made by export, which keeps the dates of its source.
    /// `None` when a note that must not be replaced is in the way.
    fn write(&self, scope: Scope, new: NewMemory, copied: Option<Copied>) -> Result<Option<Memory>> {
        let dir = self.dir(scope)?;
        if leaves_project(dir, dir, scope) {
            return Err(CoreError::Config(format!(
                "{} is a link to a folder outside the project: nothing is read from or written to it",
                dir.display()
            )));
        }
        // Before anything private is written: workspaces from older versions
        // did not keep it out of git.
        if scope == Scope::Private
            && let Some(state) = self.private.parent()
        {
            crate::init::protect_private_files(state)?;
        }
        let title = mask_secrets(new.title.trim());
        if title.is_empty() {
            return Err(CoreError::Config("a memory needs a title".into()));
        }
        let mut body = mask_secrets(new.body.trim());
        if body.len() > MAX_BODY_BYTES {
            let mut end = MAX_BODY_BYTES;
            while !body.is_char_boundary(end) {
                end -= 1;
            }
            body.truncate(end);
            body.push_str("\n\n…");
        }
        let now = now_rfc3339();
        if let Some(id) = new.id.as_deref().filter(|id| !is_id(id)) {
            return Err(CoreError::Config(format!("`{id}` is not a valid memory id (letters, digits, `-` and `_`)")));
        }
        // The note being replaced, wherever its file now is.
        let existing = new.id.as_deref().and_then(|id| self.find_here(dir, scope, id));
        let id = match new.id {
            Some(id) => id,
            None => unique_id(dir, scope, &title, &now),
        };
        let path = match &existing {
            Some(memory) => memory.path.clone(),
            None if scope == Scope::Obsidian && self.obsidian_names == ObsidianNames::Title => {
                dir.join(format!("{}.md", unique_name(dir, &title, &id)))
            }
            None => dir.join(format!("{id}.md")),
        };
        let (created, updated) = match &copied {
            Some(copied) => (copied.created.clone(), copied.updated.clone()),
            None => (existing.as_ref().map_or_else(|| now.clone(), |m| m.created.clone()), now),
        };
        // Tags and the source are written like the title and body, so masked like them.
        let mut tags: Vec<String> = new.tags.iter().map(|t| mask_secrets(t.trim())).filter(|t| !t.is_empty()).collect();
        tags.sort();
        tags.dedup();
        // Whatever is at the path is replaced only if brok understands it. A
        // link out of the project is not read: writing replaces the link.
        let outside = leaves_project(dir, &path, scope) || !self.stays(scope, &path);
        let old = if outside { BTreeMap::new() } else { front_to_replace(&path)? };
        let agent = copied.is_none() && new.source.as_deref().is_some_and(is_agent_source);
        if agent {
            agent_may_write(new.kind, existing.as_ref())?;
        }
        let mut extra = if existing.is_some() { old } else { BTreeMap::new() };
        // The keys brok owns are written anew; every other one is carried over.
        let old_kind = extra.remove("kind");
        for key in ["title", "tags", "created", "updated", "source"] {
            extra.remove(key);
        }
        let unknown_kind = old_kind.filter(|kind| !kind.is_null() && Kind::deserialize(kind.clone()).is_err());
        let kind = match (new.kind, unknown_kind) {
            (None, Some(unknown)) => unknown,
            (chosen, _) => chosen.unwrap_or_default().as_str().into(),
        };
        match &copied {
            Some(copied) => {
                extra.retain(|key, _| !RECORD_KEYS.contains(&key.as_str()) && key != SCHEMA_KEY);
                extra.extend(copied.record.clone());
            }
            None => {
                // Not for what was just confirmed: an agent never keeps it, and
                // a change of the text ends it.
                if agent || existing.as_ref().is_some_and(|m| m.title != title || m.body != body.trim()) {
                    extra.remove(VERIFIED_KEY);
                }
                let claim = existing.as_ref().map(|m| m.knowledge.claim).unwrap_or_default();
                if kind.as_str() != Some(Kind::Session.as_str()) && (agent || claim == Claim::Suggestion) {
                    extra.insert(ORIGIN_KEY.into(), INFERRED.into());
                } else if claim == Claim::Repository {
                    extra.entry(ORIGIN_KEY.into()).or_insert_with(|| REPOSITORY.into());
                }
                if let Some(evidence) = new.evidence {
                    let evidence = checked_evidence(&evidence, scope)?;
                    if evidence.is_empty() {
                        extra.remove(EVIDENCE_KEY);
                    } else if kind.as_str() == Some(Kind::Session.as_str()) {
                        return Err(CoreError::Config("a session record has no evidence".into()));
                    } else {
                        extra.insert(EVIDENCE_KEY.into(), strings(evidence));
                    }
                }
                for (key, references) in [(SUPERSEDES_KEY, new.supersedes), (RELATES_KEY, new.relates_to)] {
                    match references {
                        Some(references) if references.is_empty() => {
                            extra.remove(key);
                        }
                        Some(references) => {
                            checked(&references)?;
                            if scope == Scope::Shared {
                                only_shared(&references)?;
                            }
                            extra.insert(key.into(), strings(references));
                        }
                        None => {}
                    }
                }
            }
        }
        for key in RECORD_KEYS {
            if let Some(value) = extra.get_mut(key) {
                mask_value(value);
            }
        }
        if RECORD_KEYS.iter().any(|key| extra.contains_key(*key)) {
            extra.insert(SCHEMA_KEY.into(), SCHEMA.into());
        }
        let mut front = Front {
            title,
            kind,
            tags,
            created,
            updated,
            source: new.source.map(|source| mask_secrets(&source)),
            id: None,
            aliases: serde_yaml_ng::Value::Null,
            related: Vec::new(),
            files: Vec::new(),
            brok_export: None,
            extra,
        };
        if scope == Scope::Obsidian {
            // Only in the vault are these brok's too.
            front.aliases = front.extra.remove("aliases").unwrap_or_default();
            for key in ["id", "related", "files", "brok_export"] {
                front.extra.remove(key);
            }
            front.id = Some(id.clone());
            let file_stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(&id);
            if file_stem != id && front.aliases.is_null() {
                front.aliases = serde_yaml_ng::Value::Sequence(vec![id.clone().into()]);
            }
            front.related = related_links(&self.load(scope, dir), &id, &front.title, &body, &front.tags);
            front.files = note_files(front.extra.get(EVIDENCE_KEY), &body);
        }
        if scope == Scope::Obsidian {
            // A file of that name, or with another `id`, that is not this
            // memory: never replaced.
            let another = match &existing {
                Some(there) => has_another_id(&there.path, &id),
                None => path.symlink_metadata().is_ok(),
            };
            if another {
                return Ok(None);
            }
            if let Some(copied) = &copied {
                let fresh = serde_yaml_ng::to_string(&front).and_then(|yaml| serde_yaml_ng::from_str(&yaml));
                let mut fresh: BTreeMap<String, serde_yaml_ng::Value> =
                    fresh.map_err(|e| CoreError::Config(e.to_string()))?;
                let content = content_hash(&fresh, &body);
                fresh.retain(|key, _| !RECORD_KEYS.contains(&key.as_str()));
                let plain = content_hash(&fresh, &body);
                let marker = format!("{}-{content}", copied.origin);
                if let Some(there) = &existing
                    && !may_replace(there, &id, copied, (&content, &plain), &marker)?
                {
                    return Ok(None);
                }
                front.brok_export = Some(marker);
            }
        }
        let yaml = serde_yaml_ng::to_string(&front).map_err(|e| CoreError::Config(e.to_string()))?;
        if scope == Scope::Private {
            self.keep_out_of_git(&path)?;
        }
        crate::fsutil::write_atomic(&path, format!("---\n{yaml}---\n\n{body}\n").as_bytes())?;
        read(&path, scope)
            .map(Some)
            .ok_or_else(|| CoreError::Config(format!("{}: cannot read back the memory", path.display())))
    }

    /// Fails when git would commit `file`, a private memory, from a project
    /// whose user has not agreed to that.
    fn keep_out_of_git(&self, file: &Path) -> Result<()> {
        if self.private_unapproved && crate::git::would_commit(file) {
            return Err(CoreError::Config(format!(
                "{} would be committed to git: this repository keeps your private memories in the project. Run \
                 `brok trust` if you want to share them that way, or else check the `!` rules of \
                 .brokspace/.gitignore (`brok doctor` lists files already tracked)",
                file.display()
            )));
        }
        Ok(())
    }

    /// Copies the private and shared memories into the Obsidian folder, keeping
    /// their ids and dates. A note already there and not older is left alone,
    /// so running it again changes nothing. An older one is replaced only when
    /// export wrote it and nobody edited it since. Session records are not
    /// copied. A note brok does not rewrite (see [`Self::save`]) is left as it
    /// is too: the others are copied, then it fails naming each note left.
    pub fn export_to_obsidian(&self) -> Result<Export> {
        let target = self.dir(Scope::Obsidian)?;
        let mut export = Export::default();
        let mut refused = Vec::new();
        let mut sources: Vec<Memory> = [(Scope::Private, &self.private), (Scope::Shared, &self.shared)]
            .into_iter()
            .flat_map(|(scope, dir)| self.load(scope, dir))
            .filter(|m| m.kind != Kind::Session && is_id(&m.id))
            .collect();
        // Oldest first, so later notes can link to earlier ones.
        sources.sort_by(|a, b| a.created.cmp(&b.created).then_with(|| a.id.cmp(&b.id)));
        for memory in sources {
            let there = self.find_here(target, Scope::Obsidian, &memory.id);
            // A broken note has no date to trust, so it is never counted as up to date.
            let current =
                there.as_ref().is_some_and(|there| !there.knowledge.broken && there.updated >= memory.updated);
            let record = match record_to_copy(&memory) {
                Ok(record) => record,
                // What a newer brok records cannot be copied faithfully.
                Err(CoreError::ProtectedMemory(why)) => {
                    if current {
                        export.unchanged += 1;
                    } else {
                        refused.push(why.replacen(" was not replaced: ", " was not exported: ", 1));
                    }
                    continue;
                }
                Err(error) => return Err(error),
            };
            // Up to date, and either marked as an export or a file brok does not
            // rewrite. A copy of an older brok may lack the claim it needs.
            let done = |there: &Memory| {
                !front_to_replace(&there.path).is_ok_and(|front| {
                    !front.contains_key("brok_export")
                        || (record.contains_key(ORIGIN_KEY) && !RECORD_KEYS.iter().any(|key| front.contains_key(*key)))
                })
            };
            if current && there.as_ref().is_some_and(done) {
                export.unchanged += 1;
                continue;
            }
            let in_the_way = there.map_or_else(|| target.join(format!("{}.md", memory.id)), |there| there.path);
            let origin = short_hash(memory.path.parent().unwrap_or(&memory.path).to_string_lossy().as_bytes());
            let new = NewMemory {
                id: Some(memory.id),
                title: memory.title,
                body: memory.body,
                kind: Some(memory.kind),
                tags: memory.tags,
                source: memory.source,
                ..NewMemory::default()
            };
            let standing = memory.knowledge.standing;
            let copied = Copied { created: memory.created, updated: memory.updated, origin, record, standing };
            match self.write(Scope::Obsidian, new, Some(copied)) {
                Ok(Some(_)) => export.written += 1,
                Ok(None) if current => export.unchanged += 1,
                Ok(None) => export.kept.push(in_the_way),
                Err(CoreError::ProtectedMemory(why)) => refused.push(why),
                Err(error) => return Err(error),
            }
        }
        if refused.is_empty() {
            return Ok(export);
        }
        refused.extend(export.kept.iter().map(|path| {
            format!("{} was not replaced: export did not write it, or it was edited since", path.display())
        }));
        Err(CoreError::ProtectedMemory(format!(
            "exported {} memories ({} already up to date), but not these:\n{}",
            export.written,
            export.unchanged,
            refused.join("\n")
        )))
    }

    /// What accepting the memory `id` would do, to show before [`Self::confirm`].
    /// `to_global` also moves it to the global memories. Fails when it cannot
    /// be accepted: more than one scope has the id and none is given, it is a
    /// session record, or brok does not rewrite its file (see [`Self::save`]).
    pub fn review(&self, id: &str, scope: Option<Scope>, to_global: bool) -> Result<Review> {
        let memory = self.one(id, scope)?;
        if memory.knowledge.standing.is_none() {
            return Err(CoreError::Config(format!("`{id}` is a session record: there is nothing to confirm")));
        }
        let dir = self.dir(memory.scope)?;
        if leaves_project(dir, dir, memory.scope) {
            return Err(CoreError::Config(format!("{} is a link to a folder outside the project", dir.display())));
        }
        let to_global = to_global && memory.scope != Scope::Global;
        if to_global {
            let target = self.dir(Scope::Global)?.join(format!("{}.md", memory.id));
            if target.symlink_metadata().is_ok() {
                return Err(CoreError::Config(format!(
                    "{} already exists: forget or rename that global memory first",
                    target.display()
                )));
            }
        }
        front_to_replace(&memory.path)?;
        let text = std::fs::read_to_string(&memory.path).map_err(|e| CoreError::io(&memory.path, e))?;
        let replaces = self.would_replace(&memory, to_global)?;
        Ok(Review { memory, replaces, to_global, renew: Vec::new(), text })
    }

    /// What `memory` supersedes once a person has accepted it.
    fn would_replace(&self, memory: &Memory, to_global: bool) -> Result<Vec<Memory>> {
        let mut all = self.list();
        let Some(item) = all.iter_mut().find(|m| m.scope == memory.scope && m.path == memory.path) else {
            return Ok(Vec::new());
        };
        let mut own = memory.clone();
        if to_global {
            own.path = self.dir(Scope::Global)?.join(format!("{}.md", memory.id));
            own.scope = Scope::Global;
            for reference in &mut item.knowledge.supersedes {
                if !reference.contains(':') {
                    *reference = format!("{}:{reference}", memory.scope.as_str());
                }
            }
        }
        item.scope = own.scope;
        item.knowledge.accept();
        own.knowledge.accept();
        place(&mut own, &self.project);
        item.knowledge.place(own.knowledge.standing == Some(Standing::Confirmed));
        let (scope, id, path) = (item.scope, item.id.clone(), item.path.clone());
        knowledge::relate(&mut all.iter_mut().collect::<Vec<_>>());
        all.retain(|other| {
            let reference = if other.scope == scope { id.clone() } else { format!("{}:{id}", scope.as_str()) };
            other.path != path && other.knowledge.superseded_by.contains(&reference)
        });
        Ok(all)
    }

    /// Accepts the memory a person was shown by [`Self::review`]: removes
    /// `brok_origin` and a `brok_status` of `needs-review` or `stale`, sets
    /// `source` to the confirming client and `brok_verified` to now, and
    /// writes the fingerprints of [`Review::renew`]. In a folder of a repository the standing stays
    /// `repository`: there, reviewing the change is what accepts it. Fails if
    /// the file changed since it was shown.
    pub fn confirm(&self, review: &Review, source: &str) -> Result<Memory> {
        use serde_yaml_ng::{Mapping, Value};
        let memory = &review.memory;
        let path = &memory.path;
        if is_agent_source(source) || source.trim().is_empty() {
            return Err(CoreError::Config("an agent cannot confirm a memory".into()));
        }
        let dir = self.dir(memory.scope)?;
        front_to_replace(path)?;
        let text = std::fs::read_to_string(path).map_err(|e| CoreError::io(path, e))?;
        if text != review.text {
            return Err(CoreError::Config(format!(
                "{} changed since it was shown: nothing was confirmed. Read it again",
                path.display()
            )));
        }
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text).replace("\r\n", "\n");
        let (yaml, body) = match split_front_matter(&text) {
            Some((yaml, body)) => (yaml, body.to_owned()),
            None => ("", format!("\n{text}")),
        };
        // Order is kept; a front matter that is not a list of properties would be lost.
        let mut front = match serde_yaml_ng::from_str::<Value>(yaml) {
            Ok(Value::Mapping(map)) => map,
            Ok(Value::Null) => Mapping::new(),
            _ => {
                return Err(CoreError::ProtectedMemory(format!(
                    "{} was not replaced: its front matter is not a list of properties brok can write back",
                    path.display()
                )));
            }
        };
        if body.trim().len() > MAX_BODY_BYTES + 8 {
            return Err(CoreError::Config(format!(
                "{} is longer than a memory may be ({MAX_BODY_BYTES} bytes): shorten it first",
                path.display()
            )));
        }
        front.shift_remove(ORIGIN_KEY);
        // The person says it holds. What replaced it is not theirs to lift here.
        if front.get(STATUS_KEY).is_some_and(|status| status.as_str() != Some("superseded")) {
            front.shift_remove(STATUS_KEY);
        }
        if let Some(Value::Sequence(list)) = front.get_mut(EVIDENCE_KEY) {
            for renewed in checked_evidence(&review.renew, memory.scope)? {
                for item in list.iter_mut() {
                    if item.as_str().is_some_and(|old| reference_of(old) == reference_of(&renewed)) {
                        *item = Value::String(renewed.clone());
                    }
                }
            }
        }
        front.insert("source".into(), source.into());
        for (key, value) in [("created", &memory.created), ("updated", &memory.updated)] {
            if !front.contains_key(key) {
                front.insert(key.into(), value.as_str().into());
            }
        }
        front.insert(VERIFIED_KEY.into(), now_rfc3339().into());
        front.insert(SCHEMA_KEY.into(), SCHEMA.into());
        if review.to_global && memory.scope == Scope::Obsidian {
            for key in ["id", "related", "files", "brok_export"] {
                front.shift_remove(key);
            }
        }
        for key in ["title", "tags", "source"].into_iter().chain(RECORD_KEYS) {
            if let Some(value) = front.get_mut(key) {
                mask_value(value);
            }
        }
        if review.to_global {
            qualify(&mut front, memory.scope);
        }
        let yaml = serde_yaml_ng::to_string(&front).map_err(|e| CoreError::Config(e.to_string()))?;
        let content = format!("---\n{yaml}---\n{}", mask_secrets(&body));

        let (scope, dir, target) = if review.to_global {
            let global = self.dir(Scope::Global)?;
            let target = global.join(format!("{}.md", memory.id));
            if target.symlink_metadata().is_ok() {
                return Err(CoreError::Config(format!("{} already exists", target.display())));
            }
            (Scope::Global, global, target)
        } else {
            (memory.scope, dir, path.clone())
        };
        if scope == Scope::Private {
            if let Some(state) = self.private.parent() {
                crate::init::protect_private_files(state)?;
            }
            self.keep_out_of_git(&target)?;
        }
        crate::fsutil::write_atomic(&target, content.as_bytes())?;
        if target != *path {
            std::fs::remove_file(path).map_err(|e| CoreError::io(path, e))?;
        }
        let confirmed = self
            .find_here(dir, scope, &memory.id)
            .ok_or_else(|| CoreError::Config(format!("{}: cannot read back the memory", target.display())))?;
        Ok(self.related(confirmed))
    }

    /// Adds evidence to the memory `id`, or takes it away with `remove`,
    /// leaving its text as it is. One already there with the same
    /// `<type>:<target>` is replaced, so its fingerprint is renewed. Fails as
    /// [`Self::review`] does, and when there is nothing to take away.
    pub fn link(&self, id: &str, scope: Option<Scope>, evidence: &[String], remove: bool) -> Result<Memory> {
        use serde_yaml_ng::Value;
        let memory = self.one(id, scope)?;
        if memory.knowledge.standing.is_none() {
            return Err(CoreError::Config(format!("`{id}` is a session record: it has no evidence")));
        }
        self.edit(&memory, |front| {
            let mut list = match front.get(EVIDENCE_KEY) {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Sequence(items)) => items.clone(),
                Some(_) => {
                    return Err(CoreError::ProtectedMemory(format!(
                        "{} was not replaced: brok_evidence is not a list. Fix the file in an editor, then try again",
                        memory.path.display()
                    )));
                }
            };
            if remove {
                for entry in evidence {
                    let before = list.len();
                    list.retain(|item| item.as_str().is_none_or(|item| reference_of(item) != reference_of(entry)));
                    if list.len() == before {
                        return Err(CoreError::Config(format!(
                            "`{id}` has no evidence `{}` (see `brok memory show {id}`)",
                            mask_reference(&reference_of(entry))
                        )));
                    }
                }
            } else {
                for entry in checked_evidence(evidence, memory.scope)? {
                    let same =
                        |item: &Value| item.as_str().is_some_and(|item| reference_of(item) == reference_of(&entry));
                    match list.iter().position(same) {
                        Some(at) => list[at] = Value::String(entry),
                        None => list.push(Value::String(entry)),
                    }
                }
                if list.len() > MAX_EVIDENCE {
                    return Err(CoreError::Config(format!("a memory holds at most {MAX_EVIDENCE} pieces of evidence")));
                }
            }
            if list.is_empty() {
                front.shift_remove(EVIDENCE_KEY);
            } else {
                front.insert(EVIDENCE_KEY.into(), Value::Sequence(list));
            }
            Ok(())
        })
    }

    /// States where the memory `id` is in its life: writes `brok_status`, or
    /// removes it for `active`, leaving its text as it is. Only a person asks
    /// for this. Fails as [`Self::review`] does.
    pub fn mark(&self, id: &str, scope: Option<Scope>, status: Status) -> Result<Memory> {
        let memory = self.one(id, scope)?;
        if memory.knowledge.standing.is_none() {
            return Err(CoreError::Config(format!("`{id}` is a session record: it has no status")));
        }
        // Nothing to say, so the file and its date stay as they are.
        if status == Status::Active && memory.knowledge.stated() == Status::Active && !memory.knowledge.broken {
            return Ok(memory);
        }
        self.edit(&memory, |front| {
            if status == Status::Active {
                front.shift_remove(STATUS_KEY);
            } else {
                front.insert(STATUS_KEY.into(), status.as_str().into());
            }
            Ok(())
        })
    }

    /// Changes the front matter of `memory` and its update date, and nothing
    /// of its text.
    fn edit(&self, memory: &Memory, change: impl FnOnce(&mut serde_yaml_ng::Mapping) -> Result<()>) -> Result<Memory> {
        use serde_yaml_ng::{Mapping, Value};
        let dir = self.dir(memory.scope)?;
        if leaves_project(dir, dir, memory.scope) {
            return Err(CoreError::Config(format!("{} is a link to a folder outside the project", dir.display())));
        }
        let path = &memory.path;
        front_to_replace(path)?;
        let text = std::fs::read_to_string(path).map_err(|e| CoreError::io(path, e))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text).replace("\r\n", "\n");
        let (yaml, body) = match split_front_matter(&text) {
            Some((yaml, body)) => (yaml, body.to_owned()),
            None => ("", format!("\n{text}")),
        };
        let mut front = match serde_yaml_ng::from_str::<Value>(yaml) {
            Ok(Value::Mapping(map)) => map,
            Ok(Value::Null) => Mapping::new(),
            _ => {
                return Err(CoreError::ProtectedMemory(format!(
                    "{} was not replaced: its front matter is not a list of properties brok can write back",
                    path.display()
                )));
            }
        };
        change(&mut front)?;
        front.insert("updated".into(), now_rfc3339().into());
        for key in ["title", "tags", "source"].into_iter().chain(RECORD_KEYS) {
            if let Some(value) = front.get_mut(key) {
                mask_value(value);
            }
        }
        if RECORD_KEYS.iter().any(|key| front.contains_key(*key)) {
            front.insert(SCHEMA_KEY.into(), SCHEMA.into());
        }
        let body = mask_secrets(&body);
        if memory.scope == Scope::Obsidian {
            let files = note_files(front.get(EVIDENCE_KEY), &body);
            if files.is_empty() {
                front.shift_remove("files");
            } else {
                front.insert("files".into(), strings(files));
            }
        }
        let yaml = serde_yaml_ng::to_string(&front).map_err(|e| CoreError::Config(e.to_string()))?;
        if memory.scope == Scope::Private {
            if let Some(state) = self.private.parent() {
                crate::init::protect_private_files(state)?;
            }
            self.keep_out_of_git(path)?;
        }
        crate::fsutil::write_atomic(path, format!("---\n{yaml}---\n{body}").as_bytes())?;
        let changed = self
            .find_here(dir, memory.scope, &memory.id)
            .ok_or_else(|| CoreError::Config(format!("{}: cannot read back the memory", path.display())))?;
        Ok(self.related(changed))
    }

    /// The one memory with `id`: fails when more than one scope has it and
    /// none is given.
    pub fn one(&self, id: &str, scope: Option<Scope>) -> Result<Memory> {
        let mut found = if is_id(id) { self.matches(id, scope) } else { Vec::new() };
        if found.len() > 1 {
            let scopes: Vec<&str> = found.iter().map(|m| m.scope.as_str()).collect();
            return Err(CoreError::Config(format!(
                "`{id}` is a memory of more than one scope ({}): pass --scope",
                scopes.join(", ")
            )));
        }
        let found = found.pop().ok_or_else(|| CoreError::Config(format!("no memory `{id}`")))?;
        Ok(self.related(found))
    }

    /// Forgets a memory: private and global ones move to `.forgotten/`,
    /// shared ones are deleted (git has their history).
    pub fn forget(&self, id: &str, scope: Option<Scope>) -> Result<Memory> {
        let memory = self.find(id, scope).ok_or_else(|| CoreError::Config(format!("no memory `{id}`")))?;
        if memory.scope == Scope::Obsidian {
            // Moving a note writes in the vault too.
            let forgotten = self.dir(Scope::Obsidian)?.join(FORGOTTEN_DIR);
            if !self.stays(Scope::Obsidian, &resolved(&forgotten)) {
                return Err(CoreError::Config(format!("{} is a link out of the vault", forgotten.display())));
            }
        }
        if memory.scope == Scope::Shared {
            std::fs::remove_file(&memory.path).map_err(|e| CoreError::io(&memory.path, e))?;
        } else {
            if memory.scope == Scope::Private {
                let name = memory.path.file_name().unwrap_or_default();
                self.keep_out_of_git(&memory.path.with_file_name(FORGOTTEN_DIR).join(name))?;
            }
            let dir = memory.path.parent().unwrap_or_else(|| Path::new(".")).join(FORGOTTEN_DIR);
            // A repository can commit this one as a link, to move its file anywhere.
            if memory.scope == Scope::Private {
                crate::fsutil::not_a_link(&dir)
                    .map_err(|e| CoreError::Config(format!("{} {e}: remove the link", dir.display())))?;
            }
            std::fs::create_dir_all(&dir).map_err(|e| CoreError::io(&dir, e))?;
            let name = memory.path.file_stem().and_then(|s| s.to_str()).unwrap_or(&memory.id);
            let mut target = dir.join(format!("{name}.md"));
            if target.symlink_metadata().is_ok() {
                target = dir.join(format!("{name} {}.md", memory.id));
            }
            // A rename replaces what is there: never an earlier forgotten note.
            let mut n = 2;
            while target.symlink_metadata().is_ok() {
                target = dir.join(format!("{name} {} {n}.md", memory.id));
                n += 1;
            }
            std::fs::rename(&memory.path, &target).map_err(|e| CoreError::io(&target, e))?;
        }
        Ok(memory)
    }
}

/// The Obsidian folder memories go to, `<vault>/<folder>`.
///
/// `None` unless a vault is configured and **already exists**: brok does not
/// create a vault, so an unmounted cloud-sync folder never makes it write
/// memories to a lookalike path.
pub fn obsidian_dir(paths: &WorkspacePaths, config: &BrokConfig) -> Option<PathBuf> {
    let obsidian = &config.memory.obsidian;
    let vault = obsidian.vault.as_deref().map(str::trim).filter(|v| !v.is_empty())?;
    // A read-only vault is no memory store: nothing is saved into or forgotten from it.
    if obsidian.read_only || !obsidian.folder_is_valid() || Isolation::read(paths, config).on() {
        return None;
    }
    let vault = approved_vault(paths, config, vault, false)?;
    let folder = vault.join(memory_folder(config));
    // A link in a vault of the project may lead anywhere.
    let real = resolved(&folder);
    let allowed = !paths.contains(&vault) || paths.contains(&real) || paths.approved(&real.to_string_lossy());
    (vault.is_dir() && allowed).then_some(folder)
}

/// `memory.obsidian.folder` as a relative path.
fn memory_folder(config: &BrokConfig) -> PathBuf {
    config.memory.obsidian.folder.trim().split(['/', '\\']).collect()
}

/// The folder of the vault in `brok.yml` that the user has still to agree to
/// with `brok trust`, if any:
///
/// - a vault outside the project, to be read or written;
/// - a vault inside it, before brok writes there: the memories would land in
///   the repository's working tree, and the repository chose the place;
/// - what a link in a vault of the project leads to, outside it.
pub fn unapproved_vault(paths: &WorkspacePaths, config: &BrokConfig) -> Option<String> {
    let obsidian = &config.memory.obsidian;
    let vault = obsidian.vault.as_deref().map(str::trim).filter(|v| !v.is_empty())?;
    let vault = crate::links::absolute(&paths.root, vault);
    let source = vault.to_string_lossy().into_owned();
    let whole = obsidian.search == crate::config::ObsidianSearch::Vault;
    if !paths.may_read(&source) || !vault_in_scope(paths, config, &vault, whole) {
        return Some(source);
    }
    // Approved and outside the project, or nothing is written.
    if !paths.contains(&vault) || obsidian.read_only || !obsidian.folder_is_valid() || !vault.is_dir() {
        return None;
    }
    let real = resolved(&vault.join(memory_folder(config)));
    let asked = if paths.contains(&real) { source } else { real.to_string_lossy().into_owned() };
    (!paths.approved(&asked)).then_some(asked)
}

/// Why the vault of `brok.yml` gives nothing until `brok trust` runs again, if
/// it does (brokspace/brok#554): the vault, and whether the folder itself was
/// approved and only its settings (what is read or written there) changed since.
/// Only a vault outside the project: one inside it is read without approval.
pub fn vault_pending(paths: &WorkspacePaths, config: &BrokConfig) -> Option<VaultPending> {
    let obsidian = &config.memory.obsidian;
    let vault = obsidian.vault.as_deref().map(str::trim).filter(|v| !v.is_empty())?;
    let vault = crate::links::absolute(&paths.root, vault);
    if paths.contains(&vault) {
        return None;
    }
    let source = vault.to_string_lossy().into_owned();
    let whole = obsidian.search == crate::config::ObsidianSearch::Vault;
    let folder = paths.may_read(&source);
    if folder && vault_in_scope(paths, config, &vault, whole) {
        return None;
    }
    Some(VaultPending { vault: source, settings_changed: folder })
}

/// See [`vault_pending`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct VaultPending {
    /// The vault folder, as `brok.yml` names it, made absolute.
    pub vault: String,
    /// The folder was approved; only the settings changed since.
    pub settings_changed: bool,
}

impl VaultPending {
    /// One sentence for a person, naming the fix.
    pub fn message(&self) -> String {
        if self.settings_changed {
            format!(
                "the Obsidian vault {} gives no results: its settings in brok.yml changed since you approved them; run `brok trust` to review and approve them again",
                self.vault
            )
        } else {
            format!(
                "the Obsidian vault {} gives no results: it is not approved on this machine; run `brok trust`",
                self.vault
            )
        }
    }

    /// The `--json` form.
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "vault": self.vault,
            "reason": if self.settings_changed { "settings_changed" } else { "not_approved" },
            "fix": "brok trust",
        })
    }
}

/// See [`MemoryDirs::obsidian_within`].
fn obsidian_within(paths: &WorkspacePaths, config: &BrokConfig) -> Option<PathBuf> {
    let vault = config.memory.obsidian.vault.as_deref().map(str::trim).filter(|v| !v.is_empty())?;
    let vault = crate::links::absolute(&paths.root, vault);
    if !paths.contains(&vault) {
        return None;
    }
    // A folder that is a link out of the project was approved as what it is.
    let real = resolved(&vault.join(memory_folder(config)));
    Some(if paths.contains(&real) { resolved(&paths.root) } else { real })
}

/// `path` with links followed as far as it exists.
fn resolved(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let Ok(real) = crate::workspace::dunce_canonicalize(ancestor) {
            return match path.strip_prefix(ancestor) {
                Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
                _ => real,
            };
        }
    }
    path.to_path_buf()
}

/// Whether `path`, a memory of a project's vault, may be read: with links
/// followed it is under `root`, and a link names another memory.
pub fn is_within(path: &Path, root: &Path) -> bool {
    resolved(path).starts_with(root) && links_to_a_memory(path)
}

/// Whether `path` is a file of its own, or a link to another Markdown file. A
/// repository can commit a link, and one that stays inside the project can still
/// name what git leaves out of it, such as the user's `.env` or `.git/config`.
fn links_to_a_memory(path: &Path) -> bool {
    if !std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return true;
    }
    crate::workspace::dunce_canonicalize(path).is_ok_and(|real| {
        real.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            && !crate::fsutil::is_credential_file(&real.to_string_lossy())
    })
}

/// The vault to search as a whole, when `memory.obsidian.search` is `vault`
/// and the vault exists.
pub fn obsidian_vault(paths: &WorkspacePaths, config: &BrokConfig) -> Option<PathBuf> {
    let obsidian = &config.memory.obsidian;
    if obsidian.search != crate::config::ObsidianSearch::Vault || Isolation::read(paths, config).on() {
        return None;
    }
    let vault = obsidian.vault.as_deref().map(str::trim).filter(|v| !v.is_empty())?;
    let vault = approved_vault(paths, config, vault, true)?;
    vault.is_dir().then_some(vault)
}

/// The vault folder, when brok may read it: the user agreed to the folder, and,
/// for a vault outside the project, to the settings that decide what is read and
/// written there (see [`vault_scopes`]). `whole` asks for reading every note.
fn approved_vault(paths: &WorkspacePaths, config: &BrokConfig, vault: &str, whole: bool) -> Option<PathBuf> {
    let vault = crate::links::absolute(&paths.root, vault);
    (paths.may_read(&vault.to_string_lossy()) && vault_in_scope(paths, config, &vault, whole)).then_some(vault)
}

/// What the user agrees to by approving a vault outside the project, besides the
/// folder itself. The repository's `brok.yml` can change these settings later,
/// and reading the whole vault is not what the user agreed to when brok asked
/// about one folder of it:
///
/// - the folder brok reads and writes memories in, whether it writes at all, and
///   how it names notes;
/// - when it searches the whole vault: that, and what it leaves out.
pub fn vault_scopes(vault: &Path, config: &BrokConfig) -> Vec<String> {
    let obsidian = &config.memory.obsidian;
    let at = vault.to_string_lossy();
    let mut scopes = vec![format!(
        "{at}\u{1f}notes folder={}; read_only={}; names={:?}",
        obsidian.folder.trim(),
        obsidian.read_only,
        obsidian.names
    )];
    if obsidian.search == crate::config::ObsidianSearch::Vault {
        let mut exclude = obsidian.exclude.clone();
        exclude.sort();
        scopes.push(format!("{at}\u{1f}whole vault; exclude={}", exclude.join("|")));
    }
    scopes
}

/// The folder the default settings keep memories in.
const DEFAULT_VAULT_FOLDER: &str = "Brokspace";

/// Whether the settings for `vault` are those the user agreed to (the notes
/// folder, and with `whole` the rest of the vault too). A vault in the project is
/// the repository's own, and needs no such agreement. An approval made before the
/// settings were recorded covers what brok then asked by default: its own folder,
/// writable, and nothing else of the vault.
fn vault_in_scope(paths: &WorkspacePaths, config: &BrokConfig, vault: &Path, whole: bool) -> bool {
    if paths.contains(vault) {
        return true;
    }
    let obsidian = &config.memory.obsidian;
    let scopes = vault_scopes(vault, config);
    let recorded = paths
        .trust
        .as_ref()
        .is_some_and(|trust| trust.folder_starting(&paths.root, &format!("{}\u{1f}", vault.to_string_lossy())));
    let notes = paths.approved(&scopes[0])
        || (!recorded && !obsidian.read_only && obsidian.folder.trim() == DEFAULT_VAULT_FOLDER);
    notes && (!whole || scopes.iter().skip(1).all(|scope| paths.approved(scope)))
}

/// A note anywhere in a vault, read only. Its id is its path in the vault
/// (spaces and unicode included), its tags come from the Obsidian properties
/// (a list or `a, b` text) and `aliases` join the tags so they are findable.
/// Secrets in the text are masked, because the result may reach an LLM.
pub fn read_vault_note(path: &Path, relative: &str) -> Option<Memory> {
    let text = std::fs::read_to_string(path).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text).replace("\r\n", "\n");
    let (yaml, body) = match split_front_matter(&text) {
        Some((yaml, body)) => (Some(yaml), body),
        None => (None, text.as_str()),
    };
    let parsed = yaml.map(serde_yaml_ng::from_str::<serde_yaml_ng::Value>);
    // A whole vault is read: the YAML is parsed again only when something is off.
    let suspect = yaml.is_none_or(|yaml| yaml.contains("<<<<<<< ")) || parsed.as_ref().is_some_and(|p| p.is_err());
    let broken = suspect && front_matter_problem(&text).is_some();
    let front = parsed.and_then(std::result::Result::ok).unwrap_or_default();
    // A note outside the memory folder is never confirmed, and one an agent of
    // another workspace saved says so here too.
    let source = front.get("source").filter(|value| !value.is_null());
    let record = Record {
        origin: front.get(ORIGIN_KEY).cloned(),
        status: front.get(STATUS_KEY).cloned(),
        verified: front.get(VERIFIED_KEY).cloned(),
        supersedes: front.get(SUPERSEDES_KEY).cloned(),
        relates_to: front.get(RELATES_KEY).cloned(),
        evidence: front.get(EVIDENCE_KEY).cloned(),
        source: source.and_then(scalar),
        odd_source: source.filter(|value| scalar(value).is_none()).cloned(),
    };
    let knowledge = Knowledge::read(&record, broken, true, &mut Vec::new());
    let id = relative.strip_suffix(".md").unwrap_or(relative).to_owned();
    let name = id.rsplit('/').next().unwrap_or(&id).to_owned();
    let title = front
        .get("title")
        .and_then(serde_yaml_ng::Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map_or(name, str::to_owned);
    let mut tags = property_list(&front, "tags");
    tags.extend(property_list(&front, "aliases"));
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok().map(rfc3339_at).unwrap_or_default();
    Some(Memory {
        id,
        title: mask_secrets(&title),
        kind: Kind::Note,
        scope: Scope::Obsidian,
        tags: tags.iter().map(|tag| mask_secrets(tag)).collect(),
        created: modified.clone(),
        updated: modified,
        source: None,
        body: mask_secrets(body.trim()),
        path: path.to_path_buf(),
        knowledge,
        // Read only: nothing here is ever rewritten.
        warnings: Vec::new(),
    })
}

/// An Obsidian property that is a list, or text separated by commas.
fn property_list(front: &serde_yaml_ng::Value, key: &str) -> Vec<String> {
    use serde_yaml_ng::Value;
    let clean = |s: &str| s.trim().trim_start_matches('#').to_owned();
    let values: Vec<String> = match front.get(key) {
        Some(Value::Sequence(items)) => items.iter().filter_map(Value::as_str).map(clean).collect(),
        Some(Value::String(text)) => text.split(',').map(clean).collect(),
        _ => Vec::new(),
    };
    values.into_iter().filter(|v| !v.is_empty()).collect()
}

/// The user's global memories (`<config dir>/memory`).
pub fn global_dir() -> Option<PathBuf> {
    crate::user::config_dir().map(|dir| dir.join("memory"))
}

/// Every memory file of `dir` (not recursive: `.forgotten/` is skipped).
pub fn load_dir(dir: &Path, scope: Scope) -> Vec<Memory> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut memories: Vec<Memory> = entries
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md") && path.is_file())
        .filter(|path| !leaves_project(dir, path, scope))
        .filter_map(|path| read(&path, scope))
        .collect();
    memories.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
    memories
}

/// Reads one memory file. Files without front matter are notes titled by
/// their first heading (or file name), so hand-written notes work too.
pub fn read(path: &Path, scope: Scope) -> Option<Memory> {
    let stem = path.file_stem()?.to_str()?.to_owned();
    let text = std::fs::read_to_string(path).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text).replace("\r\n", "\n");
    let (mut front, body) = match split_front_matter(&text) {
        Some((yaml, body)) => (known(yaml), body),
        None => (Known::default(), text.as_str()),
    };
    let body = body.trim().to_owned();
    let problem = front_matter_problem(&text);
    // An Obsidian note keeps its id when the user (or `names: title`) names the file otherwise.
    // Also when its front matter is broken, so that replacing it fails instead of making a second note.
    let property = front.id.take().or_else(|| problem.as_ref().and_then(|_| id_line(&text)));
    let id = match property.filter(|id| scope == Scope::Obsidian && is_id(id)) {
        Some(id) => id,
        None => stem,
    };
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok().map(rfc3339_at).unwrap_or_default();
    let mut warnings: Vec<String> = problem.iter().cloned().collect();
    let item = front.kind != Kind::Session;
    let knowledge = knowledge_of(&mut front, problem.is_some(), item, &mut warnings);
    let title = if front.title.trim().is_empty() {
        body.lines()
            .find_map(|line| line.strip_prefix('#').map(|h| h.trim_start_matches('#').trim().to_owned()))
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| id.replace(['-', '_'], " "))
    } else {
        front.title
    };
    let created = if front.created.is_empty() { modified.clone() } else { front.created };
    let updated = if front.updated.is_empty() { created.clone() } else { front.updated };
    Some(Memory {
        id,
        title,
        kind: front.kind,
        scope,
        tags: front.tags,
        created,
        updated,
        source: front.source,
        body,
        path: path.to_path_buf(),
        knowledge,
        warnings,
    })
}

/// Whether `path` of a project's memory folder `dir` is not to be read: a
/// repository can commit a symbolic link, and reading through it would take
/// files of the user's that are not the project's, or not memories
/// ([`links_to_a_memory`]). The user's own folders (global, Obsidian) may be
/// links.
fn leaves_project(dir: &Path, path: &Path, scope: Scope) -> bool {
    if !matches!(scope, Scope::Private | Scope::Shared) {
        return false;
    }
    if !links_to_a_memory(path) {
        return true;
    }
    let Some(Ok(base)) = dir.parent().map(crate::workspace::dunce_canonicalize) else { return false };
    crate::workspace::dunce_canonicalize(path).is_ok_and(|path| !path.starts_with(base))
}

/// The memory with `id` in `dir`: by file name, and in a vault also by the id property.
fn find_in(dir: &Path, scope: Scope, id: &str) -> Option<Memory> {
    Some(dir.join(format!("{id}.md")))
        .filter(|path| !leaves_project(dir, path, scope))
        .and_then(|path| read(&path, scope))
        .filter(|m| m.id == id)
        .or_else(|| (scope == Scope::Obsidian).then(|| load_dir(dir, scope).into_iter().find(|m| m.id == id)).flatten())
}

/// A hash short enough to sit in a note's properties. It tells brok's own
/// writing apart; it protects nothing from someone who can write the vault.
fn short_hash(bytes: &[u8]) -> String {
    hex::encode(&Sha256::digest(bytes)[..8])
}

/// The hash of what a user would change in a note, as parsed, so that line
/// endings and the way the YAML is written do not count. Notes without `brok_`
/// keys hash as they did before those existed.
fn content_hash(front: &BTreeMap<String, serde_yaml_ng::Value>, body: &str) -> String {
    let owned = ["title", "kind", "tags", "source"].map(|key| front.get(key));
    let record = RECORD_KEYS.map(|key| front.get(key));
    let body = body.replace("\r\n", "\n");
    let yaml = if record.iter().all(Option::is_none) {
        serde_yaml_ng::to_string(&(owned, body.trim()))
    } else {
        serde_yaml_ng::to_string(&(owned, body.trim(), record))
    };
    short_hash(yaml.unwrap_or_default().as_bytes())
}

/// Whether the note's `id` property names something other than `id`. A note
/// without one goes by its file name.
fn has_another_id(path: &Path, id: &str) -> bool {
    use serde_yaml_ng::Value;
    match read_front(path).get("id") {
        None | Some(Value::Null) => false,
        Some(Value::String(own)) => own != id,
        Some(Value::Number(own)) => own.to_string() != id,
        Some(_) => true,
    }
}

/// Whether export may write over `there` with the memory `copied`, whose
/// content hashes to `content`, and to `plain` without its `brok_` keys. The
/// note must carry the memory's id and either be an export that nobody edited,
/// of this folder or of this very memory (the same creation time), or already
/// say the same. A copy made by an older brok that still matches its memory is
/// marked on the way, so it can be updated later, and gets the claim it lacks.
/// A confirmed note is not given the text of a suggestion, nor that of another
/// folder that is not confirmed.
fn may_replace(
    there: &Memory,
    id: &str,
    copied: &Copied,
    (content, plain): (&str, &str),
    marker: &str,
) -> Result<bool> {
    let old = read_front(&there.path);
    if old.get("id").and_then(serde_yaml_ng::Value::as_str) != Some(id) {
        return Ok(false);
    }
    let found = content_hash(&old, &there.body);
    let mark_of_old = old.get("brok_export").and_then(serde_yaml_ng::Value::as_str);
    let export = mark_of_old.and_then(|m| m.split_once('-'));
    let older = !RECORD_KEYS.iter().chain([&SCHEMA_KEY]).any(|key| old.contains_key(*key))
        && found == plain
        && export.is_none_or(|(origin, _)| origin == copied.origin);
    let same = (found == content || older) && there.created == copied.created;
    if there.updated >= copied.updated {
        let unmarked = !old.contains_key("brok_export");
        let unclaimed =
            older && copied.record.contains_key(ORIGIN_KEY) && export.is_some_and(|(_, written)| written == found);
        if same && (unmarked || unclaimed) {
            mark(&there.path, marker, older.then_some(&copied.record))?;
        }
        return Ok(false);
    }
    let confirmed = there.knowledge.standing == Some(Standing::Confirmed);
    let untouched = export.is_some_and(|(origin, written)| {
        let lowers = confirmed
            && match copied.standing {
                Some(Standing::Confirmed) => false,
                // An older brok copied a shared memory without saying so.
                Some(Standing::Repository) => origin != copied.origin,
                Some(Standing::Suggestion) | None => true,
            };
        written == found && (origin == copied.origin || there.created == copied.created) && !lowers
    });
    Ok(same || untouched)
}

/// Adds the export marker, and the `brok_` keys of `record`, to a note, leaving
/// the rest as it is.
fn mark(path: &Path, marker: &str, record: Option<&BTreeMap<String, serde_yaml_ng::Value>>) -> Result<()> {
    let text = std::fs::read_to_string(path).map_err(|e| CoreError::io(path, e))?;
    let end = if text.trim_start_matches('\u{feff}').starts_with("---\r\n") { "\r\n" } else { "\n" };
    let mut keys = format!("brok_export: {marker}\n");
    if let Some(record) = record.filter(|record| !record.is_empty()) {
        keys.push_str(&serde_yaml_ng::to_string(record).map_err(|e| CoreError::Config(e.to_string()))?);
    }
    // An earlier marker goes, from the front matter only: the text may quote one.
    let mut fences = 0;
    let kept: String = text
        .split_inclusive('\n')
        .filter(|line| {
            fences +=
                u32::from(fences < 2 && line.trim_start_matches('\u{feff}').trim_end_matches(['\r', '\n']) == "---");
            !(fences == 1 && line.starts_with("brok_export:"))
        })
        .collect();
    let marked = kept.replacen(&format!("---{end}"), &format!("---{end}{}", keys.replace('\n', end)), 1);
    crate::fsutil::write_atomic(path, marked.as_bytes())
}

/// Writes into each memory under `dir`, a folder of a project that is about to
/// move to the user's home, that it came from a repository: whoever put it in
/// the project, it does not count as confirmed there (ADR 0027). Files that
/// already claim no more than that, and session records, are left as they are.
/// Returns the ids of the marked ones.
pub(crate) fn mark_from_project(dir: &Path) -> Result<Vec<String>> {
    let mut marked = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| CoreError::io(dir, e))? {
        let entry = entry.map_err(|e| CoreError::io(dir, e))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| CoreError::io(&path, e))?;
        if kind.is_dir() {
            marked.extend(mark_from_project(&path)?);
        } else if kind.is_file()
            // A file system that ignores case opens `x.MD` as `x.md`.
            && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            && let Some(memory) = unclaimed(&path)
        {
            mark_as_repository(&path)?;
            if unclaimed(&path).is_some() {
                return Err(CoreError::ProtectedMemory(format!(
                    "{} cannot be marked as coming from the project: add `{ORIGIN_KEY}: {REPOSITORY}` to it",
                    path.display()
                )));
            }
            marked.push(memory.id);
        }
    }
    marked.sort();
    Ok(marked)
}

/// The memory at `path` when nothing in it keeps it from being confirmed.
fn unclaimed(path: &Path) -> Option<Memory> {
    read(path, Scope::Private)
        .filter(|memory| memory.knowledge.standing.is_some() && memory.knowledge.claim == Claim::None)
}

/// Adds the key as a line of its own, so that nothing else of the file changes,
/// its date of change included.
fn mark_as_repository(path: &Path) -> Result<()> {
    let text = std::fs::read_to_string(path).map_err(|e| CoreError::io(path, e))?;
    let modified = std::fs::metadata(path).and_then(|metadata| metadata.modified()).ok();
    let (bom, text) = match text.strip_prefix('\u{feff}') {
        Some(text) => ("\u{feff}", text),
        None => ("", text.as_str()),
    };
    let end = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let normalized = text.replace("\r\n", "\n");
    let origin = format!("{ORIGIN_KEY}: {REPOSITORY}{end}");
    let marked = match split_front_matter(&normalized) {
        Some((yaml, _)) => {
            let versioned = yaml.lines().any(|line| line.starts_with(SCHEMA_KEY));
            let version = if versioned { String::new() } else { format!("{SCHEMA_KEY}: {SCHEMA}{end}") };
            let rest = text.split_once('\n').map_or("", |(_, rest)| rest);
            format!("{bom}---{end}{origin}{version}{rest}")
        }
        None => format!("{bom}---{end}{origin}{SCHEMA_KEY}: {SCHEMA}{end}---{end}{text}"),
    };
    crate::fsutil::write_atomic(path, marked.as_bytes())?;
    if let Some(modified) = modified {
        // A memory without dates of its own shows those of its file.
        let _ = std::fs::File::options().write(true).open(path).and_then(|file| file.set_modified(modified));
    }
    Ok(())
}

/// The `brok_` keys a copy of `memory` carries. A copy never stands higher than
/// its source, so one of a repository or a suggestion says so.
fn record_to_copy(memory: &Memory) -> Result<BTreeMap<String, serde_yaml_ng::Value>> {
    let mut record = BTreeMap::new();
    if memory.knowledge.broken {
        record.insert(STATUS_KEY.to_owned(), "needs-review".into());
    } else {
        let mut front = front_to_replace(&memory.path)?;
        for key in [STATUS_KEY, VERIFIED_KEY, SUPERSEDES_KEY, RELATES_KEY, EVIDENCE_KEY] {
            if let Some(value) = front.remove(key) {
                record.insert(key.to_owned(), value);
            }
        }
    }
    match memory.knowledge.standing {
        Some(Standing::Confirmed) => {}
        Some(Standing::Repository) => {
            record.insert(ORIGIN_KEY.to_owned(), REPOSITORY.into());
        }
        // What cannot be read for a standing is not taken for a good one.
        Some(Standing::Suggestion) | None => {
            record.remove(VERIFIED_KEY);
            record.insert(ORIGIN_KEY.to_owned(), INFERRED.into());
        }
    }
    for value in record.values_mut() {
        mask_value(value);
    }
    if !record.is_empty() {
        record.insert(SCHEMA_KEY.to_owned(), SCHEMA.into());
    }
    Ok(record)
}

/// Says whether the file of `memory` is in a folder of the user: not a shared
/// one, and neither by its path nor through links under `project`.
pub fn place(memory: &mut Memory, project: &Path) {
    let own = memory.scope != Scope::Shared
        && !memory.path.starts_with(project)
        && !resolved(&memory.path).starts_with(resolved(project));
    memory.knowledge.place(own);
}

/// What an agent may write: a new item, or over a suggestion.
fn agent_may_write(kind: Option<Kind>, existing: Option<&Memory>) -> Result<()> {
    if kind == Some(Kind::Session) {
        return Err(CoreError::ProtectedMemory(
            "nothing was saved: agents do not write session records. Use `handoff` or `note`".into(),
        ));
    }
    let Some(there) = existing.filter(|there| !there.knowledge.agent_may_replace()) else { return Ok(()) };
    Err(CoreError::ProtectedMemory(format!(
        "{} was not replaced: agents replace only suggestions, and this memory is not one. Save a new one without \
         `id`, with `supersedes: [\"{}:{}\"]`: it takes effect only when a person accepts it",
        there.path.display(),
        there.scope.as_str(),
        there.id
    )))
}

/// Fails unless every one is `<id>` or `<scope>:<id>`.
fn checked(references: &[String]) -> Result<()> {
    if references.iter().all(|r| knowledge::parse_reference(r).is_some()) {
        return Ok(());
    }
    Err(CoreError::Config("a reference to a memory is its id, or `<scope>:<id>`".into()))
}

/// A committed file names no memory of yours: an id says what it is about.
fn only_shared(references: &[String]) -> Result<()> {
    let shared = |r: &String| matches!(knowledge::parse_reference(r), Some((None | Some(Scope::Shared), _)));
    if references.iter().all(shared) {
        return Ok(());
    }
    Err(CoreError::Config(
        "a shared memory is committed, so it refers only to shared memories: private, global and vault ids stay \
         out of git"
            .into(),
    ))
}

/// `<type>:<target>` of a piece of evidence, in the form brok writes when it is one.
fn reference_of(entry: &str) -> String {
    let entry = knowledge::normalize_evidence(entry).unwrap_or_else(|_| entry.trim().to_owned());
    entry.split_once(" @").map_or(entry.as_str(), |(reference, _)| reference).to_owned()
}

/// The evidence to write in `scope`, each in the form brok writes, once.
fn checked_evidence(evidence: &[String], scope: Scope) -> Result<Vec<String>> {
    let mut checked: Vec<String> = Vec::new();
    for entry in evidence {
        let entry = knowledge::normalize_evidence(entry).map_err(CoreError::Config)?;
        if scope == Scope::Shared
            && let Some(memory) = entry.strip_prefix("memory:")
        {
            only_shared(&[memory.split(' ').next().unwrap_or_default().to_owned()])?;
        }
        if !checked.contains(&entry) {
            checked.push(entry);
        }
    }
    if checked.len() > MAX_EVIDENCE {
        return Err(CoreError::Config(format!("a memory holds at most {MAX_EVIDENCE} pieces of evidence")));
    }
    Ok(checked)
}

fn strings(values: Vec<String>) -> serde_yaml_ng::Value {
    serde_yaml_ng::Value::Sequence(values.into_iter().map(serde_yaml_ng::Value::String).collect())
}

/// `files` of an Obsidian note: the paths of its evidence, which say it, then
/// those its text mentions.
fn note_files(evidence: Option<&serde_yaml_ng::Value>, body: &str) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    let entries = evidence.and_then(serde_yaml_ng::Value::as_sequence).into_iter().flatten();
    let linked = entries.filter_map(serde_yaml_ng::Value::as_str).filter_map(|entry| {
        let entry = knowledge::normalize_evidence(entry).ok()?;
        let (kind, target) = entry.split(" @").next()?.split_once(':')?;
        knowledge::path_of(kind, target).map(str::to_owned)
    });
    for path in linked.chain(mentioned_files(body)) {
        if files.len() < MAX_FILES && !files.contains(&path) {
            files.push(path);
        }
    }
    files
}

/// Names the scope of every reference that left it out, for an item that
/// moves from `scope` to the global memories.
fn qualify(front: &mut serde_yaml_ng::Mapping, scope: Scope) {
    use serde_yaml_ng::Value;
    for (key, prefix) in [(SUPERSEDES_KEY, ""), (RELATES_KEY, ""), (EVIDENCE_KEY, "memory:")] {
        let Some(Value::Sequence(items)) = front.get_mut(key) else { continue };
        for item in items {
            let Value::String(text) = item else { continue };
            let Some(reference) = text.strip_prefix(prefix) else { continue };
            let (reference, rest) = reference.split_once(' ').unwrap_or((reference, ""));
            if is_id(reference) {
                let space = if rest.is_empty() { "" } else { " " };
                *text = format!("{prefix}{}:{reference}{space}{rest}", scope.as_str());
            }
        }
    }
}

/// Masks the secrets of every text of a `brok_` value.
fn mask_value(value: &mut serde_yaml_ng::Value) {
    use serde_yaml_ng::Value;
    match value {
        Value::String(text) => *text = mask_reference(text),
        Value::Sequence(items) => items.iter_mut().for_each(mask_value),
        Value::Mapping(map) => {
            *map = std::mem::take(map)
                .into_iter()
                .map(|(mut key, mut value)| {
                    mask_value(&mut key);
                    mask_value(&mut value);
                    (key, value)
                })
                .collect();
        }
        Value::Tagged(tagged) => mask_value(&mut tagged.value),
        _ => {}
    }
}

/// The front matter keys of a note, empty when brok cannot read them. Writing
/// asks only after [`front_to_replace`] accepted the file.
fn read_front(path: &Path) -> BTreeMap<String, serde_yaml_ng::Value> {
    front_to_replace(path).unwrap_or_default()
}

/// Every front matter key of the file at `path`, whatever the types of the
/// ones brok owns, to carry into its replacement. Empty when there is no file,
/// no front matter or no YAML mapping in it. Fails when brok must not replace
/// the file (ADR 0027, decisions 1 and 10).
fn front_to_replace(path: &Path) -> Result<BTreeMap<String, serde_yaml_ng::Value>> {
    let refused = |why: String| CoreError::ProtectedMemory(format!("{} was not replaced: {why}", path.display()));
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(refused(format!("it cannot be read ({e}). Fix the file, then try again"))),
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text).replace("\r\n", "\n");
    if let Some(problem) = front_matter_problem(&text) {
        return Err(refused(format!("{problem}. Fix the file in an editor, then try again")));
    }
    let Some((yaml, _)) = split_front_matter(&text) else { return Ok(BTreeMap::new()) };
    if let Some(version) = newer_schema(yaml) {
        return Err(refused(format!(
            "it has brok_schema {version} and this brok knows {SCHEMA}. Update brok (`brok upgrade`)"
        )));
    }
    Ok(serde_yaml_ng::from_str(yaml).unwrap_or_default())
}

/// What is invalid in the front matter of `text` (without BOM, with `\n` line
/// ends), `None` when it is valid or there is none.
pub(crate) fn front_matter_problem(text: &str) -> Option<String> {
    let Some((yaml, _)) = split_front_matter(text) else {
        let mut lines = text.lines();
        let first = lines.next()?;
        if first.starts_with("<<<<<<< ") && lines.next() == Some("---") {
            return Some("the front matter has merge conflict markers".into());
        }
        // A `---` alone is also a Markdown rule: only one followed by a key opens a front matter.
        let opened = first == "---" && lines.next().is_some_and(|l| l.starts_with("<<<<<<< ") || is_key_line(l));
        return opened.then(|| "the front matter has no closing line that is exactly `---`".into());
    };
    let marked = |marker: &str| yaml.lines().any(|line| line.starts_with(marker));
    // The empty line stands for the opening `---`, so line numbers are those of the file.
    let padded = format!("\n{yaml}");
    let error = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&padded)
        .err()
        .map(|e| e.to_string())
        // Valid YAML can hold what `Value` cannot (a number past 64 bits).
        .filter(|e| {
            e.contains("duplicate entry") || serde_yaml_ng::from_str::<serde::de::IgnoredAny>(&padded).is_err()
        });
    // Inside a list in brackets, the markers still parse.
    if marked("<<<<<<< ") && (error.is_some() || marked(">>>>>>> ")) {
        return Some("the front matter has merge conflict markers".into());
    }
    error.map(|e| mask_secrets(&format!("the front matter is not valid YAML: {e}")))
}

/// Whether `line` starts like a property: `name:` or `name: value`.
fn is_key_line(line: &str) -> bool {
    line.split_once(':').is_some_and(|(key, value)| {
        !key.is_empty()
            && key.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
            && (value.is_empty() || value.starts_with([' ', '\t']))
    })
}

/// The `id` property of a front matter that does not parse, read as a line.
fn id_line(text: &str) -> Option<String> {
    let lines = match split_front_matter(text) {
        Some((yaml, _)) => yaml,
        // Not closed: up to the first empty line.
        None => text.split("\n\n").next().unwrap_or_default(),
    };
    let value = lines.lines().find_map(|line| line.strip_prefix("id:"))?;
    Some(value.trim().trim_matches(['"', '\'']).to_owned())
}

/// The `brok_schema` of a front matter, when it is a number higher than the
/// one this brok knows. Any other value is not a version.
fn newer_schema(yaml: &str) -> Option<serde_yaml_ng::Number> {
    #[derive(Deserialize)]
    struct Versioned {
        brok_schema: Option<serde_yaml_ng::Value>,
    }
    match serde_yaml_ng::from_str::<Versioned>(yaml).ok()?.brok_schema? {
        serde_yaml_ng::Value::Number(n) if n.as_f64().is_some_and(|v| v > f64::from(SCHEMA)) => Some(n),
        _ => None,
    }
}

/// A file name for `title` that every system and Obsidian accept, numbered
/// when taken (ignoring case, as macOS and Windows do); `fallback` when
/// nothing of the title is usable.
fn unique_name(dir: &Path, title: &str, fallback: &str) -> String {
    let clean: String =
        title.chars().map(|c| if c.is_control() || r#"\/:*?"<>|#^[]"#.contains(c) { ' ' } else { c }).collect();
    let mut base = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    base = base.chars().take(MAX_NAME_CHARS).collect::<String>().trim_matches([' ', '.']).to_owned();
    let upper = base.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.ends_with(|c: char| c.is_ascii_digit()));
    if base.is_empty() || reserved {
        fallback.clone_into(&mut base);
    }
    let taken: BTreeSet<String> = [dir.to_path_buf(), dir.join(FORGOTTEN_DIR)]
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
        .collect();
    let mut name = base.clone();
    let mut n = 2;
    // The file system may match names that the comparison above does not.
    while taken.contains(&format!("{}.md", name.to_lowercase()))
        || dir.join(format!("{name}.md")).symlink_metadata().is_ok()
    {
        name = format!("{base} {n}");
        n += 1;
    }
    name
}

/// Wikilinks to the memories this one is about: those whose title it
/// mentions, or that share at least two tags.
fn related_links(others: &[Memory], id: &str, title: &str, body: &str, tags: &[String]) -> Vec<String> {
    let text = format!("{title}\n{body}").to_lowercase();
    others
        .iter()
        .filter(|other| other.id != id)
        .filter(|other| {
            let mentioned =
                other.title.chars().count() >= MIN_MENTION_CHARS && text.contains(&other.title.to_lowercase());
            mentioned || other.tags.iter().filter(|tag| tags.contains(tag)).count() >= 2
        })
        .filter_map(|other| {
            let stem = other.path.file_stem()?.to_str()?;
            let label = other.title.replace(['[', ']', '|'], " ");
            Some(format!("[[{stem}|{}]]", label.trim()))
        })
        .take(MAX_RELATED)
        .collect()
}

static FILE_MENTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\s`(\[])((?:[\w.-]+/)+[\w.-]+\.[A-Za-z0-9]{1,8})\b").expect("valid file pattern")
});

/// Relative file paths the text mentions (`src/auth.rs`), without repeats.
fn mentioned_files(body: &str) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    for found in FILE_MENTION.captures_iter(body) {
        let path = found[1].to_owned();
        if !path.starts_with("..") && !files.contains(&path) {
            files.push(path);
        }
        if files.len() == MAX_FILES {
            break;
        }
    }
    files
}

pub(crate) fn split_front_matter(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix("---\n")?;
    if let Some(body) = rest.strip_prefix("---\n") {
        return Some(("", body));
    }
    let end = rest
        .find("\n---\n")
        .map(|i| (i, i + 5))
        .or_else(|| rest.strip_suffix("\n---").map(|r| (r.len(), rest.len())))?;
    Some((&rest[..end.0], &rest[end.1..]))
}

/// Whether `id` can name a memory file.
pub fn is_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 120 && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// `<date>-<slug of the title>`, numbered when taken.
fn unique_id(dir: &Path, scope: Scope, title: &str, now: &str) -> String {
    let date = now.get(..10).unwrap_or("memory").replace('-', "");
    let mut slug = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let base = format!("{date}-{}", slug.trim_end_matches('-'));
    let base = base.trim_end_matches('-').to_owned();
    let mut id = base.clone();
    let mut n = 2;
    let used = |id: &str| {
        let forgotten = dir.join(FORGOTTEN_DIR);
        dir.join(format!("{id}.md")).exists()
            || forgotten.join(format!("{id}.md")).exists()
            // Notes named after their title keep the id inside.
            || (scope == Scope::Obsidian
                && [dir, forgotten.as_path()].iter().any(|d| load_dir(d, scope).iter().any(|m| m.id == id)))
    };
    while used(&id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

static SECRETS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        // Private keys.
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
        // Provider tokens.
        r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{30,}\b",
        r"\bgithub_pat_[A-Za-z0-9_]{40,}\b",
        r"\bglpat-[A-Za-z0-9_-]{20,}\b",
        r"\bxox[abprs]-[A-Za-z0-9-]{10,}\b",
        r"\bsk-(?:ant-|proj-)?[A-Za-z0-9_-]{20,}\b",
        r"\b(?:sk|rk|pk)_(?:live|test)_[A-Za-z0-9]{16,}\b",
        // AWS access key IDs: long-term (AKIA), temporary (ASIA) and the
        // other IAM prefixes.
        r"\b(?:AKIA|ASIA|ABIA|ACCA|AGPA|AIDA|AROA|AIPA|ANPA|ANVA|APKA)[0-9A-Z]{16}\b",
        r"\bAIza[0-9A-Za-z_-]{35}\b",
        r"\bnpm_[A-Za-z0-9]{36}\b",
        // JSON web tokens.
        r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
        // Credentials in URLs.
        r"(?i)\b[a-z][a-z0-9+.-]*://[^\s:/@]+:[^\s@/]+@",
    ]
    .iter()
    .map(|pattern| Regex::new(pattern).expect("valid secret pattern"))
    .collect()
});

static ASSIGNED_SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b([a-z0-9_.-]*(?:password|passwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key)[a-z0-9_.-]*)(\s*[:=]\s*)(["']?)([^\s"',;]{6,})"#,
    )
    .expect("valid assignment pattern")
});

/// A value assigned to a name that ends in `_KEY`, `-key` or `Key`, such as
/// `STRIPE_KEY=...` or `signingKey: "..."`. Names like `sort_key` or
/// `primary_key` hold no secret, so only a high-entropy value counts
/// ([`is_random_value`]).
static ASSIGNED_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\b([A-Za-z0-9_.-]*(?:_KEY|_key|-key|Key)\b)(\s*[:=]\s*)(["']?)([A-Za-z0-9+/=_-]{20,})"#)
        .expect("valid key pattern")
});

/// Whether `value` looks generated: mixed letters and digits with high
/// entropy. Hex digests (git or sha256 pins) and UUIDs are left out, so
/// hashes are not taken for secrets.
fn is_random_value(value: &str) -> bool {
    let bare = value.trim_end_matches('=');
    if bare.len() < 20 || bare.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return false;
    }
    let lower = bare.chars().any(|c| c.is_ascii_lowercase());
    let upper = bare.chars().any(|c| c.is_ascii_uppercase());
    let digit = bare.chars().any(|c| c.is_ascii_digit());
    if [lower, upper, digit].iter().filter(|&&b| b).count() < 2 {
        return false;
    }
    let mut counts = std::collections::HashMap::new();
    for c in bare.chars() {
        *counts.entry(c).or_insert(0usize) += 1;
    }
    let len = bare.chars().count() as f64;
    let entropy: f64 = counts.values().map(|&n| n as f64 / len).map(|p| -p * p.log2()).sum();
    entropy >= 3.5
}

/// Masks the values [`ASSIGNED_KEY`] finds that [`is_random_value`] accepts.
fn mask_assigned_keys(text: &str) -> String {
    ASSIGNED_KEY
        .replace_all(text, |found: &regex::Captures<'_>| {
            if is_random_value(&found[4]) {
                format!("{}{}{}[secret]", &found[1], &found[2], &found[3])
            } else {
                found[0].to_owned()
            }
        })
        .into_owned()
}

/// Replaces anything that looks like a secret with `[secret]`, and every
/// value of the secret store this process stored or read
/// ([`crate::secrets::mask_known`]).
pub fn mask_secrets(text: &str) -> String {
    let mut out = crate::secrets::mask_known(text);
    for pattern in SECRETS.iter() {
        out = pattern.replace_all(&out, "[secret]").into_owned();
    }
    out = mask_assigned_keys(&out);
    ASSIGNED_SECRET.replace_all(&out, "$1$2$3[secret]").into_owned()
}

/// [`mask_secrets`] for a reference, where `a::b` is a path of a language and
/// not a value assigned to `a`.
pub(crate) fn mask_reference(text: &str) -> String {
    let mut out = crate::secrets::mask_known(text);
    for pattern in SECRETS.iter() {
        out = pattern.replace_all(&out, "[secret]").into_owned();
    }
    out = mask_assigned_keys(&out);
    ASSIGNED_SECRET
        .replace_all(&out, |found: &regex::Captures<'_>| {
            if found[2].trim() == ":" && found[4].starts_with(':') {
                found[0].to_owned()
            } else {
                format!("{}{}{}[secret]", &found[1], &found[2], &found[3])
            }
        })
        .into_owned()
}

/// What [`find_secrets`] saw in a text: the patterns [`mask_secrets`] masks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretMatch {
    /// A value in a known format: a provider token, a private key, a web
    /// token or credentials in a URL.
    Token,
    /// A value assigned to a name such as `password` or `api_key`.
    Assigned {
        /// The name, as written.
        name: String,
        /// The value, as written. Never show it: [`mask_secrets`] the text.
        value: String,
    },
}

/// The secret-looking values in `text`, by the patterns of [`mask_secrets`]:
/// [`SecretMatch::Token`] once per pattern that matches, then each
/// assignment whose value is not one of those tokens.
pub fn find_secrets(text: &str) -> Vec<SecretMatch> {
    let mut found = Vec::new();
    let mut rest = text.to_owned();
    for pattern in SECRETS.iter() {
        if pattern.is_match(&rest) {
            found.push(SecretMatch::Token);
            rest = pattern.replace_all(&rest, "[secret]").into_owned();
        }
    }
    for captures in ASSIGNED_KEY.captures_iter(&rest) {
        if is_random_value(&captures[4]) && !ASSIGNED_SECRET.is_match(&captures[1]) {
            found.push(SecretMatch::Assigned { name: captures[1].to_owned(), value: captures[4].to_owned() });
        }
    }
    for captures in ASSIGNED_SECRET.captures_iter(&rest) {
        let value = &captures[4];
        if !value.contains("[secret]") {
            found.push(SecretMatch::Assigned { name: captures[1].to_owned(), value: value.to_owned() });
        }
    }
    found
}

/// The current time, RFC 3339 in UTC with seconds.
pub fn now_rfc3339() -> String {
    rfc3339_at(SystemTime::now())
}

/// `time` as RFC 3339 in UTC with seconds.
pub fn rfc3339_at(time: SystemTime) -> String {
    let secs = time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    // Days to civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", rem / 3_600, rem % 3_600 / 60, rem % 60)
}

#[cfg(test)]
mod knowledge_tests;

#[cfg(test)]
mod tests {
    use super::*;

    // Fake keys are assembled at run time so this file holds no literal
    // that scanners take for a real credential.
    fn fake(prefix: &str, body: &str) -> String {
        format!("{prefix}{body}")
    }

    #[test]
    fn realistic_fake_secrets_are_masked() {
        let cases = [
            fake("AKIA", "Q3EGRTZ5LMN7W2XY"),
            fake("ASIA", "Q3EGRTZ5LMN7W2XY"),
            format!("aws_secret_access_key = {}", fake("kZ3p9Qv/Lm2", "Xr8TbN4wYs1Hc6JdFg0aEoPiUq7R")),
            format!("AWS_SECRET_ACCESS_KEY={}", fake("kZ3p9Qv/Lm2", "Xr8TbN4wYs1Hc6JdFg0aEoPiUq7R")),
            fake("ghp_", "aB3dE5fG7hJ9kL1mN3pQ5rS7tU9vW1xY3z"),
            fake("github_pat_", "11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyzABCDEFGH"),
            fake("glpat-", "x9Yz8Wv7Ut6Sr5Qp4On3"),
            fake("xoxb-", "123456789012-1234567890123-AbCdEfGhIjKlMnOp"),
            fake("sk-proj-", "Ab3De5Gh7Jk9Mn1Pq3St5Vw7Yz9Bc1"),
            fake("sk-ant-api03-", "Ab3De5Gh7Jk9Mn1Pq3St5Vw7Yz9Bc1Ef3Hi5"),
            format!(
                "-----BEGIN {0}PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n-----END {0}PRIVATE KEY-----",
                "RSA "
            ),
            format!("STRIPE_KEY={}", fake("Zq8Xw2Vt6", "Ub4Ny1Mk9Lj3Hg7Fd5Sa")),
            format!("signingKey: \"{}\"", fake("Zq8Xw2Vt6", "Ub4Ny1Mk9Lj3Hg7Fd5Sa")),
            format!("WEBHOOK_SECRET={}", fake("Zq8Xw2Vt6", "Ub4Ny1Mk9Lj3Hg7Fd5Sa")),
        ];
        for case in &cases {
            let masked = mask_secrets(case);
            assert!(masked.contains("[secret]"), "not masked: {case} -> {masked}");
            assert!(!find_secrets(case).is_empty(), "not found: {case}");
        }
    }

    #[test]
    fn hashes_and_ids_are_not_secrets() {
        let cases = [
            "commit 3f786850e387550fdab836ed7e6dc881de23001b",
            "sha256 = \"9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08\"",
            "PACKAGE_KEY=9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "id: 123e4567-e89b-12d3-a456-426614174000",
            "CACHE_KEY=123e4567-e89b-12d3-a456-426614174000",
            "sort_key = created_at_and_name_ascending",
            "primary_key: user_account_identifier",
            "uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683",
        ];
        for case in cases {
            assert_eq!(mask_secrets(case), case, "masked: {case}");
            assert!(find_secrets(case).is_empty(), "found: {case}");
        }
    }

    fn dirs(root: &Path) -> MemoryDirs {
        MemoryDirs {
            isolated: false,
            project: root.join("project"),
            private: root.join("private"),
            private_unapproved: false,
            shared: root.join("shared"),
            global: Some(root.join("global")),
            obsidian: None,
            obsidian_names: ObsidianNames::Id,
            obsidian_read_only: false,
            obsidian_within: None,
            obsidian_unapproved: None,
        }
    }

    fn note(title: &str, body: &str) -> NewMemory {
        NewMemory { title: title.into(), body: body.into(), ..NewMemory::default() }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_project_is_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        let (project, outside) = (tmp.path().join("project"), tmp.path().join("outside"));
        std::fs::create_dir_all(project.join("shared")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("diary.md"), "# diary\n").unwrap();
        std::os::unix::fs::symlink(outside.join("diary.md"), project.join("shared/file.md")).unwrap();
        std::os::unix::fs::symlink(&outside, project.join("folder")).unwrap();
        for dir in [project.join("shared"), project.join("folder")] {
            assert!(load_dir(&dir, Scope::Shared).is_empty(), "{}", dir.display());
        }
        assert_eq!(load_dir(&project.join("folder"), Scope::Global).len(), 1, "the user's own may be a link");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_what_is_no_memory_is_not_read() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        let shared = project.join(".brokspace-memory");
        for dir in [&shared, &project.join(".git"), &project.join("docs")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(project.join(".env"), "TOKEN=private\n").unwrap();
        std::fs::write(project.join(".env.md"), "TOKEN=private\n").unwrap();
        std::fs::write(project.join(".git/config"), "[remote]\n").unwrap();
        std::fs::write(project.join("docs/onboarding.md"), "# onboarding\n").unwrap();
        for (name, target) in
            [("env", "../.env"), ("env-md", "../.env.md"), ("git", "../.git/config"), ("docs", "../docs/onboarding.md")]
        {
            symlink(target, shared.join(format!("{name}.md"))).unwrap();
        }
        let ids: Vec<String> = load_dir(&shared, Scope::Shared).into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["docs"], "a link to another Markdown file of the project is still a memory");
        for name in ["env", "env-md", "git"] {
            assert!(find_in(&shared, Scope::Shared, name).is_none(), "{name}");
            // The same in a vault that is part of the project.
            assert!(!is_within(&shared.join(format!("{name}.md")), &resolved(&project)), "{name}");
        }
        assert!(is_within(&shared.join("docs.md"), &resolved(&project)));
        assert_eq!(load_dir(&shared, Scope::Global).len(), 4, "the user's own folders are theirs to arrange");
    }

    #[test]
    fn reads_the_status_a_version_states() {
        assert_eq!(stated_status("# no front matter"), Some("active"));
        assert_eq!(stated_status("---\r\ntitle: a\r\nbrok_status: stale\r\n---\r\nx"), Some("stale"));
        assert_eq!(stated_status("---\nbrok_status: nonsense\n---\n"), Some("needs-review"));
        assert_eq!(stated_status("---\ntitle: [\n---\n"), None);
        assert_eq!(crate::adr::stated_status("# A\r\n\r\n- Status: Proposed\r\n").as_deref(), Some("Proposed"));
        assert_eq!(crate::adr::stated_status("# A\n").as_deref(), Some(""));
        assert_eq!(crate::adr::stated_status(""), None);
    }

    #[test]
    fn save_list_find_and_forget() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let decision = NewMemory {
            kind: Some(Kind::Decision),
            tags: vec!["deploy".into(), "deploy".into(), " ".into()],
            ..note("Use pnpm 10 on Hostinger", "Corepack cannot start pnpm 12.")
        };
        let saved = dirs.save(Scope::Private, decision).unwrap();
        assert!(saved.id.ends_with("-use-pnpm-10-on-hostinger"), "{}", saved.id);
        assert_eq!(saved.tags, vec!["deploy"]);
        assert_eq!(saved.kind, Kind::Decision);
        dirs.save(Scope::Shared, note("Orders API", "checkout exposes /orders")).unwrap();
        dirs.save(Scope::Global, note("Prefer pnpm", "")).unwrap();

        assert_eq!(dirs.list().len(), 3);
        assert_eq!(dirs.find(&saved.id, None).unwrap().body, "Corepack cannot start pnpm 12.");
        assert!(dirs.find(&saved.id, Some(Scope::Shared)).is_none());

        // Same title again: a new id.
        let again = dirs.save(Scope::Private, note("Use pnpm 10 on Hostinger", "x")).unwrap();
        assert_ne!(again.id, saved.id);

        dirs.forget(&saved.id, None).unwrap();
        assert!(dirs.find(&saved.id, None).is_none());
        assert!(tmp.path().join("private").join(FORGOTTEN_DIR).join(format!("{}.md", saved.id)).is_file());
    }

    #[test]
    fn obsidian_scope_writes_into_the_vault_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = tmp.path().join("vault");
        std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
        // A note the user wrote by hand in Obsidian, with a wikilink.
        std::fs::create_dir_all(vault.join("Brokspace")).unwrap();
        std::fs::write(
            vault.join("Brokspace").join("idea.md"),
            "---\ntags:\n  - idea\n---\n\n# Cache plan\n\nSee [[Redis]].\n",
        )
        .unwrap();
        let dirs = MemoryDirs { obsidian: Some(vault.join("Brokspace")), ..dirs(tmp.path()) };

        let saved = dirs
            .save(Scope::Obsidian, NewMemory { kind: Some(Kind::Decision), ..note("Use Redis", "ttl 5m") })
            .unwrap();
        assert_eq!(saved.scope, Scope::Obsidian);
        assert_eq!(saved.path.parent().unwrap(), vault.join("Brokspace"));
        assert_eq!(dirs.find("idea", None).unwrap().title, "Cache plan");
        assert_eq!(dirs.list().len(), 2);

        // Secrets never reach a vault that a cloud service may sync.
        let leaked =
            dirs.save(Scope::Obsidian, note("Keys", "token ghp_abcdefghijklmnopqrstuvwxyz0123456789")).unwrap();
        assert!(!leaked.body.contains("ghp_"), "{}", leaked.body);

        dirs.forget(&saved.id, Some(Scope::Obsidian)).unwrap();
        assert!(vault.join("Brokspace").join(FORGOTTEN_DIR).join(format!("{}.md", saved.id)).is_file());
    }

    #[test]
    fn vault_notes_keep_their_path_as_id_and_read_obsidian_properties() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("Reunião de produto.md");
        std::fs::write(
            &path,
            "---\ntags: \"checkout, #orders\"\naliases:\n  - Pedidos\n---\nSee [[Carrinho]]. token ghp_abcdefghijklmnopqrstuvwxyz0123456789\n",
        )
        .unwrap();
        let note = read_vault_note(&path, "Projetos/Reunião de produto.md").unwrap();
        assert_eq!(note.id, "Projetos/Reunião de produto");
        assert_eq!(note.title, "Reunião de produto");
        assert_eq!(note.tags, ["checkout", "orders", "Pedidos"]);
        assert!(note.body.contains("[[Carrinho]]") && note.body.contains("[secret]"));
    }

    fn vault_dirs(root: &Path, names: ObsidianNames) -> MemoryDirs {
        std::fs::create_dir_all(root.join("vault")).unwrap();
        MemoryDirs { obsidian: Some(root.join("vault/Brokspace")), obsidian_names: names, ..dirs(root) }
    }

    #[test]
    fn title_named_notes_upsert_by_id_even_after_a_rename() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = vault_dirs(tmp.path(), ObsidianNames::Title);
        let first = dirs.save(Scope::Obsidian, note("Use Redis: sessions?", "ttl 5m")).unwrap();
        assert_eq!(first.path.file_name().unwrap(), "Use Redis sessions.md");
        let again = dirs.save(Scope::Obsidian, note("Use Redis: sessions?", "other")).unwrap();
        assert_eq!(again.path.file_name().unwrap(), "Use Redis sessions 2.md");
        assert_ne!(again.id, first.id);

        // The user renames the file in Obsidian and adds a property.
        let renamed = first.path.with_file_name("Sessões.md");
        let text = std::fs::read_to_string(&first.path).unwrap().replacen("---\n", "---\nstatus: accepted\n", 1);
        std::fs::remove_file(&first.path).unwrap();
        std::fs::write(&renamed, text).unwrap();
        assert_eq!(dirs.find(&first.id, Some(Scope::Obsidian)).unwrap().path, renamed);
        let updated = dirs
            .save(Scope::Obsidian, NewMemory { id: Some(first.id.clone()), ..note("Use Redis", "ttl 10m") })
            .unwrap();
        assert_eq!((&updated.path, &updated.id, &updated.created), (&renamed, &first.id, &first.created));
        let text = std::fs::read_to_string(&renamed).unwrap();
        assert!(text.contains("status: accepted") && text.contains(&format!("- {}", first.id)), "{text}");

        dirs.forget(&first.id, Some(Scope::Obsidian)).unwrap();
        assert!(!renamed.exists() && renamed.parent().unwrap().join(".forgotten/Sessões.md").exists());
        assert!(dirs.find(&first.id, None).is_none());
    }

    #[test]
    fn notes_link_related_memories_and_list_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = vault_dirs(tmp.path(), ObsidianNames::Title);
        dirs.save(Scope::Obsidian, note("Orders are idempotent", "per cart")).unwrap();
        let saved = dirs
            .save(
                Scope::Obsidian,
                note(
                    "Retry policy",
                    "Safe because orders are idempotent. See `src/retry.rs` and https://x.dev/a/b.html",
                ),
            )
            .unwrap();
        let text = std::fs::read_to_string(saved.path).unwrap();
        assert!(text.contains("[[Orders are idempotent|Orders are idempotent]]"), "{text}");
        assert!(text.contains("- src/retry.rs") && !text.contains("- x.dev"), "{text}");
    }

    #[test]
    fn export_copies_memories_once_keeping_ids_dates_and_masking() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = vault_dirs(tmp.path(), ObsidianNames::Title);
        let private = dirs.save(Scope::Private, note("Use Redis", "ttl 5m")).unwrap();
        dirs.save(Scope::Shared, note("API is versioned", "v1")).unwrap();
        dirs.save(Scope::Private, NewMemory { kind: Some(Kind::Session), ..note("chat", "x") }).unwrap();
        assert_eq!(dirs.export_to_obsidian().unwrap(), Export { written: 2, ..Export::default() });
        assert_eq!(dirs.export_to_obsidian().unwrap(), Export { unchanged: 2, ..Export::default() });
        let copy = dirs.find(&private.id, Some(Scope::Obsidian)).unwrap();
        assert_eq!((copy.created, copy.updated, copy.title), (private.created, private.updated, "Use Redis".into()));
    }

    #[test]
    fn names_are_safe_on_every_system() {
        let tmp = tempfile::tempdir().unwrap();
        for (title, expected) in [("a/b\\c [x] #y", "a b c x y"), ("CON", "id"), ("...", "id"), ("com1.notes", "id")] {
            assert_eq!(unique_name(tmp.path(), title, "id"), expected, "{title}");
        }
    }

    #[test]
    fn a_read_only_vault_is_never_written() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = MemoryDirs { obsidian_read_only: true, ..dirs(tmp.path()) };
        let error = dirs.save(Scope::Obsidian, note("x", "y")).unwrap_err().to_string();
        assert!(error.contains("read only"), "{error}");
        assert!(dirs.export_to_obsidian().unwrap_err().to_string().contains("read only"));
    }

    #[test]
    fn obsidian_scope_needs_a_vault() {
        let tmp = tempfile::tempdir().unwrap();
        let err = dirs(tmp.path()).save(Scope::Obsidian, note("x", "y")).unwrap_err().to_string();
        assert!(err.contains("memory.obsidian.vault"), "{err}");
    }

    #[test]
    fn upsert_keeps_created() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let first = dirs.save(Scope::Private, NewMemory { id: Some("session-1".into()), ..note("Q1", "a") }).unwrap();
        let second =
            dirs.save(Scope::Private, NewMemory { id: Some("session-1".into()), ..note("Q1", "a b") }).unwrap();
        assert_eq!(first.created, second.created);
        assert_eq!(second.body, "a b");
        assert_eq!(dirs.list().len(), 1);
        assert!(dirs.save(Scope::Private, NewMemory { id: Some("../x".into()), ..note("t", "") }).is_err());
    }

    #[test]
    fn hand_written_notes() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("shared")).unwrap();
        std::fs::write(tmp.path().join("shared").join("payments.md"), "# Payments flow\r\n\r\nStripe webhooks.\r\n")
            .unwrap();
        let memory = dirs(tmp.path()).find("payments", None).unwrap();
        assert_eq!(memory.title, "Payments flow");
        assert_eq!(memory.scope, Scope::Shared);
        assert_eq!(memory.kind, Kind::Note);
        assert!(!memory.updated.is_empty());
    }

    #[test]
    fn secrets_are_masked() {
        let text = "token ghp_abcdefghijklmnopqrstuvwxyz0123456789 and DB_PASSWORD=hunter2hunter \
                    url https://bob:s3cret@example.com key AKIAABCDEFGHIJKLMNOP";
        let masked = mask_secrets(text);
        assert!(!masked.contains("ghp_abc"), "{masked}");
        assert!(!masked.contains("hunter2"), "{masked}");
        assert!(!masked.contains("s3cret"), "{masked}");
        assert!(!masked.contains("AKIAABCD"), "{masked}");
        assert!(masked.contains("DB_PASSWORD=[secret]"), "{masked}");
        assert_eq!(mask_secrets("the token expires after 10 minutes"), "the token expires after 10 minutes");
    }

    #[test]
    fn secrets_are_found_by_kind() {
        let found = find_secrets("api_key = \"ghp_abcdefghijklmnopqrstuvwxyz0123456789\" password: hunter2hunter");
        assert_eq!(
            found,
            [SecretMatch::Token, SecretMatch::Assigned { name: "password".into(), value: "hunter2hunter".into() }],
            "the token is not counted again as an assignment"
        );
        assert!(find_secrets("the token expires after 10 minutes").is_empty());
    }

    #[test]
    fn dates() {
        assert_eq!(rfc3339_at(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_at(UNIX_EPOCH + std::time::Duration::from_secs(1_793_619_890)), "2026-11-02T11:44:50Z");
    }

    /// Keys brok does not own, in the shapes a newer brok or a person may use.
    const OTHERS: &str = "\
# written by hand
status: accepted # trailing
rating: 3
empty:
brok_schema: 1
brok_origin: inferred
brok_evidence:
- file:src/orders.rs#L10-40
- commit:1a2b3c4
nested:
  deeper:
    list: [1, two, {three: 3}]
  text: |-
    first
    ---
    last
people:
- name: Ana
  roles: [dev]
2026: a number as a key
tagged: !custom value
";

    fn front_of(path: &Path) -> BTreeMap<String, serde_yaml_ng::Value> {
        let text = std::fs::read_to_string(path).unwrap();
        let (yaml, _) = split_front_matter(&text).expect("front matter");
        serde_yaml_ng::from_str(yaml).unwrap()
    }

    fn write_file(path: &Path, front: &str, crlf: bool) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = format!("---\n{front}---\n\nold body\n");
        let text = if crlf { format!("\u{feff}{}", text.replace('\n', "\r\n")) } else { text };
        std::fs::write(path, text).unwrap();
    }

    fn replace(dirs: &MemoryDirs, scope: Scope, id: &str, kind: Option<Kind>) -> Memory {
        let new = NewMemory {
            id: Some(id.into()),
            kind,
            tags: vec!["new".into()],
            source: Some("cli".into()),
            ..note("New title", "new body")
        };
        dirs.save(scope, new).unwrap()
    }

    const SCOPES: [Scope; 4] = [Scope::Private, Scope::Shared, Scope::Global, Scope::Obsidian];

    #[test]
    fn a_rewrite_keeps_the_keys_brok_does_not_own_in_every_scope() {
        let known = "title: Old\nkind: fact\ntags: [old]\ncreated: 2026-01-02T03:04:05Z\nsource: mcp\n";
        let others: BTreeMap<String, serde_yaml_ng::Value> = serde_yaml_ng::from_str(OTHERS).unwrap();
        for scope in SCOPES {
            for crlf in [false, true] {
                let case = format!("{} crlf={crlf}", scope.as_str());
                let tmp = tempfile::tempdir().unwrap();
                let dirs = vault_dirs(tmp.path(), ObsidianNames::Id);
                let path = dirs.dir(scope).unwrap().join("item.md");
                write_file(&path, &format!("{known}{OTHERS}"), crlf);

                // Twice: what brok wrote is rewritten as safely as what a person wrote.
                for _ in 0..2 {
                    let saved = replace(&dirs, scope, "item", Some(Kind::Decision));
                    assert_eq!(
                        (saved.title.as_str(), saved.kind, saved.created.as_str(), saved.source.as_deref()),
                        ("New title", Kind::Decision, "2026-01-02T03:04:05Z", Some("cli")),
                        "{case}"
                    );
                    assert_eq!((saved.tags, saved.body.as_str()), (vec!["new".to_owned()], "new body"), "{case}");
                    let mut front = front_of(&path);
                    for key in ["title", "kind", "tags", "created", "updated", "source", "id"] {
                        front.remove(key);
                    }
                    // In the vault, `files` is brok's: derived from the evidence.
                    let files = (scope == Scope::Obsidian).then(|| strings(vec!["src/orders.rs".into()]));
                    assert_eq!(front.remove("files"), files, "{case}");
                    assert_eq!(front, others, "{case}");
                }
                // Comments are not kept (ADR 0027).
                let text = std::fs::read_to_string(&path).unwrap();
                assert!(!text.contains("written by hand") && !text.contains("trailing"), "{case}: {text}");
                assert!(!text.contains('\r'), "{case}: {text}");
            }
        }
    }

    #[test]
    fn vault_properties_are_the_users_outside_the_vault() {
        // `id`, `aliases`, `related` and `files` are brok's only in the vault.
        let front = "title: Old\nid: [not, an, id]\naliases: {a: b}\nrelated: just text\nfiles:\n  src: [a.rs]\n";
        for scope in [Scope::Private, Scope::Shared, Scope::Global] {
            let tmp = tempfile::tempdir().unwrap();
            let dirs = dirs(tmp.path());
            let path = dirs.dir(scope).unwrap().join("item.md");
            write_file(&path, front, false);
            let before = front_of(&path);
            assert_eq!(dirs.find("item", Some(scope)).unwrap().title, "Old", "{}", scope.as_str());
            let saved = replace(&dirs, scope, "item", None);
            assert_eq!(saved.title, "New title", "still readable: {}", scope.as_str());
            let after = front_of(&path);
            for key in ["id", "aliases", "related", "files"] {
                assert_eq!(after.get(key), before.get(key), "{} {key}", scope.as_str());
            }
        }
    }

    #[test]
    fn a_kind_brok_does_not_know_is_kept_unless_one_is_chosen() {
        for scope in SCOPES {
            for crlf in [false, true] {
                let case = format!("{} crlf={crlf}", scope.as_str());
                let tmp = tempfile::tempdir().unwrap();
                let dirs = vault_dirs(tmp.path(), ObsidianNames::Title);
                // In the vault the file may have any name: the id is a property.
                let (name, id) = match scope {
                    Scope::Obsidian => ("Some title.md", "id: item\n"),
                    _ => ("item.md", ""),
                };
                let path = dirs.dir(scope).unwrap().join(name);
                let front =
                    format!("{id}title: Old\nkind: constraint\ncreated: 2026-01-02T03:04:05Z\nbrok_schema: 1\n");
                write_file(&path, &front, crlf);
                let read = dirs.find("item", Some(scope)).expect("found");
                assert_eq!((read.kind, read.title.as_str()), (Kind::Note, "Old"), "{case}");

                let saved = replace(&dirs, scope, "item", None);
                assert_eq!((&saved.path, saved.created.as_str()), (&path, "2026-01-02T03:04:05Z"), "{case}");
                assert_eq!(front_of(&path)["kind"], serde_yaml_ng::Value::from("constraint"), "{case}");
                assert_eq!(front_of(&path)["brok_schema"], serde_yaml_ng::Value::from(1), "{case}");

                replace(&dirs, scope, "item", Some(Kind::Fact));
                assert_eq!(front_of(&path)["kind"], serde_yaml_ng::Value::from("fact"), "{case}");
                // A known kind is replaced as before when none is chosen.
                replace(&dirs, scope, "item", None);
                assert_eq!(front_of(&path)["kind"], serde_yaml_ng::Value::from("note"), "{case}");
            }
        }
    }

    #[test]
    fn a_known_key_of_the_wrong_type_does_not_cost_the_others() {
        for scope in SCOPES {
            let tmp = tempfile::tempdir().unwrap();
            let dirs = vault_dirs(tmp.path(), ObsidianNames::Id);
            let path = dirs.dir(scope).unwrap().join("item.md");
            write_file(&path, "title: Old\ntags: a, b\nstatus: accepted\naliases: [Other]\n", true);
            replace(&dirs, scope, "item", None);
            let front = front_of(&path);
            assert_eq!(front["status"], serde_yaml_ng::Value::from("accepted"), "{}", scope.as_str());
            assert_eq!(front["aliases"][0], serde_yaml_ng::Value::from("Other"), "{}", scope.as_str());
            assert_eq!(front["tags"][0], serde_yaml_ng::Value::from("new"), "{}", scope.as_str());
        }
    }

    #[test]
    fn a_new_memory_gets_only_the_keys_of_brok() {
        let tmp = tempfile::tempdir().unwrap();
        let saved = dirs(tmp.path()).save(Scope::Private, note("Plain", "x")).unwrap();
        assert_eq!(front_of(&saved.path).keys().collect::<Vec<_>>(), ["created", "kind", "title", "updated"]);
        let text = std::fs::read_to_string(saved.path).unwrap();
        assert!(text.starts_with("---\ntitle: Plain\nkind: note\ncreated: "), "{text}");
    }

    /// Files brok must not replace, with what it says about each.
    const BROKEN: [(&str, &str); 8] = [
        ("---\ntitle: Fix: the bug\n---\n\nneedle\n", "not valid YAML: mapping values are not allowed"),
        ("---\ntitle: a\ntitle: b\n---\n\nneedle\n", "duplicate entry with key \"title\""),
        ("---\ntitle: a\nmine: 1\nmine: 2\n---\n\nneedle\n", "duplicate entry with key \"mine\""),
        ("---\ntitle: a\n<<<<<<< HEAD\nkind: fact\n=======\nkind: note\n>>>>>>> x\n---\n\nneedle\n", "merge conflict"),
        ("---\ntags: [a,\n<<<<<<< HEAD\nb,\n=======\nc\n>>>>>>> x\n]\n---\n\nneedle\n", "merge conflict"),
        ("<<<<<<< HEAD\n---\ntitle: a\n---\nneedle\n=======\n---\ntitle: b\n---\n>>>>>>> x\n", "merge conflict"),
        ("---\ntitle: a\nkind: fact\n\nneedle\n", "no closing line that is exactly"),
        ("---\ntitle: a\n--- \nneedle\n", "no closing line that is exactly"),
    ];

    /// What a replacement of `item` says when it must fail, leaving the file as it was.
    fn refusal(dirs: &MemoryDirs, scope: Scope, path: &Path) -> String {
        let before = std::fs::read(path).unwrap();
        let files = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        let new = NewMemory { id: Some("item".into()), ..note("New title", "new body") };
        let error = dirs.save(scope, new).unwrap_err().to_string();
        assert_eq!(std::fs::read(path).unwrap(), before, "{error}");
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), files, "{error}");
        assert!(error.starts_with(&format!("{} was not replaced: ", path.display())), "{error}");
        error
    }

    #[test]
    fn a_file_with_invalid_front_matter_is_read_and_never_replaced() {
        for scope in SCOPES {
            for (text, problem) in BROKEN {
                for crlf in [false, true] {
                    let case = format!("{} crlf={crlf} {text:?}", scope.as_str());
                    let tmp = tempfile::tempdir().unwrap();
                    let dirs = vault_dirs(tmp.path(), ObsidianNames::Id);
                    let path = dirs.dir(scope).unwrap().join("item.md");
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    let text = if crlf { format!("\u{feff}{}", text.replace('\n', "\r\n")) } else { text.to_owned() };
                    std::fs::write(&path, text).unwrap();

                    let read = dirs.find("item", Some(scope)).expect("found");
                    assert!(read.body.contains("needle"), "{case}");
                    assert_eq!(read.warnings.len(), 1, "{case}");
                    assert!(read.warnings[0].contains(problem), "{case}: {:?}", read.warnings);
                    assert_eq!(dirs.list().len(), 1, "{case}");
                    assert!(refusal(&dirs, scope, &path).contains(problem), "{case}");
                }
            }
        }
    }

    #[test]
    fn a_yaml_error_names_the_line_of_the_file() {
        let problem = front_matter_problem("---\ntitle: a\nb: @x\n---\n").unwrap();
        assert!(problem.contains("line 3 "), "{problem}");
    }

    #[test]
    fn a_file_that_is_not_text_is_never_replaced() {
        for scope in SCOPES {
            let tmp = tempfile::tempdir().unwrap();
            let dirs = vault_dirs(tmp.path(), ObsidianNames::Id);
            let path = dirs.dir(scope).unwrap().join("item.md");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"caf\xe9\n").unwrap();
            assert!(refusal(&dirs, scope, &path).contains("cannot be read"), "{}", scope.as_str());
        }
    }

    #[test]
    fn a_newer_brok_schema_is_read_and_never_replaced() {
        for scope in SCOPES {
            for version in ["2", "17", "1.5"] {
                let tmp = tempfile::tempdir().unwrap();
                let dirs = vault_dirs(tmp.path(), ObsidianNames::Id);
                let path = dirs.dir(scope).unwrap().join("item.md");
                let front = format!("title: Newer\nkind: constraint\ntags: [a]\nbrok_schema: {version}\n");
                write_file(&path, &front, true);
                let read = dirs.find("item", Some(scope)).expect("found");
                assert_eq!((read.title.as_str(), read.body.as_str()), ("Newer", "old body"));
                assert_eq!((read.tags, read.warnings), (vec!["a".to_owned()], Vec::new()));
                let error = refusal(&dirs, scope, &path);
                assert!(error.contains(&format!("brok_schema {version}")) && error.contains("Update brok"), "{error}");
            }
        }
    }

    #[test]
    fn files_that_are_valid_stay_replaceable_and_have_no_warning() {
        let valid = [
            "",
            "---",
            "---\n",
            "just a line\n",
            "# Title\n\ntext\n\n---\n\nmore\n",
            "---\n\ntext after a rule\n",
            "---\n# Heading\n\ntext\n",
            "---\nSee also: the docs\n",
            "---\nhttps://example.com\n",
            "---\n---\nbody\n",
            "---\n# only a comment\n---\nbody\n",
            "---\n- a list\n- of two\n---\nbody\n",
            "---\ntitle: a\n---",
            "---\ntitle: a\n---\n\n<<<<<<< HEAD\nbody\n=======\nother\n>>>>>>> x\n",
            "---\ntags: a, b\naliases:\n- \"[[Other]]\"\nlink: [[Note]]\n---\nbody\n",
            "---\nbase: &base {a: 1}\ncopy: *base\nmerged:\n  <<: *base\n---\nbody\n",
            "---\ntext: |\n  title: a\n  title: b\n  <<<<<<< HEAD\n  ---\nquoted: \"<<<<<<< x\"\n---\nbody\n",
            "---\n~: x\ntrue: y\n1: a\n\"1\": b\n? [a, b]\n: c\ntagged: !t [1]\nkey:\tvalue\n---\nbody\n",
            "---\nbig: 99999999999999999999\nsmall: -99999999999999999999\n---\nbody\n",
            "---\nbrok_schema: 1\n---\nbody\n",
            "---\nbrok_schema: 0\n---\nbody\n",
            "---\nbrok_schema: \"2\"\n---\nbody\n",
            "---\nschema: 9\n---\nbody\n",
        ];
        for scope in SCOPES {
            for text in valid {
                for (bom, crlf) in [(false, false), (true, false), (false, true), (true, true)] {
                    let case = format!("{} bom={bom} crlf={crlf} {text:?}", scope.as_str());
                    let tmp = tempfile::tempdir().unwrap();
                    let dirs = vault_dirs(tmp.path(), ObsidianNames::Id);
                    let path = dirs.dir(scope).unwrap().join("item.md");
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    let mut text = if crlf { text.replace('\n', "\r\n") } else { text.to_owned() };
                    if bom {
                        text.insert(0, '\u{feff}');
                    }
                    std::fs::write(&path, text).unwrap();
                    assert_eq!(dirs.find("item", Some(scope)).expect("found").warnings, Vec::<String>::new(), "{case}");
                    assert_eq!(replace(&dirs, scope, "item", None).title, "New title", "{case}");
                }
            }
        }
    }

    #[test]
    fn a_broken_note_named_after_its_title_keeps_its_id() {
        for text in ["---\nid: \"item\"\ntitle: a: b\n---\nbody\n", "---\ntitle: a\nid: item\n\nbody\n"] {
            let tmp = tempfile::tempdir().unwrap();
            let dirs = vault_dirs(tmp.path(), ObsidianNames::Title);
            let path = dirs.dir(Scope::Obsidian).unwrap().join("Use Redis.md");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            assert_eq!(dirs.find("item", None).expect("found").path, path);
            refusal(&dirs, Scope::Obsidian, &path);

            // Forgetting moves the file as it is.
            dirs.forget("item", None).unwrap();
            let moved = path.parent().unwrap().join(FORGOTTEN_DIR).join("Use Redis.md");
            assert_eq!(std::fs::read_to_string(moved).unwrap(), text);
        }
    }

    #[test]
    fn export_leaves_protected_notes_and_copies_the_others() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = vault_dirs(tmp.path(), ObsidianNames::Id);
        let source = |id: &str| {
            let path = dirs.private.join(format!("{id}.md"));
            write_file(
                &path,
                &format!("title: {id}\ncreated: 2026-01-01T00:00:00Z\nupdated: 2099-01-01T00:00:00Z\n"),
                false,
            );
        };
        let target = |id: &str, front: &str| {
            let path = dirs.dir(Scope::Obsidian).unwrap().join(format!("{id}.md"));
            write_file(&path, front, false);
            (path.clone(), std::fs::read_to_string(path).unwrap())
        };
        for id in ["broken", "newer", "plain"] {
            source(id);
        }
        // The broken note looks newer than its source: it still is not up to date.
        let broken = target("broken", "updated: 2199-01-01T00:00:00Z\ntitle: a: b\n");
        let newer = target("newer", "title: Newer\nupdated: 2026-01-01T00:00:00Z\nbrok_schema: 2\n");

        let error = dirs.export_to_obsidian().unwrap_err().to_string();
        assert!(error.starts_with("exported 1 memories (0 already up to date), but not these:\n"), "{error}");
        for (path, text) in [&broken, &newer] {
            assert!(error.contains(&format!("{} was not replaced: ", path.display())), "{error}");
            assert_eq!(&std::fs::read_to_string(path).unwrap(), text);
        }
        assert!(dirs.find("plain", Some(Scope::Obsidian)).is_some());

        // A newer note that is not older than its source needs no replacement.
        std::fs::remove_file(dirs.private.join("broken.md")).unwrap();
        target("newer", "title: Newer\nupdated: 2199-01-01T00:00:00Z\nbrok_schema: 2\n");
        assert_eq!(dirs.export_to_obsidian().unwrap(), Export { unchanged: 2, ..Export::default() });
    }

    #[test]
    fn forgetting_never_replaces_a_forgotten_memory() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let path = dirs.private.join("item.md");
        for text in ["one", "two", "three", "four"] {
            std::fs::create_dir_all(&dirs.private).unwrap();
            std::fs::write(&path, text).unwrap();
            dirs.forget("item", Some(Scope::Private)).unwrap();
        }
        let mut kept: Vec<String> = std::fs::read_dir(dirs.private.join(FORGOTTEN_DIR))
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        kept.sort();
        assert_eq!(kept, ["four", "one", "three", "two"]);
    }
}
