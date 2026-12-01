//! One chunk per `CREATE TABLE` and `CREATE VIEW`, so a question about a
//! table finds its definition and not a slice of the whole schema.
//!
//! This is a statement splitter, not a SQL parser: it knows strings, quoted
//! names, comments and dollar quoting well enough to find where statements
//! end. Anything it cannot split is chunked as text.

use super::{ChunkKind, ChunkOptions, Piece, text};

/// A statement with what precedes it (comments, blank lines).
struct Statement {
    start: usize,
    end: usize,
}

/// `None`: chunk the file as text.
pub(super) fn chunk(source: &str, options: ChunkOptions) -> Option<Vec<Piece>> {
    let statements = split(source)?;
    let definitions: Vec<(usize, usize, String)> = statements
        .iter()
        .filter_map(|s| {
            let body = &source[s.start..s.end];
            let name = defined(body)?;
            Some((s.start + leading_blank_lines(body), s.end, name))
        })
        .collect();
    if definitions.is_empty() {
        return None;
    }
    let ranges = definitions.into_iter().map(|(start, end, name)| (start, end, ChunkKind::Type, name, None)).collect();
    Some(text::around(source, ranges, options))
}

/// Statements, each from the end of the one before to its `;` (or a `GO`
/// line). `None` when a string or comment never ends, or the file changes the
/// delimiter.
fn split(source: &str) -> Option<Vec<Statement>> {
    let bytes = source.as_bytes();
    let mut statements = Vec::new();
    let (mut start, mut i) = (0, 0);
    let skip_to = |from: usize, end: &str| source[from..].find(end).map(|at| from + at + end.len());
    while i < bytes.len() {
        let line_start = i == 0 || bytes[i - 1] == b'\n';
        if line_start {
            let line = source[i..].split('\n').next().unwrap_or_default().trim();
            if line.eq_ignore_ascii_case("go") {
                let next = skip_to(i, "\n").unwrap_or(bytes.len());
                statements.push(Statement { start, end: next });
                (start, i) = (next, next);
                continue;
            }
            if line.get(..10).is_some_and(|word| word.eq_ignore_ascii_case("delimiter ")) {
                return None;
            }
        }
        match bytes[i] {
            b'-' if bytes.get(i + 1) == Some(&b'-') => i = skip_to(i, "\n").map_or(bytes.len(), |at| at - 1),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = skip_to(i + 2, "*/")?,
            // A doubled quote inside is two strings in a row: the same to us.
            quote @ (b'\'' | b'"' | b'`') => i = skip_to(i + 1, std::str::from_utf8(&[quote]).ok()?)?,
            b'[' => i = skip_to(i + 1, "]")?,
            b'$' => {
                let tag_end = source[i + 1..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
                match tag_end.map(|at| i + 1 + at).filter(|&end| bytes[end] == b'$') {
                    Some(end) => i = skip_to(end + 1, &source[i..=end])?,
                    None => i += 1,
                }
            }
            b';' => {
                // The rest of the line (a trailing comment) belongs to it.
                let rest = source[i + 1..].split('\n').next().unwrap_or_default().trim();
                let end = if rest.is_empty() || rest.starts_with("--") {
                    skip_to(i, "\n").unwrap_or(bytes.len())
                } else {
                    i + 1
                };
                statements.push(Statement { start, end });
                (start, i) = (end, end);
            }
            _ => i += 1,
        }
    }
    if start < bytes.len() {
        statements.push(Statement { start, end: bytes.len() });
    }
    Some(statements)
}

fn leading_blank_lines(text: &str) -> usize {
    text.split_inclusive('\n').take_while(|line| line.trim().is_empty()).map(str::len).sum()
}

/// The name a `CREATE TABLE` or `CREATE VIEW` statement defines.
fn defined(statement: &str) -> Option<String> {
    let code: String =
        statement.lines().map(|line| line.split("--").next().unwrap_or_default()).collect::<Vec<_>>().join(" ");
    let code = match (code.find("/*"), code.rfind("*/")) {
        (Some(from), Some(to)) if from < to => format!("{} {}", &code[..from], &code[to + 2..]),
        _ => code,
    };
    let mut words = code.split(|c: char| c.is_whitespace() || c == '(').filter(|w| !w.is_empty());
    if !words.next()?.eq_ignore_ascii_case("create") {
        return None;
    }
    // `OR REPLACE`, `TEMPORARY`, `MATERIALIZED`, a view's options...
    let found = words.by_ref().take(8).any(|w| w.eq_ignore_ascii_case("table") || w.eq_ignore_ascii_case("view"));
    if !found {
        return None;
    }
    let name = words.find(|w| !["if", "not", "exists"].iter().any(|skip| w.eq_ignore_ascii_case(skip)))?;
    let name = name.trim_end_matches([';', ')']).replace(['"', '`', '[', ']'], "");
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn symbols(source: &str) -> Option<Vec<(Option<String>, &str)>> {
        let pieces = chunk(source, ChunkOptions::default())?;
        Some(pieces.into_iter().map(|p| (p.symbol, &source[p.start_byte..p.end_byte])).collect())
    }

    #[test]
    fn each_table_and_view_is_a_chunk_with_its_comment() {
        let source = "SET search_path = shop;\n\n-- Orders; one per cart.\nCREATE TABLE IF NOT EXISTS shop.orders (\n  id int,\n  note text DEFAULT 'a;b' -- why; not\n);\n\ncreate or replace view \"Open Orders\" as select ';' from shop.orders;\nCREATE INDEX i ON shop.orders (id);\nCREATE MATERIALIZED VIEW totals AS SELECT 1;\n";
        let chunks = symbols(source).unwrap();
        let named: Vec<_> = chunks.iter().filter_map(|(s, _)| s.as_deref()).collect();
        assert_eq!(named, ["shop.orders", "Open", "totals"]);
        let orders = chunks.iter().find(|(s, _)| s.as_deref() == Some("shop.orders")).unwrap().1;
        assert!(orders.starts_with("-- Orders; one per cart.\n") && orders.trim_end().ends_with(");"), "{orders:?}");
        // Nothing of the file is left out.
        assert!(chunks.iter().any(|(s, text)| s.is_none() && text.contains("CREATE INDEX")));
        assert!(chunks.iter().any(|(_, text)| text.contains("SET search_path")));
    }

    #[test]
    fn dollar_quotes_go_batches_and_brackets() {
        let source = "CREATE FUNCTION f() RETURNS int AS $body$ select 1; $body$ LANGUAGE sql;\nCREATE TABLE [dbo].[Users] (\n id int\n)\nGO\nCREATE VIEW v AS SELECT 1\nGO\n";
        let named: Vec<_> = symbols(source).unwrap().into_iter().filter_map(|(s, _)| s).collect();
        assert_eq!(named, ["dbo.Users", "v"]);
    }

    #[test]
    fn what_cannot_be_split_is_left_to_text_chunking() {
        for source in [
            "CREATE TABLE t (a text DEFAULT 'open);\n",
            "/* never closed\nCREATE TABLE t (a int);\n",
            "DELIMITER //\nCREATE TABLE t (a int)//\n",
            "SELECT 1;\n",
        ] {
            assert!(chunk(source, ChunkOptions::default()).is_none(), "{source:?}");
        }
    }
}
