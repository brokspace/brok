//! Small file system helpers shared by every crate.

use std::io::Write;
use std::path::{Component, Path};

use crate::error::{CoreError, Result};

/// Writes `bytes` to `path` atomically: the data goes to a sibling temporary
/// file that is renamed over the destination, so readers never observe a
/// half-written file and a crash never corrupts the previous version.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| CoreError::io(parent, e))?;
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = parent.join(format!(".{file_name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(|e| CoreError::io(path, e))
}

/// Marker file in folders that brok generated for other tools (e.g. skills
/// exported into `.claude/skills/`). They are never indexed and only ever
/// replaced by brok.
pub const MANAGED_MARKER: &str = ".brokspace-managed";

/// Whether the workspace relative `path` lies in a folder brok generated.
pub fn in_managed_dir(root: &Path, path: &str) -> bool {
    let mut dir = root.to_path_buf();
    let parts: Vec<&str> = path.split('/').collect();
    for part in &parts[..parts.len().saturating_sub(1)] {
        dir.push(part);
        if dir.join(MANAGED_MARKER).is_file() {
            return true;
        }
    }
    false
}

/// Moves a directory, tolerating transient locks.
///
/// On Windows, antivirus scanners briefly lock freshly written executables,
/// which makes `rename` fail with "access denied". The move is retried with
/// backoff and finally falls back to copy + delete.
pub fn move_dir(from: &Path, to: &Path) -> Result<()> {
    let mut delay = std::time::Duration::from_millis(50);
    for _ in 0..8 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                std::thread::sleep(delay);
                delay = (delay * 2).min(std::time::Duration::from_secs(1));
            }
            Err(e) => return Err(CoreError::io(to, e)),
        }
    }
    copy_dir(from, to)?;
    let _ = std::fs::remove_dir_all(from);
    Ok(())
}

/// Removes a file or a whole folder, tolerating transient locks. Links are
/// removed, never followed. A path that is already gone counts as removed.
///
/// On Windows a file another process has open or mapped cannot be deleted,
/// antivirus scanners hold new files for a moment, and git marks its objects
/// read only. Each removal is retried with backoff, read only files are made
/// writable, and what stays locked is reported as an error naming the path, so
/// the caller can skip it and say why.
pub fn remove_all(path: &Path) -> Result<()> {
    let Ok(metadata) = std::fs::symlink_metadata(path) else { return Ok(()) };
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path).map_err(|e| CoreError::io(path, e))? {
            let entry = entry.map_err(|e| CoreError::io(path, e))?;
            remove_all(&entry.path())?;
        }
        retry_locked(path, || std::fs::remove_dir(path))
    } else {
        retry_locked(path, || std::fs::remove_file(path))
    }
}

/// Runs `remove` until it succeeds, the path is gone or about two seconds
/// passed while it was denied.
fn retry_locked(path: &Path, remove: impl Fn() -> std::io::Result<()>) -> Result<()> {
    let mut delay = std::time::Duration::from_millis(25);
    let mut writable = false;
    for attempt in 0..8 {
        match remove() {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 7 => {
                if !writable {
                    writable = true;
                    make_writable(path);
                    continue;
                }
                std::thread::sleep(delay);
                delay = (delay * 2).min(std::time::Duration::from_millis(500));
            }
            Err(e) => return Err(CoreError::io(path, e)),
        }
    }
    // Every attempt above returns or retries; the last one returns its error.
    Err(CoreError::io(path, std::io::Error::new(std::io::ErrorKind::PermissionDenied, "still in use")))
}

/// Clears the read only attribute (Windows refuses to delete such a file).
fn make_writable(path: &Path) {
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        let mut permissions = metadata.permissions();
        if permissions.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = std::fs::set_permissions(path, permissions);
        }
    }
}

/// Recursively copies a directory tree.
pub fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).map_err(|e| CoreError::io(to, e))?;
    for entry in std::fs::read_dir(from).map_err(|e| CoreError::io(from, e))? {
        let entry = entry.map_err(|e| CoreError::io(from, e))?;
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target).map_err(|e| CoreError::io(&target, e))?;
        }
    }
    Ok(())
}

/// Whether the file at `path` is one that holds credentials, by its name:
/// environment files, private keys, key stores and the credential files of
/// common tools. Their content is never indexed, so it cannot reach a search
/// result, a model or a coding agent, whatever `index.include` says.
pub fn is_credential_file(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path).to_ascii_lowercase();
    // Placeholders, committed on purpose to show which variables exist.
    if [".env.example", ".env.sample", ".env.template"].contains(&name.as_str()) {
        return false;
    }
    let extension = name.rsplit_once('.').map(|(_, extension)| extension);
    name == ".env"
        || name.starts_with(".env.")
        || matches!(extension, Some("pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "kdbx" | "asc" | "gpg"))
        || ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"].iter().any(|key| name.starts_with(key))
        || [
            ".npmrc",
            ".netrc",
            ".pypirc",
            ".git-credentials",
            "credentials",
            "credentials.json",
            "secrets.json",
            "secrets.yml",
            "secrets.yaml",
        ]
        .contains(&name.as_str())
}

/// Converts `path` (absolute or relative to `root`) into a workspace
/// relative string with `/` separators. Returns `None` when the path lies
/// outside the workspace.
pub fn to_workspace_relative(root: &Path, path: &Path) -> Option<String> {
    let relative = if path.is_absolute() { path.strip_prefix(root).ok()? } else { path };
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_trees_and_tolerates_what_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(tree.join("a/b")).unwrap();
        std::fs::write(tree.join("a/b/file"), "x").unwrap();
        let read_only = tree.join("a/locked");
        std::fs::write(&read_only, "x").unwrap();
        let mut permissions = std::fs::metadata(&read_only).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&read_only, permissions).unwrap();
        remove_all(&tree).unwrap();
        assert!(!tree.exists());
        remove_all(&tree).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn removes_a_link_without_following_it() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep"), "x").unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        std::os::unix::fs::symlink(&outside, tree.join("link")).unwrap();
        remove_all(&tree).unwrap();
        assert!(outside.join("keep").is_file());
    }

    #[test]
    fn relative_paths() {
        let root = std::env::temp_dir().join("ws");
        assert_eq!(to_workspace_relative(&root, &root.join("src").join("main.rs")).unwrap(), "src/main.rs");
        assert_eq!(to_workspace_relative(&root, Path::new("./a/../b.rs")).unwrap(), "b.rs");
        assert!(to_workspace_relative(&root, Path::new("../escape")).is_none());
        assert!(to_workspace_relative(&root, &std::env::temp_dir().join("other")).is_none());
    }

    #[test]
    fn atomic_write_replaces_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("file.txt");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }
}
