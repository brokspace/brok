//! MCP integrations declared in `brok.yml` (`integrations:`) and pinned in
//! `.brokspace/integrations.lock` (ADR 0047).
//!
//! `brok.yml` is the single source of truth: `brok setup agents` writes every
//! approved integration into each coding agent's MCP file. Neither file ever
//! holds a credential: an integration names environment variables (`env:NAME`)
//! or secrets of the local store (`secret:name`), and brok resolves them when
//! it starts the server, or the agent expands the variable itself.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{CoreError, Result};

/// File name of the lockfile, next to `brok.yml` in `.brokspace/`.
pub const LOCK_FILE: &str = "integrations.lock";

/// The name of brok's own MCP server in agent files: no integration may take it.
pub const RESERVED: &str = "brokspace";

/// Where an integration came from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum IntegrationSource {
    /// The vetted reference registry of the Hub.
    Registry,
    /// Added by hand with `brok integration add --url` or `--command`.
    #[default]
    Manual,
}

/// How an agent reaches the MCP server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Transport {
    /// A local program the agent starts, through `brok integration exec`.
    #[default]
    Stdio,
    /// A remote server over streamable HTTP.
    StreamableHttp,
    /// A remote server over server-sent events.
    Sse,
}

impl Transport {
    /// Whether the server is remote.
    pub fn is_remote(self) -> bool {
        self != Transport::Stdio
    }

    /// As `brok.yml` writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Transport::Stdio => "stdio",
            Transport::StreamableHttp => "streamable-http",
            Transport::Sse => "sse",
        }
    }
}

/// `integrations.<name>` entry of `brok.yml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct IntegrationEntry {
    /// `registry` (the Hub's vetted reference registry) or `manual`.
    pub source: IntegrationSource,
    /// The version of the registry entry it was added from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// `stdio`, `streamable-http` or `sse`.
    pub transport: Transport,
    /// The remote endpoint (`https://`, no credentials, query or fragment).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The program of a stdio server. Agents start it through `brok integration exec <name>`, which checks the
    /// approval and resolves `env` first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Its arguments. Never a credential: use `env`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Variables a stdio server receives: `VAR: env:NAME` (copied from your environment) or `VAR: secret:name` (from
    /// `brok secret`). Names only, never values.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// For a remote server: the variable holding the token sent as `Authorization: Bearer`, as `env:NAME`. The agent
    /// expands it; brok never writes the value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// A reference to a value kept elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueRef {
    /// An environment variable.
    Env(String),
    /// A secret of the local store.
    Secret(String),
}

impl ValueRef {
    /// Parses `env:NAME` or `secret:name`.
    pub fn parse(text: &str) -> Option<Self> {
        if let Some(name) = text.strip_prefix("env:") {
            return is_env_name(name).then(|| ValueRef::Env(name.to_owned()));
        }
        let name = text.strip_prefix("secret:")?;
        crate::secrets::valid_name(name).then(|| ValueRef::Secret(name.to_owned()))
    }
}

/// Whether `name` can name an environment variable.
pub fn is_env_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

/// Whether `name` can name an integration: 2 to 39 lower case letters, digits and single dashes (the Hub's package
/// names), not `brokspace`.
pub fn is_name(name: &str) -> bool {
    (2..=39).contains(&name.len())
        && name != RESERVED
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
}

/// Whether `url` is a plain `https://` address without credentials, port, query or fragment, as the Hub requires.
pub fn is_endpoint(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split('/').next().unwrap_or_default();
    !host.is_empty()
        && url.len() <= 300
        && !rest.contains(['?', '#', ' ', '\t', '\n'])
        && !host.contains(['@', ':'])
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

/// Whether `text` looks like it carries a credential (a known token format).
fn looks_secret(text: &str) -> bool {
    crate::memory::mask_secrets(text) != text
}

/// The problems of `integrations:`.
pub fn validate(integrations: &BTreeMap<String, IntegrationEntry>) -> Vec<String> {
    let mut errors = Vec::new();
    for (name, entry) in integrations {
        let at = format!("integrations.{name}");
        if !is_name(name) {
            errors.push(format!(
                "{at}: the name must be 2 to 39 lower case letters, digits and single dashes, not `{RESERVED}`"
            ));
        }
        match (entry.transport.is_remote(), &entry.url, &entry.command) {
            (true, Some(url), None) if is_endpoint(url) => {}
            (true, Some(_), None) => {
                errors.push(format!("{at}.url must be https:// without credentials, port, query or fragment"));
            }
            (true, _, _) => errors.push(format!("{at}: a remote integration needs `url` and no `command`")),
            (false, None, Some(command)) if !command.trim().is_empty() => {}
            (false, _, _) => errors.push(format!("{at}: a stdio integration needs `command` and no `url`")),
        }
        if entry.transport.is_remote() && (!entry.args.is_empty() || !entry.env.is_empty()) {
            errors.push(format!("{at}: `args` and `env` are for stdio integrations (a remote one uses `token`)"));
        }
        for (variable, reference) in &entry.env {
            if !is_env_name(variable) {
                errors.push(format!("{at}.env: `{variable}` is not a variable name"));
            }
            if ValueRef::parse(reference).is_none() {
                errors.push(format!(
                    "{at}.env.{variable} must be `env:NAME` or `secret:name`: brok.yml never holds a value"
                ));
            }
        }
        match entry.token.as_deref().map(ValueRef::parse) {
            None => {}
            Some(Some(ValueRef::Env(_))) if entry.transport.is_remote() => {}
            Some(_) if !entry.transport.is_remote() => {
                errors.push(format!("{at}.token is for remote integrations (a stdio one uses `env`)"));
            }
            Some(_) => errors
                .push(format!("{at}.token must be `env:NAME`: the agent expands it, and brok.yml never holds a value")),
        }
        let words = entry.args.iter().chain(&entry.url).chain(&entry.command);
        if words.into_iter().any(|word| looks_secret(word)) {
            errors.push(format!("{at}: `url`, `command` or `args` looks like it holds a credential; use `env`"));
        }
    }
    errors
}

/// What the lockfile records of one integration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Locked {
    /// `registry` or `manual`.
    pub source: IntegrationSource,
    /// The registry entry's version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// `sha256:` of the `brok.yml` entry it was written from.
    pub entry: String,
    /// `sha256:` of what a user grants (Hub ADR 0036): endpoint, auth method and server, scopes and tools.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<String>,
    /// The tools the registry entry declares (declared, not enforced).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// The OAuth scopes it asks for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
}

/// `.brokspace/integrations.lock`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lock {
    /// Format version (1).
    pub version: u32,
    /// Integration name → what was pinned.
    pub integrations: BTreeMap<String, Locked>,
}

impl Lock {
    /// Reads the lockfile in `brokspace` (an empty one when it is missing).
    pub fn load(brokspace: &Path) -> Result<Self> {
        let path = brokspace.join(LOCK_FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| CoreError::Config(format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self { version: 1, ..Self::default() }),
            Err(e) => Err(CoreError::io(&path, e)),
        }
    }

    /// Writes it, or removes the file when nothing is left.
    pub fn save(&self, brokspace: &Path) -> Result<()> {
        let path = brokspace.join(LOCK_FILE);
        if self.integrations.is_empty() {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(CoreError::io(&path, e)),
                _ => Ok(()),
            };
        }
        let lock = Self { version: 1, ..self.clone() };
        let text = serde_json::to_string_pretty(&lock).map_err(|e| CoreError::Config(e.to_string()))?;
        crate::fsutil::write_atomic(&path, format!("{text}\n").as_bytes())
    }
}

/// `sha256:<hex>` of `value` as compact JSON (maps are ordered, so it is stable).
pub fn digest(value: &impl Serialize) -> String {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// What the user approves for `name` in a workspace: its `brok.yml` entry and the capabilities the lockfile pinned.
/// A change of either asks again.
pub fn approval_digest(entry: &IntegrationEntry, locked: Option<&Locked>) -> String {
    digest(&(entry, locked.and_then(|l| l.capabilities.as_deref())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(url: &str) -> IntegrationEntry {
        IntegrationEntry { transport: Transport::StreamableHttp, url: Some(url.into()), ..Default::default() }
    }

    #[test]
    fn valid_entries_pass() {
        let mut map = BTreeMap::new();
        map.insert(
            "linear".to_owned(),
            IntegrationEntry { token: Some("env:LINEAR_TOKEN".into()), ..remote("https://mcp.linear.app/mcp") },
        );
        map.insert(
            "db".to_owned(),
            IntegrationEntry {
                command: Some("npx".into()),
                args: vec!["-y".into(), "some-server".into()],
                env: BTreeMap::from([("DB_URL".into(), "secret:db-url".into())]),
                ..Default::default()
            },
        );
        assert_eq!(validate(&map), Vec::<String>::new());
    }

    #[test]
    fn values_and_bad_shapes_are_refused() {
        let cases = [
            ("brokspace", remote("https://x.example")),
            ("a", remote("https://x.example")),
            ("ok", remote("http://x.example")),
            ("ok", remote("https://user@x.example")),
            ("ok", remote("https://x.example?key=1")),
            ("ok", IntegrationEntry { token: Some("abc".into()), ..remote("https://x.example") }),
            ("ok", IntegrationEntry { token: Some("secret:t".into()), ..remote("https://x.example") }),
            (
                "ok",
                IntegrationEntry {
                    command: Some("x".into()),
                    env: BTreeMap::from([("A".into(), "plain".into())]),
                    ..Default::default()
                },
            ),
            (
                "ok",
                IntegrationEntry {
                    command: Some("x".into()),
                    args: vec!["ghp_0123456789abcdefghijklmnopqrstuvwxyz".into()],
                    ..Default::default()
                },
            ),
            ("ok", IntegrationEntry::default()),
        ];
        for (name, entry) in cases {
            let map = BTreeMap::from([(name.to_owned(), entry.clone())]);
            assert!(!validate(&map).is_empty(), "{name} {entry:?} should be refused");
        }
    }

    #[test]
    fn lockfile_round_trips_and_disappears_when_empty() {
        let dir = tempfile::tempdir().unwrap();
        let mut lock = Lock::load(dir.path()).unwrap();
        lock.integrations.insert("x1".into(), Locked { entry: "sha256:0".into(), ..Default::default() });
        lock.save(dir.path()).unwrap();
        assert_eq!(Lock::load(dir.path()).unwrap().integrations.len(), 1);
        lock.integrations.clear();
        lock.save(dir.path()).unwrap();
        assert!(!dir.path().join(LOCK_FILE).exists());
    }

    #[test]
    fn approval_changes_with_the_entry_or_capabilities() {
        let entry = remote("https://x.example");
        let locked = Locked { capabilities: Some("sha256:a".into()), ..Default::default() };
        let changed = Locked { capabilities: Some("sha256:b".into()), ..Default::default() };
        assert_ne!(approval_digest(&entry, Some(&locked)), approval_digest(&entry, Some(&changed)));
        assert_ne!(approval_digest(&entry, None), approval_digest(&remote("https://y.example"), None));
    }
}
