//! The canonical tree hash `tree-v1` (brok-shard `treehash.rs`, specified in brok-shard-check `docs/tree-hash.md`)
//! of sources held in memory. The paths here are already checked (relative, `/` separated, no `.` or `..`), so only
//! the stream is computed; a test in `brok-cli` checks it against brok-shard.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

/// `tree-v1:sha256:<hex>` of the files, by path.
pub(crate) fn tree_v1(files: &BTreeMap<String, Vec<u8>>) -> String {
    // BTreeMap<String> iterates in byte order of the paths, which is the order of the format.
    let mut hasher = Sha256::new();
    hasher.update(b"brok-tree-v1\0");
    hasher.update((files.len() as u64).to_be_bytes());
    for (path, content) in files {
        hasher.update((path.len() as u64).to_be_bytes());
        hasher.update(path.as_bytes());
        hasher.update((content.len() as u64).to_be_bytes());
        hasher.update(Sha256::digest(content));
    }
    format!("tree-v1:sha256:{}", hex::encode(hasher.finalize()))
}
