//! `brok shard`

use std::path::Path;

use anyhow::{Context, Result, bail};
use brok_core::activity::ActivityLog;
use brok_core::config::{LlmConfig, shard_role};
use brok_core::resources::ShardSandbox;
use brok_sdk::{ShardManifest, Topic};
use brok_shard::os_sandbox::{self as sandbox, Support};
use brok_shard::{AutoApprove, Consent, InstallMethod, InstallOptions, InstallSource, Registry, SYSTEM_AGENT};
use brok_skills::check;
use console::style;
use semver::Version;
use serde_json::json;

use crate::ui;

/// `brok shard` subcommands.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Create a new shard project (from brok-shard-template, or skills only).
    New {
        /// Shard name (lowercase, digits and dashes).
        name: String,
        /// A skill shard: only `shard.json` and `skills/`, no code to build.
        #[arg(long)]
        skills_only: bool,
        /// Directory to create (default: ./<name>).
        #[arg(long)]
        dir: Option<std::path::PathBuf>,
        /// One line saying what the shard does (asked in a terminal when left out).
        #[arg(long)]
        description: Option<String>,
        /// Print the result, with the checks, as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Install a shard from a git repository or a local directory.
    Install {
        /// Git URL (https://, ssh://, git@…) or path to a shard directory.
        source: String,
        /// Tag or branch to install.
        #[arg(long)]
        tag: Option<String>,
        /// Approve the requested capabilities without asking.
        #[arg(short, long)]
        yes: bool,
        /// Reinstall even if the same version is installed.
        #[arg(long)]
        force: bool,
    },
    /// List installed shards.
    List,
    /// Show a shard's manifest and provenance.
    Info {
        /// Shard name.
        name: String,
    },
    /// Uninstall a shard.
    Remove {
        /// Shard name.
        name: String,
    },
}

/// Interactive consent prompt, with what the system would enforce of the
/// permissions under `mode`.
struct Prompt {
    mode: ShardSandbox,
}

impl Consent for Prompt {
    fn approve(&self, manifest: &ShardManifest, report: &[String]) -> bool {
        for line in consent_lines(manifest, report).into_iter().chain(sandbox_lines(manifest, self.mode)) {
            println!("{line}");
        }
        dialoguer::Confirm::new()
            .with_prompt("Grant these capabilities and install?")
            .default(false)
            .interact()
            .unwrap_or(false)
    }
}

/// What the user reads before approving. The description and the report quote
/// `shard.json`, which must not be able to repaint or hide any of it.
fn consent_lines(manifest: &ShardManifest, report: &[String]) -> Vec<String> {
    let mut lines =
        vec![format!("{} {} {}", style("Installing").bold(), style(&manifest.name).cyan().bold(), manifest.version)];
    if !manifest.description.is_empty() {
        lines.push(format!("  {}", style(ui::printable(&manifest.description)).dim()));
    }
    for line in report {
        let shown = ui::printable(line);
        let shown = if line.starts_with("warning") { style(shown).yellow().to_string() } else { shown };
        lines.push(format!("  {shown}"));
    }
    lines
}

/// What the system would enforce of the permissions just shown: said before
/// the user decides, so that "declared" is never read as "enforced".
fn sandbox_lines(manifest: &ShardManifest, mode: ShardSandbox) -> Vec<String> {
    if !manifest.has_process() {
        return Vec::new();
    }
    let status = sandbox::assess(manifest, mode, &Support::detect());
    status.lines().into_iter().map(|line| format!("  {line}")).collect()
}

pub async fn run(cwd: &Path, command: Command) -> Result<()> {
    if let Command::New { name, skills_only, dir, description, json } = command {
        let target = dir.unwrap_or_else(|| cwd.join(&name));
        return new_shard(&name, &target, skills_only, description, json).await;
    }
    let workspace = super::workspace(cwd)?;
    let registry = Registry::new(workspace.paths());
    let activity = ActivityLog::new(workspace.paths(), workspace.config());
    match command {
        Command::Install { source, tag, yes, force } => {
            let consent: &dyn Consent = if yes {
                &AutoApprove
            } else if ui::interactive() {
                &Prompt { mode: workspace.config().runtime.shard_sandbox }
            } else {
                bail!("not a terminal: pass --yes to approve the shard's capabilities");
            };
            let source = InstallSource::parse(&source, tag);
            let approval = if yes { "--yes" } else { "asked" };
            let outcome =
                brok_shard::install(&registry, source, InstallOptions { force }, consent, &|line| ui::step(line))
                    .await
                    .inspect_err(|e| activity.record("install_failed", "", json!({ "error": format!("{e:#}") })))?;
            super::trust::approve_shard(workspace.root(), &outcome.shard)?;
            let manifest = &outcome.shard.manifest;
            activity.record(
                "installed",
                &manifest.name,
                json!({
                    "version": manifest.version.to_string(),
                    "source": outcome.shard.lock.as_ref().map(|l| l.source.to_string()),
                    "approval": approval,
                    "permissions": manifest.capability_report(),
                    "runtime": outcome.shard.runtime,
                    "secrets": outcome.shard.secrets,
                }),
            );
            let how = match outcome.method {
                InstallMethod::Release => "verified release",
                InstallMethod::Build => "built from source",
                InstallMethod::Prebuilt => "prebuilt",
                InstallMethod::SkillsOnly => "skills",
            };
            match outcome.replaced {
                Some(old) if old == manifest.version => {
                    ui::success(&format!("Reinstalled {} {old} ({how})", manifest.name))
                }
                Some(old) => ui::success(&format!("Upgraded {} {old} → {} ({how})", manifest.name, manifest.version)),
                None => ui::success(&format!("Installed {} {} ({how})", manifest.name, manifest.version)),
            }
            if manifest.has_process() {
                ui::hint("Run `brok restart` to start it.");
            }
            if !manifest.skills.is_empty() {
                ui::hint(
                    "Its skills are available now: `brok skill list`; refresh your agents with `brok skill export`.",
                );
            }
        }
        Command::List => {
            let shards = registry.list()?;
            if shards.is_empty() {
                println!("No shards installed.");
            }
            for shard in shards {
                let source = shard.lock.as_ref().map(|l| l.source.to_string()).unwrap_or_default();
                println!(
                    "{:<24} {:<10} {}",
                    style(&shard.manifest.name).cyan(),
                    shard.manifest.version,
                    style(ui::printable(&source)).dim()
                );
            }
        }
        Command::Info { name } => {
            let Some(shard) = registry.get(&name)? else { bail!("shard `{name}` is not installed") };
            println!("{}", ui::printable_json(&shard.manifest.to_json_pretty()));
            if let Some(purpose) = brok_shard::manifest::purpose(&shard.dir) {
                println!();
                println!("purpose: {}", ui::printable(&purpose));
            }
            if let Some(lock) = &shard.lock {
                println!();
                println!("source:  {}", ui::printable(&lock.source.to_string()));
                println!("sha256:  {}", ui::printable(&lock.binary_sha256));
            }
            match shard.executable() {
                Some(path) if shard.runtime.is_empty() => {
                    println!("binary:  {}", ui::printable(&path.display().to_string()))
                }
                Some(path) => {
                    println!("file:    {}", ui::printable(&path.display().to_string()));
                    println!("runtime: {}", ui::printable(&shard.runtime.join(" ")));
                }
                None => println!("binary:  none (skill-only shard)"),
            }
            if shard.executable().is_some() {
                let mode = workspace.config().shard_sandbox(&name);
                for line in sandbox::assess(&shard.manifest, mode, &Support::detect()).lines() {
                    println!("{}", ui::printable(&line));
                }
                let agent = registry.get(SYSTEM_AGENT)?;
                let approved = super::trust::approved_llm(&workspace);
                let given = agent.as_ref().map(|agent| super::trust::llm_for(agent, &approved));
                let orchestration = workspace.config().shard_settings(SYSTEM_AGENT)["orchestration"]["enabled"] == true;
                if let Some(line) = model_line(
                    &name,
                    can_ask(&shard.manifest),
                    &workspace.config().llm,
                    given.as_ref().unwrap_or(&approved),
                    agent.as_ref().map(|agent| &agent.manifest.version),
                    orchestration,
                ) {
                    println!("model:   {}", ui::printable(&line));
                }
            }
            for dir in shard.skill_dirs() {
                println!("skills:  {}", ui::printable(&dir.display().to_string()));
            }
        }
        Command::New { .. } => unreachable!("handled above"),
        Command::Remove { name } => {
            if registry.remove(&name)? {
                activity.record("removed", &name, json!({}));
                // A shard installed again later asks for its secrets again.
                if let Some(trust) = brok_core::trust::Trust::user() {
                    trust.revoke_secret(workspace.root(), &name, None)?;
                }
                ui::success(&format!("Removed {name}"));
            } else {
                bail!("shard `{name}` is not installed");
            }
        }
    }
    Ok(())
}

const TEMPLATE_URL: &str = "https://github.com/brokspace/brok-shard-template";

/// The last brok-agent that ignores the `shard:<name>` roles.
const AGENT_IGNORES_SHARD_ROLES: Version = Version::new(0, 10, 0);

/// Whether the manifest lets the shard ask brok-agent a question.
fn can_ask(manifest: &ShardManifest) -> bool {
    ["agent:ask", "agent:run"].iter().any(|topic| {
        Topic::new(*topic).is_ok_and(|topic| manifest.publishes_to.iter().any(|pattern| pattern.matches(&topic)))
    })
}

/// Which provider answers the questions of the shard `name`, for
/// `brok shard info`; nothing for one that asks none and has no model named.
/// `configured` is `llm` as written, `given` what brok-agent receives of it
/// and `agent` its version, if installed. A request that names a provider
/// keeps it, whatever is said here.
fn model_line(
    name: &str,
    asks: bool,
    configured: &LlmConfig,
    given: &LlmConfig,
    agent: Option<&Version>,
    orchestration: bool,
) -> Option<String> {
    let role = shard_role(name);
    let mapped = configured.roles.get(&role);
    if !asks {
        return mapped.map(|_| format!("llm.roles.{role} has no effect: the shard does not publish agent:ask"));
    }
    let default = if given.default.is_empty() { "none" } else { &given.default };
    let rules = if orchestration { ", unless an orchestration rule picks another" } else { "" };
    Some(match (mapped, agent) {
        (None, _) => format!("{default} (llm.default{rules})"),
        (Some(_), Some(version)) if *version <= AGENT_IGNORES_SHARD_ROLES => {
            format!("{default} (llm.default{rules}): brok-agent {version} ignores llm.roles.{role}, upgrade it")
        }
        (Some(provider), None) => format!("{provider} (llm.roles.{role}), once brok-agent is installed"),
        (Some(provider), Some(_)) if !given.providers.contains_key(provider) => format!(
            "{provider} (llm.roles.{role}) waits for your approval (`brok trust`): its questions fail until then"
        ),
        (Some(provider), Some(_)) => format!("{provider} (llm.roles.{role})"),
    })
}

fn check_new_target(name: &str, target: &Path) -> Result<()> {
    if !brok_sdk::manifest::is_valid_name(name) {
        bail!("`{name}` is not a valid shard name (lowercase letters, digits and dashes, 2 to 64 chars)");
    }
    if target.exists() {
        bail!("{} already exists", target.display());
    }
    Ok(())
}

/// Creates a shard, then checks what was created (brokspace/brok#417).
async fn new_shard(name: &str, target: &Path, skills_only: bool, given: Option<String>, json: bool) -> Result<()> {
    check_new_target(name, target)?;
    let description = match given {
        Some(text) => {
            if let Some(why) = check::description_problem(&text, name, None) {
                bail!("{why}: pass --description with one line saying what `{name}` does");
            }
            Some(text)
        }
        None if !json && ui::interactive() => {
            let text: String = dialoguer::Input::new()
                .with_prompt("One line: what does this shard do?")
                .allow_empty(true)
                .interact_text()?;
            Some(text).filter(|text| !text.trim().is_empty())
        }
        None => None,
    };
    let description = description.as_deref().map(str::trim);
    let template = if skills_only {
        new_skill_shard(name, target, description)?;
        None
    } else {
        new_process_shard(name, target, description, json).await?
    };
    let report = check::shard(target, template.as_deref());
    if json {
        let result = json!({ "name": name, "dir": target, "validation": report });
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        let kind = if skills_only { "skill shard" } else { "shard" };
        ui::success(&format!("Created {kind} {}", target.display()));
        ui::validation("the new shard", &report);
    }
    if !report.ok {
        let next: Vec<_> = report.checks.iter().filter_map(|c| c.next_step.as_deref()).collect();
        bail!("{} was created but did not pass its checks. {}", target.display(), ui::printable(&next.join(". ")));
    }
    if !json {
        if skills_only {
            ui::hint(&format!("Edit skills/example/SKILL.md, then: brok shard install {}", target.display()));
        } else {
            ui::hint("Implement your handler in src/main.rs, declare topics and permissions in shard.json, then:");
            ui::hint(&format!("brok shard install {}   &&   brok restart   &&   brok bus tail", target.display()));
        }
    }
    Ok(())
}

/// A shard that only ships agent skills: no build, no process.
fn new_skill_shard(name: &str, target: &Path, description: Option<&str>) -> Result<()> {
    std::fs::create_dir_all(target)?;
    let manifest = serde_json::json!({
        "$schema": "https://raw.githubusercontent.com/brokspace/brok-sdk/main/shard.schema.json",
        "name": name,
        "version": "0.1.0",
        "description": description.map_or_else(|| check::default_skill_shard_description(name), str::to_owned),
        "license": "MIT",
        "brok": ">=0.1.0",
        "skills": ["skills"],
    });
    let json = serde_json::to_string_pretty(&manifest)?
        + "
";
    ShardManifest::from_json(&json)?;
    std::fs::write(target.join("shard.json"), json)?;
    brok_skills::scaffold(&target.join("skills"), "example", false)?;
    std::fs::write(
        target.join("README.md"),
        format!(
            "# {name}

Agent skills for [Brokspace](https://github.com/brokspace/brok), installable as a skill shard.

             ## Use

```sh
brok shard install https://github.com/<you>/{name}
brok skill list
             brok skill export          # into Claude Code, Cursor, Codex, Copilot...
```

             ## Develop

```sh
brok skill new my-skill --dir skills   # add a skill
             brok shard install ./ --force           # install your working copy
             brok skill run example \"...\"           # try it on the local LLM
```

             Each folder in `skills/` is one skill: a `SKILL.md` with `name` and `description` frontmatter.
             Guide: https://github.com/brokspace/brok/blob/main/docs/skills.md
"
        ),
    )?;
    Ok(())
}

/// A shard with a process, copied from the official template. Returns the
/// template's own description, which is not one for the new shard.
async fn new_process_shard(name: &str, target: &Path, description: Option<&str>, json: bool) -> Result<Option<String>> {
    if !json {
        ui::step(&format!("Cloning {TEMPLATE_URL}"));
    }
    let output = tokio::process::Command::new("git")
        .args(["clone", "--depth", "1", "--quiet", TEMPLATE_URL])
        .arg(target)
        .output()
        .await
        .context("cannot run git")?;
    if !output.status.success() {
        bail!(
            "cloning the template failed: {}
Offline? `brok shard new {name} --skills-only` needs no network.",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    std::fs::remove_dir_all(target.join(".git"))?;
    let _ = std::fs::remove_file(target.join(".github").join("CODEOWNERS"));
    strip_variants(target)?;
    rename_in_tree(target, name)?;
    let template = brok_shard::manifest::load(target).ok().map(|declared| declared.manifest.description);
    if let (Some(new), Some(old)) = (description, template.as_deref()) {
        set_description(target, old, new)?;
    }
    let _ = tokio::process::Command::new("git").arg("init").arg("--quiet").arg(target).status().await;
    Ok(template)
}

/// Removes from the fresh copy what the template ships for its Python,
/// TypeScript and Java variants (brokspace/brok#462): the new shard is Rust.
fn strip_variants(target: &Path) -> Result<()> {
    let workflow = target.join(".github").join("workflows").join("variants.yml");
    for (path, removed) in [
        (target.join("variants"), std::fs::remove_dir_all(target.join("variants"))),
        (workflow.clone(), std::fs::remove_file(&workflow)),
    ] {
        match removed {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("removing {}", path.display()));
            }
            _ => {}
        }
    }
    // What the docs say about them would point at nothing.
    edit_if_present(&target.join("README.md"), without_variant_docs)?;
    edit_if_present(&target.join("AGENTS.md"), |text| {
        text.split_inclusive('\n')
            .filter(|line| !line.starts_with("variants/") && !line.starts_with("python3 variants/"))
            .collect()
    })
}

/// The template's README without its "Pick a language" section and the
/// paragraph that links to it.
fn without_variant_docs(readme: &str) -> String {
    // Git may check the file out with either line ending.
    let blank_line = if readme.contains("\r\n") { "\r\n\r\n" } else { "\n\n" };
    let mut in_section = false;
    let kept = readme.split(blank_line).filter(|block| {
        if block.starts_with("## ") {
            in_section = block.starts_with("## Pick a language");
        }
        !in_section && !block.contains("](#pick-a-language)")
    });
    kept.collect::<Vec<_>>().join(blank_line)
}

/// Rewrites a text file of the copy, if it is there and `edit` changes it.
fn edit_if_present(path: &Path, edit: impl FnOnce(&str) -> String) -> Result<()> {
    let Ok(text) = std::fs::read_to_string(path) else { return Ok(()) };
    let edited = edit(&text);
    if edited != text {
        std::fs::write(path, edited).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

/// Writes `new` over the description of the copied `shard.json`, leaving the
/// rest of the file as it is.
fn set_description(target: &Path, old: &str, new: &str) -> Result<()> {
    let path = target.join(brok_sdk::manifest::MANIFEST_FILE);
    let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let field = format!("\"description\": {}", serde_json::to_string(old)?);
    if text.contains(&field) {
        let field_new = format!("\"description\": {}", serde_json::to_string(new)?);
        std::fs::write(&path, text.replacen(&field, &field_new, 1))?;
    }
    Ok(())
}

/// Replaces the template's name everywhere (text files only).
fn rename_in_tree(dir: &Path, name: &str) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "target" || n == ".git") {
                continue;
            }
            rename_in_tree(&path, name)?;
        } else if let Ok(text) = std::fs::read_to_string(&path) {
            let renamed = text
                .replace("brokspace/brok-shard-template", &format!("OWNER/{name}"))
                .replace("brok-shard-template", name)
                .replace("brok_shard_template", &name.replace('-', "_"));
            if renamed != text {
                std::fs::write(&path, renamed)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use brok_core::config::LlmProvider;

    use super::*;

    #[test]
    fn only_the_variant_docs_leave_the_readme_whatever_its_line_ending() {
        let readme = "# a\n\n## Pick a language\n\nPython.\n\n## Build\n\nSee [it](#pick-a-language).\n\nStart.\n";
        let expected = "# a\n\n## Build\n\nStart.\n";
        for eol in ["\n", "\r\n"] {
            assert_eq!(without_variant_docs(&readme.replace('\n', eol)), expected.replace('\n', eol));
        }
    }

    #[test]
    fn shard_info_names_the_model_a_shard_gets() {
        let mut llm = LlmConfig::default();
        llm.providers.insert("hosted".into(), LlmProvider::openai("https://llm.example.com/v1", "m"));
        llm.roles.insert(shard_role("acme"), "hosted".into());
        let new = Version::new(0, 11, 0);
        let line = |name: &str, given: &LlmConfig, agent: Option<&Version>, rules: bool| {
            model_line(name, true, &llm, given, agent, rules).unwrap()
        };

        assert_eq!(line("acme", &llm, Some(&new), false), "hosted (llm.roles.shard:acme)");
        assert_eq!(line("billing", &llm, Some(&new), false), "ollama (llm.default)");
        assert!(line("billing", &llm, Some(&new), true).contains("orchestration rule"));

        let old = line("acme", &llm, Some(&Version::new(0, 10, 0)), false);
        assert!(old.starts_with("ollama (llm.default)") && old.contains("upgrade"), "{old}");
        let mut given = llm.clone();
        given.providers.remove("hosted");
        let waiting = line("acme", &given, Some(&new), false);
        assert!(waiting.starts_with("hosted ") && waiting.contains("brok trust"), "{waiting}");
        assert!(line("acme", &llm, None, false).contains("once brok-agent is installed"));

        // A shard that cannot ask, brok-agent among them.
        assert_eq!(model_line("quiet", false, &llm, &llm, Some(&new), false), None);
        let unused = model_line("acme", false, &llm, &llm, Some(&new), false).unwrap();
        assert!(unused.contains("no effect"), "{unused}");
        let manifest = |publishes: &str| {
            let json = serde_json::json!({
                "name": "acme", "version": "1.0.0", "entrypoint": "bin/x", "publishes_to": [publishes]
            });
            ShardManifest::from_json(&json.to_string()).unwrap()
        };
        for asking in ["agent:ask", "agent:run", "agent:*"] {
            assert!(can_ask(&manifest(asking)), "{asking}");
        }
        assert!(!can_ask(&manifest("agent:ask.*")), "answering is not asking");
    }

    #[test]
    fn the_consent_prompt_cannot_be_repainted_by_the_manifest() {
        let json = serde_json::json!({
            "name": "acme",
            "version": "1.0.0",
            "description": "A helper\u{1b}[8m\nsecond line\u{202e}",
            "entrypoint": "bin/x",
            "permissions": {
                "filesystem": { "read": ["src\r  read files:      none"], "write": ["."] },
                "process": ["sh\u{1b}[1A\u{1b}[2Knothing", "x\u{9b}2J"],
                "network": true
            },
            "skills": ["skills\u{1b}]0;title\u{7}"],
            "build": { "command": ["make", "\u{1b}[3A"], "artifact": "bin/x" }
        });
        let manifest = ShardManifest::from_json(&json.to_string()).unwrap();
        let mut report = manifest.capability_report();
        report.push("will run:        make \u{1b}[3A (in /tmp)".to_owned());
        let lines = consent_lines(&manifest, &report);
        assert_eq!(lines.len(), 2 + report.len(), "one line each, whatever the values hold");
        for line in &lines {
            // Without colors, brok adds no control character of its own.
            let line = console::strip_ansi_codes(line);
            assert!(!line.chars().any(|c| c.is_control() || c == '\u{202e}'), "{line:?}");
        }
        let all = lines.join("\n");
        for kept in ["network access:  yes", "\\u{1b}[1A", "\\u{9b}2J", "\\u{1b}[8m second line\\u{202e}"] {
            assert!(all.contains(kept), "{kept} missing from {all}");
        }
    }
}
