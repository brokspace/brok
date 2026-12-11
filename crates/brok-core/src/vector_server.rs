//! The vector server a workspace may search with (ADR 0026).
//!
//! `index.store: qdrant` in `brok.yml` only asks for a server; it never says
//! which one. The server and the name of the variable that holds its key are the
//! user's own, per workspace and per machine, in their configuration directory
//! next to `trust.json`. A repository therefore cannot choose where vectors go or
//! which of the user's variables is sent there as a key.
//!
//! Only references are kept: the name of the variable, never its value.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};

const VERSION: u32 = 1;
/// File of the user configuration directory holding the connections.
pub const FILE: &str = "vector-servers.json";
/// Collection name prefix when `--prefix` is not given.
pub const DEFAULT_PREFIX: &str = "brok";

/// What a workspace on this machine uses as its vector server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    /// Base address (`https://host:6333`), checked by [`parse_url`].
    pub url: String,
    /// Name of the environment variable holding the API key, never the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// Collection of this workspace on this machine: the prefix and 32 random
    /// hexadecimal digits. It names no project, path, user or branch.
    pub collection: String,
    /// Random and kept here only. Ids and partition tags sent to the server are
    /// derived from it, so nobody holding the server can test a guess against them.
    pub point_key: String,
    /// The workspace id this connection was made for: another project later put
    /// at the same path does not inherit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    version: u32,
    /// Workspace root, as one directory, to its connection.
    workspaces: BTreeMap<String, Connection>,
}

/// The user's connections to vector servers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VectorServers {
    path: PathBuf,
}

impl VectorServers {
    /// The user's record; `None` without a configuration directory.
    pub fn user() -> Option<Self> {
        crate::user::config_dir().map(|dir| Self::at(dir.join(FILE)))
    }

    /// A record kept in `path`.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The connection of the workspace at `root`, if it has one that was made for
    /// this workspace (`id` is the workspace's own id, when it has one).
    pub fn get(&self, root: &Path, id: Option<&str>) -> Option<Connection> {
        let connection = self.read().workspaces.remove(&crate::trust::key(root))?;
        match (&connection.workspace_id, id) {
            (Some(bound), Some(id)) if bound != id => None,
            (Some(_), None) => None,
            _ => Some(connection),
        }
    }

    /// Connects the workspace at `root` to the server at `url`, replacing any
    /// connection it had. `api_key_env` is a variable's name. Nothing is sent to
    /// the server.
    pub fn connect(
        &self,
        root: &Path,
        id: Option<&str>,
        url: &str,
        api_key_env: Option<&str>,
        prefix: Option<&str>,
    ) -> Result<Connection> {
        let url = parse_url(url)?;
        if let Some(name) = api_key_env {
            check_variable_name(name)?;
        }
        let prefix = check_prefix(prefix.unwrap_or(DEFAULT_PREFIX))?;
        let connection = Connection {
            url,
            api_key_env: api_key_env.map(str::to_owned),
            collection: format!("{prefix}_{}", random_hex(16)),
            point_key: random_hex(32),
            workspace_id: id.map(str::to_owned),
        };
        let mut file = self.read();
        file.version = VERSION;
        file.workspaces.insert(crate::trust::key(root), connection.clone());
        self.write(&file)?;
        Ok(connection)
    }

    /// Forgets the connection of the workspace at `root`. What the server holds
    /// is not touched. Says what was connected, if anything.
    pub fn disconnect(&self, root: &Path) -> Result<Option<Connection>> {
        let mut file = self.read();
        let removed = file.workspaces.remove(&crate::trust::key(root));
        if removed.is_some() {
            file.version = VERSION;
            self.write(&file)?;
        }
        Ok(removed)
    }

    fn write(&self, file: &File) -> Result<()> {
        let json = serde_json::to_vec_pretty(file).map_err(|e| CoreError::Config(e.to_string()))?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| CoreError::io(dir, e))?;
        }
        crate::fsutil::write_atomic(&self.path, &json)
    }

    /// A file that cannot be read connects nothing.
    fn read(&self) -> File {
        std::fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<File>(&bytes).ok())
            .filter(|file| file.version == VERSION)
            .unwrap_or_default()
    }
}

/// Whether `host` is this machine: `localhost` or a loopback address.
pub fn is_loopback(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Checks a server address and returns it as brok will use it: `https` for
/// every host but this machine (where `http` is fine), no user name or password,
/// no query or fragment, no trailing slash. A private certificate authority is
/// not a reason to skip checking: there is no option for that.
pub fn parse_url(text: &str) -> Result<String> {
    // The text is never repeated: an address may carry a key.
    let bad = |why: &str| CoreError::Config(format!("the vector server address {why}"));
    let url = url::Url::parse(text.trim()).map_err(|_| bad("is not an address (expected https://host:6333)"))?;
    let host = url.host_str().filter(|host| !host.is_empty()).ok_or_else(|| bad("has no host"))?;
    match url.scheme() {
        "https" => {}
        "http" if is_loopback(host) => {}
        "http" => return Err(bad("uses plain http to another machine; use https (http is only for localhost)")),
        _ => return Err(bad("must start with https://")),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("holds a user name or password; keep the key in a variable and give its name"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(bad("must not have a query or a fragment"));
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// Checks that `name` is the name of an environment variable and not a key that
/// was typed where its name goes.
pub fn check_variable_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name.len() <= 128
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if valid {
        return Ok(());
    }
    // The text may be a key: never repeat it.
    Err(CoreError::Config(
        "the API key must be given as the NAME of an environment variable (letters, digits and `_`, for example \
         BROK_QDRANT_API_KEY), never as the key itself"
            .into(),
    ))
}

fn check_prefix(prefix: &str) -> Result<&str> {
    let valid = !prefix.is_empty()
        && prefix.len() <= 32
        && prefix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if valid {
        Ok(prefix)
    } else {
        Err(CoreError::Config("the collection prefix may hold letters, digits, `-` and `_` (at most 32)".into()))
    }
}

fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).expect("the OS random number generator is unavailable");
    hex::encode(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_machine_may_use_plain_http() {
        assert_eq!(parse_url("http://localhost:6333/").unwrap(), "http://localhost:6333");
        assert_eq!(parse_url("http://127.0.0.1:6333").unwrap(), "http://127.0.0.1:6333");
        assert_eq!(parse_url("http://[::1]:6333").unwrap(), "http://[::1]:6333");
        assert_eq!(parse_url("https://qdrant.example.com").unwrap(), "https://qdrant.example.com");
        let remote = parse_url("http://qdrant.example.com:6333").unwrap_err().to_string();
        assert!(remote.contains("use https"), "{remote}");
        assert!(parse_url("http://10.0.0.5:6333").is_err());
        assert!(parse_url("ftp://localhost").is_err());
        assert!(parse_url("not an address").is_err());
    }

    #[test]
    fn an_address_cannot_carry_a_key_or_more() {
        for bad in [
            "https://user:secret@host",
            "https://user@host",
            "https://host/?api-key=abc",
            "https://host/#frag",
            "https://",
        ] {
            let message = parse_url(bad).unwrap_err().to_string();
            assert!(!message.contains("secret") && !message.contains("abc"), "{message}");
        }
    }

    #[test]
    fn a_key_typed_for_its_name_is_refused_without_being_repeated() {
        assert!(check_variable_name("BROK_QDRANT_API_KEY").is_ok());
        for key in ["sk-live-1234567890", "abc def", "has.dot", "", "9LIVES"] {
            let message = check_variable_name(key).unwrap_err().to_string();
            assert!(message.contains("NAME of an environment variable"), "{message}");
            assert!(key.is_empty() || !message.contains(key), "{message}");
        }
    }

    #[test]
    fn a_connection_is_per_workspace_and_holds_no_key() {
        let dir = tempfile::tempdir().unwrap();
        let servers = VectorServers::at(dir.path().join(FILE));
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();

        let connection =
            servers.connect(&one, Some("workspace1"), "https://q.example.com/", Some("MY_KEY"), None).unwrap();
        assert_eq!(connection.url, "https://q.example.com");
        assert!(connection.collection.starts_with("brok_") && connection.collection.len() == 5 + 32);
        assert_eq!(connection.point_key.len(), 64);
        assert_eq!(servers.get(&one, Some("workspace1")), Some(connection.clone()));
        assert_eq!(servers.get(&two, Some("workspace1")), None, "another folder is not connected");
        assert_eq!(servers.get(&one, Some("other")), None, "another project at this path does not inherit it");

        let text = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert!(text.contains("MY_KEY") && !text.contains("secret"), "{text}");

        let again = servers.connect(&one, Some("workspace1"), "https://q.example.com", None, Some("team")).unwrap();
        assert!(again.collection.starts_with("team_") && again.collection != connection.collection);
        assert_eq!(servers.disconnect(&one).unwrap(), Some(again));
        assert_eq!(servers.disconnect(&one).unwrap(), None);
        assert_eq!(servers.get(&one, Some("workspace1")), None);
    }
}
