//! `brok skill`

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use brok_sdk::payload::{AskRequest, SkillInvocation};
use brok_skills::{Catalog, Skill};
use console::style;

use crate::integrations;
use crate::skill_export::{self, Destination};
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
        level: super::level::Override,
        /// Stream JSON events, one per line (see `brok ask --json`).
        #[arg(long)]
        json: bool,
        /// With `--json`, also stream `step` events (see `brok ask --events`).
        #[arg(long, value_name = "VERSION", value_parser = [super::ask::EVENTS_V1], requires = "json")]
        events: Option<String>,
        /// Let the agent ask to run a tool that writes (see `brok ask --allow-writes`).
        #[arg(long, requires = "events")]
        allow_writes: bool,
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
        /// List what was found as JSON and import nothing; with `--skill` or `--all`, import and print the
        /// result with the checks of each skill as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Install the Quick Skills into coding agents' skill folders.
    ///
    /// Each agent gets its known skills folder, or the one `skills.export.<agent>` in brok.yml names (custom
    /// agents included). Nothing is written outside the chosen folders, and a folder brok did not create is
    /// never replaced.
    Export {
        /// Target agents: claude, agents, cursor, vscode, codex, opencode, gemini or a custom agent from `skills.export`
        /// (default: detected agents, `.agents/skills` and every agent in `skills.export`).
        #[arg(short, long, value_name = "ID")]
        agent: Vec<String>,
        /// Install into your home directory instead of this workspace (ignores `skills.export`).
        #[arg(long)]
        global: bool,
        /// Export into this directory instead.
        #[arg(long, conflicts_with_all = ["agent", "global"])]
        dir: Option<PathBuf>,
        /// Export only this skill (repeatable), e.g. `--skill brokspace` (default: every Quick Skill).
        #[arg(short, long, value_name = "NAME")]
        skill: Vec<String>,
        /// Only list where each skill would be written; write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Agree to write into every configured folder outside the workspace for this run (remembered on this machine for each of them).
        #[arg(long)]
        allow_outside: bool,
        /// Stream JSON events, one per line: `progress` {agent, skill, index, total}, then one `summary`
        /// {agent, dir, exported, skipped, errors} per agent.
        #[arg(long)]
        json: bool,
    },
}

pub async fn run(cwd: &Path, command: Command) -> Result<()> {
    // Creating a skill in an explicit directory (e.g. a skill shard) needs no workspace.
    if let Command::New { name, user_invoked, dir: Some(dir) } = &command {
        return new_skill(dir, name, *user_invoked);
    }
    // `--global` writes into the home folders of the agents: outside a workspace it exports the built-in skills.
    if let Command::Export { global: true, agent, dir: None, skill, dry_run, allow_outside, json } = &command
        && brok_core::Workspace::discover(cwd).is_err()
    {
        let catalog = Catalog::builtin().only(skill)?;
        let options =
            ExportOptions { global: true, dir: None, dry_run: *dry_run, allow_outside: *allow_outside, json: *json };
        return export(cwd, &brok_core::config::SkillsConfig::default(), &catalog, agent, options);
    }
    let workspace = super::workspace(cwd)?;
    let catalog = Catalog::load(&workspace);
    for error in catalog.errors() {
        ui::warn(&format!("skipped skill: {}", ui::printable(error)));
    }
    match command {
        Command::List { json } => list(&catalog, json),
        Command::Show { name } => {
            let skill = catalog.require(&name)?;
            let title = format!("{} ({}, {})", skill.name, invocation(skill), skill.source);
            println!("{}", style(ui::printable(&title)).dim());
            println!("{}", ui::printable_block(&skill.body));
            Ok(())
        }
        Command::Run { name, input, provider, level, json, events, allow_writes } => {
            let skill = catalog.require(&name)?;
            let invocation =
                SkillInvocation { name: skill.name.clone(), instructions: skill.instructions_with_references()? };
            let invocation = super::level::attach(&workspace, &catalog, level.choice()?, Some(invocation))?;
            let (client, _inbox) = daemon::connect_to_ask(&workspace, provider.as_deref()).await?;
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
            let output = super::ask::Output::for_args(json, events.as_deref(), allow_writes);
            super::ask::answer(&client, &request, output, &workspace).await.map(drop)
        }
        Command::New { name, user_invoked, dir } => {
            let parent = dir.unwrap_or_else(|| brok_skills::workspace_skills_dir(&workspace));
            new_skill(&parent, &name, user_invoked)
        }
        Command::Import { source, skills, all, force, yes, json } => {
            import(&workspace, &source, &skills, all, force, yes, json)
        }
        Command::Export { agent, global, dir, skill, dry_run, allow_outside, json } => {
            let catalog = catalog.only(&skill)?;
            let options = ExportOptions { global, dir, dry_run, allow_outside, json };
            export(workspace.root(), &workspace.config().skills, &catalog, &agent, options)
        }
    }
}

/// Flags of `brok skill export` besides the agents.
struct ExportOptions {
    global: bool,
    dir: Option<PathBuf>,
    dry_run: bool,
    allow_outside: bool,
    json: bool,
}

fn export(
    root: &Path,
    skills: &brok_core::config::SkillsConfig,
    catalog: &Catalog,
    agents: &[String],
    options: ExportOptions,
) -> Result<()> {
    let ExportOptions { global, dir, dry_run, allow_outside, json } = options;
    if catalog.is_empty() {
        bail!("no Quick Skills to export");
    }
    let mut destinations = match dir {
        Some(dir) => {
            let dir = if dir.is_absolute() { dir } else { std::env::current_dir()?.join(dir) };
            // Named on the command line: the user chose it.
            vec![Destination {
                agent: "dir".into(),
                outside: !dir.starts_with(root),
                dir,
                blocked: None,
                user_chosen: true,
            }]
        }
        None => {
            let detected = if agents.is_empty() { integrations::detect(root) } else { Vec::new() };
            let home = integrations::home();
            skill_export::destinations(root, skills, agents, &detected, global, home.as_deref())?
        }
    };
    if dry_run {
        let names: Vec<&str> = catalog.iter().map(|s| s.name.as_str()).collect();
        let plan = skill_export::plan(&destinations, &names);
        if json {
            println!("{}", ui::printable_json(&serde_json::to_string(&plan)?));
        } else {
            for (agent, dir) in &plan.destinations {
                ui::step(&ui::printable(&format!("{agent}: {}", dir.display())));
            }
            ui::hint(&format!("Would export: {} (dry run, nothing written)", names.join(", ")));
        }
        return Ok(());
    }
    if !global {
        // Folders from brok.yml outside the workspace: the repository chose them, the user has to agree.
        let trust = brok_core::trust::Trust::user();
        for destination in destinations.iter_mut().filter(|d| d.needs_consent()) {
            let shown = destination.dir.display().to_string();
            // `brok.yml` chose the folder: the question must say it as it is.
            let asked = ui::printable(&shown);
            let granted = trust.as_ref().is_some_and(|t| t.folder(root, &shown));
            let agreed = granted
                || allow_outside
                || (!json
                    && ui::interactive()
                    && dialoguer::Confirm::new()
                        .with_prompt(format!(
                            "brok.yml sends {}'s Quick Skills to {asked}, outside this workspace. Write there?",
                            ui::printable(&destination.agent)
                        ))
                        .default(false)
                        .interact()?);
            if agreed {
                if !granted && let Some(trust) = &trust {
                    trust.allow_folder(root, &shown)?;
                }
            } else {
                destination.blocked = Some(format!(
                    "{shown} is outside the workspace; agree with `brok skill export --allow-outside` or in a terminal"
                ));
            }
        }
    }
    let summaries = skill_export::export(root, catalog, &destinations, |event| {
        if json && let Ok(line) = serde_json::to_string(event) {
            println!("{}", ui::printable_json(&line));
        }
    });
    let failed = summaries.iter().any(|s| !s.errors.is_empty());
    if !json {
        let mut reported = std::collections::BTreeSet::new();
        for summary in &summaries {
            if !reported.insert(summary.dir.as_str()) {
                continue; // reported with the first agent of the folder
            }
            let mut agents = vec![summary.agent.clone()];
            agents.extend(summary.shared_with.iter().cloned());
            if !summary.exported.is_empty() {
                ui::success(&format!(
                    "Exported {} Quick Skills to {} ({})",
                    summary.exported.len(),
                    ui::printable(&summary.dir),
                    agents.join(", ")
                ));
            }
            for skipped in &summary.skipped {
                let line = format!("{}: skipped {}: {}", summary.dir, skipped.skill, skipped.reason);
                ui::warn(&ui::printable(&line));
            }
            for error in &summary.errors {
                let line = match &error.skill {
                    Some(skill) => format!("{}: {skill}: {}", summary.dir, error.error),
                    None => format!("{}: {}", summary.dir, error.error),
                };
                ui::warn(&ui::printable(&line));
            }
        }
        ui::hint("Re-run after `brok` upgrades or Quick Skill changes; folders brok did not create are never touched.");
    }
    if failed {
        bail!("some Quick Skills were not exported");
    }
    Ok(())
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
        println!("{}", ui::printable_json(&serde_json::to_string_pretty(&rows)?));
        return Ok(());
    }
    for (title, user_invoked) in [("User-invoked (type /name in your agent)", true), ("Model-invoked", false)] {
        ui::header(title);
        for skill in catalog.iter().filter(|s| s.user_invoked == user_invoked) {
            let mut description = ui::printable(&skill.description);
            if description.chars().count() > 90 {
                description = description.chars().take(87).collect::<String>() + "...";
            }
            println!(
                "  {:<22} {:<12} {}",
                style(&skill.name).cyan(),
                style(ui::printable(&skill.source.to_string())).dim(),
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
        let result = serde_json::json!({
            "skills": rows, "rejected": rejected(&scan), "skill_shard": scan.is_shard,
        });
        println!("{}", ui::printable_json(&serde_json::to_string_pretty(&result)?));
        return Ok(());
    }

    if scan.candidates.is_empty() {
        for (location, why) in &scan.rejected {
            ui::warn(&ui::printable(&format!("{location}: {why}")));
        }
        bail!("no skills found in {source}");
    }
    if !json {
        ui::header(&format!("Skills in {source}"));
        for c in &scan.candidates {
            let note = if exists(&c.name) { style(" (exists)").yellow().to_string() } else { String::new() };
            println!(
                "  {:<24} {:>3} files {:>9}  {}{note}",
                style(&c.name).cyan(),
                c.files,
                human(c.bytes),
                ui::printable(&c.description)
            );
        }
        for (location, why) in &scan.rejected {
            ui::warn(&ui::printable(&format!("not importable, {location}: {why}")));
        }
        for name in &scan.duplicates {
            ui::hint(&format!("{name} appears more than once; the first one is used"));
        }
        if scan.is_shard {
            ui::hint("This repository is a skill shard: `brok shard install` installs it and keeps it up to date.");
        }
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
            .with_prompt(ui::printable(&format!("Import {} into {}?", names.join(", "), skills_dir.display())))
            .default(false)
            .interact()?
        {
            return Ok(());
        }
    }
    std::fs::create_dir_all(&skills_dir)?;
    let (mut imported, mut failed) = (Vec::new(), Vec::new());
    for name in names {
        let Some(candidate) = scan.candidates.iter().find(|c| c.name == name) else { continue };
        let result = brok_core::fsutil::not_out_of_project(workspace.root(), &skills_dir.join(name))
            .map_err(anyhow::Error::from)
            .and_then(|()| brok_skills::import::import(candidate, &skills_dir, source, force));
        match result {
            Ok(target) => {
                // What is checked is the copy the agent will read.
                let report = brok_skills::check::skill(&target);
                if !json {
                    ui::success(&format!("Imported {name} to {}", target.display()));
                    ui::validation(name, &report);
                }
                imported.push(serde_json::json!({ "name": name, "dir": target, "validation": report }));
            }
            Err(e) => {
                ui::warn(&ui::printable(&format!("{name}: {e}")));
                failed.push(serde_json::json!({ "name": name, "error": format!("{e:#}") }));
            }
        }
    }
    if json {
        let result = serde_json::json!({
            "imported": imported, "failed": failed, "rejected": rejected(&scan), "skill_shard": scan.is_shard,
        });
        println!("{}", ui::printable_json(&serde_json::to_string_pretty(&result)?));
    } else if !imported.is_empty() {
        ui::hint("Try `brok skill list`; `brok skill export` makes them available to your coding agent.");
    }
    Ok(())
}

fn rejected(scan: &brok_skills::import::Scan) -> Vec<serde_json::Value> {
    scan.rejected.iter().map(|(l, why)| serde_json::json!({"location": l, "reason": why})).collect()
}
