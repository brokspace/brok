//! Pocket Context (ADR 0045): a small, curated set of notes, decisions and facts about a stack, a domain or a team
//! practice, written as Markdown or YAML and compiled into a deterministic micro-context model (`pocket.json`).
//!
//! This crate is the reference for the format. It reads the sources of a pocket, checks them against the limits that
//! keep a pocket curated (all problems at once, each with a stable code), compiles them into [`Pocket`] and ranks the
//! items of a pocket for a task ([`preview`]). It never prints and never touches the network or a workspace.
//!
//! The shared test vectors under `tests/vectors/` pin the behaviour: valid pockets with their expected `pocket.json`,
//! invalid ones with their expected problem codes. brok-shard-check and the Hub implement the same specification
//! against those vectors.
//!
//! Determinism: sources are read as UTF-8 with `\r\n` turned into `\n` before anything else (sizes, digest, parsing),
//! paths use `/`, items are sorted by id and every map is sorted, so the same sources give the same bytes on every
//! platform.

mod digest;
mod model;
mod parse;
mod preview;
mod read;
mod scaffold;
mod text;

pub use model::{AppliesTo, Item, Link, Pocket, RelatesTo, Stats};
pub use parse::compile;
pub use preview::{Picked, Preview, WorkspaceView, preview};
pub use read::{PocketReport, Report, build_dir, check_dir, read_pocket};
pub use scaffold::{ScaffoldError, scaffold};
pub use text::{estimate_tokens, tokenize};

use serde::Serialize;

/// Version of the `pocket.json` format.
pub const SCHEMA: u32 = 1;

/// Name and version of the compiler written into every model. It changes only when the compiled output of the same
/// sources changes, never with the version of brok.
pub const COMPILER: &str = "brok-pocket/1";

/// The file that makes a folder a pocket.
pub const POCKET_FILE: &str = "POCKET.md";

/// The compiled model, next to `POCKET.md`. It is not a source.
pub const MODEL_FILE: &str = "pocket.json";

/// The folder of the items, inside a pocket.
pub const ITEMS_DIR: &str = "items";

/// Kinds an item can have (as memories). `constraint`, `convention`, `discovery` and `risk` are tags.
pub const KINDS: [&str; 3] = ["note", "decision", "fact"];

/// The limits that keep a pocket curated (ADR 0045, section 3). Sizes are in bytes of the normalized source.
pub mod limits {
    /// Largest `POCKET.md`.
    pub const POCKET_MD_BYTES: usize = 4 * 1024;
    /// Largest item file.
    pub const ITEM_BYTES: usize = 8 * 1024;
    /// Longest item body, in characters.
    pub const BODY_CHARS: usize = 1500;
    /// Most items in a pocket.
    pub const ITEMS: usize = 50;
    /// Largest total of the sources of a pocket.
    pub const SOURCE_BYTES: usize = 64 * 1024;
    /// `budget_tokens` when `POCKET.md` does not set it.
    pub const BUDGET_DEFAULT: u32 = 1200;
    /// Largest `budget_tokens`.
    pub const BUDGET_MAX: u32 = 4000;
    /// Most pockets in a shard.
    pub const POCKETS_PER_SHARD: usize = 10;
}

/// Stable problem codes. Tools and the test vectors name these; the messages may change.
pub mod codes {
    /// The folder holds no pocket, or a shard declares no contexts folder.
    pub const NO_POCKETS: &str = "no_pockets";
    /// A shard with more than [`crate::limits::POCKETS_PER_SHARD`] pockets.
    pub const TOO_MANY_POCKETS: &str = "too_many_pockets";
    /// A folder of a contexts folder with no `POCKET.md`.
    pub const MISSING_POCKET_MD: &str = "missing_pocket_md";
    /// A pocket folder name that is not lowercase kebab-case.
    pub const INVALID_NAME: &str = "invalid_name";
    /// `name` in `POCKET.md` is not the folder name.
    pub const NAME_MISMATCH: &str = "name_mismatch";
    /// Front matter that is missing or not a YAML mapping.
    pub const FRONT_MATTER: &str = "front_matter";
    /// A required key is missing or empty.
    pub const MISSING_FIELD: &str = "missing_field";
    /// A key has a value of the wrong type.
    pub const INVALID_FIELD: &str = "invalid_field";
    /// A key the format does not know.
    pub const UNKNOWN_KEY: &str = "unknown_key";
    /// A `brok_` key: brok works those out itself.
    pub const BROK_KEY: &str = "brok_key";
    /// `budget_tokens` that is 0 or over [`crate::limits::BUDGET_MAX`].
    pub const INVALID_BUDGET: &str = "invalid_budget";
    /// The items' estimated tokens exceed `budget_tokens`.
    pub const OVER_BUDGET: &str = "over_budget";
    /// `POCKET.md` over [`crate::limits::POCKET_MD_BYTES`].
    pub const POCKET_MD_TOO_LARGE: &str = "pocket_md_too_large";
    /// An item file over [`crate::limits::ITEM_BYTES`].
    pub const ITEM_TOO_LARGE: &str = "item_too_large";
    /// An item body over [`crate::limits::BODY_CHARS`] characters.
    pub const BODY_TOO_LONG: &str = "body_too_long";
    /// No item in the pocket.
    pub const NO_ITEMS: &str = "no_items";
    /// More than [`crate::limits::ITEMS`] items.
    pub const TOO_MANY_ITEMS: &str = "too_many_items";
    /// Sources over [`crate::limits::SOURCE_BYTES`] in total.
    pub const POCKET_TOO_LARGE: &str = "pocket_too_large";
    /// `kind` is not one of [`crate::KINDS`].
    pub const INVALID_KIND: &str = "invalid_kind";
    /// An item file name that is not a kebab-case id.
    pub const INVALID_ID: &str = "invalid_id";
    /// Two item files with the same id (`x.md` and `x.yml`).
    pub const DUPLICATE_ID: &str = "duplicate_id";
    /// `relates_to.items` names an item the pocket does not have.
    pub const UNKNOWN_ITEM: &str = "unknown_item";
    /// A glob that does not parse.
    pub const INVALID_GLOB: &str = "invalid_glob";
    /// A link to a file outside the pocket.
    pub const EXTERNAL_LINK: &str = "external_link";
    /// Something that looks like a secret.
    pub const SECRET: &str = "secret";
    /// A source that is not UTF-8.
    pub const NOT_UTF8: &str = "not_utf8";
    /// A file or folder the format has no place for, or a link.
    pub const UNEXPECTED_FILE: &str = "unexpected_file";
    /// A file that could not be read.
    pub const IO: &str = "io";
}

/// One problem found in the sources, with a stable code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    /// Stable code, one of [`codes`].
    pub code: &'static str,
    /// Path of the file, relative to the folder that was checked, with `/` separators.
    pub path: String,
    /// What is wrong and what to do.
    pub message: String,
}

impl Problem {
    pub(crate) fn new(code: &'static str, path: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code, path: path.into(), message: message.into() }
    }
}
