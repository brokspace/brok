//! What a memory records as engineering knowledge (ADR 0027): the `brok_` keys
//! of its front matter, and what brok works out from them.
//!
//! Shared memories arrive with a clone and agents save memories, so no key of a
//! file can say that the user confirmed it. brok computes the [`Standing`] from
//! where the file is, and what a file says can only lower it.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use serde_yaml_ng::Value;

use crate::memory::{Memory, Scope, is_id, mask_reference};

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

/// Where an item is in its life.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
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

/// A link from an item to code, a commit or a document: `<type>:<target>`,
/// optionally followed by ` @<algorithm>:<hex>`. It is read and shown, not
/// resolved.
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
    Ok(Evidence { kind, target, fingerprint: found.get(3).map(|f| f.as_str().to_owned()) })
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
    fn references_are_an_id_with_an_optional_scope() {
        assert_eq!(parse_reference("a-1"), Some((None, "a-1")));
        assert_eq!(parse_reference("shared:a_1"), Some((Some(Scope::Shared), "a_1")));
        for text in ["", "a.md", "../a", "Shared:a", "link:a", "shared:", "a b", "shared:private:a"] {
            assert_eq!(parse_reference(text), None, "{text:?}");
        }
    }
}
