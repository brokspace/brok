//! `brok pocket new`: a pocket that passes the check, to edit.

use std::path::{Path, PathBuf};

use crate::{ITEMS_DIR, POCKET_FILE};

/// Why a pocket could not be created.
#[derive(Debug)]
pub enum ScaffoldError {
    /// The name is not lowercase kebab-case.
    InvalidName(String),
    /// The folder exists.
    Exists(PathBuf),
    /// Writing failed.
    Io(std::io::Error),
}

impl std::fmt::Display for ScaffoldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidName(name) => {
                write!(f, "`{name}` is not a pocket name: use lowercase kebab-case (a-z, 0-9, -), 2 to 64 characters")
            }
            Self::Exists(path) => write!(f, "{} exists: pick another name or edit it", path.display()),
            Self::Io(e) => write!(f, "cannot write the pocket: {e}"),
        }
    }
}

impl std::error::Error for ScaffoldError {}

/// Creates `<shard_dir>/contexts/<name>/` with a `POCKET.md` and one item. Never overwrites. Returns the folder.
pub fn scaffold(shard_dir: &Path, name: &str) -> Result<PathBuf, ScaffoldError> {
    if !crate::parse::valid_name(name) {
        return Err(ScaffoldError::InvalidName(name.to_owned()));
    }
    let dir = shard_dir.join("contexts").join(name);
    if dir.exists() {
        return Err(ScaffoldError::Exists(dir));
    }
    let pocket = format!(
        "---\nname: {name}\ndescription: One line on what this pocket knows and when it helps.\ntopics: [{name}]\n\
         applies_to:\n  languages: []\n  files: []\nbudget_tokens: 1200\n---\n\n\
         A short summary: what the items cover and when an agent should use them.\n"
    );
    let item = "---\ntitle: One rule, decision or fact per item\nkind: note\ntags: [convention]\n---\n\n\
                Write the rule in two or three sentences, then why it holds. Keep it general: no repository names,\n\
                hosts or secrets. Link items with `relates_to: {items: [other-item]}`.\n";
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(dir.join(ITEMS_DIR))?;
        std::fs::write(dir.join(POCKET_FILE), pocket)?;
        std::fs::write(dir.join(ITEMS_DIR).join("first-item.md"), item)
    };
    write().map_err(ScaffoldError::Io)?;
    Ok(dir)
}
