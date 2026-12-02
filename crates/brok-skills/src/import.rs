//! Finding skills in a folder (a checkout of a repository) and copying chosen ones into a workspace.
//!
//! Imported instructions steer an agent, so this only reads and copies files: it never runs anything
//! it finds, never follows a link out of the folder, and never replaces a skill unless told to.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::skill::{Skill, SkillSource};
use crate::{MANAGED_MARKER, SKILL_FILE, SOURCE_MARKER};

/// Deepest folder searched below the root.
const MAX_DEPTH: usize = 6;
/// Largest skill: files and bytes.
const MAX_FILES: usize = 200;
const MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Folders never searched.
const SKIPPED_DIRS: [&str; 5] = [".git", "node_modules", "target", "dist", "build"];

/// A valid skill found in a folder.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub name: String,
    pub description: String,
    pub user_invoked: bool,
    /// The skill folder.
    pub dir: PathBuf,
    /// The folder relative to the scanned root, with `/`.
    pub location: String,
    pub files: usize,
    pub bytes: u64,
}

/// What a scan found.
#[derive(Debug, Default)]
pub struct Scan {
    pub candidates: Vec<Candidate>,
    /// Folders with a `SKILL.md` that cannot be imported, and why.
    pub rejected: Vec<(String, String)>,
    /// Names found more than once (the first is kept).
    pub duplicates: Vec<String>,
    /// The repository is a skill shard: `brok shard install` keeps it up to date.
    pub is_shard: bool,
}

/// Searches `root` for skill folders.
pub fn scan(root: &Path) -> Result<Scan> {
    ensure!(root.is_dir(), "{} is not a folder", root.display());
    let mut scan = Scan { is_shard: is_skill_shard(root), ..Scan::default() };
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .follow_links(false)
        .max_depth(Some(MAX_DEPTH))
        .filter_entry(|e| !SKIPPED_DIRS.contains(&e.file_name().to_string_lossy().as_ref()))
        .sort_by_file_name(Ord::cmp)
        .build();
    for entry in walker.filter_map(Result::ok) {
        if entry.file_name() != SKILL_FILE || !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Some(dir) = entry.path().parent() else { continue };
        let location = dir.strip_prefix(root).unwrap_or(dir).to_string_lossy().replace('\\', "/");
        match inspect(dir, &location) {
            Ok(candidate) if scan.candidates.iter().any(|c| c.name == candidate.name) => {
                scan.duplicates.push(candidate.name);
            }
            Ok(candidate) => scan.candidates.push(candidate),
            Err(e) => scan.rejected.push((location, format!("{e:#}"))),
        }
    }
    Ok(scan)
}

fn is_skill_shard(root: &Path) -> bool {
    std::fs::read_to_string(root.join("shard.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .is_some_and(|manifest| manifest.get("skills").is_some())
}

/// Validates a skill folder the way `brok` loads one, and measures it.
fn inspect(dir: &Path, location: &str) -> Result<Candidate> {
    let skill = Skill::load(dir, SkillSource::Workspace)?;
    let (mut files, mut bytes) = (0usize, 0u64);
    measure(dir, &mut files, &mut bytes)?;
    ensure!(files <= MAX_FILES, "{files} files (the limit is {MAX_FILES})");
    ensure!(bytes <= MAX_BYTES, "{bytes} bytes (the limit is {MAX_BYTES})");
    Ok(Candidate {
        name: skill.name,
        description: skill.description,
        user_invoked: skill.user_invoked,
        dir: dir.to_path_buf(),
        location: if location.is_empty() { ".".into() } else { location.to_owned() },
        files,
        bytes,
    })
}

fn measure(dir: &Path, files: &mut usize, bytes: &mut u64) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        ensure!(
            !kind.is_symlink(),
            "contains a link ({}): links are never followed",
            entry.file_name().to_string_lossy()
        );
        if kind.is_dir() {
            measure(&entry.path(), files, bytes)?;
        } else {
            *files += 1;
            *bytes += entry.metadata()?.len();
            ensure!(*files <= MAX_FILES && *bytes <= MAX_BYTES, "too large to import");
        }
    }
    Ok(())
}

/// Copies `candidate` into `<skills_dir>/<name>/` and records where it came from.
/// An existing skill of that name is an error unless `replace`.
pub fn import(candidate: &Candidate, skills_dir: &Path, source: &str, replace: bool) -> Result<PathBuf> {
    let target = skills_dir.join(&candidate.name);
    if target.exists() {
        ensure!(replace, "{} already exists (use --force to replace it)", target.display());
        std::fs::remove_dir_all(&target).with_context(|| format!("replacing {}", target.display()))?;
    }
    // Copied beside the target and moved in, so a failure leaves nothing half written.
    let staging = skills_dir.join(format!(".{}.importing", candidate.name));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    let result = copy_tree(&candidate.dir, &staging).and_then(|()| {
        std::fs::write(staging.join(SOURCE_MARKER), format!("Imported by `brok skill import` from {source}.\n"))?;
        std::fs::rename(&staging, &target).with_context(|| format!("writing {}", target.display()))
    });
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result?;
    Ok(target)
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == MANAGED_MARKER || name == SOURCE_MARKER {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            bail!("{} is a link", entry.path().display());
        }
        if kind.is_dir() {
            copy_tree(&entry.path(), &to.join(&name))?;
        } else {
            std::fs::copy(entry.path(), to.join(&name))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(root: &Path, location: &str, name: &str) {
        let dir = root.join(location);
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        std::fs::write(
            dir.join(SKILL_FILE),
            format!("---\nname: {name}\ndescription: Does {name}.\n---\n\nBody of {name}.\n"),
        )
        .unwrap();
        std::fs::write(dir.join("agents/openai.yaml"), "interface: {}\n").unwrap();
    }

    #[test]
    fn finds_skills_where_repositories_keep_them_and_says_why_it_skips_others() {
        let root = tempfile::tempdir().unwrap();
        skill(root.path(), "skills/alpha", "alpha");
        skill(root.path(), ".claude/skills/beta", "beta");
        skill(root.path(), ".agents/skills/alpha", "alpha");
        skill(root.path(), "node_modules/x/gamma", "gamma");
        skill(root.path(), "skills/wrong", "other-name");
        let found = scan(root.path()).unwrap();
        let names: Vec<_> = found.candidates.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["alpha", "beta"], "{names:?}");
        assert_eq!(found.duplicates, ["alpha"]);
        assert_eq!(found.rejected.len(), 1);
        assert!(found.rejected[0].1.contains("must match its folder"), "{:?}", found.rejected);
        assert!(!found.is_shard);
        let alpha = found.candidates.iter().find(|c| c.name == "alpha").unwrap();
        assert_eq!((alpha.files, alpha.location.as_str()), (2, ".agents/skills/alpha"));
    }

    #[test]
    fn a_skill_shard_is_recognized() {
        let root = tempfile::tempdir().unwrap();
        skill(root.path(), "skills/alpha", "alpha");
        std::fs::write(root.path().join("shard.json"), r#"{"name":"x","skills":["skills"]}"#).unwrap();
        assert!(scan(root.path()).unwrap().is_shard);
    }

    #[test]
    fn imports_copies_never_overwrites_and_records_the_source() {
        let root = tempfile::tempdir().unwrap();
        skill(root.path(), "skills/alpha", "alpha");
        let found = scan(root.path()).unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let skills = workspace.path().join("skills");
        std::fs::create_dir_all(&skills).unwrap();

        let target = import(&found.candidates[0], &skills, "https://example.com/r.git", false).unwrap();
        assert!(target.join("agents/openai.yaml").is_file());
        let mark = std::fs::read_to_string(target.join(SOURCE_MARKER)).unwrap();
        assert!(mark.contains("https://example.com/r.git"));
        // The marker is not part of the skill.
        let loaded = Skill::load(&target, SkillSource::Workspace).unwrap();
        assert!(loaded.files().unwrap().iter().all(|(p, _)| p != SOURCE_MARKER));

        std::fs::write(target.join("local-edit.md"), "mine").unwrap();
        let error = import(&found.candidates[0], &skills, "x", false).unwrap_err().to_string();
        assert!(error.contains("--force"), "{error}");
        assert!(target.join("local-edit.md").is_file(), "an existing skill is left alone");
        import(&found.candidates[0], &skills, "x", true).unwrap();
        assert!(!target.join("local-edit.md").exists());
        assert!(
            std::fs::read_dir(&skills).unwrap().all(|e| !e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".importing"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_leaving_the_skill_makes_it_unimportable() {
        let root = tempfile::tempdir().unwrap();
        skill(root.path(), "skills/alpha", "alpha");
        std::os::unix::fs::symlink("/etc/passwd", root.path().join("skills/alpha/passwd")).unwrap();
        let found = scan(root.path()).unwrap();
        assert!(found.candidates.is_empty());
        assert!(found.rejected[0].1.contains("link"), "{:?}", found.rejected);
    }

    #[test]
    fn a_huge_skill_is_refused() {
        let root = tempfile::tempdir().unwrap();
        skill(root.path(), "skills/alpha", "alpha");
        std::fs::write(root.path().join("skills/alpha/big.bin"), vec![0u8; (MAX_BYTES + 1) as usize]).unwrap();
        assert!(scan(root.path()).unwrap().candidates.is_empty());
    }
}
