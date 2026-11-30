//! `brok isolate`: keep this workspace apart from the user's other ones
//! (ADR 0020).

use std::path::Path;

use anyhow::Result;
use brok_core::isolation::{self, Isolation};

use crate::ui;

/// Arguments of `brok isolate`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Turn isolation off for this machine.
    #[arg(long)]
    off: bool,
}

pub fn run(cwd: &Path, args: &Args) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    isolation::set_local(workspace.paths(), !args.off)?;
    let now = Isolation::read(workspace.paths(), workspace.config());
    if !args.off {
        ui::success("This workspace is isolated on this machine");
        ui::hint("global memories and your Obsidian vault are neither read nor written here");
        ui::hint("what this workspace links or has as members is still searched; adding more asks first");
    } else if now.on() {
        ui::warn(&format!("still isolated: {}", now.reason()));
        ui::hint("remove `isolated: true` from brok.yml to turn it off for everyone");
    } else {
        ui::success("This workspace is no longer isolated");
    }
    Ok(())
}
