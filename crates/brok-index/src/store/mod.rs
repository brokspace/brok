//! Chunk storage backends.
//!
//! - [`arrow`]: immutable, memory-mapped Arrow IPC segments with exact
//!   (flat) vector search; zero native dependencies. What `auto` picks for a
//!   new index (ADR 0021).
//! - [`lance`] (feature `lancedb`): LanceDB tables with ANN vector indexes;
//!   kept for the indexes made with it and for who asks for it.
//!
//! Both share the schema in [`crate::schema`]. Writes are staged with
//! [`ChunkStore::delete_paths`] / [`ChunkStore::append`] and published by
//! [`ChunkStore::commit`].

pub mod ann;
pub mod arrow;
#[cfg(feature = "lancedb")]
pub mod lance;

use std::path::Path;

use anyhow::{Result, bail};
use brok_core::config::StoreBackend;

use crate::chunk::Chunk;
use crate::schema::VectorFormat;

/// A chunk store, dispatched statically over the compiled backends.
pub enum ChunkStore {
    /// Arrow IPC files.
    Arrow(arrow::ArrowStore),
    /// LanceDB table.
    #[cfg(feature = "lancedb")]
    Lance(lance::LanceStore),
}

/// Resolves `auto` to the backend of a new index (the built-in one) and checks
/// that the build has the one asked for. An existing index keeps its own: see
/// `PartitionIndex::open`.
pub fn resolve_backend(requested: StoreBackend) -> Result<StoreBackend> {
    match requested {
        // `qdrant` keeps the whole index in the built-in store: the server is a replica (ADR 0026).
        StoreBackend::Auto | StoreBackend::Arrow | StoreBackend::Qdrant => Ok(StoreBackend::Arrow),
        StoreBackend::Lancedb if cfg!(feature = "lancedb") => Ok(StoreBackend::Lancedb),
        StoreBackend::Lancedb => {
            bail!("index.store is `lancedb` but brok was built without the `lancedb` feature; use `auto` or `arrow`")
        }
    }
}

impl ChunkStore {
    /// Opens (or creates) the store in `dir`.
    pub async fn open(dir: &Path, backend: StoreBackend, dims: Option<usize>) -> Result<Self> {
        match resolve_backend(backend)? {
            #[cfg(feature = "lancedb")]
            StoreBackend::Lancedb => Ok(Self::Lance(lance::LanceStore::open(dir, dims).await?)),
            _ => Ok(Self::Arrow(arrow::ArrowStore::open(dir, dims)?)),
        }
    }

    /// Backend name, for status output.
    pub fn backend_name(&self) -> &'static str {
        match self {
            Self::Arrow(_) => "arrow",
            #[cfg(feature = "lancedb")]
            Self::Lance(_) => "lancedb",
        }
    }

    /// Embedding dimensions of the vector column, if any.
    pub fn dims(&self) -> Option<usize> {
        match self {
            Self::Arrow(store) => store.dims(),
            #[cfg(feature = "lancedb")]
            Self::Lance(store) => store.dims(),
        }
    }

    /// How the vectors are stored.
    pub fn format(&self) -> VectorFormat {
        match self {
            Self::Arrow(store) => store.format(),
            #[cfg(feature = "lancedb")]
            Self::Lance(store) => store.format(),
        }
    }

    /// Frees the space of replaced data older than `older_than`. The Arrow
    /// store already removes it at each commit.
    pub async fn prune(&mut self, older_than: std::time::Duration) -> Result<()> {
        match self {
            Self::Arrow(_) => {
                let _ = older_than;
                Ok(())
            }
            #[cfg(feature = "lancedb")]
            Self::Lance(store) => store.prune(older_than).await,
        }
    }

    /// Stages the removal of every chunk of `paths`.
    pub async fn delete_paths(&mut self, paths: &[String]) -> Result<()> {
        match self {
            Self::Arrow(store) => {
                store.delete_paths(paths);
                Ok(())
            }
            #[cfg(feature = "lancedb")]
            Self::Lance(store) => store.delete_paths(paths).await,
        }
    }

    /// Stages new chunks (with vectors when the store has a vector column).
    pub async fn append(&mut self, chunks: &[Chunk], vectors: Option<&[Vec<f32>]>) -> Result<()> {
        if chunks.is_empty() {
            return Ok(());
        }
        match self {
            Self::Arrow(store) => store.append(chunks, vectors),
            #[cfg(feature = "lancedb")]
            Self::Lance(store) => store.append(chunks, vectors).await,
        }
    }

    /// Sets when the built-in store builds and uses approximate vector
    /// graphs (`index.ann`). Other stores have their own indexes.
    pub fn set_ann(&mut self, settings: ann::Settings) {
        // Irrefutable in builds without LanceDB.
        #[allow(irrefutable_let_patterns)]
        if let Self::Arrow(store) = self {
            store.set_ann(settings);
        }
    }

    /// What the approximate vector graphs are doing (`None` for stores without them).
    pub fn ann_status(&self) -> Option<ann::Status> {
        match self {
            Self::Arrow(store) => Some(store.ann_status()),
            #[cfg(feature = "lancedb")]
            Self::Lance(_) => None,
        }
    }

    /// Percent of the exact top 10 that graph searches return, over `queries`
    /// stored vectors (`None` when graphs are not in use).
    pub fn ann_recall(&self, queries: usize) -> Option<u8> {
        match self {
            Self::Arrow(store) => store.ann_recall(queries),
            #[cfg(feature = "lancedb")]
            Self::Lance(_) => None,
        }
    }

    /// Publishes staged changes.
    pub async fn commit(&mut self) -> Result<()> {
        match self {
            // Writing may build vector graphs, which takes a while: do not
            // hold up the other tasks of the runtime meanwhile.
            Self::Arrow(store) => match tokio::runtime::Handle::try_current() {
                Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                    tokio::task::block_in_place(|| store.commit())
                }
                _ => store.commit(),
            },
            #[cfg(feature = "lancedb")]
            Self::Lance(store) => store.commit().await,
        }
    }

    /// Fetches chunks by id (unknown ids are skipped).
    pub async fn get(&self, ids: &[String]) -> Result<Vec<Chunk>> {
        match self {
            Self::Arrow(store) => store.get(ids),
            #[cfg(feature = "lancedb")]
            Self::Lance(store) => store.get(ids).await,
        }
    }

    /// Nearest chunks to a normalized query vector, as (id, cosine similarity).
    pub async fn vector_search(&self, query: &[f32], k: usize) -> Result<Vec<(String, f32)>> {
        if self.dims().is_none() || k == 0 {
            return Ok(Vec::new());
        }
        match self {
            Self::Arrow(store) => Ok(store.vector_search(query, k)),
            #[cfg(feature = "lancedb")]
            Self::Lance(store) => store.vector_search(query, k).await,
        }
    }

    /// Ids of the chunks that have a vector, for the stores a replica can follow.
    pub(crate) fn vector_ids(&self) -> Option<Vec<String>> {
        match self {
            Self::Arrow(store) => Some(store.vector_ids()),
            #[cfg(feature = "lancedb")]
            Self::Lance(_) => None,
        }
    }

    /// The vectors of the chunks `ids` (those that have one).
    pub(crate) fn vectors_of(&self, ids: &[String]) -> Vec<(String, Vec<f32>)> {
        match self {
            Self::Arrow(store) => store.vectors_of(ids),
            #[cfg(feature = "lancedb")]
            Self::Lance(_) => Vec::new(),
        }
    }

    /// Number of committed chunks.
    pub async fn count(&self) -> Result<usize> {
        match self {
            Self::Arrow(store) => Ok(store.count()),
            #[cfg(feature = "lancedb")]
            Self::Lance(store) => store.count().await,
        }
    }
}

/// Escapes a string literal for a SQL filter.
#[cfg_attr(not(feature = "lancedb"), allow(dead_code))]
pub(crate) fn sql_list(values: &[String]) -> String {
    values.iter().map(|v| format!("'{}'", v.replace('\'', "''"))).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod ann_benchmark;
#[cfg(test)]
mod precision_benchmark;
#[cfg(test)]
mod store_benchmark;
