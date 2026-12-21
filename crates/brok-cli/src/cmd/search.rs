//! `brok search`

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use brok_core::Workspace;
use brok_index::{Access, Index, SearchQuery};

use super::scope::{Scope, count_hits, hit_evidence, merge, rank, search_members};
use brok_sdk::payload::{SearchRequest, SearchResults};
use console::style;
use serde_json::{Value, json};

use crate::{daemon, ui};

/// Arguments of `brok search`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// What to look for (natural language or identifiers).
    #[arg(required = true, num_args = 1..)]
    query: Vec<String>,
    /// Number of results.
    #[arg(short = 'n', long)]
    limit: Option<usize>,
    /// Print results as JSON.
    #[arg(long)]
    json: bool,
    /// Print whole chunks instead of a preview.
    #[arg(long)]
    full: bool,
    /// Where to search: this `repository` (default) or the whole `workspace`,
    /// which adds the members registered with `brok workspace add`.
    #[arg(long, value_enum, default_value_t = Scope::Repository)]
    scope: Scope,
}

const PREVIEW_LINES: usize = 6;

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let query = args.query.join(" ");
    let limit = args.limit.unwrap_or(workspace.config().search.limit);
    let focus = super::focus_of(&workspace, cwd);
    let found = find(&workspace, query, limit, focus, args.scope).await?;
    if let Some(vault) = &found.vault {
        ui::warn(&vault.message());
    }
    if args.json {
        let value = found.to_json(args.scope)?;
        println!("{}", ui::printable_json(&serde_json::to_string_pretty(&value)?));
        return Ok(());
    }
    let Searched { results, owners, notes, evidence, .. } = found;
    for note in &notes {
        ui::warn(&format!("member skipped, {}", ui::printable(note)));
    }
    let unreadable = brok_index::needs_conversion(&workspace.paths().databases);
    if unreadable {
        ui::warn(&format!("{} (run `brok index --rebuild`)", super::scope::UNREADABLE));
    }
    if results.hits.is_empty() && !unreadable {
        ui::warn("no results (did you run `brok index`?)");
        return Ok(());
    }
    for ((hit, owner), evidence) in results.hits.iter().zip(&owners).zip(&evidence) {
        // Hits are the repository's files and memories: shown, never obeyed.
        let symbol = hit.symbol.as_deref().map(|s| format!(" {}", ui::printable(s))).unwrap_or_default();
        println!(
            "{} {}:{}-{} {}{}",
            style(format!("{:.2}", hit.score)).dim(),
            style(ui::printable(&match owner {
                Some(id) => format!("{id}:{}", hit.path),
                None => hit.path.clone(),
            }))
            .cyan()
            .bold(),
            hit.start_line,
            hit.end_line,
            style(ui::printable(&hit.kind)).magenta(),
            style(symbol).bold()
        );
        // Indented less than the content, which could imitate these lines.
        for line in super::memory::evidence_lines(evidence) {
            println!("  {}", style(line).dim());
        }
        let lines: Vec<&str> = hit.content.lines().collect();
        let shown = if args.full { lines.len() } else { lines.len().min(PREVIEW_LINES) };
        for line in &lines[..shown] {
            println!("    {}", ui::printable_block(line));
        }
        if shown < lines.len() {
            println!("    {}", style(format!("… {} more lines", lines.len() - shown)).dim());
        }
        println!();
    }
    if !results.semantic {
        ui::hint(text_only_hint(workspace.config().embeddings.enabled));
    }
    Ok(())
}

/// What a search found, before it is printed.
pub(crate) struct Searched {
    results: SearchResults,
    owners: Vec<Option<String>>,
    notes: Vec<String>,
    evidence: Vec<Vec<brok_core::knowledge::Evidence>>,
    vault: Option<brok_core::memory::VaultPending>,
}

/// Runs a search the way `brok search` does: through the running daemon when
/// there is one, otherwise on the index directly. The loopback HTTP endpoint
/// (ADR 0050) calls this too, so both answer with the same JSON.
pub(crate) async fn find(
    workspace: &Workspace,
    query: String,
    limit: usize,
    focus: Option<String>,
    scope: Scope,
) -> Result<Searched> {
    // Reuse the running daemon (model already loaded) when there is one.
    let mut results = if daemon::is_running(workspace).await {
        let (client, _inbox) = daemon::connect(workspace).await?;
        let request = SearchRequest::new(query.clone()).limit(limit).focus(focus.clone());
        client.call::<SearchRequest, SearchResults>(&request, Duration::from_secs(60)).await?
    } else {
        let index = Index::open(workspace, super::embedder_for_search(workspace), Access::ReadOnly).await?;
        let found = index.search(&SearchQuery { text: query.clone(), limit, focus }).await?;
        // One line on stderr when the vector server was not used; the results are the same.
        for notice in index.replica_notices() {
            ui::warn(&notice);
        }
        found
    };

    let mut notes = Vec::new();
    let mut owners: Vec<Option<String>> = vec![None; results.hits.len()];
    if scope == Scope::Workspace {
        let mut all = rank(std::mem::take(&mut results.hits), None);
        let (members, skipped) = search_members(workspace, &query, limit).await;
        all.extend(members);
        notes = skipped;
        let merged = merge(all, limit);
        owners = merged.iter().map(|f| f.member.clone()).collect();
        results.hits = merged.into_iter().map(|f| f.hit).collect();
    }

    let vault = brok_core::memory::vault_pending(workspace.paths(), workspace.config());
    let evidence = hit_evidence(workspace, &mut results.hits, &owners);
    count_hits(workspace, results.hits.iter().zip(owners.iter().map(Option::as_deref)));
    Ok(Searched { results, owners, notes, evidence, vault })
}

impl Searched {
    /// The JSON of `brok search --json`.
    pub(crate) fn to_json(&self, scope: Scope) -> Result<Value> {
        let Self { results, owners, notes, evidence, vault } = self;
        let mut value = serde_json::to_value(results)?;
        if let Some(hits) = value.get_mut("hits").and_then(Value::as_array_mut) {
            for (hit, evidence) in hits.iter_mut().zip(evidence).filter(|(_, evidence)| !evidence.is_empty()) {
                hit["evidence"] = json!(evidence);
            }
            // Pocket items (ADR 0045): marked, additive.
            for (value, hit) in hits.iter_mut().zip(&results.hits) {
                if let Some(pocket) = brok_index::pocket_of_hit(hit) {
                    value["scope"] = json!(brok_index::POCKET_SCOPE);
                    value["pocket"] = json!(pocket);
                    value["standing"] = json!("suggestion");
                }
            }
        }
        if scope == Scope::Workspace {
            if let Some(hits) = value.get_mut("hits").and_then(Value::as_array_mut) {
                for (hit, owner) in hits.iter_mut().zip(owners) {
                    hit["member"] = owner.as_deref().map_or(Value::Null, |id| json!(id));
                }
            }
            value["skipped_members"] = json!(notes);
        }
        // Present only when it applies (brokspace/brok#554).
        if let Some(vault) = vault {
            value["vault_pending"] = vault.json();
        }
        Ok(value)
    }
}

/// Why the results were ranked by keywords alone.
fn text_only_hint(embeddings_enabled: bool) -> &'static str {
    if embeddings_enabled {
        "text (BM25) search only: search by meaning is not ready yet (`brok doctor` says why)"
    } else {
        "text (BM25) search only; enable embeddings for semantic results"
    }
}
