//! `brok memory decisions`: why the code is the way it is. The `decision`
//! memories and the project's ADR files as one list ([`brok_index::decisions`]).
//! It only reads.
//!
//! Both come from repositories and agents, so everything printed goes through
//! [`ui::printable`], and the text of a decision is indented so that it cannot
//! pass for what brok says about it.

use anyhow::Result;
use brok_core::Workspace;
use brok_core::knowledge::{Standing, Status};
use brok_index::{Decision, DecisionQuery, DecisionScope};
use clap::Subcommand;
use console::style;

use super::memory::{evidence_lines, print_json};
use crate::ui;

/// Arguments of `brok memory decisions`. Without a subcommand it lists.
#[derive(Debug, clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    filter: Filter,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List decisions, most recent first.
    List(Filter),
    /// Find decisions about a topic.
    Search {
        /// What to look for.
        #[arg(required = true, num_args = 1..)]
        query: Vec<String>,
        #[command(flatten)]
        filter: Filter,
    },
    /// Show one decision: why, its status, what it is about and what is related.
    Show {
        /// `<scope>:<id>` as listed, a memory id, or the number of an ADR.
        id: String,
        /// Look only here: private, shared, global, obsidian or adr.
        #[arg(short, long)]
        scope: Option<DecisionScope>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, clap::Args)]
struct Filter {
    /// Only with this tag.
    #[arg(short, long)]
    tag: Option<String>,
    /// Only from here: private, shared, global, obsidian or adr (ADR files).
    #[arg(short, long)]
    scope: Option<DecisionScope>,
    /// Only active, needs-review, stale or superseded ones.
    #[arg(long, value_parser = brok_index::parse_status)]
    status: Option<Status>,
    /// Only about this: `src/auth.rs`, `symbol:verify_token`, `commit:1a2b3c4`, ...
    #[arg(short, long)]
    evidence: Option<String>,
    /// At most this many (default: all for a list, 8 for a search).
    #[arg(short = 'n', long)]
    limit: Option<usize>,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

pub(super) fn run(workspace: &Workspace, args: Args) -> Result<()> {
    match args.command {
        None => list(workspace, args.filter, None),
        Some(Command::List(filter)) => list(workspace, filter, None),
        Some(Command::Search { query, filter }) => list(workspace, filter, Some(query.join(" "))),
        Some(Command::Show { id, scope, json }) => show(workspace, &id, scope, json),
    }
}

fn list(workspace: &Workspace, filter: Filter, text: Option<String>) -> Result<()> {
    let query = DecisionQuery {
        limit: filter.limit.or(text.is_some().then_some(8)),
        text,
        tag: filter.tag,
        scope: filter.scope,
        status: filter.status,
        evidence: filter.evidence,
    };
    let found = brok_index::decisions(workspace, &query).map_err(anyhow::Error::msg)?;
    // A search returns what it found; a list is not a retrieval.
    if query.text.is_some() {
        brok_core::insights::record_retrieved(workspace, found.decisions.iter().map(|d| d.reference.clone()));
    }
    if filter.json {
        return print_json(&found);
    }
    if found.decisions.is_empty() {
        let any = query.text.is_none()
            && query.tag.is_none()
            && query.scope.is_none()
            && query.status.is_none()
            && query.evidence.is_none();
        ui::step(if any {
            "no decisions yet: `brok memory add \"...\" --kind decision`, or write one in docs/adr/"
        } else {
            "no matching decisions"
        });
    }
    for d in &found.decisions {
        let mut marks: Vec<String> = cautions(d).into_iter().map(str::to_owned).collect();
        if !d.superseded_by.is_empty() {
            // The mark of the status says what replaced it too.
            marks.retain(|mark| mark != "superseded");
            marks.push(format!("superseded by {}", d.superseded_by.join(", ")));
        }
        let marks = if marks.is_empty() { String::new() } else { format!(" [{}]", marks.join(", ")) };
        println!(
            "{} {} {}{}",
            style(ui::printable(&format!("{:<10}", d.updated.get(..10).unwrap_or(&d.updated)))).dim(),
            style(ui::printable(&d.title)).bold(),
            style(ui::printable(&format!("({})", d.reference))).dim(),
            style(ui::printable(&marks)).yellow()
        );
    }
    if found.total > found.decisions.len() {
        ui::hint(&format!("{} of {} shown (--limit)", found.decisions.len(), found.total));
    }
    for warning in &found.warnings {
        ui::warn(&ui::printable(warning));
    }
    Ok(())
}

/// Only what asks for caution: text never says that a decision is confirmed.
fn cautions(d: &Decision) -> Vec<&'static str> {
    let suggestion = (d.standing == Standing::Suggestion).then_some("suggestion");
    let status = (d.status != Status::Active).then(|| d.status.as_str());
    suggestion.into_iter().chain(status).collect()
}

fn show(workspace: &Workspace, id: &str, scope: Option<DecisionScope>, json: bool) -> Result<()> {
    let (d, warnings) = brok_index::decision(workspace, id, scope).map_err(anyhow::Error::msg)?;
    brok_core::insights::record_retrieved(workspace, [d.reference.clone()]);
    if json {
        return print_json(&d);
    }
    println!("{}", style(ui::printable(&d.title)).bold());
    let mut meta = vec![d.reference.clone()];
    if !d.updated.is_empty() {
        meta.push(d.updated.clone());
    }
    if let Some(stated) = &d.stated_status {
        meta.push(format!("status as written: {stated}"));
    }
    if !d.tags.is_empty() {
        meta.push(format!("#{}", d.tags.join(" #")));
    }
    println!("{}", style(ui::printable(&meta.join(" · "))).dim());
    let marks = cautions(&d);
    if !marks.is_empty() {
        println!("{}", style(marks.join(", ")).yellow());
    }

    let suggestion = d.standing == Standing::Suggestion;
    let replaces = if suggestion { "proposes to replace" } else { "replaces" };
    // A relation seen from both ends is said once.
    let related_by: Vec<String> = d.related_by.iter().filter(|r| !d.relates_to.contains(r)).cloned().collect();
    let relations = [
        (replaces, &d.supersedes),
        ("superseded by", &d.superseded_by),
        ("replacement proposed by", &d.proposed_by),
        ("related", &d.relates_to),
        ("related from", &related_by),
    ];
    let mut lines: Vec<String> = relations
        .into_iter()
        .flat_map(|(what, list)| list.iter().map(move |reference| format!("{what}: {reference}")))
        .map(|line| ui::printable(&line))
        .collect();
    lines.extend(evidence_lines(&d.evidence));
    lines.extend(
        d.shares_evidence
            .iter()
            .map(|s| ui::printable(&format!("same evidence: {} ({})", s.reference, s.evidence.join(", ")))),
    );
    if let Some(verified) = &d.verified {
        lines.push(ui::printable(&format!("last verified: {verified}")));
    }
    if !lines.is_empty() {
        println!();
        for line in lines {
            println!("{}", style(line).dim());
        }
    }
    if let Some(body) = d.body.as_deref().filter(|body| !body.is_empty()) {
        println!();
        for line in ui::printable_block(body).lines() {
            println!("  | {line}");
        }
    }
    println!("\n{}", style(ui::printable(&d.path.display().to_string())).dim());
    for warning in d.warnings.iter().chain(&warnings) {
        ui::warn(&ui::printable(warning));
    }
    Ok(())
}
