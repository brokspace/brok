//! A compact, incremental BM25 full-text index.
//!
//! This is the text half of hybrid search, and the whole of it when
//! embeddings are disabled. It is tuned for code:
//!
//! - identifiers are indexed whole *and* split on `snake_case` /
//!   `camelCase` boundaries, so `parseConfig`, `parse_config` and
//!   "parse config" all find each other;
//! - removals are lazy (tombstones) and the index compacts itself once a
//!   quarter of the documents are dead.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

const K1: f32 = 1.2;
const B: f32 = 0.75;
const FORMAT_VERSION: u32 = 1;

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "in", "is", "it", "of", "on", "or", "that", "the",
    "this", "to", "was", "with",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Doc {
    chunk_id: String,
    path: String,
    len: u32,
    live: bool,
}

/// BM25 index over chunks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bm25Index {
    version: u32,
    docs: Vec<Doc>,
    /// term → (doc slot, term frequency)
    postings: HashMap<String, Vec<(u32, u16)>>,
    by_path: HashMap<String, Vec<u32>>,
    live: u32,
    total_len: u64,
}

impl Default for Bm25Index {
    fn default() -> Self {
        Self {
            version: FORMAT_VERSION,
            docs: Vec::new(),
            postings: HashMap::new(),
            by_path: HashMap::new(),
            live: 0,
            total_len: 0,
        }
    }
}

impl Bm25Index {
    /// Loads an index file, or returns an empty index when it is missing,
    /// unreadable, from another format version or not what [`Self::save`]
    /// writes (the file may have come with a repository: a search must not
    /// panic on it).
    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = std::fs::read(path) else { return Self::default() };
        match postcard::from_bytes::<Self>(&bytes) {
            Ok(index) if index.version == FORMAT_VERSION && index.is_sound() => index,
            _ => {
                tracing::warn!(path = %path.display(), "BM25 index is unreadable; it will be rebuilt");
                Self::default()
            }
        }
    }

    /// Whether the parts agree with each other: every slot names a document,
    /// and the counts are those of the documents. What this index writes always
    /// is; a file made by hand may not be, and searching it would index out of
    /// bounds.
    fn is_sound(&self) -> bool {
        let docs = self.docs.len();
        let inside = |slot: &u32| (*slot as usize) < docs;
        let live = self.docs.iter().filter(|doc| doc.live).count();
        let total_len: u64 = self.docs.iter().filter(|doc| doc.live).map(|doc| u64::from(doc.len)).sum();
        u32::try_from(docs).is_ok()
            && self.live as usize == live
            && self.total_len == total_len
            && self.postings.values().all(|postings| postings.iter().all(|(slot, _)| inside(slot)))
            && self.by_path.values().all(|slots| slots.iter().all(inside))
    }

    /// Persists the index atomically.
    pub fn save(&self, path: &Path) -> Result<()> {
        let bytes = postcard::to_stdvec(self).context("serializing BM25 index")?;
        brok_core::fsutil::write_atomic(path, &bytes)?;
        Ok(())
    }

    /// Number of live documents.
    pub fn len(&self) -> usize {
        self.live as usize
    }

    /// Whether the index has no live document.
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Indexes one chunk.
    pub fn add(&mut self, chunk_id: &str, path: &str, text: &str) {
        let slot = u32::try_from(self.docs.len()).expect("more than u32::MAX documents");
        let mut frequencies: HashMap<String, u16> = HashMap::new();
        let mut len = 0u32;
        for token in tokenize(text) {
            len += 1;
            let tf = frequencies.entry(token).or_default();
            *tf = tf.saturating_add(1);
        }
        for (term, tf) in frequencies {
            self.postings.entry(term).or_default().push((slot, tf));
        }
        self.docs.push(Doc { chunk_id: chunk_id.to_owned(), path: path.to_owned(), len, live: true });
        self.by_path.entry(path.to_owned()).or_default().push(slot);
        self.live += 1;
        self.total_len += u64::from(len);
    }

    /// Removes every chunk of `path`.
    pub fn remove_path(&mut self, path: &str) {
        let Some(slots) = self.by_path.remove(path) else { return };
        for slot in slots {
            let doc = &mut self.docs[slot as usize];
            if doc.live {
                doc.live = false;
                self.live -= 1;
                self.total_len -= u64::from(doc.len);
            }
        }
        let dead = self.docs.len() - self.live as usize;
        if dead > 1024 && dead * 4 > self.docs.len() {
            self.compact();
        }
    }

    /// The term an identifier is indexed under, whole: `load_config` and
    /// `loadConfig` are found by it, not by their parts. `None` for text that
    /// is not one identifier, or that is too short or too common to index.
    pub fn term_of(name: &str) -> Option<String> {
        if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return None;
        }
        tokenize(name).next()
    }

    /// Every live chunk holding `term` (see [`Bm25Index::term_of`]), in the
    /// order they were indexed, and how many there are; at most `limit` ids.
    /// Exact, unlike a ranked search: nothing below a score is left out.
    pub fn with_term(&self, term: &str, limit: usize) -> (Vec<(String, String)>, usize) {
        let Some(postings) = self.postings.get(term) else { return (Vec::new(), 0) };
        let mut found = Vec::new();
        let mut total = 0;
        for &(slot, _) in postings {
            let doc = &self.docs[slot as usize];
            if !doc.live {
                continue;
            }
            total += 1;
            if found.len() < limit {
                found.push((doc.chunk_id.clone(), doc.path.clone()));
            }
        }
        (found, total)
    }

    /// Ids of the live chunks of `path`, in the order they were indexed.
    pub fn of_path(&self, path: &str) -> Vec<String> {
        let live = |slot: &u32| Some(&self.docs[*slot as usize]).filter(|doc| doc.live).map(|doc| doc.chunk_id.clone());
        self.by_path.get(path).into_iter().flatten().filter_map(live).collect()
    }

    /// Top `k` chunk ids for `query`, best first.
    pub fn search(&self, query: &str, k: usize) -> Vec<(String, f32)> {
        let (_, ranked) = self.score(query, k);
        ranked.into_iter().map(|(slot, score, _)| (self.docs[slot as usize].chunk_id.clone(), score)).collect()
    }

    /// Top `k` chunk ids for `query` with a relevance between 0 and 1 that
    /// compares across indexes (BM25 scores do not: they depend on each
    /// corpus): the share of the query's terms a chunk contains, times its
    /// score relative to the best one here.
    pub fn search_relevance(&self, query: &str, k: usize) -> Vec<(String, f32)> {
        let (terms, ranked) = self.score(query, k);
        let top = ranked.first().map_or(1.0, |r| r.1.max(f32::EPSILON));
        ranked
            .into_iter()
            .map(|(slot, score, matched)| {
                let coverage = f32::from(matched) / terms.max(1) as f32;
                (self.docs[slot as usize].chunk_id.clone(), coverage * score / top)
            })
            .collect()
    }

    /// Number of distinct query terms, and the `k` best matching documents as
    /// (slot, BM25 score, terms matched), best first.
    fn score(&self, query: &str, k: usize) -> (usize, Vec<(u32, f32, u16)>) {
        let mut terms: Vec<String> = tokenize(query).collect();
        terms.sort();
        terms.dedup();
        if self.live == 0 {
            return (terms.len(), Vec::new());
        }
        let n = self.live as f32;
        let avg_len = (self.total_len as f32 / self.live as f32).max(1.0);

        let mut scores: HashMap<u32, (f32, u16)> = HashMap::new();
        for term in &terms {
            let Some(postings) = self.postings.get(term) else { continue };
            let live = |slot: &u32| self.docs[*slot as usize].live;
            // Without tombstones every posting is live: no need to count them.
            let df = if self.docs.len() == self.live as usize {
                postings.len()
            } else {
                postings.iter().filter(|(slot, _)| live(slot)).count()
            };
            if df == 0 {
                continue;
            }
            let df = df as f32;
            let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
            for &(slot, tf) in postings.iter().filter(|(slot, _)| live(slot)) {
                let tf = f32::from(tf);
                let len = self.docs[slot as usize].len as f32;
                let score = idf * tf * (K1 + 1.0) / (tf + K1 * (1.0 - B + B * len / avg_len));
                let entry = scores.entry(slot).or_default();
                entry.0 += score;
                entry.1 += 1;
            }
        }

        let mut ranked: Vec<(u32, f32, u16)> =
            scores.into_iter().map(|(slot, (score, matched))| (slot, score, matched)).collect();
        keep_best(&mut ranked, k);
        (terms.len(), ranked)
    }

    /// Drops tombstones and renumbers documents.
    pub fn compact(&mut self) {
        let mut remap = vec![u32::MAX; self.docs.len()];
        let mut docs = Vec::with_capacity(self.live as usize);
        for (old, doc) in std::mem::take(&mut self.docs).into_iter().enumerate() {
            if doc.live {
                remap[old] = docs.len() as u32;
                docs.push(doc);
            }
        }
        self.docs = docs;
        self.postings.retain(|_, postings| {
            postings.retain_mut(|(slot, _)| {
                let new = remap[*slot as usize];
                *slot = new;
                new != u32::MAX
            });
            !postings.is_empty()
        });
        for slots in self.by_path.values_mut() {
            slots.retain_mut(|slot| {
                let new = remap[*slot as usize];
                *slot = new;
                new != u32::MAX
            });
        }
        self.by_path.retain(|_, slots| !slots.is_empty());
    }
}

/// Leaves the `k` best of `ranked`, best first: higher score, then lower
/// slot. Only those are sorted, which matters for terms in most documents.
fn keep_best(ranked: &mut Vec<(u32, f32, u16)>, k: usize) {
    let best_first = |a: &(u32, f32, u16), b: &(u32, f32, u16)| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0));
    if k == 0 {
        ranked.clear();
    } else if k < ranked.len() {
        ranked.select_nth_unstable_by(k - 1, best_first);
        ranked.truncate(k);
    }
    // Slots are unique, so the order is total and an unstable sort is exact.
    ranked.sort_unstable_by(best_first);
}

/// Code-aware tokenizer: lowercase alphanumeric words, plus the parts of
/// `snake_case` and `camelCase` identifiers.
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
    #[test]
    fn relevance_compares_across_indexes() {
        // A big index with a partial match, a tiny one with a full match.
        let mut big = super::Bm25Index::default();
        for i in 0..50 {
            big.add(&format!("noise{i}"), "noise.rs", "fn unrelated() {}");
        }
        big.add("user", "users.rs", "fn create_user(name: &str) {}");
        let mut tiny = super::Bm25Index::default();
        tiny.add("order", "orders.rs", "fn create_order(cart: &Cart) {}");

        let big_hit = big.search_relevance("createOrder", 5)[0].clone();
        let tiny_hit = tiny.search_relevance("createOrder", 5)[0].clone();
        assert_eq!((big_hit.0.as_str(), tiny_hit.0.as_str()), ("user", "order"));
        assert!(tiny_hit.1 > big_hit.1, "{tiny_hit:?} vs {big_hit:?}");
        assert!((0.0..=1.0).contains(&tiny_hit.1));
    }

    use super::*;

    /// Scoring as it was before top-k selection: score everything, sort all.
    fn reference(index: &Bm25Index, query: &str) -> Vec<(String, f32)> {
        let mut terms: Vec<String> = tokenize(query).collect();
        terms.sort();
        terms.dedup();
        let n = index.live as f32;
        let avg_len = (index.total_len as f32 / index.live as f32).max(1.0);
        let mut scores: HashMap<u32, f32> = HashMap::new();
        for term in &terms {
            let Some(postings) = index.postings.get(term) else { continue };
            let live: Vec<_> = postings.iter().filter(|(slot, _)| index.docs[*slot as usize].live).collect();
            let df = live.len() as f32;
            let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
            for &&(slot, tf) in &live {
                let (tf, len) = (f32::from(tf), index.docs[slot as usize].len as f32);
                *scores.entry(slot).or_default() += idf * tf * (K1 + 1.0) / (tf + K1 * (1.0 - B + B * len / avg_len));
            }
        }
        let mut ranked: Vec<(u32, f32)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.into_iter().map(|(slot, score)| (index.docs[slot as usize].chunk_id.clone(), score)).collect()
    }

    #[test]
    fn top_k_matches_a_full_sort_with_ties_and_tombstones() {
        let mut index = Bm25Index::default();
        for i in 0..400 {
            // Few distinct shapes, so many documents tie exactly.
            let text = format!("{}{}", "alpha ".repeat(1 + i % 3), if i % 7 == 0 { "beta gamma" } else { "delta" });
            index.add(&format!("c{i}"), &format!("f{i}.rs"), &text);
        }
        let check = |index: &Bm25Index| {
            for query in ["alpha", "beta", "alpha beta delta", "gamma alpha", "missing"] {
                let full = reference(index, query);
                for k in [0, 1, 2, 10, 57, 100, full.len(), full.len() + 5] {
                    assert_eq!(index.search(query, k), full[..k.min(full.len())], "{query} k={k}");
                }
            }
        };
        check(&index);
        // Few enough removals to leave tombstones instead of compacting.
        for i in (0..400).step_by(5) {
            index.remove_path(&format!("f{i}.rs"));
        }
        assert!(index.docs.len() > index.len(), "tombstones expected");
        check(&index);
    }

    #[test]
    fn chunks_are_found_by_a_whole_identifier() {
        let mut index = Bm25Index::default();
        index.add("1", "a.rs", "fn load_config() {}");
        index.add("2", "b.rs", "let c = load_config();");
        index.add("3", "c.rs", "fn load(config: Config) {}");
        index.add("4", "d.rs", "loadConfig(path)");
        index.remove_path("b.rs");
        let term = Bm25Index::term_of("load_config").unwrap();
        assert_eq!(index.with_term(&term, 10), (vec![("1".to_owned(), "a.rs".to_owned())], 1));
        let term = Bm25Index::term_of("loadConfig").unwrap();
        assert_eq!(index.with_term(&term, 10).1, 1);
        assert_eq!(Bm25Index::term_of("load"), Some("load".to_owned()));
        assert_eq!(Bm25Index::term_of("a.b"), None);
        assert_eq!(Bm25Index::term_of("the"), None);
        let (some, total) = index.with_term(&Bm25Index::term_of("fn").unwrap(), 1);
        assert_eq!((some.len(), total), (1, 2));
    }

    #[test]
    fn an_index_that_was_written_by_hand_is_not_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bm25.bin");
        let mut index = Bm25Index::default();
        for i in 0..40 {
            index.add(&i.to_string(), &format!("f{}.rs", i % 7), "fn load_config() {}");
        }
        for path in ["f1.rs", "f2.rs"] {
            index.remove_path(path);
        }
        index.save(&path).unwrap();
        assert_eq!(Bm25Index::load(&path).len(), index.len(), "an index it wrote is kept, tombstones included");
        assert!(!Bm25Index::load(&path).search("load config", 5).is_empty());

        type Damage = (&'static str, fn(&mut Bm25Index));
        let damaged: [Damage; 5] = [
            ("a posting past the documents", |i| i.postings.values_mut().next().unwrap().push((9_999, 1))),
            ("a path past the documents", |i| i.by_path.values_mut().next().unwrap().push(u32::MAX)),
            ("more live documents than there are", |i| i.live += 1),
            ("fewer live documents than there are", |i| i.live -= 1),
            ("a length that is not the documents'", |i| i.total_len += 1),
        ];
        for (what, damage) in damaged {
            let mut crafted = index.clone();
            damage(&mut crafted);
            crafted.save(&path).unwrap();
            let loaded = Bm25Index::load(&path);
            assert!(loaded.is_empty(), "{what}: loaded");
            // Searching what was loaded cannot index out of bounds.
            assert!(loaded.search("load config", 5).is_empty(), "{what}");
        }
    }

    #[test]
    fn tokenizer_splits_identifiers() {
        let tokens: Vec<String> = tokenize("fn parseHTTPConfig(user_id: u32) -> the Result").collect();
        assert_eq!(
            tokens,
            vec!["fn", "parsehttpconfig", "parse", "http", "config", "user_id", "user", "id", "u32", "result"]
        );
    }

    #[test]
    fn ranks_relevant_documents_first() {
        let mut index = Bm25Index::default();
        index.add("1", "a.rs", "fn parse_config(path: &Path) -> Config");
        index.add("2", "b.rs", "fn render_page(page: Page) -> Html");
        index.add("3", "c.rs", "struct Config { verbose: bool }");
        let hits = index.search("parse config", 10);
        assert_eq!(hits[0].0, "1");
        assert_eq!(hits.len(), 2);
        assert!(index.search("nothing matches", 10).is_empty());
    }

    #[test]
    fn removal_and_compaction() {
        let mut index = Bm25Index::default();
        for i in 0..3000 {
            index.add(&i.to_string(), &format!("f{i}.rs"), &format!("token{} shared", i % 3));
        }
        for i in 0..2000 {
            index.remove_path(&format!("f{i}.rs"));
        }
        assert_eq!(index.len(), 1000);
        assert!(index.docs.len() < 3000, "compaction should have run");
        let hits = index.search("shared", 5000);
        assert_eq!(hits.len(), 1000);
        assert!(hits.iter().all(|(id, _)| id.parse::<u32>().unwrap() >= 2000));
    }

    #[test]
    fn persistence_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bm25.bin");
        let mut index = Bm25Index::default();
        index.add("1", "a.rs", "hello world");
        index.save(&path).unwrap();
        let loaded = Bm25Index::load(&path);
        assert_eq!(loaded.search("hello", 1)[0].0, "1");
        assert!(Bm25Index::load(&dir.path().join("missing")).is_empty());
    }
}
