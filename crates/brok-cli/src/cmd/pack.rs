//! `brok pack`: a Context Pack for a task ([`brok_index::context_pack`]). It
//! only reads, and needs no model, daemon or network.

use std::path::Path;

use anyhow::Result;
use brok_core::config::PackEngine;
use brok_index::{DEFAULT_PACK_TOKENS, PackRequest, Reason};

use crate::ui;

/// `--engine`.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum Engine {
    Lexical,
    Graph,
}

/// Arguments of `brok pack`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// What you are about to do, e.g. "make refresh tokens expire".
    #[arg(required = true, num_args = 1..)]
    task: Vec<String>,
    /// A file or folder the task is about, from the workspace root (repeatable).
    #[arg(short, long = "path", value_name = "PATH")]
    paths: Vec<String>,
    /// A function, type, ... the task is about (repeatable).
    #[arg(short, long = "symbol", value_name = "NAME")]
    symbols: Vec<String>,
    /// Most estimated tokens of the pack (default 6000).
    #[arg(long, value_name = "N")]
    max_tokens: Option<usize>,
    /// Most bytes of the pack.
    #[arg(long, value_name = "N")]
    max_bytes: Option<usize>,
    /// How to pick code: `lexical` (words and names) or `graph` (also
    /// imports, tests and files changed together in git history). Default:
    /// `pack.engine` of brok.yml.
    #[arg(long, value_name = "ENGINE")]
    engine: Option<Engine>,
    /// Focus mode (local bulk-read): only the code of the --path files and
    /// folders and of the --symbol definitions, more of each file, no
    /// decisions, conventions or recent changes. Needs --path or --symbol.
    #[arg(long)]
    focus: bool,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let request = PackRequest {
        task: args.task.join(" "),
        paths: args.paths,
        symbols: args.symbols,
        max_tokens: args.max_tokens,
        max_bytes: args.max_bytes,
        engine: args.engine.map(|engine| match engine {
            Engine::Lexical => PackEngine::Lexical,
            Engine::Graph => PackEngine::Graph,
        }),
        focus: args.focus,
    };
    let pack = brok_index::context_pack(&workspace, &request).await.map_err(anyhow::Error::msg)?;
    count_items(&workspace, &pack);
    if args.json {
        return super::memory::print_json(&pack);
    }
    // Quoted and made printable where it was built; once more for the screen.
    print!("{}", ui::printable_block(&pack.text));
    if pack.omitted.by_reason.contains_key(&Reason::Size) {
        let limit = if args.max_bytes.is_some() {
            "--max-bytes".to_owned()
        } else {
            format!("--max-tokens (now {})", args.max_tokens.unwrap_or(DEFAULT_PACK_TOKENS))
        };
        ui::note(&format!("some items did not fit: raise {limit}, or see what they are with --json"));
    }
    Ok(())
}

/// Counts the knowledge of this workspace in `pack` as returned.
pub(super) fn count_items(workspace: &brok_core::Workspace, pack: &brok_index::ContextPack) {
    let own = pack.items.iter().filter(|item| item.link.is_none() && item.scope.is_some());
    brok_core::insights::record_retrieved(workspace, own.map(|item| item.reference.clone()));
}
