//! shard.json and Cargo.toml must agree, or `brok shard install` refuses the shard.

#[test]
fn the_manifest_is_valid_and_names_this_crate() {
    let json = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/shard.json")).unwrap();
    let manifest = brok_sdk::ShardManifest::from_json(&json).expect("shard.json is valid");
    assert_eq!(manifest.name, env!("CARGO_PKG_NAME"));
    assert_eq!(manifest.version.to_string(), env!("CARGO_PKG_VERSION"));
    assert!(!manifest.subscribes_to.is_empty(), "a shard that subscribes to nothing never runs");
}
