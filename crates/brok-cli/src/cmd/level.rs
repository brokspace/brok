//! `brok level`: how much autonomy the developer gives agents (brokspace/brok#75).
//!
//! The level is stored for this workspace on this machine (`local.yml`, not
//! committed) or as the user's default, and is attached to the requests
//! `brok ask`, `brok chat` and `brok skill run` send to the agent as the
//! policy of the `level` skill. Coding agents read it through the
//! `brok_level` MCP tool.

use std::path::Path;

use anyhow::{Context, Result, bail};
use brok_core::Workspace;
use brok_core::level::deprecated::parse_level_or_mode;
use brok_core::level::{self, Choice, Focus, Level, Selected, Source};
use brok_core::user::UserConfig;
use brok_sdk::payload::SkillInvocation;
use brok_skills::{Catalog, LEVEL_SKILL};
use serde_json::json;

use crate::ui;

/// `brok level` subcommands.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// The three levels and what each changes.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// The level in effect here and where it was set.
    Current {
        /// Also print the policy the agent receives.
        #[arg(long)]
        policy: bool,
        /// Print JSON.
        #[arg(long, conflicts_with = "policy")]
        json: bool,
    },
    /// Set the level for this workspace on this machine (or, with `--user`, your default).
    Set {
        /// guided, copilot or autonomous (or 1, 2, 3; Portuguese: guiado, copiloto, autônomo).
        #[arg(value_parser = parse_level_or_mode)]
        level: Level,
        /// A domain to look at more closely: security, performance, distributed-systems, databases,
        /// cloud, observability or architecture.
        #[arg(long)]
        focus: Option<Focus>,
        /// Set your default for every workspace instead.
        #[arg(long)]
        user: bool,
    },
    /// Remove the level of this workspace (or, with `--user`, your default).
    Clear {
        /// Clear your default instead.
        #[arg(long)]
        user: bool,
    },
}

/// The per-request override of `brok ask`, `brok chat` and `brok skill run`.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct Override {
    /// Level for this request only: guided, copilot or autonomous (or 1, 2, 3).
    #[arg(long, value_name = "LEVEL", value_parser = parse_level_or_mode)]
    pub level: Option<Level>,
    /// Deprecated alias of `--level` (brok 0.21.0); removed in 0.23.0.
    #[arg(long, value_name = "LEVEL", hide = true, conflicts_with = "level", value_parser = parse_level_or_mode)]
    pub mode: Option<Level>,
    /// A domain to look at more closely in this request (with `--level`).
    #[arg(long)]
    pub focus: Option<Focus>,
}

impl Override {
    /// The override, if any. `--mode` prints a deprecation note.
    pub fn choice(&self) -> Result<Option<Choice>> {
        if self.mode.is_some() {
            eprintln!("{}", deprecation("--mode", "--level"));
        }
        let level = self.level.or(self.mode);
        if self.focus.is_some() && level.is_none() {
            bail!("--focus needs --level");
        }
        Ok(level.map(|level| Choice::new(level, self.focus)))
    }
}

/// The one-line note the deprecated `mode` spellings print on stderr.
pub fn deprecation(old: &str, new: &str) -> String {
    format!("warning: `{old}` is deprecated and will be removed in brok 0.23.0; use `{new}` (modes became levels)")
}

/// Adds the policy of the level in effect to a request's skill: appended to
/// the skill's instructions, or as the `level` skill when the request runs
/// under none. Without a level the skill is returned unchanged.
pub fn attach(
    workspace: &Workspace,
    catalog: &Catalog,
    request: Option<Choice>,
    skill: Option<SkillInvocation>,
) -> Result<Option<SkillInvocation>> {
    let Some(selected) = level::resolve(request, Some(workspace.paths()), &UserConfig::load())? else {
        return Ok(skill);
    };
    let policy = brok_skills::level_policy(catalog, selected.choice)?;
    Ok(Some(match skill {
        Some(mut skill) => {
            skill.instructions = format!("{}\n\n---\n\n{policy}", skill.instructions.trim_end());
            skill
        }
        None => SkillInvocation { name: LEVEL_SKILL.to_owned(), instructions: policy },
    }))
}

/// What a coding agent gets from the `brok_level` MCP tool.
pub fn describe_for_agent(workspace: Option<&Workspace>) -> Result<String> {
    let selected = level::resolve(None, workspace.map(Workspace::paths), &UserConfig::load())?;
    let Some(selected) = selected else {
        return Ok("No level is set (the default): collaborate as you normally would. The developer can pick one \
                   with `brok level set guided|copilot|autonomous`."
            .into());
    };
    let catalog = workspace.map_or_else(Catalog::builtin, Catalog::load);
    let policy = brok_skills::level_policy(&catalog, selected.choice)?;
    Ok(format!(
        "Level: {} ({}). A level the developer names for a task overrides it for that task.\n\n{policy}",
        selected.choice,
        where_set(selected.source)
    ))
}

pub fn run(cwd: &Path, command: Command) -> Result<()> {
    let workspace = Workspace::discover(cwd).ok();
    match command {
        Command::List { json } => list(workspace.as_ref(), json),
        Command::Current { policy, json } => current(workspace.as_ref(), policy, json),
        Command::Set { level, focus, user } => {
            let choice = Choice::new(level, focus);
            store(workspace.as_ref(), user, Some(choice))?;
            ui::success(&format!("Level {}: {choice} ({})", level.number(), where_set(scope(user))));
            ui::hint(
                "levels change how the agent collaborates, not what it may do; permissions, checks and safety rules stay",
            );
            Ok(())
        }
        Command::Clear { user } => {
            store(workspace.as_ref(), user, None)?;
            ui::success(&format!("No level {}", if user { "by default" } else { "for this workspace" }));
            if let Some(selected) = resolve(workspace.as_ref())? {
                ui::hint(&format!("in effect here: {} ({})", selected.choice, where_set(selected.source)));
            }
            Ok(())
        }
    }
}

fn resolve(workspace: Option<&Workspace>) -> Result<Option<Selected>> {
    Ok(level::resolve(None, workspace.map(Workspace::paths), &UserConfig::load())?)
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

fn store(workspace: Option<&Workspace>, user: bool, choice: Option<Choice>) -> Result<()> {
    if user {
        let mut config = UserConfig::load();
        config.level = choice;
        config.save().context("saving your default")?;
        return Ok(());
    }
    let Some(workspace) = workspace else {
        bail!("not inside a Brokspace workspace: run `brok init`, or add --user to change your default");
    };
    Ok(level::set_workspace(workspace.paths(), choice)?)
}

fn list(workspace: Option<&Workspace>, json: bool) -> Result<()> {
    let current = resolve(workspace)?.map(|selected| selected.choice.level());
    let focuses: Vec<&str> = Focus::ALL.iter().map(|focus| focus.as_str()).collect();
    if json {
        let levels: Vec<_> = Level::ALL
            .iter()
            .map(|level| {
                json!({
                    "name": level.as_str(),
                    "number": level.number(),
                    "summary": level.summary(),
                    "current": current == Some(*level),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&json!({ "levels": levels, "focuses": focuses }))?);
        return Ok(());
    }
    let marker = if current.is_none() { "*" } else { " " };
    println!("{marker} -   {:<11} no policy: agents work as they normally would", "default");
    for level in Level::ALL {
        let marker = if current == Some(level) { "*" } else { " " };
        println!("{marker} {}   {:<11} {}", level.number(), level.as_str(), level.summary());
    }
    ui::hint(&format!("focuses (optional, any level): {}", focuses.join(", ")));
    ui::hint("set one: brok level set <level> [--focus <domain>] [--user]; for one request: brok ask --level <level>");
    Ok(())
}

fn current(workspace: Option<&Workspace>, policy: bool, json: bool) -> Result<()> {
    let selected = resolve(workspace)?;
    if json {
        let value = match selected {
            Some(s) => json!({
                "level": s.choice.level().as_str(),
                "number": s.choice.level().number(),
                "focus": s.choice.focus().map(Focus::as_str),
                "source": s.source.as_str(),
            }),
            None => json!({ "level": null, "number": null, "focus": null, "source": null }),
        };
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    let Some(selected) = selected else {
        println!("default");
        ui::hint(
            "no level is set, so no policy is added to requests; pick one with `brok level set <level>` (`brok level list`)",
        );
        return Ok(());
    };
    println!("{} ({})", selected.choice, where_set(selected.source));
    if policy {
        let catalog = workspace.map_or_else(Catalog::builtin, Catalog::load);
        // A workspace or a shard can replace the `level` skill.
        println!("\n{}", ui::printable_block(&brok_skills::level_policy(&catalog, selected.choice)?));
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
        level::set_workspace(workspace.paths(), Some(Choice::new(Level::Guided, None))).unwrap();

        let alone = attach(&workspace, &catalog, None, None).unwrap().unwrap();
        assert_eq!(alone.name, LEVEL_SKILL);
        assert!(alone.instructions.starts_with("# Level 1: guided"), "{}", alone.instructions);

        let tdd = SkillInvocation { name: "tdd".into(), instructions: "# Skill: tdd\nRed first.\n".into() };
        let autonomous = Choice::new(Level::Autonomous, None);
        let with = attach(&workspace, &catalog, Some(autonomous), Some(tdd)).unwrap().unwrap();
        assert_eq!(with.name, "tdd", "the skill still runs");
        assert!(with.instructions.starts_with("# Skill: tdd\nRed first.\n\n---\n\n# Level 3: autonomous"));
    }
}
