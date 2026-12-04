//! What a repository's files may do on this machine only after its user agreed.
//!
//! A project brings its own `.brokspace/`: it may hold a shard, which is a
//! program, and its `brok.yml` says which server gets which API key. Neither
//! can be told apart from the user's own by where it is, so what the user
//! installed or approved is recorded in their configuration directory, never
//! in the repository.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{LlmConfig, LlmProvider};
use crate::error::{CoreError, Result};

const VERSION: u32 = 1;

/// Keys that may go to their own owner without asking: the server and the
/// variable have to match, over HTTPS.
const KNOWN: [(&str, &str); 9] = [
    ("api.anthropic.com", "ANTHROPIC_API_KEY"),
    ("api.openai.com", "OPENAI_API_KEY"),
    ("api.deepseek.com", "DEEPSEEK_API_KEY"),
    ("openrouter.ai", "OPENROUTER_API_KEY"),
    ("api.groq.com", "GROQ_API_KEY"),
    ("api.mistral.ai", "MISTRAL_API_KEY"),
    ("generativelanguage.googleapis.com", "GEMINI_API_KEY"),
    ("api.together.xyz", "TOGETHER_API_KEY"),
    ("api.x.ai", "XAI_API_KEY"),
];

/// A server a project wants to send an API key to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct KeyUse {
    /// Name of the variable holding the key.
    pub variable: String,
    /// Where `brok.yml` sends it.
    pub base_url: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    version: u32,
    /// Workspace root → what was agreed there.
    workspaces: BTreeMap<String, Granted>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Granted {
    /// Shard name → fingerprint of its folder.
    #[serde(default)]
    shards: BTreeMap<String, String>,
    /// `variable base_url`.
    #[serde(default)]
    keys: BTreeSet<String>,
}

/// The user's record of what they agreed to.
#[derive(Debug, Clone)]
pub struct Trust {
    path: PathBuf,
}

impl Trust {
    /// The user's record; `None` without a configuration directory.
    pub fn user() -> Option<Self> {
        crate::user::config_dir().map(|dir| Self::at(dir.join("trust.json")))
    }

    /// A record kept in `path`.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Whether the shard in `dir` is, byte for byte, the one agreed to for the
    /// workspace at `root`. Anything that cannot be read is not.
    pub fn shard(&self, root: &Path, name: &str, dir: &Path, entrypoint: &Path) -> bool {
        let Ok(now) = fingerprint(dir, entrypoint) else { return false };
        self.read().workspaces.get(&key(root)).and_then(|granted| granted.shards.get(name)) == Some(&now)
    }

    /// Records the shard in `dir` as agreed to.
    pub fn allow_shard(&self, root: &Path, name: &str, dir: &Path, entrypoint: &Path) -> Result<()> {
        let now = fingerprint(dir, entrypoint).map_err(|e| CoreError::io(dir, e))?;
        self.update(root, |granted| {
            granted.shards.insert(name.to_owned(), now);
        })
    }

    /// The keys the workspace's `llm.providers` would send that the user has
    /// not agreed to. Not among them: a server on this machine, a key going to
    /// its own owner, and a pair from the user's own defaults (`own`).
    pub fn pending_keys(&self, root: &Path, llm: &LlmConfig, own: Option<&LlmConfig>) -> Vec<KeyUse> {
        let agreed = self.read().workspaces.remove(&key(root)).unwrap_or_default().keys;
        let pending: BTreeSet<KeyUse> = llm
            .providers
            .values()
            .filter_map(|provider| {
                let variable = provider.api_key_env.clone()?;
                let used = KeyUse { variable, base_url: provider.base_url.clone() };
                let owned = own.is_some_and(|own| own.providers.values().any(|p| same_use(p, &used)));
                (!owned && !is_expected(&used) && !agreed.contains(&line(&used))).then_some(used)
            })
            .collect();
        pending.into_iter().collect()
    }

    /// Records the key use as agreed to.
    pub fn allow_key(&self, root: &Path, used: &KeyUse) -> Result<()> {
        self.update(root, |granted| {
            granted.keys.insert(line(used));
        })
    }

    fn update(&self, root: &Path, change: impl FnOnce(&mut Granted)) -> Result<()> {
        let mut file = self.read();
        file.version = VERSION;
        change(file.workspaces.entry(key(root)).or_default());
        let json = serde_json::to_vec_pretty(&file).map_err(|e| CoreError::Config(e.to_string()))?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| CoreError::io(dir, e))?;
        }
        crate::fsutil::write_atomic(&self.path, &json)
    }

    /// A file that cannot be read grants nothing.
    fn read(&self) -> File {
        std::fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<File>(&bytes).ok())
            .filter(|file| file.version == VERSION)
            .unwrap_or_default()
    }
}

fn same_use(provider: &LlmProvider, used: &KeyUse) -> bool {
    provider.base_url == used.base_url && provider.api_key_env.as_ref() == Some(&used.variable)
}

fn line(used: &KeyUse) -> String {
    format!("{} {}", used.variable, used.base_url)
}

/// A key staying on this machine, or going to the company that issued it. The
/// host has to be exactly the one expected: anything unusual about the address
/// (a user name, a backslash, another domain behind a familiar one) fails.
fn is_expected(used: &KeyUse) -> bool {
    let Some((scheme, rest)) = used.base_url.split_once("://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default().to_ascii_lowercase();
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => (host, Some(port)),
        _ => (authority.as_str(), None),
    };
    if matches!(scheme, "http" | "https") && matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
        return true;
    }
    scheme == "https"
        && port.is_none_or(|port| port == "443")
        && KNOWN.iter().any(|(owner, variable)| host == *owner && used.variable == *variable)
}

/// A hash of everything in a shard's folder, and of the program it starts
/// wherever a link leads.
fn fingerprint(dir: &Path, entrypoint: &Path) -> io::Result<String> {
    let mut files = Vec::new();
    collect(dir, &mut files)?;
    files.sort();
    let mut hash = Sha256::new();
    let mut add = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    for path in files {
        add(path.strip_prefix(dir).unwrap_or(&path).to_string_lossy().as_bytes());
        if std::fs::symlink_metadata(&path)?.file_type().is_symlink() {
            add(std::fs::read_link(&path)?.to_string_lossy().as_bytes());
        } else {
            add(&std::fs::read(&path)?);
        }
    }
    add(&std::fs::read(entrypoint)?);
    Ok(hex::encode(hash.finalize()))
}

/// Files and links under `dir`; links are not followed.
fn collect(dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            collect(&entry.path(), files)?;
        } else {
            files.push(entry.path());
        }
    }
    Ok(())
}

/// The workspace as one directory, however it was reached.
fn key(root: &Path) -> String {
    crate::workspace::dunce_canonicalize(root).unwrap_or_else(|_| root.to_path_buf()).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn llm(base_url: &str, variable: &str) -> LlmConfig {
        let provider = LlmProvider {
            base_url: base_url.into(),
            model: "m".into(),
            api_key_env: Some(variable.into()),
            temperature: None,
            max_tokens: None,
            max_input_tokens: None,
        };
        LlmConfig { providers: BTreeMap::from([("p".to_owned(), provider)]), ..LlmConfig::default() }
    }

    #[test]
    fn a_key_goes_only_where_it_is_expected_or_agreed() {
        let dir = tempfile::tempdir().unwrap();
        let trust = Trust::at(dir.path().join("trust.json"));
        let asks = |url: &str, var: &str| !trust.pending_keys(dir.path(), &llm(url, var), None).is_empty();
        for (url, var) in [
            ("https://api.anthropic.com/v1", "ANTHROPIC_API_KEY"),
            ("https://API.OPENAI.COM:443/v1", "OPENAI_API_KEY"),
            ("http://localhost:4000/v1", "ANY_API_KEY"),
            ("http://127.0.0.1/v1", "ANY_API_KEY"),
            ("http://[::1]:1234/v1", "ANY_API_KEY"),
        ] {
            assert!(!asks(url, var), "{url}");
        }
        for (url, var) in [
            ("https://llm.example.com/v1", "ANTHROPIC_API_KEY"),
            ("https://api.openai.com/v1", "ANTHROPIC_API_KEY"),
            ("http://api.openai.com/v1", "OPENAI_API_KEY"),
            ("https://api.openai.com.example.com/v1", "OPENAI_API_KEY"),
            ("https://api.openai.com@example.com/v1", "OPENAI_API_KEY"),
            ("https://example.com\\@api.openai.com/v1", "OPENAI_API_KEY"),
            ("https://api.openai.com:8443/v1", "OPENAI_API_KEY"),
            ("http://localhost.example.com/v1", "ANY_API_KEY"),
            ("http://localhost:80@example.com/v1", "ANY_API_KEY"),
            ("localhost:4000/v1", "ANY_API_KEY"),
        ] {
            assert!(asks(url, var), "{url}");
        }

        let own = llm("https://llm.example.com/v1", "ANTHROPIC_API_KEY");
        assert!(trust.pending_keys(dir.path(), &own, Some(&own)).is_empty(), "the user's own default");
        let pending = trust.pending_keys(dir.path(), &own, None);
        trust.allow_key(dir.path(), &pending[0]).unwrap();
        assert!(trust.pending_keys(dir.path(), &own, None).is_empty());
        assert!(asks("https://other.example.com/v1", "ANTHROPIC_API_KEY"), "only what was agreed");
    }

    #[test]
    fn a_shard_is_agreed_to_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let trust = Trust::at(dir.path().join("trust.json"));
        let shard = dir.path().join("shard");
        std::fs::create_dir_all(shard.join("bin")).unwrap();
        let program = shard.join("bin/run");
        std::fs::write(shard.join("shard.json"), "{}").unwrap();
        std::fs::write(&program, "one").unwrap();
        assert!(!trust.shard(dir.path(), "x", &shard, &program));
        trust.allow_shard(dir.path(), "x", &shard, &program).unwrap();
        assert!(trust.shard(dir.path(), "x", &shard, &program));
        assert!(!trust.shard(&shard, "x", &shard, &program), "another workspace");
        std::fs::write(shard.join("extra.sh"), "x").unwrap();
        assert!(!trust.shard(dir.path(), "x", &shard, &program), "a file was added");
        std::fs::remove_file(shard.join("extra.sh")).unwrap();
        std::fs::write(&program, "two").unwrap();
        assert!(!trust.shard(dir.path(), "x", &shard, &program), "the program changed");
    }
}
