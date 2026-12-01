//! Asking before an isolated workspace takes in another folder's content
//! (ADR 0020).

use anyhow::{Result, bail};
use brok_core::Workspace;
use brok_core::isolation::Isolation;
use dialoguer::Confirm;

use crate::ui;

/// Returns when `target` may be added to `workspace`: always, unless the
/// workspace is isolated and neither `yes` nor the user in a terminal agrees.
pub fn confirm(workspace: &Workspace, target: &str, yes: bool, json: bool) -> Result<()> {
    if yes || !Isolation::read(workspace.paths(), workspace.config()).on() {
        return Ok(());
    }
    let what = format!(
        "this workspace is isolated, and {target} would be searched here: its content can reach your answers and \
         coding agents"
    );
    if json || !ui::interactive() {
        bail!("{what}. Pass --yes to add it");
    }
    ui::warn(&what);
    if !Confirm::new().with_prompt("Add it?").default(false).interact()? {
        bail!("nothing was added");
    }
    Ok(())
}
