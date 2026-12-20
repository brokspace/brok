//! Indexing and retrieval for Brokspace.
//!
//! Pipeline: walk the workspace (honoring `.gitignore`) → route each file
//! to its partition (root or git submodule) → skip unchanged files (stat,
//! then content hash) → cut AST-aware chunks → embed them locally → write
//! the chunk store + BM25 index. Queries run a federated hybrid search over
//! the partitions, the linked workspaces and the memories.
//!
//! Optional native backends are behind cargo features (all on by default):
//! `ast` (tree-sitter), `lancedb` (LanceDB store) and `onnx` (local
//! embeddings). Without them brok still works: structural text chunking,
//! memory-mapped Arrow IPC storage and BM25-only search.

pub mod bm25;
mod budget;
pub mod chunk;
pub mod context;
mod decisions;
pub mod embed;
mod engine;
mod evidence;
mod index;
mod insights;
pub mod language;
mod links;
mod memory;
mod os;
mod pack;
pub mod partition_index;
mod pockets;
pub use pockets::{POCKET_PREFIX, POCKET_SCOPE, pocket_of_hit, pocket_status, workspace_view};
mod priority;
pub mod qdrant;
pub mod schema;
mod search;
pub mod service;
mod signals;
pub mod storage;
pub mod store;
mod throttle;
mod timeline;
mod vault;

pub use context::{ChangedFile, ContextRequest, review_context, unavailable as unavailable_context};
pub use decisions::{Decision, DecisionQuery, DecisionScope, Decisions, Sharing, decision, decisions, parse_status};
pub use embed::{EmbedKind, Embedder, LazyEmbedder, Loader, ModelFiles, load_embedder, load_embedder_for};
pub use engine::{ENGINE_PARAMS, EngineParams, EngineReport};
pub use evidence::prepare_evidence;
pub use index::{
    Access, EXACT_SEARCH_CHUNKS, Index, IndexReport, PartitionStatus, Progress, VectorBatch, VectorJob,
    embedding_mismatch, lock_databases,
};
pub use insights::{
    Conversion, DEFAULT_INSIGHTS_PER_KIND, INSIGHT_KINDS, INSIGHTS_SCHEMA, Insight, InsightRequest, Insights,
    insight_draft, insights,
};
pub use links::LinkStatus;
pub use memory::{check_memory_hits, search_memories, search_memories_detailed};
pub use pack::{
    ContextPack, DEFAULT_PACK_TOKENS, IndexStatus, Left, Omitted, PACK_BYTES, PACK_SCHEMA, PACK_TOKENS, PackIndex,
    PackItem, PackLimits, PackRequest, PocketUse, Reason, Section, context_pack, estimate_tokens,
};
pub use partition_index::{
    StoredPartition, check_partition, indexed_files, lancedb_supported, needs_conversion, stored_partition,
    supports_format,
};
pub use search::SearchQuery;
pub use signals::{
    Findings, ReviewItem, ReviewList, after_confirm, before_confirm, check_memories, dismiss_signals, needing_review,
    restore_dismissed,
};

pub use timeline::{
    DEFAULT_TIMELINE_COMMITS, DEFAULT_TIMELINE_ENTRIES, HistoryState, StatusChange, TIMELINE_COMMITS, TIMELINE_ENTRIES,
    TIMELINE_KINDS, TIMELINE_SCHEMA, Timeline, TimelineEntry, TimelineHistory, TimelineRequest, TimelineSource,
    timeline, timeline_with,
};

/// Names of the optional backends compiled into this build.
pub fn compiled_features() -> Vec<&'static str> {
    let mut features = Vec::new();
    if cfg!(feature = "ast") {
        features.push("ast");
    }
    if cfg!(feature = "lancedb") {
        features.push("lancedb");
    }
    if cfg!(feature = "onnx") {
        features.push("onnx");
    }
    for (enabled, name) in [
        (cfg!(feature = "cuda"), "cuda"),
        (cfg!(feature = "coreml"), "coreml"),
        (cfg!(feature = "directml"), "directml"),
    ] {
        if enabled {
            features.push(name);
        }
    }
    features
}
