//! What the approximate vector index of the built-in store costs and gives
//! (brokspace/brok#367, ADR 0029): exact search, graph search and, in a build
//! with LanceDB, LanceDB, at the sizes where it matters. Writing, updating one
//! file, disk, opening, searching, peak memory and how many of the exact top
//! 10 come back.
//!
//! ```sh
//! cargo test --release -p brok-index ann_benchmark -- --ignored --nocapture
//! ```
//!
//! `BROK_BENCH_SIZES` (chunks, comma separated) chooses the sizes: 100 000 and
//! 400 000 are what the **ANN benchmark** workflow runs. Each store and size
//! is written and then searched in processes of its own, so that peak memory
//! belongs to one phase. Vectors are synthetic and clustered, the same as
//! `store_benchmark`: latency and sizes carry over to real ones, recall only
//! roughly. The exact answers come from comparing every vector in this
//! process, not from the store.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use brok_core::config::StoreBackend;
use serde_json::{Value, json};

use super::ann::{MIN_ROWS, Settings};
use super::precision_benchmark::{noise, normalize, size};
use super::{ChunkStore, resolve_backend};
use crate::chunk::Chunk;
use crate::schema::tests::sample;

const DIMS: usize = 768;
const K: usize = 10;
const QUERIES: usize = 50;
/// Chunks appended at once, and chunks between two commits of the first write.
const BATCH: usize = 256;
const COMMIT: usize = 20_480;
/// Chunks of one file.
const FILE: usize = 8;
const UPDATES: usize = 5;

fn seeded(seed: u64) -> u64 {
    // An odd multiplier spreads consecutive seeds; the state must not be 0.
    (seed.wrapping_add(1)).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1
}

/// The vector of chunk `i`: one of 200 centres plus noise of its own.
fn vector(centres: &[Vec<f32>], i: usize, salt: u64) -> Vec<f32> {
    let mut state = seeded(salt + i as u64);
    for _ in 0..8 {
        noise(&mut state);
    }
    normalize(centres[i % centres.len()].iter().map(|c| c + 0.8 * noise(&mut state)).collect())
}

fn centres() -> Vec<Vec<f32>> {
    let mut state = seeded(7);
    (0..200).map(|_| (0..DIMS).map(|_| noise(&mut state)).collect()).collect()
}

/// About 1.2 KB of words that differ from chunk to chunk.
fn content(i: usize) -> String {
    let mut state = seeded(1 << 40 | i as u64);
    let mut text = String::with_capacity(1300);
    while text.len() < 1200 {
        noise(&mut state);
        text.push_str(&format!("let value_{:x} = compute(input_{:x});\n", state >> 44, state >> 20 & 0xfff));
    }
    text
}

fn file(centres: &[Vec<f32>], n: usize, count: usize) -> (Vec<Chunk>, Vec<Vec<f32>>) {
    let range = n * FILE..((n + 1) * FILE).min(count);
    let chunks =
        range.clone().map(|i| Chunk { content: content(i), ..sample(&format!("c{i}"), &format!("f{n}.rs")) }).collect();
    (chunks, range.map(|i| vector(centres, i, 0)).collect())
}

/// `(anonymous, file backed)` bytes resident in this process, from `/proc` (Linux).
/// Anonymous memory is the process's own heap; file backed is mapped files, which
/// the system can drop and read again.
fn resident_split() -> Option<(u64, u64)> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kib = |key: &str| -> Option<u64> {
        let rest = status.lines().find_map(|line| line.strip_prefix(key))?;
        rest.split_whitespace().next()?.parse::<u64>().ok().map(|n| n * 1024)
    };
    Some((kib("RssAnon:")?, kib("RssFile:")?))
}

/// `(resident, referenced)` bytes over all mappings of this process, from
/// `/proc/self/smaps_rollup`. A page the kernel maps next to one that faulted
/// ("fault-around") is resident but not referenced until it is used.
fn rollup() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/self/smaps_rollup").ok()?;
    let kib = |key: &str| -> Option<u64> {
        let rest = text.lines().find_map(|line| line.strip_prefix(key))?;
        rest.split_whitespace().next()?.parse::<u64>().ok().map(|n| n * 1024)
    };
    Some((kib("Rss:")?, kib("Referenced:")?))
}

/// Highest memory of this process, sampled until dropped, and how much of it was
/// anonymous and how much file backed at that moment.
struct Peak {
    bytes: Arc<AtomicU64>,
    anon: Arc<AtomicU64>,
    file: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

impl Peak {
    fn watch() -> Self {
        let (bytes, stop) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (anon, file) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let (seen, done) = (Arc::clone(&bytes), Arc::clone(&stop));
        let (seen_anon, seen_file) = (Arc::clone(&anon), Arc::clone(&file));
        std::thread::spawn(move || {
            let mut system = sysinfo::System::new();
            let pid = sysinfo::get_current_pid().expect("pid");
            let refresh = sysinfo::ProcessRefreshKind::nothing().with_memory();
            while !done.load(Ordering::Relaxed) {
                system.refresh_processes_specifics(sysinfo::ProcessesToUpdate::Some(&[pid]), false, refresh);
                if let Some(process) = system.process(pid) {
                    let now = process.memory();
                    if seen.fetch_max(now, Ordering::Relaxed) < now {
                        if let Some((a, f)) = resident_split() {
                            seen_anon.store(a, Ordering::Relaxed);
                            seen_file.store(f, Ordering::Relaxed);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        Self { bytes, anon, file, stop }
    }

    /// Anonymous and file backed memory at the moment of the peak, in MB.
    fn split_megabytes(&self) -> (f64, f64) {
        (self.anon.load(Ordering::Relaxed) as f64 / 1e6, self.file.load(Ordering::Relaxed) as f64 / 1e6)
    }

    fn megabytes(&self) -> f64 {
        std::thread::sleep(Duration::from_millis(30));
        self.bytes.load(Ordering::Relaxed) as f64 / 1e6
    }
}

impl Drop for Peak {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

fn milliseconds(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1e3
}

/// Graphs for the `arrow-ann` store, as `index.ann: auto` gives; none otherwise.
/// `BROK_BENCH_ANN_THRESHOLD` lowers the threshold to try the benchmark on a
/// small size.
fn settings(store: &str) -> Settings {
    let threshold = std::env::var("BROK_BENCH_ANN_THRESHOLD").ok().and_then(|n| n.parse().ok()).unwrap_or(100_000);
    Settings { enabled: store == "arrow-ann", threshold, min_rows: MIN_ROWS }
}

async fn write(dir: &Path, backend: StoreBackend, store_name: &str, count: usize) -> Value {
    let centres = centres();
    let peak = Peak::watch();
    let mut store = ChunkStore::open(dir, backend, Some(DIMS)).await.expect("open");
    store.set_ann(settings(store_name));
    let started = Instant::now();
    // Making the data is not the store's work.
    let mut making = Duration::ZERO;
    let (mut chunks, mut vectors, mut uncommitted) = (Vec::new(), Vec::new(), 0);
    for n in 0..count.div_ceil(FILE) {
        let before = Instant::now();
        let (c, v) = file(&centres, n, count);
        making += before.elapsed();
        chunks.extend(c);
        vectors.extend(v);
        if chunks.len() >= BATCH || (n + 1) * FILE >= count {
            uncommitted += chunks.len();
            store.append(&chunks, Some(&vectors)).await.expect("append");
            chunks.clear();
            vectors.clear();
            if uncommitted >= COMMIT {
                store.commit().await.expect("commit");
                uncommitted = 0;
            }
        }
    }
    store.commit().await.expect("commit");
    let write_s = (started.elapsed() - making).as_secs_f64();
    let disk_mb = size(dir) as f64 / 1e6;
    let write_peak_mb = peak.megabytes();
    // One changed file, as the watcher writes it.
    let updates = {
        let mut times = Vec::new();
        for n in 0..UPDATES {
            let n = n * (count / FILE / UPDATES);
            let (chunks, vectors) = file(&centres, n, count);
            let started = Instant::now();
            store.delete_paths(&[format!("f{n}.rs")]).await.expect("delete");
            store.append(&chunks, Some(&vectors)).await.expect("append");
            store.commit().await.expect("commit");
            times.push(milliseconds(started));
        }
        median(times)
    };
    json!({
        "format": format!("{:?}", store.format().precision), "write_s": write_s, "disk_mb": disk_mb,
        "write_peak_mb": write_peak_mb, "update_ms": updates, "disk_after_updates_mb": size(dir) as f64 / 1e6,
    })
}

async fn search(dir: &Path, backend: StoreBackend, store_name: &str, count: usize) -> Value {
    let centres = centres();
    let queries: Vec<Vec<f32>> = (0..QUERIES).map(|q| vector(&centres, q * 37, 1 << 50)).collect();
    let peak = Peak::watch();
    let started = Instant::now();
    let mut store = ChunkStore::open(dir, backend, Some(DIMS)).await.expect("open");
    store.set_ann(settings(store_name));
    let open_ms = milliseconds(started);
    let mb = |(a, f): (u64, u64)| (a as f64 / 1e6, f as f64 / 1e6);
    let after_open = resident_split().map_or((0.0, 0.0), mb);
    let (mut times, mut found) = (Vec::new(), Vec::new());
    let mut after_first = (0.0, 0.0);
    for query in &queries {
        let started = Instant::now();
        let hits = store.vector_search(query, K).await.expect("search");
        times.push(milliseconds(started));
        found.push(hits.into_iter().map(|(id, _)| id).collect::<Vec<_>>());
        if found.len() == 1 {
            after_first = resident_split().map_or((0.0, 0.0), mb);
        }
    }
    let search_peak_mb = peak.megabytes();
    let (peak_anon_mb, peak_file_mb) = peak.split_megabytes();
    let at_end = resident_split().map_or((0.0, 0.0), mb);
    let (rolled_rss, rolled_referenced) = rollup().map_or((0.0, 0.0), |(r, f)| (r as f64 / 1e6, f as f64 / 1e6));
    let indexed = match &store {
        #[cfg(feature = "lancedb")]
        ChunkStore::Lance(store) => store.has_usable_index().await.expect("index"),
        _ => false,
    };
    let graphs = store.ann_status().map_or(0, |status| status.graphs);
    let graph_mb = store.ann_status().map_or(0.0, |status| status.bytes as f64 / 1e6);
    // The exact results, one stored vector at a time.
    let mut exact: Vec<Vec<(f32, usize)>> = vec![Vec::new(); QUERIES];
    for i in 0..count {
        let stored = vector(&centres, i, 0);
        for (query, best) in queries.iter().zip(&mut exact) {
            let score: f32 = query.iter().zip(&stored).map(|(a, b)| a * b).sum();
            if best.len() < K || score > best[K - 1].0 {
                let at = best.partition_point(|(s, _)| *s >= score);
                best.insert(at, (score, i));
                best.truncate(K);
            }
        }
    }
    let matched: usize = exact
        .iter()
        .zip(&found)
        .map(|(best, found)| best.iter().filter(|(_, i)| found.contains(&format!("c{i}"))).count())
        .sum();
    let first_ms = times[0];
    times.sort_by(f64::total_cmp);
    json!({
        "open_ms": open_ms, "first_ms": first_ms, "p50_ms": times[QUERIES / 2], "p95_ms": times[QUERIES * 95 / 100],
        "search_peak_mb": search_peak_mb, "peak_anon_mb": peak_anon_mb, "peak_file_mb": peak_file_mb,
        "after_open_anon_mb": after_open.0, "after_open_file_mb": after_open.1,
        "after_first_anon_mb": after_first.0, "after_first_file_mb": after_first.1,
        "end_anon_mb": at_end.0, "end_file_mb": at_end.1, "end_rss_mb": rolled_rss, "end_referenced_mb": rolled_referenced, "indexed": indexed, "graphs": graphs, "graph_mb": graph_mb, "recall": 100.0 * matched as f64 / (K * QUERIES) as f64,
    })
}

/// Runs one phase in a new process and returns what it measured.
fn child(phase: &str, dir: &Path, store: &str, count: usize) -> Value {
    let output = Command::new(std::env::current_exe().expect("test binary"))
        .args(["ann_benchmark", "--ignored", "--nocapture"])
        .env("BROK_BENCH_PHASE", phase)
        .env("BROK_BENCH_DIR", dir)
        .env("BROK_BENCH_STORE", store)
        .env("BROK_BENCH_SIZES", count.to_string())
        .output()
        .expect("child");
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().find_map(|line| line.split_once("RESULT ").map(|(_, json)| json));
    match line {
        Some(line) => serde_json::from_str(line).expect("result"),
        None => panic!("{phase} {store} {count} failed:\n{text}\n{}", String::from_utf8_lossy(&output.stderr)),
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a benchmark: run it in release with --ignored --nocapture"]
async fn ann_benchmark() {
    let sizes = std::env::var("BROK_BENCH_SIZES").unwrap_or_else(|_| "10000,20000,100000,400000".into());
    let sizes: Vec<usize> = sizes.split(',').map(|n| n.trim().parse().expect("a number of chunks")).collect();
    if let Ok(phase) = std::env::var("BROK_BENCH_PHASE") {
        let dir = std::env::var("BROK_BENCH_DIR").expect("dir");
        let store_name = std::env::var("BROK_BENCH_STORE").unwrap_or_default();
        let backend = match store_name.as_str() {
            "lancedb" => StoreBackend::Lancedb,
            _ => StoreBackend::Arrow,
        };
        let result = match phase.as_str() {
            "write" => write(Path::new(&dir), backend, &store_name, sizes[0]).await,
            _ => search(Path::new(&dir), backend, &store_name, sizes[0]).await,
        };
        println!("RESULT {result}");
        return;
    }
    let mut stores = vec!["arrow", "arrow-ann"];
    if resolve_backend(StoreBackend::Lancedb).is_ok() {
        stores.push("lancedb");
    }
    println!(
        "| chunks | store | write s | update ms | disk MB | after updates MB | write peak MB | open ms | first ms | p50 ms | p95 ms | search peak MB | of it heap MB | of it mapped MB | recall@{K} | graphs MB |"
    );
    println!("|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    for count in sizes {
        for store in &stores {
            let dir = tempfile::tempdir().expect("temp dir");
            let w = child("write", dir.path(), store, count);
            let s = child("search", dir.path(), store, count);
            let n = |v: &Value, key: &str| v[key].as_f64().expect("number");
            let name = if *store == "arrow" {
                "arrow (exact)"
            } else if *store == "arrow-ann" {
                "arrow (graphs)"
            } else if s["indexed"] == true {
                "lancedb (index)"
            } else {
                "lancedb (no index)"
            };
            assert_eq!(w["format"], "Half", "new stores are float16");
            eprintln!(
                "memory {count} {name}: heap/mapped MB after open {:.0}/{:.0}, after the first query {:.0}/{:.0}, end {:.0}/{:.0}; at the end resident {:.0} MB, referenced {:.0} MB",
                n(&s, "after_open_anon_mb"),
                n(&s, "after_open_file_mb"),
                n(&s, "after_first_anon_mb"),
                n(&s, "after_first_file_mb"),
                n(&s, "end_anon_mb"),
                n(&s, "end_file_mb"),
                n(&s, "end_rss_mb"),
                n(&s, "end_referenced_mb"),
            );
            println!(
                "| {count} | {name} | {:.1} | {:.0} | {:.0} | {:.0} | {:.0} | {:.1} | {:.1} | {:.1} | {:.1} | {:.0} | {:.0} | {:.0} | {:.1}% | {:.0} |",
                n(&w, "write_s"),
                n(&w, "update_ms"),
                n(&w, "disk_mb"),
                n(&w, "disk_after_updates_mb"),
                n(&w, "write_peak_mb"),
                n(&s, "open_ms"),
                n(&s, "first_ms"),
                n(&s, "p50_ms"),
                n(&s, "p95_ms"),
                n(&s, "search_peak_mb"),
                n(&s, "peak_anon_mb"),
                n(&s, "peak_file_mb"),
                n(&s, "recall"),
                n(&s, "graph_mb"),
            );
        }
    }
}
