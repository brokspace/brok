//! The errors of `brok sync`, typed so callers (and tests) can tell a conflict
//! from a missing credential. Every message says what to do next.

/// Why a synchronization did not happen.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    /// `brok.yml` or the environment does not say enough to reach the storage.
    #[error("{0}")]
    Config(String),
    /// A credential variable is not set. Never carries a value.
    #[error("{0}")]
    Credentials(String),
    /// The remote and the local index changed independently, or one would be overwritten.
    #[error("{0}")]
    Conflict(String),
    /// Somebody published a snapshot after this run read the manifest.
    #[error("{0}")]
    ConcurrentUpdate(String),
    /// The snapshot cannot be used by this brok or these settings. Nothing local was touched.
    #[error("{0}")]
    Incompatible(String),
    /// Content does not match its checksum, or an object is missing or malformed.
    #[error("{0}")]
    Integrity(String),
    /// A writer holds the index.
    #[error("{0}")]
    Busy(String),
    /// The remote answered with an error.
    #[error("{0}")]
    Remote(String),
    /// Nothing to do, and that is a failure for the command asked (for example `pull` without a remote snapshot).
    #[error("{0}")]
    Nothing(String),
}

impl SyncError {
    /// Stable name of the kind, for `--json` output.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Config(_) => "config",
            Self::Credentials(_) => "credentials",
            Self::Conflict(_) => "conflict",
            Self::ConcurrentUpdate(_) => "concurrent-update",
            Self::Incompatible(_) => "incompatible",
            Self::Integrity(_) => "integrity",
            Self::Busy(_) => "busy",
            Self::Remote(_) => "remote",
            Self::Nothing(_) => "nothing-to-do",
        }
    }
}

/// The kind of the error in `error`, when it is a [`SyncError`].
pub fn kind_of(error: &anyhow::Error) -> &'static str {
    error.downcast_ref::<SyncError>().map_or("error", SyncError::kind)
}
