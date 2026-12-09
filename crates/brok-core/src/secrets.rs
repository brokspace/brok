//! The local secret store behind `brok secret`.
//!
//! A secret is a named value, such as an API key, kept on this machine in one
//! of two scopes: **global** (every workspace of the user) or **workspace**
//! (one workspace root, which wins over a global secret of the same name).
//! Configuration refers to a secret by its name (the "keychain label" of
//! ADR 0015, `api_key_secret` in `brok.yml`), never by its value.
//!
//! Values go to the OS keyring (macOS Keychain, Windows Credential Manager,
//! the Secret Service on Linux). Where no keyring answers, for example a
//! headless Linux machine or CI, they go to an encrypted file in the user
//! configuration directory instead. That file is encrypted with a key kept
//! next to it, readable only by the user: it keeps values out of plain-text
//! backups, greps and screenshots, but it does not protect them from a
//! program running as the same user. Neither does the keyring, once unlocked.
//!
//! Only names, scopes and the store used are written in the clear (the
//! index), so `brok secret list` never has to read a value. Nothing is ever
//! read from another tool's credential store.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, RwLock};
use std::time::Duration;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};

/// Set to `file` to skip the OS keyring and always use the encrypted file.
pub const STORE_ENV: &str = "BROK_SECRET_STORE";

/// Service name of the keyring entries.
const SERVICE: &str = "brokspace";
const VERSION: u32 = 1;
const INDEX: &str = "index.json";
const VAULT: &str = "vault.json";
const VAULT_KEY: &str = "vault.key";
const NONCE_LEN: usize = 12;
/// How long a keyring call may take before brok gives up on it, for example
/// a locked Secret Service waiting on an unlock prompt nobody sees.
const KEYRING_TIMEOUT: Duration = Duration::from_secs(10);
/// Shorter values are not masked by value: replacing them everywhere would
/// mangle ordinary text. The pattern masking still applies to them.
const MIN_MASKED_LEN: usize = 6;

/// Every value this process stored or read, so [`mask_known`] can mask it
/// in memory, logs and exports even when it matches no secret pattern.
static KNOWN: LazyLock<RwLock<Vec<String>>> = LazyLock::new(RwLock::default);

fn remember(value: &str) {
    if value.len() < MIN_MASKED_LEN {
        return;
    }
    let mut known = KNOWN.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !known.iter().any(|v| v == value) {
        known.push(value.to_owned());
        // Longest first, so a value containing another is masked whole.
        known.sort_by_key(|v| std::cmp::Reverse(v.len()));
    }
}

/// Replaces every secret value this process stored or read from the store
/// with `[secret]`. [`crate::memory::mask_secrets`] calls it, so memories,
/// the activity log and `brok bug` reports mask stored values by value.
pub fn mask_known(text: &str) -> String {
    let known = KNOWN.read().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut out = text.to_owned();
    for value in known.iter() {
        if out.contains(value.as_str()) {
            out = out.replace(value.as_str(), "[secret]");
        }
    }
    out
}

/// Where a secret applies.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SecretScope {
    /// Every workspace of the user.
    Global,
    /// One workspace, by its canonical root.
    Workspace(PathBuf),
}

impl SecretScope {
    /// The scope of the workspace at `root`, with the root canonicalized so
    /// every spelling of the path finds the same secrets.
    pub fn workspace(root: &Path) -> Self {
        Self::Workspace(crate::workspace::dunce_canonicalize(root).unwrap_or_else(|_| root.to_path_buf()))
    }

    fn key(&self) -> String {
        match self {
            Self::Global => "global".into(),
            Self::Workspace(root) => format!("workspace:{}", root.to_string_lossy()),
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        match key {
            "global" => Some(Self::Global),
            _ => key.strip_prefix("workspace:").map(|root| Self::Workspace(PathBuf::from(root))),
        }
    }
}

impl std::fmt::Display for SecretScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Global => f.write_str("global"),
            Self::Workspace(root) => write!(f, "workspace {}", root.display()),
        }
    }
}

/// Where a value is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// The OS keyring.
    Keyring,
    /// The encrypted file in the user configuration directory.
    File,
}

impl Backend {
    /// Short name for people.
    pub fn label(self) -> &'static str {
        match self {
            Self::Keyring => "OS keyring",
            Self::File => "encrypted file",
        }
    }
}

/// One stored secret, without its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretEntry {
    /// Its name.
    pub name: String,
    /// Where it applies.
    pub scope: SecretScope,
    /// Where its value is kept.
    pub backend: Backend,
}

/// Names and scopes only: never a value.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    version: u32,
    /// Scope key → name → store.
    entries: BTreeMap<String, BTreeMap<String, Backend>>,
}

/// The encrypted fallback: account → hex of nonce and ciphertext.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Vault {
    version: u32,
    values: BTreeMap<String, String>,
}

/// Whether `name` can name a secret: 1 to 128 ASCII letters, digits, `_`,
/// `-` or `.`, so it reads the same in a shell, YAML and a keyring.
pub fn valid_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// The secret store of the user.
#[derive(Debug, Clone)]
pub struct SecretStore {
    dir: PathBuf,
    keyring: bool,
}

impl SecretStore {
    /// The store in the user configuration directory. The OS keyring is
    /// tried first unless [`STORE_ENV`] is `file`.
    pub fn open() -> Result<Self> {
        let dir = crate::user::config_dir()
            .ok_or_else(|| CoreError::Secret("no user configuration directory (set BROK_CONFIG_DIR)".into()))?
            .join("secrets");
        let keyring = std::env::var(STORE_ENV).map_or(true, |store| !store.eq_ignore_ascii_case("file"));
        Ok(Self { dir, keyring })
    }

    /// A store whose index and encrypted file live in `dir`. With `keyring`
    /// false, values always go to the encrypted file.
    pub fn at(dir: impl Into<PathBuf>, keyring: bool) -> Self {
        Self { dir: dir.into(), keyring }
    }

    /// Stores `value` as `name` in `scope`, replacing any previous value, and
    /// says where it went.
    pub fn set(&self, scope: &SecretScope, name: &str, value: &str) -> Result<Backend> {
        check_name(name)?;
        if value.is_empty() {
            return Err(CoreError::Secret("the value is empty".into()));
        }
        remember(value);
        let account = account(scope, name);
        let previous = self.backend_of(scope, name);
        let in_keyring = self.keyring
            && keyring_set(&account, value)
                .inspect_err(|error| {
                    tracing::debug!(%error, "the OS keyring did not take the secret; using the encrypted file");
                })
                .is_ok();
        let backend = if in_keyring {
            Backend::Keyring
        } else {
            self.file_set(&account, value)?;
            Backend::File
        };
        // Moved between stores: do not leave the old copy behind.
        match previous {
            Some(Backend::Keyring) if backend == Backend::File => keyring_remove(&account),
            Some(Backend::File) if backend == Backend::Keyring => self.file_remove(&account)?,
            _ => {}
        }
        let indexed = self.update_index(|index| {
            index.entries.entry(scope.key()).or_default().insert(name.to_owned(), backend);
        });
        if indexed.is_err() && previous != Some(Backend::Keyring) && backend == Backend::Keyring {
            // Not in the index means unreachable: do not orphan the entry.
            keyring_remove(&account);
        }
        indexed.map(|()| backend)
    }

    /// The value of `name` in `scope` exactly, if stored.
    pub fn get(&self, scope: &SecretScope, name: &str) -> Result<Option<String>> {
        let account = account(scope, name);
        let value = match self.backend_of(scope, name) {
            None => None,
            Some(Backend::Keyring) => Some(keyring_get(&account).map_err(|e| {
                CoreError::Secret(format!(
                    "cannot read `{name}` from the OS keyring ({e}); unlock it, or store it again with `brok secret set {name}`"
                ))
            })?),
            Some(Backend::File) => self.file_get(&account)?,
        };
        if let Some(value) = &value {
            remember(value);
        }
        Ok(value)
    }

    /// Deletes `name` from `scope`. False when there was nothing to delete.
    pub fn remove(&self, scope: &SecretScope, name: &str) -> Result<bool> {
        check_name(name)?;
        let account = account(scope, name);
        let Some(backend) = self.backend_of(scope, name) else { return Ok(false) };
        match backend {
            Backend::Keyring => keyring_remove(&account),
            Backend::File => self.file_remove(&account)?,
        }
        self.update_index(|index| {
            let key = scope.key();
            if let Some(names) = index.entries.get_mut(&key) {
                names.remove(name);
                if names.is_empty() {
                    index.entries.remove(&key);
                }
            }
        })?;
        Ok(true)
    }

    /// Every stored secret, global ones first, without values.
    pub fn list(&self) -> Vec<SecretEntry> {
        let mut entries: Vec<SecretEntry> = self
            .read_index()
            .entries
            .into_iter()
            .filter_map(|(key, names)| SecretScope::from_key(&key).map(|scope| (scope, names)))
            .flat_map(|(scope, names)| {
                names.into_iter().map(move |(name, backend)| SecretEntry { name, scope: scope.clone(), backend })
            })
            .collect();
        entries.sort_by(|a, b| (&a.scope, &a.name).cmp(&(&b.scope, &b.name)));
        entries
    }

    /// The scope `name` resolves from for the workspace at `workspace`: its
    /// own secret first, then the global one.
    pub fn find(&self, workspace: Option<&Path>, name: &str) -> Option<SecretScope> {
        let index = self.read_index();
        let has = |scope: &SecretScope| index.entries.get(&scope.key()).is_some_and(|names| names.contains_key(name));
        workspace
            .map(SecretScope::workspace)
            .filter(has)
            .or_else(|| has(&SecretScope::Global).then_some(SecretScope::Global))
    }

    /// The value of `name` for the workspace at `workspace`, from the scope
    /// [`SecretStore::find`] picks.
    pub fn resolve(&self, workspace: Option<&Path>, name: &str) -> Result<Option<String>> {
        match self.find(workspace, name) {
            Some(scope) => self.get(&scope, name),
            None => Ok(None),
        }
    }

    fn backend_of(&self, scope: &SecretScope, name: &str) -> Option<Backend> {
        self.read_index().entries.get(&scope.key()).and_then(|names| names.get(name).copied())
    }

    fn read_index(&self) -> Index {
        read_json::<Index>(&self.dir.join(INDEX)).filter(|index| index.version == VERSION).unwrap_or_default()
    }

    fn update_index(&self, change: impl FnOnce(&mut Index)) -> Result<()> {
        let mut index = self.read_index();
        index.version = VERSION;
        change(&mut index);
        self.write_json(INDEX, &index)
    }

    fn read_vault(&self) -> Vault {
        read_json::<Vault>(&self.dir.join(VAULT)).filter(|vault| vault.version == VERSION).unwrap_or_default()
    }

    fn file_set(&self, account: &str, value: &str) -> Result<()> {
        let cipher = self.cipher(true)?.expect("a key is created when missing");
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|e| CoreError::Secret(format!("no random numbers: {e}")))?;
        let sealed = cipher
            .encrypt(&Nonce::from(nonce), Payload { msg: value.as_bytes(), aad: account.as_bytes() })
            .map_err(|_| CoreError::Secret("cannot encrypt the value".into()))?;
        let mut vault = self.read_vault();
        vault.version = VERSION;
        vault.values.insert(account.to_owned(), hex::encode([nonce.as_slice(), &sealed].concat()));
        self.write_json(VAULT, &vault)
    }

    fn file_get(&self, account: &str) -> Result<Option<String>> {
        let Some(sealed) = self.read_vault().values.remove(account) else { return Ok(None) };
        let unreadable = || {
            CoreError::Secret(format!(
                "the encrypted file in {} cannot be read; store the secret again with `brok secret set`",
                self.dir.display()
            ))
        };
        let cipher = self.cipher(false)?.ok_or_else(unreadable)?;
        let bytes = hex::decode(sealed).map_err(|_| unreadable())?;
        if bytes.len() < NONCE_LEN {
            return Err(unreadable());
        }
        let (nonce, sealed) = bytes.split_at(NONCE_LEN);
        let nonce = Nonce::try_from(nonce).map_err(|_| unreadable())?;
        let plain =
            cipher.decrypt(&nonce, Payload { msg: sealed, aad: account.as_bytes() }).map_err(|_| unreadable())?;
        String::from_utf8(plain).map(Some).map_err(|_| unreadable())
    }

    fn file_remove(&self, account: &str) -> Result<()> {
        let mut vault = self.read_vault();
        if vault.values.remove(account).is_some() {
            vault.version = VERSION;
            self.write_json(VAULT, &vault)?;
        }
        Ok(())
    }

    /// The file key, created on first use when `create` is set.
    fn cipher(&self, create: bool) -> Result<Option<ChaCha20Poly1305>> {
        let path = self.dir.join(VAULT_KEY);
        match std::fs::read(&path) {
            Ok(bytes) if bytes.len() == 32 => return Ok(Some(new_cipher(&bytes))),
            Ok(_) => {
                return Err(CoreError::Secret(format!(
                    "{} is damaged; delete it and store your secrets again",
                    path.display()
                )));
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(CoreError::io(&path, e)),
            Err(_) if !create => return Ok(None),
            Err(_) => {}
        }
        self.create_dir()?;
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| CoreError::Secret(format!("no random numbers: {e}")))?;
        write_private(&path, &key)?;
        Ok(Some(new_cipher(&key)))
    }

    fn create_dir(&self) -> Result<()> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&self.dir).map_err(|e| CoreError::io(&self.dir, e))?;
        // `recursive` leaves an existing directory as it was: tighten it, so
        // the temporary files of `write_private` are never readable by others.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| CoreError::io(&self.dir, e))?;
        }
        Ok(())
    }

    fn write_json(&self, file: &str, value: &impl Serialize) -> Result<()> {
        self.create_dir()?;
        let json = serde_json::to_vec_pretty(value).map_err(|e| CoreError::Secret(e.to_string()))?;
        write_private(&self.dir.join(file), &json)
    }
}

/// The cipher of a 32 byte key.
fn new_cipher(key: &[u8]) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new_from_slice(key).expect("the key is 32 bytes")
}

fn check_name(name: &str) -> Result<()> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(CoreError::Secret(format!(
            "`{name}` is not a valid secret name: use 1 to 128 letters, digits, `_`, `-` or `.`"
        )))
    }
}

fn account(scope: &SecretScope, name: &str) -> String {
    format!("{}/{name}", scope.key())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

/// Writes `bytes` atomically, readable only by the user on Unix (the
/// directory is private too; on Windows the profile folder already is).
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    crate::fsutil::write_atomic(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|e| CoreError::io(path, e))?;
    }
    Ok(())
}

// Keyring access. Only on platforms with a real store: elsewhere the keyring
// crate falls back to an in-memory mock that would lose values on exit.
/// Runs `call` on its own thread and gives up after [`KEYRING_TIMEOUT`]. A
/// call that never returns is left behind; the process ends soon after.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn with_timeout<T: Send + 'static>(
    call: impl FnOnce() -> std::result::Result<T, keyring::Error> + Send + 'static,
) -> std::result::Result<T, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(call());
    });
    match rx.recv_timeout(KEYRING_TIMEOUT) {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(_) => Err(format!("no answer in {} seconds (is it locked?)", KEYRING_TIMEOUT.as_secs())),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn keyring_set(account: &str, value: &str) -> std::result::Result<(), String> {
    let (account, value) = (account.to_owned(), value.to_owned());
    with_timeout(move || keyring::Entry::new(SERVICE, &account)?.set_password(&value))
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn keyring_get(account: &str) -> std::result::Result<String, String> {
    let account = account.to_owned();
    with_timeout(move || keyring::Entry::new(SERVICE, &account)?.get_password())
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn keyring_remove(account: &str) {
    let account = account.to_owned();
    let _ = with_timeout(move || keyring::Entry::new(SERVICE, &account)?.delete_credential());
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn keyring_set(_: &str, _: &str) -> std::result::Result<(), &'static str> {
    Err("no OS keyring on this platform")
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn keyring_get(_: &str) -> std::result::Result<String, &'static str> {
    Err("no OS keyring on this platform")
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn keyring_remove(_: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    const VALUE: &str = "sk-test-0123456789abcdefghijklmnop";

    fn store() -> (tempfile::TempDir, SecretStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = SecretStore::at(dir.path().join("secrets"), false);
        (dir, store)
    }

    #[test]
    fn set_get_remove_round_trip_through_the_encrypted_file() {
        let (_dir, store) = store();
        assert_eq!(store.set(&SecretScope::Global, "OPENAI", VALUE).unwrap(), Backend::File);
        assert_eq!(store.get(&SecretScope::Global, "OPENAI").unwrap().as_deref(), Some(VALUE));
        assert!(store.remove(&SecretScope::Global, "OPENAI").unwrap());
        assert!(!store.remove(&SecretScope::Global, "OPENAI").unwrap());
        assert_eq!(store.get(&SecretScope::Global, "OPENAI").unwrap(), None);
        assert!(store.list().is_empty());
    }

    /// A store written by brok with `chacha20poly1305` 0.10 (the files of
    /// `brok secret set` with `BROK_SECRET_STORE=file`). Upgrading the cipher
    /// crate must never make a stored secret unreadable.
    #[test]
    fn a_store_written_with_chacha20poly1305_0_10_still_decrypts() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/secrets/chacha20poly1305-0.10");
        let dir = tempfile::tempdir().unwrap();
        for file in [INDEX, VAULT, VAULT_KEY] {
            std::fs::copy(fixture.join(file), dir.path().join(file)).unwrap();
        }
        let store = SecretStore::at(dir.path(), false);
        assert_eq!(
            store.get(&SecretScope::Global, "OPENAI_API_KEY").unwrap().as_deref(),
            Some("fixture-value-one-0123456789")
        );
        assert_eq!(
            store.get(&SecretScope::Global, "CAFE_TOKEN").unwrap().as_deref(),
            Some("fixture-value-two-café-ünï-✓")
        );
        // New values join the old ones in the same file, and all of them read back.
        store.set(&SecretScope::Global, "NEW", VALUE).unwrap();
        assert_eq!(store.get(&SecretScope::Global, "NEW").unwrap().as_deref(), Some(VALUE));
        assert_eq!(
            store.get(&SecretScope::Global, "OPENAI_API_KEY").unwrap().as_deref(),
            Some("fixture-value-one-0123456789")
        );
        // The value is bound to its account: moved to another name it does not decrypt.
        let vault: Vault = read_json(&dir.path().join(VAULT)).unwrap();
        let mut moved = vault.values.clone();
        let sealed = moved.remove("global/OPENAI_API_KEY").unwrap();
        moved.insert("global/NEW".into(), sealed);
        std::fs::write(dir.path().join(VAULT), serde_json::to_vec(&Vault { version: VERSION, values: moved }).unwrap())
            .unwrap();
        assert!(store.get(&SecretScope::Global, "NEW").is_err());
    }

    #[test]
    fn values_never_reach_a_file_in_the_clear() {
        let (dir, store) = store();
        store.set(&SecretScope::Global, "KEY", VALUE).unwrap();
        for entry in std::fs::read_dir(dir.path().join("secrets")).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains(VALUE) && !text.contains(&hex::encode(VALUE)));
        }
    }

    #[cfg(unix)]
    #[test]
    fn files_are_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, store) = store();
        store.set(&SecretScope::Global, "KEY", VALUE).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.path().join("secrets")), 0o700);
        for file in [INDEX, VAULT, VAULT_KEY] {
            assert_eq!(mode(&dir.path().join("secrets").join(file)), 0o600, "{file}");
        }
    }

    #[test]
    fn a_workspace_secret_wins_over_the_global_one() {
        let (dir, store) = store();
        let root = dir.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        store.set(&SecretScope::Global, "KEY", "global-value").unwrap();
        assert_eq!(store.resolve(Some(&root), "KEY").unwrap().as_deref(), Some("global-value"));
        store.set(&SecretScope::workspace(&root), "KEY", "workspace-value").unwrap();
        assert_eq!(store.resolve(Some(&root), "KEY").unwrap().as_deref(), Some("workspace-value"));
        assert_eq!(store.resolve(None, "KEY").unwrap().as_deref(), Some("global-value"));
        assert_eq!(store.find(Some(&root), "KEY"), Some(SecretScope::workspace(&root)));
        assert_eq!(store.resolve(Some(&root), "OTHER").unwrap(), None);
        let scopes: Vec<_> = store.list().into_iter().map(|e| e.scope).collect();
        assert_eq!(scopes, [SecretScope::Global, SecretScope::workspace(&root)]);
    }

    #[test]
    fn a_value_moved_to_another_account_does_not_decrypt() {
        let (_dir, store) = store();
        store.set(&SecretScope::Global, "A", VALUE).unwrap();
        let mut vault = store.read_vault();
        let sealed = vault.values.remove("global/A").unwrap();
        vault.values.insert("global/B".into(), sealed);
        store.write_json(VAULT, &vault).unwrap();
        store
            .update_index(|index| {
                index.entries.entry("global".into()).or_default().insert("B".into(), Backend::File);
            })
            .unwrap();
        assert!(store.get(&SecretScope::Global, "B").is_err());
    }

    #[test]
    fn stored_values_are_masked_in_memory_and_the_activity_log() {
        let (dir, store) = store();
        // Matches no secret pattern: only masking by value catches it.
        let value = "plain words 7f3a9c staple";
        assert!(crate::memory::find_secrets(value).is_empty());
        store.set(&SecretScope::Global, "PLAIN", value).unwrap();
        let text = format!("remember that the key is {value} for later");
        let masked = crate::memory::mask_secrets(&text);
        assert!(!masked.contains(value) && masked.contains("[secret]"), "{masked}");

        let paths = crate::workspace::WorkspacePaths::new(dir.path());
        let mut config = crate::config::BrokConfig::default();
        config.debug.shard_log = true;
        crate::activity::ActivityLog::new(&paths, &config).record("run", "demo", serde_json::json!({ "note": text }));
        let log = std::fs::read_to_string(crate::activity::log_dir(&paths).join("shards.jsonl")).unwrap();
        assert!(!log.contains(value) && log.contains("[secret]"), "{log}");
    }

    #[test]
    fn values_read_from_the_store_are_masked_too() {
        let dir = tempfile::tempdir().unwrap();
        let value = "read back 51e0d2 lantern";
        SecretStore::at(dir.path(), false).set(&SecretScope::Global, "READ", value).unwrap();
        // A fresh process would only know it once read: reading remembers it.
        KNOWN.write().unwrap().retain(|v| v != value);
        assert!(crate::memory::mask_secrets(value).contains(value));
        SecretStore::at(dir.path(), false).get(&SecretScope::Global, "READ").unwrap();
        assert_eq!(crate::memory::mask_secrets(value), "[secret]");
    }

    #[test]
    fn short_values_are_not_masked_by_value() {
        let (_dir, store) = store();
        store.set(&SecretScope::Global, "SHORT", "abc").unwrap();
        assert_eq!(mask_known("abc abcdef"), "abc abcdef");
    }

    /// Drives the real OS keyring. CI runs it on Linux (no Secret Service:
    /// the fallback to the file), macOS and Windows (the keyring itself);
    /// elsewhere it runs with `BROK_TEST_KEYRING=1`, since a desktop keyring
    /// may ask to be unlocked.
    #[test]
    fn the_os_keyring_round_trips_and_moves_to_the_file() {
        if std::env::var_os("CI").is_none() && std::env::var_os("BROK_TEST_KEYRING").is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let store = SecretStore::at(dir.path(), true);
        let scope = SecretScope::workspace(dir.path());
        let name = format!("brok-test-{}", std::process::id());
        let account = account(&scope, &name);
        let backend = store.set(&scope, &name, VALUE).unwrap();
        if cfg!(any(target_os = "macos", windows)) {
            assert_eq!(backend, Backend::Keyring, "the OS keyring should answer on macOS and Windows");
        }
        assert_eq!(store.get(&scope, &name).unwrap().as_deref(), Some(VALUE));
        if backend == Backend::Keyring {
            assert_eq!(keyring_get(&account).unwrap(), VALUE);
            assert!(store.read_vault().values.is_empty(), "no copy in the file");
            // Moving to the file removes the keyring copy.
            let file_only = SecretStore::at(dir.path(), false);
            assert_eq!(file_only.set(&scope, &name, "moved-value").unwrap(), Backend::File);
            assert!(keyring_get(&account).is_err(), "the keyring copy is gone");
            // And back: the file copy goes.
            assert_eq!(store.set(&scope, &name, VALUE).unwrap(), Backend::Keyring);
            assert!(store.read_vault().values.is_empty());
        } else {
            assert!(store.read_vault().values.contains_key(&account));
        }
        assert!(store.remove(&scope, &name).unwrap());
        assert!(keyring_get(&account).is_err());
        assert_eq!(store.get(&scope, &name).unwrap(), None);
    }

    #[test]
    fn invalid_names_and_empty_values_are_refused() {
        let (_dir, store) = store();
        for name in ["", "has space", "a/b", &"x".repeat(129)] {
            assert!(store.set(&SecretScope::Global, name, VALUE).is_err(), "{name:?}");
        }
        assert!(store.set(&SecretScope::Global, "KEY", "").is_err());
    }
}
