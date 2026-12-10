//! The storage side: reaching the bucket, and the few operations the protocol
//! needs from it. Nothing here knows what a manifest or a snapshot is; the
//! sync engine builds on `Remote` and any [`ObjectStore`] can stand behind it
//! (S3, R2 and MinIO in production, an in-memory store in tests).

use std::sync::Arc;
use std::time::Duration;

use brok_core::config::{RemoteStore, SyncBackend};
use bytes::Bytes;
use object_store::aws::{AmazonS3Builder, S3ConditionalPut};
use object_store::path::Path;
use object_store::{
    BackoffConfig, ClientOptions, ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, RetryConfig,
    UpdateVersion,
};

use crate::crypto::RustCrypto;
use crate::error::SyncError;
use crate::manifest::is_sha256;

/// A workspace's folder in a bucket: `workspaces/<workspace>/`.
#[derive(Clone)]
pub struct Remote {
    store: Arc<dyn ObjectStore>,
    workspace: String,
    /// Where it is, for messages: `s3://bucket/prefix`. Holds no secret.
    location: String,
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Remote").field("location", &self.location).field("workspace", &self.workspace).finish()
    }
}

/// The version of an object that a conditional write can name.
pub type Version = UpdateVersion;

impl Remote {
    /// A workspace folder in `store`. The name is checked: it becomes part of every key.
    pub fn new(store: Arc<dyn ObjectStore>, workspace: &str, location: &str) -> Result<Self, SyncError> {
        if !RemoteStore::is_workspace_name(workspace) {
            return Err(SyncError::Config(format!(
                "`{workspace}` cannot name a workspace in the bucket: use 3 to 64 lowercase letters, digits, `-` or `_` \
                 (sync.remote.workspace)"
            )));
        }
        Ok(Self { store, workspace: workspace.to_owned(), location: location.to_owned() })
    }

    /// The workspace name.
    pub fn workspace(&self) -> &str {
        &self.workspace
    }

    /// Where the workspace is, for messages.
    pub fn location(&self) -> &str {
        &self.location
    }

    fn key(&self, tail: &str) -> Path {
        Path::from(format!("workspaces/{}/{tail}", self.workspace))
    }

    /// `manifest.json`: the current snapshot.
    pub fn manifest_key(&self) -> Path {
        self.key("manifest.json")
    }

    /// `snapshots/<generation>.json`: a published snapshot, never changed.
    pub fn snapshot_key(&self, generation: u64) -> Path {
        self.key(&format!("snapshots/{generation:010}.json"))
    }

    /// `history/<generation>.json`: what happened when it was published.
    pub fn history_key(&self, generation: u64) -> Path {
        self.key(&format!("history/{generation:010}.json"))
    }

    /// `objects/sha256/<hash>`: a file, named by its content.
    pub fn object_key(&self, sha256: &str) -> Result<Path, SyncError> {
        if !is_sha256(sha256) {
            return Err(SyncError::Integrity(format!("`{sha256}` is not a SHA-256")));
        }
        Ok(self.key(&format!("objects/sha256/{sha256}")))
    }

    /// The prefix of the folder `name` (`snapshots`, `history`, `objects/sha256`).
    pub fn folder(&self, name: &str) -> Path {
        self.key(name)
    }

    /// The store behind, for transfers.
    pub fn store(&self) -> &Arc<dyn ObjectStore> {
        &self.store
    }

    /// Reads a small object with its version. `None` when it does not exist.
    pub async fn read(&self, key: &Path) -> Result<Option<(Bytes, Version)>, SyncError> {
        match self.store.get(key).await {
            Ok(result) => {
                let version = UpdateVersion { e_tag: result.meta.e_tag.clone(), version: result.meta.version.clone() };
                let bytes = result.bytes().await.map_err(|e| self.failed("reading", key, e))?;
                Ok(Some((bytes, version)))
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(self.failed("reading", key, e)),
        }
    }

    /// Writes `bytes` at `key` only if nothing is there. `false` when something is.
    pub async fn create(&self, key: &Path, bytes: Bytes) -> Result<bool, SyncError> {
        let options = PutOptions { mode: PutMode::Create, ..PutOptions::default() };
        match self.store.put_opts(key, PutPayload::from(bytes), options).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::AlreadyExists { .. } | object_store::Error::Precondition { .. }) => Ok(false),
            Err(e) => Err(self.failed("writing", key, e)),
        }
    }

    /// Replaces the object at `key` only if it still has `version`, or creates
    /// it when there is none (`None`). `false` when somebody else changed it.
    pub async fn replace(&self, key: &Path, bytes: Bytes, version: Option<Version>) -> Result<bool, SyncError> {
        let mode = version.map_or(PutMode::Create, PutMode::Update);
        let options = PutOptions { mode, ..PutOptions::default() };
        match self.store.put_opts(key, PutPayload::from(bytes), options).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::AlreadyExists { .. } | object_store::Error::Precondition { .. }) => Ok(false),
            Err(object_store::Error::NotImplemented { .. } | object_store::Error::NotSupported { .. }) => {
                Err(SyncError::Remote(format!(
                    "{} does not support conditional writes (If-Match / If-None-Match), which brok sync needs to \
                     stop two machines from overwriting each other: use AWS S3, Cloudflare R2 or a current MinIO",
                    self.location
                )))
            }
            Err(e) => Err(self.failed("writing", key, e)),
        }
    }

    /// Turns a storage error into one that says what to check.
    pub fn failed(&self, doing: &str, key: &Path, error: object_store::Error) -> SyncError {
        let hint = match &error {
            object_store::Error::Unauthenticated { .. } => {
                " (the storage did not accept the credentials: check the keys the variables hold)"
            }
            object_store::Error::PermissionDenied { .. } => {
                " (access denied: the keys need list, read and write on this bucket and prefix)"
            }
            object_store::Error::NotFound { .. } => " (the bucket or the object does not exist)",
            _ => "",
        };
        SyncError::Remote(format!("{doing} {key} in {} failed: {error}{hint}", self.location))
    }
}

/// How `brok sync` reaches its storage: the part of `brok.yml` it needs, and
/// where the credentials come from.
#[derive(Debug, Clone)]
pub struct Target<'a> {
    /// The backend recorded in `brok.yml`.
    pub backend: SyncBackend,
    /// Its coordinates.
    pub remote: &'a RemoteStore,
    /// The name of the workspace in the bucket.
    pub workspace: String,
}

/// What connecting produced: the remote, and what the person should know.
pub struct Connection {
    /// The workspace folder.
    pub remote: Remote,
    /// Things worth saying, such as an endpoint without TLS.
    pub warnings: Vec<String>,
}

/// Builds the S3 client for `target`. `env` reads the environment (a closure
/// so tests need not touch the real one). The credentials are read here, held
/// by the client and never printed or stored; a missing one is named by its variable.
pub fn connect(target: &Target<'_>, env: &dyn Fn(&str) -> Option<String>) -> Result<Connection, SyncError> {
    let remote = target.remote;
    if !target.backend.is_object_store() {
        return Err(SyncError::Config(
            "no object storage is configured: run `brok setup sync --backend s3|r2|minio` first".into(),
        ));
    }
    let mut warnings = Vec::new();
    let secret = |variable: &str, what: &str, key: &str| -> Result<String, SyncError> {
        env(variable).filter(|value| !value.is_empty()).ok_or_else(|| {
            SyncError::Credentials(format!(
                "the environment variable {variable} ({what}) is not set. brok never stores credentials: export \
                 {variable} before running `brok sync` (in CI, from a secret), or name another variable in \
                 sync.remote.{key}"
            ))
        })
    };
    let access_key = secret(&remote.access_key_env, "the access key id", "access_key_env")?;
    let secret_key = secret(&remote.secret_key_env, "the secret access key", "secret_key_env")?;

    let endpoint = remote.endpoint.as_deref().map(str::trim).filter(|endpoint| !endpoint.is_empty());
    if let Some(endpoint) = endpoint {
        if endpoint.contains('<') || endpoint.contains('>') {
            return Err(SyncError::Config(format!(
                "sync.remote.endpoint still holds a placeholder (`{endpoint}`): set the real endpoint with \
                 `brok setup sync` or `brok config set sync.remote.endpoint <url>`"
            )));
        }
        if !(endpoint.starts_with("https://") || endpoint.starts_with("http://")) {
            return Err(SyncError::Config(format!(
                "sync.remote.endpoint `{endpoint}` must start with https:// (or http:// for a local MinIO)"
            )));
        }
    } else if target.backend != SyncBackend::S3 {
        return Err(SyncError::Config(
            "sync.remote.endpoint is required for R2 and MinIO (R2: https://<account-id>.r2.cloudflarestorage.com, \
             MinIO: http://host:9000)"
                .into(),
        ));
    }

    let region = remote
        .region
        .clone()
        .unwrap_or_else(|| if target.backend == SyncBackend::R2 { "auto" } else { "us-east-1" }.into());
    let options = ClientOptions::new()
        .with_connect_timeout(Duration::from_secs(15))
        // Parts of large files are slow on a slow line; the transfer is resumable anyway.
        .with_timeout(Duration::from_secs(300));
    let mut builder = AmazonS3Builder::new()
        .with_bucket_name(remote.bucket.clone())
        .with_region(region)
        .with_access_key_id(access_key)
        .with_secret_access_key(secret_key)
        .with_conditional_put(S3ConditionalPut::ETagMatch)
        .with_crypto_provider(Arc::new(RustCrypto))
        .with_client_options(options)
        // Transient errors are retried; a bucket that stays unreachable is reported in about a minute, not three.
        .with_retry(RetryConfig {
            backoff: BackoffConfig::default(),
            max_retries: 5,
            retry_timeout: Duration::from_secs(60),
        });
    if let Some(variable) = &remote.session_token_env {
        builder = builder.with_token(secret(variable, "the session token", "session_token_env")?);
    }
    match endpoint {
        Some(endpoint) => {
            builder = builder.with_endpoint(endpoint);
            if endpoint.starts_with("http://") {
                builder = builder.with_allow_http(true);
                warnings.push(format!(
                    "{endpoint} is not encrypted: the index and the signed requests cross the network in clear. \
                     Use https unless this is a local MinIO"
                ));
            }
        }
        // AWS: the bucket is a subdomain of the regional endpoint.
        None => builder = builder.with_virtual_hosted_style_request(true),
    }
    let store = builder.build().map_err(|e| SyncError::Config(format!("cannot set up the S3 client: {e}")))?;
    let store: Arc<dyn ObjectStore> = if remote.prefix.trim_matches('/').is_empty() {
        Arc::new(store)
    } else {
        Arc::new(object_store::prefix::PrefixStore::new(store, remote.prefix.trim_matches('/')))
    };
    let location = format!("s3://{}/{}", remote.bucket, remote.prefix.trim_matches('/'));
    Ok(Connection { remote: Remote::new(store, &target.workspace, &location)?, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(endpoint: Option<&str>) -> RemoteStore {
        RemoteStore {
            bucket: "b".into(),
            prefix: "brokspace".into(),
            region: Some("us-east-1".into()),
            endpoint: endpoint.map(str::to_owned),
            access_key_env: "TEST_KEY".into(),
            secret_key_env: "TEST_SECRET".into(),
            session_token_env: None,
            workspace: None,
        }
    }

    fn connect_with(
        backend: SyncBackend,
        remote: &RemoteStore,
        vars: &[(&str, &str)],
    ) -> Result<Connection, SyncError> {
        let env = |name: &str| vars.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned());
        connect(&Target { backend, remote, workspace: "team-index".into() }, &env)
    }

    #[test]
    fn a_missing_credential_names_the_variable_and_never_a_value() {
        let remote = store(None);
        let error = connect_with(SyncBackend::S3, &remote, &[("TEST_KEY", "AKIAEXAMPLEKEY")]).err().unwrap();
        assert!(matches!(error, SyncError::Credentials(_)));
        let text = error.to_string();
        assert!(text.contains("TEST_SECRET") && text.contains("export"), "{text}");
        assert!(!text.contains("AKIAEXAMPLEKEY"), "{text}");
        // An empty variable counts as unset.
        let error = connect_with(SyncBackend::S3, &remote, &[("TEST_KEY", ""), ("TEST_SECRET", "x")]).err().unwrap();
        assert!(error.to_string().contains("TEST_KEY"), "{error}");
    }

    #[test]
    fn endpoints_are_checked_before_anything_is_sent() {
        let vars = [("TEST_KEY", "a"), ("TEST_SECRET", "b")];
        let error = connect_with(SyncBackend::R2, &store(None), &vars).err().unwrap();
        assert!(error.to_string().contains("endpoint is required"), "{error}");
        let placeholder = store(Some("https://<account-id>.r2.cloudflarestorage.com"));
        let error = connect_with(SyncBackend::R2, &placeholder, &vars).err().unwrap();
        assert!(error.to_string().contains("placeholder"), "{error}");
        let error = connect_with(SyncBackend::Minio, &store(Some("localhost:9000")), &vars).err().unwrap();
        assert!(error.to_string().contains("https://"), "{error}");
        let error = connect_with(SyncBackend::None, &store(None), &vars).err().unwrap();
        assert!(error.to_string().contains("brok setup sync"), "{error}");
    }

    #[test]
    fn clients_build_for_s3_r2_and_minio_and_plain_http_is_flagged() {
        let vars = [("TEST_KEY", "a"), ("TEST_SECRET", "b")];
        assert!(connect_with(SyncBackend::S3, &store(None), &vars).unwrap().warnings.is_empty());
        let r2 = store(Some("https://acct.r2.cloudflarestorage.com"));
        assert!(connect_with(SyncBackend::R2, &r2, &vars).unwrap().warnings.is_empty());
        let minio = connect_with(SyncBackend::Minio, &store(Some("http://localhost:9000")), &vars).unwrap();
        assert!(minio.warnings[0].contains("not encrypted"), "{:?}", minio.warnings);
        assert_eq!(minio.remote.location(), "s3://b/brokspace");
    }

    #[test]
    fn the_debug_form_of_a_connection_holds_no_credential() {
        let vars = [("TEST_KEY", "AKIAEXAMPLEKEY"), ("TEST_SECRET", "topsecretvalue")];
        let connection = connect_with(SyncBackend::S3, &store(None), &vars).unwrap();
        let shown = format!("{:?}", connection.remote);
        assert!(!shown.contains("AKIAEXAMPLEKEY") && !shown.contains("topsecretvalue"), "{shown}");
    }

    #[test]
    fn keys_follow_the_documented_layout_and_a_workspace_name_cannot_escape() {
        let remote = Remote::new(Arc::new(object_store::memory::InMemory::new()), "team-index", "memory").unwrap();
        assert_eq!(remote.manifest_key().to_string(), "workspaces/team-index/manifest.json");
        assert_eq!(remote.snapshot_key(7).to_string(), "workspaces/team-index/snapshots/0000000007.json");
        assert_eq!(
            remote.object_key(&"a".repeat(64)).unwrap().to_string(),
            format!("workspaces/team-index/objects/sha256/{}", "a".repeat(64))
        );
        assert!(remote.object_key("../../x").is_err());
        for name in ["../x", "a/b", "", "UPPER", "ab"] {
            assert!(Remote::new(Arc::new(object_store::memory::InMemory::new()), name, "memory").is_err(), "{name}");
        }
    }
}
