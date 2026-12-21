//! The `brokspace` skill (brokspace/brok#721) teaches other agents the `brok`
//! CLI. Every `brok ...` command it names, and every flag given with one, must
//! exist in this binary's `--help`, so the skill cannot drift from the CLI.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn skill_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills/engineering/brokspace")
}

fn markdown_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(markdown_files(&path));
        } else if path.extension().is_some_and(|e| e == "md") {
            files.push(path);
        }
    }
    files.sort();
    files
}

/// The contents of the inline code spans of `text` that start with `brok `.
fn commands(text: &str) -> Vec<String> {
    text.split('`').skip(1).step_by(2).filter(|span| span.starts_with("brok ")).map(str::to_owned).collect()
}

struct Help {
    cache: HashMap<Vec<String>, String>,
}

impl Help {
    fn of(&mut self, path: &[String]) -> &str {
        self.cache.entry(path.to_vec()).or_insert_with(|| {
            let output = Command::new(env!("CARGO_BIN_EXE_brok"))
                .args(path)
                .arg("--help")
                .env("NO_COLOR", "1")
                .output()
                .unwrap();
            assert!(output.status.success(), "brok {} --help failed", path.join(" "));
            String::from_utf8_lossy(&output.stdout).into_owned()
        })
    }
}

/// The subcommands a help text lists (none for a leaf command).
fn subcommands(help: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut inside = false;
    for line in help.lines() {
        if line.starts_with("Commands:") {
            inside = true;
        } else if !line.starts_with(' ') && !line.is_empty() {
            inside = false;
        } else if inside
            && !line.starts_with("   ")
            && let Some(name) = line.strip_prefix("  ").and_then(|l| l.split_whitespace().next())
        {
            found.push(name.to_owned());
        }
    }
    found
}

fn has_flag(help: &str, flag: &str) -> bool {
    help.match_indices(flag).any(|(i, _)| {
        let next = help[i + flag.len()..].chars().next();
        let before = help[..i].chars().last();
        !matches!(before, Some(c) if c.is_alphanumeric() || c == '-')
            && !matches!(next, Some(c) if c.is_alphanumeric() || c == '-')
    })
}

/// Checks one `brok ...` span; returns the problem, if any.
fn check(help: &mut Help, span: &str) -> Option<String> {
    let mut path: Vec<String> = Vec::new();
    let mut leaf = false;
    for token in span.split_whitespace().skip(1) {
        let token = token.trim_end_matches([',', '.']);
        if token.starts_with('-') {
            let flag = token.split('=').next().unwrap();
            if !has_flag(help.of(&path), flag) {
                return Some(format!("`{span}`: `brok {}` has no {flag}", path.join(" ")));
            }
            leaf = true; // subcommands come before flags; what follows may be a flag's value
            continue;
        }
        if leaf || !token.chars().all(|c| c.is_ascii_lowercase() || c == '-') {
            leaf = true; // an argument: the rest are arguments or flags
            continue;
        }
        let subs = subcommands(help.of(&path));
        if subs.is_empty() {
            leaf = true;
        } else if subs.iter().any(|s| s == token) {
            path.push(token.to_owned());
        } else if path.is_empty() || !help.of(&path).contains("Arguments:") {
            return Some(format!("`{span}`: `brok {}` has no subcommand `{token}`", path.join(" ")));
        } else {
            leaf = true;
        }
    }
    None
}

#[test]
fn every_command_and_flag_the_skill_names_exists() {
    let mut help = Help { cache: HashMap::new() };
    let mut problems = Vec::new();
    let mut checked = 0;
    for file in markdown_files(&skill_dir()) {
        let text = std::fs::read_to_string(&file).unwrap();
        for span in commands(&text) {
            checked += 1;
            if let Some(problem) = check(&mut help, &span) {
                problems.push(format!("{}: {problem}", file.file_name().unwrap().to_string_lossy()));
            }
        }
    }
    assert!(checked > 50, "only {checked} commands found: is the skill still there?");
    assert!(problems.is_empty(), "the brokspace skill drifted from the CLI:\n{}", problems.join("\n"));
}

#[test]
fn the_checker_catches_drift() {
    let mut help = Help { cache: HashMap::new() };
    assert!(check(&mut help, "brok memory add \"x\" --kind decision").is_none());
    assert!(check(&mut help, "brok memory nope").is_some());
    assert!(check(&mut help, "brok search \"x\" --no-such-flag").is_some());
    assert!(check(&mut help, "brok nope").is_some());
}

#[test]
fn the_skill_passes_the_skill_check() {
    let report = brok_skills::check::skill(&skill_dir());
    assert!(report.ok, "{:#?}", report.checks);
}
