//! Parsing and checking the sources of one pocket, and compiling them into [`Pocket`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_yaml_ng::{Mapping, Value};

use crate::model::{AppliesTo, Item, Link, Pocket, RelatesTo, Stats};
use crate::{COMPILER, ITEMS_DIR, KINDS, POCKET_FILE, Problem, SCHEMA, codes, limits};

static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9-]{1,63}$").expect("valid name pattern"));
static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,63}$").expect("valid id pattern"));
static INLINE_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\]\(\s*<?([^)\s>]+)").expect("valid inline link pattern"));
static REFERENCE_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s{0,3}\[[^\]]+\]:\s*<?(\S+?)>?(?:\s|$)").expect("valid reference pattern"));

/// Whether `name` is a valid pocket name: lowercase kebab-case, 2 to 64 characters, starting with a letter.
pub(crate) fn valid_name(name: &str) -> bool {
    NAME.is_match(name)
}

/// Checks the sources of the pocket `name` and compiles them. `files` maps paths relative to the pocket folder
/// (`POCKET.md`, `items/<id>.md`, `items/<id>.yml`) to their bytes; `pocket.json` must not be among them. Returns the
/// model when there is no problem, and every problem found otherwise.
pub fn compile(name: &str, files: &BTreeMap<String, Vec<u8>>) -> Result<Pocket, Vec<Problem>> {
    let mut problems = Vec::new();
    // Normalized sources: UTF-8, `\r\n` as `\n`.
    let mut sources: BTreeMap<String, String> = BTreeMap::new();
    for (path, bytes) in files {
        match std::str::from_utf8(bytes) {
            Ok(text) => {
                sources.insert(path.clone(), text.replace("\r\n", "\n"));
            }
            Err(_) => problems.push(Problem::new(codes::NOT_UTF8, path, "not UTF-8: save the file as UTF-8")),
        }
    }

    if !valid_name(name) {
        problems.push(Problem::new(
            codes::INVALID_NAME,
            "",
            format!("pocket folder `{name}` must be lowercase kebab-case (a-z, 0-9, -), 2 to 64 characters"),
        ));
    }

    let header = match sources.get(POCKET_FILE) {
        Some(text) => header(name, text, &mut problems),
        None if files.contains_key(POCKET_FILE) => None,
        None => {
            problems.push(Problem::new(codes::MISSING_POCKET_MD, POCKET_FILE, "no POCKET.md: create one"));
            None
        }
    };

    let mut items = Vec::new();
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    let item_files: Vec<&String> = files.keys().filter(|p| p.starts_with(&format!("{ITEMS_DIR}/"))).collect();
    for path in &item_files {
        let Some(text) = sources.get(*path) else { continue };
        let file = &path[ITEMS_DIR.len() + 1..];
        let (id, yml) = match file.rsplit_once('.') {
            Some((stem, "md")) => (stem, false),
            Some((stem, "yml")) => (stem, true),
            _ => {
                problems.push(Problem::new(
                    codes::UNEXPECTED_FILE,
                    path.as_str(),
                    "items are `<id>.md` or `<id>.yml` files: rename or remove this one",
                ));
                continue;
            }
        };
        if !ID.is_match(id) {
            problems.push(Problem::new(
                codes::INVALID_ID,
                path.as_str(),
                format!("item id `{id}` (the file name) must be lowercase kebab-case, at most 64 characters"),
            ));
        }
        if let Some(other) = seen.insert(id.to_owned(), (*path).clone()) {
            problems.push(Problem::new(
                codes::DUPLICATE_ID,
                path.as_str(),
                format!("`{other}` has the same id `{id}`: keep one of them"),
            ));
            continue;
        }
        if text.len() > limits::ITEM_BYTES {
            problems.push(Problem::new(
                codes::ITEM_TOO_LARGE,
                path.as_str(),
                format!("{} bytes, over {}: split the item", text.len(), limits::ITEM_BYTES),
            ));
        }
        if let Some(item) = item(id, path, text, yml, &mut problems) {
            items.push(item);
        }
    }
    if item_files.is_empty() {
        problems.push(Problem::new(codes::NO_ITEMS, ITEMS_DIR, "no items: add at least one `items/<id>.md`"));
    } else if item_files.len() > limits::ITEMS {
        problems.push(Problem::new(
            codes::TOO_MANY_ITEMS,
            ITEMS_DIR,
            format!("{} items, over {}: split the pocket by topic", item_files.len(), limits::ITEMS),
        ));
    }

    // Links between items.
    let ids: BTreeSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
    let mut links = BTreeSet::new();
    for item in &items {
        let path = &seen[&item.id];
        for to in &item.relates_to.items {
            if to == &item.id || !ids.contains(to.as_str()) {
                problems.push(Problem::new(
                    codes::UNKNOWN_ITEM,
                    path.as_str(),
                    format!("relates_to.items names `{to}`, which is not another item of this pocket"),
                ));
            } else {
                links.insert(Link { from: item.id.clone(), to: to.clone() });
            }
        }
    }

    for (path, text) in &sources {
        external_links(path, text, &mut problems);
        let secrets = brok_core::memory::find_secrets(text);
        if !secrets.is_empty() {
            problems.push(Problem::new(
                codes::SECRET,
                path.as_str(),
                format!(
                    "{} value(s) that look like a secret: remove them (a pocket is shared and ends up in prompts)",
                    secrets.len()
                ),
            ));
        }
    }

    let source_bytes: usize = sources.values().map(String::len).sum();
    if source_bytes > limits::SOURCE_BYTES {
        problems.push(Problem::new(
            codes::POCKET_TOO_LARGE,
            "",
            format!("sources are {source_bytes} bytes, over {}: split the pocket by topic", limits::SOURCE_BYTES),
        ));
    }
    let tokens: u32 = items.iter().map(|i| i.tokens).sum();
    if let Some(header) = &header
        && tokens > header.budget_tokens
    {
        problems.push(Problem::new(
            codes::OVER_BUDGET,
            ITEMS_DIR,
            format!(
                "items are about {tokens} tokens, over budget_tokens {}: shorten or remove items",
                header.budget_tokens
            ),
        ));
    }

    let Some(header) = header else { return Err(problems) };
    if !problems.is_empty() {
        return Err(problems);
    }
    items.sort_by(|a, b| a.id.cmp(&b.id));
    let normalized: BTreeMap<String, Vec<u8>> = sources.into_iter().map(|(p, t)| (p, t.into_bytes())).collect();
    Ok(Pocket {
        applies_to: header.applies_to,
        budget_tokens: header.budget_tokens,
        compiler: COMPILER.to_owned(),
        description: header.description,
        links: links.into_iter().collect(),
        name: name.to_owned(),
        schema: SCHEMA,
        source_digest: crate::digest::tree_v1(&normalized),
        stats: Stats { items: items.len() as u32, source_bytes: source_bytes as u32, tokens },
        items,
        summary: header.summary,
        topics: header.topics,
    })
}

struct Header {
    description: String,
    topics: Vec<String>,
    applies_to: AppliesTo,
    budget_tokens: u32,
    summary: String,
}

fn header(name: &str, text: &str, problems: &mut Vec<Problem>) -> Option<Header> {
    let path = POCKET_FILE;
    if text.len() > limits::POCKET_MD_BYTES {
        problems.push(Problem::new(
            codes::POCKET_MD_TOO_LARGE,
            path,
            format!("{} bytes, over {}: keep the summary short", text.len(), limits::POCKET_MD_BYTES),
        ));
    }
    let (map, body) = front_matter(path, text, problems)?;
    keys(path, &map, &["name", "description", "topics", "applies_to", "budget_tokens"], problems);
    match string(path, &map, "name", problems) {
        Some(n) if n == name => {}
        Some(n) => problems.push(Problem::new(
            codes::NAME_MISMATCH,
            path,
            format!("name `{n}` must be the folder name `{name}`"),
        )),
        None => {}
    }
    let description = string(path, &map, "description", problems);
    let topics = list(path, &map, "topics", problems);
    let no_topics = map.get("topics").is_none_or(|v| v.is_null() || v.as_sequence().is_some_and(|s| s.is_empty()));
    if no_topics {
        problems.push(Problem::new(codes::MISSING_FIELD, path, "no `topics`: list what the pocket is about"));
    }
    let mut applies_to = AppliesTo::default();
    if let Some(value) = map.get("applies_to") {
        match value.as_mapping() {
            Some(inner) => {
                let at = "applies_to";
                nested_keys(path, at, inner, &["languages", "files", "paths"], problems);
                applies_to.languages = list(path, inner, "languages", problems);
                applies_to.files = globs(path, inner, "files", problems);
                applies_to.paths = globs(path, inner, "paths", problems);
            }
            None if value.is_null() => {}
            None => problems.push(Problem::new(
                codes::INVALID_FIELD,
                path,
                "`applies_to` must be a mapping with `languages`, `files` and `paths`",
            )),
        }
    }
    let budget_tokens = match map.get("budget_tokens") {
        None | Some(Value::Null) => limits::BUDGET_DEFAULT,
        Some(value) => match value.as_u64() {
            Some(n) if n >= 1 && n <= u64::from(limits::BUDGET_MAX) => n as u32,
            _ => {
                problems.push(Problem::new(
                    codes::INVALID_BUDGET,
                    path,
                    format!("`budget_tokens` must be a whole number from 1 to {}", limits::BUDGET_MAX),
                ));
                limits::BUDGET_DEFAULT
            }
        },
    };
    Some(Header {
        description: description.unwrap_or_default(),
        topics,
        applies_to,
        budget_tokens,
        summary: body.trim().to_owned(),
    })
}

fn item(id: &str, path: &str, text: &str, yml: bool, problems: &mut Vec<Problem>) -> Option<Item> {
    let (map, body) = if yml {
        match serde_yaml_ng::from_str::<Value>(text) {
            Ok(Value::Mapping(map)) => {
                let body = match map.get("body") {
                    Some(Value::String(s)) => s.clone(),
                    Some(_) => {
                        problems.push(Problem::new(codes::INVALID_FIELD, path, "`body` must be text"));
                        String::new()
                    }
                    None => String::new(),
                };
                (map, body)
            }
            _ => {
                problems.push(Problem::new(
                    codes::FRONT_MATTER,
                    path,
                    "not a YAML mapping: write `title`, `kind`, `tags`, `relates_to` and `body` keys",
                ));
                return None;
            }
        }
    } else {
        front_matter(path, text, problems)?
    };
    let allowed: &[&str] =
        if yml { &["title", "kind", "tags", "relates_to", "body"] } else { &["title", "kind", "tags", "relates_to"] };
    keys(path, &map, allowed, problems);
    let title = string(path, &map, "title", problems);
    let kind = match map.get("kind") {
        Some(Value::String(k)) if KINDS.contains(&k.as_str()) => Some(k.clone()),
        None => {
            problems.push(Problem::new(codes::MISSING_FIELD, path, "no `kind`: use note, decision or fact"));
            None
        }
        Some(_) => {
            problems.push(Problem::new(
                codes::INVALID_KIND,
                path,
                "`kind` must be note, decision or fact (constraint, convention, discovery and risk are tags)",
            ));
            None
        }
    };
    let tags = list(path, &map, "tags", problems);
    let mut relates_to = RelatesTo::default();
    if let Some(value) = map.get("relates_to") {
        match value.as_mapping() {
            Some(inner) => {
                nested_keys(path, "relates_to", inner, &["paths", "symbols", "items"], problems);
                relates_to.paths = globs(path, inner, "paths", problems);
                relates_to.symbols = list(path, inner, "symbols", problems);
                relates_to.items = list(path, inner, "items", problems);
            }
            None if value.is_null() => {}
            None => problems.push(Problem::new(
                codes::INVALID_FIELD,
                path,
                "`relates_to` must be a mapping with `paths`, `symbols` and `items`",
            )),
        }
    }
    let body = body.trim().to_owned();
    if body.is_empty() {
        problems.push(Problem::new(codes::MISSING_FIELD, path, "the item has no body: write the note"));
    }
    let chars = body.chars().count();
    if chars > limits::BODY_CHARS {
        problems.push(Problem::new(
            codes::BODY_TOO_LONG,
            path,
            format!("body is {chars} characters, over {}: shorten it or split the item", limits::BODY_CHARS),
        ));
    }
    let (title, kind) = (title?, kind?);
    let mut terms = BTreeMap::new();
    let indexed = format!("{title}\n{}\n{body}", tags.join(" "));
    for term in crate::text::tokenize(&indexed) {
        *terms.entry(term).or_insert(0u32) += 1;
    }
    let tokens = crate::text::estimate_tokens(&format!("{title}\n\n{body}")) as u32;
    Some(Item { body, id: id.to_owned(), kind, relates_to, tags, terms, title, tokens })
}

/// Splits `---` front matter from the body.
fn front_matter(path: &str, text: &str, problems: &mut Vec<Problem>) -> Option<(Mapping, String)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let parsed = text.strip_prefix("---\n").and_then(|rest| {
        if let Some(yaml) = rest.strip_prefix("---\n") {
            return Some(("", yaml));
        }
        let end = rest
            .find("\n---\n")
            .map(|i| (i, i + 5))
            .or_else(|| rest.ends_with("\n---").then(|| (rest.len() - 4, rest.len())))?;
        Some((&rest[..end.0], &rest[end.1..]))
    });
    let Some((yaml, body)) = parsed else {
        problems.push(Problem::new(
            codes::FRONT_MATTER,
            path,
            "no front matter: start the file with `---`, the keys, then `---`",
        ));
        return None;
    };
    match serde_yaml_ng::from_str::<Value>(yaml) {
        Ok(Value::Mapping(map)) => Some((map, body.to_owned())),
        Ok(Value::Null) => Some((Mapping::new(), body.to_owned())),
        Ok(_) => {
            problems.push(Problem::new(codes::FRONT_MATTER, path, "front matter must be YAML keys and values"));
            None
        }
        Err(e) => {
            problems.push(Problem::new(codes::FRONT_MATTER, path, format!("front matter is not valid YAML: {e}")));
            None
        }
    }
}

fn keys(path: &str, map: &Mapping, allowed: &[&str], problems: &mut Vec<Problem>) {
    nested_keys(path, "", map, allowed, problems);
}

fn nested_keys(path: &str, parent: &str, map: &Mapping, allowed: &[&str], problems: &mut Vec<Problem>) {
    let prefix = if parent.is_empty() { String::new() } else { format!("{parent}.") };
    for key in map.keys() {
        let Some(key) = key.as_str() else {
            problems.push(Problem::new(codes::INVALID_FIELD, path, "keys must be text"));
            continue;
        };
        if key.starts_with("brok_") {
            problems.push(Problem::new(
                codes::BROK_KEY,
                path,
                format!("`{prefix}{key}`: brok works out `brok_` keys itself, remove it"),
            ));
        } else if !allowed.contains(&key) {
            problems.push(Problem::new(
                codes::UNKNOWN_KEY,
                path,
                format!("unknown key `{prefix}{key}`: the keys are {}", allowed.join(", ")),
            ));
        }
    }
}

fn string(path: &str, map: &Mapping, key: &str, problems: &mut Vec<Problem>) -> Option<String> {
    match map.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        None | Some(Value::Null) | Some(Value::String(_)) => {
            problems.push(Problem::new(codes::MISSING_FIELD, path, format!("no `{key}`: add it")));
            None
        }
        Some(_) => {
            problems.push(Problem::new(codes::INVALID_FIELD, path, format!("`{key}` must be text")));
            None
        }
    }
}

fn list(path: &str, map: &Mapping, key: &str, problems: &mut Vec<Problem>) -> Vec<String> {
    match map.get(key) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Sequence(values)) => {
            let mut out = Vec::new();
            for value in values {
                match value {
                    Value::String(s) if !s.trim().is_empty() => out.push(s.trim().to_owned()),
                    _ => {
                        problems.push(Problem::new(
                            codes::INVALID_FIELD,
                            path,
                            format!("`{key}` must be a list of text values"),
                        ));
                        return Vec::new();
                    }
                }
            }
            out
        }
        Some(_) => {
            problems.push(Problem::new(codes::INVALID_FIELD, path, format!("`{key}` must be a list (`[a, b]`)")));
            Vec::new()
        }
    }
}

fn globs(path: &str, map: &Mapping, key: &str, problems: &mut Vec<Problem>) -> Vec<String> {
    let values = list(path, map, key, problems);
    for glob in &values {
        if let Err(e) = globset::Glob::new(glob) {
            problems.push(Problem::new(codes::INVALID_GLOB, path, format!("`{key}`: `{glob}` is not a glob: {e}")));
        }
    }
    values
}

/// Refuses links that point to a file outside the pocket: absolute paths, `file:` URLs and relative paths that climb
/// out of it. Web links (`https:`, `mailto:`) and anchors are fine.
fn external_links(path: &str, text: &str, problems: &mut Vec<Problem>) {
    let targets = INLINE_LINK
        .captures_iter(text)
        .chain(REFERENCE_LINK.captures_iter(text))
        .filter_map(|c| c.get(1).map(|m| m.as_str()));
    // Depth of the file's folder inside the pocket.
    let base = path.matches('/').count() as i64;
    for target in targets {
        let lower = target.to_ascii_lowercase();
        let leaves = if let Some((scheme, _)) = lower.split_once(':')
            && scheme.len() > 1
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
        {
            !matches!(scheme, "http" | "https" | "mailto")
        } else if target.starts_with('#') {
            false
        } else if target.starts_with('/') || target.starts_with('\\') || target.get(1..2) == Some(":") {
            true
        } else {
            let clean = target.split(['#', '?']).next().unwrap_or_default();
            let mut depth = base;
            let mut out = false;
            for part in clean.split(['/', '\\']) {
                match part {
                    ".." => depth -= 1,
                    "" | "." => {}
                    _ => depth += 1,
                }
                if depth < 0 {
                    out = true;
                    break;
                }
            }
            out
        };
        if leaves {
            problems.push(Problem::new(
                codes::EXTERNAL_LINK,
                path,
                format!("link `{target}` leaves the pocket: link to a web page or to a file of this pocket"),
            ));
        }
    }
}
