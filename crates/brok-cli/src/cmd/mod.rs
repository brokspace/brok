//! One module per subcommand.

pub mod ask;
pub mod bug;
pub mod bus;
pub mod chat;
pub mod config;
pub mod consent_stdio;
pub mod context;
pub mod daemon;
pub mod decisions;
pub mod doctor;
pub mod export;
pub mod git_assist;
pub mod hub;
pub mod index;
pub mod init;
pub mod insights;
pub mod integration;
pub mod isolate;
pub mod level;
pub mod link;
pub mod llm;
pub mod mcp;
pub mod memory;
pub mod migrate;
pub mod model;
pub mod outside;
pub mod pack;
pub mod pocket;
pub mod recommend;
pub mod review_baseline;
pub mod review_model;
pub mod review_report;
pub mod run;
pub mod scope;
pub mod search;
pub mod secret;
pub mod service;
pub mod setup;
pub mod shard;
pub mod shard_hub;
pub mod shard_metrics;
pub mod shard_submit;
pub mod shard_template;
pub mod skill;
pub mod stats;
pub mod status;
pub mod storage;
pub mod store;
pub mod sync;
pub mod timeline;
pub mod trust;
pub mod upgrade;
pub mod usage;
pub mod verify;
pub mod work;
pub mod workspace;

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use brok_core::Workspace;
use brok_index::Embedder;

/// A mistake in the command line that clap cannot see: exits with 2, like the ones it can, and prints no output on
/// stdout.
#[derive(Debug)]
pub struct UsageError(pub String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

/// A failure that was already reported in the command's own way (the `error` event of `--consent-stdio`): exit with 1
/// and print nothing more.
#[derive(Debug)]
pub struct Reported;

impl std::fmt::Display for Reported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("failed")
    }
}

impl std::error::Error for Reported {}

/// Opens the workspace containing `cwd`.
pub fn workspace(cwd: &Path) -> Result<Workspace> {
    Ok(Workspace::discover(cwd)?)
}

/// Loads the embedder for search: failures degrade to BM25 with a warning.
pub fn embedder_for_search(workspace: &Workspace) -> Option<Arc<dyn Embedder>> {
    match brok_index::load_embedder_for(workspace.config(), &workspace.paths().models) {
        Ok(embedder) => embedder,
        Err(e) => {
            crate::ui::warn(&format!("semantic search unavailable, using text search only: {e:#}"));
            None
        }
    }
}

/// The partition-relative focus of `cwd`, used to prioritise hot storage.
pub fn focus_of(workspace: &Workspace, cwd: &Path) -> Option<String> {
    let cwd = brok_core::workspace::dunce_canonicalize(cwd).ok()?;
    brok_core::fsutil::to_workspace_relative(workspace.root(), &cwd).filter(|rel| !rel.is_empty())
}
