//! `brok recommend`

use std::path::Path;

use anyhow::Result;
use brok_skills::Catalog;
use brok_skills::recommend::{Kind, Recommendations, recommend};
use console::style;

use crate::ui;

/// `brok recommend`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

pub fn run(cwd: &Path, args: &Args) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    let catalog = Catalog::load(&workspace);
    for error in catalog.errors() {
        ui::warn(&format!("skipped skill: {}", ui::printable(error)));
    }
    let found = recommend(&workspace, &catalog)?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&found)?);
    } else {
        print(&found);
    }
    Ok(())
}

fn print(found: &Recommendations) {
    if !found.languages.is_empty() {
        let languages: Vec<_> = found.languages.iter().map(|l| format!("{} ({})", l.name, l.files)).collect();
        println!("{} {}", style("Files:").dim(), languages.join(", "));
    }
    if found.truncated {
        ui::hint("The workspace is large: only part of it was looked at.");
    }
    for (title, kind) in [("Shards", Kind::Shard), ("Quick Skills", Kind::Skill)] {
        let entries: Vec<_> = found.recommendations.iter().filter(|r| r.kind == kind).collect();
        if entries.is_empty() {
            continue;
        }
        println!();
        ui::header(title);
        for entry in entries {
            // Reasons name files and members of the repository.
            println!("  {}  {}", style(&entry.name).cyan(), ui::printable(&entry.reason));
            let slash = match entry.user_invoked {
                Some(true) => format!("   (type /{} in your coding agent after `brok skill export`)", entry.name),
                _ => String::new(),
            };
            ui::hint(&format!("  {}{slash}", entry.next));
        }
    }
    println!();
    ui::hint("Worked out on this machine from file names and brok.yml. Nothing was installed or enabled.");
}
