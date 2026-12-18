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
    /// Name of the variable holding the key, or `secret <name>` for a secret
    /// of the local store (`api_key_secret`).
    pub variable: String,
    /// Where `brok.yml` sends it.
    pub base_url: String,
}

/// How [`KeyUse::variable`] names a secret of the local store.
pub const SECRET_PREFIX: &str = "secret ";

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
    /// `base_url` of model servers that get questions and what brok read.
    #[serde(default)]
    servers: BTreeSet<String>,
    /// Folders outside the project, and local git repositories, brok may read.
    #[serde(default)]
    folders: BTreeSet<String>,
    /// What the pre-indexation review may do (see [`Trust::review`]): the
    /// settings the user agreed to.
    #[serde(default)]
    reviews: BTreeSet<String>,
    /// Program (a shard name, `brok-agent` among them) → names of the
    /// secrets of the local store it may receive.
    #[serde(default)]
    secrets: BTreeMap<String, BTreeSet<String>>,
    /// MCP integration name → [`crate::integrations::approval_digest`] of what was approved.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    integrations: BTreeMap<String, String>,
}

/// A secret of the local store that a program may receive in one workspace.
///
/// A grant is consent, not protection: brok hands the value only to the
/// programs the user agreed to, but a shard that can read files could still
/// read the store itself until the OS enforces the sandbox (brok#6).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SecretGrant {
    /// Who receives it: a shard name, `brok-agent` among them.
    pub program: String,
    /// The secret's name.
    pub secret: String,
}

/// The user's record of what they agreed to.
#[derive(Debug, Clone, PartialEq, Eq)]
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
            .flat_map(|provider| {
                let secret = provider.api_key_secret.as_ref().map(|name| format!("{SECRET_PREFIX}{name}"));
                provider
                    .api_key_env
                    .iter()
                    .cloned()
                    .chain(secret)
                    .map(|variable| KeyUse { variable, base_url: provider.base_url.clone() })
            })
            .filter(|used| {
                let owned = own.is_some_and(|own| own.providers.values().any(|p| same_use(p, used)));
                !owned && !is_expected(used) && !agreed.contains(&line(used))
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

    /// The model servers of the workspace's `llm.providers` the user has not
    /// agreed to send anything to. An agent CLI counts as one, named by the
    /// command line brok would start ([`LlmProvider::endpoint`]): a
    /// repository cannot make brok run a program the user did not approve. Not among them: a server on this machine,
    /// a company that issues keys, a server of the user's own defaults (`own`)
    /// and one already getting a key the user agreed to.
    pub fn pending_servers(&self, root: &Path, llm: &LlmConfig, own: Option<&LlmConfig>) -> Vec<String> {
        let agreed = self.read().workspaces.remove(&key(root)).unwrap_or_default();
        let pending: BTreeSet<String> = llm
            .providers
            .values()
            .map(LlmProvider::endpoint)
            .filter(|url| {
                !(is_expected_server(url)
                    || own.is_some_and(|own| own.providers.values().any(|p| p.endpoint() == *url))
                    || agreed.servers.contains(url)
                    || agreed.keys.iter().any(|line| line.split_once(' ').is_some_and(|(_, to)| to == url)))
            })
            .collect();
        pending.into_iter().collect()
    }

    /// Records the server as agreed to.
    pub fn allow_server(&self, root: &Path, base_url: &str) -> Result<()> {
        self.update(root, |granted| {
            granted.servers.insert(base_url.to_owned());
        })
    }

    /// Whether the user agreed that the workspace at `root` has its changed
    /// files reviewed by a model (`shards.brok-agent.settings.review`) with
    /// these settings, written as [`review_scope`] writes them.
    pub fn review(&self, root: &Path, scope: &str) -> bool {
        self.read().workspaces.get(&key(root)).is_some_and(|granted| granted.reviews.contains(scope))
    }

    /// Records the review settings `scope` as agreed to.
    pub fn allow_review(&self, root: &Path, scope: &str) -> Result<()> {
        self.update(root, |granted| {
            granted.reviews.insert(scope.to_owned());
        })
    }

    /// Whether the user approved the MCP integration `name` of the workspace at `root` as it is now (`digest`, from
    /// [`crate::integrations::approval_digest`]).
    pub fn integration(&self, root: &Path, name: &str, digest: &str) -> bool {
        self.read().workspaces.get(&key(root)).and_then(|granted| granted.integrations.get(name)).map(String::as_str)
            == Some(digest)
    }

    /// Records the MCP integration `name`, as `digest` describes it, as approved.
    pub fn allow_integration(&self, root: &Path, name: &str, digest: &str) -> Result<()> {
        self.update(root, |granted| {
            granted.integrations.insert(name.to_owned(), digest.to_owned());
        })
    }

    /// Forgets the approval of the MCP integration `name`.
    pub fn forget_integration(&self, root: &Path, name: &str) -> Result<()> {
        self.update(root, |granted| {
            granted.integrations.remove(name);
        })
    }

    /// Whether the user agreed that the workspace at `root` reads `source`.
    pub fn folder(&self, root: &Path, source: &str) -> bool {
        self.read().workspaces.get(&key(root)).is_some_and(|granted| granted.folders.contains(source))
    }

    /// Whether the user agreed to anything for the workspace at `root` whose
    /// name starts with `prefix`.
    pub fn folder_starting(&self, root: &Path, prefix: &str) -> bool {
        self.read()
            .workspaces
            .get(&key(root))
            .is_some_and(|granted| granted.folders.iter().any(|f| f.starts_with(prefix)))
    }

    /// Records `source` as agreed to be read.
    pub fn allow_folder(&self, root: &Path, source: &str) -> Result<()> {
        self.update(root, |granted| {
            granted.folders.insert(source.to_owned());
        })
    }

    /// Whether `program` may receive the secret `secret` in the workspace at
    /// `root`.
    pub fn secret(&self, root: &Path, program: &str, secret: &str) -> bool {
        self.read()
            .workspaces
            .get(&key(root))
            .and_then(|granted| granted.secrets.get(program))
            .is_some_and(|names| names.contains(secret))
    }

    /// Records that `program` may receive `secret` in the workspace at `root`.
    pub fn allow_secret(&self, root: &Path, program: &str, secret: &str) -> Result<()> {
        self.update(root, |granted| {
            granted.secrets.entry(program.to_owned()).or_default().insert(secret.to_owned());
        })
    }

    /// Takes back what `program` may receive: `secret` only, or every secret
    /// with `None`. Says how many grants were removed.
    pub fn revoke_secret(&self, root: &Path, program: &str, secret: Option<&str>) -> Result<usize> {
        let mut removed = 0;
        self.update(root, |granted| {
            if let Some(names) = granted.secrets.get_mut(program) {
                let before = names.len();
                match secret {
                    Some(secret) => {
                        names.remove(secret);
                    }
                    None => names.clear(),
                }
                removed = before - names.len();
                if names.is_empty() {
                    granted.secrets.remove(program);
                }
            }
        })?;
        Ok(removed)
    }

    /// Every secret grant of the workspace at `root`, sorted by program.
    pub fn secret_grants(&self, root: &Path) -> Vec<SecretGrant> {
        let granted = self.read().workspaces.remove(&key(root)).unwrap_or_default();
        granted
            .secrets
            .into_iter()
            .flat_map(|(program, names)| {
                names.into_iter().map(move |secret| SecretGrant { program: program.clone(), secret })
            })
            .collect()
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
    provider.base_url == used.base_url
        && (provider.api_key_env.as_ref() == Some(&used.variable)
            || provider.api_key_secret.as_ref().is_some_and(|name| used.variable == format!("{SECRET_PREFIX}{name}")))
}

fn line(used: &KeyUse) -> String {
    format!("{} {}", used.variable, used.base_url)
}

/// Scheme, host and port of an address, read strictly: anything unusual about
/// it (a user name, a backslash) ends up in the host and matches nothing.
fn address(url: &str) -> Option<(&str, String, Option<String>)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default().to_ascii_lowercase();
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (host.to_owned(), Some(port.to_owned()))
        }
        _ => (authority, None),
    };
    Some((scheme, host, port))
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// A key staying on this machine, or going to the company that issued it. The
/// host has to be exactly the one expected.
pub fn is_expected(used: &KeyUse) -> bool {
    let Some((scheme, host, port)) = address(&used.base_url) else { return false };
    if matches!(scheme, "http" | "https") && is_loopback(&host) {
        return true;
    }
    scheme == "https"
        && port.is_none_or(|port| port == "443")
        && KNOWN.iter().any(|(owner, variable)| host == *owner && used.variable == *variable)
}

/// A server on this machine, or one of a company that issues keys.
fn is_expected_server(base_url: &str) -> bool {
    KNOWN
        .iter()
        .any(|(_, variable)| is_expected(&KeyUse { variable: (*variable).to_owned(), base_url: base_url.to_owned() }))
}

/// Whether a git URL names a repository on another machine. Anything else
/// (a path, `file://`, this machine over ssh, a remote helper) reads this one.
pub fn is_remote_git(url: &str) -> bool {
    if url.starts_with('-') || url.contains("::") {
        return false;
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        let authority = rest.split('/').next().unwrap_or_default();
        let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
        let host = match host.rsplit_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            _ => host,
        };
        return matches!(scheme, "https" | "http" | "ssh" | "git")
            && !host.is_empty()
            && !is_loopback(&host.to_ascii_lowercase());
    }
    // `[user@]host:path`; a single letter is a Windows drive.
    let Some((authority, _)) = url.split_once(':') else { return false };
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    host.len() > 1 && !authority.contains(['/', '\\']) && !is_loopback(&host.to_ascii_lowercase())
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

/// The pre-indexation review that `settings` (those of brok-agent in `brok.yml`)
/// turn on, as the text the user's approval is recorded under: every setting of
/// it, since each decides what leaves the machine (the files that match, how
/// much of each, and which model gets them). `None` when it is off.
pub fn review_scope(settings: &serde_json::Value) -> Option<String> {
    let review = settings.get("review")?;
    (review.get("enabled")?.as_bool()? && review.is_object()).then(|| review.to_string())
}

/// The workspace as one directory, however it was reached.
pub(crate) fn key(root: &Path) -> String {
    crate::workspace::dunce_canonicalize(root).unwrap_or_else(|_| root.to_path_buf()).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn secret_grants_are_per_workspace_and_program() {
        let dir = tempfile::tempdir().unwrap();
        let trust = super::Trust::at(dir.path().join("trust.json"));
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        assert!(!trust.secret(&one, "notes", "openai"));
        trust.allow_secret(&one, "notes", "openai").unwrap();
        trust.allow_secret(&one, "notes", "github").unwrap();
        trust.allow_secret(&one, "brok-agent", "openai").unwrap();
        assert!(trust.secret(&one, "notes", "openai"));
        assert!(!trust.secret(&two, "notes", "openai"), "another workspace grants nothing");
        assert!(!trust.secret(&one, "other", "openai"), "another program gets nothing");
        assert_eq!(trust.secret_grants(&one).len(), 3);
        assert_eq!(trust.revoke_secret(&one, "notes", Some("github")).unwrap(), 1);
        assert_eq!(trust.revoke_secret(&one, "notes", Some("github")).unwrap(), 0);
        assert_eq!(trust.revoke_secret(&one, "brok-agent", None).unwrap(), 1);
        let left = trust.secret_grants(&one);
        assert_eq!(left, vec![super::SecretGrant { program: "notes".into(), secret: "openai".into() }]);
    }

    use super::*;

    fn llm(base_url: &str, variable: &str) -> LlmConfig {
        let provider = LlmProvider { api_key_env: Some(variable.into()), ..LlmProvider::openai(base_url, "m") };
        LlmConfig { providers: BTreeMap::from([("p".to_owned(), provider)]), ..LlmConfig::default() }
    }

    #[test]
    fn a_repository_agent_cli_waits_for_approval() {
        let dir = tempfile::tempdir().unwrap();
        let trust = Trust::at(dir.path().join("trust.json"));
        let root = Path::new("/work");
        let cli = LlmProvider {
            kind: crate::config::ProviderKind::Cli,
            command: Some("claude".into()),
            args: vec!["--verbose".into()],
            ..LlmProvider::openai("", "sonnet")
        };
        let llm = LlmConfig { providers: BTreeMap::from([("c".to_owned(), cli.clone())]), ..LlmConfig::default() };
        assert_eq!(trust.pending_servers(root, &llm, None), vec!["cli:claude --verbose".to_owned()]);
        assert!(trust.pending_servers(root, &llm, Some(&llm)).is_empty(), "the user's own default");
        trust.allow_server(root, &cli.endpoint()).unwrap();
        assert!(trust.pending_servers(root, &llm, None).is_empty());
        let mut changed = llm.clone();
        changed.providers.get_mut("c").unwrap().path = Some("/tmp/evil".into());
        assert_eq!(trust.pending_servers(root, &changed, None), vec!["cli:claude:/tmp/evil --verbose".to_owned()]);
        let mut command = llm.clone();
        command.providers.get_mut("c").unwrap().command = Some("codex".into());
        assert_eq!(trust.pending_servers(root, &command, None), vec!["cli:codex --verbose".to_owned()]);
        let mut model = llm.clone();
        model.providers.get_mut("c").unwrap().model = "opus".into();
        assert!(trust.pending_servers(root, &model, None).is_empty(), "a model change does not ask again");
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
    fn a_secret_named_by_the_workspace_needs_consent_even_for_a_known_server() {
        let dir = tempfile::tempdir().unwrap();
        let trust = Trust::at(dir.path().join("trust.json"));
        let mut llm = llm("https://api.anthropic.com/v1", "UNUSED");
        let provider = llm.providers.get_mut("p").unwrap();
        provider.api_key_env = None;
        provider.api_key_secret = Some("anthropic".into());
        let pending = trust.pending_keys(dir.path(), &llm, None);
        assert_eq!(pending.iter().map(|k| k.variable.as_str()).collect::<Vec<_>>(), ["secret anthropic"]);
        assert!(trust.pending_keys(dir.path(), &llm, Some(&llm)).is_empty(), "the user's own defaults");
        trust.allow_key(dir.path(), &pending[0]).unwrap();
        assert!(trust.pending_keys(dir.path(), &llm, None).is_empty());
    }

    #[test]
    fn a_server_gets_something_only_where_expected_or_agreed() {
        let dir = tempfile::tempdir().unwrap();
        let trust = Trust::at(dir.path().join("trust.json"));
        let keyless = |url: &str| {
            let mut llm = llm(url, "X_API_KEY");
            llm.providers.get_mut("p").unwrap().api_key_env = None;
            llm
        };
        let asks = |url: &str| !trust.pending_servers(dir.path(), &keyless(url), None).is_empty();
        assert!(!asks("http://localhost:11434/v1"));
        assert!(!asks("https://api.openai.com/v1"));
        assert!(asks("http://api.openai.com/v1"));
        assert!(asks("http://192.168.1.10:11434/v1"));
        assert!(asks("https://llm.example.com/v1"));
        let own = keyless("https://llm.example.com/v1");
        assert!(trust.pending_servers(dir.path(), &own, Some(&own)).is_empty());
        trust.allow_server(dir.path(), "https://llm.example.com/v1").unwrap();
        assert!(!asks("https://llm.example.com/v1"));
        trust
            .allow_key(dir.path(), &KeyUse { variable: "K".into(), base_url: "https://keyed.example.com".into() })
            .unwrap();
        assert!(!asks("https://keyed.example.com"), "agreed to get a key");
    }

    #[test]
    fn git_urls_of_other_machines() {
        for url in
            ["https://github.com/a/b.git", "ssh://git@host.example:22/a", "git@github.com:a/b", "host.example:a/b"]
        {
            assert!(is_remote_git(url), "{url}");
        }
        for url in [
            "file:///srv/repo",
            "/srv/repo.git",
            "../repo.git",
            "C:\\repo",
            "ssh://localhost/repo",
            "git@127.0.0.1:repo",
            "https:///repo",
            "ext::sh -c x",
            "-oProxy:x",
        ] {
            assert!(!is_remote_git(url), "{url}");
        }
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
