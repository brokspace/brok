//! Architecture decision records, read as decisions (ADR 0027).
//!
//! The files stay the source of truth: brok reads them each time, writes
//! nothing and keeps nothing. An ADR comes with a repository, so it is
//! untrusted: its standing is never above `repository`, what it says it
//! supersedes names other ADRs only (never a memory), and the folder set in
//! `brok.yml` reaches nothing outside the project (no absolute path, no `..`,
//! no link that leads out, nothing under `.git` or `.brokspace`, and in an
//! isolated workspace nothing of the user's vault or global memories). The
//! number and size of the files read are bounded.
//!
//! Formats read: `- Status: accepted` lines (also in bold, as MADR 2, the
//! `domain-modeling` skill and this repository write them), a `## Status`
//! section (Nygard, `adr-tools`) and `status:` in YAML front matter (MADR 3).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_yaml_ng::Value;

use crate::config::BrokConfig;
use crate::fsutil::is_credential_file;
use crate::isolation::Isolation;
use crate::knowledge::{Evidence, MAX_EVIDENCE, Resolution, Standing, Status, Within, locate_within};
use crate::memory::{MAX_BODY_BYTES, front_matter_problem, global_dir, mask_secrets, split_front_matter};
use crate::workspace::{WorkspacePaths, dunce_canonicalize};

/// Folders read when `memory.adr_folders` is not set.
pub const DEFAULT_FOLDERS: [&str; 3] = ["docs/adr", "doc/adr", "docs/decisions"];

/// Most folders read.
const MAX_FOLDERS: usize = 8;
/// Most entries of one folder looked at.
const MAX_ENTRIES: usize = 5_000;
/// Most records read.
const MAX_RECORDS: usize = 500;
/// Largest record read.
const MAX_FILE_BYTES: u64 = 128 * 1024;
/// Most bytes read from all records.
const MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024;
/// Most warnings kept.
const MAX_WARNINGS: usize = 20;
/// Most records one names as superseded, replacing or related.
const MAX_NAMED: usize = 20;
/// Longest title, status or tag kept, in characters.
const MAX_LINE_CHARS: usize = 300;
/// Most links and mentions of one record looked at.
const MAX_MENTIONS: usize = 200;
/// Longest path taken from the text of a record: each of its folders is looked up.
const MAX_PATH_BYTES: usize = 512;

/// One architecture decision record.
#[derive(Debug, Clone, PartialEq)]
pub struct Adr {
    /// The file name without `.md`; the path without it when two folders use
    /// the same name.
    pub id: String,
    /// Its number, when the file name starts with one.
    pub number: Option<u32>,
    /// Relative to the workspace root, with `/`.
    pub path: String,
    /// The file.
    pub file: PathBuf,
    /// The first heading, without the number.
    pub title: String,
    /// `tags` of the front matter or of a `Tags:` line.
    pub tags: Vec<String>,
    /// The date it states (`YYYY-MM-DD`), or empty.
    pub date: String,
    /// The status as written.
    pub stated: Option<String>,
    /// `repository`, or `suggestion` for one not accepted.
    pub standing: Standing,
    /// Where it is in its life.
    pub status: Status,
    /// The text after the title, secrets masked.
    pub body: String,
    /// Ids of the records it replaces.
    pub supersedes: Vec<String>,
    /// Ids of the records that replace it.
    pub superseded_by: Vec<String>,
    /// Ids of proposed records that say they replace it.
    pub proposed_by: Vec<String>,
    /// Ids of the records it links to or mentions.
    pub relates_to: Vec<String>,
    /// The files it links to or names.
    pub evidence: Vec<Evidence>,
    /// What is odd about it.
    pub warnings: Vec<String>,
}

/// The records of a workspace, and what was left out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Records {
    /// By folder, then file name.
    pub adrs: Vec<Adr>,
    /// A folder or a file that was not read, and why.
    pub warnings: Vec<String>,
}

/// How a record names another.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Named {
    /// By a link: the path in the workspace.
    Path(String),
    Number(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Relation {
    Supersedes,
    SupersededBy,
    Related,
}

/// What the text of one file says.
#[derive(Debug, Default)]
struct Parsed {
    title: String,
    tags: Vec<String>,
    date: String,
    stated: Option<String>,
    body: String,
    named: Vec<(Relation, Named)>,
    /// Links, as paths of the workspace with the fragment.
    links: Vec<(String, Option<String>)>,
    /// Paths written as code.
    code: Vec<String>,
}

static FILE_NAME: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)^(?:adr[-_ ]?)?(\d{1,6})(?:[-_ .].*)?\.md$"));
static DATED_NAME: LazyLock<Regex> = LazyLock::new(|| regex(r"^(\d{4}-\d{2}-\d{2})(?:[-_ .].*)?\.md$"));
static TITLE_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^(?:adr[-_ ]?\d{1,6}\s*[.:)\-\u{2013}\u{2014}]?|\d{1,6}\s*[.:)])\s+"));
static FIELD: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)^\s*(?:[-*+]\s+)?(?:\*\*|__)?\s*(status|date|tags)\s*(?:\*\*|__)?\s*:(?:\*\*|__)?\s*(.*)$")
});
static ROW: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)^\s*\|\s*(?:\*\*)?(status|date)(?:\*\*)?\s*\|([^|]*)\|"));
static CLAUSE_LINE: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)^\s*(?:[-*+]\s+)?(?:\*\*|__)?\s*(?:supers[ec]de[sd]|replaces|replaced[ -]by|amends|amended[ -]by)\b")
});
static CLAUSE: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?:(partially|partly)\s+)?(supers[ec]ded(?:\s+in\s+part)?[\s_-]+by|replaced[\s_-]+by|amended[\s_-]+by|supers[ec]des|replaces|amends)\b(?:\*\*|__)?",
    )
});
static FIRST_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^[\s:*_]*(?:the\s+)?(?:(?:ADRs?|records?)[\s#-]*)?\[?(\d{1,6})\b\]?"));
static NEXT_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^\s*(?:,|and\b|&)\s*(?:ADR[\s#-]*)?\[?(\d{1,6})\b\]?"));
static LINK: LazyLock<Regex> = LazyLock::new(|| regex(r#"\]\(\s*<?([^()<>\s]+)>?(?:\s+"[^"]*")?\s*\)"#));
static MENTION: LazyLock<Regex> = LazyLock::new(|| regex(r"\bADRs?[ -]#?(\d{1,6})\b"));
static CODE_PATH: LazyLock<Regex> =
    LazyLock::new(|| regex(r"`((?:[\w.\-]+/)+[\w.\-]+\.[A-Za-z0-9]{1,8})(?::\d+(?:-\d+)?)?`"));
static DATE: LazyLock<Regex> = LazyLock::new(|| regex(r"\d{4}-\d{2}-\d{2}"));
static PARTIAL: LazyLock<Regex> = LazyLock::new(|| regex(r"\b(?:partially|partly|in part)\b"));
static REPLACED: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^[^a-z]*(?:supers[ec]ded|replaced)\b|\b(?:supers[ec]ded|replaced)[\s-]+by\b"));

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a constant pattern")
}

/// The status the text of a record states, secrets masked, for a version of it
/// read from history: empty when it states none, `None` when brok cannot make
/// sense of the text.
pub fn stated_status(text: &str) -> Option<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n");
    let parsed = parse(&text, "").ok()?;
    Some(parsed.stated.map(|stated| mask_secrets(&stated)).unwrap_or_default())
}

/// Reads the records of the workspace at `paths`.
pub fn read(paths: &WorkspacePaths, config: &BrokConfig) -> Records {
    let mut records = Records::default();
    let Ok(root) = dunce_canonicalize(&paths.root) else { return records };
    let mut warnings = Vec::new();
    let found = files(&root, paths, config, &mut warnings);
    let mut budget = MAX_TOTAL_BYTES;
    let mut parsed = Vec::new();
    for (path, file) in found {
        let text = match content(&file, &mut budget) {
            Ok(text) => text,
            Err(why) => {
                warnings.push(format!("{path} is skipped: {why}"));
                continue;
            }
        };
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        match parse(&text, folder) {
            Ok(adr) => parsed.push((path, file, adr)),
            Err(why) => warnings.push(format!("{path} is skipped: {why}")),
        }
    }
    records.adrs = assemble(&root, parsed);
    if warnings.len() > MAX_WARNINGS {
        let more = warnings.len() - MAX_WARNINGS;
        warnings.truncate(MAX_WARNINGS);
        warnings.push(format!("and {more} more"));
    }
    records.warnings = warnings;
    records
}

/// The record files of the folders, as their path in the workspace and the file
/// to read.
fn files(
    root: &Path,
    paths: &WorkspacePaths,
    config: &BrokConfig,
    warnings: &mut Vec<String>,
) -> Vec<(String, PathBuf)> {
    let chosen = config.memory.adr_folders.as_ref();
    let folders: Vec<String> = match chosen {
        Some(folders) => folders.clone(),
        None => DEFAULT_FOLDERS.iter().map(|folder| (*folder).to_owned()).collect(),
    };
    if folders.len() > MAX_FOLDERS {
        warnings.push(format!("memory.adr_folders: only the first {MAX_FOLDERS} folders are read"));
    }
    let closed = closed_to(root, paths, config);
    let open = |real: &Path| !closed.iter().any(|folder| real.starts_with(folder));
    let mut seen = BTreeSet::new();
    let mut found = Vec::new();
    for given in folders.iter().take(MAX_FOLDERS) {
        let shown = mask_secrets(&one_line(given));
        let refused = |why: &str| format!("memory.adr_folders: `{shown}` is not read: {why}");
        let Some(folder) = folder_path(given) else {
            warnings.push(refused("it is not a folder inside the project (relative, without `..`)"));
            continue;
        };
        let real = match locate_within(root, &folder) {
            Within::There(real, _) if real.is_dir() => real,
            Within::Refused(why) => {
                warnings.push(refused(why));
                continue;
            }
            Within::There(..) | Within::Missing => {
                if chosen.is_some() {
                    warnings.push(refused("there is no such folder"));
                }
                continue;
            }
        };
        if !open(&real) {
            warnings.push(refused("this workspace is isolated"));
            continue;
        }
        // Two names of one folder (a link, a file system without case) count once.
        if !seen.insert(real.clone()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&real) else {
            warnings.push(refused("it cannot be listed"));
            continue;
        };
        let mut names: Vec<String> = entries
            .take(MAX_ENTRIES)
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| is_record_name(name))
            .collect();
        names.sort();
        for name in names {
            let path = format!("{folder}/{name}");
            match locate_within(root, &path) {
                // A link may only name another Markdown file that brok would read.
                Within::There(file, real_name)
                    if file.is_file()
                        && real_name.to_ascii_lowercase().ends_with(".md")
                        && !is_credential_file(&real_name)
                        // `--json` carries the file: it has to be text.
                        && file.to_str().is_some()
                        && open(&file) =>
                {
                    if found.len() == MAX_RECORDS {
                        warnings.push(format!("only the first {MAX_RECORDS} records are read"));
                        return found;
                    }
                    found.push((path, file));
                }
                Within::Missing => warnings.push(format!("{path} is skipped: it leads nowhere")),
                _ => warnings.push(format!("{path} is skipped: it is not a Markdown file inside the project")),
            }
        }
    }
    found
}

/// What an isolated workspace does not read, even when it lies in the project.
fn closed_to(root: &Path, paths: &WorkspacePaths, config: &BrokConfig) -> Vec<PathBuf> {
    if !Isolation::read(paths, config).on() {
        return Vec::new();
    }
    let vault = config.memory.obsidian.vault.as_deref().map(str::trim).filter(|v| !v.is_empty());
    vault
        .map(|vault| crate::links::absolute(&paths.root, vault))
        .into_iter()
        .chain(global_dir())
        .filter_map(|folder| dunce_canonicalize(&folder).ok())
        // A project that is itself inside such a folder is still read.
        .filter(|folder| !root.starts_with(folder))
        .collect()
}

/// A configured folder as a path of the workspace, or `None` for one that could
/// name something outside it.
fn folder_path(given: &str) -> Option<String> {
    let given = given.trim().replace('\\', "/");
    if given.starts_with('/') || given.starts_with('~') || given.contains(':') || given.chars().any(char::is_control) {
        return None;
    }
    let parts: Vec<&str> = given.split('/').filter(|part| !part.is_empty() && *part != ".").collect();
    (!parts.is_empty() && !parts.contains(&"..")).then(|| parts.join("/"))
}

/// Whether a file of a record folder is a record: it is numbered or dated.
fn is_record_name(name: &str) -> bool {
    let stem = name.to_ascii_lowercase();
    let template = FILE_NAME.captures(name).is_some_and(|found| {
        let rest = stem.trim_end_matches(".md").split_once(found.get(1).map_or("", |m| m.as_str()));
        rest.is_some_and(|(_, rest)| {
            matches!(rest.trim_start_matches(['-', '_', ' ', '.']), "template" | "adr-template")
        })
    });
    (FILE_NAME.is_match(name) || DATED_NAME.is_match(name)) && !template && !name.chars().any(char::is_control)
}

fn content(file: &Path, budget: &mut u64) -> Result<String, &'static str> {
    let max = MAX_FILE_BYTES.min(*budget);
    let mut bytes = Vec::new();
    std::fs::File::open(file)
        .and_then(|file| file.take(max + 1).read_to_end(&mut bytes))
        .map_err(|_| "it cannot be read")?;
    if bytes.len() as u64 > max {
        return Err(if max < MAX_FILE_BYTES { "too much has been read already" } else { "it is larger than 128 KiB" });
    }
    *budget -= bytes.len() as u64;
    let text = String::from_utf8(bytes).map_err(|_| "it is not UTF-8 text")?;
    if text.contains('\0') {
        return Err("it is not a text file");
    }
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).replace("\r\n", "\n"))
}

/// Which lines are prose: not inside a code block or an HTML comment.
fn prose(text: &str) -> Vec<&str> {
    let mut fence: Option<(char, usize)> = None;
    let mut comment = false;
    let mut lines = Vec::new();
    for line in text.lines() {
        let start = line.trim_start();
        let mark = start.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = mark.map_or(0, |mark| start.chars().take_while(|c| *c == mark).count());
        if let Some((open, length)) = fence {
            if mark == Some(open) && run >= length && start[run..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if comment {
            comment = !line.contains("-->");
            continue;
        }
        if let Some(mark) = mark.filter(|_| run >= 3) {
            fence = Some((mark, run));
            continue;
        }
        if start.starts_with("<!--") {
            comment = !line.contains("-->");
            continue;
        }
        lines.push(line);
    }
    lines
}

/// The level and text of a Markdown heading.
fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.chars().take_while(|c| *c == '#').count();
    let rest = &line[level..];
    ((1..=6).contains(&level) && rest.starts_with([' ', '\t']))
        .then(|| (level, rest.trim().trim_end_matches('#').trim()))
}

fn parse(text: &str, folder: &str) -> Result<Parsed, &'static str> {
    if text.trim().is_empty() {
        return Err("it is empty");
    }
    if front_matter_problem(text).is_some() {
        return Err("its front matter is not valid");
    }
    let (front, rest) = match split_front_matter(text) {
        Some((yaml, rest)) => (serde_yaml_ng::from_str::<Value>(yaml).unwrap_or_default(), rest),
        None => (Value::Null, text),
    };
    let lines = prose(rest);
    let marked = |marker: &str| lines.iter().any(|line| line.starts_with(marker));
    if marked("<<<<<<< ") && marked(">>>>>>> ") {
        return Err("it has merge conflict markers");
    }
    let key = |name: &str| front.get(name).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
    let first = lines.iter().position(|line| heading(line).is_some_and(|(level, _)| level == 1));
    let title = key("title")
        .or_else(|| first.and_then(|i| heading(lines[i])).map(|(_, title)| title))
        .map(|title| TITLE_NUMBER.replace(title, "").trim().to_owned())
        .filter(|title| !title.is_empty())
        .ok_or("it has no `# ` title")?;

    let mut parsed = Parsed { title: short(&title), ..Parsed::default() };
    let mut status = key("status").map(str::to_owned);
    parsed.date = front.get("date").and_then(Value::as_str).and_then(date_in).unwrap_or_default();
    parsed.tags = match front.get("tags") {
        Some(Value::Sequence(tags)) => tags.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        Some(Value::String(tags)) => tags.split(',').map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    // Lines that say how this record relates to others, with what leads them.
    let mut clauses: Vec<String> = Vec::new();
    for (name, lead) in
        [("supersedes", "supersedes"), ("superseded-by", "superseded by"), ("superseded_by", "superseded by")]
    {
        let values: Vec<String> = match front.get(name) {
            Some(Value::Sequence(items)) => items.iter().filter_map(scalar).collect(),
            Some(value) => scalar(value).into_iter().collect(),
            None => Vec::new(),
        };
        if !values.is_empty() {
            clauses.push(format!("{lead} {}", values.join(", ")));
        }
    }

    // The head is what comes before the first section; a `## Status` section
    // says the same things.
    let mut head = true;
    let mut section = false;
    for line in &lines {
        if let Some((level, text)) = heading(line) {
            if level >= 2 {
                head = false;
                section = text.eq_ignore_ascii_case("status");
            }
            continue;
        }
        if !head && !section {
            continue;
        }
        if let Some(found) = FIELD.captures(line).or_else(|| ROW.captures(line)) {
            let value = found[2].trim();
            match found[1].to_ascii_lowercase().as_str() {
                "status" => {
                    status.get_or_insert_with(|| value.to_owned());
                }
                "date" if parsed.date.is_empty() => parsed.date = date_in(value).unwrap_or_default(),
                "tags" if parsed.tags.is_empty() => parsed.tags = value.split(',').map(str::to_owned).collect(),
                _ => {}
            }
        } else if CLAUSE_LINE.is_match(line) {
            clauses.push((*line).to_owned());
            if section {
                status.get_or_insert_with(|| line.trim().to_owned());
            }
        } else if section && !line.trim().is_empty() {
            status.get_or_insert_with(|| line.trim().to_owned());
        }
    }
    parsed.tags = parsed.tags.iter().map(|tag| short(tag.trim())).filter(|tag| !tag.is_empty()).take(20).collect();
    parsed.stated = status.map(|status| short(&status)).filter(|status| !status.is_empty());
    if let Some(status) = &parsed.stated {
        clauses.insert(0, status.clone());
    }
    for clause in clauses {
        named_in(&clause, folder, &mut parsed.named);
    }

    for line in &lines {
        for found in LINK.captures_iter(line) {
            if parsed.links.len() < MAX_MENTIONS
                && let Some(link) = resolve_link(folder, &found[1])
            {
                parsed.links.push(link);
            }
        }
        for found in MENTION.captures_iter(line) {
            if parsed.named.len() < MAX_MENTIONS
                && let Ok(number) = found[1].parse()
            {
                parsed.named.push((Relation::Related, Named::Number(number)));
            }
        }
        for found in CODE_PATH.captures_iter(line) {
            if parsed.code.len() < MAX_MENTIONS && found[1].len() <= MAX_PATH_BYTES {
                parsed.code.push(found[1].trim_start_matches("./").to_owned());
            }
        }
    }

    // The title is shown on its own.
    let mut body = Vec::new();
    let mut skipped = false;
    for line in rest.lines() {
        if !skipped && first.is_some() && heading(line).is_some_and(|(level, _)| level == 1) {
            skipped = true;
            continue;
        }
        body.push(line);
    }
    parsed.body = cut(&mask_secrets(body.join("\n").trim()), MAX_BODY_BYTES);
    Ok(parsed)
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The records a line names after words such as "superseded by".
fn named_in(line: &str, folder: &str, named: &mut Vec<(Relation, Named)>) {
    let found: Vec<_> = CLAUSE.captures_iter(line).collect();
    for (i, clause) in found.iter().enumerate() {
        let (Some(whole), Some(words)) = (clause.get(0), clause.get(2)) else { continue };
        let end = found.get(i + 1).and_then(|next| next.get(0)).map_or(line.len(), |next| next.start());
        let words = words.as_str().to_ascii_lowercase();
        let partial = clause.get(1).is_some() || words.contains("part");
        let relation = if partial || words.starts_with("amend") {
            Relation::Related
        } else if words.ends_with("by") {
            Relation::SupersededBy
        } else {
            Relation::Supersedes
        };
        let rest = &line[whole.end()..end];
        let links: Vec<Named> = LINK
            .captures_iter(rest)
            .filter_map(|link| resolve_link(folder, &link[1]))
            .map(|(path, _)| Named::Path(path))
            .collect();
        let mut add = |name: Named| {
            if named.len() < MAX_MENTIONS {
                named.push((relation, name));
            }
        };
        if !links.is_empty() {
            links.into_iter().for_each(add);
            continue;
        }
        // Not a date, which also starts with digits.
        let rest = DATE.replace_all(rest, "");
        let mut next = FIRST_NUMBER.captures(&rest);
        let mut at = 0;
        while let Some(found) = next {
            if let Ok(number) = found[1].parse() {
                add(Named::Number(number));
            }
            at += found.get(0).map_or(0, |m| m.end());
            next = NEXT_NUMBER.captures(&rest[at..]);
        }
    }
}

/// A relative link of a file in `folder` as a path of the workspace and its
/// fragment. `None` for a web address or one that leaves the workspace.
fn resolve_link(folder: &str, link: &str) -> Option<(String, Option<String>)> {
    let (path, fragment) = match link.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment.to_owned()).filter(|f| !f.is_empty())),
        None => (link, None),
    };
    if path.is_empty() || path.len() > MAX_PATH_BYTES || path.contains([':', '\\', '?']) || path.starts_with("//") {
        return None;
    }
    let mut parts: Vec<&str> =
        if path.starts_with('/') { Vec::new() } else { folder.split('/').filter(|p| !p.is_empty()).collect() };
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| (parts.join("/"), fragment))
}

/// What the written status means, as a standing, a status and whether brok
/// knows the word.
fn meaning(stated: Option<&str>) -> (Standing, Status, bool) {
    let known = |standing, status| (standing, status, true);
    let Some(stated) = stated else { return known(Standing::Repository, Status::Active) };
    let text = stated.to_lowercase().replace(['*', '_', '[', ']', '`', '"', '\''], " ");
    if REPLACED.is_match(&text) && !PARTIAL.is_match(&text) {
        return known(Standing::Repository, Status::Superseded);
    }
    let word = text.split(|c: char| !c.is_alphabetic()).find(|word| !word.is_empty()).unwrap_or_default();
    match word {
        "accepted" | "approved" | "adopted" | "decided" | "implemented" | "active" | "amended" | "amends"
        | "supersedes" | "supercedes" | "replaces" | "partially" | "partly" => {
            known(Standing::Repository, Status::Active)
        }
        "proposed" | "proposal" | "draft" | "pending" | "rfc" => known(Standing::Suggestion, Status::Active),
        "deprecated" | "obsolete" | "retired" | "abandoned" => known(Standing::Repository, Status::Stale),
        "rejected" | "declined" | "withdrawn" => known(Standing::Suggestion, Status::Stale),
        _ => (Standing::Repository, Status::NeedsReview, false),
    }
}

/// Makes the records of what was parsed, and works out how they relate.
fn assemble(root: &Path, parsed: Vec<(String, PathBuf, Parsed)>) -> Vec<Adr> {
    let stem = |path: &str| {
        let name = path.rsplit('/').next().unwrap_or(path);
        name.rsplit_once('.').map_or(name, |(stem, _)| stem).to_owned()
    };
    let mut stems: BTreeMap<String, usize> = BTreeMap::new();
    for (path, ..) in &parsed {
        *stems.entry(stem(path)).or_default() += 1;
    }
    let mut adrs = Vec::new();
    let mut texts = Vec::new();
    for (path, file, parsed) in parsed {
        let name = path.rsplit('/').next().unwrap_or(&path);
        let dated = DATED_NAME.captures(name).map(|found| found[1].to_owned());
        let number = match dated {
            Some(_) => None,
            None => FILE_NAME.captures(name).and_then(|found| found[1].parse().ok()),
        };
        let id = match stems.get(&stem(&path)) {
            Some(1) => stem(&path),
            _ => path.rsplit_once('.').map_or(path.as_str(), |(whole, _)| whole).to_owned(),
        };
        let (standing, status, known) = meaning(parsed.stated.as_deref());
        let warnings =
            if known { Vec::new() } else { vec!["its status is not one brok knows: read as needs-review".to_owned()] };
        let date = if parsed.date.is_empty() { dated.unwrap_or_default() } else { parsed.date.clone() };
        adrs.push(Adr {
            id: mask_secrets(&id),
            number,
            file,
            title: mask_secrets(&parsed.title),
            tags: parsed.tags.iter().map(|tag| mask_secrets(tag)).collect(),
            date,
            stated: parsed.stated.as_deref().map(mask_secrets),
            standing,
            status,
            body: parsed.body.clone(),
            supersedes: Vec::new(),
            superseded_by: Vec::new(),
            proposed_by: Vec::new(),
            relates_to: Vec::new(),
            evidence: Vec::new(),
            warnings,
            path,
        });
        texts.push(parsed);
    }
    relate(&mut adrs, &texts);
    let records: BTreeSet<String> = adrs.iter().map(|adr| adr.path.clone()).collect();
    let folders: BTreeSet<String> = records.iter().filter_map(|p| p.rsplit_once('/')).map(|(f, _)| f.into()).collect();
    // Records often name the same files: each is looked up once.
    let mut seen = BTreeMap::new();
    let mut folder_or_file = |path: &str| {
        *seen.entry(path.to_owned()).or_insert_with(|| match locate_within(root, path) {
            Within::There(real, _) => Some(real.is_dir()),
            _ => None,
        })
    };
    for (adr, text) in adrs.iter_mut().zip(&texts) {
        adr.evidence = evidence(&records, &folders, text, &mut folder_or_file);
    }
    adrs
}

/// Supersession and relations between records. Only records are named, so
/// nothing here touches a memory. One that is not in force (proposed, rejected,
/// or with a status brok does not know) retires no other.
fn relate(adrs: &mut [Adr], texts: &[Parsed]) {
    fn folder(path: &str) -> &str {
        path.rsplit_once('/').map_or("", |(folder, _)| folder)
    }
    let by_path: BTreeMap<String, usize> = adrs.iter().enumerate().map(|(i, a)| (a.path.clone(), i)).collect();
    let mut by_number: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (i, adr) in adrs.iter().enumerate() {
        if let Some(number) = adr.number {
            by_number.entry(number).or_default().push(i);
        }
    }
    let find = |adrs: &[Adr], from: usize, named: &Named| -> Option<usize> {
        match named {
            Named::Path(path) => by_path.get(path).copied(),
            Named::Number(number) => {
                let all = by_number.get(number)?;
                let here = folder(&adrs[from].path);
                match all.iter().find(|&&i| folder(&adrs[i].path) == here) {
                    Some(&i) => Some(i),
                    None => (all.len() == 1).then(|| all[0]),
                }
            }
        }
    };
    // (older, newer, whether the newer one says it)
    let mut replaced = Vec::new();
    let mut related = Vec::new();
    for (i, text) in texts.iter().enumerate() {
        for (relation, named) in &text.named {
            let Some(other) = find(adrs, i, named) else {
                if *relation != Relation::Related {
                    let warning = "it names a record that is not there".to_owned();
                    if !adrs[i].warnings.contains(&warning) {
                        adrs[i].warnings.push(warning);
                    }
                }
                continue;
            };
            if other == i {
                continue;
            }
            match relation {
                Relation::Supersedes => replaced.push((other, i, true)),
                Relation::SupersededBy => replaced.push((i, other, false)),
                Relation::Related => related.push((i, other)),
            }
        }
        for (path, _) in &text.links {
            if let Some(&other) = by_path.get(path).filter(|&&other| other != i) {
                related.push((i, other));
            }
        }
    }
    let add = |list: &mut Vec<String>, id: String| {
        if list.len() < MAX_NAMED && !list.contains(&id) {
            list.push(id);
        }
    };
    // As each was written, before any of this changes a status.
    let written: Vec<(Standing, Status)> = adrs.iter().map(|adr| (adr.standing, adr.status)).collect();
    for (older, newer, claimed_by_newer) in replaced {
        let (old_id, new_id) = (adrs[older].id.clone(), adrs[newer].id.clone());
        let (standing, status) = written[newer];
        let in_force = standing != Standing::Suggestion && status != Status::NeedsReview;
        // What a record says of itself counts; what another says of it only
        // when that one is in force.
        if claimed_by_newer && !in_force {
            if status == Status::Active {
                add(&mut adrs[older].proposed_by, new_id);
            }
        } else {
            add(&mut adrs[older].superseded_by, new_id);
            adrs[older].status = Status::Superseded;
        }
        add(&mut adrs[newer].supersedes, old_id);
    }
    for (from, to) in related {
        let id = adrs[to].id.clone();
        let adr = &mut adrs[from];
        if !adr.supersedes.contains(&id) && !adr.superseded_by.contains(&id) {
            add(&mut adr.relates_to, id);
        }
    }
}

/// The files a record links to, and those it names in code that are there.
/// `there` says whether a path is a folder, when something is at it.
fn evidence(
    records: &BTreeSet<String>,
    folders: &BTreeSet<String>,
    text: &Parsed,
    there: &mut impl FnMut(&str) -> Option<bool>,
) -> Vec<Evidence> {
    let mut found: Vec<Evidence> = Vec::new();
    let mut add = |path: &str, fragment: Option<&str>| {
        // The index of a record folder is not what a decision is about.
        let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
        let index = matches!(name.as_str(), "readme.md" | "index.md")
            && path.rsplit_once('/').is_some_and(|(folder, _)| folders.contains(folder));
        if records.contains(path) || index || is_credential_file(path) || found.len() >= MAX_EVIDENCE {
            return;
        }
        let markdown = name.ends_with(".md") || name.ends_with(".mdx");
        let lines = fragment.filter(|f| crate::knowledge::lines_of(f).is_some());
        let target = match fragment {
            Some(heading) if markdown => format!("doc:{path}#{heading}"),
            _ if markdown => format!("doc:{path}"),
            _ => lines.map_or_else(|| format!("file:{path}"), |lines| format!("file:{path}#{lines}")),
        };
        let Ok(reference) = crate::knowledge::normalize_evidence(&target) else { return };
        let Some((kind, target)) = reference.split_once(':') else { return };
        let link = Evidence {
            kind: kind.to_owned(),
            target: target.to_owned(),
            fingerprint: None,
            resolution: Resolution::default(),
        };
        if !found.contains(&link) {
            found.push(link);
        }
    };
    for (path, fragment) in &text.links {
        if there(path) != Some(true) {
            add(path, fragment.as_deref());
        }
    }
    for path in &text.code {
        if there(path) == Some(false) {
            add(path, None);
        }
    }
    found
}

/// The sections of a decision that say what else was considered.
pub fn alternatives(body: &str) -> Option<String> {
    let names = [
        "alternatives",
        "alternatives considered",
        "considered alternatives",
        "considered options",
        "options considered",
        "options",
        "rejected",
        "rejected alternatives",
        "pros and cons of the options",
    ];
    let shown: BTreeSet<*const u8> = prose(body).iter().map(|line| line.as_ptr()).collect();
    let mut found: Vec<&str> = Vec::new();
    let mut inside: Option<usize> = None;
    for line in body.lines() {
        let section = heading(line).filter(|_| shown.contains(&line.as_ptr()));
        if let Some((level, title)) = section {
            if inside.is_some_and(|open| level <= open) {
                inside = None;
            }
            if inside.is_none() && names.iter().any(|name| title.trim_end_matches(':').eq_ignore_ascii_case(name)) {
                inside = Some(level);
            }
        }
        if inside.is_some() {
            found.push(line);
        }
    }
    let text = found.join("\n").trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn date_in(text: &str) -> Option<String> {
    DATE.find(text).map(|found| found.as_str().to_owned())
}

fn one_line(text: &str) -> String {
    short(&text.replace(char::is_control, " "))
}

fn short(text: &str) -> String {
    text.chars().take(MAX_LINE_CHARS).collect()
}

fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n\n…", &text[..end])
}

#[cfg(test)]
mod tests;
