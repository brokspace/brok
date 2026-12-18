//! The graph engine of Context Packs (ADR 0044, brokspace/brok#618): an
//! opt-in second stage after the lexical lookup of [`crate::pack`].
//!
//! The files of the index are the nodes of an undirected, weighted graph:
//! imports resolved per language, code and its test files, and files changed
//! together in the local git history. A personalized PageRank walk starts
//! from the files the words and names of the task found, and every file is
//! scored `lambda * lexical + (1 - lambda) * walk + folder + recency`, where
//! recency says how often and how lately a file changed. The constants were
//! tuned with brok-context-lab on held-out repositories and are listed in the
//! pack JSON.
//!
//! What the graph is built from is kept in `<databases>/pack-graph.json` and
//! brought up to date on each use: only the commits after the stored `HEAD`
//! are read from git, and only the files whose content changed are read again
//! for their imports. Nothing leaves the machine and no model is used. Same
//! index, same history, same task: same ranking.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// Lexical files the walk starts from.
const SEEDS: usize = 26;
/// Restart probability of the walk: higher stays closer to the seeds.
const ALPHA: f32 = 0.9;
const ITERATIONS: usize = 20;
/// Share of the score that is lexical; the rest is the walk.
const LAMBDA: f32 = 0.418_306_74;
const IMPORT: f32 = 2.031_423_6;
const COCHANGE: f32 = 0.924_249_9;
const TEST: f32 = 2.140_462;
/// Bonus for sharing a folder with one of the three best seeds.
const FOLDER: f32 = 0.139_667_47;
/// Bonus for files changed often and lately.
const RECENCY: f32 = 0.972_257_9;

/// Commits read for files changed together.
const HISTORY_COMMITS: usize = 5_000;
/// Commits read for recency, and the half-life of a change, in commits.
const RECENCY_COMMITS: usize = 1_000;
const RECENCY_HALF_LIFE: f32 = 50.0;
/// Commits touching more indexed files than this say little about which
/// belong together.
const MAX_COCHANGE_FILES: usize = 20;
/// Commits of more files than this are not kept at all.
const MAX_STORED_FILES: usize = 200;
/// Folders larger than this give no folder bonus.
const MAX_DIR_FILES: usize = 60;
/// Candidates an import may resolve to before it counts as ambiguous.
const MAX_IMPORT_TARGETS: usize = 3;
/// Lines of a file read for its imports.
const IMPORT_LINES: usize = 400;
/// Files the engine adds to a pack beyond those the words found.
pub(crate) const MAX_ADDED: usize = 20;
/// Version of the stored graph: another one is built again.
const STORE_VERSION: u32 = 1;
/// The file of the stored graph, in the databases folder.
pub(crate) const STORE_FILE: &str = "pack-graph.json";

/// The constants of the engine, as listed in the pack JSON.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct EngineParams {
    /// Lexical files the walk starts from.
    pub seeds: usize,
    /// Restart probability of the walk.
    pub alpha: f32,
    /// Steps of the walk.
    pub iterations: usize,
    /// Share of the score that is lexical.
    pub lambda: f32,
    /// Weight of an import.
    pub import: f32,
    /// Weight of each commit that changed both files, up to 5.
    pub cochange: f32,
    /// Weight of a code and test pair.
    pub test: f32,
    /// Bonus for the folder of a best match.
    pub folder: f32,
    /// Bonus for files changed often lately.
    pub recency: f32,
}

/// The engine's tuned constants.
pub const ENGINE_PARAMS: EngineParams = EngineParams {
    seeds: SEEDS,
    alpha: ALPHA,
    iterations: ITERATIONS,
    lambda: LAMBDA,
    import: IMPORT,
    cochange: COCHANGE,
    test: TEST,
    folder: FOLDER,
    recency: RECENCY,
};

/// What the graph engine of a pack used, in the pack JSON.
#[derive(Debug, Clone, Serialize)]
pub struct EngineReport {
    /// `graph`.
    pub name: &'static str,
    /// The constants.
    pub params: EngineParams,
    /// Files in the graph.
    pub files: usize,
    /// Links between them.
    pub edges: usize,
    /// Commits of the history read.
    pub history_commits: usize,
    /// The history is cut (a shallow clone): fewer signals.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub shallow: bool,
}

/// One file as the engine ranks it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Ranked {
    pub path: String,
    pub score: f32,
    /// The strongest graph evidence, if any.
    pub why: Vec<String>,
}

/// The ranking of a pack's files, with what to say about it.
pub(crate) struct Ranking {
    /// Best first.
    pub files: Vec<Ranked>,
    pub report: EngineReport,
    pub notes: Vec<String>,
}

/// What the graph is built from, kept between packs.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
    version: u32,
    /// The commit the history was read up to.
    head: Option<String>,
    /// The workspace inside the work tree, `/`-terminated or empty.
    prefix: String,
    /// The history was cut.
    shallow: bool,
    /// Files of each commit (relative to the workspace), newest first.
    commits: Vec<Vec<String>>,
    /// Per file, the hash it was read at and what it imports.
    imports: BTreeMap<String, (String, Vec<String>)>,
}

/// Ranks the files of `files` (indexed path → content hash) for a task
/// whose lexical lookup scored `lexical` (path → best score), and updates
/// the stored graph in `databases`.
pub(crate) fn rank(
    databases: &Path,
    root: &Path,
    files: &BTreeMap<String, String>,
    lexical: &BTreeMap<String, f32>,
    max_file_bytes: u64,
) -> Ranking {
    let mut notes = Vec::new();
    let store = update(databases, root, files, max_file_bytes, &mut notes);
    let graph = Graph::build(files, &store);
    let files = graph.rank(lexical);
    let report = EngineReport {
        name: "graph",
        params: ENGINE_PARAMS,
        files: graph.paths.len(),
        edges: graph.edges.len(),
        history_commits: store.commits.len(),
        shallow: store.shallow,
    };
    Ranking { files, report, notes }
}

/// Reads the stored graph, brings it up to date with the index and the
/// history, and writes it back when it changed.
fn update(
    databases: &Path,
    root: &Path,
    files: &BTreeMap<String, String>,
    max_file_bytes: u64,
    notes: &mut Vec<String>,
) -> Store {
    let path = databases.join(STORE_FILE);
    let mut store: Store = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(|s: &Store| s.version == STORE_VERSION)
        .unwrap_or_default();
    store.version = STORE_VERSION;
    let mut changed = false;

    // Imports of the files whose content changed.
    let before = store.imports.len();
    store.imports.retain(|path, _| files.contains_key(path));
    changed |= store.imports.len() != before;
    for (file, hash) in files {
        if store.imports.get(file).is_some_and(|(read, _)| read == hash) {
            continue;
        }
        let full = root.join(file);
        let text = match std::fs::symlink_metadata(&full) {
            Ok(meta) if meta.is_file() && meta.len() <= max_file_bytes => {
                std::fs::read(&full).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default()
            }
            _ => String::new(),
        };
        store.imports.insert(file.clone(), (hash.clone(), imports_of(&text, Lang::of(file))));
        changed = true;
    }

    // The history, from the stored `HEAD` on.
    let top = brok_core::git::work_tree(root);
    let head = top.and_then(brok_core::git::head_id);
    match (top, head) {
        (Some(top), Some(head)) => {
            let prefix = brok_core::workspace::dunce_canonicalize(top)
                .ok()
                .and_then(|top| root.strip_prefix(top).ok().map(Path::to_path_buf))
                .map(|rest| rest.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>())
                .map(|parts| if parts.is_empty() { String::new() } else { format!("{}/", parts.join("/")) })
                .unwrap_or_default();
            let since = store
                .head
                .clone()
                .filter(|old| store.prefix == prefix && brok_core::git::is_ancestor_of_head(top, old));
            if store.head.as_deref() != Some(head.as_str()) || store.prefix != prefix {
                let fresh = since.is_none();
                match brok_core::git::commits_since(top, since.as_deref(), HISTORY_COMMITS) {
                    Some(commits) => {
                        let mut read: Vec<Vec<String>> = commits
                            .into_iter()
                            .map(|commit| {
                                commit
                                    .files
                                    .into_iter()
                                    .filter_map(|f| f.strip_prefix(&prefix).map(str::to_owned))
                                    .collect()
                            })
                            .map(|files: Vec<String>| if files.len() > MAX_STORED_FILES { Vec::new() } else { files })
                            .collect();
                        if !fresh {
                            read.append(&mut store.commits);
                        }
                        read.truncate(HISTORY_COMMITS);
                        store.commits = read;
                        store.head = Some(head);
                        store.prefix = prefix;
                        store.shallow = brok_core::git::is_shallow(top);
                        changed = true;
                    }
                    None => notes.push("git history could not be read: the graph engine uses code links only".into()),
                }
            }
            if store.shallow {
                notes.push("this is a shallow clone: the graph engine sees part of the history only".into());
            }
        }
        _ => {
            if store.head.is_some() || !store.commits.is_empty() {
                store.head = None;
                store.commits.clear();
                changed = true;
            }
            notes.push("there is no git history here: the graph engine uses code links only".into());
        }
    }

    if changed
        && std::fs::create_dir_all(databases).is_ok()
        && let Ok(bytes) = serde_json::to_vec(&store)
    {
        // Written whole or not at all: another pack may read it meanwhile.
        let temp = databases.join(format!("{STORE_FILE}.{}.tmp", std::process::id()));
        if std::fs::write(&temp, bytes).is_err() || std::fs::rename(&temp, &path).is_err() {
            let _ = std::fs::remove_file(&temp);
        }
    }
    store
}

/// What a link between two files rests on.
#[derive(Debug, Clone, Default)]
struct Edge {
    imports: bool,
    cochange: u32,
    test: bool,
}

impl Edge {
    fn weight(&self) -> f32 {
        (if self.imports { IMPORT } else { 0.0 })
            + COCHANGE * self.cochange.min(5) as f32
            + if self.test { TEST } else { 0.0 }
    }

    /// A short reason, from the strongest evidence.
    fn describe(&self, other: &str) -> String {
        if self.test {
            format!("test pair of `{other}`")
        } else if self.cochange >= 2 {
            format!("changed with `{other}` in {} commits", self.cochange)
        } else if self.imports {
            format!("imports or is imported by `{other}`")
        } else {
            format!("changed with `{other}`")
        }
    }
}

struct Graph<'a> {
    paths: Vec<&'a str>,
    index: HashMap<&'a str, usize>,
    edges: HashMap<(usize, usize), Edge>,
    recency: Vec<f32>,
}

fn key(a: usize, b: usize) -> (usize, usize) {
    (a.min(b), a.max(b))
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

impl<'a> Graph<'a> {
    fn build(files: &'a BTreeMap<String, String>, store: &Store) -> Self {
        let paths: Vec<&str> = files.keys().map(String::as_str).collect();
        let index: HashMap<&str, usize> = paths.iter().enumerate().map(|(i, p)| (*p, i)).collect();
        let mut edges: HashMap<(usize, usize), Edge> = HashMap::new();

        let resolver = Resolver::new(&paths);
        for (i, path) in paths.iter().enumerate() {
            let Some((_, specs)) = store.imports.get(*path) else { continue };
            for spec in specs {
                for target in resolver.resolve(path, Lang::of(path), spec) {
                    if target != i {
                        edges.entry(key(i, target)).or_default().imports = true;
                    }
                }
            }
        }

        let mut recency = vec![0.0f32; paths.len()];
        for (age, commit) in store.commits.iter().enumerate() {
            let mut touched: Vec<usize> = commit.iter().filter_map(|p| index.get(p.as_str()).copied()).collect();
            touched.sort_unstable();
            touched.dedup();
            if touched.len() > MAX_COCHANGE_FILES {
                continue;
            }
            if age < RECENCY_COMMITS {
                for &file in &touched {
                    recency[file] += 0.5f32.powf(age as f32 / RECENCY_HALF_LIFE);
                }
            }
            for (n, &a) in touched.iter().enumerate() {
                for &b in &touched[n + 1..] {
                    edges.entry(key(a, b)).or_default().cochange += 1;
                }
            }
        }
        let max = recency.iter().copied().fold(0.0f32, f32::max).max(f32::EPSILON);
        recency.iter_mut().for_each(|r| *r /= max);

        let mut by_stem: BTreeMap<String, Vec<(usize, bool)>> = BTreeMap::new();
        for (i, path) in paths.iter().enumerate() {
            if let Some((stem, is_test)) = test_stem(path) {
                by_stem.entry(stem).or_default().push((i, is_test));
            }
        }
        for group in by_stem.values().filter(|g| g.len() <= 6) {
            for &(test, _) in group.iter().filter(|(_, t)| *t) {
                for &(code, _) in group.iter().filter(|(_, t)| !*t) {
                    edges.entry(key(test, code)).or_default().test = true;
                }
            }
        }
        Self { paths, index, edges, recency }
    }

    fn adjacency(&self) -> Vec<Vec<(usize, f32)>> {
        let mut adjacency = vec![Vec::new(); self.paths.len()];
        let mut edges: Vec<_> = self.edges.iter().collect();
        edges.sort_unstable_by_key(|(k, _)| **k);
        for (&(a, b), edge) in edges {
            let w = edge.weight();
            if w > 0.0 {
                adjacency[a].push((b, w));
                adjacency[b].push((a, w));
            }
        }
        adjacency
    }

    /// Lexical seeds, a personalized PageRank over the graph, plus folder and
    /// recency bonuses. Files of `lexical` the graph does not hold keep their
    /// lexical part.
    fn rank(&self, lexical: &BTreeMap<String, f32>) -> Vec<Ranked> {
        let mut by_score: Vec<(&str, f32)> = lexical.iter().map(|(p, s)| (p.as_str(), *s)).collect();
        by_score.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let Some(top) = by_score.first().map(|s| s.1).filter(|s| *s > 0.0) else {
            return Vec::new();
        };
        let seeds: Vec<(usize, f32)> = by_score
            .iter()
            .filter_map(|(path, score)| self.index.get(path).map(|&i| (i, score / top)))
            .take(SEEDS)
            .collect();
        let rank = personalized_pagerank(&self.adjacency(), &seeds, ALPHA, ITERATIONS);
        let max_rank = rank.iter().copied().fold(0.0f32, f32::max).max(f32::EPSILON);

        let mut folders: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, path) in self.paths.iter().enumerate() {
            folders.entry(dir_of(path)).or_default().push(i);
        }
        let mut folder: HashMap<usize, (f32, usize)> = HashMap::new();
        for &(seed, w) in seeds.iter().take(3) {
            let files = &folders[dir_of(self.paths[seed])];
            if files.len() <= MAX_DIR_FILES {
                for &f in files.iter().filter(|&&f| f != seed) {
                    let entry = folder.entry(f).or_insert((0.0, seed));
                    if w > entry.0 {
                        *entry = (w, seed);
                    }
                }
            }
        }

        let mut ranked: Vec<Ranked> = Vec::new();
        for (file, path) in self.paths.iter().enumerate() {
            let lexical_part = lexical.get(*path).map_or(0.0, |s| s / top);
            if rank[file] <= 0.0 && lexical_part <= 0.0 && !folder.contains_key(&file) {
                continue;
            }
            let near = folder.get(&file).map_or(0.0, |d| d.0);
            let score = LAMBDA * lexical_part
                + (1.0 - LAMBDA) * rank[file] / max_rank
                + FOLDER * near
                + RECENCY * self.recency[file];
            let mut why = Vec::new();
            let strongest = seeds
                .iter()
                .filter(|(seed, _)| *seed != file)
                .filter_map(|&(seed, w)| self.edges.get(&key(file, seed)).map(|e| (e.weight() * w, e, seed)))
                .max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| b.2.cmp(&a.2)));
            if let Some((_, edge, seed)) = strongest {
                why.push(edge.describe(self.paths[seed]));
            } else if let Some(&(_, seed)) = folder.get(&file) {
                why.push(format!("in the folder of `{}`", self.paths[seed]));
            }
            if self.recency[file] >= 0.5 {
                why.push("changed often lately".into());
            }
            ranked.push(Ranked { path: (*path).to_owned(), score, why });
        }
        // Files the words found that the graph does not hold (linked or gone).
        for (path, score) in &by_score {
            if !self.index.contains_key(path) {
                ranked.push(Ranked { path: (*path).to_owned(), score: LAMBDA * score / top, why: Vec::new() });
            }
        }
        ranked.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.path.cmp(&b.path)));
        ranked
    }
}

/// Personalized PageRank over `adjacency`: a walk that restarts at the seeds
/// with probability `alpha`.
fn personalized_pagerank(
    adjacency: &[Vec<(usize, f32)>],
    seeds: &[(usize, f32)],
    alpha: f32,
    steps: usize,
) -> Vec<f32> {
    let n = adjacency.len();
    let total: f32 = seeds.iter().map(|s| s.1).sum();
    let mut restart = vec![0.0f32; n];
    if total <= 0.0 {
        return restart;
    }
    for &(node, w) in seeds {
        restart[node] += w / total;
    }
    let degree: Vec<f32> = adjacency.iter().map(|edges| edges.iter().map(|e| e.1).sum()).collect();
    let mut rank = restart.clone();
    for _ in 0..steps {
        let mut next: Vec<f32> = restart.iter().map(|r| r * alpha).collect();
        for (i, &r) in rank.iter().enumerate() {
            if r == 0.0 {
                continue;
            }
            if degree[i] == 0.0 {
                next[i] += (1.0 - alpha) * r;
                continue;
            }
            let share = (1.0 - alpha) * r / degree[i];
            for &(j, w) in &adjacency[i] {
                next[j] += share * w;
            }
        }
        rank = next;
    }
    rank
}

/// The name a file and its tests share: `orderservice` for
/// `OrderService.java`, `OrderServiceTest.java`, `order_service_test.py`...
/// `None` for names too short to pair safely.
fn test_stem(path: &str) -> Option<(String, bool)> {
    let name = path.rsplit('/').next()?.to_lowercase();
    let mut base = name.split('.').next()?.replace(['_', '-'], "");
    let dotted = name.contains(".test.") || name.contains(".spec.");
    let in_test_dir = path.split('/').any(|p| matches!(p, "test" | "tests" | "__tests__" | "spec"));
    let mut is_test = dotted;
    if let Some(rest) = base.strip_prefix("test").filter(|r| r.len() >= 3 && name.starts_with("test_")) {
        base = rest.to_owned();
        is_test = true;
    }
    for suffix in ["tests", "test", "spec", "it"] {
        if let Some(rest) = base.strip_suffix(suffix).filter(|r| r.len() >= 3)
            && (suffix != "it" || path.contains("IT."))
        {
            base = rest.to_owned();
            is_test = true;
            break;
        }
    }
    (base.len() >= 4).then_some((base, is_test || in_test_dir))
}

/// The language family of a file, for its imports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Python,
    Script,
    Jvm,
    Go,
    CSharp,
    Ruby,
    Php,
    Other,
}

impl Lang {
    fn of(path: &str) -> Self {
        match path.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).as_deref() {
            Some("rs") => Self::Rust,
            Some("py") => Self::Python,
            Some("js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" | "vue" | "svelte") => Self::Script,
            Some("java" | "kt" | "kts" | "scala" | "groovy") => Self::Jvm,
            Some("go") => Self::Go,
            Some("cs") => Self::CSharp,
            Some("rb") => Self::Ruby,
            Some("php") => Self::Php,
            _ => Self::Other,
        }
    }
}

fn import_patterns(lang: Lang) -> &'static [Regex] {
    static PATTERNS: LazyLock<Vec<Vec<Regex>>> = LazyLock::new(|| {
        let compile = |ps: &[&str]| ps.iter().map(|p| Regex::new(p).expect("the import patterns are valid")).collect();
        vec![
            compile(&[
                r#"(?:import|export)\s[^'"]*?from\s*['"]([^'"]+)['"]"#,
                r#"^\s*import\s*['"]([^'"]+)['"]"#,
                r#"require\(\s*['"]([^'"]+)['"]\s*\)"#,
                r#"import\(\s*['"]([^'"]+)['"]\s*\)"#,
            ]),
            compile(&[r"^\s*from\s+([\w.]+)\s+import", r"^\s*import\s+([\w.]+)"]),
            compile(&[r"^\s*import\s+(?:static\s+)?([\w.]+)"]),
            compile(&[r#"^\s*(?:import\s+)?(?:[\w.]+\s+)?"([\w./-]+)"\s*$"#]),
            compile(&[r"^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([\w:]+)", r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;"]),
            compile(&[r"^\s*using\s+(?:static\s+)?([\w.]+)\s*;"]),
            compile(&[r#"^\s*require(?:_relative)?\s+['"]([^'"]+)['"]"#]),
            compile(&[r"^\s*use\s+([\w\\]+)", r#"(?:require|include)(?:_once)?\s*\(?\s*['"]([^'"]+)['"]"#]),
        ]
    });
    let at = match lang {
        Lang::Script => 0,
        Lang::Python => 1,
        Lang::Jvm => 2,
        Lang::Go => 3,
        Lang::Rust => 4,
        Lang::CSharp => 5,
        Lang::Ruby => 6,
        Lang::Php => 7,
        Lang::Other => return &[],
    };
    &PATTERNS[at]
}

/// What a file imports, as written.
fn imports_of(text: &str, lang: Lang) -> Vec<String> {
    let patterns = import_patterns(lang);
    let mut out: Vec<String> = Vec::new();
    for line in text.lines().take(IMPORT_LINES) {
        for re in patterns {
            for caps in re.captures_iter(line) {
                if let Some(m) = caps.get(1)
                    && !out.iter().any(|s| s == m.as_str())
                {
                    out.push(m.as_str().to_owned());
                }
            }
        }
    }
    out
}

fn stem(path: &str) -> String {
    let lower = path.to_lowercase();
    match lower.rsplit_once('.') {
        Some((base, _)) if !base.ends_with('/') && !base.is_empty() => base.to_owned(),
        _ => lower,
    }
}

fn normalize(parts: impl Iterator<Item = String>) -> String {
    let mut out: Vec<String> = Vec::new();
    for part in parts {
        match part.as_str() {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            _ => out.push(part),
        }
    }
    out.join("/")
}

/// Finds the files an import names.
struct Resolver {
    by_stem: HashMap<String, Vec<usize>>,
    by_suffix: HashMap<String, Vec<usize>>,
}

impl Resolver {
    fn new(paths: &[&str]) -> Self {
        let mut by_stem: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_suffix: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, path) in paths.iter().enumerate() {
            let s = stem(path);
            let mut stems = vec![s.clone()];
            if let Some((dir, last)) = s.rsplit_once('/')
                && ["index", "mod", "__init__", "main"].contains(&last)
            {
                stems.push(dir.to_owned());
            }
            for s in stems {
                by_stem.entry(s.clone()).or_default().push(i);
                let segments: Vec<&str> = s.split('/').collect();
                for k in 1..=segments.len().min(4) {
                    by_suffix.entry(segments[segments.len() - k..].join("/")).or_default().push(i);
                }
            }
        }
        Self { by_stem, by_suffix }
    }

    fn suffix(&self, segments: &[String]) -> Vec<usize> {
        for k in (1..=segments.len().min(4)).rev() {
            let key = segments[segments.len() - k..].join("/").to_lowercase();
            if let Some(found) = self.by_suffix.get(&key)
                && found.len() <= MAX_IMPORT_TARGETS
            {
                return found.clone();
            }
        }
        Vec::new()
    }

    fn resolve(&self, from: &str, lang: Lang, spec: &str) -> Vec<usize> {
        let dir: Vec<String> = dir_of(from).split('/').filter(|s| !s.is_empty()).map(str::to_owned).collect();
        match lang {
            Lang::Script | Lang::Ruby | Lang::Php if spec.starts_with('.') => {
                let joined = normalize(dir.into_iter().chain(spec.split('/').map(str::to_owned)));
                self.by_stem
                    .get(&stem(&joined))
                    .or_else(|| self.by_stem.get(&joined.to_lowercase()))
                    .cloned()
                    .unwrap_or_default()
            }
            Lang::Script | Lang::Ruby => {
                let trimmed = spec.trim_start_matches("@/").trim_start_matches("~/").trim_start_matches('@');
                if trimmed.contains('/') {
                    self.suffix(&trimmed.split('/').map(str::to_owned).collect::<Vec<_>>())
                } else {
                    Vec::new()
                }
            }
            Lang::Rust => {
                let segments: Vec<String> = spec
                    .split("::")
                    .filter(|s| !["crate", "self", "super", "std", "core", "alloc"].contains(s))
                    .map(str::to_owned)
                    .collect();
                if spec.contains("::") || segments.is_empty() {
                    (1..=segments.len())
                        .rev()
                        .map(|n| self.suffix(&segments[..n]))
                        .find(|f| !f.is_empty())
                        .unwrap_or_default()
                } else {
                    let sibling = normalize(dir.into_iter().chain(segments));
                    self.by_stem.get(&sibling.to_lowercase()).cloned().unwrap_or_default()
                }
            }
            Lang::Go => {
                let segments: Vec<&str> = spec.split('/').collect();
                let tail = segments[segments.len().saturating_sub(2)..].join("/").to_lowercase();
                let mut found: Vec<usize> = self
                    .by_suffix
                    .iter()
                    .filter(|(k, _)| k.rsplit_once('/').is_some_and(|(d, _)| d.ends_with(&tail)))
                    .flat_map(|(_, v)| v.iter().copied())
                    .collect();
                found.sort_unstable();
                found.dedup();
                found.truncate(8);
                found
            }
            _ => self.suffix(&spec.split(['.', '\\', '/']).map(str::to_owned).collect::<Vec<_>>()),
        }
    }
}

/// Ranked files an item's `relates_to.paths` are matched against: the walk's mass past these is noise.
const ITEM_FILES: usize = 40;
/// Share of an item's graph score that flows to the items it names or that name it.
const ITEM_HOP: f32 = 0.5;
/// Graph score of an item whose `relates_to.symbols` names a definition the task reached.
const ITEM_SYMBOL: f32 = 1.0;
/// Least graph score that lets an item in without a word of the task. Tuned on `pocket-recall` (brokspace/brok#619):
/// the highest value that keeps the expected items (0.9 synthetic, 0.55 on the brok repository) and cuts the items of
/// other tasks per pack (4.5 to 4.25 synthetic, 3.1 to 2.2 on brok); 0.55 and above lose expected items.
const ITEM_MIN: f32 = 0.45;

/// One pocket item as the graph ranks it (brokspace/brok#619).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RankedItem {
    pub id: String,
    pub score: f32,
    pub why: Option<String>,
}

/// The items of one active pocket, ranked by `LAMBDA * lexical + (1 - LAMBDA) * graph`. Items are nodes linked to
/// the files their `relates_to.paths` match, the definitions their `relates_to.symbols` name and the items of
/// `relates_to.items`; the walk's mass reaches them from the ranked `files`. `lexical` is the BM25 score of the
/// items the words matched. An item with no word of the task and too little graph score is left out; the caller
/// keeps the pocket's budget.
pub(crate) fn rank_items(
    pocket: &brok_pocket::Pocket,
    files: &[Ranked],
    defined: &BTreeSet<String>,
    lexical: &BTreeMap<String, f64>,
) -> Vec<RankedItem> {
    let files = &files[..files.len().min(ITEM_FILES)];
    let top_file = files.iter().map(|f| f.score).fold(0.0f32, f32::max).max(f32::EPSILON);
    let top_lexical = lexical.values().copied().fold(0.0f64, f64::max).max(f64::EPSILON);
    let mut graph: BTreeMap<&str, (f32, Option<String>)> = BTreeMap::new();
    for item in &pocket.items {
        let mut best: (f32, Option<String>) = (0.0, None);
        if let Some(globs) = glob_set(&item.relates_to.paths)
            && let Some(file) = files.iter().find(|f| globs.is_match(&f.path))
        {
            best = (file.score / top_file, Some(format!("relates to {}", file.path)));
        }
        if let Some(symbol) = item.relates_to.symbols.iter().find(|s| defined.contains(*s))
            && ITEM_SYMBOL > best.0
        {
            best = (ITEM_SYMBOL, Some(format!("relates to symbol {symbol}")));
        }
        graph.insert(item.id.as_str(), best);
    }
    // One hop along item links, both ways, from the scores of the files and symbols only.
    let direct = graph.clone();
    for link in &pocket.links {
        for (from, to) in [(&link.from, &link.to), (&link.to, &link.from)] {
            let Some((score, _)) = direct.get(from.as_str()).filter(|(s, _)| *s > 0.0) else { continue };
            let hop = score * ITEM_HOP;
            if let Some(entry) = graph.get_mut(to.as_str())
                && hop > entry.0
            {
                *entry = (hop, Some(format!("relates to item {from}")));
            }
        }
    }
    let mut ranked: Vec<RankedItem> = pocket
        .items
        .iter()
        .filter_map(|item| {
            let words = lexical.get(&item.id).map_or(0.0, |s| (s / top_lexical) as f32);
            let (walk, why) = graph.remove(item.id.as_str()).unwrap_or((0.0, None));
            let walk = if walk >= ITEM_MIN { walk } else { 0.0 };
            (words > 0.0 || walk > 0.0).then(|| RankedItem {
                id: item.id.clone(),
                score: LAMBDA * words + (1.0 - LAMBDA) * walk,
                why: why.filter(|_| walk > 0.0),
            })
        })
        .collect();
    ranked.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
    ranked
}

/// The globs of `relates_to.paths`, `None` when there are none or one does not parse (`check` refuses those).
fn glob_set(patterns: &[String]) -> Option<globset::GlobSet> {
    if patterns.is_empty() {
        return None;
    }
    let mut set = globset::GlobSetBuilder::new();
    for pattern in patterns {
        set.add(globset::Glob::new(pattern).ok()?);
    }
    set.build().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, paths: &[&str], symbols: &[&str]) -> brok_pocket::Item {
        brok_pocket::Item {
            body: String::new(),
            id: id.into(),
            kind: "fact".into(),
            relates_to: brok_pocket::RelatesTo {
                items: Vec::new(),
                paths: paths.iter().map(|p| (*p).to_owned()).collect(),
                symbols: symbols.iter().map(|s| (*s).to_owned()).collect(),
            },
            tags: Vec::new(),
            terms: BTreeMap::new(),
            title: id.into(),
            tokens: 10,
        }
    }

    #[test]
    fn items_are_reached_through_files_symbols_and_items() {
        let mut pocket: brok_pocket::Pocket = serde_json::from_value(serde_json::json!({
            "applies_to": {"files": [], "languages": [], "paths": []}, "budget_tokens": 100, "compiler": "x",
            "description": "", "items": [], "links": [{"from": "linked", "to": "by-symbol"}], "name": "p",
            "schema": 1, "source_digest": "", "stats": {"items": 0, "source_bytes": 0, "tokens": 0}, "summary": "", "topics": []
        }))
        .unwrap();
        pocket.items = vec![
            item("by-path", &["src/orders/**"], &[]),
            item("by-symbol", &[], &["createOrder"]),
            item("linked", &[], &[]),
            item("far", &["docs/**"], &[]),
            item("none", &[], &[]),
        ];
        let ranked = |path: &str, score| Ranked { path: path.into(), score, why: Vec::new() };
        let files = [ranked("src/orders/create.ts", 2.0), ranked("docs/a.md", 0.1)];
        let defined = BTreeSet::from(["createOrder".to_owned()]);
        let got = rank_items(&pocket, &files, &defined, &BTreeMap::new());
        let ids: Vec<(&str, Option<&str>)> = got.iter().map(|r| (r.id.as_str(), r.why.as_deref())).collect();
        assert_eq!(
            ids,
            [
                ("by-path", Some("relates to src/orders/create.ts")),
                ("by-symbol", Some("relates to symbol createOrder")),
                ("linked", Some("relates to item by-symbol")),
            ]
        );
    }

    #[test]
    fn items_of_weak_files_stay_out_without_words() {
        let mut pocket: brok_pocket::Pocket = serde_json::from_value(serde_json::json!({
            "applies_to": {"files": [], "languages": [], "paths": []}, "budget_tokens": 100, "compiler": "x",
            "description": "", "items": [], "links": [], "name": "p",
            "schema": 1, "source_digest": "", "stats": {"items": 0, "source_bytes": 0, "tokens": 0}, "summary": "", "topics": []
        }))
        .unwrap();
        pocket.items = vec![
            item("top", &["src/a.rs"], &[]),
            item("half", &["src/b.rs"], &[]),
            item("weak", &["src/c.rs"], &[]),
            item("weak-but-named", &["src/c.rs"], &[]),
        ];
        let ranked = |path: &str, score| Ranked { path: path.into(), score, why: Vec::new() };
        // `src/c.rs` scores 0.3 of the top file: it got its item in under the old 0.15 floor, not under 0.45.
        let files = [ranked("src/a.rs", 1.0), ranked("src/b.rs", 0.5), ranked("src/c.rs", 0.3)];
        let lexical = BTreeMap::from([("weak-but-named".to_owned(), 1.0)]);
        let got = rank_items(&pocket, &files, &BTreeSet::new(), &lexical);
        let ids: Vec<&str> = got.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["top", "weak-but-named", "half"]);
        assert_eq!(got[1].why, None, "a walk under the floor gives no reason");
    }

    fn store(imports: &[(&str, &[&str])], commits: &[&[&str]]) -> Store {
        Store {
            imports: imports
                .iter()
                .map(|(p, i)| (p.to_string(), (String::new(), i.iter().map(|s| s.to_string()).collect())))
                .collect(),
            commits: commits.iter().map(|c| c.iter().map(|s| s.to_string()).collect()).collect(),
            ..Store::default()
        }
    }

    fn files(paths: &[&str]) -> BTreeMap<String, String> {
        paths.iter().map(|p| (p.to_string(), String::new())).collect()
    }

    #[test]
    fn reads_imports() {
        let ts = "import { a } from './orders/api';\nconst x = require('../util');\n";
        assert_eq!(imports_of(ts, Lang::Script), ["./orders/api", "../util"]);
        assert_eq!(imports_of("from app.models import User\nimport os\n", Lang::Python), ["app.models", "os"]);
        assert_eq!(imports_of("use crate::index::bm25;\nmod git;\n", Lang::Rust), ["crate::index::bm25", "git"]);
    }

    #[test]
    fn links_imports_tests_and_cochanges() {
        let files =
            files(&["web/src/orders/api.ts", "web/src/pages/cart.ts", "app/billing.py", "tests/test_billing.py"]);
        let store = store(
            &[("web/src/pages/cart.ts", &["../orders/api"])],
            &[&["app/billing.py", "web/src/pages/cart.ts"], &["app/billing.py", "web/src/pages/cart.ts"]],
        );
        let graph = Graph::build(&files, &store);
        let at = |p: &str| graph.index[p];
        assert!(graph.edges[&key(at("web/src/orders/api.ts"), at("web/src/pages/cart.ts"))].imports);
        assert!(graph.edges[&key(at("app/billing.py"), at("tests/test_billing.py"))].test);
        assert_eq!(graph.edges[&key(at("app/billing.py"), at("web/src/pages/cart.ts"))].cochange, 2);
        assert_eq!(graph.recency[at("app/billing.py")], 1.0);
        assert_eq!(graph.recency[at("web/src/orders/api.ts")], 0.0);
    }

    #[test]
    fn the_walk_adds_linked_files_and_says_why() {
        let files = files(&["src/orders/cancel.ts", "src/payments/refund.ts", "src/users/profile.ts"]);
        let store = store(&[], &[&["src/orders/cancel.ts", "src/payments/refund.ts"] as &[&str]; 3]);
        let graph = Graph::build(&files, &store);
        let lexical = BTreeMap::from([("src/orders/cancel.ts".to_owned(), 2.0)]);
        let ranked = graph.rank(&lexical);
        assert_eq!(ranked[0].path, "src/orders/cancel.ts");
        let refund = ranked.iter().find(|r| r.path == "src/payments/refund.ts").expect("the walk reaches refund.ts");
        assert!(refund.why.contains(&"changed with `src/orders/cancel.ts` in 3 commits".to_owned()), "{refund:?}");
        assert!(ranked.iter().all(|r| r.path != "src/users/profile.ts"));
        // Same input, same ranking.
        assert_eq!(ranked, graph.rank(&lexical));
    }

    #[test]
    fn pairs_code_with_its_tests() {
        for (code, test) in [
            ("src/main/java/acme/OrderService.java", "src/test/java/acme/OrderServiceTest.java"),
            ("web/src/cart.ts", "web/src/cart.test.ts"),
            ("app/billing.py", "tests/test_billing.py"),
            ("pkg/store/store.go", "pkg/store/store_test.go"),
        ] {
            let (a, b) = (test_stem(code).unwrap(), test_stem(test).unwrap());
            assert_eq!((a.0, a.1, b.1), (b.0, false, true), "{code} <-> {test}");
        }
    }
}
