//! Reading `shard.json` with the fields brok knows before `brok-sdk` does.
//!
//! `permissions.secrets` names the secrets of the local store a shard asks
//! for (see `brok secret`). The manifest type of `brok-sdk` rejects unknown
//! fields, so brok takes that list out of the JSON before handing the rest to
//! the SDK. Once the SDK carries the field, this module reads it from there.

use std::path::Path;

use anyhow::{Context, Result, bail};
use brok_sdk::ShardManifest;
use brok_sdk::manifest::MANIFEST_FILE;
use serde_json::Value;

/// Reads `dir/shard.json`: the manifest and the secrets it asks for.
pub fn load(dir: &Path) -> Result<(ShardManifest, Vec<String>)> {
    let path = dir.join(MANIFEST_FILE);
    let json = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    parse(&json).with_context(|| format!("in {}", path.display()))
}

/// Parses a manifest: the manifest and the secrets it asks for, sorted and
/// without duplicates.
pub fn parse(json: &str) -> Result<(ShardManifest, Vec<String>)> {
    let mut value: Value = serde_json::from_str(json.trim_start_matches('\u{feff}'))?;
    let secrets = match value.get_mut("permissions").and_then(Value::as_object_mut).and_then(|p| p.remove("secrets")) {
        None => Vec::new(),
        Some(Value::Array(items)) => {
            let mut names = Vec::new();
            for item in items {
                let Some(name) = item.as_str().filter(|name| brok_core::secrets::valid_name(name)) else {
                    bail!(
                        "permissions.secrets: {item} is not a secret name (1 to 128 letters, digits, `_`, `-` or `.`)"
                    );
                };
                names.push(name.to_owned());
            }
            names.sort();
            names.dedup();
            names
        }
        Some(_) => bail!("permissions.secrets must be a list of secret names"),
    };
    let manifest = ShardManifest::from_json(&value.to_string())?;
    Ok((manifest, secrets))
}

/// The variable a granted secret reaches a shard in: `BROK_SECRET_` and the
/// name in capitals, with `-` and `.` as `_` (`openai.work` becomes
/// `BROK_SECRET_OPENAI_WORK`).
pub fn secret_variable(name: &str) -> String {
    let name: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
    format!("BROK_SECRET_{name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(secrets: Value) -> String {
        serde_json::json!({
            "name": "demo-shard",
            "version": "0.1.0",
            "entrypoint": "bin/demo",
            "permissions": { "network": true, "secrets": secrets },
        })
        .to_string()
    }

    #[test]
    fn secrets_are_read_beside_the_sdk_manifest() {
        let (manifest, secrets) = parse(&json(serde_json::json!(["openai", "github", "openai"]))).unwrap();
        assert_eq!(manifest.name, "demo-shard");
        assert!(manifest.permissions.network);
        assert_eq!(secrets, ["github", "openai"]);
    }

    #[test]
    fn a_manifest_without_secrets_asks_for_none() {
        let plain = r#"{"name":"demo-shard","version":"0.1.0","entrypoint":"bin/demo"}"#;
        assert!(parse(plain).unwrap().1.is_empty());
    }

    #[test]
    fn bad_secret_names_are_rejected() {
        assert!(parse(&json(serde_json::json!(["has space"]))).is_err());
        assert!(parse(&json(serde_json::json!([1]))).is_err());
        assert!(parse(&json(serde_json::json!("openai"))).is_err());
    }

    #[test]
    fn variables_are_shell_safe() {
        assert_eq!(secret_variable("openai"), "BROK_SECRET_OPENAI");
        assert_eq!(secret_variable("openai.work-2"), "BROK_SECRET_OPENAI_WORK_2");
    }
}
