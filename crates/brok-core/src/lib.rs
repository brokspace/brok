//! Core building blocks of Brokspace: workspace discovery, the `.brokspace/`
//! layout, `brok.yml` configuration, the hot/cold partition topology,
//! memories, linked workspaces and local metrics.

#![warn(missing_docs)]

pub mod activity;
pub mod adr;
pub mod config;
mod error;
pub mod fsutil;
pub mod git;
pub mod init;
pub mod insights;
pub mod integrations;
pub mod isolation;
pub mod knowledge;
pub mod level;
pub mod links;
pub mod members;
pub mod memory;
pub mod metrics;
pub mod partition;
pub mod provider;
pub mod read_policy;
pub mod resources;
pub mod review;
pub mod secrets;
pub mod signals;
pub mod state;
pub mod trust;
pub mod user;
pub mod validation;
pub mod vector_server;
pub mod verify;
pub mod workspace;

pub use config::BrokConfig;
pub use error::{CoreError, Result};
pub use knowledge::Knowledge;
pub use links::Link;
pub use memory::{Memory, MemoryDirs};
pub use partition::{Partition, PartitionMap, Tier};
pub use resources::{ResourceProfile, Resources};
pub use workspace::{Workspace, WorkspacePaths};
