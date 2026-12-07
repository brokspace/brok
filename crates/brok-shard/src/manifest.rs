//! Reading `shard.json` with the fields brok knows before `brok-sdk` does.
//!
//! `permissions.secrets` names the secrets of the local store a shard asks
//! for (see `brok secret`). The manifest type of `brok-sdk` rejects unknown
//! fields, so brok takes that list out of the JSON before handing the rest to
//! the SDK. Once the SDK carries the field, this module reads it from there.
//!
//! The optional `purpose` (why a shard exists, in a few sentences) is read the
//! same way.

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
    match value.as_object_mut().and_then(|m| m.remove("purpose")) {
        None | Some(Value::Null) => {}
        Some(Value::String(text)) if !text.trim().is_empty() => {}
        Some(_) => bail!("purpose must be text that is not empty; leave it out otherwise"),
    }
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
            if let Some((a, b)) = colliding(&names) {
                bail!(
                    "permissions.secrets: `{a}` and `{b}` would both reach the shard as {}; ask for one of them",
                    secret_variable(a)
                );
            }
            names
        }
        Some(_) => bail!("permissions.secrets must be a list of secret names"),
    };
    let manifest = ShardManifest::from_json(&value.to_string())?;
    Ok((manifest, secrets))
}

/// The `purpose` of the manifest in `dir`, when it declares one.
pub fn purpose(dir: &Path) -> Option<String> {
    let json = std::fs::read_to_string(dir.join(MANIFEST_FILE)).ok()?;
    let value: Value = serde_json::from_str(json.trim_start_matches('\u{feff}')).ok()?;
    value.get("purpose")?.as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// The variable a granted secret reaches a shard in: `BROK_SECRET_` and the
/// name in capitals, with `-` and `.` as `_` (`openai.work` becomes
/// `BROK_SECRET_OPENAI_WORK`).
pub fn secret_variable(name: &str) -> String {
    let name: String =
        name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
    format!("BROK_SECRET_{name}")
}

/// Two names of `names` that [`secret_variable`] maps to the same variable,
/// if any (`a.b`, `a-b` and `A_B` all become `BROK_SECRET_A_B`).
pub fn colliding(names: &[String]) -> Option<(&str, &str)> {
    let mut seen = std::collections::BTreeMap::new();
    for name in names {
        if let Some(first) = seen.insert(secret_variable(name), name.as_str()) {
            return Some((first, name.as_str()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_that_share_a_variable_are_rejected() {
        let err = parse(&json(serde_json::json!(["work.key", "work_key"]))).unwrap_err();
        assert!(format!("{err:#}").contains("BROK_SECRET_WORK_KEY"), "{err:#}");
        assert!(parse(&json(serde_json::json!(["work.key", "work.key2"]))).is_ok());
    }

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
    fn purpose_is_optional_and_never_empty() {
        let with = |purpose: Value| {
            serde_json::json!({"name":"demo-shard","version":"0.1.0","entrypoint":"bin/demo","purpose":purpose})
                .to_string()
        };
        assert!(parse(&with("Keep licenses in order".into())).is_ok());
        assert!(parse(&with(Value::Null)).is_ok());
        assert!(parse(&with(" ".into())).is_err());
        assert!(parse(&with(1.into())).is_err());

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MANIFEST_FILE), with(" Keep licenses in order ".into())).unwrap();
        assert_eq!(purpose(dir.path()).as_deref(), Some("Keep licenses in order"));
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
