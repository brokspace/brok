//! Which skills and shards fit a workspace (brokspace/brok#423).
//!
//! Fixed rules over what is already on this machine: the names of the files in
//! the workspace, its `brok.yml` and the installed shards. No source file of
//! the project is opened (ignore files are, to leave out what they name),
//! nothing is run, nothing is installed or enabled and no network is used, so
//! the same workspace always gets the same answer.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use brok_core::Workspace;
use brok_core::members::RelationKind;
use serde::Serialize;

use crate::{Catalog, SKILL_FILE};

/// Most files and folders looked at, and how deep.
const MAX_ENTRIES: usize = 50_000;
const MAX_DEPTH: usize = 8;

/// Folders that hold dependencies, build output, test data or the copies brok
/// and coding agents keep, none of which describes the project.
const SKIPPED_DIRS: [&str; 15] = [
    ".git",
    ".brokspace",
    ".claude",
    ".agents",
    ".cursor",
    "node_modules",
    "target",
    "dist",
    "build",
    "vendor",
    "venv",
    ".venv",
    "__pycache__",
    "fixtures",
    "testdata",
];

const LANGUAGES: [(&str, &[&str]); 13] = [
    ("C", &["c", "h"]),
    ("C#", &["cs"]),
    ("C++", &["cc", "cpp", "cxx", "hpp"]),
    ("Go", &["go"]),
    ("Java", &["java"]),
    ("JavaScript", &["js", "jsx", "mjs", "cjs"]),
    ("Kotlin", &["kt", "kts"]),
    ("PHP", &["php"]),
    ("Python", &["py"]),
    ("Ruby", &["rb"]),
    ("Rust", &["rs"]),
    ("Swift", &["swift"]),
    ("TypeScript", &["ts", "tsx", "mts", "cts"]),
];

/// The language of a file, by its extension, named as `brok recommend` names it (`Rust`, `TypeScript`, ...).
pub fn language_of(path: &str) -> Option<&'static str> {
    let name = path.rsplit('/').next()?.to_ascii_lowercase();
    let (_, extension) = name.rsplit_once('.')?;
    LANGUAGES.iter().find(|(_, extensions)| extensions.contains(&extension)).map(|(language, _)| *language)
}

/// The shards brok can suggest, with the repository each installs from.
const BROK_AGENT: (&str, &str) = (brok_shard::SYSTEM_AGENT, "https://github.com/brokspace/brok-agent");
const BROK_DOCK: (&str, &str) = ("brok-dock", "https://github.com/brokspace/brok-dock");
const BROK_API_WATCH: (&str, &str) = ("brok-api-watch", "https://github.com/brokspace/brok-api-watch");

/// What a recommendation is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A shard that is not installed.
    Shard,
    /// A Quick Skill of the catalog.
    Skill,
}

/// One suggestion.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recommendation {
    /// Shard or skill.
    pub kind: Kind,
    /// Its name.
    pub name: String,
    /// What in this workspace makes it fit.
    pub reason: String,
    /// The command that installs the shard, or shows the skill. Never run by brok.
    pub next: String,
    /// For a skill: whether only a person can invoke it (`/name`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_invoked: Option<bool>,
}

/// A language of the workspace and how many files are written in it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Language {
    /// Its name.
    pub name: &'static str,
    /// Source files.
    pub files: usize,
}

/// The suggestions for a workspace.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recommendations {
    /// Most files first.
    pub languages: Vec<Language>,
    /// Shards, then skills.
    pub recommendations: Vec<Recommendation>,
    /// Whether the workspace was too large to look at all of it.
    pub truncated: bool,
}

/// What the file names say. Paths are relative to the root, with `/`; the
/// first in name order is kept.
#[derive(Default)]
struct Seen {
    languages: BTreeMap<&'static str, usize>,
    test_file: Option<String>,
    test_setup: Option<String>,
    containers: Option<String>,
    shard_manifest: Option<String>,
    skill_file: Option<String>,
    truncated: bool,
}

impl Seen {
    fn file(&mut self, path: &str) {
        let (folders, name) = path.rsplit_once('/').unwrap_or(("", path));
        let lower = name.to_ascii_lowercase();
        let (stem, extension) = lower.rsplit_once('.').unwrap_or((&lower, ""));
        let keep = |slot: &mut Option<String>| {
            slot.get_or_insert_with(|| path.to_owned());
        };
        if let Some((language, _)) = LANGUAGES.iter().find(|(_, extensions)| extensions.contains(&extension)) {
            *self.languages.entry(language).or_default() += 1;
            let in_tests = folders.split('/').any(|f| matches!(f, "test" | "tests" | "__tests__" | "spec"));
            let named_test = stem.ends_with("_test")
                || stem.ends_with(".test")
                || stem.ends_with(".spec")
                || stem.ends_with("_spec")
                || (extension == "py" && stem.starts_with("test_"))
                || (matches!(extension, "java" | "kt" | "cs") && (name.contains("Test.") || name.contains("Tests.")));
            if in_tests || named_test {
                keep(&mut self.test_file);
            }
        }
        if matches!(stem, "jest.config" | "vitest.config" | "playwright.config" | "cypress.config")
            || matches!(lower.as_str(), "pytest.ini" | "conftest.py" | ".rspec" | "phpunit.xml")
        {
            keep(&mut self.test_setup);
        }
        let compose = matches!(extension, "yml" | "yaml")
            && (stem == "compose" || stem == "docker-compose" || stem.starts_with("docker-compose."));
        // A Dockerfile alone says how an image is built, not what runs beside the project.
        if compose {
            keep(&mut self.containers);
        }
        if name == brok_sdk::manifest::MANIFEST_FILE {
            keep(&mut self.shard_manifest);
        }
        if name == SKILL_FILE {
            keep(&mut self.skill_file);
        }
    }
}

fn look(root: &Path) -> Seen {
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .follow_links(false)
        // Only what the project itself says, not the settings of this machine.
        .require_git(false)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .max_depth(Some(MAX_DEPTH))
        .filter_entry(|e| {
            e.depth() == 0
                || !e.file_type().is_some_and(|t| t.is_dir())
                || !SKIPPED_DIRS.contains(&e.file_name().to_string_lossy().as_ref())
        })
        .sort_by_file_name(Ord::cmp)
        .build();
    let mut seen = Seen::default();
    for (count, entry) in walker.filter_map(Result::ok).enumerate() {
        if count >= MAX_ENTRIES {
            seen.truncated = true;
            break;
        }
        if entry.file_type().is_some_and(|t| t.is_file())
            && let Ok(path) = entry.path().strip_prefix(root)
        {
            seen.file(&path.to_string_lossy().replace('\\', "/"));
        }
    }
    seen
}

/// The skills and shards that fit `workspace`. `catalog` is the skills
/// available there: a rule about a skill it does not have says nothing.
pub fn recommend(workspace: &Workspace, catalog: &Catalog) -> Result<Recommendations> {
    let root = workspace.root();
    let config = workspace.config();
    let seen = look(root);
    let installed: Vec<String> =
        brok_shard::Registry::new(workspace.paths()).list()?.into_iter().map(|s| s.manifest.name).collect();

    let mut out = Vec::new();
    let mut shard = |(name, url): (&str, &str), reason: String| {
        if !installed.iter().any(|i| i == name) {
            out.push(Recommendation {
                kind: Kind::Shard,
                name: name.to_owned(),
                reason,
                next: format!("brok shard install {url}"),
                user_invoked: None,
            });
        }
    };
    shard(
        BROK_AGENT,
        "the system agent is not installed: it tracks changes, reviews them and answers `brok ask`".into(),
    );
    if let Some(path) = &seen.containers {
        shard(
            BROK_DOCK,
            format!("{path} is here: its skills map and start local infrastructure (they need `dock` on your PATH)"),
        );
    }
    if let Some(relation) = config.workspace.relationships.iter().find(|r| r.kind == RelationKind::ConsumesApi) {
        shard(
            BROK_API_WATCH,
            format!(
                "member `{}` consumes the API of `{}`: it warns which members an API change may affect",
                relation.from, relation.to
            ),
        );
    }

    let mut skill = |name: &str, reason: String| {
        if let Some(found) = catalog.get(name) {
            out.push(Recommendation {
                kind: Kind::Skill,
                name: found.name.clone(),
                reason,
                next: format!("brok skill show {}", found.name),
                user_invoked: Some(found.user_invoked),
            });
        }
    };
    let mut languages: Vec<Language> = seen.languages.iter().map(|(&name, &files)| Language { name, files }).collect();
    languages.sort_by(|a, b| b.files.cmp(&a.files).then(a.name.cmp(b.name)));
    let exists = |path: &str| root.join(path).exists();

    if !exists("docs/agents/issue-tracker.md") {
        skill("setup-brokspace", "docs/agents/issue-tracker.md is missing: the engineering skills read it".into());
    }
    if let Some(main) = languages.first() {
        let files: usize = languages.iter().map(|l| l.files).sum();
        skill("brok-context", format!("{files} source file(s), mostly {}: agents search them by meaning", main.name));
    }
    if let Some(path) = seen.test_setup.as_ref().or(seen.test_file.as_ref()) {
        skill("tdd", format!("the project has tests ({path}): build and fix test first"));
    }
    if !config.validation.is_empty() {
        skill("work", "brok.yml has validation profiles: `/work` ends each task with `brok verify`".into());
    }
    if root.ancestors().any(|dir| dir.join(".git").exists()) {
        skill("code-review", "this is a git repository: review a change before you commit it".into());
        skill("commit-message", "this is a git repository: write Conventional Commits messages".into());
    }
    if exists(".github") {
        skill("pr", ".github/ is here: describe pull requests with their evidence and risk".into());
    }
    if exists(".github/ISSUE_TEMPLATE") {
        skill("triage", ".github/ISSUE_TEMPLATE/ is here: move incoming issues to agent-ready briefs".into());
    }
    if let Some(path) = ["GLOSSARY.md", "docs/adr"].into_iter().find(|path| exists(path)) {
        skill("domain-modeling", format!("{path} is here: keep terms and decisions up to date"));
    }
    if let Some(path) = &seen.shard_manifest {
        skill("write-shard", format!("{path} is a shard manifest"));
    }
    if let Some(path) = &seen.skill_file {
        skill("write-skill", format!("{path} is a skill of this project"));
    }

    Ok(Recommendations { languages, recommendations: out, truncated: seen.truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(files: &[&str], config: &str) -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        for file in files {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        std::fs::create_dir_all(dir.path().join(".brokspace")).unwrap();
        std::fs::write(dir.path().join(".brokspace/brok.yml"), config).unwrap();
        let workspace = Workspace::discover(dir.path()).unwrap();
        (dir, workspace)
    }

    fn names(found: &Recommendations, kind: Kind) -> Vec<&str> {
        found.recommendations.iter().filter(|r| r.kind == kind).map(|r| r.name.as_str()).collect()
    }

    fn reason<'a>(found: &'a Recommendations, name: &str) -> &'a str {
        &found.recommendations.iter().find(|r| r.name == name).unwrap().reason
    }

    #[test]
    fn an_empty_workspace_gets_only_the_basics() {
        let (_dir, workspace) = workspace(&[], "version: 1\n");
        let found = recommend(&workspace, &Catalog::builtin()).unwrap();
        assert!(found.languages.is_empty() && !found.truncated);
        assert_eq!(names(&found, Kind::Shard), ["brok-agent"]);
        assert_eq!(names(&found, Kind::Skill), ["setup-brokspace"]);
    }

    #[test]
    fn a_project_is_explained_entry_by_entry_and_always_the_same_way() {
        let config = "version: 1\nvalidation:\n  profiles:\n    default:\n      steps:\n        - name: test\n          \
                      command: cargo\nworkspace:\n  members:\n    api:\n      path: ../api\n    web:\n      path: \
                      ../web\n  relationships:\n    - from: web\n      kind: consumes_api\n      to: api\n";
        let (dir, workspace) = workspace(
            &[
                "src/lib.rs",
                "src/main.rs",
                "tests/cli.rs",
                "scripts/tool.py",
                "docker-compose.yml",
                "GLOSSARY.md",
                "my-shard/shard.json",
                "skills/notes/SKILL.md",
                ".git/HEAD",
                ".github/ISSUE_TEMPLATE/bug.md",
            ],
            config,
        );
        let found = recommend(&workspace, &Catalog::builtin()).unwrap();
        assert_eq!(found.languages, [Language { name: "Rust", files: 3 }, Language { name: "Python", files: 1 }]);
        assert_eq!(names(&found, Kind::Shard), ["brok-agent", "brok-dock", "brok-api-watch"]);
        assert_eq!(
            names(&found, Kind::Skill),
            [
                "setup-brokspace",
                "brok-context",
                "tdd",
                "work",
                "code-review",
                "commit-message",
                "pr",
                "triage",
                "domain-modeling",
                "write-shard",
                "write-skill",
            ]
        );
        assert!(reason(&found, "tdd").contains("tests/cli.rs"));
        assert!(reason(&found, "brok-dock").starts_with("docker-compose.yml"));
        assert!(reason(&found, "brok-api-watch").contains("`web` consumes the API of `api`"));
        assert!(reason(&found, "write-skill").starts_with("skills/notes/SKILL.md"));
        assert!(found.recommendations.iter().all(|r| !r.reason.is_empty() && r.next.starts_with("brok ")));
        assert_eq!(recommend(&workspace, &Catalog::builtin()).unwrap(), found, "stable");
        // Nothing was installed.
        assert!(brok_shard::Registry::new(workspace.paths()).list().unwrap().is_empty());
        assert!(!dir.path().join(".claude").exists() && !dir.path().join(".brokspace/skills").exists());
    }

    #[test]
    fn dependencies_ignored_files_and_agent_folders_say_nothing() {
        let (dir, workspace) = workspace(
            &[
                "node_modules/x/index.test.js",
                "target/debug/build.rs",
                "out/compose.yaml",
                "Dockerfile",
                "tests/fixtures/shard.json",
                ".claude/skills/tdd/SKILL.md",
                ".agents/skills/tdd/SKILL.md",
            ],
            "version: 1\n",
        );
        std::fs::write(dir.path().join(".gitignore"), "out/\n").unwrap();
        let found = recommend(&workspace, &Catalog::builtin()).unwrap();
        assert!(found.languages.is_empty(), "{found:?}");
        assert_eq!(names(&found, Kind::Shard), ["brok-agent"]);
        assert_eq!(names(&found, Kind::Skill), ["setup-brokspace"]);
    }

    #[test]
    fn tests_are_recognized_by_their_names() {
        for file in ["pkg/a_test.go", "src/a.test.ts", "app/test_a.py", "src/FooTest.java", "spec/a_spec.rb"] {
            let mut seen = Seen::default();
            seen.file(file);
            assert_eq!(seen.test_file.as_deref(), Some(file), "{file}");
        }
        for file in ["src/latest.py", "src/contest.go", "src/Contest.java", "docs/tests/plan.md"] {
            let mut seen = Seen::default();
            seen.file(file);
            assert_eq!(seen.test_file, None, "{file}");
        }
    }
}
