//! One chunk per OpenAPI (or Swagger) operation and component schema, so a
//! question about an endpoint finds the endpoint.
//!
//! The file must parse as JSON or YAML. Positions come from the text itself:
//! the JSON scanner tracks keys, and YAML is read by indentation, which is
//! how block-style specifications are written. A file in YAML flow style, or
//! that does not parse, is chunked as text.

use super::{ChunkKind, ChunkOptions, Piece, text};

const METHODS: [&str; 8] = ["get", "put", "post", "delete", "options", "head", "patch", "trace"];

/// A key of the document: its path from the top, and the bytes from its line
/// to the end of its value.
struct Entry {
    path: Vec<String>,
    start: usize,
    end: usize,
}

/// `None`: not a specification brok can split; chunk the file as text.
pub(super) fn chunk(source: &str, json: bool, options: ChunkOptions) -> Option<Vec<Piece>> {
    // Cheap test first: most JSON and YAML files are something else.
    if !source.contains("openapi") && !source.contains("swagger") {
        return None;
    }
    let entries = if json {
        serde_json::from_str::<serde_json::Value>(source).ok()?;
        json_entries(source)
    } else {
        serde_yaml_ng::from_str::<serde_yaml_ng::Value>(source).ok()?;
        yaml_entries(source)
    };
    if !entries.iter().any(|e| e.path.len() == 1 && (e.path[0] == "openapi" || e.path[0] == "swagger")) {
        return None;
    }
    let ranges: Vec<_> = entries
        .into_iter()
        .filter_map(|entry| {
            let path: Vec<&str> = entry.path.iter().map(String::as_str).collect();
            let (kind, symbol, parent) = match path.as_slice() {
                ["paths", route, method] if METHODS.contains(method) => {
                    (ChunkKind::Function, format!("{} {route}", method.to_ascii_uppercase()), Some((*route).to_owned()))
                }
                ["components", "schemas", name] | ["definitions", name] => {
                    (ChunkKind::Type, (*name).to_owned(), Some("schemas".to_owned()))
                }
                _ => return None,
            };
            Some((entry.start, entry.end, kind, symbol, parent))
        })
        .collect();
    if ranges.is_empty() {
        return None;
    }
    Some(text::around(source, ranges, options))
}

/// The start of the line holding `at`, if only blanks come before it.
fn line_start(source: &str, at: usize) -> usize {
    let start = source[..at].rfind('\n').map_or(0, |n| n + 1);
    if source[start..at].trim().is_empty() { start } else { at }
}

/// Entries up to three keys deep of a document known to be valid JSON.
fn json_entries(source: &str) -> Vec<Entry> {
    struct Level {
        object: bool,
        /// The key whose value is being read, and where it starts.
        key: Option<(String, usize)>,
    }
    let bytes = source.as_bytes();
    let mut stack: Vec<Level> = Vec::new();
    let mut entries = Vec::new();
    let mut close = |stack: &mut Vec<Level>, end: usize| {
        let Some((_, start)) = stack.last().and_then(|level| level.key.as_ref()).cloned() else { return };
        if stack.len() <= 3 && stack.iter().all(|level| level.object) {
            let path = stack.iter().filter_map(|level| level.key.as_ref().map(|(k, _)| k.clone())).collect();
            entries.push(Entry { path, start: line_start(source, start), end });
        }
        if let Some(level) = stack.last_mut() {
            level.key = None;
        }
    };
    // Where the last value read ends: an entry stops there, not at the comma.
    let (mut i, mut last) = (0, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let mut end = i + 1;
                while end < bytes.len() && bytes[end] != b'"' {
                    end += if bytes[end] == b'\\' { 2 } else { 1 };
                }
                let end = (end + 1).min(bytes.len());
                if let Some(level) = stack.last_mut()
                    && level.object
                    && level.key.is_none()
                {
                    let key = serde_json::from_str::<String>(&source[i..end]).unwrap_or_default();
                    level.key = Some((key, i));
                }
                (i, last) = (end, end);
                continue;
            }
            open @ (b'{' | b'[') => stack.push(Level { object: open == b'{', key: None }),
            b'}' | b']' => {
                close(&mut stack, last);
                stack.pop();
                last = i + 1;
            }
            b',' => {
                close(&mut stack, i + 1);
                last = i + 1;
            }
            c if !c.is_ascii_whitespace() && c != b':' => last = i + 1,
            _ => {}
        }
        i += 1;
    }
    entries
}

/// Entries up to three keys deep of block-style YAML, by indentation.
fn yaml_entries(source: &str) -> Vec<Entry> {
    // (indent, key, start) of the keys that are still open.
    let mut open: Vec<(usize, String, usize)> = Vec::new();
    let mut entries = Vec::new();
    let mut offset = 0;
    // The end of the last line that said something.
    let mut last = 0;
    let finish = |open: &mut Vec<(usize, String, usize)>, indent: usize, end: usize, entries: &mut Vec<Entry>| {
        while open.last().is_some_and(|(open_indent, ..)| *open_indent >= indent) {
            if open.len() <= 3 {
                let path = open.iter().map(|(_, key, _)| key.clone()).collect();
                let start = open.last().map_or(0, |(.., start)| *start);
                entries.push(Entry { path, start, end });
            }
            open.pop();
        }
    };
    for line in source.split_inclusive('\n') {
        let content = line.trim_start_matches(' ');
        let indent = line.len() - content.len();
        let content = content.trim_end();
        if !content.is_empty() && !content.starts_with('#') {
            finish(&mut open, indent, last, &mut entries);
            // Deeper than a third key cannot matter, and may be a block of text.
            let parent_indent = open.last().map(|(indent, ..)| *indent);
            let child = open.len() < 3 && parent_indent.is_none_or(|parent| indent > parent);
            if child && let Some(key) = yaml_key(content) {
                // A deeper line of a key that is not a mapping is not a child of it.
                let siblings_indent = entries
                    .iter()
                    .rev()
                    .find(|e| e.path.len() == open.len() + 1 && open.iter().zip(&e.path).all(|(o, k)| &o.1 == k))
                    .map(|e| source[e.start..].len() - source[e.start..].trim_start_matches(' ').len());
                if siblings_indent.is_none_or(|sibling| sibling == indent) {
                    open.push((indent, key, offset));
                }
            }
            last = offset + line.len();
        }
        offset += line.len();
    }
    finish(&mut open, 0, last, &mut entries);
    entries
}

/// The key of a `key:` or `key: value` line.
fn yaml_key(content: &str) -> Option<String> {
    if content.starts_with('-') {
        return None;
    }
    let (key, rest) = match content.chars().next()? {
        quote @ ('"' | '\'') => {
            let end = content[1..].find(quote)? + 1;
            (&content[1..end], content[end + 1..].strip_prefix(':')?)
        }
        _ => {
            let colon = content.find(": ").or_else(|| content.strip_suffix(':').map(str::len))?;
            (&content[..colon], &content[colon + 1..])
        }
    };
    (rest.is_empty() || rest.starts_with(' ')).then(|| key.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(source: &str, json: bool) -> Vec<(String, &str)> {
        chunk(source, json, ChunkOptions::default())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| Some((p.symbol?, &source[p.start_byte..p.end_byte])))
            .collect()
    }

    const YAML: &str = "openapi: 3.0.3\ninfo:\n  title: Billing\n  description: |\n    Notes: with colons\n      and indents\npaths:\n  /invoices:\n    parameters:\n      - name: tenant\n    get:\n      summary: List invoices\n      responses:\n        '200':\n          description: ok\n\n    post:\n      summary: Create an invoice\n  \"/invoices/{id}\":\n    delete:\n      summary: Void one\ncomponents:\n  schemas:\n    Invoice:\n      type: object\n      properties:\n        get:\n          type: string\n    Money: {type: number}\n";

    #[test]
    fn yaml_operations_and_schemas() {
        let chunks = named(YAML, false);
        let symbols: Vec<_> = chunks.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(symbols, ["GET /invoices", "POST /invoices", "DELETE /invoices/{id}", "Invoice", "Money"]);
        assert_eq!(
            chunks[0].1,
            "    get:\n      summary: List invoices\n      responses:\n        '200':\n          description: ok\n"
        );
        assert!(chunks[3].1.contains("type: string") && !chunks[3].1.contains("Money"));
        // The rest of the file is still there.
        let all = chunk(YAML, false, ChunkOptions::default()).unwrap();
        assert!(all.iter().any(|p| p.symbol.is_none() && YAML[p.start_byte..p.end_byte].contains("title: Billing")));
    }

    #[test]
    fn json_operations_and_schemas() {
        let source = "{\n  \"swagger\": \"2.0\",\n  \"paths\": {\n    \"/pay\": {\n      \"post\": {\n        \"summary\": \"Pay { now }, \\\"quoted\\\"\",\n        \"tags\": [\"a\", \"b\"]\n      },\n      \"parameters\": []\n    }\n  },\n  \"definitions\": {\n    \"Payment\": { \"type\": \"object\" }\n  }\n}\n";
        let chunks = named(source, true);
        let symbols: Vec<_> = chunks.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(symbols, ["POST /pay", "Payment"]);
        assert!(
            chunks[0].1.trim_start().starts_with("\"post\"") && chunks[0].1.trim_end().ends_with("},"),
            "{:?}",
            chunks[0].1
        );
        assert!(chunks[1].1.contains("\"object\""));
    }

    #[test]
    fn other_files_and_broken_ones_are_left_to_text_chunking() {
        for (source, json) in [
            ("services:\n  web:\n    image: x\n", false),
            ("# mentions openapi\nkey: value\n", false),
            ("openapi: 3.0.0\npaths: [unclosed\n", false),
            ("openapi: 3.0.0\npaths: {/a: {get: {}}}\n", false),
            ("{\"openapi\": \"3\", \"paths\": ", true),
        ] {
            assert!(chunk(source, json, ChunkOptions::default()).is_none(), "{source:?}");
        }
    }
}
