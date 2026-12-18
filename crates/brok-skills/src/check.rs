//! Static checks of a shard or a skill folder (brokspace/brok#417), run at the
//! end of `brok shard new` and `brok skill import`.
//!
//! The folder may hold anything a stranger wrote, so these checks only read:
//! nothing is run, no link is followed and no path that leaves the folder is
//! looked at.

use std::collections::BTreeSet;
use std::path::Path;

use brok_sdk::manifest::MANIFEST_FILE;
use serde::Serialize;

use crate::SKILL_FILE;
use crate::skill::{Files, Skill, SkillSource};

/// The description `brok-shard-template` ships, which describes the template.
const TEMPLATE_DESCRIPTION: &str = "Reports TODO, FIXME and HACK markers found in changed files";

/// Largest `SKILL.md` and `shard.json` read.
const MAX_SKILL_BYTES: u64 = 2 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
/// Most references of one skill looked at.
const MAX_REFERENCES: usize = 200;
/// Longest link target read, which bounds the time a hostile line can take.
const MAX_TARGET: usize = 512;
/// Most problems named in one check.
const MAX_NAMED: usize = 10;
/// Longest skill description, in characters. The same limit as the
/// `brokspace-skills` ruleset of brok-shard-check: the longest built-in
/// description is about 310 characters (brokspace/brok#90).
pub const MAX_DESCRIPTION_CHARS: usize = 400;

/// One thing that was looked at.
#[derive(Debug, Clone, Serialize)]
pub struct Check {
    /// `manifest`, `description`, `skills`, `frontmatter` or `references`.
    pub id: &'static str,
    /// Whether it passed.
    pub ok: bool,
    /// What was found.
    pub detail: String,
    /// What to do about a failure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
}

impl Check {
    fn pass(id: &'static str, detail: impl Into<String>) -> Self {
        Self { id, ok: true, detail: detail.into(), next_step: None }
    }

    fn fail(id: &'static str, detail: impl Into<String>, next_step: impl Into<String>) -> Self {
        Self { id, ok: false, detail: detail.into(), next_step: Some(next_step.into()) }
    }
}

/// The result of the checks of one folder.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// Whether every check passed.
    pub ok: bool,
    /// The checks, in the order they ran.
    pub checks: Vec<Check>,
}

impl From<Vec<Check>> for Report {
    fn from(checks: Vec<Check>) -> Self {
        Self { ok: checks.iter().all(|c| c.ok), checks }
    }
}

/// The description `brok shard new --skills-only` writes when given none.
pub fn default_skill_shard_description(name: &str) -> String {
    format!("Agent skills from {name}")
}

/// Why `description` does not say what the shard `name` does, if it does not.
/// `template` is the description of the template the shard was copied from.
pub fn description_problem(description: &str, name: &str, template: Option<&str>) -> Option<&'static str> {
    let normal =
        |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ").trim_end_matches('.').to_lowercase();
    let found = normal(description);
    if found.is_empty() {
        return Some("the description is empty");
    }
    let defaults = [Some(default_skill_shard_description(name)), Some(TEMPLATE_DESCRIPTION.to_owned())];
    let is_default = defaults.iter().flatten().map(String::as_str).chain(template).any(|d| normal(d) == found);
    is_default.then_some("the description is still the default one")
}

/// Checks a new shard: its manifest, its description and the skills it ships.
/// The executable is not looked for, since it is built later.
pub fn shard(dir: &Path, template_description: Option<&str>) -> Report {
    let path = dir.join(MANIFEST_FILE);
    let parsed = read_text(&path, MAX_MANIFEST_BYTES)
        .and_then(|json| brok_shard::manifest::parse(&json).map_err(|e| format!("{e:#}")));
    let manifest = match parsed {
        Ok(declared) => declared.manifest,
        Err(why) => {
            let next = format!("Fix {}", path.display());
            return vec![Check::fail("manifest", why, next)].into();
        }
    };
    let mut checks = vec![Check::pass("manifest", "shard.json matches the manifest schema")];
    checks.push(match description_problem(&manifest.description, &manifest.name, template_description) {
        None => Check::pass("description", "shard.json says what the shard does"),
        Some(why) => Check::fail(
            "description",
            why,
            format!("Set `description` in {} to one line saying what the shard does", path.display()),
        ),
    });
    if !manifest.skills.is_empty() {
        checks.push(shard_skills(dir, &manifest.skills));
    }
    checks.into()
}

fn shard_skills(root: &Path, declared: &[String]) -> Check {
    let mut problems = Vec::new();
    let mut count = 0;
    for name in declared {
        let dir = match inside(root, name) {
            Ok(dir) if dir.is_dir() => dir,
            Ok(_) => {
                problems.push(format!("{name}: not a folder"));
                continue;
            }
            Err(why) => {
                problems.push(format!("{name}: {why}"));
                continue;
            }
        };
        let mut folders: Vec<_> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink()))
            .map(|e| e.path())
            .collect();
        folders.sort();
        for folder in folders {
            let label = format!("{name}/{}", folder.file_name().unwrap_or_default().to_string_lossy());
            if folder.is_symlink() {
                problems.push(format!("{label}: is a link"));
                continue;
            }
            if folder.join(SKILL_FILE).symlink_metadata().is_err() {
                continue;
            }
            count += 1;
            problems.extend(skill(&folder).checks.iter().filter(|c| !c.ok).map(|c| format!("{label}: {}", c.detail)));
        }
    }
    if count == 0 && problems.is_empty() {
        problems.push("no skill (a folder with a SKILL.md) in the declared folders".into());
    }
    if problems.is_empty() {
        Check::pass("skills", format!("{count} skill(s) are valid"))
    } else {
        Check::fail("skills", list(&problems), "Fix the skills the shard ships, or what `skills` in shard.json names")
    }
}

/// Checks a skill folder: the frontmatter of its `SKILL.md` (name and a
/// description that is not empty) and the files the body links to.
pub fn skill(dir: &Path) -> Report {
    let file = dir.join(SKILL_FILE);
    let folder = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let parsed = read_text(&file, MAX_SKILL_BYTES).and_then(|text| {
        Skill::parse(folder, &text, SkillSource::Workspace, Files::Disk(dir.to_path_buf()))
            .map_err(|e| format!("{e:#}"))
    });
    let skill = match parsed {
        Ok(skill) => skill,
        Err(why) => {
            return vec![Check::fail("frontmatter", why, format!("Fix the frontmatter of {}", file.display()))].into();
        }
    };
    let mut checks = vec![Check::pass("frontmatter", "SKILL.md has a name and a description")];

    let targets = links(&skill.body);
    let mut problems = Vec::new();
    let mut count = 0;
    for target in targets.iter().take(MAX_REFERENCES) {
        let Some(path) = local_path(target) else { continue };
        count += 1;
        if let Err(why) = inside(dir, &path) {
            problems.push(format!("{target}: {why}"));
        }
    }
    if targets.len() > MAX_REFERENCES {
        problems.push(format!("more than {MAX_REFERENCES} links; the others were not checked"));
    }
    checks.push(if problems.is_empty() {
        Check::pass("references", format!("{count} referenced file(s) are present"))
    } else {
        Check::fail(
            "references",
            list(&problems),
            format!("Add the files to {}, or fix the links in its SKILL.md", dir.display()),
        )
    });
    // Last, so the indices of the earlier checks stay as they were.
    let length = skill.description.chars().count();
    checks.push(if length <= MAX_DESCRIPTION_CHARS {
        Check::pass("description", format!("the description is {length} characters (at most {MAX_DESCRIPTION_CHARS})"))
    } else {
        Check::fail(
            "description",
            format!("the description is {length} characters, more than the limit of {MAX_DESCRIPTION_CHARS}"),
            format!("Shorten `description` in {} to at most {MAX_DESCRIPTION_CHARS} characters", file.display()),
        )
    });
    checks.into()
}

fn list(problems: &[String]) -> String {
    let mut text = problems.iter().take(MAX_NAMED).cloned().collect::<Vec<_>>().join("; ");
    if problems.len() > MAX_NAMED {
        text.push_str(&format!("; and {} more", problems.len() - MAX_NAMED));
    }
    text
}

/// Reads a text file that is a real file of a reasonable size.
fn read_text(path: &Path, limit: u64) -> Result<String, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let meta = path.symlink_metadata().map_err(|e| format!("cannot read {name}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{name} is not a regular file (links are never followed)"));
    }
    if meta.len() > limit {
        return Err(format!("{name} is larger than {limit} bytes"));
    }
    std::fs::read_to_string(path).map_err(|e| format!("cannot read {name}: {e}"))
}

/// The existing path `relative` names under `root`, walked one component at a
/// time so that neither `..`, a drive nor a link can lead out of `root`.
fn inside(root: &Path, relative: &str) -> Result<std::path::PathBuf, &'static str> {
    const OUTSIDE: &str = "points outside the folder (not checked)";
    if relative.starts_with(['/', '\\', '~']) {
        return Err(OUTSIDE);
    }
    let mut parts = Vec::new();
    for part in relative.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop().ok_or(OUTSIDE)?;
            }
            // `C:` would replace the path it is joined to on Windows, which
            // also reads `.. ` as `..`.
            part if part.contains(':') || part.trim_end_matches(['.', ' ']).is_empty() => return Err(OUTSIDE),
            part => parts.push(part),
        }
    }
    let mut path = root.to_path_buf();
    for part in parts {
        path.push(part);
        match path.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => return Err("is a link (never followed)"),
            Ok(_) => {}
            Err(_) => return Err("missing"),
        }
    }
    Ok(path)
}

/// The file a link target names, or `None` for web addresses and anchors.
fn local_path(target: &str) -> Option<String> {
    let target = target.split(['#', '?']).next().unwrap_or_default();
    if let Some((scheme, _)) = target.split_once(':') {
        let is_scheme = scheme.len() > 1
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
        if is_scheme && !scheme.eq_ignore_ascii_case("file") {
            return None;
        }
    }
    (!target.is_empty()).then(|| percent_decode(target))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let hex = |i: usize| bytes.get(i).and_then(|&b| char::from(b).to_digit(16));
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match (bytes[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                i += 3;
            }
            (byte, ..) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The targets of the markdown links, images and reference definitions of
/// `body`, leaving out code blocks and code spans, where they are examples.
fn links(body: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut fence: Option<(char, usize)> = None;
    for line in body.lines() {
        let trimmed = line.trim_start();
        let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = marker.map_or(0, |m| trimmed.chars().take_while(|&c| c == m).count());
        if let Some((open, length)) = fence {
            if marker == Some(open) && run >= length && trimmed[run..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if let Some(marker) = marker.filter(|_| run >= 3) {
            // "```a``` b" is a code span, not a fence.
            if marker == '~' || !trimmed[run..].contains('`') {
                fence = Some((marker, run));
                continue;
            }
        }
        let text = without_code_spans(line);
        if let Some(target) = definition(&text) {
            found.insert(target);
        }
        for (at, _) in text.match_indices("](") {
            // One more than is checked, so the report can say there were more.
            if found.len() > MAX_REFERENCES {
                return found;
            }
            if let Some(target) = destination(&text[at + 2..]) {
                found.insert(target);
            }
        }
    }
    found
}

fn without_code_spans(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(start) = rest.find('`') {
        let run = rest[start..].chars().take_while(|&c| c == '`').count();
        let after = &rest[start + run..];
        // The span ends at the next run of exactly as many backticks.
        let mut closing = None;
        let mut from = 0;
        while let Some(next) = after[from..].find('`') {
            let at = from + next;
            let length = after[at..].chars().take_while(|&c| c == '`').count();
            if length == run {
                closing = Some(at + length);
                break;
            }
            from = at + length;
        }
        out.push_str(&rest[..start]);
        match closing {
            Some(end) => rest = &after[end..],
            None => rest = after,
        }
    }
    out.push_str(rest);
    out
}

/// `[label]: target`, with nothing but an optional title after the target.
fn definition(line: &str) -> Option<String> {
    let (label, rest) = line.trim_start().strip_prefix('[')?.split_once("]:")?;
    if label.starts_with('^') || label.contains(']') {
        return None;
    }
    let rest = rest.trim();
    let (target, title) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let title = title.trim_start();
    let is_title = title.is_empty() || title.starts_with(['"', '\'', '(']);
    let target = target.trim_start_matches('<').trim_end_matches('>');
    (is_title && !target.is_empty()).then(|| target.to_owned())
}

/// The destination of an inline link, given what follows its `](`.
fn destination(rest: &str) -> Option<String> {
    let rest = rest.trim_start();
    if let Some(angled) = rest.strip_prefix('<') {
        return angled.split_once('>').map(|(target, _)| target.to_owned());
    }
    let mut depth = 0u32;
    for (i, c) in rest.char_indices() {
        if i > MAX_TARGET {
            break;
        }
        match c {
            '(' => depth = depth.saturating_add(1),
            ')' if depth > 0 => depth -= 1,
            ')' => return (i > 0).then(|| rest[..i].to_owned()),
            c if c.is_whitespace() => return (i > 0).then(|| rest[..i].to_owned()),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_skill(root: &Path, name: &str, body: &str) -> std::path::PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SKILL_FILE), format!("---\nname: {name}\ndescription: Does {name}.\n---\n\n{body}\n"))
            .unwrap();
        dir
    }

    fn failed(report: &Report, id: &str) -> String {
        assert!(!report.ok, "{report:?}");
        report.checks.iter().find(|c| c.id == id && !c.ok).unwrap_or_else(|| panic!("{report:?}")).detail.clone()
    }

    #[test]
    fn a_skill_with_its_files_passes() {
        let root = tempfile::tempdir().unwrap();
        let body = "See [a](a.md), ![i](<img/my logo.png> \"Logo\"), [b](./sub/b%20c.md#part), [w](https://x.dev/a.md),\n\
                    [m](mailto:a@x.dev), [top](#top) and [ref].\n\n[ref]: sub/../a.md 'A'\n\n[^1]: a note\n\
                    [INFO]: starting the server\n\n`[no](nope.md)` and ``a ` [no](nope.md)``\n\n\
                    ```md\n[no](nope.md)\n```\n~~~~\n~~~\n[no](nope.md)\n~~~~";
        let dir = write_skill(root.path(), "alpha", body);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::create_dir_all(dir.join("img")).unwrap();
        for file in ["a.md", "sub/b c.md", "img/my logo.png"] {
            std::fs::write(dir.join(file), "x").unwrap();
        }
        let report = skill(&dir);
        assert!(report.ok, "{report:?}");
        assert!(report.checks[1].detail.starts_with('4'), "{report:?}");
    }

    #[test]
    fn missing_files_and_paths_out_of_the_folder_fail() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("secret.md"), "x").unwrap();
        for target in [
            "gone.md",
            "../secret.md",
            "a/../../secret.md",
            "%2e%2e/secret.md",
            "..\\secret.md",
            "/etc/passwd",
            "\\\\host\\share\\x",
            "~/.ssh/id_rsa",
            "C:/Windows/win.ini",
            "sub/C:",
            "..%20/secret.md",
            "file:///etc/passwd",
        ] {
            let dir = write_skill(root.path(), "alpha", &format!("[x]({target})"));
            let detail = failed(&skill(&dir), "references");
            assert!(detail.starts_with(target), "{target}: {detail}");
            let expected = if target == "gone.md" { "missing" } else { "outside" };
            assert!(detail.contains(expected), "{target}: {detail}");
        }
    }

    #[test]
    fn a_hostile_body_is_read_in_bounded_time() {
        let started = std::time::Instant::now();
        assert!(links(&"](((((".repeat(300_000)).is_empty());
        let many: String = (0..1000).map(|i| format!("[x](f{i}.md) ")).collect();
        assert_eq!(links(&many).len(), MAX_REFERENCES + 1);
        assert!(started.elapsed() < std::time::Duration::from_secs(60), "{:?}", started.elapsed());
    }

    #[test]
    fn a_bad_or_empty_description_fails_the_frontmatter() {
        let root = tempfile::tempdir().unwrap();
        let dir = write_skill(root.path(), "alpha", "Body");
        std::fs::write(dir.join(SKILL_FILE), "---\nname: alpha\ndescription: \"  \"\n---\n").unwrap();
        assert!(failed(&skill(&dir), "frontmatter").contains("empty description"));
        std::fs::write(dir.join(SKILL_FILE), "no frontmatter").unwrap();
        failed(&skill(&dir), "frontmatter");
    }

    #[cfg(unix)]
    #[test]
    fn a_description_over_the_limit_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let at_limit = "d".repeat(MAX_DESCRIPTION_CHARS);
        let dir = write_skill(tmp.path(), "long", "Body");
        std::fs::write(dir.join(SKILL_FILE), format!("---\nname: long\ndescription: {at_limit}\n---\nBody\n")).unwrap();
        assert!(skill(&dir).ok);
        let over = "é".repeat(MAX_DESCRIPTION_CHARS + 1);
        std::fs::write(dir.join(SKILL_FILE), format!("---\nname: long\ndescription: {over}\n---\nBody\n")).unwrap();
        let why = failed(&skill(&dir), "description");
        assert!(why.contains("401 characters") && why.contains("limit of 400"), "{why}");
    }

    #[test]
    fn links_are_never_followed() {
        let root = tempfile::tempdir().unwrap();
        let dir = write_skill(root.path(), "alpha", "[x](out/passwd)");
        std::os::unix::fs::symlink("/etc", dir.join("out")).unwrap();
        assert!(failed(&skill(&dir), "references").contains("link"));

        let other = root.path().join("beta");
        std::fs::create_dir_all(&other).unwrap();
        std::os::unix::fs::symlink(dir.join(SKILL_FILE), other.join(SKILL_FILE)).unwrap();
        assert!(failed(&skill(&other), "frontmatter").contains("link"));
    }

    #[test]
    fn every_built_in_skill_and_a_new_one_pass() {
        let target = tempfile::tempdir().unwrap();
        for builtin in crate::Catalog::builtin().iter() {
            let report = skill(&builtin.export_to(target.path()).unwrap());
            assert!(report.ok, "{}: {report:?}", builtin.name);
        }
        let new = crate::scaffold(target.path(), "fresh-one", false).unwrap();
        assert!(skill(&new).ok, "{:?}", skill(&new));
    }

    fn write_shard(dir: &Path, description: &str, skills: bool) {
        let mut manifest = serde_json::json!({
            "name": "my-shard", "version": "0.1.0", "description": description, "purpose": "Keep notes tidy",
        });
        if skills {
            manifest["skills"] = serde_json::json!(["skills"]);
        } else {
            manifest["entrypoint"] = "bin/x".into();
        }
        std::fs::write(dir.join(MANIFEST_FILE), manifest.to_string()).unwrap();
    }

    #[test]
    fn a_shard_needs_its_own_description() {
        let dir = tempfile::tempdir().unwrap();
        write_shard(dir.path(), "Tidies meeting notes", false);
        assert!(shard(dir.path(), None).ok, "{:?}", shard(dir.path(), None));
        for default in ["", "  ", "agent skills from my-shard.", TEMPLATE_DESCRIPTION] {
            write_shard(dir.path(), default, false);
            let report = shard(dir.path(), None);
            failed(&report, "description");
            assert!(report.checks[1].next_step.as_deref().unwrap().contains("`description`"), "{report:?}");
        }
        write_shard(dir.path(), "A newer template text", false);
        failed(&shard(dir.path(), Some("A newer template text")), "description");
    }

    #[test]
    fn a_shard_manifest_and_its_skills_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MANIFEST_FILE), r#"{"name":"x","version":"1","extra":1}"#).unwrap();
        failed(&shard(dir.path(), None), "manifest");

        write_shard(dir.path(), "Skills for notes", true);
        assert!(failed(&shard(dir.path(), None), "skills").contains("missing"));
        std::fs::create_dir_all(dir.path().join("skills")).unwrap();
        assert!(failed(&shard(dir.path(), None), "skills").contains("no skill"));
        write_skill(&dir.path().join("skills"), "alpha", "Body");
        assert!(shard(dir.path(), None).ok, "{:?}", shard(dir.path(), None));
        write_skill(&dir.path().join("skills"), "beta", "[x](gone.md)");
        assert!(failed(&shard(dir.path(), None), "skills").contains("skills/beta: gone.md"));
    }
}
