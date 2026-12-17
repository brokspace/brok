//! Token estimates and BM25 terms, the same as `brok pack` and the workspace index use (`brok-index`: `pack.rs`
//! `estimate_tokens`, `bm25.rs` `tokenize`). Copied rather than depended on so this crate stays small and pure Rust;
//! a test in `brok-cli` checks that both give the same results.

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "in", "is", "it", "of", "on", "or", "that", "the",
    "this", "to", "was", "with",
];

/// The conservative estimate brok budgets with: ASCII counts one token per three characters, rounded up, every other
/// character one token.
pub fn estimate_tokens(text: &str) -> usize {
    let (mut ascii, mut other) = (0usize, 0usize);
    for c in text.chars() {
        if c.is_ascii() {
            ascii += 1;
        } else {
            other += 1;
        }
    }
    ascii.div_ceil(3) + other
}

/// The BM25 terms of a text: lowercase words and the parts of identifiers, without stop words or one-letter words.
pub fn tokenize(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
        .flat_map(|word| {
            let parts = split_identifier(word);
            let whole = (parts.len() > 1).then(|| word.trim_matches('_').to_lowercase());
            whole.into_iter().chain(parts)
        })
        .filter(|token| token.len() > 1 && !STOPWORDS.contains(&token.as_str()))
}

fn split_identifier(word: &str) -> Vec<String> {
    let mut parts = Vec::new();
    for segment in word.split('_').filter(|s| !s.is_empty()) {
        let chars: Vec<char> = segment.chars().collect();
        let mut start = 0;
        for i in 1..chars.len() {
            let (prev, cur) = (chars[i - 1], chars[i]);
            let next_is_lower = chars.get(i + 1).is_some_and(|c| c.is_lowercase());
            let boundary = (prev.is_lowercase() && cur.is_uppercase())
                || (prev.is_uppercase() && cur.is_uppercase() && next_is_lower);
            if boundary {
                parts.push(chars[start..i].iter().collect::<String>().to_lowercase());
                start = i;
            }
        }
        parts.push(chars[start..].iter().collect::<String>().to_lowercase());
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_estimated_conservatively() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcd"), 2);
        assert_eq!(estimate_tokens("é"), 1);
    }

    #[test]
    fn identifiers_are_split() {
        let tokens: Vec<String> = tokenize("fn parseHTTPConfig(user_id: u32) -> the Result").collect();
        assert_eq!(
            tokens,
            vec!["fn", "parsehttpconfig", "parse", "http", "config", "user_id", "user", "id", "u32", "result"]
        );
    }
}
