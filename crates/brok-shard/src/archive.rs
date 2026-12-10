//! Reading the `.tar.gz` artifact of a Hub package into a folder, without trusting it.
//!
//! The archive is never unpacked by the `tar` crate: every entry is read, checked and written here. Only regular files
//! and directories are accepted; a link, a device, a pipe or a path that leaves the folder, repeats, differs from
//! another only in case, or that a Windows file system would read as something else (a stream `a:b`, a trailing dot)
//! refuses the whole archive. Sizes are counted as the data is produced, so a small file that expands to gigabytes
//! stops at the limit. File modes in the archive are ignored.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use brok_sdk::manifest::MANIFEST_FILE;
use tar::EntryType;

/// What an archive may contain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveLimits {
    /// Bytes of the downloaded (compressed) file.
    pub max_compressed: u64,
    /// Bytes of all files together, expanded.
    pub max_expanded: u64,
    /// Bytes of one file, expanded.
    pub max_file: u64,
    /// Number of files.
    pub max_files: usize,
    /// Components of a path.
    pub max_depth: usize,
    /// Bytes of a path.
    pub max_path: usize,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_compressed: 64 * 1024 * 1024,
            max_expanded: 256 * 1024 * 1024,
            max_file: 128 * 1024 * 1024,
            max_files: 20_000,
            max_depth: 32,
            max_path: 1024,
        }
    }
}

/// A reader that stops with an error after `left` bytes.
struct Capped<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        if read as u64 > self.left {
            return Err(std::io::Error::other("the archive expands past its size limit"));
        }
        self.left -= read as u64;
        Ok(read)
    }
}

/// Why a path in an archive is refused, or `None`.
fn path_problem(raw: &[u8], limits: &ArchiveLimits) -> Option<&'static str> {
    let Ok(path) = std::str::from_utf8(raw) else { return Some("is not valid UTF-8") };
    let path = path.strip_suffix('/').unwrap_or(path);
    if path.is_empty() || path == "." {
        return Some("is empty");
    }
    if raw.len() > limits.max_path {
        return Some("is too long");
    }
    if path.starts_with('/') {
        return Some("is absolute");
    }
    if path.contains('\\') {
        return Some("has a backslash");
    }
    if path.chars().any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*')) {
        return Some("has a character that file systems treat specially");
    }
    let mut depth = 0;
    for component in path.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Some("has an empty, `.` or `..` component");
        }
        if component.ends_with('.') || component.ends_with(' ') {
            return Some("has a component that ends in a dot or a space");
        }
        depth += 1;
    }
    (depth > limits.max_depth).then_some("is nested too deeply")
}

/// Writes the files of the gzip compressed tar `archive` into `dest` (created if needed). Returns the number of files.
pub fn extract_tar_gz(archive: &Path, dest: &Path, limits: &ArchiveLimits) -> Result<usize> {
    let file = std::fs::File::open(archive).with_context(|| format!("opening {}", archive.display()))?;
    let size = file.metadata()?.len();
    ensure!(size <= limits.max_compressed, "the artifact is larger than {} bytes", limits.max_compressed);
    let mut file = file;
    let mut magic = [0u8; 2];
    ensure!(
        file.read_exact(&mut magic).is_ok() && magic == [0x1f, 0x8b],
        "the artifact is not a .tar.gz file (only gzip compressed tar archives are supported)"
    );
    drop(file);
    let file = std::fs::File::open(archive)?;
    let decoder = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(Capped { inner: decoder, left: limits.max_expanded.saturating_add(1024 * 1024) });
    std::fs::create_dir_all(dest)?;

    let mut seen = HashSet::new();
    let mut lowercase = HashSet::new();
    let (mut files, mut total) = (0usize, 0u64);
    for entry in tar.entries().context("reading the archive")? {
        let mut entry = entry.context("reading the archive")?;
        let kind = entry.header().entry_type();
        if matches!(kind, EntryType::XGlobalHeader) {
            continue;
        }
        let raw = entry.path_bytes().into_owned();
        let shown = String::from_utf8_lossy(&raw).into_owned();
        if let Some(problem) = path_problem(&raw, limits) {
            bail!("the artifact holds a path that {problem}: `{shown}`");
        }
        let relative = std::str::from_utf8(&raw)?.trim_end_matches('/').to_owned();
        match kind {
            EntryType::Directory => {
                std::fs::create_dir_all(dest.join(&relative))?;
            }
            EntryType::Regular | EntryType::Continuous => {
                files += 1;
                ensure!(files <= limits.max_files, "the artifact holds more than {} files", limits.max_files);
                ensure!(seen.insert(relative.clone()), "the artifact holds `{shown}` more than once");
                ensure!(
                    lowercase.insert(relative.to_lowercase()),
                    "the artifact holds names that differ only in case (`{shown}`)"
                );
                let target = dest.join(&relative);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut out = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)
                    .with_context(|| format!("writing `{shown}`"))?;
                let copied = std::io::copy(&mut (&mut entry).take(limits.max_file + 1), &mut out)
                    .with_context(|| format!("reading `{shown}`"))?;
                ensure!(copied <= limits.max_file, "`{shown}` is larger than {} bytes", limits.max_file);
                total += copied;
                ensure!(total <= limits.max_expanded, "the artifact expands past {} bytes", limits.max_expanded);
            }
            EntryType::Symlink | EntryType::Link => {
                bail!("the artifact holds a link (`{shown}`): links are never accepted")
            }
            _ => bail!("the artifact holds `{shown}`, which is not a regular file or a directory"),
        }
    }
    Ok(files)
}

/// The folder that holds `shard.json`: `dir` itself, or the only folder in it (npm packages and source tarballs
/// put everything under one top level folder).
pub fn package_root(dir: &Path) -> Result<PathBuf> {
    if dir.join(MANIFEST_FILE).is_file() {
        return Ok(dir.to_path_buf());
    }
    let mut entries = std::fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    if entries.len() == 1 {
        let only = entries.remove(0).path();
        if only.is_dir() && only.join(MANIFEST_FILE).is_file() {
            return Ok(only);
        }
    }
    bail!("the artifact has no {MANIFEST_FILE} at its top level")
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    fn header(kind: EntryType, size: u64) -> tar::Header {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(size);
        header.set_mode(0o644);
        header.set_cksum();
        header
    }

    /// An archive from `(path, kind, content)`, with paths written raw so that bad ones can be made.
    fn build(entries: &[(&str, EntryType, &[u8])]) -> Vec<u8> {
        let mut raw = Vec::new();
        for (path, kind, content) in entries {
            let mut h = header(*kind, content.len() as u64);
            let bytes = path.as_bytes();
            let name = &mut h.as_old_mut().name;
            name.fill(0);
            name[..bytes.len().min(100)].copy_from_slice(&bytes[..bytes.len().min(100)]);
            if matches!(kind, EntryType::Symlink | EntryType::Link) {
                h.set_link_name("target").unwrap();
            }
            h.set_cksum();
            raw.extend_from_slice(h.as_bytes());
            raw.extend_from_slice(content);
            raw.extend(std::iter::repeat_n(0u8, (512 - content.len() % 512) % 512));
        }
        raw.extend(std::iter::repeat_n(0u8, 1024));
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        std::io::Write::write_all(&mut gz, &raw).unwrap();
        gz.finish().unwrap()
    }

    fn extract(entries: &[(&str, EntryType, &[u8])], limits: &ArchiveLimits) -> (tempfile::TempDir, Result<usize>) {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.tgz");
        std::fs::write(&file, build(entries)).unwrap();
        let result = extract_tar_gz(&file, &tmp.path().join("out"), limits);
        (tmp, result)
    }

    const F: EntryType = EntryType::Regular;

    #[test]
    fn regular_files_and_folders_are_written() {
        let (tmp, result) = extract(
            &[("package/", EntryType::Directory, b""), ("package/shard.json", F, b"{}"), ("package/bin/x", F, b"x")],
            &Default::default(),
        );
        assert_eq!(result.unwrap(), 2);
        assert_eq!(std::fs::read(tmp.path().join("out/package/bin/x")).unwrap(), b"x");
        assert_eq!(package_root(&tmp.path().join("out")).unwrap(), tmp.path().join("out/package"));
    }

    #[test]
    fn the_root_is_found_with_and_without_a_top_folder() {
        let (tmp, result) = extract(&[("shard.json", F, b"{}")], &Default::default());
        result.unwrap();
        assert_eq!(package_root(&tmp.path().join("out")).unwrap(), tmp.path().join("out"));
        let (tmp, result) = extract(&[("a/x", F, b"1"), ("b/y", F, b"2")], &Default::default());
        result.unwrap();
        assert!(package_root(&tmp.path().join("out")).is_err());
    }

    #[test]
    fn bad_paths_refuse_the_archive() {
        for bad in ["/etc/passwd", "../evil", "a/../../evil", "a/./b", "a\\b", "a:stream", "dir.", "con\u{7}trol"] {
            let (_tmp, result) = extract(&[(bad, F, b"x")], &Default::default());
            let message = format!("{:#}", result.unwrap_err());
            assert!(message.contains("a path that") || message.contains("more than"), "{bad}: {message}");
        }
    }

    #[test]
    fn links_and_special_files_are_refused() {
        for kind in [EntryType::Symlink, EntryType::Link, EntryType::Fifo, EntryType::Char, EntryType::Block] {
            let (tmp, result) = extract(&[("shard.json", F, b"{}"), ("evil", kind, b"")], &Default::default());
            assert!(result.is_err(), "{kind:?}");
            let _ = tmp;
        }
    }

    #[test]
    fn repeats_and_case_collisions_are_refused() {
        let (_t, result) = extract(&[("a", F, b"1"), ("a", F, b"2")], &Default::default());
        assert!(format!("{:#}", result.unwrap_err()).contains("more than once"));
        let (_t, result) = extract(&[("Readme", F, b"1"), ("README", F, b"2")], &Default::default());
        assert!(format!("{:#}", result.unwrap_err()).contains("differ only in case"));
    }

    #[test]
    fn limits_stop_a_bomb() {
        let limits = ArchiveLimits { max_file: 10, ..Default::default() };
        let (_t, result) = extract(&[("big", F, &[7u8; 11])], &limits);
        assert!(format!("{:#}", result.unwrap_err()).contains("larger than 10"));
        let limits = ArchiveLimits { max_files: 1, ..Default::default() };
        let (_t, result) = extract(&[("a", F, b""), ("b", F, b"")], &limits);
        assert!(format!("{:#}", result.unwrap_err()).contains("more than 1 files"));
        // A small archive that expands to a lot: stopped while it is read.
        let limits = ArchiveLimits { max_expanded: 100_000, max_file: 10_000_000, ..Default::default() };
        let zeros = vec![0u8; 5_000_000];
        let (tmp, result) = extract(&[("zeros", F, &zeros)], &limits);
        assert!(result.is_err());
        assert!(std::fs::metadata(tmp.path().join("a.tgz")).unwrap().len() < 100_000);
        let limits = ArchiveLimits { max_compressed: 10, ..Default::default() };
        let (_t, result) = extract(&[("a", F, b"x")], &limits);
        assert!(format!("{:#}", result.unwrap_err()).contains("larger than 10 bytes"));
    }

    #[test]
    fn only_gzip_is_read() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.zip"), b"PK\x03\x04 not gzip").unwrap();
        let err = extract_tar_gz(&tmp.path().join("a.zip"), &tmp.path().join("out"), &Default::default()).unwrap_err();
        assert!(err.to_string().contains("not a .tar.gz"));
    }
}
