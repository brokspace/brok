//! Files that hold credentials never enter the index.

use brok_core::config::StoreBackend;
use brok_core::init::{InitOptions, init_workspace};
use brok_index::{Access, Index, SearchQuery};

const SECRET_FILES: [&str; 8] = [
    ".env",
    "api/.env.production",
    "id_rsa",
    "certs/server.KEY",
    "certs/ca.pem",
    ".npmrc",
    ".netrc",
    "config/secrets.yml",
];

#[tokio::test]
async fn credential_files_are_not_indexed_even_when_included() {
    let dir = tempfile::tempdir().unwrap();
    let mut ws = init_workspace(dir.path(), InitOptions::default()).unwrap().workspace;
    let mut config = ws.config().clone();
    config.index.store = StoreBackend::Arrow;
    config.embeddings.enabled = false;
    config.memory.global = false;
    config.index.include = vec!["**/*".into(), "**/.env".into()];
    ws.save_config(config).unwrap();
    for file in SECRET_FILES.iter().chain([&".env.example", &"src/env.rs", &"docs/keys.md"]) {
        let path = ws.root().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "zebra = \"hunter2\"\n").unwrap();
    }
    let mut index = Index::open(&ws, None, Access::ReadWrite).await.unwrap();
    index.index_all(false, &|_| {}).await.unwrap();
    let results = index.search(&SearchQuery { text: "zebra hunter2".into(), limit: 50, focus: None }).await.unwrap();
    let mut found: Vec<_> = results.hits.iter().filter(|h| h.kind != "memory").map(|h| h.path.clone()).collect();
    found.sort();
    found.dedup();
    assert_eq!(found, [".env.example", "docs/keys.md", "src/env.rs"]);
}
