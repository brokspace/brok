//! `brok model`

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use anyhow::{Result, bail};
use brok_core::Workspace;
use brok_core::config::{EmbeddingModel, EmbeddingsConfig};
use brok_index::ModelFiles;
use brok_index::embed::Health;
use indicatif::{MultiProgress, ProgressBar};

use crate::ui;

/// `brok model` subcommands.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Download an embedding model (the configured one by default) and
    /// check it against its pinned SHA-256.
    Download {
        /// Model id, for example `qwen3-embedding-0.6b` or `nomic-embed-text-v1.5`.
        model: Option<String>,
    },
    /// Show the workspace's model and every downloaded model, with disk use
    /// and checksum health.
    Status,
}

pub async fn run(cwd: &Path, command: Command) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    match command {
        Command::Download { model: None } => download(&workspace, &workspace.config().embeddings).await,
        Command::Download { model: Some(id) } => {
            let Some(model) = EmbeddingModel::from_id(&id) else {
                bail!("unknown model `{id}` (supported: {})", EmbeddingModel::supported());
            };
            let config = EmbeddingsConfig { model: model.id().into(), ..workspace.config().embeddings.clone() };
            download(&workspace, &config).await
        }
        Command::Status => status(&workspace),
    }
}

fn status(workspace: &Workspace) -> Result<()> {
    let active = &workspace.config().embeddings;
    println!(
        "workspace: {}{}",
        ui::printable(&active.model),
        if active.enabled { "" } else { " (embeddings disabled)" }
    );
    println!("backends:  {}", brok_index::compiled_features().join(", "));
    for model in EmbeddingModel::ALL {
        let config = EmbeddingsConfig { model: model.id().into(), ..active.clone() };
        let Ok(files) = ModelFiles::locate(&workspace.paths().models, &config) else { continue };
        let checks = files.check();
        let health = if checks.iter().all(|(_, h)| *h == Health::Missing) {
            "not downloaded".to_owned()
        } else if checks.iter().all(|(_, h)| *h == Health::Verified) {
            "checksums ok".to_owned()
        } else {
            let bad: Vec<String> = checks
                .iter()
                .filter(|(_, h)| *h != Health::Verified)
                .map(|(p, h)| format!("{} {:?}", p.file_name().unwrap_or_default().to_string_lossy(), h).to_lowercase())
                .collect();
            format!("{} (delete them and run `brok model download {}`)", bad.join(", "), model.id())
        };
        println!();
        println!("{}{}", model.id(), if model.id() == active.model.as_str() { "  (active)" } else { "" });
        println!("  directory: {}", files.dir.display());
        println!("  on disk:   {} of {}", mb(files.disk_bytes()), mb(files.download_size()));
        println!("  status:    {health}");
    }
    Ok(())
}

fn mb(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / 1_000_000.0)
}

/// Downloads the model `config` names with one progress bar per file.
pub async fn download(workspace: &Workspace, config: &EmbeddingsConfig) -> Result<()> {
    let files = ModelFiles::locate(&workspace.paths().models, config)?;
    if files.is_present() {
        ui::success(&format!("Embedding model ready in {}", files.dir.display()));
        return Ok(());
    }
    ui::step(&format!("Downloading {} ({}, one time)", config.model, mb(files.download_size())));
    let multi = MultiProgress::new();
    let bars: Mutex<HashMap<String, ProgressBar>> = Mutex::default();
    files
        .download(&|file, done, total| {
            let mut bars = bars.lock().unwrap_or_else(|e| e.into_inner());
            let bar = bars.entry(file.to_owned()).or_insert_with(|| multi.add(ui::bytes(total, file.to_owned())));
            bar.set_position(done);
        })
        .await?;
    for bar in bars.into_inner().unwrap_or_default().into_values() {
        bar.finish();
    }
    ui::success(&format!("Embedding model ready in {} (checksums verified)", files.dir.display()));
    Ok(())
}
