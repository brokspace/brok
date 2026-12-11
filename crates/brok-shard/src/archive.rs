//! Reading the artifact of a Hub package (a `.tar.gz` or a `.zip`) into a folder, without trusting it.
//!
//! The archive is never unpacked by the `tar` or `zip` crate: every entry is read, checked and written here. Only regular files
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

/// Where the entries of an archive are written, and the rules every entry must pass, the same for tar and zip: a path
/// that is safe, a name seen once (also ignoring case), and sizes counted while the data is written.
struct Sink<'a> {
    dest: &'a Path,
    limits: &'a ArchiveLimits,
    seen: HashSet<String>,
    lowercase: HashSet<String>,
    files: usize,
    total: u64,
}

impl<'a> Sink<'a> {
    fn new(dest: &'a Path, limits: &'a ArchiveLimits) -> Result<Self> {
        std::fs::create_dir_all(dest)?;
        Ok(Self { dest, limits, seen: HashSet::new(), lowercase: HashSet::new(), files: 0, total: 0 })
    }

    /// The checked path of an entry, relative and without a trailing slash.
    fn path(&self, raw: &[u8]) -> Result<(String, String)> {
        let shown = String::from_utf8_lossy(raw).into_owned();
        if let Some(problem) = path_problem(raw, self.limits) {
            bail!("the artifact holds a path that {problem}: `{shown}`");
        }
        Ok((std::str::from_utf8(raw)?.trim_end_matches('/').to_owned(), shown))
    }

    fn dir(&self, relative: &str) -> Result<()> {
        std::fs::create_dir_all(self.dest.join(relative))?;
        Ok(())
    }

    /// Writes one regular file from `data`, refusing it past the limits.
    fn file(&mut self, relative: &str, shown: &str, data: &mut dyn Read) -> Result<()> {
        let limits = self.limits;
        self.files += 1;
        ensure!(self.files <= limits.max_files, "the artifact holds more than {} files", limits.max_files);
        ensure!(self.seen.insert(relative.to_owned()), "the artifact holds `{shown}` more than once");
        ensure!(
            self.lowercase.insert(relative.to_lowercase()),
            "the artifact holds names that differ only in case (`{shown}`)"
        );
        let target = self.dest.join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .with_context(|| format!("writing `{shown}`"))?;
        let copied = std::io::copy(&mut data.take(limits.max_file + 1), &mut out)
            .with_context(|| format!("reading `{shown}`"))?;
        ensure!(copied <= limits.max_file, "`{shown}` is larger than {} bytes", limits.max_file);
        self.total += copied;
        ensure!(self.total <= limits.max_expanded, "the artifact expands past {} bytes", limits.max_expanded);
        Ok(())
    }
}

/// Checks the size of the downloaded file and returns its first four bytes.
fn magic(archive: &Path, limits: &ArchiveLimits) -> Result<[u8; 4]> {
    let mut file = std::fs::File::open(archive).with_context(|| format!("opening {}", archive.display()))?;
    let size = file.metadata()?.len();
    ensure!(size <= limits.max_compressed, "the artifact is larger than {} bytes", limits.max_compressed);
    let mut magic = [0u8; 4];
    let _ = file.read(&mut magic)?;
    Ok(magic)
}

/// Whether `magic` starts a zip file (a local file header, or the end record of an empty archive).
fn is_zip(magic: [u8; 4]) -> bool {
    matches!(magic, [b'P', b'K', 3, 4] | [b'P', b'K', 5, 6])
}

/// Writes the files of the artifact `archive` into `dest` (created if needed): a gzip compressed tar (`.tar.gz`,
/// `.tgz`, an npm tarball) or a zip (`.zip`, a wheel, a JAR), told apart by their first bytes and not by the name.
/// Both are read under the same rules. Returns the number of files.
pub fn extract_archive(archive: &Path, dest: &Path, limits: &ArchiveLimits) -> Result<usize> {
    if is_zip(magic(archive, limits)?) {
        extract_zip(archive, dest, limits)
    } else {
        extract_tar_gz(archive, dest, limits)
    }
}

/// Writes the files of the gzip compressed tar `archive` into `dest` (created if needed). Returns the number of files.
pub fn extract_tar_gz(archive: &Path, dest: &Path, limits: &ArchiveLimits) -> Result<usize> {
    ensure!(
        magic(archive, limits)?[..2] == [0x1f, 0x8b],
        "the artifact is not a .tar.gz or .zip file (only gzip compressed tar archives and zip archives are supported)"
    );
    let file = std::fs::File::open(archive)?;
    let decoder = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(Capped { inner: decoder, left: limits.max_expanded.saturating_add(1024 * 1024) });
    let mut sink = Sink::new(dest, limits)?;
    for entry in tar.entries().context("reading the archive")? {
        let mut entry = entry.context("reading the archive")?;
        let kind = entry.header().entry_type();
        if matches!(kind, EntryType::XGlobalHeader) {
            continue;
        }
        let raw = entry.path_bytes().into_owned();
        let (relative, shown) = sink.path(&raw)?;
        match kind {
            EntryType::Directory => sink.dir(&relative)?,
            EntryType::Regular | EntryType::Continuous => sink.file(&relative, &shown, &mut entry)?,
            EntryType::Symlink | EntryType::Link => {
                bail!("the artifact holds a link (`{shown}`): links are never accepted")
            }
            _ => bail!("the artifact holds `{shown}`, which is not a regular file or a directory"),
        }
    }
    Ok(sink.files)
}

/// The type bits of a Unix mode (`S_IFMT`).
const S_IFMT: u32 = 0o170_000;
const S_IFREG: u32 = 0o100_000;
const S_IFDIR: u32 = 0o040_000;

/// Writes the files of the zip `archive` into `dest` (created if needed). Returns the number of files.
///
/// The central directory says what is in the archive, and every entry goes through the rules of the tar reader (paths,
/// repeats, case, limits) and these: no encrypted entry, no entry that is not a plain file or folder (a link or a
/// device in the Unix mode of the entry), only the stored and deflate methods, no entry that shares bytes with
/// another (a zip bomb made of one block listed many times), a local header that says what the central directory
/// says, and a declared size that is checked against the bytes that come out, not trusted.
pub fn extract_zip(archive: &Path, dest: &Path, limits: &ArchiveLimits) -> Result<usize> {
    use zip::CompressionMethod::{Deflated, Stored};
    ensure!(
        is_zip(magic(archive, limits)?),
        "the artifact is not a .tar.gz or .zip file (only gzip compressed tar archives and zip archives are supported)"
    );
    let file = std::fs::File::open(archive)?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|e| anyhow::anyhow!("the artifact is not a readable zip file: {e}"))?;
    ensure!(zip.len() <= limits.max_files, "the artifact holds more than {} files", limits.max_files);
    ensure!(!zip.has_duplicate_names(), "the artifact holds a name more than once");
    ensure!(
        !zip.has_overlapping_entries().map_err(|e| anyhow::anyhow!("the artifact is not a readable zip file: {e}"))?,
        "the artifact holds entries that share bytes: refused as a zip bomb"
    );
    let mut sink = Sink::new(dest, limits)?;
    let mut declared = 0u64;
    for index in 0..zip.len() {
        // The entry as the central directory describes it, without reading any data yet.
        let (raw, is_dir, encrypted, link, mode, method, size) = {
            let entry =
                zip.by_index_raw(index).map_err(|e| anyhow::anyhow!("the artifact is not a readable zip file: {e}"))?;
            (
                entry.name_raw().to_vec(),
                entry.name_raw().ends_with(b"/"),
                entry.encrypted(),
                entry.is_symlink(),
                entry.unix_mode(),
                entry.compression(),
                entry.size(),
            )
        };
        let (relative, shown) = sink.path(&raw)?;
        ensure!(!encrypted, "the artifact holds an encrypted entry (`{shown}`): encrypted archives are never accepted");
        ensure!(!link, "the artifact holds a link (`{shown}`): links are never accepted");
        if let Some(mode) = mode {
            let kind = mode & S_IFMT;
            ensure!(
                kind == 0 || kind == S_IFREG || kind == S_IFDIR,
                "the artifact holds `{shown}`, which is not a regular file or a directory"
            );
        }
        ensure!(
            matches!(method, Stored | Deflated),
            "the artifact holds `{shown}` with a compression method that is not accepted (only stored and deflate)"
        );
        declared = declared.saturating_add(size);
        ensure!(declared <= limits.max_expanded, "the artifact expands past {} bytes", limits.max_expanded);
        if is_dir {
            ensure!(size == 0, "the folder `{shown}` holds data");
            sink.dir(&relative)?;
            continue;
        }
        ensure!(size <= limits.max_file, "`{shown}` is larger than {} bytes", limits.max_file);
        let options = zip::read::ZipReadOptions::new().enforce_header_consistency(true);
        let mut entry = zip
            .by_index_with_options(index, options)
            .map_err(|e| anyhow::anyhow!("the entry `{shown}` cannot be read: {e}"))?;
        sink.file(&relative, &shown, &mut entry)?;
    }
    Ok(sink.files)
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
    fn only_gzip_or_zip_is_read() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.bin"), b"\x7fELF not an archive").unwrap();
        for read in [extract_tar_gz, extract_zip, extract_archive] {
            let err = read(&tmp.path().join("a.bin"), &tmp.path().join("out"), &Default::default()).unwrap_err();
            assert!(err.to_string().contains("not a .tar.gz or .zip"), "{err}");
        }
    }

    // ---- zip ----

    use std::io::{Cursor, Write};
    use zip::CompressionMethod;
    use zip::write::{SimpleFileOptions, ZipWriter};

    fn options(method: CompressionMethod) -> SimpleFileOptions {
        SimpleFileOptions::default().compression_method(method).unix_permissions(0o644)
    }

    /// A zip from `(path, content)`; a path that ends in `/` is a folder.
    fn zip_of(entries: &[(&str, &[u8])], method: CompressionMethod) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (path, content) in entries {
            if path.ends_with('/') {
                writer.add_directory(*path, options(method)).unwrap();
            } else {
                writer.start_file(*path, options(method)).unwrap();
                writer.write_all(content).unwrap();
            }
        }
        writer.finish().unwrap().into_inner()
    }

    fn extract_zip_bytes(bytes: &[u8], limits: &ArchiveLimits) -> (tempfile::TempDir, Result<usize>) {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.zip");
        std::fs::write(&file, bytes).unwrap();
        let result = extract_archive(&file, &tmp.path().join("out"), limits);
        (tmp, result)
    }

    fn message(result: Result<usize>) -> String {
        format!("{:#}", result.unwrap_err())
    }

    /// Says in every central directory entry that the archive was made on Unix, where the mode in the external
    /// attributes means something (the writer says DOS on Windows, and a DOS entry has no link or device).
    fn made_on_unix(bytes: &mut [u8]) {
        for at in 0..bytes.len().saturating_sub(10) {
            if bytes[at..at + 4] == [b'P', b'K', 1, 2] {
                bytes[at + 5] = 3;
            }
        }
    }

    /// Sets bit 0 of the general purpose flag (encrypted) in the local and central headers.
    fn mark_encrypted(bytes: &mut [u8]) {
        for at in 0..bytes.len().saturating_sub(10) {
            if bytes[at..at + 4] == [b'P', b'K', 3, 4] {
                bytes[at + 6] |= 1;
            } else if bytes[at..at + 4] == [b'P', b'K', 1, 2] {
                bytes[at + 8] |= 1;
            }
        }
    }

    #[test]
    fn zip_files_and_folders_are_written_stored_or_deflated() {
        for method in [CompressionMethod::Stored, CompressionMethod::Deflated] {
            let bytes =
                zip_of(&[("package/", b""), ("package/shard.json", b"{}"), ("package/bin/x", b"xxxxxxxx")], method);
            let (tmp, result) = extract_zip_bytes(&bytes, &Default::default());
            assert_eq!(result.unwrap(), 2, "{method:?}");
            assert_eq!(std::fs::read(tmp.path().join("out/package/bin/x")).unwrap(), b"xxxxxxxx");
            assert_eq!(package_root(&tmp.path().join("out")).unwrap(), tmp.path().join("out/package"));
        }
        // Folders may be left out of the archive: the files make them.
        let (tmp, result) =
            extract_zip_bytes(&zip_of(&[("a/b/c.txt", b"1")], CompressionMethod::Deflated), &Default::default());
        assert_eq!(result.unwrap(), 1);
        assert!(tmp.path().join("out/a/b/c.txt").is_file());
    }

    #[test]
    fn a_zip_written_as_a_stream_with_data_descriptors_is_read() {
        let mut writer = ZipWriter::new_stream(Vec::new());
        writer.start_file("shard.json", options(CompressionMethod::Deflated)).unwrap();
        writer.write_all(b"{\"name\":\"x\"}").unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let (tmp, result) = extract_zip_bytes(&bytes, &Default::default());
        assert_eq!(result.unwrap(), 1);
        assert_eq!(std::fs::read(tmp.path().join("out/shard.json")).unwrap(), b"{\"name\":\"x\"}");
    }

    #[test]
    fn bad_zip_paths_refuse_the_archive() {
        for bad in ["/etc/passwd", "../evil", "a/../../evil", "a/./b", "a\\b", "a:stream", "dir.", "con\u{7}trol"] {
            let (tmp, result) =
                extract_zip_bytes(&zip_of(&[(bad, b"x")], CompressionMethod::Stored), &Default::default());
            let message = message(result);
            assert!(message.contains("a path that"), "{bad}: {message}");
            assert!(!tmp.path().join("evil").exists() && !tmp.path().join("out/evil").exists());
        }
    }

    #[test]
    fn zip_links_and_special_files_are_refused() {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer.start_file("shard.json", options(CompressionMethod::Stored)).unwrap();
        writer.write_all(b"{}").unwrap();
        writer.add_symlink("evil", "/etc/passwd", options(CompressionMethod::Stored)).unwrap();
        let mut bytes = writer.finish().unwrap().into_inner();
        made_on_unix(&mut bytes);
        let (tmp, result) = extract_zip_bytes(&bytes, &Default::default());
        assert!(message(result).contains("link"));
        assert!(!tmp.path().join("out/evil").exists());
        // A device or a pipe, by the Unix mode of the entry.
        for mode in [0o020_644u32, 0o060_644, 0o010_644, 0o140_644] {
            let mut bytes = zip_of(&[("dev", b"")], CompressionMethod::Stored);
            let at = (0..bytes.len() - 4).find(|&i| bytes[i..i + 4] == [b'P', b'K', 1, 2]).unwrap();
            // The external attributes of the central directory entry hold the Unix mode in their upper half.
            bytes[at + 38..at + 42].copy_from_slice(&(mode << 16).to_le_bytes());
            made_on_unix(&mut bytes);
            let (_t, result) = extract_zip_bytes(&bytes, &Default::default());
            assert!(message(result).contains("not a regular file"), "{mode:o}");
        }
    }

    #[test]
    fn encrypted_entries_are_refused() {
        let mut bytes = zip_of(&[("shard.json", b"{}")], CompressionMethod::Stored);
        mark_encrypted(&mut bytes);
        let (tmp, result) = extract_zip_bytes(&bytes, &Default::default());
        assert!(message(result).contains("encrypted"));
        assert!(!tmp.path().join("out/shard.json").exists());
    }

    #[test]
    fn zip_repeats_and_case_collisions_are_refused() {
        // Two entries with one name: the central directory lists it twice.
        let bytes = zip_of(&[("a", b"1"), ("b", b"2")], CompressionMethod::Stored);
        let mut patched = bytes.clone();
        let mut positions = (0..patched.len() - 4).filter(|&i| patched[i..i + 4] == [b'P', b'K', 1, 2]);
        let (first, second) = (positions.next().unwrap(), positions.next().unwrap());
        // The name is at 46 bytes into a central directory header: make the second one `a` like the first.
        patched[second + 46] = patched[first + 46];
        let (_t, result) = extract_zip_bytes(&patched, &Default::default());
        assert!(message(result).contains("more than once"));
        let (_t, result) = extract_zip_bytes(
            &zip_of(&[("Readme", b"1"), ("README", b"2")], CompressionMethod::Stored),
            &Default::default(),
        );
        assert!(message(result).contains("differ only in case"));
    }

    #[test]
    fn zip_limits_stop_a_bomb() {
        let limits = ArchiveLimits { max_file: 10, ..Default::default() };
        let (_t, result) = extract_zip_bytes(&zip_of(&[("big", &[7u8; 11])], CompressionMethod::Deflated), &limits);
        assert!(message(result).contains("larger than 10"));
        let limits = ArchiveLimits { max_files: 1, ..Default::default() };
        let (_t, result) = extract_zip_bytes(&zip_of(&[("a", b""), ("b", b"")], CompressionMethod::Stored), &limits);
        assert!(message(result).contains("more than 1 files"));
        // A small archive that expands to a lot is refused from its declared sizes, before anything is written.
        let limits = ArchiveLimits { max_expanded: 100_000, max_file: 10_000_000, ..Default::default() };
        let zeros = vec![0u8; 5_000_000];
        let bytes = zip_of(&[("zeros", &zeros)], CompressionMethod::Deflated);
        assert!(bytes.len() < 100_000);
        let (tmp, result) = extract_zip_bytes(&bytes, &limits);
        assert!(result.is_err());
        assert!(
            !tmp.path().join("out/zeros").exists()
                || std::fs::metadata(tmp.path().join("out/zeros")).unwrap().len() <= 100_000
        );
        let limits = ArchiveLimits { max_compressed: 10, ..Default::default() };
        let (_t, result) = extract_zip_bytes(&zip_of(&[("a", b"x")], CompressionMethod::Stored), &limits);
        assert!(message(result).contains("larger than 10 bytes"));
    }

    #[test]
    fn a_zip_that_lies_about_its_sizes_is_stopped_by_what_comes_out() {
        // The sizes in the central directory say 4 bytes; the data inflates to a million. Whatever the reader makes
        // of the lie, the file that is written stays within the limit and the archive is refused.
        let zeros = vec![0u8; 1_000_000];
        let mut bytes = zip_of(&[("zeros", &zeros)], CompressionMethod::Deflated);
        for at in 0..bytes.len() - 4 {
            if bytes[at..at + 4] == [b'P', b'K', 1, 2] {
                bytes[at + 24..at + 28].copy_from_slice(&4u32.to_le_bytes());
            }
            if bytes[at..at + 4] == [b'P', b'K', 3, 4] {
                bytes[at + 22..at + 26].copy_from_slice(&4u32.to_le_bytes());
            }
        }
        let limits = ArchiveLimits { max_file: 1000, ..Default::default() };
        let (tmp, result) = extract_zip_bytes(&bytes, &limits);
        assert!(result.is_err());
        let written = std::fs::metadata(tmp.path().join("out/zeros")).map(|m| m.len()).unwrap_or(0);
        assert!(written <= 1001, "{written}");
    }

    #[test]
    fn entries_that_share_bytes_are_refused() {
        // Two central directory entries that point at the same local header.
        let bytes = zip_of(&[("a", b"hello"), ("b", b"world")], CompressionMethod::Stored);
        let mut patched = bytes.clone();
        let mut positions = (0..patched.len() - 4).filter(|&i| patched[i..i + 4] == [b'P', b'K', 1, 2]);
        let (first, second) = (positions.next().unwrap(), positions.next().unwrap());
        let offset: [u8; 4] = patched[first + 42..first + 46].try_into().unwrap();
        patched[second + 42..second + 46].copy_from_slice(&offset);
        let (_t, result) = extract_zip_bytes(&patched, &Default::default());
        assert!(result.is_err());
    }

    #[test]
    fn a_broken_zip_is_refused_with_a_message() {
        let mut bytes = zip_of(&[("shard.json", b"{}")], CompressionMethod::Stored);
        bytes.truncate(bytes.len() - 10);
        let (_t, result) = extract_zip_bytes(&bytes, &Default::default());
        assert!(message(result).contains("not a readable zip"));
    }

    #[test]
    fn zip_compression_methods_other_than_stored_and_deflate_are_refused() {
        let mut bytes = zip_of(&[("a", b"hello")], CompressionMethod::Stored);
        // Method 12 (bzip2) in the central and the local header.
        for at in 0..bytes.len() - 4 {
            if bytes[at..at + 4] == [b'P', b'K', 1, 2] {
                bytes[at + 10] = 12;
            }
            if bytes[at..at + 4] == [b'P', b'K', 3, 4] {
                bytes[at + 8] = 12;
            }
        }
        let (tmp, result) = extract_zip_bytes(&bytes, &Default::default());
        assert!(result.is_err());
        assert!(!tmp.path().join("out/a").exists());
    }
}
