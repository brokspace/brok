//! Per-user state shared by every workspace.
//!
//! - **Model cache**: embedding models are downloaded once per user, not per
//!   project (`$BROK_MODELS_DIR`, else the OS cache directory).
//! - **Defaults**: the LLM chosen with `brok setup llm` becomes the default
//!   for every new workspace (`$BROK_CONFIG_DIR/config.yml`, else the OS
//!   config directory).
//! - **Level**: the default of `brok level set <level> --user`,
//!   used where a workspace sets none ([`crate::level`]).
//! - **Hub**: `brok hub reports off` turns off install reports to the Shard Hub
//!   for every workspace of this user (brokspace/brok#600).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::LlmConfig;
use crate::error::{CoreError, Result};
use crate::level::Choice;

/// Overrides the model cache directory.
pub const MODELS_DIR_ENV: &str = "BROK_MODELS_DIR";
/// Overrides the user configuration directory.
pub const CONFIG_DIR_ENV: &str = "BROK_CONFIG_DIR";

/// Shared embedding model cache (`~/.cache/brokspace/models` on Linux,
/// `~/Library/Caches/brokspace/models` on macOS, `%LOCALAPPDATA%\brokspace\models`
/// on Windows).
pub fn models_dir() -> Option<PathBuf> {
    std::env::var_os(MODELS_DIR_ENV)
        .map(PathBuf::from)
        .or_else(|| dirs::cache_dir().map(|dir| dir.join("brokspace").join("models")))
}

/// The folder agent CLIs (`kind: cli`) run in, so that they find no
/// repository's settings: `~/.cache/brokspace/agent-cli` on Linux,
/// `~/Library/Caches/brokspace/agent-cli` on macOS,
/// `%LOCALAPPDATA%\brokspace\agent-cli` on Windows. Not the system's
/// temporary folder, where other users of the machine can put files that a CLI
/// finds by looking in the folders above its own.
pub fn agent_cli_dir() -> Option<PathBuf> {
    dirs::cache_dir().map(|dir| dir.join("brokspace").join("agent-cli"))
}

/// Whether `folder` is the user's home directory or holds it.
pub fn holds_home(folder: &Path) -> bool {
    let canonical = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    dirs::home_dir().is_some_and(|home| canonical(&home).starts_with(canonical(folder)))
}

/// Directory of the user configuration.
pub fn config_dir() -> Option<PathBuf> {
    std::env::var_os(CONFIG_DIR_ENV).map(PathBuf::from).or_else(|| dirs::config_dir().map(|dir| dir.join("brokspace")))
}

/// Defaults applied to new workspaces.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserConfig {
    /// LLM routing chosen with `brok setup llm`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub llm: Option<LlmConfig>,
    /// Level chosen with `brok level set --user`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<Choice>,
    /// Deprecated 0.21.0 `collaboration` key, read only: folded into `level`
    /// on load and dropped on the next save.
    #[serde(default, skip_serializing)]
    pub collaboration: Option<crate::level::deprecated::Collaboration>,
    /// Shard Hub settings of this user (`brok hub reports on|off`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub: Option<UserHubConfig>,
}

/// The Shard Hub settings a person keeps for every workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserHubConfig {
    /// `false` turns off install reports to the Hub for this user, whatever `brok.yml` says; `true` or unset leaves
    /// the decision to `brok.yml` and `BROK_HUB_REPORT_INSTALLS` (any of them set to off wins).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_installs: Option<bool>,
}

impl UserConfig {
    /// Path of the user configuration file.
    pub fn path() -> Option<PathBuf> {
        config_dir().map(|dir| dir.join("config.yml"))
    }

    /// Loads the user configuration; a missing or unreadable file yields the
    /// defaults (with a warning for the latter).
    pub fn load() -> Self {
        Self::path().map(|path| Self::load_from(&path)).unwrap_or_default()
    }

    /// Loads from an explicit file.
    pub fn load_from(path: &std::path::Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else { return Self::default() };
        let mut config: Self = serde_yaml_ng::from_str(&text).unwrap_or_else(|e| {
            tracing::warn!(path = %path.display(), error = %e, "ignoring unreadable user configuration");
            Self::default()
        });
        if let Some(old) = config.collaboration.take() {
            config.level = config.level.or(Some(old.choice()));
        }
        config
    }

    /// Persists the user configuration.
    pub fn save(&self) -> Result<PathBuf> {
        let path = Self::path().ok_or_else(|| CoreError::Config("cannot locate the user config directory".into()))?;
        self.save_to(&path)?;
        Ok(path)
    }

    /// Persists to an explicit file.
    pub fn save_to(&self, path: &std::path::Path) -> Result<()> {
        let yaml = serde_yaml_ng::to_string(self).map_err(|e| CoreError::Config(e.to_string()))?;
        let text = format!(
            "# Brokspace defaults of this user (written by `brok setup llm`, `brok level set --user` and `brok hub reports`).\n{yaml}"
        );
        crate::fsutil::write_atomic(path, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("config.yml");
        assert_eq!(UserConfig::load_from(&path), UserConfig::default());
        let config = UserConfig { llm: Some(LlmConfig::default()), ..UserConfig::default() };
        config.save_to(&path).unwrap();
        assert_eq!(UserConfig::load_from(&path), config);
        std::fs::write(&path, "collaboration:\n  mode: junior\n").unwrap();
        let old = UserConfig::load_from(&path);
        assert_eq!(old.level, Some(crate::level::Choice::new(crate::level::Level::Guided, None)), "0.21.0 mode read");
        old.save_to(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("level: guided") && !text.contains("collaboration"), "{text}");
        std::fs::write(&path, "hub:\n  report_installs: false\n").unwrap();
        let hub = UserConfig::load_from(&path);
        assert_eq!(hub.hub.and_then(|h| h.report_installs), Some(false));
        std::fs::write(&path, "nope: [").unwrap();
        assert_eq!(UserConfig::load_from(&path), UserConfig::default(), "corrupt files fall back to defaults");
    }
}
