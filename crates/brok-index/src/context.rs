//! Review context: the code around a change, looked up in the existing index
//! (brokspace/brok#170, [ADR 0024](https://github.com/brokspace/brok/blob/staging/docs/adr/0024-pr-intelligence-boundaries.md)).
//!
//! There is no call graph. For each symbol the change touches, this looks up
//! every chunk whose text holds the name as a whole identifier (the BM25
//! postings of that term: exact, not ranked) and sorts what it finds:
//!
//! - a **definition** when the chunker named the chunk after the symbol, or
//!   a line of it looks like the symbol's definition;
//! - a **test** when it mentions the name from a test file or test module;
//! - a **reference** otherwise: a likely caller or user.
//!
//! Tests and references are found by name, so they are approximate: another
//! symbol with the same name looks the same.
//!
//! The lookup is bounded (symbols, items per symbol, items, bytes, time) and
//! deterministic: the same index, change and limits give the same context.
//! Excerpts are the indexed text. Files of the workspace are only looked at
//! to tell whether their index entry is current: size and time, and the
//! content's hash when only the time differs, as `brok index` does. It never
//! follows a symbolic link and never looks outside the workspace: no linked workspace, no memory, no model, no
//! network. An index that is missing, stale or cut short by the limits is
//! reported as such, never as complete.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::time::{Instant, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use brok_core::config::ReviewContextConfig;
use brok_core::memory::mask_secrets;
use brok_core::review::{
    ContextBasis, ContextItem, ContextKind, ContextLimits, ContextMethod, ContextStatus, Location, ReviewContext,
    definition_name, is_test_path,
};
use brok_core::{PartitionMap, Workspace};
use globset::{Glob, GlobSet, GlobSetBuilder};
use sha2::{Digest, Sha256};

use crate::bm25::Bm25Index;
use crate::chunk::Chunk;
use crate::index::FileFilter;
use crate::partition_index::PartitionIndex;

/// Chunks read per symbol and partition; more are counted, not read.
const MAX_CANDIDATES: usize = 200;
/// Definitions and tests kept per symbol before references fill the rest.
const FIRST_DEFINITIONS: usize = 2;
const FIRST_TESTS: usize = 2;
/// Lines of a definition's excerpt.
pub(crate) const DEFINITION_LINES: usize = 40;
/// Lines of a reference's excerpt, and characters per line.
const REFERENCE_LINES: usize = 3;
const LINE_CHARS: usize = 200;
/// Bytes of one excerpt.
const MAX_EXCERPT_BYTES: usize = 2_048;
/// Names shorter than this are too common to look up.
pub(crate) const MIN_NAME: usize = 3;

/// A file of the reviewed change, with paths relative to the workspace root.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangedFile {
    /// Path on the new side (the old one for a deleted file).
    pub path: String,
    /// Path on the old side, for a rename.
    pub old_path: Option<String>,
    /// Deleted by the change.
    pub deleted: bool,
    /// Git showed no text for it.
    pub binary: bool,
    /// Names of the definitions the change touches (`files[].symbols`).
    pub symbols: Vec<String>,
}

/// What to look up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextRequest {
    /// The changed files, paths relative to the workspace root.
    pub files: Vec<ChangedFile>,
    /// Whether the files on disk are the reviewed new side.
    pub basis: ContextBasis,
    /// Limits and exclusions (`review.context` in `brok.yml`).
    pub limits: ReviewContextConfig,
}

/// Looks up the context of a change in the index of `workspace`. Never
/// fails: what could not be done is in the context's status and notes.
pub async fn review_context(workspace: &Workspace, request: &ContextRequest) -> ReviewContext {
    let started = Instant::now();
    let mut context = unavailable(request.basis, &request.limits, Vec::new());
    context.status = ContextStatus::Complete;
    if let Err(e) = lookup(workspace, request, &mut context, started).await {
        context.status = ContextStatus::Unavailable;
        context.items.clear();
        context.omitted = 0;
        context.notes.push(format!("the index could not be read: {e:#}"));
    }
    context.bytes = context.items.iter().map(|i| i.excerpt.len() as u64).sum();
    context.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    context
}

/// A context with nothing in it, and why.
pub fn unavailable(basis: ContextBasis, limits: &ReviewContextConfig, notes: Vec<String>) -> ReviewContext {
    ReviewContext {
        status: ContextStatus::Unavailable,
        basis,
        notes,
        symbols: Vec::new(),
        items: Vec::new(),
        omitted: 0,
        stale_files: 0,
        bytes: 0,
        limits: ContextLimits {
            max_symbols: limits.max_symbols,
            max_items: limits.max_items,
            max_items_per_symbol: limits.max_items_per_symbol,
            max_bytes: limits.max_bytes,
            max_ms: limits.max_ms,
        },
        duration_ms: 0,
    }
}

/// The partitions of an index, read only, and how they see the disk. Context
/// Packs ([`crate::pack`]) look things up the same way.
pub(crate) struct View<'a> {
    pub(crate) root: std::path::PathBuf,
    pub(crate) parts: &'a [PartitionIndex],
    pub(crate) filter: FileFilter,
    pub(crate) exclude: GlobSet,
    pub(crate) max_file_bytes: u64,
}

impl View<'_> {
    fn record(&self, rel: &str) -> Option<&crate::partition_index::FileRecord> {
        self.parts.iter().find_map(|part| part.files().get(rel))
    }

    /// Whether the index entry of `rel` is what is on disk now. A file that
    /// is neither indexed nor on disk is current; one on disk that the index
    /// would not take (excluded, too large, binary) too.
    pub(crate) fn current(&self, rel: &str, binary: bool) -> bool {
        match (self.record(rel), on_disk(&self.root, rel)) {
            (Some(record), Some((size, modified))) if record.size == size && record.modified == modified => true,
            // Same size, other time (a checkout rewrites files): compare the content.
            (Some(record), Some((size, _))) => {
                record.size == size
                    && size <= self.max_file_bytes
                    && std::fs::read(self.root.join(rel))
                        .is_ok_and(|bytes| hex::encode(Sha256::digest(&bytes)) == record.hash)
            }
            (Some(_), None) => false,
            (None, Some((size, _))) => binary || !self.filter.allows(rel) || size > self.max_file_bytes,
            (None, None) => true,
        }
    }

    /// Whether chunks of `rel` may be context: allowed by the index settings
    /// and `review.context.exclude`, and a path the report can hold.
    pub(crate) fn usable(&self, rel: &str) -> bool {
        is_inside(rel) && self.filter.allows(rel) && !self.exclude.is_match(rel)
    }
}

/// Size and modification time (ns since the epoch, as the indexer records
/// it) of a regular file inside `root`; never follows a symbolic link, in the
/// file or a folder on the way to it.
fn on_disk(root: &Path, rel: &str) -> Option<(u64, u64)> {
    if !is_inside(rel) {
        return None;
    }
    let meta =
        brok_core::fsutil::metadata_without_links(root, &root.join(rel)).ok().filter(std::fs::Metadata::is_file)?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
    Some((meta.len(), modified))
}

/// A relative path with `/` that cannot leave the folder it is joined to.
pub(crate) fn is_inside(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.contains('\\')
        && rel.as_bytes().get(1) != Some(&b':')
        && !rel.chars().any(char::is_control)
        && rel.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

/// The indexed partitions of `workspace`, read only, and a note for each one
/// that could not be read.
pub(crate) async fn open_partitions(workspace: &Workspace) -> (Vec<PartitionIndex>, Vec<String>) {
    let (paths, config) = (workspace.paths(), workspace.config());
    let mut parts = Vec::new();
    let mut failed = Vec::new();
    for partition in PartitionMap::discover(workspace.root(), config.workspace.submodules).iter() {
        if !partition.database_dir(paths).exists() {
            continue;
        }
        match PartitionIndex::open(paths, partition.clone(), config.index.store, None, false).await {
            Ok(part) => parts.push(part.with_ann(crate::store::ann::Settings::from_config(&config.index))),
            Err(e) => failed.push(format!("partition `{}` could not be read: {e:#}", partition.id)),
        }
    }
    (parts, failed)
}

async fn lookup(
    workspace: &Workspace,
    request: &ContextRequest,
    context: &mut ReviewContext,
    started: Instant,
) -> Result<()> {
    let paths = workspace.paths();
    let config = workspace.config();
    if crate::needs_conversion(&paths.databases) {
        context.status = ContextStatus::Unavailable;
        context.notes.push(
            "the index was made with LanceDB, which this brok cannot read: run `brok index --rebuild` for review context"
                .into(),
        );
        return Ok(());
    }
    let (parts, failed) = open_partitions(workspace).await;
    for note in failed {
        context.status = ContextStatus::Partial;
        context.notes.push(note);
    }
    if parts.iter().all(|part| part.files().is_empty()) {
        context.status = ContextStatus::Unavailable;
        context.notes.push("this workspace has no index yet: run `brok index` for review context".into());
        return Ok(());
    }
    let mut exclude = GlobSetBuilder::new();
    for pattern in &request.limits.exclude {
        exclude.add(Glob::new(pattern).with_context(|| format!("invalid glob `{pattern}` in review.context.exclude"))?);
    }
    let view = View {
        root: workspace.root().to_path_buf(),
        parts: &parts,
        filter: FileFilter::new(&config.index)?,
        exclude: exclude.build()?,
        max_file_bytes: config.index.max_file_kb.saturating_mul(1024),
    };

    // Is the index current for the changed files?
    let mut stale: BTreeSet<String> = BTreeSet::new();
    let mut changed: HashSet<&str> = HashSet::new();
    for file in &request.files {
        changed.insert(&file.path);
        if !view.current(&file.path, file.binary) {
            stale.insert(file.path.clone());
        }
        if let Some(old) = &file.old_path {
            changed.insert(old);
            if !view.current(old, file.binary) {
                stale.insert(old.clone());
            }
        }
    }

    // The symbols to look up, in the order of the diff.
    let mut names: Vec<&str> = Vec::new();
    let mut too_short = 0;
    for name in request.files.iter().flat_map(|f| &f.symbols) {
        if names.contains(&name.as_str()) {
            continue;
        }
        if name.chars().count() < MIN_NAME || Bm25Index::term_of(name).is_none() {
            too_short += 1;
            continue;
        }
        names.push(name);
    }
    let max_symbols = request.limits.max_symbols as usize;
    if names.len() > max_symbols {
        context.status = ContextStatus::Partial;
        context.notes.push(format!(
            "looked up the first {max_symbols} of {} changed symbols (review.context.max_symbols)",
            names.len()
        ));
        names.truncate(max_symbols);
    }
    if too_short > 0 {
        context.notes.push(format!("{too_short} changed symbol(s) too short or too common to look up by name"));
    }
    if names.is_empty() && too_short == 0 {
        context.notes.push("the change touches no definition brok recognizes, so there is nothing to look up".into());
    }

    // What each symbol finds, in order of preference.
    let mut seen: HashSet<String> = HashSet::new();
    let mut found: Vec<Vec<ContextItem>> = Vec::new();
    for (n, name) in names.iter().enumerate() {
        if started.elapsed().as_millis() > u128::from(request.limits.max_ms) {
            context.status = ContextStatus::Partial;
            context.notes.push(format!(
                "ran out of time after {n} of {} symbols (review.context.max_ms is {})",
                names.len(),
                request.limits.max_ms
            ));
            break;
        }
        context.symbols.push((*name).to_owned());
        let (mentioned, unread) = mentions(&view, name).await?;
        if unread > 0 {
            context.status = ContextStatus::Partial;
            context.omitted += u32::try_from(unread).unwrap_or(u32::MAX);
            context.notes.push(format!("`{name}` is in more than {MAX_CANDIDATES} chunks; the others were not read"));
        }
        let mut items = Vec::new();
        for (id, mut item) in mentioned {
            if !seen.insert(id) {
                continue;
            }
            let path = item.location.path.clone();
            item.in_diff = changed.contains(path.as_str());
            let current = !stale.contains(&path) && view.current(&path, false);
            if !current {
                item.stale = true;
                stale.insert(path);
            }
            if !current || (item.in_diff && request.basis != ContextBasis::WorkingTree) {
                item.location.start_line = None;
                item.location.end_line = None;
            }
            items.push(item);
        }
        found.push(prefer(items, request.limits.max_items_per_symbol as usize, &mut context.omitted));
    }

    // One item of each symbol in turn, within the limits.
    let mut bytes = 0u64;
    let mut cut = false;
    let mut queues: Vec<std::vec::IntoIter<ContextItem>> = found.into_iter().map(Vec::into_iter).collect();
    loop {
        let mut any = false;
        for queue in &mut queues {
            let Some(item) = queue.next() else { continue };
            any = true;
            let size = item.excerpt.len() as u64;
            if context.items.len() >= request.limits.max_items as usize || bytes + size > request.limits.max_bytes {
                context.omitted += 1;
                cut = true;
                continue;
            }
            bytes += size;
            context.items.push(item);
        }
        if !any {
            break;
        }
    }
    if context.omitted > 0 {
        context.status = ContextStatus::Partial;
        if cut {
            context.notes.push(format!(
                "{} item(s) left out by the limits (review.context.max_items, max_items_per_symbol, max_bytes)",
                context.omitted
            ));
        }
    }

    if !stale.is_empty() {
        context.status = ContextStatus::Partial;
        context.stale_files = u32::try_from(stale.len()).unwrap_or(u32::MAX);
        context.notes.push(format!(
            "the index is older than {} file(s) on disk, so their lines are left out and what it holds may be out of \
             date: run `brok index`",
            stale.len()
        ));
    }
    if cfg!(not(feature = "ast")) {
        context.notes.push(
            "this brok has no syntax-aware chunking: definitions are recognized by patterns over the indexed text"
                .into(),
        );
    }
    Ok(())
}

/// What the chunks holding `name` are to it, in the order of their paths, each
/// with its chunk id, and how many chunks were over the cap and not read.
pub(crate) async fn mentions(view: &View<'_>, name: &str) -> Result<(Vec<(String, ContextItem)>, usize)> {
    let Some(term) = Bm25Index::term_of(name) else { return Ok((Vec::new(), 0)) };
    let mut chunks: Vec<Chunk> = Vec::new();
    let mut unread = 0;
    for part in view.parts {
        let (ids, total) = part.bm25.with_term(&term, MAX_CANDIDATES);
        unread += total - ids.len();
        let ids: Vec<String> = ids.into_iter().filter(|(_, path)| view.usable(path)).map(|(id, _)| id).collect();
        chunks.extend(part.store.get(&ids).await?);
    }
    chunks.sort_by(|a, b| (&a.path, a.start_line, &a.id).cmp(&(&b.path, b.start_line, &b.id)));
    let mut definitions: HashSet<String> = HashSet::new();
    let mut found = Vec::new();
    for chunk in chunks {
        let Some(item) = classify(&chunk, name) else { continue };
        // A long definition is cut in pieces: keep its first.
        if item.kind == ContextKind::Definition && !definitions.insert(chunk.path.clone()) {
            continue;
        }
        found.push((chunk.id, item));
    }
    Ok((found, unread))
}

/// Definitions first, then tests, then references (places outside the diff
/// before places in it), at most `max` of them; the rest is counted.
fn prefer(items: Vec<ContextItem>, max: usize, omitted: &mut u32) -> Vec<ContextItem> {
    let mut by_kind: BTreeMap<u8, Vec<ContextItem>> = BTreeMap::new();
    for item in items {
        let rank = match item.kind {
            ContextKind::Definition => 0,
            ContextKind::Test => 1,
            _ => 2,
        };
        by_kind.entry(rank).or_default().push(item);
    }
    for list in by_kind.values_mut() {
        // Stable: within a kind, the order of the paths.
        list.sort_by_key(|item| item.in_diff);
    }
    let mut take = |rank: u8, n: usize| -> Vec<ContextItem> {
        let list = by_kind.entry(rank).or_default();
        list.drain(..n.min(list.len())).collect()
    };
    let mut ordered = take(0, FIRST_DEFINITIONS);
    ordered.extend(take(1, FIRST_TESTS));
    ordered.extend(take(2, usize::MAX));
    ordered.extend(take(0, usize::MAX));
    ordered.extend(take(1, usize::MAX));
    if ordered.len() > max {
        *omitted += u32::try_from(ordered.len() - max).unwrap_or(u32::MAX);
        ordered.truncate(max);
    }
    ordered
}

/// What `chunk` is to the symbol `name`, if it holds the name at all.
fn classify(chunk: &Chunk, name: &str) -> Option<ContextItem> {
    let lines: Vec<&str> = chunk.content.lines().collect();
    let line_at = |i: usize| chunk.start_line.saturating_add(u32::try_from(i).unwrap_or(u32::MAX));
    let item = |kind, found_by, first: usize, last: u32, excerpt: String, enclosing: Option<&String>| ContextItem {
        kind,
        symbol: name.to_owned(),
        location: Location { path: chunk.path.clone(), start_line: Some(line_at(first)), end_line: Some(last) },
        found_by,
        approximate: kind != ContextKind::Definition,
        enclosing: enclosing.cloned(),
        in_diff: false,
        stale: false,
        excerpt: excerpt_of(&excerpt),
    };
    let end = chunk.end_line.max(chunk.start_line);
    if chunk.symbol.as_deref() == Some(name) {
        let text = lines.iter().take(DEFINITION_LINES).copied().collect::<Vec<_>>().join("\n");
        return Some(item(ContextKind::Definition, ContextMethod::IndexSymbol, 0, end, text, chunk.parent.as_ref()));
    }
    if let Some(at) = lines.iter().position(|line| definition_name(line) == Some(name)) {
        let text = lines[at..].iter().take(DEFINITION_LINES).copied().collect::<Vec<_>>().join("\n");
        return Some(item(
            ContextKind::Definition,
            ContextMethod::DefinitionPattern,
            at,
            end,
            text,
            chunk.symbol.as_ref(),
        ));
    }
    let hits: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| has_word(line, name))
        .map(|(i, _)| i)
        .take(REFERENCE_LINES)
        .collect();
    let (&first, &last) = (hits.first()?, hits.last()?);
    let text = hits.iter().map(|&i| clip(lines[i].trim(), LINE_CHARS)).collect::<Vec<_>>().join("\n");
    let in_test = is_test_path(&chunk.path)
        || chunk.parent.as_deref() == Some("tests")
        || chunk.symbol.as_deref().is_some_and(|s| s.starts_with("test"));
    let kind = if in_test { ContextKind::Test } else { ContextKind::Reference };
    let enclosing = chunk.symbol.as_ref().or(chunk.parent.as_ref());
    Some(item(kind, ContextMethod::NameSearch, first, line_at(last), text, enclosing))
}

/// Whether `line` holds `name` as a whole identifier.
fn has_word(line: &str, name: &str) -> bool {
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    line.match_indices(name).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        let after = line[at + name.len()..].chars().next();
        !before.is_some_and(ident) && !after.is_some_and(ident)
    })
}

/// Secrets masked, then cut to [`MAX_EXCERPT_BYTES`] on a character boundary.
pub(crate) fn excerpt_of(text: &str) -> String {
    let masked = mask_secrets(text);
    if masked.len() <= MAX_EXCERPT_BYTES {
        return masked;
    }
    let mut end = MAX_EXCERPT_BYTES;
    while !masked.is_char_boundary(end) {
        end -= 1;
    }
    masked[..end].to_owned()
}

fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}...", &text[..at]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_words_only() {
        assert!(has_word("let x = load_config(path);", "load_config"));
        assert!(!has_word("let x = load_config_now(path);", "load_config"));
        assert!(!has_word("reload_config()", "load_config"));
        assert!(has_word("a.load_config", "load_config"));
        assert!(!has_word("$load_config", "load_config"));
    }

    #[test]
    fn paths_stay_inside() {
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "a\\b", "C:/x", "a//b", "./a"] {
            assert!(!is_inside(bad), "{bad}");
        }
        assert!(is_inside("src/a.rs"));
    }

    #[test]
    fn excerpts_are_cut_on_characters() {
        let text = "é".repeat(MAX_EXCERPT_BYTES);
        let cut = excerpt_of(&text);
        assert!(cut.len() <= MAX_EXCERPT_BYTES && cut.chars().all(|c| c == 'é'));
        assert_eq!(clip("abcdef", 3), "abc...");
    }
}
