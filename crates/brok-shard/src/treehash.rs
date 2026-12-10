//! The canonical tree hash, format `tree-v1`: a digest of the files of a directory that does not depend on the
//! platform, the order the file system lists them in, or how an archive was built.
//!
//! The format is specified in `docs/tree-hash.md` of the public `brokspace/brok-shard-check` repository, and pinned by
//! its `vectors/tree-hash-v1.json`, which `tests/vectors/` here copies and `tests/tree_hash_vectors.rs` runs: this
//! module and that crate must give the same digest for every vector. In short:
//!
//! ```text
//! stream = "brok-tree-v1\0" || u64be(N) || record(1) || ... || record(N)
//! record = u64be(len(path)) || path || u64be(len(content)) || sha256(content)
//! digest = "tree-v1:sha256:" || hex(sha256(stream))
//! ```
//!
//! Records are the regular files, sorted by path bytes. A symbolic link or any other kind of entry has no digest: it
//! is an error, never followed. The tree hash is not the artifact digest (the SHA-256 of the bytes of a downloaded
//! file): a different prefix keeps the two apart.

use std::fmt;
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

/// Name of the format, which is the prefix of every digest it produces.
pub const FORMAT: &str = "tree-v1";

/// Domain separation bytes at the start of the hashed stream.
const MAGIC: &[u8] = b"brok-tree-v1\0";

/// The only name excluded from a tree, at its root: version control metadata is not part of a package.
pub const EXCLUDED_ROOT_NAME: &str = ".git";

/// What can go wrong. The code is stable and is what the test vectors name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TreeError {
    /// A symbolic link, junction, device, socket or other entry that is not a regular file or directory.
    #[error("`{path}` is not a regular file or directory (links are never followed)")]
    UnsupportedEntry {
        /// Relative path of the entry.
        path: String,
    },
    /// A path that cannot be normalized: absolute, `.` or `..`, empty component, backslash, control character, not UTF-8.
    #[error("invalid path `{path}`: {reason}")]
    InvalidPath {
        /// The path as given (lossy for bytes that are not UTF-8).
        path: String,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// The same normalized path twice.
    #[error("`{path}` appears more than once")]
    DuplicatePath {
        /// The repeated path.
        path: String,
    },
    /// A path that is a file and also a directory of other paths.
    #[error("`{path}` is a file and also holds other files")]
    PathConflict {
        /// The file that is used as a directory.
        path: String,
    },
    /// A limit of [`Limits`] was reached.
    #[error("limit exceeded: {what}")]
    LimitExceeded {
        /// Which limit.
        what: String,
    },
    /// Reading the tree failed.
    #[error("cannot read `{path}`: {message}")]
    Io {
        /// The path being read.
        path: String,
        /// The error of the operating system.
        message: String,
    },
}

impl TreeError {
    /// The stable code of the error: `unsupported_entry`, `invalid_path`, `duplicate_path`, `path_conflict`,
    /// `limit_exceeded` or `io`.
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedEntry { .. } => "unsupported_entry",
            Self::InvalidPath { .. } => "invalid_path",
            Self::DuplicatePath { .. } => "duplicate_path",
            Self::PathConflict { .. } => "path_conflict",
            Self::LimitExceeded { .. } => "limit_exceeded",
            Self::Io { .. } => "io",
        }
    }
}

/// Bounds for hashing untrusted input. They are not part of the format: a tree within the limits has the same digest
/// whatever they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Most files.
    pub max_files: usize,
    /// Largest file, in bytes.
    pub max_file_bytes: u64,
    /// Total of all files, in bytes.
    pub max_total_bytes: u64,
    /// Deepest path, in components.
    pub max_depth: usize,
    /// Longest path, in bytes.
    pub max_path_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_files: 20_000,
            max_file_bytes: 256 * 1024 * 1024,
            max_total_bytes: 1024 * 1024 * 1024,
            max_depth: 32,
            max_path_bytes: 1024,
        }
    }
}

/// What an entry of a tree is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A regular file: part of the digest.
    File,
    /// A directory: only checked, never hashed. Empty directories are not part of a tree.
    Dir,
    /// A symbolic link: refused.
    Symlink,
    /// A device, socket, FIFO, junction or anything else that is not a file or a directory: refused.
    Other,
}

/// One entry of a tree held in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Relative path with `/` separators.
    pub path: Vec<u8>,
    /// What it is.
    pub kind: Kind,
    /// The content of a file; empty for the other kinds.
    pub content: Vec<u8>,
}

impl Entry {
    /// A regular file.
    pub fn file(path: &str, content: &[u8]) -> Self {
        Self { path: path.as_bytes().to_vec(), kind: Kind::File, content: content.to_vec() }
    }
}

/// A tree hash: the digest and what went into it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeDigest {
    sha256: [u8; 32],
    files: usize,
    bytes: u64,
}

impl TreeDigest {
    /// The raw SHA-256 of the stream.
    pub fn sha256(&self) -> &[u8; 32] {
        &self.sha256
    }

    /// Number of files hashed.
    pub fn files(&self) -> usize {
        self.files
    }

    /// Total size of the files hashed, in bytes.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl fmt::Display for TreeDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{FORMAT}:sha256:{}", hex::encode(self.sha256))
    }
}

/// Checks and normalizes one path given with `/` separators. Returns it unchanged when it is valid.
fn validate_path(raw: &[u8], limits: &Limits) -> Result<String, TreeError> {
    let shown = || String::from_utf8_lossy(raw).into_owned();
    let invalid = |reason| TreeError::InvalidPath { path: shown(), reason };
    let Ok(path) = std::str::from_utf8(raw) else { return Err(invalid("not valid UTF-8")) };
    if path.is_empty() {
        return Err(invalid("empty"));
    }
    if raw.len() > limits.max_path_bytes {
        return Err(TreeError::LimitExceeded {
            what: format!("a path is longer than {} bytes", limits.max_path_bytes),
        });
    }
    if path.starts_with('/') {
        return Err(invalid("absolute"));
    }
    if path.contains('\\') {
        return Err(invalid("contains a backslash"));
    }
    if path.chars().any(char::is_control) {
        return Err(invalid("contains a control character"));
    }
    let mut depth = 0;
    for component in path.split('/') {
        match component {
            "" => return Err(invalid("has an empty component")),
            "." | ".." => return Err(invalid("has a `.` or `..` component")),
            _ => depth += 1,
        }
    }
    if depth > limits.max_depth {
        return Err(TreeError::LimitExceeded {
            what: format!("a path is deeper than {} components", limits.max_depth),
        });
    }
    Ok(path.to_owned())
}

/// Whether a path is the root `.git` entry or inside it: excluded from every tree.
fn excluded(path: &str) -> bool {
    path == EXCLUDED_ROOT_NAME || path.strip_prefix(EXCLUDED_ROOT_NAME).is_some_and(|rest| rest.starts_with('/'))
}

/// Collects the files of a tree, one at a time, then hashes them in canonical order.
struct Builder {
    limits: Limits,
    /// path, sha256 of content, size.
    files: Vec<(String, [u8; 32], u64)>,
    dirs: std::collections::HashSet<String>,
    total: u64,
}

impl Builder {
    fn new(limits: Limits) -> Self {
        Self { limits, files: Vec::new(), dirs: std::collections::HashSet::new(), total: 0 }
    }

    /// Records an entry. `content` is read only for a regular file.
    fn add(&mut self, raw_path: &[u8], kind: Kind, content: &mut dyn Read) -> Result<(), TreeError> {
        let path = validate_path(raw_path, &self.limits)?;
        if excluded(&path) {
            return Ok(());
        }
        match kind {
            Kind::Symlink | Kind::Other => Err(TreeError::UnsupportedEntry { path }),
            Kind::Dir => {
                self.dirs.insert(path);
                Ok(())
            }
            Kind::File => {
                if self.files.len() >= self.limits.max_files {
                    return Err(TreeError::LimitExceeded {
                        what: format!("more than {} files", self.limits.max_files),
                    });
                }
                let (digest, size) = hash_reader(content, &path, &self.limits, self.total)?;
                self.total += size;
                self.files.push((path, digest, size));
                Ok(())
            }
        }
    }

    fn finish(mut self) -> Result<TreeDigest, TreeError> {
        self.files.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        for pair in self.files.windows(2) {
            if pair[0].0 == pair[1].0 {
                return Err(TreeError::DuplicatePath { path: pair[0].0.clone() });
            }
        }
        // A file is a directory of nothing else: no path may continue another file's path after a `/`.
        for (path, ..) in &self.files {
            let prefix = format!("{path}/");
            let conflict = self.files.binary_search_by(|(other, ..)| {
                if other.as_bytes().starts_with(prefix.as_bytes()) {
                    std::cmp::Ordering::Equal
                } else {
                    other.as_bytes().cmp(prefix.as_bytes())
                }
            });
            if conflict.is_ok() || self.dirs.contains(path) {
                return Err(TreeError::PathConflict { path: path.clone() });
            }
        }
        let mut hasher = Sha256::new();
        hasher.update(MAGIC);
        hasher.update((self.files.len() as u64).to_be_bytes());
        for (path, digest, size) in &self.files {
            hasher.update((path.len() as u64).to_be_bytes());
            hasher.update(path.as_bytes());
            hasher.update(size.to_be_bytes());
            hasher.update(digest);
        }
        Ok(TreeDigest { sha256: hasher.finalize().into(), files: self.files.len(), bytes: self.total })
    }
}

/// SHA-256 and length of a stream, within the limits.
fn hash_reader(
    reader: &mut dyn Read,
    path: &str,
    limits: &Limits,
    total_so_far: u64,
) -> Result<([u8; 32], u64), TreeError> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let read =
            reader.read(&mut buffer).map_err(|e| TreeError::Io { path: path.to_owned(), message: e.to_string() })?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > limits.max_file_bytes {
            return Err(TreeError::LimitExceeded {
                what: format!("`{path}` is larger than {} bytes", limits.max_file_bytes),
            });
        }
        if total_so_far + size > limits.max_total_bytes {
            return Err(TreeError::LimitExceeded {
                what: format!("the files are larger than {} bytes in total", limits.max_total_bytes),
            });
        }
        hasher.update(&buffer[..read]);
    }
    Ok((hasher.finalize().into(), size))
}

/// Hashes entries held in memory, in any order.
pub fn hash_entries<I>(entries: I, limits: &Limits) -> Result<TreeDigest, TreeError>
where
    I: IntoIterator<Item = Entry>,
{
    let mut builder = Builder::new(*limits);
    for entry in entries {
        builder.add(&entry.path, entry.kind, &mut entry.content.as_slice())?;
    }
    builder.finish()
}

/// Hashes the files below `root`. Links are never followed: one anywhere in the tree (outside the excluded root
/// `.git`) is an error.
pub fn hash_dir(root: &Path, limits: &Limits) -> Result<TreeDigest, TreeError> {
    let mut builder = Builder::new(*limits);
    walk(root, "", &mut builder, 0)?;
    builder.finish()
}

fn walk(dir: &Path, prefix: &str, builder: &mut Builder, depth: usize) -> Result<(), TreeError> {
    let io =
        |path: &Path, e: std::io::Error| TreeError::Io { path: path.display().to_string(), message: e.to_string() };
    if depth > builder.limits.max_depth {
        return Err(TreeError::LimitExceeded {
            what: format!("a path is deeper than {} components", builder.limits.max_depth),
        });
    }
    for entry in std::fs::read_dir(dir).map_err(|e| io(dir, e))? {
        let entry = entry.map_err(|e| io(dir, e))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Err(TreeError::InvalidPath {
                path: format!("{prefix}{}", name.to_string_lossy()),
                reason: "not valid UTF-8",
            });
        };
        let relative = format!("{prefix}{name}");
        if depth == 0 && name == EXCLUDED_ROOT_NAME {
            continue;
        }
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path).map_err(|e| io(&path, e))?;
        let file_type = meta.file_type();
        if is_link(&meta) {
            return Err(TreeError::UnsupportedEntry { path: relative });
        }
        if file_type.is_dir() {
            builder.add(relative.as_bytes(), Kind::Dir, &mut std::io::empty())?;
            walk(&path, &format!("{relative}/"), builder, depth + 1)?;
        } else if file_type.is_file() {
            let mut file = std::fs::File::open(&path).map_err(|e| io(&path, e))?;
            builder.add(relative.as_bytes(), Kind::File, &mut file)?;
        } else {
            return Err(TreeError::UnsupportedEntry { path: relative });
        }
    }
    Ok(())
}

/// Symbolic links, and on Windows every reparse point (junctions included).
pub(crate) fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(entries: Vec<Entry>) -> Result<String, TreeError> {
        hash_entries(entries, &Limits::default()).map(|d| d.to_string())
    }

    #[test]
    fn order_of_the_input_does_not_matter() {
        let a = digest(vec![Entry::file("a", b"1"), Entry::file("b/c", b"2")]).unwrap();
        let b = digest(vec![Entry::file("b/c", b"2"), Entry::file("a", b"1")]).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn framing_is_unambiguous() {
        let one = digest(vec![Entry::file("ab", b"c")]).unwrap();
        let two = digest(vec![Entry::file("a", b"bc")]).unwrap();
        assert_ne!(one, two);
    }

    #[test]
    fn line_endings_are_content() {
        let lf = digest(vec![Entry::file("a", b"x\n")]).unwrap();
        let crlf = digest(vec![Entry::file("a", b"x\r\n")]).unwrap();
        assert_ne!(lf, crlf);
    }

    #[test]
    fn root_git_is_excluded_and_nested_is_not() {
        let plain = digest(vec![Entry::file("a", b"1")]).unwrap();
        let with_git = digest(vec![Entry::file("a", b"1"), Entry::file(".git/config", b"x")]).unwrap();
        assert_eq!(plain, with_git);
        let nested = digest(vec![Entry::file("a", b"1"), Entry::file("sub/.git/config", b"x")]).unwrap();
        assert_ne!(plain, nested);
    }

    #[test]
    fn refused_trees() {
        let link = Entry { path: b"l".to_vec(), kind: Kind::Symlink, content: Vec::new() };
        assert_eq!(digest(vec![link]).unwrap_err().code(), "unsupported_entry");
        for bad in ["/abs", "a/../b", "a//b", "a\\b", "", "./a", "a/"] {
            assert_eq!(digest(vec![Entry::file(bad, b"")]).unwrap_err().code(), "invalid_path", "{bad}");
        }
        assert_eq!(digest(vec![Entry::file("a", b""), Entry::file("a", b"")]).unwrap_err().code(), "duplicate_path");
        assert_eq!(digest(vec![Entry::file("a", b""), Entry::file("a/b", b"")]).unwrap_err().code(), "path_conflict");
    }

    #[test]
    fn limits_apply() {
        let limits = Limits { max_files: 1, ..Limits::default() };
        let err = hash_entries(vec![Entry::file("a", b""), Entry::file("b", b"")], &limits).unwrap_err();
        assert_eq!(err.code(), "limit_exceeded");
        let limits = Limits { max_file_bytes: 2, ..Limits::default() };
        assert!(hash_entries(vec![Entry::file("a", b"abc")], &limits).is_err());
    }

    #[test]
    fn a_directory_and_the_same_entries_in_memory_agree() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("sub/deeper")).unwrap();
        std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
        std::fs::write(tmp.path().join(".git/HEAD"), b"ref").unwrap();
        std::fs::write(tmp.path().join("a.txt"), b"hello").unwrap();
        std::fs::write(tmp.path().join("sub/deeper/b.txt"), b"world").unwrap();
        std::fs::create_dir(tmp.path().join("empty")).unwrap();
        let on_disk = hash_dir(tmp.path(), &Limits::default()).unwrap();
        let in_memory = hash_entries(
            vec![Entry::file("sub/deeper/b.txt", b"world"), Entry::file("a.txt", b"hello")],
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(on_disk, in_memory);
        assert_eq!((on_disk.files(), on_disk.bytes()), (2, 10));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_a_directory_is_refused_and_never_followed() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a"), b"1").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", tmp.path().join("l")).unwrap();
        assert_eq!(hash_dir(tmp.path(), &Limits::default()).unwrap_err().code(), "unsupported_entry");
    }
}
