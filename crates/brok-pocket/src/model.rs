//! The micro-context model, `pocket.json` schema 1. Fields are declared in alphabetical order so the JSON keys come
//! out sorted whatever serde_json features other crates turn on.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A compiled pocket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pocket {
    /// When the pocket applies to a workspace. Empty lists mean always.
    pub applies_to: AppliesTo,
    /// Most tokens the pocket's items may take in a Context Pack.
    pub budget_tokens: u32,
    /// [`crate::COMPILER`].
    pub compiler: String,
    /// One line about the pocket.
    pub description: String,
    /// Items, sorted by id.
    pub items: Vec<Item>,
    /// Item-to-item links from `relates_to.items`, sorted.
    pub links: Vec<Link>,
    /// The pocket name (= its folder).
    pub name: String,
    /// [`crate::SCHEMA`].
    pub schema: u32,
    /// `tree-v1` digest of the normalized sources (`POCKET.md` and `items/*`).
    pub source_digest: String,
    /// Counts.
    pub stats: Stats,
    /// The body of `POCKET.md`.
    pub summary: String,
    /// Topics, as written.
    pub topics: Vec<String>,
}

/// `applies_to` of `POCKET.md`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliesTo {
    /// Globs of files that must exist in the workspace.
    pub files: Vec<String>,
    /// Languages, named as `brok recommend` detects them.
    pub languages: Vec<String>,
    /// Globs of the workspace paths the pocket is about.
    pub paths: Vec<String>,
}

/// One item of a pocket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// The text, trimmed.
    pub body: String,
    /// The file stem.
    pub id: String,
    /// `note`, `decision` or `fact`.
    pub kind: String,
    /// What the item is about.
    pub relates_to: RelatesTo,
    /// Tags, as written.
    pub tags: Vec<String>,
    /// BM25 terms of title, tags and body, with their counts.
    pub terms: BTreeMap<String, u32>,
    /// The title.
    pub title: String,
    /// Estimated tokens of the title and body, as `brok pack` estimates.
    pub tokens: u32,
}

/// `relates_to` of an item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelatesTo {
    /// Ids of other items of the same pocket.
    pub items: Vec<String>,
    /// Globs over workspace paths.
    pub paths: Vec<String>,
    /// Symbol names.
    pub symbols: Vec<String>,
}

/// A link from one item to another.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Link {
    /// The item that names the other.
    pub from: String,
    /// The item named.
    pub to: String,
}

/// Counts of a pocket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stats {
    /// Number of items.
    pub items: u32,
    /// Bytes of the normalized sources.
    pub source_bytes: u32,
    /// Estimated tokens of all items.
    pub tokens: u32,
}

impl Pocket {
    /// The bytes of `pocket.json`: pretty JSON with a final newline.
    pub fn to_json(&self) -> String {
        let mut json = serde_json::to_string_pretty(self).expect("a pocket always serializes: plain data");
        json.push('\n');
        json
    }
}
