//! `brok timeline`: how the project evolved ([`brok_index::timeline`]). It only
//! reads, and needs no index, model, daemon or network.
//!
//! Subjects, titles and paths were written by others, so everything printed
//! goes through [`ui::printable`], and what is said about an entry is indented
//! under it.

use std::path::Path;

use anyhow::Result;
use brok_core::knowledge::{Standing, Status};
use brok_index::{TimelineEntry, TimelineRequest};
use console::style;

use crate::ui;

/// Arguments of `brok timeline`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// From this day on (YYYY-MM-DD, UTC).
    #[arg(long, value_name = "DATE")]
    since: Option<String>,
    /// Up to and including this day.
    #[arg(long, value_name = "DATE")]
    until: Option<String>,
    /// Only what concerns this file or folder, from the workspace root (repeatable).
    #[arg(short, long = "path", value_name = "PATH")]
    paths: Vec<String>,
    /// Only these (repeatable or comma separated): recorded, status, verified, superseded, commit, pr, decision,
    /// fact, note or handoff.
    #[arg(short, long = "kind", value_name = "KIND", value_delimiter = ',')]
    kinds: Vec<String>,
    /// At most this many entries (default 50).
    #[arg(short = 'n', long)]
    limit: Option<usize>,
    /// Most commits of each repository looked at (default 2000).
    #[arg(long, value_name = "N")]
    max_commits: Option<usize>,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

pub fn run(cwd: &Path, args: Args) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let request = TimelineRequest {
        since: args.since,
        until: args.until,
        paths: args.paths,
        kinds: args.kinds,
        limit: args.limit,
        max_commits: args.max_commits,
    };
    let found = brok_index::timeline(&workspace, &request).map_err(anyhow::Error::msg)?;
    if args.json {
        return super::memory::print_json(&found);
    }
    if found.entries.is_empty() {
        ui::step("nothing in this timeline: widen the dates or drop a filter");
    }
    for entry in &found.entries {
        print(entry);
    }
    if found.total > found.entries.len() {
        ui::hint(&format!("{} of {} shown (--limit)", found.entries.len(), found.total));
    }
    for note in &found.notes {
        ui::note(note);
    }
    Ok(())
}

/// What happened, in words: `decision recorded`, `pr #12`.
fn happened(entry: &TimelineEntry) -> String {
    let has = |kind: &str| entry.kinds.contains(&kind);
    let about = ["decision", "fact", "note", "handoff"].into_iter().find(|kind| has(kind));
    let mut said = Vec::new();
    if let Some(about) = about {
        let events = ["recorded", "verified"].into_iter().filter(|kind| has(kind));
        let events: Vec<&str> = events.collect();
        said.push(if events.is_empty() { about.to_owned() } else { format!("{about} {}", events.join(", ")) });
    }
    if let Some(change) = &entry.change {
        let from = if change.from.is_empty() { "none" } else { change.from.as_str() };
        let to = if change.to.is_empty() { "none" } else { change.to.as_str() };
        said.push(format!("status {from} -> {to}"));
    }
    match entry.pr {
        Some(pr) => said.push(format!("pr #{pr}")),
        None if about.is_none() => said.push("commit".to_owned()),
        None => {}
    }
    said.join(", ")
}

fn print(entry: &TimelineEntry) {
    // Only what asks for caution: text never says that something is confirmed.
    let suggestion = (entry.standing == Some(Standing::Suggestion)).then_some("suggestion");
    let status = entry.status.filter(|status| *status != Status::Active).map(Status::as_str);
    let marks: Vec<&str> = suggestion.into_iter().chain(status).collect();
    let marks = if marks.is_empty() { String::new() } else { format!(" [{}]", marks.join(", ")) };
    println!(
        "{} {} {}{}",
        style(ui::printable(&entry.date)).dim(),
        style(ui::printable(&entry.title)).bold(),
        style(ui::printable(&format!("({})", happened(entry)))).dim(),
        style(marks).yellow()
    );
    let line = |text: String| println!("    {}", style(ui::printable(&text)).dim());
    for source in &entry.sources {
        match &source.path {
            Some(path) => line(format!("{}  {path}", source.reference)),
            None => {
                let off = if source.off_branch { " (not on this branch)" } else { "" };
                // The subject of the only commit of a commit entry is its title.
                let subject = if source.title == entry.title { "" } else { source.title.as_str() };
                line(format!("{}{off}  {} {subject}", source.reference, source.date).trim_end().to_owned());
            }
        }
    }
    if entry.more_sources > 0 {
        line(format!("and {} more sources (--json)", entry.more_sources));
    }
    if !entry.supersedes.is_empty() {
        line(format!("replaces {}", entry.supersedes.join(", ")));
    }
    if !entry.about.is_empty() {
        line(format!("about {}", entry.about.join(", ")));
    }
    if !entry.files.is_empty() {
        let more = if entry.more_files > 0 { format!(" and {} more", entry.more_files) } else { String::new() };
        line(format!("changed {}{more}", entry.files.join(", ")));
    }
}
