//! Resource profiles (brokspace/brok#72): what they change is memory and
//! time, never what is indexed, and a machine with almost nothing to spare
//! still finishes.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use brok_core::config::StoreBackend;
use brok_core::init::{InitOptions, init_workspace};
use brok_core::resources::ResourceProfile;
use brok_core::{BrokConfig, Workspace};
use brok_index::{Access, EmbedKind, Embedder, Index, LazyEmbedder, Loader, Progress, SearchQuery};

/// Deterministic embedder: every word adds its own pseudo-random direction, so
/// different texts get different vectors. Two chunks with exactly the same
/// score are ordered by where the store keeps them, which depends on how the
/// writes were grouped; the fixture avoids such ties so results can be compared.
struct HashEmbedder;

impl Embedder for HashEmbedder {
    fn dims(&self) -> usize {
        32
    }
    fn model_id(&self) -> &str {
        "test-hash"
    }
    fn embed(&self, texts: &[String], _kind: EmbedKind) -> Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|text| {
                let mut v = vec![0f32; 32];
                let words: Vec<String> = text
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| !w.is_empty())
                    .map(str::to_lowercase)
                    .collect();
                // Words and pairs of neighbours, so that the same words in another order differ.
                let pairs = words.windows(2).map(|w| format!("{} {}", w[0], w[1]));
                for word in words.iter().cloned().chain(pairs) {
                    let seed = word
                        .bytes()
                        .fold(14_695_981_039_346_656_037u64, |h, b| (h ^ u64::from(b)).wrapping_mul(1_099_511_628_211));
                    for (d, x) in v.iter_mut().enumerate() {
                        let mut z = seed.wrapping_add((d as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
                        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                        *x += ((z ^ (z >> 31)) % 2001) as f32 / 1000.0 - 1.0;
                    }
                }
                let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
                v.iter_mut().for_each(|x| *x /= norm);
                v
            })
            .collect())
    }
}

/// A workspace of about 80 files: sources of different sizes, documents, a
/// nested folder, one large file and one past `index.max_file_kb`.
fn fixture() -> (tempfile::TempDir, Workspace) {
    let dir = tempfile::tempdir().unwrap();
    let mut ws = init_workspace(dir.path(), InitOptions::default()).unwrap().workspace;
    let mut config: BrokConfig = ws.config().clone();
    config.index.store = StoreBackend::Arrow;
    config.index.max_file_kb = 256;
    ws.save_config(config).unwrap();
    let root = ws.root().to_path_buf();
    for module in 0..40 {
        let dir = root.join(format!("src/area_{}", module % 5));
        std::fs::create_dir_all(&dir).unwrap();
        let mut text = String::new();
        for function in 0..(5 + module % 7) {
            text.push_str(&format!(
                "/// Handles case {function} of module {module} for the {} subsystem.\npub fn handle_{module}_{function}(input: u32) -> u32 {{\n    input + {function}\n}}\n\n",
                ["billing", "search", "cache", "queue"][module % 4]
            ));
        }
        std::fs::write(dir.join(format!("module_{module}.rs")), text).unwrap();
    }
    for page in 0..30 {
        std::fs::create_dir_all(root.join("docs")).unwrap();
        let body: String = (0..(3 + page % 5))
            .map(|n| format!("## Section {n}\n\nHow page {page} explains the retry policy number {n}.\n\n"))
            .collect();
        std::fs::write(root.join(format!("docs/page_{page}.md")), format!("# Page {page}\n\n{body}")).unwrap();
    }
    // A large file: many small functions, below the size limit.
    let large: String = (0..2500).map(|n| format!("pub fn generated_{n}() -> u32 {{ {n} }}\n")).collect();
    assert!(large.len() > 64 * 1024 && large.len() < 256 * 1024, "{}", large.len());
    std::fs::write(root.join("src/generated.rs"), large).unwrap();
    // Past `max_file_kb`: skipped whatever the profile says.
    std::fs::write(root.join("src/huge.rs"), "// filler\n".repeat(40_000)).unwrap();
    std::fs::write(root.join("logo.bin"), [0u8, 159, 146, 150]).unwrap();
    (dir, Workspace::open(&root).unwrap())
}

/// Fails naming what differs, without printing whole indexes.
fn assert_same(got: &Snapshot, want: &Snapshot, label: &str) {
    assert_eq!(
        (got.files_indexed, got.chunks, got.vectors_added),
        (want.files_indexed, want.chunks, want.vectors_added),
        "{label}: counts"
    );
    assert!(got.manifest == want.manifest, "{label}: the manifest differs");
    for (question, (got, want)) in QUESTIONS.iter().zip(got.searches.iter().zip(&want.searches)) {
        if got != want {
            let (g, w): (serde_json::Value, serde_json::Value) =
                (serde_json::from_str(got).unwrap(), serde_json::from_str(want).unwrap());
            let at = g["hits"].as_array().unwrap().iter().zip(w["hits"].as_array().unwrap()).position(|(a, b)| a != b);
            let show = |v: &serde_json::Value| format!("{} {} {}", v["path"], v["start_line"], v["score"]);
            panic!(
                "{label}: results for `{question}` differ at hit {at:?}\n got  {}\n want {}",
                at.map_or_else(String::new, |i| show(&g["hits"][i])),
                at.map_or_else(String::new, |i| show(&w["hits"][i])),
            );
        }
    }
}

/// Everything about an index that a user can observe or that is stored.
#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    files_indexed: usize,
    chunks: usize,
    vectors_added: usize,
    /// The manifest: every file, its hash and its number of chunks.
    manifest: String,
    /// Results, with chunk ids and scores, of several questions.
    searches: Vec<String>,
}

const QUESTIONS: [&str; 6] =
    ["handle billing case", "retry policy section", "generated function", "queue subsystem module", "input", "nothing"];

fn set_config(ws: &mut Workspace, edit: impl FnOnce(&mut BrokConfig)) {
    let mut config = ws.config().clone();
    edit(&mut config);
    ws.save_config(config).unwrap();
}

/// Indexes the fixture from scratch with `edit` applied and records the result.
async fn indexed(ws: &mut Workspace, edit: impl FnOnce(&mut BrokConfig)) -> Snapshot {
    indexed_with(ws, edit, |_| {}).await
}

/// [`indexed`], with `tune` applied to the index before it starts.
async fn indexed_with(
    ws: &mut Workspace,
    edit: impl FnOnce(&mut BrokConfig),
    tune: impl FnOnce(&mut Index),
) -> Snapshot {
    set_config(ws, edit);
    let semantic = ws.config().embeddings.enabled;
    let mut index =
        Index::open(ws, semantic.then(|| Arc::new(HashEmbedder) as Arc<dyn Embedder>), Access::Rebuild).await.unwrap();
    tune(&mut index);
    let report = index.index_all(true, &|_| {}).await.unwrap();
    let mut searches = Vec::new();
    for text in QUESTIONS {
        let results = index.search(&SearchQuery { text: text.into(), limit: 25, focus: None }).await.unwrap();
        searches.push(serde_json::to_string(&results).unwrap());
    }
    drop(index);
    let manifest = find(&ws.paths().databases, "files.json");
    Snapshot {
        files_indexed: report.files_indexed,
        chunks: report.chunks,
        vectors_added: report.vectors_added,
        manifest: std::fs::read_to_string(manifest).unwrap(),
        searches,
    }
}

/// The only file called `name` under `dir`.
fn find(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let mut found = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else if path.file_name().is_some_and(|n| n == name) {
                found.push(path);
            }
        }
    }
    assert_eq!(found.len(), 1, "{found:?}");
    found.remove(0)
}

fn baseline(config: &mut BrokConfig) {
    config.runtime.resource_profile = ResourceProfile::Balanced;
    config.embeddings.enabled = true;
    config.index.max_parallel_files = None;
    config.index.max_inflight_bytes = None;
}

#[tokio::test]
async fn every_profile_and_every_limit_indexes_the_same() {
    let (_dir, mut ws) = fixture();
    let default = indexed(&mut ws, baseline).await;
    assert_eq!(
        default.files_indexed, 71,
        "40 sources, 30 documents and the large file; the huge and binary one are skipped"
    );
    assert!(default.chunks > 200 && default.vectors_added == default.chunks, "{default:?}");
    assert!(default.searches.iter().any(|s| s.contains("chunk_id")), "the questions find something");

    // Search without vectors does not depend on it either.
    let text_default = indexed(&mut ws, |c| {
        baseline(c);
        c.embeddings.enabled = false;
    })
    .await;
    let text_tiny = indexed(&mut ws, |c| {
        baseline(c);
        c.embeddings.enabled = false;
        c.index.max_parallel_files = Some(brok_core::resources::Workers::Count(1));
        c.index.max_inflight_bytes = Some(1);
    })
    .await;
    assert_same(&text_tiny, &text_default, "text only, one byte budget");
    let text_low = indexed(&mut ws, |c| {
        baseline(c);
        c.embeddings.enabled = false;
        c.runtime.resource_profile = ResourceProfile::Low;
    })
    .await;
    assert_same(&text_low, &text_default, "text only, low");
    let again = indexed(&mut ws, baseline).await;
    assert_same(&again, &default, "the same configuration twice");

    for profile in [ResourceProfile::Low, ResourceProfile::Fast, ResourceProfile::Balanced] {
        let got = indexed(&mut ws, |c| {
            baseline(c);
            c.runtime.resource_profile = profile;
        })
        .await;
        assert_same(&got, &default, &format!("profile {profile:?}"));
    }

    // The limits themselves, taken to the extreme: one file at a time, a
    // byte budget smaller than any file, a single model thread.
    let tiny = indexed(&mut ws, |c| {
        baseline(c);
        c.runtime.resource_profile = ResourceProfile::Low;
        c.index.max_parallel_files = Some(brok_core::resources::Workers::Count(1));
        c.index.max_inflight_bytes = Some(1);
        c.embeddings.threads = Some(brok_core::resources::Workers::Count(1));
    })
    .await;
    assert_same(&tiny, &default, "a one byte budget and one worker");

    assert_eq!(text_low.chunks, default.chunks, "as many chunks with and without vectors");
}

/// The `low` profile writes to disk as it goes; the fixture is too small to
/// reach its 16 MiB, so the limit is lowered to a few batches.
#[tokio::test]
async fn committing_while_indexing_changes_nothing() {
    let (_dir, mut ws) = fixture();
    let default = indexed(&mut ws, baseline).await;
    let committed = indexed_with(
        &mut ws,
        |c| {
            baseline(c);
            c.runtime.resource_profile = ResourceProfile::Low;
        },
        |index| {
            let mut resources = brok_core::resources::Resources::of(ResourceProfile::Low);
            resources.commit_after_bytes = Some(10_000);
            resources.inflight_bytes = Some(5_000);
            index.set_resources(resources);
        },
    )
    .await;
    assert_same(&committed, &default, "committed every few batches");
}

/// A save through `brok config set` writes `runtime` only when it is not the default.
#[tokio::test]
async fn an_existing_config_is_read_and_written_as_before() {
    let (_dir, ws) = fixture();
    let text = std::fs::read_to_string(&ws.paths().config_file).unwrap();
    let keys: Vec<&str> = text.lines().filter(|line| !line.trim_start().starts_with('#')).collect();
    let keys = keys.join("\n");
    // The template only mentions the new keys in comments.
    assert!(!keys.contains("runtime:") && !keys.contains("max_parallel_files"), "{text}");
    assert!(!keys.contains("max_inflight_bytes") && !keys.contains("unload_after_secs"), "{text}");
    assert_eq!(ws.config().resources(), brok_core::resources::Resources::of(ResourceProfile::Balanced));
}

#[tokio::test]
async fn a_byte_budget_makes_one_batch_per_file_and_nothing_is_left_out() {
    let (_dir, mut ws) = fixture();
    set_config(&mut ws, |c| {
        c.embeddings.enabled = false;
        c.index.max_inflight_bytes = Some(1);
        c.index.max_parallel_files = Some(brok_core::resources::Workers::Count(1));
    });
    let mut index = Index::open(&ws, None, Access::Rebuild).await.unwrap();
    let steps = Mutex::new(Vec::new());
    let report = index
        .index_text(true, &|event| {
            if let Progress::Files { done, total } = event {
                steps.lock().unwrap().push((done, total));
            }
        })
        .await
        .unwrap();
    let steps = steps.into_inner().unwrap();
    // Every file costs more than the whole budget, so each one goes through alone.
    let total = steps.last().unwrap().1;
    let expected: Vec<(usize, usize)> = (1..=total).map(|done| (done, total)).collect();
    assert_eq!(steps, expected);
    assert_eq!(report.files_indexed, 71);
}

#[tokio::test]
async fn a_file_larger_than_the_whole_budget_is_indexed_alone() {
    let (_dir, mut ws) = fixture();
    // 100 KiB budget: the large file (more than 64 KiB) and others, each alone or in small groups.
    set_config(&mut ws, |c| {
        c.embeddings.enabled = false;
        c.index.max_inflight_bytes = Some(2000);
    });
    let mut index = Index::open(&ws, None, Access::Rebuild).await.unwrap();
    let steps = Mutex::new(Vec::new());
    let report = index
        .index_text(true, &|event| {
            if let Progress::Files { done, .. } = event {
                steps.lock().unwrap().push(done);
            }
        })
        .await
        .unwrap();
    assert_eq!(report.files_indexed, 71, "{report:?}");
    let steps = steps.into_inner().unwrap();
    assert!(steps.windows(2).all(|pair| pair[0] < pair[1]), "every batch makes progress: {steps:?}");
    assert!(steps.len() > 20, "the budget cut the work into many batches: {steps:?}");
    // The large file was found.
    let results = index.search(&SearchQuery { text: "generated_2499".into(), limit: 3, focus: None }).await.unwrap();
    assert_eq!(results.hits[0].path, "src/generated.rs");
}

fn counting_model(idle: Option<Duration>) -> Arc<LazyEmbedder> {
    let load: Loader = Box::new(|| Ok(Arc::new(HashEmbedder) as Arc<dyn Embedder>));
    LazyEmbedder::new(32, "test-hash", idle, load)
}

#[tokio::test]
async fn the_model_is_not_loaded_when_nothing_needs_a_vector() {
    let (_dir, ws) = fixture();
    let model = counting_model(None);
    let mut index = Index::open(&ws, Some(model.clone() as Arc<dyn Embedder>), Access::ReadWrite).await.unwrap();
    assert_eq!(model.loads(), 0, "opening the index needs no vector");
    index.index_all(false, &|_| {}).await.unwrap();
    assert_eq!(model.loads(), 1, "indexing text with vectors loads it once");
    drop(index);

    // Nothing changed: a new run, with a model that is not loaded yet, leaves it so.
    let fresh = counting_model(None);
    let mut index = Index::open(&ws, Some(fresh.clone() as Arc<dyn Embedder>), Access::ReadWrite).await.unwrap();
    let report = index.index_all(false, &|_| {}).await.unwrap();
    assert_eq!(report.files_indexed, 0);
    assert_eq!(fresh.loads(), 0, "no change, no vectors, no model");
    // A search embeds its question, and only then.
    index.search(&SearchQuery { text: "retry policy".into(), limit: 3, focus: None }).await.unwrap();
    assert_eq!(fresh.loads(), 1);
}

#[tokio::test]
async fn an_idle_model_is_freed_and_comes_back_for_the_next_search() {
    let (_dir, ws) = fixture();
    let model = counting_model(Some(Duration::from_millis(80)));
    let mut index = Index::open(&ws, Some(model.clone() as Arc<dyn Embedder>), Access::ReadWrite).await.unwrap();
    index.index_all(false, &|_| {}).await.unwrap();
    let started = Instant::now();
    while model.is_loaded() {
        assert!(started.elapsed() < Duration::from_secs(5), "the idle model stayed in memory");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let loads = model.loads();
    let results = index.search(&SearchQuery { text: "retry policy".into(), limit: 3, focus: None }).await.unwrap();
    assert!(results.semantic && !results.hits.is_empty());
    assert_eq!(model.loads(), loads + 1);
}
