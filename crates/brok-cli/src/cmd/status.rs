//! `brok status`

use std::path::Path;

use anyhow::Result;
use brok_core::Workspace;
use brok_core::isolation::{Isolation, brought_in};
use brok_index::{Access, Index, PartitionStatus};
use brok_shard::{InstalledShard, Registry};
use console::style;
use serde_json::{Value, json};

use crate::{daemon, readiness, ui};

/// Arguments of `brok status`.
#[derive(Debug, clap::Args)]
pub struct Args {
    /// Print JSON (for editors and scripts). A folder without a workspace
    /// prints `{"initialized": false}` instead of failing.
    #[arg(long)]
    json: bool,
}

pub async fn run(cwd: &Path, args: Args) -> Result<()> {
    if args.json {
        let status = match Workspace::discover(cwd) {
            Ok(workspace) => json_status(&workspace).await?,
            Err(_) => json!({
                "version": env!("CARGO_PKG_VERSION"),
                "initialized": false,
                "ask_events": [super::ask::EVENTS_V1],
            }),
        };
        println!("{}", ui::printable_json(&status.to_string()));
        return Ok(());
    }

    let workspace = super::workspace(cwd)?;
    let config = workspace.config();
    let running = daemon::is_running(&workspace).await;

    ui::header("Workspace");
    println!("  root:        {}", ui::printable(&workspace.root().display().to_string()));
    println!(
        "  daemon:      {}",
        if running { style("running").green().to_string() } else { style("stopped").dim().to_string() }
    );
    let features = brok_index::compiled_features();
    println!("  backends:    {}", if features.is_empty() { "none (lean build)".into() } else { features.join(", ") });
    println!(
        "  embeddings:  {}",
        if config.embeddings.enabled {
            format!(
                "{} ({} dims, {:?})",
                ui::printable(&config.embeddings.model),
                config.embeddings.dimensions,
                config.embeddings.variant
            )
        } else {
            "disabled (BM25 only)".into()
        }
    );
    println!("  resources:   {}", config.resources().summary());
    if config.llm.fallback.is_empty() {
        println!("  llm:         {}", ui::printable(&config.llm.default));
    } else {
        println!(
            "  llm:         {} (falls back to {})",
            ui::printable(&config.llm.default),
            ui::printable(&config.llm.fallback.join(", then "))
        );
    }
    println!("  sync:        {:?}", config.sync.backend);
    if let Some(vault) = brok_core::memory::vault_pending(workspace.paths(), workspace.config()) {
        println!("  vault:       {}", style(ui::printable(&vault.message())).yellow());
    }
    let (lost, tokens) = super::usage::context_dropped(&brok_core::metrics::load(workspace.paths(), 7));
    if lost > 0 {
        println!(
            "  context:     {}",
            style(format!(
                "{lost} answer(s) in the last 7 days had no workspace context ({tokens} tokens left out): the prompt window was full (`brok usage`)"
            ))
            .yellow()
        );
    }

    println!();
    ui::header("Index");
    let partitions = partitions(&workspace).await?;
    if partitions.is_empty() {
        println!("  not indexed yet (run `brok index`)");
    }
    if let Some(warning) = brok_index::embedding_mismatch(&config.embeddings, &partitions) {
        println!("  {}", style(ui::printable(&warning)).yellow());
    }
    if partitions.iter().any(|p| p.backend == "arrow" && p.chunks > brok_index::EXACT_SEARCH_CHUNKS && !ann_active(p)) {
        println!("  {}", LARGE_HINT);
    }
    if brok_index::needs_conversion(&workspace.paths().databases) {
        println!("  {} (run `brok index --rebuild`)", style(super::scope::UNREADABLE).yellow());
    } else if partitions.iter().any(|p| p.backend == "lancedb") {
        println!("  {}", CONVERT_HINT);
    }
    if config.index.store == brok_core::config::StoreBackend::Qdrant {
        match super::store::connection_of(&workspace) {
            Some(connection) => println!("  vector server: {} (`brok store status`)", ui::printable(&connection.url)),
            None => println!("  vector server: none connected, searches are local (`brok store connect`)"),
        }
    }
    for p in partitions {
        println!(
            "  {:<5} {:<28} {:>6} files {:>7} chunks  {} {}",
            tier(&p),
            ui::printable(display_path(&p)),
            p.files,
            p.chunks,
            p.backend,
            search_mode(&p)
        );
        if let Some(line) = ann_line(&p) {
            println!("        {line}");
        }
    }

    let links = super::link::statuses(&workspace).await?;
    if !links.is_empty() {
        println!();
        ui::header("Linked workspaces");
        for link in &links {
            let state = match &link.error {
                Some(error) => style(ui::printable(error)).yellow().to_string(),
                None => format!("{} files, {} chunks", link.files, link.chunks),
            };
            println!(
                "  {:<16} {:<28} {state}",
                ui::printable(&link.name),
                ui::printable(link.git.as_deref().unwrap_or(&link.root))
            );
        }
    }

    let members = brok_core::members::Member::all(&workspace);
    if !members.is_empty() {
        println!();
        ui::header("Meta Workspace members");
        for member in &members {
            let state = match member.state() {
                brok_core::members::MemberState::NotApproved => style("not approved (brok trust)").yellow().to_string(),
                brok_core::members::MemberState::Missing => style("missing").red().to_string(),
                brok_core::members::MemberState::NotCloned => {
                    style("not cloned (brok workspace sync)").yellow().to_string()
                }
                _ if super::scope::member_needs_conversion(&workspace, member) => {
                    style(super::scope::conversion_hint(&workspace, member)).yellow().to_string()
                }
                _ if member.is_git() => "searchable (cloned by brok)".to_owned(),
                _ if member.is_workspace() => "searchable (own brokspace)".to_owned(),
                _ if member.is_indexed(workspace.root()) => "searchable (indexed here)".to_owned(),
                _ if member.as_link(workspace.root()).is_some() => {
                    style("not indexed yet (brok workspace sync)").yellow().to_string()
                }
                _ => style("part of this workspace").dim().to_string(),
            };
            println!(
                "  {:<16} {:<28} {state}",
                ui::printable(&member.id),
                ui::printable(&member.root.display().to_string())
            );
        }
    }

    println!();
    ui::header("Memory");
    let isolation = Isolation::read(workspace.paths(), config);
    if isolation.on() {
        println!("  isolated ({}): global memories and the Obsidian vault are off", isolation.reason());
        let outside = brought_in(config);
        if !outside.is_empty() {
            println!("  still searched from other folders: {}", ui::printable(&outside.join(", ")));
        }
    }
    if config.memory.enabled {
        let counts = memory_counts(&workspace);
        println!(
            "  {} private, {} shared, {} global{}",
            counts.0,
            counts.1,
            counts.2,
            if config.memory.sessions { "" } else { " (chat sessions are not saved)" }
        );
    } else {
        println!("  off (memory.enabled)");
    }

    println!();
    ui::header("Shards");
    if config.debug.shard_log {
        println!(
            "  activity log on: {}",
            ui::printable(&brok_core::activity::log_dir(workspace.paths()).join("shards.jsonl").display().to_string())
        );
    }
    let shards = Registry::new(workspace.paths()).list()?;
    if shards.is_empty() {
        println!("  none installed");
    }
    for shard in shards {
        let state = match shard_state(&workspace, &shard) {
            "disabled" => style("disabled").dim().to_string(),
            "skills" => style("skills").cyan().to_string(),
            "missing-binary" => style("missing binary").red().to_string(),
            other => style(other).green().to_string(),
        };
        let source = shard.lock.as_ref().map(|l| l.source.to_string()).unwrap_or_default();
        let source = style(ui::printable(&source)).dim();
        println!("  {:<24} {:<10} {:<16} {source}", ui::printable(&shard.manifest.name), shard.manifest.version, state);
        // Only where the user turned it on, so the output of everyone else is unchanged.
        if let Some(status) = sandbox_status(&workspace, &shard) {
            println!("    os sandbox: {}", style(status.headline()).dim());
        }
    }
    Ok(())
}

async fn json_status(workspace: &Workspace) -> Result<Value> {
    let config = workspace.config();
    let llm = config.llm.providers.get(&config.llm.default);
    // An index that cannot be read is part of the readiness report.
    let read = partitions(workspace).await;
    if let Err(e) = &read {
        tracing::warn!("cannot read the index: {e:#}");
    }
    let readiness = readiness::assess(workspace, read.as_deref().ok()).await;
    let large_index = read.as_deref().is_ok_and(|parts| {
        parts.iter().any(|p| p.backend == "arrow" && p.chunks > brok_index::EXACT_SEARCH_CHUNKS && !ann_active(p))
    });
    let index: Vec<Value> = read
        .unwrap_or_default()
        .iter()
        .map(|p| {
            json!({
                "tier": tier(p), "path": display_path(p), "files": p.files, "chunks": p.chunks,
                "backend": p.backend, "semantic": p.semantic,
                "embedded": p.embedded, "waiting": p.waiting,
                "ann": p.ann.as_ref().map(ann_json),
            })
        })
        .collect();
    let shards: Vec<Value> = Registry::new(workspace.paths())
        .list()?
        .iter()
        .map(|shard| {
            let mut entry = json!({
                "name": shard.manifest.name,
                "version": shard.manifest.version.to_string(),
                "description": shard.manifest.description,
                "state": shard_state(workspace, shard),
                "source": shard.lock.as_ref().map(|l| l.source.to_string()),
            });
            if let Some(status) = sandbox_status(workspace, shard) {
                entry["sandbox"] = json!(status);
            }
            entry
        })
        .collect();
    let memories = memory_counts(workspace);
    let members: Vec<Value> = brok_core::members::Member::all(workspace)
        .iter()
        .map(|m| {
            let mut member = json!({ "id": m.id, "root": m.root, "state": m.state(), "has_brokspace": m.is_workspace(), "git": m.config.git });
            // For a member brok indexes itself: whether that index exists.
            if m.as_link(workspace.root()).is_some() {
                member["indexed"] = json!(m.is_indexed(workspace.root()));
            }
            member
        })
        .collect();
    let isolated = Isolation::read(workspace.paths(), config).on();
    let mut status = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "initialized": true,
        // Versions of the `--events` schema of `brok ask --json` (brok#152).
        "ask_events": [super::ask::EVENTS_V1],
        "root": workspace.root(),
        "daemon": { "running": daemon::is_running(workspace).await },
        "backends": brok_index::compiled_features(),
        "embeddings": {
            "enabled": config.embeddings.enabled,
            "model": config.embeddings.model,
            "dimensions": config.embeddings.dimensions,
        },
        "runtime": { "resource_profile": config.runtime.resource_profile.name() },
        "llm": {
            "provider": config.llm.default,
            "model": llm.map(|p| p.model.as_str()),
            "base_url": llm.map(|p| p.base_url.as_str()),
        },
        "index": index,
        "store": store_json(workspace, large_index).await,
        "readiness": readiness,
        "shards": shards,
        "links": super::link::statuses(workspace).await?,
        "memory": {
            "enabled": config.memory.enabled,
            "sessions": config.memory.sessions,
            "global": config.memory.global && !isolated,
            "counts": { "private": memories.0, "shared": memories.1, "global": memories.2 },
        },
    });
    // Present only in a Meta Workspace, so the output of every other workspace is unchanged.
    if !members.is_empty() {
        status["members"] = json!(members);
    }
    // Present only when switched on (ADR 0050); the token is never printed here.
    if config.runtime.http.enabled {
        let port = config.runtime.http.port;
        status["daemon"]["http"] = json!({ "address": crate::http_api::address(port).to_string(), "port": port });
    }
    if config.debug.shard_log {
        status["shard_log"] = json!(true);
    }
    // Present only when it happened, so the output of every other workspace is unchanged.
    let (lost, tokens) = super::usage::context_dropped(&brok_core::metrics::load(workspace.paths(), 7));
    if let Some(vault) = brok_core::memory::vault_pending(workspace.paths(), workspace.config()) {
        status["vault_pending"] = vault.json();
    }
    if lost > 0 {
        status["context_dropped"] = json!({ "days": 7, "answers": lost, "tokens": tokens });
    }
    if let Some(first) = config.llm.fallback.first() {
        status["llm"]["fallback"] = json!(first);
        if config.llm.fallback.len() > 1 {
            status["llm"]["fallback_chain"] = json!(config.llm.fallback);
        }
    }
    // Likewise: present only when it applies.
    if isolated {
        status["isolated"] = json!(true);
    }
    Ok(status)
}

/// The chunk store and its vector server (`index.store: qdrant`, ADR 0026), and
/// the warning for a built-in store above what exact search is meant for.
async fn store_json(workspace: &Workspace, large_index: bool) -> Value {
    // Offline: `brok status` is polled by editors. The server's health is `brok store status` and `brok store test`.
    let mut store = super::store::describe(workspace, false).await;
    store["large_index"] = json!(large_index);
    store["warning"] = if large_index { json!(LARGE_HINT) } else { Value::Null };
    store
}

/// Private, shared and global memories.
fn memory_counts(workspace: &Workspace) -> (usize, usize, usize) {
    use brok_core::memory::Scope;
    let memories = brok_core::MemoryDirs::of(workspace.paths(), workspace.config()).list();
    let count = |scope| memories.iter().filter(|m| m.scope == scope).count();
    (count(Scope::Private), count(Scope::Shared), count(Scope::Global))
}

async fn partitions(workspace: &Workspace) -> Result<Vec<PartitionStatus>> {
    let index = Index::open(workspace, None, Access::ReadOnly).await?;
    index.status().await
}

/// Said where an index made with LanceDB is shown (ADR 0021).
pub(crate) const CONVERT_HINT: &str =
    "made with LanceDB, still read as it is; `brok index --rebuild` converts it to the built-in store (embeds again)";

/// Said when the built-in store holds more than its exact search is meant for (ADR 0021).
pub(crate) const LARGE_HINT: &str = "over 100 000 chunks in the built-in store: search compares every vector, so it slows down and uses more memory as it grows; a build with LanceDB (`cargo install brok-cli --features lancedb`, `index.store: lancedb`) searches large indexes faster";

/// How the partition is searched, and how far its embedding has got.
fn ann_active(p: &PartitionStatus) -> bool {
    p.ann.as_ref().is_some_and(|ann| ann.active)
}

/// How the approximate vector index of a partition stands, for a partition
/// where that matters: big enough for it, or already holding graphs.
fn ann_line(p: &PartitionStatus) -> Option<String> {
    let ann = p.ann.as_ref()?;
    if ann.active {
        let recall = ann.build_recall.map_or(String::new(), |r| format!(", recall {r}% when built"));
        return Some(format!(
            "vector index: approximate (HNSW), {} of {} chunks in {} graph{}, {}{recall}",
            ann.rows,
            ann.chunks,
            ann.graphs,
            if ann.graphs == 1 { "" } else { "s" },
            indicatif::HumanBytes(ann.bytes),
        ));
    }
    if ann.chunks < ann.threshold && ann.graphs == 0 {
        return None;
    }
    Some(if !ann.enabled {
        "vector index: exact (index.ann is off)".to_owned()
    } else if ann.chunks >= ann.threshold {
        "vector index: exact for now; the approximate index is built by the next `brok index`".to_owned()
    } else {
        "vector index: exact (below index.ann_threshold)".to_owned()
    })
}

fn ann_json(ann: &brok_index::store::ann::Status) -> Value {
    json!({
        "enabled": ann.enabled, "threshold": ann.threshold, "active": ann.active, "graphs": ann.graphs,
        "segments": ann.segments, "rows": ann.rows, "bytes": ann.bytes, "build_recall": ann.build_recall,
        "unusable": ann.unusable,
    })
}

fn search_mode(p: &PartitionStatus) -> String {
    let mode = if p.semantic { "hybrid" } else { "bm25" };
    if p.waiting == 0 {
        return mode.to_owned();
    }
    // Rounded down, so it never reads 100% while something waits.
    format!("{mode}, {}% embedded ({} chunks waiting)", p.embedded * 100 / p.chunks.max(1), p.waiting)
}

fn tier(p: &PartitionStatus) -> String {
    format!("{:?}", p.tier).to_lowercase()
}

fn display_path(p: &PartitionStatus) -> &str {
    if p.path.is_empty() { "." } else { p.path.as_str() }
}

/// What the system enforces of a shard's permissions, when the sandbox is on
/// for it and the shard has a process.
pub(crate) fn sandbox_status(workspace: &Workspace, shard: &InstalledShard) -> Option<brok_shard::os_sandbox::Status> {
    use brok_core::resources::ShardSandbox;
    let mode = workspace.config().shard_sandbox(&shard.manifest.name);
    (mode != ShardSandbox::Off && shard.manifest.has_process())
        .then(|| brok_shard::os_sandbox::assess(&shard.manifest, mode, &brok_shard::os_sandbox::Support::detect()))
}

/// `enabled`, `disabled`, `skills` (a skill-only shard) or `missing-binary`.
fn shard_state(workspace: &Workspace, shard: &InstalledShard) -> &'static str {
    match (workspace.config().shard_enabled(&shard.manifest.name), shard.manifest.has_process(), shard.is_runnable()) {
        (false, _, _) => "disabled",
        (true, false, _) => "skills",
        (true, true, false) => "missing-binary",
        (true, true, true) => "enabled",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vector_index_is_mentioned_only_where_it_matters() {
        use brok_index::store::ann::Status;
        let part = |ann: Option<Status>| PartitionStatus {
            id: "root".into(),
            path: String::new(),
            tier: brok_core::Tier::Cold,
            backend: "arrow",
            files: 1,
            chunks: 1,
            embedded: 1,
            waiting: 0,
            semantic: true,
            ann,
            embedding: None,
        };
        let status = |enabled, chunks, graphs| Status {
            enabled,
            threshold: 100_000,
            chunks,
            active: graphs > 0,
            graphs,
            segments: 3,
            rows: chunks,
            bytes: 51_000_000,
            build_recall: Some(97),
            unusable: 0,
        };
        assert_eq!(ann_line(&part(None)), None);
        assert_eq!(ann_line(&part(Some(status(true, 5_000, 0)))), None, "small indexes say nothing");
        let line = ann_line(&part(Some(status(true, 400_000, 2)))).unwrap();
        assert!(line.starts_with("vector index: approximate (HNSW), 400000 of 400000 chunks in 2 graphs"), "{line}");
        assert!(line.contains("recall 97% when built"), "{line}");
        assert!(ann_line(&part(Some(status(true, 400_000, 0)))).unwrap().contains("built by the next `brok index`"));
        assert!(ann_line(&part(Some(status(false, 400_000, 0)))).unwrap().contains("index.ann is off"));
    }

    #[test]
    fn search_mode_shows_what_is_still_waiting() {
        let part = |embedded, waiting, semantic| PartitionStatus {
            id: "root".into(),
            path: String::new(),
            tier: brok_core::Tier::Cold,
            backend: "arrow",
            files: 1,
            chunks: embedded + waiting,
            embedded,
            waiting,
            semantic,
            ann: None,
            embedding: None,
        };
        assert_eq!(search_mode(&part(10, 0, true)), "hybrid");
        assert_eq!(search_mode(&part(0, 0, false)), "bm25");
        assert_eq!(search_mode(&part(620, 880, false)), "bm25, 41% embedded (880 chunks waiting)");
        assert_eq!(search_mode(&part(999, 1, true)), "hybrid, 99% embedded (1 chunks waiting)");
    }
}
