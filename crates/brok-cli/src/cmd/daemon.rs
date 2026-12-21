//! `brok daemon`: settings of the background brok that editors need.

use std::path::Path;

use anyhow::Result;

/// Subcommands of `brok daemon`.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Print the bearer token of the loopback HTTP endpoint (ADR 0050), to
    /// paste into an editor plugin. Created on first use, owner-only.
    Token {
        /// Replace the token with a new one (plugins using the old one stop working).
        #[arg(long)]
        rotate: bool,
    },
}

pub fn run(cwd: &Path, command: Command) -> Result<()> {
    let workspace = super::workspace(cwd)?;
    match command {
        Command::Token { rotate } => {
            if rotate {
                let _ = std::fs::remove_file(workspace.paths().http_token());
            }
            println!("{}", crate::http_api::token(&workspace)?);
            let http = &workspace.config().runtime.http;
            if !http.enabled {
                crate::ui::hint(
                    "the HTTP endpoint is off: `brok config set runtime.http.enabled true`, then `brok restart`",
                );
            }
            Ok(())
        }
    }
}
