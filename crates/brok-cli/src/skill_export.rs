//! Quick Skill export destinations per code agent, and the export itself.
//!
//! `brok skill export` writes each Quick Skill into `<folder>/<name>/` for
//! every chosen agent. The folder is the agent's known skills folder unless
//! `skills.export.<agent>` in `brok.yml` names another one; custom agents
//! exist only through that map. Writing stays inside the chosen folders: a
//! folder may not climb out with `..`, a folder inside the workspace may not
//! lead out of it through a symbolic link, and a folder outside the
//! workspace is written only after the user agreed to it (the caller checks
//! that and passes [`Destination::blocked`]).

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use anyhow::{Result, bail};
use brok_core::config::SkillsConfig;
use brok_skills::Catalog;
use serde::Serialize;

use crate::integrations::Agent;

/// Where one agent gets its Quick Skills.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    /// Agent id: a built-in one (`claude`, `agents`, ...) or a custom one.
    pub agent: String,
    /// Absolute folder that receives `<name>/` per Quick Skill.
    pub dir: PathBuf,
    /// The folder lies outside the workspace.
    pub outside: bool,
    /// Why nothing may be written there, when that is the case.
    pub blocked: Option<String>,
    /// Named by the user on the command line (`--dir`), not by `brok.yml`.
    /// Kept apart from `agent` so a custom agent id can never pass as consent.
    pub user_chosen: bool,
}

impl Destination {
    /// A folder `brok.yml` chose outside the workspace: the user has to agree
    /// before anything is written there (unless `--global` asked for it).
    pub fn needs_consent(&self) -> bool {
        self.outside && !self.user_chosen
    }
}

/// One line of `brok skill export --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// A Quick Skill is about to be written (`index` counts from 1).
    Progress { agent: String, skill: String, index: usize, total: usize },
    /// What one agent's folder received.
    Summary(Summary),
}

/// What one agent's folder received.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub agent: String,
    /// The folder, workspace relative when inside it, absolute otherwise.
    pub dir: String,
    /// Agents that read the same folder, exported once for all of them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shared_with: Vec<String>,
    pub exported: Vec<String>,
    pub skipped: Vec<Skipped>,
    pub errors: Vec<Failure>,
}

/// A Quick Skill left alone, with the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub skill: String,
    pub reason: String,
}

/// Something that failed; `skill` is `null` when the whole folder failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failure {
    pub skill: Option<String>,
    pub error: String,
}

/// Whether `id` is a valid custom agent id (lowercase, digits, dashes).
fn valid_id(id: &str) -> bool {
    brok_skills::is_valid_name(id)
}

fn builtin(id: &str) -> Option<Agent> {
    Agent::ALL.into_iter().find(|a| a.id() == id)
}

/// Resolves a configured folder: relative to `root`, absolute or `~/...`.
/// A `..` anywhere is refused so a folder cannot climb out of where it says.
pub fn resolve_dir(root: &Path, raw: &str, home: Option<&Path>) -> Result<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        bail!("the folder is empty");
    }
    let path = if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        let Some(home) = home else { bail!("`{raw}` needs a home directory, and none is set") };
        home.join(raw[1..].trim_start_matches(['/', '\\']))
    } else if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        root.join(raw)
    };
    if path.components().any(|c| c == Component::ParentDir) {
        bail!("`{raw}` contains `..`; name the folder directly");
    }
    Ok(path)
}

/// The destinations of `chosen` agents (all of them when empty: the
/// `detected` built-in agents plus every agent in `skills.export`). With
/// `global`, built-in agents use their folder in the home directory and
/// `skills.export` is not read.
pub fn destinations(
    root: &Path,
    config: &SkillsConfig,
    chosen: &[String],
    detected: &[Agent],
    global: bool,
    home: Option<&Path>,
) -> Result<Vec<Destination>> {
    let configured: &BTreeMap<String, String> = if global { &BTreeMap::new() } else { &config.export };
    for id in configured.keys() {
        if builtin(id).is_none() && !valid_id(id) {
            bail!("skills.export.{id} in brok.yml: agent ids are lowercase letters, digits and dashes");
        }
    }
    let ids: Vec<String> = if chosen.is_empty() {
        let mut ids: Vec<String> = detected.iter().map(|a| a.id().to_owned()).collect();
        ids.extend(configured.keys().filter(|id| !ids.contains(id)).cloned().collect::<Vec<_>>());
        ids
    } else {
        let mut ids = Vec::new();
        for id in chosen {
            if builtin(id).is_none() && !configured.contains_key(id) {
                let known: Vec<&str> =
                    Agent::ALL.iter().map(|a| a.id()).chain(configured.keys().map(String::as_str)).collect();
                bail!("unknown agent `{id}`; known: {} (custom agents come from skills.export)", known.join(", "));
            }
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
        ids
    };
    let inside = |dir: &Path| dir.starts_with(root);
    let mut out = Vec::new();
    for id in ids {
        let dir = match configured.get(&id) {
            Some(raw) => {
                resolve_dir(root, raw, home).map_err(|e| anyhow::anyhow!("skills.export.{id} in brok.yml: {e}"))?
            }
            None => match builtin(&id) {
                Some(agent) if global => match home {
                    Some(home) => agent.global_skills_dir(home),
                    None => bail!("--global needs a home directory, and none is set"),
                },
                Some(agent) => agent.skills_dir(root, false),
                None => continue,
            },
        };
        let outside = !inside(&dir);
        out.push(Destination { agent: id, dir, outside, blocked: None, user_chosen: false });
    }
    Ok(out)
}

/// What `brok skill export --dry-run` reports: each agent with its folder, and the skills it would get.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub destinations: Vec<(String, PathBuf)>,
    pub skills: Vec<String>,
}

/// The plan of exporting `skills` into `destinations`, without touching the disk.
pub fn plan(destinations: &[Destination], skills: &[&str]) -> Plan {
    Plan {
        destinations: destinations.iter().map(|d| (d.agent.clone(), d.dir.clone())).collect(),
        skills: skills.iter().map(|s| (*s).to_owned()).collect(),
    }
}

/// Exports every Quick Skill of `catalog` into each destination, calling
/// `emit` with progress events and one summary per agent. A folder shared by
/// several agents is written once; the others get the same summary with
/// `shared_with`. Returns the summaries.
pub fn export(
    root: &Path,
    catalog: &Catalog,
    destinations: &[Destination],
    mut emit: impl FnMut(&Event),
) -> Vec<Summary> {
    let shown =
        |dir: &Path| brok_core::fsutil::to_workspace_relative(root, dir).unwrap_or_else(|| dir.display().to_string());
    let mut done: Vec<(PathBuf, Summary)> = Vec::new();
    let mut summaries = Vec::new();
    for destination in destinations {
        let mut summary = if let Some((_, first)) = done.iter().find(|(dir, _)| *dir == destination.dir) {
            Summary { agent: destination.agent.clone(), shared_with: vec![first.agent.clone()], ..first.clone() }
        } else {
            let summary = export_one(root, catalog, destination, shown(&destination.dir), &mut emit);
            done.push((destination.dir.clone(), summary.clone()));
            summary
        };
        if summary.shared_with.is_empty() {
            // The first agent of a shared folder names the others.
            summary.shared_with = destinations
                .iter()
                .filter(|d| d.dir == destination.dir && d.agent != destination.agent)
                .map(|d| d.agent.clone())
                .collect();
        }
        emit(&Event::Summary(summary.clone()));
        summaries.push(summary);
    }
    summaries
}

fn export_one(
    root: &Path,
    catalog: &Catalog,
    destination: &Destination,
    dir_shown: String,
    emit: &mut impl FnMut(&Event),
) -> Summary {
    let mut summary = Summary { agent: destination.agent.clone(), dir: dir_shown, ..Summary::default() };
    let folder_error = |summary: &mut Summary, error: String| summary.errors.push(Failure { skill: None, error });
    if let Some(reason) = &destination.blocked {
        folder_error(&mut summary, reason.clone());
        return summary;
    }
    let dir = &destination.dir;
    // A folder inside the workspace may still lead out of it through a link:
    // check the part that exists before creating anything.
    if !destination.outside && !really_inside(root, dir) {
        folder_error(&mut summary, format!("{} leads outside the workspace through a link", dir.display()));
        return summary;
    }
    if let Err(e) = std::fs::create_dir_all(dir) {
        folder_error(&mut summary, format!("cannot create {}: {e}", dir.display()));
        return summary;
    }
    let total = catalog.iter().count();
    for (i, skill) in catalog.iter().enumerate() {
        emit(&Event::Progress { agent: destination.agent.clone(), skill: skill.name.clone(), index: i + 1, total });
        let target = dir.join(&skill.name);
        if target.exists() && !target.join(brok_skills::MANAGED_MARKER).exists() {
            summary.skipped.push(Skipped {
                skill: skill.name.clone(),
                reason: "folder exists and was not created by brok".into(),
            });
            continue;
        }
        match skill.export_to(dir) {
            Ok(_) => summary.exported.push(skill.name.clone()),
            Err(e) => summary.errors.push(Failure { skill: Some(skill.name.clone()), error: format!("{e:#}") }),
        }
    }
    summary
}

/// Whether the deepest existing ancestor of `dir`, links resolved, is in `root`.
// Check-then-act: the folder is checked here and created and written later.
// A racing local process could swap a link in between; acceptable for a CLI
// run by the user in their own workspace.
fn really_inside(root: &Path, dir: &Path) -> bool {
    let Ok(root) = std::fs::canonicalize(root) else { return false };
    let mut existing = dir;
    while !existing.exists() {
        match existing.parent() {
            Some(parent) => existing = parent,
            None => return false,
        }
    }
    std::fs::canonicalize(existing).is_ok_and(|real| real.starts_with(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(pairs: &[(&str, &str)]) -> SkillsConfig {
        SkillsConfig { export: pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect() }
    }

    #[test]
    fn defaults_use_each_agent_known_folder() {
        let root = Path::new("/ws");
        let got = destinations(root, &config(&[]), &[], &[Agent::Claude, Agent::Agents], false, None).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].dir, root.join(".claude").join("skills"));
        assert_eq!(got[1].dir, root.join(".agents").join("skills"));
        assert!(got.iter().all(|d| !d.outside));
    }

    #[test]
    fn configured_folders_override_and_add_custom_agents() {
        let root = Path::new("/ws");
        let home = Path::new("/home/u");
        let cfg = config(&[("claude", "tools/claude-skills"), ("my-bot", "~/.my-bot/skills")]);
        let got = destinations(root, &cfg, &[], &[Agent::Claude], false, Some(home)).unwrap();
        assert_eq!(got[0].dir, root.join("tools/claude-skills"));
        assert_eq!(got[1].agent, "my-bot");
        assert_eq!(got[1].dir, home.join(".my-bot/skills"));
        assert!(got[1].outside);
        // Chosen explicitly: only that one.
        let got = destinations(root, &cfg, &["my-bot".into()], &[Agent::Claude], false, Some(home)).unwrap();
        assert_eq!(got.len(), 1);
        // --global ignores the map.
        let got = destinations(root, &cfg, &[], &[Agent::Claude], true, Some(home)).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].dir, home.join(".claude").join("skills"));
    }

    #[test]
    fn every_interface_gets_its_own_skills_folder() {
        let root = Path::new("/ws");
        let home = Path::new("/home/u");
        let ids: Vec<String> = ["claude", "codex", "opencode", "gemini"].map(String::from).to_vec();
        let local = destinations(root, &config(&[]), &ids, &[], false, Some(home)).unwrap();
        let dirs: Vec<_> = local.iter().map(|d| d.dir.clone()).collect();
        assert_eq!(dirs, [".claude", ".agents", ".opencode", ".gemini"].map(|d| root.join(d).join("skills")));
        let global = destinations(root, &config(&[]), &ids, &[], true, Some(home)).unwrap();
        let dirs: Vec<_> = global.iter().map(|d| d.dir.clone()).collect();
        assert_eq!(dirs, [".claude", ".agents", ".config/opencode", ".gemini"].map(|d| home.join(d).join("skills")));
    }

    #[test]
    fn the_brokspace_skill_alone_installs_idempotently_and_a_plan_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let catalog = Catalog::builtin().only(&["brokspace".to_owned()]).unwrap();
        assert_eq!(catalog.len(), 1);
        let ids: Vec<String> = ["claude", "opencode", "gemini", "codex"].map(String::from).to_vec();
        let targets = destinations(root, &config(&[]), &ids, &[], false, None).unwrap();
        let plan = plan(&targets, &["brokspace"]);
        assert_eq!(plan.destinations.len(), 4);
        assert!(std::fs::read_dir(root).unwrap().next().is_none(), "a plan writes nothing");
        for _ in 0..2 {
            let summaries = export(root, &catalog, &targets, |_| {});
            assert!(summaries.iter().all(|s| s.errors.is_empty() && s.skipped.is_empty()), "{summaries:?}");
        }
        for folder in [".claude", ".opencode", ".gemini", ".agents"] {
            let skill = root.join(folder).join("skills/brokspace");
            assert!(skill.join("SKILL.md").is_file(), "{folder}");
            assert!(skill.join("references").is_dir(), "{folder}");
        }
        assert!(Catalog::builtin().only(&["no-such-skill".to_owned()]).is_err());
    }

    #[test]
    fn bad_ids_and_folders_are_refused() {
        let root = Path::new("/ws");
        assert!(destinations(root, &config(&[]), &["nope".into()], &[], false, None).is_err());
        assert!(destinations(root, &config(&[("Bad Id", "x")]), &[], &[], false, None).is_err());
        assert!(destinations(root, &config(&[("x", "../escape")]), &[], &[], false, None).is_err());
        assert!(destinations(root, &config(&[("x", "a/../../b")]), &[], &[], false, None).is_err());
        assert!(destinations(root, &config(&[("x", " ")]), &[], &[], false, None).is_err());
    }

    #[test]
    fn export_streams_progress_then_one_summary_per_agent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let catalog = Catalog::builtin();
        let total = catalog.iter().count();
        let first = catalog.iter().next().unwrap().name.clone();
        // A hand-written folder with a Quick Skill's name is left alone.
        let shared = root.join(".agents").join("skills");
        std::fs::create_dir_all(shared.join(&first)).unwrap();
        std::fs::write(shared.join(&first).join("SKILL.md"), "mine").unwrap();
        let dests = destinations(&root, &config(&[]), &["agents".into(), "cursor".into()], &[], false, None).unwrap();
        let mut events = Vec::new();
        let summaries = export(&root, &catalog, &dests, |e| events.push(e.clone()));

        let progress: Vec<_> = events.iter().filter(|e| matches!(e, Event::Progress { .. })).collect();
        assert_eq!(progress.len(), total, "a shared folder is written once");
        assert!(matches!(progress[0], Event::Progress { index: 1, .. }));
        assert!(matches!(events.last(), Some(Event::Summary(s)) if s.agent == "cursor"));
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].dir, ".agents/skills");
        assert_eq!(summaries[0].shared_with, vec!["cursor".to_owned()]);
        assert_eq!(summaries[1].shared_with, vec!["agents".to_owned()]);
        assert_eq!(summaries[0].skipped.len(), 1);
        assert_eq!(summaries[0].exported.len(), total - 1);
        assert_eq!(std::fs::read_to_string(shared.join(&first).join("SKILL.md")).unwrap(), "mine");
        let line = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(line["type"], "progress");
        assert_eq!(line["total"], total);
    }

    #[test]
    fn a_custom_agent_named_dir_still_needs_consent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let outside = dir.path().join("elsewhere").display().to_string();
        let dests =
            destinations(&root, &config(&[("dir", outside.as_str())]), &["dir".to_owned()], &[], false, None).unwrap();
        assert_eq!(dests[0].agent, "dir");
        assert!(dests[0].outside && !dests[0].user_chosen);
        assert!(dests[0].needs_consent(), "brok.yml chose it, so the user must agree");
        let flag = Destination { user_chosen: true, ..dests[0].clone() };
        assert!(!flag.needs_consent(), "--dir is the user's own choice");
    }

    #[test]
    fn blocked_and_linked_folders_get_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let outside = dir.path().canonicalize().unwrap().join("elsewhere");
        let catalog = Catalog::builtin();
        let blocked = Destination {
            agent: "bot".into(),
            dir: outside.clone(),
            outside: true,
            blocked: Some("not confirmed".into()),
            user_chosen: false,
        };
        let summaries = export(&root, &catalog, &[blocked], |_| {});
        assert_eq!(summaries[0].errors[0].skill, None);
        assert!(!outside.exists());

        #[cfg(unix)]
        {
            std::fs::create_dir_all(&outside).unwrap();
            std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
            let dests = destinations(&root, &config(&[("bot", "link/skills")]), &[], &[], false, None).unwrap();
            assert!(!dests[0].outside, "lexically inside");
            let summaries = export(&root, &catalog, &dests, |_| {});
            assert!(summaries[0].errors[0].error.contains("through a link"));
            assert!(summaries[0].exported.is_empty());
            assert!(!outside.join("skills").exists(), "nothing created through the link");
        }
    }
}
