//! `brok skill`

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use brok_sdk::payload::{AskRequest, SkillInvocation};
use brok_skills::{Catalog, Skill};
use console::style;

use crate::integrations::{self, Agent};
use crate::{daemon, ui};

/// `brok skill` subcommands.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// List every available skill (workspace, shards and built-in).
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print a skill's SKILL.md.
    Show {
        /// Skill name.
        name: String,
    },
    /// Run a skill on the local LLM through brok-agent (starts brok in the background).
    Run {
        /// Skill name.
        name: String,
        /// What to apply the skill to (a task, a question, a diff summary...).
        input: Vec<String>,
        /// LLM provider from `llm.providers` in brok.yml.
        #[arg(short, long)]
        provider: Option<String>,
        #[command(flatten)]
        mode: super::mode::Override,
        /// Stream JSON events, one per line (see `brok ask --json`).
        #[arg(long)]
        json: bool,
    },
    /// Create a new skill in `.brokspace/skills/` (or `--dir`).
    New {
        /// Skill name (lowercase, dashes).
        name: String,
        /// Only a human can invoke it (an orchestrating workflow).
        #[arg(long)]
        user_invoked: bool,
        /// Parent directory (e.g. `skills` inside a skill shard).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Copy skills from a repository or folder into `.brokspace/skills/`.
    ///
    /// Lists the valid skills it finds (a `SKILL.md` whose name matches its folder) and imports the ones you
    /// choose. Nothing in them is run, links are never followed and an existing skill is never replaced
    /// unless `--force`. A repository that is a skill shard is better installed with `brok shard install`.
    Import {
        /// A folder, or a repository URL (https://, ssh://, git@host:path).
        source: String,
        /// Import this skill (repeatable).
        #[arg(short, long = "skill", value_name = "NAME")]
        skills: Vec<String>,
        /// Import every skill found.
        #[arg(long, conflicts_with = "skills")]
        all: bool,
        /// Replace a skill that already exists.
        #[arg(long)]
        force: bool,
        /// Do not ask for confirmation.
        #[arg(short, long)]
        yes: bool,
        /// List what was found as JSON and import nothing (unless `--skill` or `--all` is given).
        #[arg(long)]
        json: bool,
    },
    /// Install the skills into coding agents' skill folders.
    Export {
        /// Target agents (default: detected agents plus `.agents/skills`).
        #[arg(short, long, value_enum)]
        agent: Vec<Agent>,
        /// Install into your home directory instead of this workspace.
        #[arg(long)]
        global: bool,
        /// Export into this directory instead.
        #[arg(long, conflicts_with_all = ["agent", "global"])]
        dir: Option<PathBuf>,
    },
}

pub async fn run(cwd: &Path, command: Command) -> Result<()> {
    // Creating a skill in an explicit directory (e.g. a skill shard) needs no workspace.
    if let Command::New { name, user_invoked, dir: Some(dir) } = &command {
        return new_skill(dir, name, *user_invoked);
    }
    let workspace = super::workspace(cwd)?;
    let catalog = Catalog::load(&workspace);
    for error in catalog.errors() {
        ui::warn(&format!("skipped skill: {error}"));
    }
    match command {
        Command::List { json } => list(&catalog, json),
        Command::Show { name } => {
            let skill = catalog.require(&name)?;
            println!("{}", style(format!("{} ({}, {})", skill.name, invocation(skill), skill.source)).dim());
            println!("{}", skill.body);
            Ok(())
        }
        Command::Run { name, input, provider, mode, json } => {
            let skill = catalog.require(&name)?;
            let invocation =
                SkillInvocation { name: skill.name.clone(), instructions: skill.instructions_with_references()? };
            let invocation = super::mode::attach(&workspace, &catalog, mode.collaboration()?, Some(invocation))?;
            let (client, _inbox) = daemon::connect_or_start(&workspace).await?;
            let prompt = if input.is_empty() {
                "Apply this skill to the current workspace. Start with the first step.".to_owned()
            } else {
                input.join(" ")
            };
            let request = AskRequest {
                prompt,
                provider,
                context_chunks: None,
                skill: invocation,
                history: Vec::new(),
                workflow: None,
            };
            let output = super::ask::Output::text_or_json(json);
            super::ask::answer(&client, &request, output, &workspace.config().llm).await.map(drop)
        }
        Command::New { name, user_invoked, dir } => {
            let parent = dir.unwrap_or_else(|| brok_skills::workspace_skills_dir(&workspace));
            new_skill(&parent, &name, user_invoked)
        }
        Command::Import { source, skills, all, force, yes, json } => {
            import(&workspace, &source, &skills, all, force, yes, json)
        }
        Command::Export { agent, global, dir } => {
            let dirs = match dir {
                Some(dir) => vec![dir],
                None => {
                    let agents = if agent.is_empty() { integrations::detect(workspace.root()) } else { agent };
                    agents.iter().map(|a| a.skills_dir(workspace.root(), global)).collect()
                }
            };
            if catalog.is_empty() {
                bail!("no skills to export");
            }
            for (dir, count) in integrations::export_skills(&catalog, &dirs)? {
                ui::success(&format!("Exported {count} skills to {}", dir.display()));
            }
            ui::hint("Re-run after `brok` upgrades or skill changes; folders brok did not create are never touched.");
            Ok(())
        }
    }
}

fn new_skill(parent: &Path, name: &str, user_invoked: bool) -> Result<()> {
    let created = brok_skills::scaffold(parent, name, user_invoked)?;
    ui::success(&format!("Created {}", created.join(brok_skills::SKILL_FILE).display()));
    ui::hint("Edit the description first: it decides when agents reach for the skill.");
    ui::hint(&format!("Try it: brok skill run {name} \"...\"   Share it: brok skill export"));
    Ok(())
}

fn invocation(skill: &Skill) -> &'static str {
    if skill.user_invoked { "user-invoked" } else { "model-invoked" }
}

fn list(catalog: &Catalog, json: bool) -> Result<()> {
    if json {
        let rows: Vec<serde_json::Value> = catalog
            .iter()
            .map(|s| {
                serde_json::json!({
                    "name": s.name,
                    "description": s.description,
                    "user_invoked": s.user_invoked,
                    "source": s.source.to_string(),
                    "bucket": s.bucket,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    for (title, user_invoked) in [("User-invoked (type /name in your agent)", true), ("Model-invoked", false)] {
        ui::header(title);
        for skill in catalog.iter().filter(|s| s.user_invoked == user_invoked) {
            let mut description = skill.description.clone();
            if description.chars().count() > 90 {
                description = description.chars().take(87).collect::<String>() + "...";
            }
            println!(
                "  {:<22} {:<12} {}",
                style(&skill.name).cyan(),
                style(skill.source.to_string()).dim(),
                description
            );
        }
        println!();
    }
    for (name, source) in catalog.shadowed() {
        ui::hint(&format!("{name} from {source} is overridden by a higher-priority skill"));
    }
    Ok(())
}

/// Where the skills to import are: a folder of this machine, or a clone made for the occasion.
struct Source {
    root: PathBuf,
    /// Keeps a clone alive until the import is done.
    _clone: Option<tempfile::TempDir>,
}

fn resolve_source(source: &str) -> Result<Source> {
    let local = Path::new(source);
    if local.is_dir() {
        return Ok(Source { root: local.canonicalize()?, _clone: None });
    }
    brok_shard::install::validate_git_url(source)?;
    let dir = tempfile::tempdir()?;
    let spinner = ui::spinner(format!("Cloning {source}"));
    let output = std::process::Command::new("git")
        .args(["-c", "core.longpaths=true", "clone", "--depth", "1", "--quiet", "--"])
        .arg(source)
        .arg(dir.path())
        .output()
        .map_err(|e| anyhow::anyhow!("cannot run git: {e}"))?;
    spinner.finish_and_clear();
    if !output.status.success() {
        bail!("git clone failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(Source { root: dir.path().to_path_buf(), _clone: Some(dir) })
}

fn human(bytes: u64) -> String {
    if bytes < 1024 { format!("{bytes} B") } else { format!("{:.1} KB", bytes as f64 / 1024.0) }
}

fn import(
    workspace: &brok_core::Workspace,
    source: &str,
    chosen: &[String],
    all: bool,
    force: bool,
    yes: bool,
    json: bool,
) -> Result<()> {
    let found = resolve_source(source)?;
    let scan = brok_skills::import::scan(&found.root)?;
    let skills_dir = brok_skills::workspace_skills_dir(workspace);
    let exists = |name: &str| skills_dir.join(name).exists();
    let selecting = all || !chosen.is_empty();

    if json && !selecting {
        let rows: Vec<serde_json::Value> = scan
            .candidates
            .iter()
            .map(|c| {
                serde_json::json!({
                    "name": c.name, "description": c.description, "user_invoked": c.user_invoked,
                    "location": c.location, "files": c.files, "bytes": c.bytes, "exists": exists(&c.name),
                })
            })
            .collect();
        let rejected: Vec<_> =
            scan.rejected.iter().map(|(l, why)| serde_json::json!({"location": l, "reason": why})).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "skills": rows, "rejected": rejected, "skill_shard": scan.is_shard,
            }))?
        );
        return Ok(());
    }

    if scan.candidates.is_empty() {
        for (location, why) in &scan.rejected {
            ui::warn(&format!("{location}: {why}"));
        }
        bail!("no skills found in {source}");
    }
    ui::header(&format!("Skills in {source}"));
    for c in &scan.candidates {
        let note = if exists(&c.name) { style(" (exists)").yellow().to_string() } else { String::new() };
        println!("  {:<24} {:>3} files {:>9}  {}{note}", style(&c.name).cyan(), c.files, human(c.bytes), c.description);
    }
    for (location, why) in &scan.rejected {
        ui::warn(&format!("not importable, {location}: {why}"));
    }
    for name in &scan.duplicates {
        ui::hint(&format!("{name} appears more than once; the first one is used"));
    }
    if scan.is_shard {
        ui::hint("This repository is a skill shard: `brok shard install` installs it and keeps it up to date.");
    }

    let names: Vec<&str> = if all {
        scan.candidates.iter().map(|c| c.name.as_str()).collect()
    } else if !chosen.is_empty() {
        for name in chosen {
            if !scan.candidates.iter().any(|c| &c.name == name) {
                bail!("`{name}` is not among the skills found");
            }
        }
        chosen.iter().map(String::as_str).collect()
    } else if ui::interactive() {
        let labels: Vec<&str> = scan.candidates.iter().map(|c| c.name.as_str()).collect();
        let picked = dialoguer::MultiSelect::new()
            .with_prompt("Import which skills? (space selects, enter confirms)")
            .items(&labels)
            .interact()?;
        picked.into_iter().map(|i| labels[i]).collect()
    } else {
        bail!("choose what to import with --skill <name> or --all");
    };
    if names.is_empty() {
        ui::hint("Nothing selected.");
        return Ok(());
    }
    ui::note(
        "Imported skills are instructions for your coding agent. Read them before you rely on them: brok runs nothing from them.",
    );
    if !yes && !(json) {
        if !ui::interactive() {
            bail!("confirm with --yes");
        }
        if !dialoguer::Confirm::new()
            .with_prompt(format!("Import {} into {}?", names.join(", "), skills_dir.display()))
            .default(false)
            .interact()?
        {
            return Ok(());
        }
    }
    std::fs::create_dir_all(&skills_dir)?;
    let mut done = 0;
    for name in names {
        let Some(candidate) = scan.candidates.iter().find(|c| c.name == name) else { continue };
        match brok_skills::import::import(candidate, &skills_dir, source, force) {
            Ok(target) => {
                done += 1;
                ui::success(&format!("Imported {name} to {}", target.display()));
            }
            Err(e) => ui::warn(&format!("{name}: {e}")),
        }
    }
    if done > 0 {
        ui::hint("Try `brok skill list`; `brok skill export` makes them available to your coding agent.");
    }
    Ok(())
}
