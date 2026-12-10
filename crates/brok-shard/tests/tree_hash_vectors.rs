//! Runs `vectors/tree-hash-v1.json` against the Rust implementation: in memory for every vector, and on a real
//! directory for those marked `on_disk`. The Node script `vectors/verify.mjs` runs the same file with an independent
//! implementation.

use std::collections::BTreeMap;

use brok_shard::treehash::{Entry, Kind, Limits, hash_dir, hash_entries};
use serde::Deserialize;

#[derive(Deserialize)]
struct File {
    format: String,
    vectors: Vec<Vector>,
}

#[derive(Deserialize)]
struct Vector {
    name: String,
    entries: Vec<RawEntry>,
    #[serde(default)]
    limits: BTreeMap<String, u64>,
    #[serde(default = "yes")]
    on_disk: bool,
    expect: Option<Expect>,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct RawEntry {
    path: Option<String>,
    path_hex: Option<String>,
    kind: Option<String>,
    content: Option<String>,
    content_hex: Option<String>,
    content_repeat: Option<Repeat>,
}

#[derive(Deserialize)]
struct Repeat {
    byte_hex: String,
    count: usize,
}

#[derive(Deserialize)]
struct Expect {
    digest: Option<String>,
    error: Option<String>,
}

impl RawEntry {
    fn path(&self) -> Vec<u8> {
        match (&self.path, &self.path_hex) {
            (Some(path), None) => path.as_bytes().to_vec(),
            (None, Some(hex)) => hex::decode(hex).unwrap(),
            _ => panic!("an entry needs `path` or `path_hex`"),
        }
    }

    fn kind(&self) -> Kind {
        match self.kind.as_deref().unwrap_or("file") {
            "file" => Kind::File,
            "dir" => Kind::Dir,
            "symlink" => Kind::Symlink,
            "other" => Kind::Other,
            other => panic!("unknown kind {other}"),
        }
    }

    fn content(&self) -> Vec<u8> {
        if let Some(text) = &self.content {
            text.as_bytes().to_vec()
        } else if let Some(hex) = &self.content_hex {
            hex::decode(hex).unwrap()
        } else if let Some(repeat) = &self.content_repeat {
            hex::decode(&repeat.byte_hex).unwrap().repeat(repeat.count)
        } else {
            Vec::new()
        }
    }
}

fn limits(vector: &Vector) -> Limits {
    let mut limits = Limits::default();
    for (key, value) in &vector.limits {
        match key.as_str() {
            "max_files" => limits.max_files = *value as usize,
            "max_file_bytes" => limits.max_file_bytes = *value,
            "max_total_bytes" => limits.max_total_bytes = *value,
            "max_depth" => limits.max_depth = *value as usize,
            "max_path_bytes" => limits.max_path_bytes = *value as usize,
            other => panic!("unknown limit {other}"),
        }
    }
    limits
}

fn load() -> File {
    let text =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors/tree-hash-v1.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn every_vector_gives_the_expected_digest_or_error_in_memory() {
    let file = load();
    assert_eq!(file.format, "tree-v1");
    let results = file
        .vectors
        .iter()
        .map(|vector| {
            let entries = vector
                .entries
                .iter()
                .map(|e| Entry { path: e.path(), kind: e.kind(), content: e.content() })
                .collect::<Vec<_>>();
            hash_entries(entries, &limits(vector))
        })
        .collect::<Vec<_>>();
    // Used once to write the expectations of new vectors (see AGENTS.md).
    if let Ok(path) = std::env::var("BROK_TREE_VECTORS_DIGESTS") {
        let computed: BTreeMap<_, _> = file
            .vectors
            .iter()
            .zip(&results)
            .filter_map(|(v, r)| r.as_ref().ok().map(|d| (v.name.clone(), d.to_string())))
            .collect();
        std::fs::write(path, serde_json::to_string_pretty(&computed).unwrap()).unwrap();
    }
    for (vector, result) in file.vectors.iter().zip(results) {
        let expect = vector.expect.as_ref().unwrap_or_else(|| panic!("{} has no expectation", vector.name));
        match (&expect.digest, &expect.error, result) {
            (Some(digest), None, Ok(actual)) => assert_eq!(&actual.to_string(), digest, "{}", vector.name),
            (None, Some(code), Err(error)) => assert_eq!(error.code(), code, "{}: {error}", vector.name),
            (_, _, other) => panic!("{}: unexpected result {other:?}", vector.name),
        }
    }
}

#[test]
fn vectors_marked_on_disk_agree_on_a_real_directory() {
    let file = load();
    let mut ran = 0;
    for vector in file.vectors.iter().filter(|v| v.on_disk) {
        let tmp = tempfile::tempdir().unwrap();
        for entry in &vector.entries {
            let path = tmp.path().join(String::from_utf8(entry.path()).unwrap());
            match entry.kind() {
                Kind::Dir => std::fs::create_dir_all(&path).unwrap(),
                Kind::File => {
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(&path, entry.content()).unwrap();
                }
                other => panic!("{}: {other:?} cannot be on disk", vector.name),
            }
        }
        let expect = vector.expect.as_ref().unwrap();
        let result = hash_dir(tmp.path(), &limits(vector));
        match (&expect.digest, &expect.error, result) {
            (Some(digest), None, Ok(actual)) => assert_eq!(&actual.to_string(), digest, "{}", vector.name),
            (None, Some(code), Err(error)) => assert_eq!(error.code(), code, "{}: {error}", vector.name),
            (_, _, other) => panic!("{}: unexpected result {other:?}", vector.name),
        }
        ran += 1;
    }
    assert!(ran > 10, "only {ran} vectors ran on disk");
}
