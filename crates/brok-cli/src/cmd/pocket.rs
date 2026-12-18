//! `brok pocket`: create, check, build and preview Pocket Contexts (ADR 0045). The format, the limits and the
//! compiler live in `brok-pocket`; this module only reads arguments and prints. Nothing here installs a pocket or
//! changes the index: `preview` reads the index manifest only.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use brok_pocket::{Report, WorkspaceView};
use clap::Subcommand;
use console::style;

use crate::ui;

/// `brok pocket` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create `contexts/<name>/POCKET.md` and one item, ready to edit, in the current folder (a shard; pick another
    /// with the global `--dir <shard>`).
    New {
        /// Pocket name: lowercase kebab-case.
        name: String,
    },
    /// Check the pockets in a folder (a pocket, a contexts folder or a shard) and report every problem at once.
    Check {
        /// Folder to check.
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check, then compile each pocket into its `pocket.json` (deterministic). Writes nothing when a problem is found.
    Build {
        /// Folder to build.
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show which items a Context Pack would take for a task in this workspace, without installing anything.
    Preview {
        /// Folder of the pocket(s).
        path: PathBuf,
        /// The task, as you would give it to `brok pack`.
        task: String,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
}

pub fn run(cwd: &Path, command: Command) -> Result<()> {
    match command {
        Command::New { name } => {
            let dir = cwd.to_path_buf();
            let pocket = brok_pocket::scaffold(&dir, &name)?;
            ui::success(&format!("Created {}", pocket.display()));
            ui::hint("Edit POCKET.md and the item, then run `brok pocket check`.");
            let declared = std::fs::read_to_string(dir.join("shard.json")).is_ok_and(|s| s.contains("\"contexts\""));
            if !declared {
                ui::hint("Add `\"contexts\": [\"contexts\"]` to shard.json so the shard ships it.");
            }
            Ok(())
        }
        Command::Check { path, json } => {
            let report = brok_pocket::check_dir(&cwd.join(path));
            finish(&report, json, "checked")
        }
        Command::Build { path, json } => {
            let report = brok_pocket::build_dir(&cwd.join(path))?;
            finish(&report, json, "built")
        }
        Command::Preview { path, task, json } => preview(cwd, &cwd.join(path), &task, json),
    }
}

fn finish(report: &Report, json: bool, done: &str) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(report)?);
    } else {
        for pocket in &report.pockets {
            if let Some(model) = &pocket.model {
                println!(
                    "{} {}: {} items, ~{}/{} tokens",
                    style("ok").green(),
                    ui::printable(&pocket.name),
                    model.stats.items,
                    model.stats.tokens,
                    model.budget_tokens
                );
            }
        }
        for problem in report.all_problems() {
            ui::error(&format!(
                "{} [{}]: {}",
                ui::printable(&problem.path),
                problem.code,
                ui::printable(&problem.message)
            ));
        }
    }
    let count = report.all_problems().count();
    if count > 0 {
        bail!("{count} problem(s): fix them and run the command again");
    }
    if !json {
        ui::success(&format!("{} pocket(s) {done}", report.pockets.len()));
    }
    Ok(())
}

fn preview(cwd: &Path, dir: &Path, task: &str, json: bool) -> Result<()> {
    let report = brok_pocket::check_dir(dir);
    if !report.is_ok() {
        return finish(&report, json, "checked");
    }
    let view = workspace_view(cwd);
    let previews: Vec<_> = report
        .pockets
        .iter()
        .filter_map(|p| p.model.as_ref())
        .map(|model| brok_pocket::preview(model, view.as_ref(), task))
        .collect();
    if json {
        let out = serde_json::json!({ "index": view.is_some(), "pockets": previews });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    if view.is_none() {
        ui::warn("No workspace index here: applies_to is not checked (run `brok index` in the workspace).");
    }
    for preview in &previews {
        let state = match preview.active {
            Some(true) => style("active").green(),
            Some(false) => style("inactive").yellow(),
            None => style("unknown").dim(),
        };
        println!();
        ui::header(&format!("{} ({state})", ui::printable(&preview.pocket)));
        for reason in &preview.reasons {
            ui::hint(&format!("  {}", ui::printable(reason)));
        }
        if preview.items.is_empty() {
            println!("  no item matches the task");
        }
        for item in &preview.items {
            println!(
                "  {}  {}  {}",
                style(&item.id).cyan(),
                ui::printable(&item.title),
                style(format!("{:.2}, ~{} tokens", item.score, item.tokens)).dim()
            );
        }
        ui::hint(&format!("  ~{}/{} tokens", preview.tokens, preview.budget_tokens));
    }
    println!();
    ui::hint("Nothing was installed. A pack also caps pockets at 25% of its budget.");
    Ok(())
}

/// Languages and paths of the workspace, from the index manifests only. `None` when there is no workspace or index.
fn workspace_view(cwd: &Path) -> Option<WorkspaceView> {
    let workspace = brok_core::Workspace::discover(cwd).ok()?;
    let databases = &workspace.paths().databases;
    let mut dirs = vec![databases.join("cold")];
    if let Ok(entries) = std::fs::read_dir(databases.join("hot")) {
        dirs.extend(entries.filter_map(Result::ok).map(|e| e.path()));
    }
    let mut view = WorkspaceView::default();
    let mut any = false;
    for dir in dirs {
        if let Ok(files) = brok_index::indexed_files(&dir) {
            any = true;
            view.files.extend(files);
        }
    }
    if !any {
        return None;
    }
    view.files.sort();
    view.files.dedup();
    view.languages =
        view.files.iter().filter_map(|f| brok_skills::recommend::language_of(f)).map(str::to_owned).collect();
    Some(view)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    /// brok-pocket copies the token estimate and the BM25 tokenizer of brok-index: they must agree.
    #[test]
    fn tokens_and_terms_match_brok_index() {
        for text in ["", "Writes take an idempotency key", "fn parseHTTPConfig(user_id) é ü", "a_b__C dEF 1x"] {
            assert_eq!(brok_pocket::estimate_tokens(text), brok_index::estimate_tokens(text), "{text}");
            let ours: Vec<String> = brok_pocket::tokenize(text).collect();
            let theirs: Vec<String> = brok_index::bm25::tokenize(text).collect();
            assert_eq!(ours, theirs, "{text}");
        }
    }

    /// brok-pocket computes `tree-v1` itself: it must equal brok-shard's.
    #[test]
    fn source_digest_is_tree_v1() {
        let mut files = BTreeMap::new();
        files.insert("POCKET.md".to_owned(), b"---\nname: ab\ndescription: d\ntopics: [t]\n---\nSummary.\n".to_vec());
        files.insert("items/x.md".to_owned(), b"---\ntitle: T\nkind: note\n---\nBody.\n".to_vec());
        let model = brok_pocket::compile("ab", &files).expect("valid pocket");
        let entries = files.iter().map(|(p, c)| brok_shard::treehash::Entry::file(p, c));
        let digest = brok_shard::treehash::hash_entries(entries, &Default::default()).expect("valid tree");
        assert_eq!(model.source_digest, digest.to_string());
    }
}
