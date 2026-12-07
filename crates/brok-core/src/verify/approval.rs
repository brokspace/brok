//! Which validation profiles the user approved. Kept in the user's
//! configuration directory, never in the repository.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{CoreError, Result};
use crate::validation::ValidationProfile;

const VERSION: u32 = 1;

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    version: u32,
    /// Workspace root → profile name → fingerprint.
    workspaces: BTreeMap<String, BTreeMap<String, String>>,
}

/// Identifies what was approved: any change to the profile gives another one.
pub fn fingerprint(profile: &ValidationProfile) -> String {
    let json = serde_json::to_vec(profile).expect("a profile of strings and numbers serializes");
    hex::encode(Sha256::digest(json))
}

/// The approvals file.
#[derive(Debug, Clone)]
pub struct Approvals {
    path: PathBuf,
}

impl Approvals {
    /// The user's approvals; `None` without a configuration directory.
    pub fn user() -> Option<Self> {
        crate::user::config_dir().map(|dir| Self::at(dir.join("approvals.json")))
    }

    /// Approvals kept in `path`.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Whether this exact profile of the workspace at `root` was approved. A
    /// file that cannot be read approves nothing.
    pub fn approved(&self, root: &Path, name: &str, profile: &ValidationProfile) -> bool {
        self.read().workspaces.get(&key(root)).and_then(|profiles| profiles.get(name)) == Some(&fingerprint(profile))
    }

    /// Records the approval.
    pub fn approve(&self, root: &Path, name: &str, profile: &ValidationProfile) -> Result<()> {
        let mut file = self.read();
        file.version = VERSION;
        file.workspaces.entry(key(root)).or_default().insert(name.to_owned(), fingerprint(profile));
        let json = serde_json::to_vec_pretty(&file).map_err(|e| CoreError::Config(e.to_string()))?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| CoreError::io(dir, e))?;
        }
        crate::fsutil::write_atomic(&self.path, &json)
    }

    fn read(&self) -> File {
        std::fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<File>(&bytes).ok())
            .filter(|file| file.version == VERSION)
            .unwrap_or_default()
    }
}

/// The workspace as one directory, however it was reached.
fn key(root: &Path) -> String {
    crate::workspace::dunce_canonicalize(root).unwrap_or_else(|_| root.to_path_buf()).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validation::ValidationStep;

    fn profile(command: &str) -> ValidationProfile {
        ValidationProfile {
            steps: vec![ValidationStep {
                name: "tests".into(),
                command: command.into(),
                args: Vec::new(),
                paths: Vec::new(),
                timeout_secs: 600,
                required: true,
            }],
            confine: None,
        }
    }

    #[test]
    fn approval_covers_one_workspace_one_profile_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let (one, other) = (dir.path().join("one"), dir.path().join("other"));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let approvals = Approvals::at(dir.path().join("config/approvals.json"));
        assert!(!approvals.approved(&one, "default", &profile("cargo")));

        approvals.approve(&one, "default", &profile("cargo")).unwrap();
        assert!(approvals.approved(&one, "default", &profile("cargo")));
        assert!(!approvals.approved(&one, "default", &profile("make")), "a changed command");
        assert!(!approvals.approved(&one, "release", &profile("cargo")), "another profile");
        assert!(!approvals.approved(&other, "default", &profile("cargo")), "another workspace");

        let mut confined = profile("cargo");
        confined.confine = Some(Default::default());
        assert!(!approvals.approved(&one, "default", &confined), "confinement settings are part of it");
        approvals.approve(&one, "default", &confined).unwrap();
        let mut wider = confined.clone();
        wider.confine = Some(crate::validation::ConfineConfig { write: vec!["~/.cargo".into()] });
        assert!(!approvals.approved(&one, "default", &wider), "an added folder");
        approvals.approve(&one, "default", &profile("cargo")).unwrap();

        let mut slower = profile("cargo");
        slower.steps[0].timeout_secs = 900;
        assert!(!approvals.approved(&one, "default", &slower), "any change");
    }

    /// A profile without `confine` keeps the hash it had before the key
    /// existed, so approvals given to an older brok still hold.
    #[test]
    fn a_profile_without_confinement_hashes_as_before() {
        let json = serde_json::to_string(&profile("cargo")).unwrap();
        assert_eq!(json, r#"{"steps":[{"name":"tests","command":"cargo","timeout_secs":600,"required":true}]}"#);
    }

    #[test]
    fn a_damaged_file_approves_nothing_and_can_be_written_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("approvals.json");
        std::fs::write(&path, "not json").unwrap();
        let approvals = Approvals::at(&path);
        assert!(!approvals.approved(dir.path(), "default", &profile("cargo")));
        approvals.approve(dir.path(), "default", &profile("cargo")).unwrap();
        assert!(approvals.approved(dir.path(), "default", &profile("cargo")));
    }
}
