//! Agent skills for Brokspace.
//!
//! A skill is a folder holding a `SKILL.md` (the Agent Skills format used by
//! Claude Code, Codex, Cursor, Copilot and others) plus optional reference
//! files. Brokspace resolves skills from three places, first match wins:
//!
//! 1. the workspace: `.brokspace/skills/<name>/`;
//! 2. installed shards that declare `"skills": [...]` in `shard.json`;
//! 3. the built-in catalog embedded in the binary (`skills/engineering`,
//!    `skills/productivity`).
//!
//! Skills reach coding agents through [`Skill::export_to`] (`brok skill
//! export`) and the local LLM through `brok skill run`.

mod skill;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use brok_core::Workspace;
use brok_core::fsutil::{path_without_links, refuse_link};
use brok_core::level::Choice;
use brok_core::workspace::{BROKSPACE_DIR, dunce_canonicalize};
use include_dir::{Dir, include_dir};

pub mod check;
pub mod import;
pub mod recommend;
pub use skill::{SKILL_FILE, Skill, SkillSource, is_valid_name};

/// Written next to a skill that `brok skill import` copied, saying where it came from.
pub const SOURCE_MARKER: &str = ".brokspace-source";

/// File dropped in exported skill folders so brok only ever replaces its
/// own, and never indexes them.
pub use brok_core::fsutil::MANAGED_MARKER;

/// Built-in buckets embedded in the binary (`in-progress/` is not shipped).
pub const BUCKETS: [&str; 2] = ["engineering", "productivity"];

static BUILTIN: Dir<'static> = include_dir!("$BROK_BUILTIN_SKILLS");

/// The skill holding the level policies (brokspace/brok#75).
pub const LEVEL_SKILL: &str = "level";

/// The policy of a level, as handed to a model: the rules of every level
/// followed by the level's own, from the `level` skill of `catalog` (a
/// workspace or shard may override it; a file the override lacks comes from
/// the built-in skill).
pub fn level_policy(catalog: &Catalog, choice: Choice) -> Result<String> {
    let builtin = Catalog::builtin();
    let file = |name: &str| -> Result<String> {
        for skill in [catalog.get(LEVEL_SKILL), builtin.get(LEVEL_SKILL)].into_iter().flatten() {
            if let Some((_, bytes)) = skill.files()?.into_iter().find(|(path, _)| path == name) {
                return Ok(String::from_utf8_lossy(&bytes).trim().to_owned());
            }
        }
        bail!("the {LEVEL_SKILL} skill has no {name}")
    };
    let level = choice.level();
    let mut text = format!(
        "# Level {}: {choice}\n\nThe developer chose how much autonomy you have. Follow the rules of every \
         level and the policy of this level for the whole request.\n\n{}\n\n{}",
        level.number(),
        file("rules.md")?,
        file(&format!("{level}.md"))?
    );
    if let Some(focus) = choice.focus() {
        text.push_str(&format!("\n\nThe focus is `{focus}`: look at the task through this domain first."));
    }
    Ok(text)
}

/// The resolved set of skills for a workspace.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    skills: BTreeMap<String, Skill>,
    shadowed: Vec<(String, SkillSource)>,
    errors: Vec<String>,
}

impl Catalog {
    /// Built-in skills only.
    pub fn builtin() -> Self {
        let mut catalog = Self::default();
        catalog.add_builtin();
        catalog
    }

    /// Workspace, shard and built-in skills, with that precedence.
    pub fn load(workspace: &Workspace) -> Self {
        let mut catalog = Self::default();
        catalog.add_dir(&workspace_skills_dir(workspace), &SkillSource::Workspace, Some(workspace.root()));
        match brok_shard::Registry::visible(workspace.paths(), workspace.config()) {
            Ok(shards) => {
                for shard in shards {
                    let source = SkillSource::Shard(shard.manifest.name.clone());
                    for dir in &shard.manifest.skills {
                        if shard.dir.join(dir).symlink_metadata().is_err() {
                            continue;
                        }
                        match path_without_links(&shard.dir, Path::new(dir)) {
                            Ok(dir) => catalog.add_dir(&dir, &source, None),
                            Err(e) => catalog.errors.push(e.to_string()),
                        }
                    }
                }
            }
            Err(e) => catalog.errors.push(format!("cannot list shards: {e:#}")),
        }
        catalog.add_builtin();
        catalog
    }

    /// Skills sorted by name.
    pub fn iter(&self) -> impl Iterator<Item = &Skill> {
        self.skills.values()
    }

    /// Number of skills.
    pub fn len(&self) -> usize {
        self.skills.len()
    }

    /// Whether the catalog is empty.
    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    /// Looks a skill up by name.
    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.get(name)
    }

    /// The catalog reduced to the skills named in `names` (all of them when
    /// `names` is empty). Fails on a name the catalog does not hold.
    pub fn only(&self, names: &[String]) -> Result<Self> {
        if names.is_empty() {
            return Ok(self.clone());
        }
        let mut skills = BTreeMap::new();
        for name in names {
            let skill = self.require(name)?;
            skills.insert(skill.name.clone(), skill.clone());
        }
        Ok(Self { skills, shadowed: Vec::new(), errors: Vec::new() })
    }

    /// Looks a skill up, with a "did you mean" hint on failure.
    pub fn require(&self, name: &str) -> Result<&Skill> {
        self.get(name).with_context(|| {
            let close: Vec<&str> = self
                .skills
                .keys()
                .filter(|k| k.contains(name) || name.contains(k.as_str()))
                .map(String::as_str)
                .collect();
            if close.is_empty() {
                format!("no skill named `{name}` (see `brok skill list`)")
            } else {
                format!("no skill named `{name}`; did you mean {}?", close.join(", "))
            }
        })
    }

    /// Skills hidden by a higher-precedence skill of the same name.
    pub fn shadowed(&self) -> &[(String, SkillSource)] {
        &self.shadowed
    }

    /// Skills that failed to load (bad frontmatter, unreadable files).
    pub fn errors(&self) -> &[String] {
        &self.errors
    }

    fn insert(&mut self, skill: Skill) {
        if self.skills.contains_key(&skill.name) {
            self.shadowed.push((skill.name, skill.source));
        } else {
            self.skills.insert(skill.name.clone(), skill);
        }
    }

    /// Adds the skills in `dir`. A skills folder or a skill that is a link is
    /// loaded only when `workspace` is given and the link stays inside it;
    /// shards (`None`) may not use links at all.
    fn add_dir(&mut self, dir: &Path, source: &SkillSource, workspace: Option<&Path>) {
        let allowed = |path: &Path| match refuse_link(path) {
            Err(_) if workspace.is_some_and(|root| link_stays_inside(root, path)) => Ok(()),
            result => result,
        };
        if let Err(e) = allowed(dir) {
            self.errors.push(e.to_string());
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        let mut folders: Vec<PathBuf> =
            entries.flatten().map(|e| e.path()).filter(|p| p.join(SKILL_FILE).is_file()).collect();
        folders.sort();
        for folder in folders {
            if let Err(e) = allowed(&folder) {
                self.errors.push(e.to_string());
                continue;
            }
            match Skill::load(&folder, source.clone()) {
                Ok(skill) => self.insert(skill),
                Err(e) => self.errors.push(format!("{e:#}")),
            }
        }
    }

    fn add_builtin(&mut self) {
        for bucket in BUCKETS {
            let Some(bucket_dir) = BUILTIN.get_dir(bucket) else { continue };
            for dir in bucket_dir.dirs() {
                let Some(text) = dir.get_file(dir.path().join(SKILL_FILE)).and_then(|f| f.contents_utf8()) else {
                    continue;
                };
                let folder = dir.path().file_name().and_then(|n| n.to_str()).unwrap_or_default();
                match Skill::parse(folder, text, SkillSource::Builtin, skill::Files::Embedded(dir)) {
                    Ok(mut skill) => {
                        skill.bucket = Some(bucket.to_owned());
                        self.insert(skill);
                    }
                    Err(e) => self.errors.push(format!("builtin {bucket}/{folder}: {e:#}")),
                }
            }
        }
    }
}

/// Whether the link at `path` leads to somewhere in the workspace that is not
/// the whole of it (nor `.brokspace/`, which a skill would then copy).
fn link_stays_inside(root: &Path, path: &Path) -> bool {
    let (Ok(root), Ok(target)) = (dunce_canonicalize(root), dunce_canonicalize(path)) else { return false };
    target.starts_with(&root) && !root.join(BROKSPACE_DIR).starts_with(&target)
}

/// Where workspace-specific skills live.
pub fn workspace_skills_dir(workspace: &Workspace) -> PathBuf {
    workspace.paths().brokspace.join("skills")
}

/// Creates a new skill folder `<parent>/<name>/` with a commented template.
pub fn scaffold(parent: &Path, name: &str, user_invoked: bool) -> Result<PathBuf> {
    if !is_valid_name(name) {
        bail!("`{name}` is not a valid skill name (lowercase letters, digits and dashes)");
    }
    let dir = parent.join(name);
    if dir.exists() {
        bail!("{} already exists", dir.display());
    }
    std::fs::create_dir_all(dir.join("agents"))?;
    let (invocation, description) = if user_invoked {
        ("disable-model-invocation: true\n", format!("One line telling a human what /{name} does."))
    } else {
        ("", format!("What {name} does. Use when the user asks for..., mentions..., or wants...."))
    };
    let title = name.split('-').map(capitalize).collect::<Vec<_>>().join(" ");
    let skill = format!(
        "---\nname: {name}\ndescription: \"{description}\"\n{invocation}---\n\n# {title}\n\n\
         One or two sentences: the outcome this skill produces and when it applies.\n\n\
         ## Steps\n\n\
         1. First concrete action (commands, files to read, questions to ask).\n\
         2. Next action.\n\
         3. How to know you are done.\n\n\
         ## Rules\n\n\
         - Keep instructions short and explicit; small local models follow them too.\n\
         - Put long reference material in a sibling file and link it, e.g. `[REFERENCE.md](REFERENCE.md)`.\n"
    );
    std::fs::write(dir.join(SKILL_FILE), skill)?;
    let mut openai =
        format!("interface:\n  display_name: \"{title}\"\n  short_description: \"Describe {name} in a few words\"\n");
    if user_invoked {
        openai.push_str("policy:\n  allow_implicit_invocation: false\n");
    }
    std::fs::write(dir.join("agents").join("openai.yaml"), openai)?;
    Ok(dir)
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map(|c| c.to_ascii_uppercase().to_string() + chars.as_str()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_catalog_is_valid() {
        let catalog = Catalog::builtin();
        assert!(catalog.errors().is_empty(), "{:#?}", catalog.errors());
        assert!(catalog.len() >= 10, "expected the built-in skills, got {}", catalog.len());
        for name in ["brok-context", "tdd", "code-review", "grill-me", "setup-brokspace"] {
            assert!(catalog.get(name).is_some(), "built-in `{name}` missing");
        }
        assert!(catalog.get("setup-brokspace").unwrap().user_invoked);
        assert!(!catalog.get("tdd").unwrap().user_invoked);
    }

    /// The skills a skill's body tells the agent to call
    /// (`Call the Skill tool with "<name>"`, in either case and possibly across
    /// a line break).
    fn called_skills(body: &str) -> Vec<String> {
        const CALL: &str = "call the Skill tool with \"";
        let text = body.split_whitespace().collect::<Vec<_>>().join(" ").replace("Call the Skill", "call the Skill");
        text.split(CALL).skip(1).filter_map(|rest| rest.split_once('"')).map(|(name, _)| name.to_owned()).collect()
    }

    #[test]
    fn work_is_a_user_invoked_flow_over_the_lifecycle_skills() {
        let catalog = Catalog::builtin();
        let work = catalog.get("work").expect("built-in `work` (brokspace/brok#77)");
        assert!(work.user_invoked, "/work is typed by the developer");
        assert_eq!(work.bucket.as_deref(), Some("engineering"));
        let calls = called_skills(&work.body);
        for name in ["level", "brok-context", "tdd", "diagnosing-bugs", "code-review"] {
            assert!(calls.iter().any(|c| c == name), "/work reuses `{name}`, calls {calls:?}");
        }
        for command in ["brok verify --json", "brok review --report"] {
            assert!(work.body.contains(command), "/work runs `{command}`");
        }
        let instructions = work.instructions_with_references().unwrap();
        assert!(instructions.contains("## Reference: report.md"), "brok skill run carries the report format");
    }

    #[test]
    fn work_numbers_acceptance_criteria_and_reports_each_as_met_or_not_met() {
        let catalog = Catalog::builtin();
        let work = catalog.get("work").expect("built-in `work`");
        let section = |from: &str, to: &str| {
            let rest = work.body.split_once(from).unwrap_or_else(|| panic!("`{from}` missing")).1;
            let part = rest.split_once(to).map_or(rest, |(part, _)| part);
            part.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let specify = section("## 3. Specify", "## 4. Plan");
        assert!(specify.contains("**acceptance criteria** as a numbered list"), "{specify}");
        let summarize = section("## 8. Summarize", "\n## ");
        for text in ["repeats every acceptance criterion", "`met` or `not met`", "evidence"] {
            assert!(summarize.contains(text), "step 8 lacks `{text}`: {summarize}");
        }
        let instructions = work.instructions_with_references().unwrap();
        let report = instructions.split_once("## Reference: report.md").expect("report format").1;
        // Compared word by word: a Windows checkout wraps lines with CRLF.
        let report = report.split_whitespace().collect::<Vec<_>>().join(" ");
        for text in ["## Acceptance criteria", "1. met:", "2. not met:", "none left out"] {
            assert!(report.contains(text), "report.md lacks `{text}`");
        }
    }

    #[test]
    fn built_in_skills_only_call_model_invoked_skills_that_exist() {
        let catalog = Catalog::builtin();
        let mut checked = 0;
        for skill in catalog.iter() {
            let name = &skill.name;
            for called in called_skills(&skill.body) {
                let target = catalog.get(&called).unwrap_or_else(|| panic!("`{name}` calls missing skill `{called}`"));
                assert!(!target.user_invoked, "`{name}` calls user-invoked `{called}`: tell the user to run it");
                checked += 1;
            }
        }
        assert!(checked >= 10, "expected skill calls in the built-ins, found {checked}");
    }

    #[test]
    fn every_level_has_a_policy_with_the_shared_rules() {
        use brok_core::level::{Focus, Level};
        let catalog = Catalog::builtin();
        assert!(!catalog.get(LEVEL_SKILL).unwrap().user_invoked);
        for level in Level::ALL {
            let policy = level_policy(&catalog, Choice::new(level, None)).unwrap();
            assert!(policy.contains(&format!("# Level: {level}")), "{policy}");
            assert!(policy.contains("Mandatory validation stays the same"), "{level}: the shared rules");
            assert!(policy.contains("never grants more permissions"), "{level}: the shared rules");
        }
        let security = Choice::new(Level::Copilot, Some(Focus::Security));
        assert!(level_policy(&catalog, security).unwrap().contains("The focus is `security`"));
    }

    #[test]
    fn a_workspace_can_rewrite_one_level_policy() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = brok_core::init::init_workspace(dir.path(), Default::default()).unwrap().workspace;
        let skill = scaffold(&workspace_skills_dir(&workspace), LEVEL_SKILL, false).unwrap();
        std::fs::write(skill.join("copilot.md"), "# Level: copilot\n\nOur team's copilot policy.").unwrap();
        let catalog = Catalog::load(&workspace);
        let copilot = Choice::new(brok_core::level::Level::Copilot, None);
        let policy = level_policy(&catalog, copilot).unwrap();
        assert!(policy.contains("Our team's copilot policy."));
        assert!(policy.contains("Mandatory validation stays the same"), "missing files come from the built-in");
    }

    #[test]
    fn workspace_skills_override_builtins() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = brok_core::init::init_workspace(dir.path(), Default::default()).unwrap().workspace;
        let skills = workspace_skills_dir(&workspace);
        let tdd = scaffold(&skills, "tdd", false).unwrap();
        assert!(tdd.join("agents/openai.yaml").is_file());
        scaffold(&skills, "deploy", true).unwrap();
        std::fs::create_dir_all(skills.join("broken")).unwrap();
        std::fs::write(skills.join("broken/SKILL.md"), "nope").unwrap();

        let catalog = Catalog::load(&workspace);
        assert_eq!(catalog.require("tdd").unwrap().source, SkillSource::Workspace);
        assert!(catalog.require("deploy").unwrap().user_invoked);
        assert!(catalog.shadowed().iter().any(|(name, source)| name == "tdd" && *source == SkillSource::Builtin));
        assert_eq!(catalog.errors().len(), 1);
        assert!(catalog.require("deplo").unwrap_err().to_string().contains("deploy"));
        assert!(scaffold(&skills, "tdd", false).is_err());
        assert!(scaffold(&skills, "Bad_Name", false).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn links_in_skills_never_reach_an_export_or_a_model() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("private.md"), "not part of any skill").unwrap();
        let elsewhere = scaffold(&outside, "elsewhere", false).unwrap();
        let workspace = brok_core::init::init_workspace(&root, Default::default()).unwrap().workspace;
        let skills = workspace_skills_dir(&workspace);

        // A file and a folder linked inside a skill.
        let with_file = scaffold(&skills, "with-file", false).unwrap();
        symlink(outside.join("private.md"), with_file.join("private.md")).unwrap();
        let with_folder = scaffold(&skills, "with-folder", false).unwrap();
        symlink(&outside, with_folder.join("refs")).unwrap();
        // A SKILL.md and a whole skill from outside the workspace.
        std::fs::create_dir_all(skills.join("borrowed")).unwrap();
        std::fs::write(outside.join("borrowed.md"), "---\nname: borrowed\ndescription: x\n---\n").unwrap();
        symlink(outside.join("borrowed.md"), skills.join("borrowed").join(SKILL_FILE)).unwrap();
        symlink(&elsewhere, skills.join("elsewhere")).unwrap();
        // The whole workspace as a skill.
        std::fs::write(root.join(SKILL_FILE), "---\nname: everything\ndescription: x\n---\n").unwrap();
        symlink("../..", skills.join("everything")).unwrap();
        // A skill the project keeps in another of its folders stays usable.
        let shared = scaffold(&root.join("team-skills"), "shared", false).unwrap();
        symlink(&shared, skills.join("shared")).unwrap();

        let catalog = Catalog::load(&workspace);
        for refused in ["borrowed", "elsewhere", "everything"] {
            assert!(catalog.get(refused).is_none(), "{refused}");
        }
        assert_eq!(catalog.errors().len(), 3, "{:?}", catalog.errors());
        assert!(catalog.errors().iter().all(|e| e.contains("link")), "{:?}", catalog.errors());
        assert!(catalog.get("shared").unwrap().files().is_ok());
        let target = dir.path().join("export");
        for name in ["with-file", "with-folder"] {
            let skill = catalog.require(name).unwrap();
            assert!(skill.instructions_with_references().is_err(), "{name}");
            let error = format!("{:#}", skill.export_to(&target).unwrap_err());
            assert!(error.contains("link"), "{error}");
            assert!(!target.join(name).exists(), "{name}: nothing is written");
        }

        // The skills folder itself: followed inside the workspace only.
        std::fs::remove_dir_all(&skills).unwrap();
        symlink(&outside, &skills).unwrap();
        let catalog = Catalog::load(&workspace);
        assert!(catalog.get("elsewhere").is_none());
        assert_eq!(catalog.errors().len(), 1, "{:?}", catalog.errors());
        std::fs::remove_file(&skills).unwrap();
        symlink(root.join("team-skills"), &skills).unwrap();
        assert!(Catalog::load(&workspace).get("shared").is_some());
    }

    #[test]
    #[cfg(unix)]
    fn links_in_an_installed_shard_are_not_followed() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let workspace = brok_core::init::init_workspace(dir.path(), Default::default()).unwrap().workspace;
        // As a repository could ship it, or an older brok left it: even a link
        // into the workspace is not followed in a shard.
        scaffold(&dir.path().join("team-skills"), "shared", false).unwrap();
        let shard = workspace.paths().shards.join("acme-skills");
        std::fs::create_dir_all(shard.join("nested")).unwrap();
        std::fs::write(
            shard.join("shard.json"),
            r#"{ "name": "acme-skills", "version": "1.0.0", "skills": ["skills", "nested/more", "mine"] }"#,
        )
        .unwrap();
        symlink(dir.path().join("team-skills"), shard.join("skills")).unwrap();
        std::fs::remove_dir_all(shard.join("nested")).unwrap();
        scaffold(&dir.path().join("other/more"), "deeper", false).unwrap();
        symlink(dir.path().join("other"), shard.join("nested")).unwrap();
        std::fs::create_dir_all(shard.join("mine")).unwrap();
        symlink(dir.path().join("team-skills/shared"), shard.join("mine/shared")).unwrap();

        let catalog = Catalog::load(&workspace);
        assert!(catalog.get("shared").is_none() && catalog.get("deeper").is_none());
        assert_eq!(catalog.errors().len(), 3, "{:?}", catalog.errors());
    }
}
