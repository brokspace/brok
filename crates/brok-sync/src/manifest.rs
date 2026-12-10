//! The manifest: what a snapshot of the index is made of.
//!
//! `manifest.json` names the current snapshot, and `snapshots/<generation>.json`
//! keeps every one that was published, unchanged (ADR 0032). Both hold this
//! document. It is written by one brok and read by another, so reading is
//! tolerant (unknown fields are kept and ignored, which lets a later brok add
//! some) and strict about what it relies on: the protocol version, the
//! workspace it belongs to, every path and every checksum.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::SyncError;

/// The protocol this brok speaks. A manifest with a higher number is refused
/// (a newer brok published it); a lower one is read as long as this brok
/// knows how.
pub const PROTOCOL: u32 = 1;

/// A snapshot of the index of one workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// Version of the sync protocol this document follows.
    pub protocol: u32,
    /// The workspace it belongs to (`workspaces/<workspace>/` in the bucket).
    pub workspace: String,
    /// Position in the history of the workspace, from 1.
    pub generation: u64,
    /// The generation this one was made from, `None` for the first.
    pub parent: Option<u64>,
    /// When it was published (RFC 3339, UTC).
    pub created_at: String,
    /// The brok that published it, for diagnostics.
    pub client: String,
    /// What published it: `push`, or `restore of generation N`.
    #[serde(default = "default_origin")]
    pub origin: String,
    /// Format and embedding settings of the index.
    pub index: IndexInfo,
    /// The partitions and their files.
    pub partitions: Vec<PartitionEntry>,
    /// What each kind of resource holds. Only `index` exists today; the field is
    /// where memories or shard definitions would be described if they are ever synced.
    #[serde(default)]
    pub resources: BTreeMap<String, ResourceInfo>,
    /// How the objects are protected. Only `none` exists today; the field
    /// reserves the place of client-side encryption.
    #[serde(default)]
    pub encryption: Encryption,
    /// Fields of a newer minor revision: kept so a copy of the manifest loses nothing.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

fn default_origin() -> String {
    "push".into()
}

/// Format and embedding settings of a whole index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexInfo {
    /// Highest partition manifest version (how the stores are laid out).
    pub schema_version: u32,
    /// The embedding every partition was made with, `None` for a text-only index.
    pub embedding: Option<Embedding>,
}

/// Embedding model and output dimensions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Embedding {
    /// Model id.
    pub model: String,
    /// Vector dimensions.
    pub dims: usize,
}

/// One partition of the index (`cold`, or a `hot/<id>` submodule).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartitionEntry {
    /// `root` for the cold partition, else the id of the hot one.
    pub id: String,
    /// `cold` or `hot`.
    pub tier: String,
    /// Where its sources are, relative to the workspace (informational: nothing is read from there).
    pub path: String,
    /// `arrow` or `lancedb`.
    pub store: String,
    /// Version of its manifest (`files.json`).
    pub schema_version: u32,
    /// The embedding of its vectors.
    pub embedding: Option<Embedding>,
    /// Its files, relative to its folder, with their checksums.
    pub files: Vec<FileEntry>,
}

/// A file of a partition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Path relative to the partition folder, with `/` separators.
    pub path: String,
    /// SHA-256 of the content, lowercase hex. The object is stored under this name.
    pub sha256: String,
    /// Size in bytes.
    pub size: u64,
}

/// Files and bytes of one kind of resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceInfo {
    /// Number of files.
    pub files: u64,
    /// Their total size.
    pub bytes: u64,
}

/// Protection of the objects at rest, beyond what the storage does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Encryption {
    /// `none`.
    pub scheme: String,
}

impl Default for Encryption {
    fn default() -> Self {
        Self { scheme: "none".into() }
    }
}

impl Manifest {
    /// Reads a manifest, refusing one this brok cannot rely on.
    pub fn parse(bytes: &[u8]) -> Result<Self, SyncError> {
        let value: Value = serde_json::from_slice(bytes).map_err(|e| {
            SyncError::Integrity(format!("the manifest is not valid JSON ({e}); it was not written by brok sync"))
        })?;
        let protocol = value.get("protocol").and_then(Value::as_u64).ok_or_else(|| {
            SyncError::Integrity("the manifest has no protocol version: it was not written by brok sync".into())
        })?;
        if protocol > u64::from(PROTOCOL) {
            return Err(SyncError::Incompatible(format!(
                "the remote index uses sync protocol {protocol}, which this brok (protocol {PROTOCOL}) does not know: \
                 update brok (`brok upgrade`) and try again"
            )));
        }
        if protocol == 0 {
            return Err(SyncError::Integrity("the manifest declares sync protocol 0, which never existed".into()));
        }
        serde_json::from_value(value).map_err(|e| {
            SyncError::Integrity(format!("the manifest is malformed ({e}); it was not written by brok sync"))
        })
    }

    /// The document as stored: pretty JSON, so a person can read it in the bucket.
    pub fn to_bytes(&self) -> Vec<u8> {
        // Serializing plain data cannot fail.
        let mut bytes = serde_json::to_vec_pretty(self).expect("a manifest serializes");
        bytes.push(b'\n');
        bytes
    }

    /// Checks everything the rest of the code relies on: whose it is, how it is
    /// numbered, and that every path and checksum is well formed. Run on every
    /// manifest read from the remote and on every one about to be published.
    pub fn validate(&self, workspace: &str) -> Result<(), SyncError> {
        let bad = |why: String| SyncError::Integrity(format!("the manifest is not valid: {why}"));
        if self.protocol == 0 || self.protocol > PROTOCOL {
            return Err(bad(format!("protocol {}", self.protocol)));
        }
        if self.workspace != workspace {
            return Err(SyncError::Integrity(format!(
                "this snapshot belongs to workspace `{}`, not `{workspace}`: the bucket prefix holds another workspace's \
                 files (check sync.remote.prefix and sync.remote.workspace)",
                self.workspace
            )));
        }
        if self.generation == 0 || self.parent.is_some_and(|parent| parent >= self.generation) {
            return Err(bad(format!("generation {} with parent {:?}", self.generation, self.parent)));
        }
        if self.partitions.is_empty() {
            return Err(bad("it has no partitions".into()));
        }
        let mut ids = BTreeSet::new();
        let mut colds = 0;
        for partition in &self.partitions {
            match partition.tier.as_str() {
                "cold" if partition.id == "root" => colds += 1,
                "hot" if is_partition_id(&partition.id) && partition.id != "root" => {}
                _ => return Err(bad(format!("partition `{}` of tier `{}`", partition.id, partition.tier))),
            }
            if !ids.insert(partition.id.as_str()) {
                return Err(bad(format!("partition `{}` twice", partition.id)));
            }
            if !matches!(partition.store.as_str(), "arrow" | "lancedb") {
                return Err(bad(format!("partition `{}` has store `{}`", partition.id, partition.store)));
            }
            if partition.path.starts_with('/') || partition.path.split('/').any(|part| part == "..") {
                return Err(bad(format!("partition `{}` has the source path `{}`", partition.id, partition.path)));
            }
            let mut seen = BTreeSet::new();
            let mut has_manifest = false;
            for file in &partition.files {
                if !is_safe_relative(&file.path) {
                    return Err(bad(format!("`{}` is not a path inside a partition", file.path)));
                }
                if !is_sha256(&file.sha256) {
                    return Err(bad(format!("`{}` has no valid SHA-256", file.path)));
                }
                // Windows and macOS see these as one file.
                if !seen.insert(file.path.to_lowercase()) {
                    return Err(bad(format!("`{}` twice in partition `{}`", file.path, partition.id)));
                }
                has_manifest |= file.path == "files.json";
            }
            if !has_manifest {
                return Err(bad(format!("partition `{}` has no files.json", partition.id)));
            }
        }
        if colds != 1 {
            return Err(bad("it needs exactly one root partition".into()));
        }
        Ok(())
    }

    /// Every object the snapshot needs, with its size.
    pub fn objects(&self) -> BTreeMap<&str, u64> {
        self.partitions
            .iter()
            .flat_map(|partition| &partition.files)
            .map(|file| (file.sha256.as_str(), file.size))
            .collect()
    }

    /// Number of files and bytes the snapshot holds.
    pub fn totals(&self) -> (u64, u64) {
        totals(&self.partitions)
    }

    /// Identifies the content of the snapshot, whoever published it and
    /// whenever: what two copies of the same index have in common.
    pub fn digest(&self) -> String {
        tree_digest(&self.partitions)
    }
}

/// Files and bytes of `partitions`.
pub fn totals(partitions: &[PartitionEntry]) -> (u64, u64) {
    partitions
        .iter()
        .flat_map(|partition| &partition.files)
        .fold((0, 0), |(files, bytes), file| (files + 1, bytes + file.size))
}

/// SHA-256 over the sorted `partition`, `path`, checksum and size of every file.
pub fn tree_digest(partitions: &[PartitionEntry]) -> String {
    let mut lines: Vec<String> = partitions
        .iter()
        .flat_map(|partition| {
            partition
                .files
                .iter()
                .map(move |file| format!("{}\0{}\0{}\0{}\n", partition.id, file.path, file.sha256, file.size))
        })
        .collect();
    lines.sort();
    let mut hasher = Sha256::new();
    for line in lines {
        hasher.update(line.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Whether `id` can name a hot partition: what brok derives from a submodule path.
pub fn is_partition_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// Whether `hash` is a SHA-256 in lowercase hex.
pub fn is_sha256(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether `path` stays inside the folder it is joined to, on every platform:
/// plain names separated by `/`, no `..`, no drive, no backslash, no hidden
/// device names, and a conservative alphabet.
pub fn is_safe_relative(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part.len() <= 255
                && !part.ends_with('.')
                && !part.ends_with(' ')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'=' | b'+' | b'@' | b'~'))
                && !is_windows_device(part)
        })
}

/// `CON`, `NUL`, `COM1` and the like, which Windows cannot use as file names.
fn is_windows_device(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample() -> Manifest {
        let file =
            |path: &str, fill: char| FileEntry { path: path.into(), sha256: fill.to_string().repeat(64), size: 10 };
        Manifest {
            protocol: PROTOCOL,
            workspace: "team-index".into(),
            generation: 2,
            parent: Some(1),
            created_at: "2026-12-10T10:00:00Z".into(),
            client: "brok 0.26.0".into(),
            origin: "push".into(),
            index: IndexInfo { schema_version: 4, embedding: Some(Embedding { model: "m".into(), dims: 8 }) },
            partitions: vec![PartitionEntry {
                id: "root".into(),
                tier: "cold".into(),
                path: String::new(),
                store: "arrow".into(),
                schema_version: 4,
                embedding: Some(Embedding { model: "m".into(), dims: 8 }),
                files: vec![file("files.json", 'a'), file("CURRENT", 'b'), file("seg-00000001.arrow", 'c')],
            }],
            resources: BTreeMap::from([("index".into(), ResourceInfo { files: 3, bytes: 30 })]),
            encryption: Encryption::default(),
            extra: BTreeMap::new(),
        }
    }

    #[test]
    fn a_manifest_survives_a_round_trip_and_keeps_fields_it_does_not_know() {
        let mut value: Value = serde_json::from_slice(&sample().to_bytes()).unwrap();
        value["signature"] = Value::String("from a later revision".into());
        let parsed = Manifest::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
        parsed.validate("team-index").unwrap();
        assert_eq!(parsed.extra["signature"], "from a later revision");
        let again = Manifest::parse(&parsed.to_bytes()).unwrap();
        assert_eq!(again, parsed);
    }

    #[test]
    fn a_newer_protocol_is_refused_with_the_way_out() {
        let mut value: Value = serde_json::from_slice(&sample().to_bytes()).unwrap();
        value["protocol"] = 2.into();
        let error = Manifest::parse(&serde_json::to_vec(&value).unwrap()).unwrap_err();
        assert!(matches!(error, SyncError::Incompatible(_)), "{error}");
        assert!(error.to_string().contains("update brok"), "{error}");
    }

    #[test]
    fn a_file_that_is_not_a_manifest_is_an_integrity_error() {
        for bytes in [&b"not json"[..], b"{}", br#"{"protocol":0}"#, br#"{"protocol":1}"#] {
            let error = Manifest::parse(bytes).unwrap_err();
            assert!(matches!(error, SyncError::Integrity(_)), "{error}");
        }
    }

    #[test]
    fn it_belongs_to_one_workspace() {
        let error = sample().validate("someone-else").unwrap_err();
        assert!(error.to_string().contains("belongs to workspace `team-index`"), "{error}");
    }

    #[test]
    fn paths_that_could_leave_the_folder_are_refused() {
        for path in [
            "../x",
            "a/../x",
            "/etc/passwd",
            "a\\b",
            "C:/x",
            "a//b",
            "",
            ".",
            "a/./b",
            "nul",
            "con.txt",
            "x ",
            "x.",
            "a\0b",
            "a b",
            "é",
        ] {
            let mut manifest = sample();
            manifest.partitions[0].files[2].path = path.into();
            assert!(manifest.validate("team-index").is_err(), "{path:?} passed");
        }
        for path in ["seg-00000001.arrow", "chunks.lance/data/a-b_c.lance", "_versions/1.manifest", "files.json"] {
            assert!(is_safe_relative(path), "{path}");
        }
    }

    #[test]
    fn checksums_ids_and_generations_are_checked() {
        type Change = fn(&mut Manifest);
        let cases: [(&str, Change); 8] = [
            ("short checksum", |m| m.partitions[0].files[0].sha256 = "abc".into()),
            ("uppercase checksum", |m| m.partitions[0].files[0].sha256 = "A".repeat(64)),
            ("duplicate path", |m| m.partitions[0].files[1].path = "FILES.json".into()),
            ("no files.json", |m| m.partitions[0].files.remove(0).sha256.clear()),
            ("parent not before generation", |m| m.parent = Some(2)),
            ("generation zero", |m| m.generation = 0),
            ("bad tier", |m| m.partitions[0].tier = "warm".into()),
            ("no partitions", |m| m.partitions.clear()),
        ];
        for (name, change) in cases {
            let mut manifest = sample();
            change(&mut manifest);
            assert!(manifest.validate("team-index").is_err(), "{name} passed");
        }
    }

    #[test]
    fn the_digest_follows_the_content_not_the_order_or_the_generation() {
        let mut other = sample();
        other.generation = 9;
        other.partitions[0].files.reverse();
        assert_eq!(sample().digest(), other.digest());
        other.partitions[0].files[0].sha256 = "d".repeat(64);
        assert_ne!(sample().digest(), other.digest());
    }
}
