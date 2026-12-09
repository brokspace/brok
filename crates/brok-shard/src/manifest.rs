//! Reading `shard.json` with the fields brok knows before `brok-sdk` does.
//!
//! `permissions.secrets` names the secrets of the local store a shard asks
//! for (see `brok secret`). The manifest type of `brok-sdk` rejects unknown
//! fields, so brok takes that list out of the JSON before handing the rest to
//! the SDK. Once the SDK carries the field, this module reads it from there.
//!
//! The optional `purpose` (why a shard exists, in a few sentences) is read the
//! same way.
//!
//! `runtime` is `"native"` (the default: the entrypoint is a program) or the
//! command that runs the entrypoint, as a list: `["python3"]`, `["node"]`,
//! `["java", "-jar"]`. The SDK knows only `"native"`, so brok takes the list
//! out as well and validates it here: see [`check_runtime`] and
//! [`crate::launch`].

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use brok_sdk::ShardManifest;
use brok_sdk::manifest::MANIFEST_FILE;
use serde_json::Value;

/// A parsed `shard.json`: the manifest with what brok reads beside it.
#[derive(Debug, Clone)]
pub struct Declared {
    /// The manifest, as `brok-sdk` knows it (`runtime` is `native` here).
    pub manifest: ShardManifest,
    /// The secrets it asks for, sorted and without duplicates.
    pub secrets: Vec<String>,
    /// The command that runs the entrypoint (`runtime` as a list), or empty
    /// when the entrypoint is a program itself.
    pub runtime: Vec<String>,
}

/// Reads `dir/shard.json`: the manifest and what brok reads beside it.
pub fn load(dir: &Path) -> Result<Declared> {
    let path = dir.join(MANIFEST_FILE);
    let json = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    parse(&json).with_context(|| format!("in {}", path.display()))
}

/// Parses a manifest: the manifest and what brok reads beside it.
pub fn parse(json: &str) -> Result<Declared> {
    let mut value: Value = serde_json::from_str(json.trim_start_matches('\u{feff}'))?;
    let runtime = take_runtime(&mut value)?;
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
    if !runtime.is_empty() && manifest.entrypoint.is_none() {
        bail!("runtime needs an `entrypoint`: it is the command that runs it");
    }
    Ok(Declared { manifest, secrets, runtime })
}

/// Most entries `runtime` may have.
const MAX_RUNTIME_ENTRIES: usize = 8;
/// Longest entry of `runtime`.
const MAX_RUNTIME_ENTRY: usize = 64;

/// Takes `runtime` out of the manifest when it is a command, and checks it.
/// `"native"` and a missing `runtime` stay for the SDK.
fn take_runtime(value: &mut Value) -> Result<Vec<String>> {
    let Some(object) = value.as_object_mut() else { return Ok(Vec::new()) };
    match object.get("runtime") {
        None => return Ok(Vec::new()),
        Some(Value::String(kind)) if kind == "native" => return Ok(Vec::new()),
        Some(Value::Array(_)) => {}
        Some(other) => bail!(
            "runtime: {other} is not `\"native\"` or the command that runs the entrypoint, as a list such as \
             [\"python3\"], [\"node\"] or [\"java\", \"-jar\"]"
        ),
    }
    let Some(Value::Array(items)) = object.remove("runtime") else { return Ok(Vec::new()) };
    let mut runtime = Vec::new();
    for item in items {
        let Value::String(entry) = item else { bail!("runtime: {item} is not text; every entry is one argument") };
        runtime.push(entry);
    }
    check_runtime(&runtime)?;
    Ok(runtime)
}

/// Checks the command of `runtime`, which brok starts with the entrypoint
/// appended and no shell. The first entry is a program name that brok looks up
/// on `PATH`; the others are arguments for it. Each entry is 1 to 64 letters,
/// digits and `.`, `_`, `+`, `-`, `=` or `,`: no path separator, space, quote
/// or shell metacharacter, so what the user reads when approving is exactly
/// what runs.
pub fn check_runtime(runtime: &[String]) -> Result<()> {
    let Some(program) = runtime.first() else {
        bail!("runtime must not be empty: leave it out, or write \"native\", for a program")
    };
    ensure!(runtime.len() <= MAX_RUNTIME_ENTRIES, "runtime has more than {MAX_RUNTIME_ENTRIES} entries");
    for (n, entry) in runtime.iter().enumerate() {
        // Quoted as it is, unless it holds anything a terminal could act on.
        let shown =
            if entry.chars().all(|c| c.is_ascii_graphic()) { format!("`{entry}`") } else { format!("{entry:?}") };
        ensure!(!entry.is_empty(), "runtime[{n}] is empty");
        ensure!(entry.len() <= MAX_RUNTIME_ENTRY, "runtime[{n}] is longer than {MAX_RUNTIME_ENTRY} characters");
        ensure!(
            !entry.contains(['/', '\\']),
            "runtime[{n}]: {shown} has a path separator; brok looks the runtime up on PATH, \
             and the entrypoint is added after it"
        );
        ensure!(
            entry.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-' | '=' | ',')),
            "runtime[{n}]: {shown} has a space or a character a shell would read; there is no shell, \
             so write each argument as its own entry"
        );
    }
    ensure!(
        !program.starts_with(['-', '.']),
        "runtime[0]: `{program}` must be the name of a program on PATH (`python3`, `node`, `java`)"
    );
    Ok(())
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
        let Declared { manifest, secrets, .. } =
            parse(&json(serde_json::json!(["openai", "github", "openai"]))).unwrap();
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
        assert!(parse(plain).unwrap().secrets.is_empty());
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

    /// A manifest with the given `runtime` and an entrypoint.
    fn with_runtime(runtime: Value) -> String {
        serde_json::json!({
            "name": "demo-shard", "version": "0.1.0", "entrypoint": "bin/demo", "runtime": runtime
        })
        .to_string()
    }

    fn runtime_of(runtime: Value) -> Vec<String> {
        parse(&with_runtime(runtime)).unwrap().runtime
    }

    #[test]
    fn a_manifest_without_a_runtime_list_is_native_as_before() {
        assert!(
            parse(r#"{"name":"demo-shard","version":"0.1.0","entrypoint":"bin/demo"}"#).unwrap().runtime.is_empty()
        );
        assert!(runtime_of("native".into()).is_empty());
        let (native, listed) = (parse(&with_runtime("native".into())).unwrap(), parse(&with_runtime(["node"].into())));
        // The SDK manifest is the same either way, so nothing else reads `runtime`.
        assert_eq!(native.manifest, listed.unwrap().manifest);
    }

    #[test]
    fn a_runtime_is_a_command_that_runs_the_entrypoint() {
        assert_eq!(runtime_of(["python3"].into()), ["python3"]);
        assert_eq!(runtime_of(["java", "-jar"].into()), ["java", "-jar"]);
        assert_eq!(
            runtime_of(["node", "--no-warnings", "--stack-size=2000"].into()),
            ["node", "--no-warnings", "--stack-size=2000"]
        );
        assert_eq!(runtime_of(["python3.12", "-X", "utf8"].into()), ["python3.12", "-X", "utf8"]);
    }

    #[test]
    fn a_runtime_that_is_not_a_plain_command_is_refused() {
        let refused = |runtime: Value| format!("{:#}", parse(&with_runtime(runtime)).unwrap_err());
        // Not a command at all.
        for other in [Value::Null, "python3".into(), "".into(), 3.into(), serde_json::json!({"windows": ["python"]})] {
            assert!(refused(other.clone()).contains("\"native\""), "{other}");
        }
        assert!(refused(serde_json::json!([])).contains("must not be empty"));
        assert!(refused(serde_json::json!([1])).contains("not text"));
        assert!(refused(serde_json::json!(["node", null])).contains("not text"));
        // Empty entries.
        assert!(refused(["node", ""].into()).contains("runtime[1] is empty"));
        assert!(refused([""].into()).contains("runtime[0] is empty"));
        // A path, which is not looked up on PATH: any separator, on every system.
        for path in
            ["/usr/bin/python3", "./python3", "bin/node", "..\\python", "C:\\Python\\python.exe", "C:/Python/python"]
        {
            let why = refused([path].into());
            assert!(why.contains("path separator"), "{path}: {why}");
        }
        assert!(refused(["node", "--require=./x"].into()).contains("path separator"));
        // A shell line or anything a shell would read.
        for text in [
            "sh -c x",
            "node;rm",
            "node&&x",
            "a|b",
            "$(id)",
            "`id`",
            "$HOME",
            "node>out",
            "node<in",
            "\"node\"",
            "'node'",
            "node*",
            "no?de",
            "~",
            "a\nb",
            "a\u{1b}[1A",
            "a\tb",
            "!x",
            "#x",
            "%PATH%",
            "^x",
            "{a}",
            "(a)",
            "[a]",
            "nödé",
            "a\u{202e}b",
            "a:b",
            "a@b",
            "a\0b",
        ] {
            let why = refused([text].into());
            assert!(why.contains("a shell would read"), "{text:?}: {why}");
            assert!(
                !why.chars().any(|c| c.is_control() && c != ' '),
                "the message repeats a control character: {why:?}"
            );
            let args = refused(["node", text].into());
            assert!(args.contains("runtime[1]"), "{text:?}: {args}");
        }
        // The program cannot pass for an option or a folder.
        for program in ["-jar", "--version", ".", "..", ".hidden"] {
            assert!(refused([program].into()).contains("name of a program"), "{program}");
        }
        // Bounded.
        assert!(refused(["x".repeat(65)].into()).contains("longer than 64"));
        assert!(refused(vec!["node"; 9].into()).contains("more than 8"));
        assert_eq!(runtime_of(vec!["node"; 8].into()).len(), 8);
        // It runs the entrypoint, so there must be one.
        let skills = r#"{"name":"demo-shard","version":"0.1.0","skills":["skills"],"runtime":["node"]}"#;
        assert!(format!("{:#}", parse(skills).unwrap_err()).contains("needs an `entrypoint`"));
    }
}
