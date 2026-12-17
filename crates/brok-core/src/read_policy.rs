//! Read policy: whether a coding agent should read a file in full or take a
//! targeted path instead (ADR 0046, brokspace/brok#623).
//!
//! The policy is advisory. It reads metadata only (size, line count, file
//! type, requested range), never sends content anywhere and never writes.
//! Anything it cannot judge (a missing or unreadable path, a path outside the
//! workspace, a directory) fails open: the decision is [`Decision::Allow`] and
//! the client's own read reports the error.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Version of the JSON contract of [`ReadPolicy`]; additive changes keep it.
pub const READ_POLICY_SCHEMA: u32 = 1;
/// Default size above which a full read is redirected: 64 KiB.
pub const DEFAULT_MAX_BYTES: u64 = 64 * 1024;
/// Default line count above which a full read is redirected.
pub const DEFAULT_MAX_LINES: u64 = 800;
/// Environment variable that turns the policy off when set to `off`, `0` or `false`.
pub const OPT_OUT_ENV: &str = "BROK_READ_POLICY";

/// How the client wants to read the file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadMode {
    /// The whole file.
    #[default]
    Full,
    /// A range (offset and/or limit).
    Range,
    /// A direct read needed for an exact edit or for debugging.
    Edit,
}

/// One read the client is about to make.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
    /// Path as the client gives it, relative to the workspace root or absolute.
    pub path: String,
    /// Read mode; `full` when absent.
    #[serde(default)]
    pub mode: ReadMode,
    /// First line (1-based) of a targeted read.
    #[serde(default)]
    pub offset: Option<u64>,
    /// Lines of a targeted read.
    #[serde(default)]
    pub limit: Option<u64>,
}

/// Thresholds; a full read above either is redirected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Thresholds {
    /// Bytes.
    pub max_bytes: u64,
    /// Lines.
    pub max_lines: u64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self { max_bytes: DEFAULT_MAX_BYTES, max_lines: DEFAULT_MAX_LINES }
    }
}

/// The advice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Read as asked.
    Allow,
    /// Read a range or a symbol instead of the whole file.
    SuggestTargetedRead,
    /// Too large to read usefully: use search or a focused Context Pack.
    SuggestBulkRead,
}

/// Why, as a stable code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The policy is turned off.
    Disabled,
    /// The read has an offset or a limit.
    TargetedRead,
    /// A direct read for an exact edit or debugging.
    EditRead,
    /// Within both thresholds.
    SmallFile,
    /// The path does not exist or cannot be read.
    Unreadable,
    /// Not a regular file.
    NotAFile,
    /// Resolves (possibly through a symlink) outside the workspace.
    OutsideWorkspace,
    /// The path is empty or malformed.
    InvalidInput,
    /// Above a threshold.
    LargeFile,
    /// Far above a threshold (four times or more).
    VeryLargeFile,
}

/// The policy's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadPolicy {
    /// [`READ_POLICY_SCHEMA`].
    pub schema: u32,
    /// The advice.
    pub decision: Decision,
    /// Stable reason code.
    pub reason: Reason,
    /// The reason in words.
    pub message: String,
    /// A concrete next step.
    pub next_action: String,
    /// Always true: no client is forced to follow it.
    pub advisory: bool,
    /// Path as asked.
    pub path: String,
    /// Read mode.
    pub mode: ReadMode,
    /// File size, when known.
    pub bytes: Option<u64>,
    /// Line count, when the file was measured.
    pub lines: Option<u64>,
    /// Lower-case extension, when any.
    pub file_type: Option<String>,
    /// Thresholds applied.
    pub thresholds: Thresholds,
}

/// Whether the environment turns the policy off.
#[must_use]
pub fn disabled_by_env() -> bool {
    std::env::var(OPT_OUT_ENV)
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "false" | "no"))
}

/// Evaluates `req` for the workspace at `root`. Reads metadata and counts
/// lines (of files within the size budget only); never fails.
#[must_use]
pub fn evaluate(root: &Path, req: &ReadRequest, thresholds: Thresholds, enabled: bool) -> ReadPolicy {
    let file_type = Path::new(&req.path).extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
    let mut out = ReadPolicy {
        schema: READ_POLICY_SCHEMA,
        decision: Decision::Allow,
        reason: Reason::SmallFile,
        message: String::new(),
        next_action: "Read the file as asked.".into(),
        advisory: true,
        path: req.path.clone(),
        mode: req.mode,
        bytes: None,
        lines: None,
        file_type,
        thresholds,
    };
    let allow = |mut out: ReadPolicy, reason: Reason, message: &str| {
        out.reason = reason;
        out.message = message.into();
        out
    };
    if !enabled {
        return allow(out, Reason::Disabled, "The read policy is turned off.");
    }
    if req.path.trim().is_empty() || req.path.contains('\0') {
        return allow(out, Reason::InvalidInput, "No usable path was given; nothing to judge.");
    }
    if req.mode == ReadMode::Range || req.offset.is_some() || req.limit.is_some() {
        return allow(out, Reason::TargetedRead, "A targeted read (offset or limit) is always allowed.");
    }
    if req.mode == ReadMode::Edit {
        return allow(out, Reason::EditRead, "A direct read for an exact edit or debugging is allowed.");
    }
    let Some(path) = resolve(root, &req.path) else {
        return allow(
            out,
            Reason::Unreadable,
            "The path does not exist or cannot be read; the client reports the error.",
        );
    };
    if !path.starts_with(root) {
        return allow(
            out,
            Reason::OutsideWorkspace,
            "The path is outside the workspace; the policy does not judge it.",
        );
    }
    let Ok(meta) = std::fs::metadata(&path) else {
        return allow(out, Reason::Unreadable, "The path cannot be read; the client reports the error.");
    };
    if !meta.is_file() {
        return allow(out, Reason::NotAFile, "Not a regular file; the policy does not judge it.");
    }
    let bytes = meta.len();
    out.bytes = Some(bytes);
    // Lines are counted only up to the point where they would decide anything.
    let lines = if bytes > thresholds.max_bytes {
        None
    } else {
        match count_lines(&path) {
            Some(n) => Some(n),
            None => return allow(out, Reason::Unreadable, "The file cannot be read; the client reports the error."),
        }
    };
    out.lines = lines;
    let over_bytes = bytes > thresholds.max_bytes;
    let over_lines = lines.is_some_and(|n| n > thresholds.max_lines);
    if !over_bytes && !over_lines {
        return allow(out, Reason::SmallFile, "The file is within the size and line thresholds.");
    }
    let very = bytes >= thresholds.max_bytes.saturating_mul(4)
        || lines.is_some_and(|n| n >= thresholds.max_lines.saturating_mul(4));
    let size = match lines {
        Some(n) => format!("{bytes} bytes, {n} lines"),
        None => format!("{bytes} bytes"),
    };
    let limits = format!("{} bytes or {} lines", thresholds.max_bytes, thresholds.max_lines);
    if very {
        out.decision = Decision::SuggestBulkRead;
        out.reason = Reason::VeryLargeFile;
        out.message = format!("The file ({size}) is far above the full-read threshold ({limits}).");
        out.next_action = format!(
            "Use `brok search \"<what you need>\"` or `brok pack \"<task>\"` to get the relevant parts, \
             or read a range of {}, with an offset and a limit.",
            req.path
        );
    } else {
        out.decision = Decision::SuggestTargetedRead;
        out.reason = Reason::LargeFile;
        out.message = format!("The file ({size}) is above the full-read threshold ({limits}).");
        out.next_action = format!(
            "Read only the part you need of {} with an offset and a limit, or find the symbol with `brok search`.",
            req.path
        );
    }
    out
}

/// Resolves `path` against `root` and follows symlinks; `None` when it does not exist.
fn resolve(root: &Path, path: &str) -> Option<PathBuf> {
    let p = Path::new(path);
    let joined = if p.is_absolute() { p.to_path_buf() } else { root.join(p) };
    crate::workspace::dunce_canonicalize(&joined).ok()
}

fn count_lines(path: &Path) -> Option<u64> {
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut buf = [0u8; 64 * 1024];
    let (mut lines, mut last) = (0u64, b'\n');
    loop {
        let n = reader.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        lines += buf[..n].iter().filter(|&&b| b == b'\n').count() as u64;
        last = buf[n - 1];
    }
    // A last line without a newline still counts.
    Some(if last == b'\n' { lines } else { lines + 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::workspace::dunce_canonicalize(dir.path()).unwrap();
        (dir, root)
    }

    fn full(path: &str) -> ReadRequest {
        ReadRequest { path: path.into(), ..ReadRequest::default() }
    }

    const T: Thresholds = Thresholds { max_bytes: 1000, max_lines: 10 };

    #[test]
    fn small_file_is_allowed() {
        let (_d, root) = setup();
        std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
        let p = evaluate(&root, &full("a.rs"), T, true);
        assert_eq!((p.decision, p.reason), (Decision::Allow, Reason::SmallFile));
        assert_eq!((p.bytes, p.lines, p.file_type.as_deref()), (Some(10), Some(1), Some("rs")));
    }

    #[test]
    fn line_threshold_boundary() {
        let (_d, root) = setup();
        std::fs::write(root.join("ten.txt"), "x\n".repeat(10)).unwrap();
        std::fs::write(root.join("eleven.txt"), "x\n".repeat(11)).unwrap();
        assert_eq!(evaluate(&root, &full("ten.txt"), T, true).decision, Decision::Allow);
        let p = evaluate(&root, &full("eleven.txt"), T, true);
        assert_eq!((p.decision, p.reason), (Decision::SuggestTargetedRead, Reason::LargeFile));
        assert!(p.next_action.contains("offset"));
    }

    #[test]
    fn byte_threshold_boundary_and_bulk() {
        let (_d, root) = setup();
        std::fs::write(root.join("at.txt"), "x".repeat(1000)).unwrap();
        std::fs::write(root.join("over.txt"), "x".repeat(1001)).unwrap();
        std::fs::write(root.join("huge.txt"), "x".repeat(4000)).unwrap();
        assert_eq!(evaluate(&root, &full("at.txt"), T, true).decision, Decision::Allow);
        assert_eq!(evaluate(&root, &full("over.txt"), T, true).decision, Decision::SuggestTargetedRead);
        let p = evaluate(&root, &full("huge.txt"), T, true);
        assert_eq!((p.decision, p.reason), (Decision::SuggestBulkRead, Reason::VeryLargeFile));
        assert_eq!(p.lines, None);
        assert!(p.next_action.contains("brok search"));
    }

    #[test]
    fn targeted_and_edit_reads_are_allowed() {
        let (_d, root) = setup();
        std::fs::write(root.join("big.txt"), "x\n".repeat(20)).unwrap();
        let ranged = ReadRequest { offset: Some(5), limit: Some(10), ..full("big.txt") };
        assert_eq!(evaluate(&root, &ranged, T, true).reason, Reason::TargetedRead);
        let limit_only = ReadRequest { limit: Some(10), ..full("big.txt") };
        assert_eq!(evaluate(&root, &limit_only, T, true).decision, Decision::Allow);
        let edit = ReadRequest { mode: ReadMode::Edit, ..full("big.txt") };
        assert_eq!(evaluate(&root, &edit, T, true).reason, Reason::EditRead);
    }

    #[test]
    fn missing_invalid_and_disabled_fail_open() {
        let (_d, root) = setup();
        std::fs::create_dir(root.join("dir")).unwrap();
        assert_eq!(evaluate(&root, &full("nope.rs"), T, true).reason, Reason::Unreadable);
        assert_eq!(evaluate(&root, &full(""), T, true).reason, Reason::InvalidInput);
        assert_eq!(evaluate(&root, &full("dir"), T, true).reason, Reason::NotAFile);
        // A Windows path on a Unix host is just a path that does not exist.
        let win = evaluate(&root, &full(r"C:\repo\src\main.rs"), T, true);
        assert_eq!(win.decision, Decision::Allow);
        std::fs::write(root.join("big.txt"), "x\n".repeat(20)).unwrap();
        assert_eq!(evaluate(&root, &full("big.txt"), T, false).reason, Reason::Disabled);
    }

    #[test]
    fn unicode_and_spaces_in_paths() {
        let (_d, root) = setup();
        std::fs::create_dir(root.join("dossiê com espaço")).unwrap();
        std::fs::write(root.join("dossiê com espaço/ação.md"), "é\n".repeat(20)).unwrap();
        let p = evaluate(&root, &full("dossiê com espaço/ação.md"), T, true);
        assert_eq!((p.decision, p.lines), (Decision::SuggestTargetedRead, Some(20)));
        assert_eq!(p.file_type.as_deref(), Some("md"));
    }

    #[test]
    fn absolute_paths_and_escapes() {
        let (_d, root) = setup();
        let (_o, outside) = setup();
        std::fs::write(outside.join("big.txt"), "x\n".repeat(20)).unwrap();
        let abs = outside.join("big.txt").to_string_lossy().into_owned();
        assert_eq!(evaluate(&root, &full(&abs), T, true).reason, Reason::OutsideWorkspace);
        std::fs::create_dir(root.join("sub")).unwrap();
        assert_eq!(evaluate(&root.join("sub"), &full("../x"), T, true).decision, Decision::Allow);
        std::fs::write(root.join("in.txt"), "x\n".repeat(20)).unwrap();
        let abs_in = root.join("in.txt").to_string_lossy().into_owned();
        assert_eq!(evaluate(&root, &full(&abs_in), T, true).decision, Decision::SuggestTargetedRead);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_follow_workspace_rules() {
        let (_d, root) = setup();
        let (_o, outside) = setup();
        std::fs::write(outside.join("big.txt"), "x\n".repeat(20)).unwrap();
        std::fs::write(root.join("big.txt"), "x\n".repeat(20)).unwrap();
        std::os::unix::fs::symlink(outside.join("big.txt"), root.join("escape.txt")).unwrap();
        std::os::unix::fs::symlink(root.join("big.txt"), root.join("inside.txt")).unwrap();
        assert_eq!(evaluate(&root, &full("escape.txt"), T, true).reason, Reason::OutsideWorkspace);
        assert_eq!(evaluate(&root, &full("inside.txt"), T, true).decision, Decision::SuggestTargetedRead);
        std::os::unix::fs::symlink(root.join("gone"), root.join("dangling")).unwrap();
        assert_eq!(evaluate(&root, &full("dangling"), T, true).reason, Reason::Unreadable);
    }

    #[test]
    fn request_json_contract() {
        let r: ReadRequest = serde_json::from_str(r#"{"path":"a b.rs","mode":"range","offset":3,"limit":4}"#).unwrap();
        assert_eq!((r.mode, r.offset, r.limit), (ReadMode::Range, Some(3), Some(4)));
        assert!(serde_json::from_str::<ReadRequest>(r#"{"path":"a","mode":"weird"}"#).is_err());
        let v = serde_json::to_value(evaluate(Path::new("/"), &full(""), T, true)).unwrap();
        for key in ["schema", "decision", "reason", "message", "next_action", "advisory", "thresholds"] {
            assert!(v.get(key).is_some(), "{key}");
        }
        assert_eq!(v["decision"], "allow");
    }
}
