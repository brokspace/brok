//! `brok mode`: the developer's collaboration mode (brokspace/brok#75).
//!
//! The mode is stored for this workspace on this machine (`local.yml`, not
//! committed) or as the user's default, and is attached to the requests
//! `brok ask`, `brok chat` and `brok skill run` send to the agent as the
//! policy of the `collaboration-mode` skill. Coding agents read it through
//! the `brok_mode` MCP tool.

use std::path::Path;

use anyhow::{Context, Result, bail};
use brok_core::Workspace;
use brok_core::collaboration::{self, Collaboration, Focus, Mode, Selected, Source};
use brok_core::user::UserConfig;
use brok_sdk::payload::SkillInvocation;
use brok_skills::{COLLABORATION_SKILL, Catalog};
use serde_json::json;

use crate::ui;

/// `brok mode` subcommands.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// The four modes and what each changes.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// The mode in effect here and where it was set.
    Current {
        /// Also print the policy the agent receives.
        #[arg(long)]
        policy: bool,
        /// Print JSON.
        #[arg(long, conflicts_with = "policy")]
        json: bool,
    },
    /// Set the mode for this workspace on this machine (or, with `--user`, your default).
    Set {
        /// junior, pleno, senior or specialist (Portuguese names work too: júnior, sênior, especialista).
        mode: Mode,
        /// The specialist's domain: security, performance, distributed-systems, databases, cloud,
        /// observability or architecture.
        #[arg(long)]
        focus: Option<Focus>,
        /// Set your default for every workspace instead.
        #[arg(long)]
        user: bool,
    },
    /// Remove the mode of this workspace (or, with `--user`, your default).
    Clear {
        /// Clear your default instead.
        #[arg(long)]
        user: bool,
    },
}

/// The per-request override of `brok ask`, `brok chat` and `brok skill run`.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct Override {
    /// Collaboration mode for this request only: junior, pleno, senior or specialist.
    #[arg(long, value_name = "MODE")]
    pub mode: Option<Mode>,
    /// The specialist's domain for this request (with `--mode specialist`).
    #[arg(long, requires = "mode")]
    pub focus: Option<Focus>,
}

impl Override {
    /// The override, if any; a focus needs `specialist`.
    pub fn collaboration(&self) -> Result<Option<Collaboration>> {
        self.mode.map(|mode| Collaboration::new(mode, self.focus)).transpose().map_err(anyhow::Error::msg)
    }
}

/// Adds the policy of the mode in effect to a request's skill: appended to
/// the skill's instructions, or as the `collaboration-mode` skill when the
/// request runs under none. Without a mode the skill is returned unchanged.
pub fn attach(
    workspace: &Workspace,
    catalog: &Catalog,
    request: Option<Collaboration>,
    skill: Option<SkillInvocation>,
) -> Result<Option<SkillInvocation>> {
    let Some(selected) = collaboration::resolve(request, Some(workspace.paths()), &UserConfig::load())? else {
        return Ok(skill);
    };
    let policy = brok_skills::collaboration_policy(catalog, selected.collaboration)?;
    Ok(Some(match skill {
        Some(mut skill) => {
            skill.instructions = format!("{}\n\n---\n\n{policy}", skill.instructions.trim_end());
            skill
        }
        None => SkillInvocation { name: COLLABORATION_SKILL.to_owned(), instructions: policy },
    }))
}

/// What a coding agent gets from the `brok_mode` MCP tool.
pub fn describe_for_agent(workspace: Option<&Workspace>) -> Result<String> {
    let selected = collaboration::resolve(None, workspace.map(Workspace::paths), &UserConfig::load())?;
    let Some(selected) = selected else {
        return Ok("No collaboration mode is set: collaborate as you normally would. The developer can pick one with \
                   `brok mode set junior|pleno|senior|specialist`."
            .into());
    };
    let catalog = workspace.map_or_else(Catalog::builtin, Catalog::load);
    let policy = brok_skills::collaboration_policy(&catalog, selected.collaboration)?;
    Ok(format!(
        "Mode: {} ({}). A mode the developer names for a task overrides it for that task.\n\n{policy}",
        selected.collaboration,
        where_set(selected.source)
    ))
}

pub fn run(cwd: &Path, command: Command) -> Result<()> {
    let workspace = Workspace::discover(cwd).ok();
    match command {
        Command::List { json } => list(workspace.as_ref(), json),
        Command::Current { policy, json } => current(workspace.as_ref(), policy, json),
        Command::Set { mode, focus, user } => {
            let collaboration = Collaboration::new(mode, focus).map_err(anyhow::Error::msg)?;
            store(workspace.as_ref(), user, Some(collaboration))?;
            ui::success(&format!("Collaboration mode: {collaboration} ({})", where_set(scope(user))));
            ui::hint(
                "modes change how the agent collaborates, not what the model can do; checks and safety rules stay",
            );
            if mode == Mode::Specialist && focus.is_none() {
                ui::hint("add --focus <domain> to name the domain, or the agent infers it from each task");
            }
            Ok(())
        }
        Command::Clear { user } => {
            store(workspace.as_ref(), user, None)?;
            ui::success(&format!("No collaboration mode {}", if user { "by default" } else { "for this workspace" }));
            if let Some(selected) = resolve(workspace.as_ref())? {
                ui::hint(&format!("in effect here: {} ({})", selected.collaboration, where_set(selected.source)));
            }
            Ok(())
        }
    }
}

fn resolve(workspace: Option<&Workspace>) -> Result<Option<Selected>> {
    Ok(collaboration::resolve(None, workspace.map(Workspace::paths), &UserConfig::load())?)
}

fn scope(user: bool) -> Source {
    if user { Source::User } else { Source::Workspace }
}

fn where_set(source: Source) -> &'static str {
    match source {
        Source::Request => "this request only",
        Source::Workspace => "this workspace on this machine",
        Source::User => "your default",
    }
}

fn store(workspace: Option<&Workspace>, user: bool, collaboration: Option<Collaboration>) -> Result<()> {
    if user {
        let mut config = UserConfig::load();
        config.collaboration = collaboration;
        config.save().context("saving your default")?;
        return Ok(());
    }
    let Some(workspace) = workspace else {
        bail!("not inside a Brokspace workspace: run `brok init`, or add --user to change your default");
    };
    Ok(collaboration::set_workspace(workspace.paths(), collaboration)?)
}

fn list(workspace: Option<&Workspace>, json: bool) -> Result<()> {
    let current = resolve(workspace)?.map(|selected| selected.collaboration.mode);
    if json {
        let modes: Vec<_> = Mode::ALL
            .iter()
            .map(|mode| json!({ "name": mode.as_str(), "summary": mode.summary(), "current": current == Some(*mode) }))
            .collect();
        let focuses: Vec<&str> = Focus::ALL.iter().map(|focus| focus.as_str()).collect();
        println!("{}", serde_json::to_string_pretty(&json!({ "modes": modes, "focuses": focuses }))?);
        return Ok(());
    }
    for mode in Mode::ALL {
        let marker = if current == Some(mode) { "*" } else { " " };
        println!("{marker} {:<11} {}", mode.as_str(), mode.summary());
    }
    let focuses: Vec<&str> = Focus::ALL.iter().map(|focus| focus.as_str()).collect();
    ui::hint(&format!("specialist focuses: {}", focuses.join(", ")));
    ui::hint("set one: brok mode set <mode> [--focus <domain>] [--user]; for one request: brok ask --mode <mode>");
    Ok(())
}

fn current(workspace: Option<&Workspace>, policy: bool, json: bool) -> Result<()> {
    let selected = resolve(workspace)?;
    if json {
        let value = match selected {
            Some(s) => json!({
                "mode": s.collaboration.mode.as_str(),
                "focus": s.collaboration.focus.map(Focus::as_str),
                "source": s.source.as_str(),
            }),
            None => json!({ "mode": null, "focus": null, "source": null }),
        };
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    let Some(selected) = selected else {
        println!("none");
        ui::hint("no policy is added to requests; pick one with `brok mode set <mode>` (`brok mode list`)");
        return Ok(());
    };
    println!("{} ({})", selected.collaboration, where_set(selected.source));
    if policy {
        let catalog = workspace.map_or_else(Catalog::builtin, Catalog::load);
        println!("\n{}", brok_skills::collaboration_policy(&catalog, selected.collaboration)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_rides_on_the_request_skill() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = brok_core::init::init_workspace(dir.path(), Default::default()).unwrap().workspace;
        let catalog = Catalog::builtin();
        collaboration::set_workspace(workspace.paths(), Some(Collaboration::new(Mode::Junior, None).unwrap())).unwrap();

        let alone = attach(&workspace, &catalog, None, None).unwrap().unwrap();
        assert_eq!(alone.name, COLLABORATION_SKILL);
        assert!(alone.instructions.starts_with("# Collaboration mode: junior"), "{}", alone.instructions);

        let tdd = SkillInvocation { name: "tdd".into(), instructions: "# Skill: tdd\nRed first.\n".into() };
        let senior = Collaboration::new(Mode::Senior, None).unwrap();
        let with = attach(&workspace, &catalog, Some(senior), Some(tdd)).unwrap().unwrap();
        assert_eq!(with.name, "tdd", "the skill still runs");
        assert!(with.instructions.starts_with("# Skill: tdd\nRed first.\n\n---\n\n# Collaboration mode: senior"));
    }
}
