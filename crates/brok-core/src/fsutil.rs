//! Small file system helpers shared by every crate.

use std::io::Write;
use std::path::{Component, Path, PathBuf};

use crate::error::{CoreError, Result};

/// Writes `bytes` to `path` atomically: the data goes to a sibling temporary
/// file that is renamed over the destination, so readers never observe a
/// half-written file and a crash never corrupts the previous version. A link at
/// `path` is replaced, not written through.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| CoreError::io(parent, e))?;
    let file_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut random = [0u8; 4];
    getrandom::fill(&mut random).map_err(|e| CoreError::io(path, std::io::Error::other(e)))?;
    let tmp = parent.join(format!(".{file_name}.{}.tmp", hex::encode(random)));
    // Never a file that is already there: a repository can commit a link under
    // any name it can guess.
    let mut file = create_new(&tmp).map_err(|e| CoreError::io(&tmp, e))?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(|e| CoreError::io(path, e))
}

/// Creates the file `path`, failing when anything is there, a link included.
fn create_new(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().write(true).create_new(true).open(path)
}

/// Creates `path` empty, for a temporary file whose name has to be known. What
/// is there is removed first: a link is never written through.
pub fn create_replacing(path: &Path) -> std::io::Result<std::fs::File> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => create_new(path),
    }
}

/// Fails when `path` is a symbolic link, for a file brok adds to or locks in a
/// folder a repository can put files in.
pub fn not_a_link(path: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err(std::io::Error::other("is a symbolic link, which brok does not write through"));
    }
    Ok(())
}

/// Opens `path` to append to it, creating it if needed. A link is refused.
pub fn open_append(path: &Path) -> std::io::Result<std::fs::File> {
    not_a_link(path)?;
    std::fs::OpenOptions::new().create(true).append(true).open(path)
}

/// Whether `path`, with the links on the way followed as far as it exists, is
/// under `root`.
pub fn leads_inside(root: &Path, path: &Path) -> bool {
    let Ok(root) = std::fs::canonicalize(root) else { return false };
    let existing = path.ancestors().find(|ancestor| ancestor.exists());
    existing.and_then(|existing| std::fs::canonicalize(existing).ok()).is_some_and(|real| real.starts_with(root))
}

/// Fails when `path` is in the project at `root` and a folder on the way to it
/// is a link that leads out of it: a repository can commit one, and what is
/// deleted there is the user's. Paths outside `root`, as the state under the
/// Brokspace home is, pass.
pub fn not_out_of_project(root: &Path, path: &Path) -> std::io::Result<()> {
    if path.starts_with(root) && path.parent().is_some_and(|parent| !leads_inside(root, parent)) {
        return Err(std::io::Error::other(format!(
            "{} is behind a symbolic link that leads out of the project, and brok does not delete there: remove the link",
            path.display()
        )));
    }
    Ok(())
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

/// Recursively copies a directory tree of folders and regular files. A link
/// (`from` itself included) is an error: see [`read_dir_without_links`].
pub fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    refuse_link(from)?;
    std::fs::create_dir_all(to).map_err(|e| CoreError::io(to, e))?;
    for (path, is_dir) in read_dir_without_links(from)? {
        let Some(name) = path.file_name() else { continue };
        let target = to.join(name);
        if is_dir {
            copy_dir(&path, &target)?;
        } else {
            std::fs::copy(&path, &target).map_err(|e| CoreError::io(&target, e))?;
        }
    }
    Ok(())
}

/// Fails when `path` itself is a symbolic link (on Windows, also a junction).
/// A path that does not exist passes: whoever reads it reports that.
pub fn refuse_link(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(refused(
            path,
            "is a link, and links are not followed here: the folder has to hold the files themselves",
        )),
        _ => Ok(()),
    }
}

/// What is directly in `dir`, each with whether it is a folder.
///
/// Anything but a folder or a regular file is an error. Shards and skills are
/// written by others and their files end up in places an agent reads and a
/// repository commits, so following a link would hand on whatever it points to
/// on this machine.
pub fn read_dir_without_links(dir: &Path) -> Result<Vec<(PathBuf, bool)>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| CoreError::io(dir, e))? {
        let entry = entry.map_err(|e| CoreError::io(dir, e))?;
        let path = entry.path();
        // The type of the entry itself, not of what a link points to.
        let kind = entry.file_type().map_err(|e| CoreError::io(&path, e))?;
        if kind.is_symlink() {
            refuse_link(&path)?;
        }
        if !kind.is_dir() && !kind.is_file() {
            return Err(refused(&path, "is not a regular file or a folder (links are not followed here)"));
        }
        entries.push((path, kind.is_dir()));
    }
    Ok(entries)
}

/// Fails unless everything under `dir` is a folder or a regular file.
pub fn refuse_links_under(dir: &Path) -> Result<()> {
    for (path, is_dir) in read_dir_without_links(dir)? {
        if is_dir {
            refuse_links_under(&path)?;
        }
    }
    Ok(())
}

/// The existing path `relative` names under `root`, walked one component at a
/// time so that neither `..`, a drive nor a link on the way leads out of
/// `root`. `root` itself is the caller's choice and is not checked.
pub fn path_without_links(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut path = root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::CurDir => continue,
            Component::Normal(part) if plain_name(&part.to_string_lossy()) => path.push(part),
            _ => return Err(refused(relative, "must name something inside its folder")),
        }
        refuse_link(&path)?;
        std::fs::symlink_metadata(&path).map_err(|e| CoreError::io(&path, e))?;
    }
    Ok(path)
}

/// What is at `path`, a file or folder under `root`, unless it or a folder on
/// the way to it is a symbolic link (on Windows, also a junction), or it is not
/// under `root` at all. This is what a walk that follows no links reaches, for
/// code that is handed one path instead. `root` itself is the caller's choice
/// and is not checked, so a project opened through a link works.
///
/// Unlike [`path_without_links`], any name the file system allows passes: it is
/// for the files of a project, not for names written in a manifest.
pub fn metadata_without_links(root: &Path, path: &Path) -> std::io::Result<std::fs::Metadata> {
    let outside = || std::io::Error::other("is not inside its folder");
    let mut at = root.to_path_buf();
    let mut found = None;
    for component in path.strip_prefix(root).map_err(|_| outside())?.components() {
        let Component::Normal(part) = component else { return Err(outside()) };
        if cfg!(windows) && !plain_name(&part.to_string_lossy()) {
            return Err(outside());
        }
        at.push(part);
        let metadata = std::fs::symlink_metadata(&at)?;
        if metadata.file_type().is_symlink() {
            return Err(std::io::Error::other("is behind a symbolic link, which brok does not follow"));
        }
        found = Some(metadata);
    }
    found.ok_or_else(outside)
}

/// Opens the regular file at `path` under `root` for reading, following no link
/// ([`metadata_without_links`]). What was opened is compared with what is at
/// the path afterwards, so a file that a checkout replaces by a link between
/// the look and the open is not read through it.
pub fn open_without_links(root: &Path, path: &Path) -> std::io::Result<std::fs::File> {
    // Editors save by replacing the file: look again before giving up.
    for _ in 0..3 {
        // Before opening: a pipe would block.
        if !metadata_without_links(root, path)?.is_file() {
            return Err(std::io::Error::other("is not a regular file"));
        }
        let file = std::fs::File::open(path)?;
        if same_file(&file.metadata()?, &metadata_without_links(root, path)?) {
            return Ok(file);
        }
    }
    Err(std::io::Error::other("was replaced while it was being opened"))
}

#[cfg(unix)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

/// The standard library has no file id for Windows yet; the time of creation
/// tells another file apart.
#[cfg(windows)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    b.is_file() && a.creation_time() == b.creation_time()
}

#[cfg(not(any(unix, windows)))]
fn same_file(_: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    b.is_file()
}

/// Windows reads `.. ` as `..`, and `C:` replaces the path it is joined to.
fn plain_name(name: &str) -> bool {
    !name.contains(':') && !name.trim_end_matches(['.', ' ']).is_empty()
}

fn refused(path: &Path, why: &'static str) -> CoreError {
    CoreError::Refused { path: path.to_path_buf(), why }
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
    #[cfg(unix)]
    fn writers_do_not_write_through_links() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join("mine");
        std::fs::write(&mine, "mine").unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let read = |path: &Path| std::fs::read_to_string(path).unwrap();

        // Under the temporary name older versions used, and at the file itself.
        symlink(&mine, project.join(format!(".file.{}.tmp", std::process::id()))).unwrap();
        symlink(&mine, project.join("file")).unwrap();
        write_atomic(&project.join("file"), b"new").unwrap();
        assert_eq!(read(&project.join("file")), "new");
        assert!(std::fs::symlink_metadata(project.join("file")).unwrap().is_file());

        symlink(&mine, project.join("part")).unwrap();
        create_replacing(&project.join("part")).unwrap().write_all(b"new").unwrap();
        assert_eq!(read(&project.join("part")), "new");

        symlink(&mine, project.join("log")).unwrap();
        assert!(open_append(&project.join("log")).is_err());
        symlink(dir.path().join("not-yet"), project.join("dangling")).unwrap();
        assert!(open_append(&project.join("dangling")).is_err());
        assert!(!dir.path().join("not-yet").exists());

        assert_eq!(read(&mine), "mine");
        assert!(leads_inside(&project, &project.join("missing/deeper")));
        symlink(dir.path(), project.join("up")).unwrap();
        assert!(!leads_inside(&project, &project.join("up/missing")));
        assert!(!leads_inside(&project, &project.join("log")));
    }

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
    #[cfg(unix)]
    fn copies_refuse_links_and_special_files() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("private"), "x").unwrap();
        for (name, target) in [("file", outside.join("private")), ("folder", outside.clone())] {
            let tree = dir.path().join(format!("tree-{name}"));
            std::fs::create_dir_all(tree.join("sub")).unwrap();
            std::os::unix::fs::symlink(&target, tree.join("sub/link")).unwrap();
            let copy = dir.path().join(format!("copy-{name}"));
            let error = copy_dir(&tree, &copy).unwrap_err().to_string();
            assert!(error.contains("link"), "{error}");
            assert!(!copy.join("sub/link").exists(), "nothing of the target was copied");
            assert!(refuse_links_under(&tree).is_err());
        }
        // The folder to copy is itself a link.
        std::os::unix::fs::symlink(&outside, dir.path().join("alias")).unwrap();
        assert!(copy_dir(&dir.path().join("alias"), &dir.path().join("copy")).is_err());
        assert!(!dir.path().join("copy").exists());
        // A socket is neither a file nor a folder.
        let tree = dir.path().join("tree-socket");
        std::fs::create_dir_all(&tree).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(tree.join("s")).unwrap();
        assert!(refuse_links_under(&tree).is_err());
    }

    #[test]
    fn paths_stay_inside_their_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
        assert_eq!(path_without_links(dir.path(), Path::new("./a/b")).unwrap(), dir.path().join("a").join("b"));
        assert_eq!(path_without_links(dir.path(), Path::new(".")).unwrap(), dir.path());
        for path in ["..", "a/..", "a/.. ", "...", "/etc", "C:", "a/C:x", "missing"] {
            assert!(path_without_links(dir.path(), Path::new(path)).is_err(), "{path}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("a"), dir.path().join("link")).unwrap();
            assert!(path_without_links(dir.path(), Path::new("link")).is_err());
            assert!(path_without_links(dir.path(), Path::new("link/b")).is_err(), "a link on the way");
        }
    }

    #[test]
    fn opens_only_files_inside_their_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a/file"), "mine").unwrap();
        std::fs::write(dir.path().join("outside"), "theirs").unwrap();
        assert!(open_without_links(&root, &root.join("a/file")).is_ok());
        assert!(metadata_without_links(&root, &root.join("a")).unwrap().is_dir());
        let outside = [root.join("../outside"), root.join("a/../../outside"), dir.path().join("outside"), root.clone()];
        for path in outside.into_iter().chain([root.join("a"), root.join("missing")]) {
            assert!(open_without_links(&root, &path).is_err(), "{}", path.display());
        }
        // Names a manifest may not use, which a project may have.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            std::fs::write(root.join("a/b:c "), "mine").unwrap();
            assert!(open_without_links(&root, &root.join("a/b:c ")).is_ok());
            symlink(dir.path().join("outside"), root.join("out")).unwrap();
            symlink("a/file", root.join("in")).unwrap();
            symlink(dir.path(), root.join("up")).unwrap();
            symlink("a", root.join("alias")).unwrap();
            for path in ["out", "in", "up/outside", "alias/file"] {
                assert!(open_without_links(&root, &root.join(path)).is_err(), "{path}");
            }
            // The folder itself may be reached through a link, as `/var` is on macOS.
            symlink(&root, dir.path().join("project-link")).unwrap();
            let linked = dir.path().join("project-link");
            assert!(open_without_links(&linked, &linked.join("a/file")).is_ok());
        }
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
