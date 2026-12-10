//! Manifest-driven synchronization of Brokspace index snapshots through
//! S3-compatible object storage (AWS S3, Cloudflare R2, MinIO).
//!
//! Four parts with clear boundaries (ADR 0032):
//!
//! - [`remote`]: reaching the bucket and the few operations the protocol needs
//!   (read, create if absent, replace if unchanged, list). Any
//!   `object_store::ObjectStore` stands behind it.
//! - [`manifest`]: the versioned document that describes a snapshot.
//! - [`local`]: the consistent export of the index, the staging area and the
//!   safe swap that activates a download.
//! - [`engine`]: generations, comparison, push, pull, restore, history.
//!
//! Synchronization is manual: nothing here runs unless a command asks for it.

mod crypto;
pub mod engine;
pub mod error;
pub mod local;
pub mod manifest;
pub mod remote;

pub use engine::{
    Direction, Engine, Expected, HistoryEntry, PlanReport, Progress, ProgressFn, PullOptions, PullReport, PushOptions,
    PushReport, Relation, StatusReport, Transfer, classify,
};
pub use error::{SyncError, kind_of};
pub use local::Layout;
pub use remote::{Connection, Remote, Target, connect};
