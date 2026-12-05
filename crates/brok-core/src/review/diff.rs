//! The files and lines a unified diff touches, as `git diff` prints it.
//!
//! Only what locations are checked against: which files changed, how, and
//! which line ranges of the new side each hunk covers. Callers run git with
//! `--no-color --no-ext-diff --src-prefix=a/ --dst-prefix=b/`, so that the
//! user's diff settings cannot change the format.

use super::report::ReportError;

/// How a file changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// New file.
    Added,
    /// Changed in place.
    Modified,
    /// Removed: it has no new side, so findings about it are about the file.
    Deleted,
    /// Moved, perhaps changed too.
    Renamed,
    /// Copied from another file, perhaps changed too.
    Copied,
    /// A kind added by a later version.
    #[serde(other)]
    Other,
}

/// Lines `start..=end` of a file, counted from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineRange {
    /// First line.
    pub start: u32,
    /// Last line, included.
    pub end: u32,
}

/// One file of a [`Diff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffFile {
    /// Path on the new side, relative to the repository; the old path when
    /// the file was deleted.
    pub path: String,
    /// Path on the old side, when it was renamed or copied.
    pub old_path: Option<String>,
    /// How it changed.
    pub change: ChangeKind,
    /// Git showed no text for it.
    pub binary: bool,
    /// Lines of the new side each hunk covers, context included.
    pub hunks: Vec<LineRange>,
    /// Added lines: the line number on the new side and the text, without
    /// the leading `+`.
    pub added: Vec<(u32, String)>,
    /// Removed lines, without the leading `-`.
    pub removed: Vec<String>,
    /// What git printed after each hunk header (`@@ ... @@ fn name() {`):
    /// the enclosing definition, by git's own heuristic. Empty ones left out.
    /// Also the last context line above a change that looks like a
    /// definition the change is indented under, which git leaves out when it
    /// is inside the hunk.
    pub sections: Vec<String>,
}

impl DiffFile {
    /// Whether lines `start..=end` of the new side are inside one hunk.
    pub fn contains(&self, start: u32, end: u32) -> bool {
        start <= end && self.hunks.iter().any(|h| h.start <= start && end <= h.end)
    }
}

/// The files of a unified diff.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diff {
    /// In the order git printed them.
    pub files: Vec<DiffFile>,
}

impl Diff {
    /// Reads the output of `git diff`.
    ///
    /// # Errors
    ///
    /// [`ReportError::MalformedDiff`] when a header or hunk cannot be read.
    pub fn parse(text: &str) -> Result<Self, ReportError> {
        let mut files = Vec::new();
        let mut lines = text.lines().peekable();
        while let Some(line) = lines.next() {
            let Some(rest) = line.strip_prefix("diff --git ") else {
                // Text before the first file (a commit message with `git show`).
                if files.is_empty() {
                    continue;
                }
                return Err(malformed(line));
            };
            let mut file = Header::from_git_line(rest);
            let mut after_hunk = false;
            while let Some(&next) = lines.peek() {
                if next.starts_with("diff --git ") {
                    break;
                }
                lines.next();
                if let Some(range) = next.strip_prefix("@@ ") {
                    let (old, new) = hunk_counts(range).ok_or_else(|| malformed(next))?;
                    if new.1 > 0 {
                        file.hunks.push(LineRange { start: new.0, end: new.0 + new.1 - 1 });
                    }
                    if let Some((_, section)) = range.split_once("@@")
                        && !section.trim().is_empty()
                    {
                        file.sections.push(section.trim().to_owned());
                    }
                    read_hunk(&mut lines, old.1, new, &mut file).map_err(|()| malformed(next))?;
                    after_hunk = true;
                } else if after_hunk {
                    // Only another hunk may follow a hunk.
                    return Err(malformed(next));
                } else {
                    file.header_line(next);
                }
            }
            files.push(file.finish().ok_or_else(|| malformed(line))?);
        }
        Ok(Self { files })
    }

    /// The file at `path` on the new side (or the deleted file at `path`).
    pub fn file(&self, path: &str) -> Option<&DiffFile> {
        self.files.iter().find(|f| f.path == path)
    }
}

fn malformed(line: &str) -> ReportError {
    let mut shown: String = line.chars().take(120).collect();
    if shown.len() < line.len() {
        shown.push_str("...");
    }
    ReportError::MalformedDiff(shown)
}

/// What the lines before the first hunk say about a file.
#[derive(Default)]
struct Header {
    from_git_line: Option<(String, String)>,
    old: Option<String>,
    new: Option<String>,
    rename_from: Option<String>,
    rename_to: Option<String>,
    copied: bool,
    added: bool,
    deleted: bool,
    binary: bool,
    hunks: Vec<LineRange>,
    added_lines: Vec<(u32, String)>,
    removed_lines: Vec<String>,
    sections: Vec<String>,
}

impl Header {
    fn from_git_line(rest: &str) -> Self {
        Self { from_git_line: git_line_paths(rest), ..Self::default() }
    }

    fn header_line(&mut self, line: &str) {
        if line.starts_with("new file mode") {
            self.added = true;
        } else if line.starts_with("deleted file mode") {
            self.deleted = true;
        } else if let Some(p) = line.strip_prefix("rename from ") {
            self.rename_from = Some(unquote(p));
        } else if let Some(p) = line.strip_prefix("rename to ") {
            self.rename_to = Some(unquote(p));
        } else if let Some(p) = line.strip_prefix("copy from ") {
            self.rename_from = Some(unquote(p));
            self.copied = true;
        } else if let Some(p) = line.strip_prefix("copy to ") {
            self.rename_to = Some(unquote(p));
            self.copied = true;
        } else if let Some(p) = line.strip_prefix("--- ") {
            self.old = side_path(p, "a/");
        } else if let Some(p) = line.strip_prefix("+++ ") {
            self.new = side_path(p, "b/");
        } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
            self.binary = true;
        }
    }

    fn finish(self) -> Option<DiffFile> {
        let (git_old, git_new) = self.from_git_line.unzip();
        let old = self.rename_from.or(self.old).or(git_old);
        let new = self.rename_to.or(self.new).or(git_new);
        let change = match () {
            () if self.added => ChangeKind::Added,
            () if self.deleted => ChangeKind::Deleted,
            () if self.copied => ChangeKind::Copied,
            () if old.is_some() && new.is_some() && old != new => ChangeKind::Renamed,
            () => ChangeKind::Modified,
        };
        let path = if change == ChangeKind::Deleted { old.clone()? } else { new.clone()? };
        let old_path = matches!(change, ChangeKind::Renamed | ChangeKind::Copied).then_some(old).flatten();
        Some(DiffFile {
            path,
            old_path,
            change,
            binary: self.binary,
            hunks: self.hunks,
            added: self.added_lines,
            removed: self.removed_lines,
            sections: self.sections,
        })
    }
}

/// The path of a `---` or `+++` line, `None` for `/dev/null`.
fn side_path(text: &str, prefix: &str) -> Option<String> {
    // Git ends the name with a tab when it contains spaces.
    let text = text.strip_suffix('\t').unwrap_or(text);
    if text == "/dev/null" {
        return None;
    }
    let path = unquote(text);
    Some(path.strip_prefix(prefix).map_or_else(|| path.clone(), str::to_owned))
}

/// Both paths of `diff --git a/<old> b/<new>`. Without quotes the line is
/// ambiguous when names hold spaces; it is only used when no other line
/// names the file, and then both names are the same.
fn git_line_paths(rest: &str) -> Option<(String, String)> {
    if rest.starts_with('"') {
        let (old, after) = quoted_token(rest)?;
        let after = after.strip_prefix(' ')?;
        let new = if after.starts_with('"') { quoted_token(after)?.0 } else { after.to_owned() };
        return Some((old.strip_prefix("a/")?.to_owned(), new.strip_prefix("b/")?.to_owned()));
    }
    let middle = rest.len().checked_sub(1)? / 2;
    let (old, new) = (rest.get(..middle)?, rest.get(middle + 1..)?);
    let (old, new) = (old.strip_prefix("a/")?, new.strip_prefix("b/")?);
    (old == new).then(|| (old.to_owned(), new.to_owned()))
}

/// `@@ -a[,b] +c[,d] @@` as `((a, b), (c, d))`.
fn hunk_counts(range: &str) -> Option<((u32, u32), (u32, u32))> {
    let mut parts = range.split(' ');
    let old = side_range(parts.next()?.strip_prefix('-')?)?;
    let new = side_range(parts.next()?.strip_prefix('+')?)?;
    Some((old, new))
}

fn side_range(text: &str) -> Option<(u32, u32)> {
    match text.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((text.parse().ok()?, 1)),
    }
}

/// Reads the body of a hunk: `old` lines of the old side and `new.1` of the
/// new side, starting at line `new.0`, plus "\ No newline at end of file"
/// markers. Added and removed lines go to `file`.
fn read_hunk<'a>(
    lines: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>,
    old: u32,
    new: (u32, u32),
    file: &mut Header,
) -> Result<(), ()> {
    let (mut old, mut line_no, mut new) = (old, new.0, new.1);
    // The last context line that looks like a definition, until a change
    // below it makes it a section of the hunk.
    let mut definition: Option<&str> = None;
    while old > 0 || new > 0 {
        let line = lines.next().ok_or(())?;
        // A change indented deeper than the definition is inside it.
        let indent = |text: &str| text.len() - text.trim_start().len();
        if matches!(line.as_bytes().first(), Some(b'-' | b'+'))
            && let Some(def) = definition
            && !line[1..].trim().is_empty()
            && indent(&line[1..]) > indent(def)
        {
            definition = None;
            if !file.sections.iter().any(|s| s == def.trim()) {
                file.sections.push(def.trim().to_owned());
            }
        }
        match line.as_bytes().first() {
            Some(b' ') | None => {
                let text = line.get(1..).unwrap_or_default();
                if super::analyze::definition_name(text).is_some() {
                    definition = Some(text);
                }
                old = old.checked_sub(1).ok_or(())?;
                new = new.checked_sub(1).ok_or(())?;
                line_no += 1;
            }
            Some(b'-') => {
                old = old.checked_sub(1).ok_or(())?;
                file.removed_lines.push(line[1..].to_owned());
            }
            Some(b'+') => {
                new = new.checked_sub(1).ok_or(())?;
                file.added_lines.push((line_no, line[1..].to_owned()));
                line_no += 1;
            }
            Some(b'\\') => {}
            Some(_) => return Err(()),
        }
    }
    while lines.peek().is_some_and(|l| l.starts_with('\\')) {
        lines.next();
    }
    Ok(())
}

/// A name as git prints it: as is, or in double quotes with C escapes when it
/// holds unusual characters (`core.quotePath`).
fn unquote(text: &str) -> String {
    if text.starts_with('"')
        && let Some((name, rest)) = quoted_token(text)
        && rest.is_empty()
    {
        return name;
    }
    text.to_owned()
}

/// The first quoted token of `text` and what follows it.
fn quoted_token(text: &str) -> Option<(String, &str)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some((String::from_utf8_lossy(&out).into_owned(), &text[i + 1..])),
            b'\\' => {
                let escaped = *bytes.get(i + 1)?;
                i += 2;
                match escaped {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'r' => out.push(b'\r'),
                    b'a' => out.push(7),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'v' => out.push(11),
                    b'0'..=b'7' => {
                        let digits = text.get(i - 1..i + 2)?;
                        out.push(u8::from_str_radix(digits, 8).ok()?);
                        i += 2;
                    }
                    other => out.push(other),
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@
 fn a() {}
-fn b() {}
+fn b() { 1 }
+fn c() {}
 fn d() {}
@@ -20,2 +21,0 @@ fn e() {
-gone
-also gone
@@ -40 +40 @@
-x
+y
\\ No newline at end of file
diff --git a/old name.txt b/new name.txt
similarity index 90%
rename from old name.txt
rename to new name.txt
index 3333333..4444444 100644
--- a/old name.txt\t
+++ b/new name.txt\t
@@ -1 +1 @@
-old
+new
diff --git a/img.png b/img.png
new file mode 100644
index 0000000..5555555
Binary files /dev/null and b/img.png differ
diff --git a/gone.rs b/gone.rs
deleted file mode 100644
index 6666666..0000000
--- a/gone.rs
+++ /dev/null
@@ -1,2 +0,0 @@
--- a comment that starts like a header
-fn gone() {}
diff --git \"a/caf\\303\\251.md\" \"b/caf\\303\\251.md\"
index 7777777..8888888 100644
--- \"a/caf\\303\\251.md\"
+++ \"b/caf\\303\\251.md\"
@@ -1 +1,2 @@
 # Caf\u{e9}
+more
diff --git a/same b/same
old mode 100644
new mode 100755
";

    #[test]
    fn reads_every_kind_of_file() {
        let diff = Diff::parse(DIFF).unwrap();
        let summary: Vec<_> =
            diff.files.iter().map(|f| (f.path.as_str(), f.old_path.as_deref(), f.change, f.binary)).collect();
        assert_eq!(
            summary,
            [
                ("src/lib.rs", None, ChangeKind::Modified, false),
                ("new name.txt", Some("old name.txt"), ChangeKind::Renamed, false),
                ("img.png", None, ChangeKind::Added, true),
                ("gone.rs", None, ChangeKind::Deleted, false),
                ("café.md", None, ChangeKind::Modified, false),
                ("same", None, ChangeKind::Modified, false),
            ]
        );
        let lib = diff.file("src/lib.rs").unwrap();
        // The hunk at line 21 removes lines only: nothing on the new side.
        assert_eq!(lib.hunks, [LineRange { start: 1, end: 4 }, LineRange { start: 40, end: 40 }]);
        assert!(diff.file("gone.rs").unwrap().hunks.is_empty());
        assert_eq!(diff.file("café.md").unwrap().hunks, [LineRange { start: 1, end: 2 }]);
        assert_eq!(lib.added, [(2, "fn b() { 1 }".to_owned()), (3, "fn c() {}".to_owned()), (40, "y".to_owned())]);
        assert_eq!(lib.removed, ["fn b() {}", "gone", "also gone", "x"]);
        assert_eq!(lib.sections, ["fn e() {"]);
        assert_eq!(diff.file("gone.rs").unwrap().removed[0], "-- a comment that starts like a header");
    }

    #[test]
    fn a_definition_above_a_change_in_its_hunk_is_a_section() {
        let diff = Diff::parse(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,6 +1,6 @@\n pub fn load(path: &str) {\n-    old();\n+    new();\n }\n fn after() {\n \n }\n",
        )
        .unwrap();
        // `after` is below the change: it is not touched.
        assert_eq!(diff.files[0].sections, ["pub fn load(path: &str) {"]);
    }

    #[test]
    fn a_location_must_be_inside_one_hunk() {
        let diff = Diff::parse(DIFF).unwrap();
        let lib = diff.file("src/lib.rs").unwrap();
        assert!(lib.contains(2, 3));
        assert!(lib.contains(40, 40));
        assert!(!lib.contains(4, 5), "runs past the hunk");
        assert!(!lib.contains(21, 21), "only removed there");
        assert!(!lib.contains(3, 2));
    }

    #[test]
    fn text_before_the_first_file_is_skipped() {
        let diff = Diff::parse(&format!("commit abc\nAuthor: x\n\n    message\n\n{DIFF}")).unwrap();
        assert_eq!(diff.files.len(), 6);
        assert_eq!(Diff::parse("").unwrap(), Diff::default());
    }

    #[test]
    fn refuses_a_broken_diff() {
        for broken in [
            "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n x\n",
            "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-x\n+y\n+extra\n",
            "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ nonsense @@\n",
            "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-x\n+y\nstray line\n",
            "diff --git weird\n",
        ] {
            assert!(matches!(Diff::parse(broken), Err(ReportError::MalformedDiff(_))), "{broken:?}");
        }
    }

    #[test]
    fn reads_a_real_git_diff() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git").arg("-C").arg(dir.path()).args(args).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap()
        };
        git(&["init", "-q"]);
        std::fs::write(dir.path().join("a b.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(dir.path().join("ünïcode.rs"), "fn x() {}\n").unwrap();
        git(&["add", "."]);
        git(&["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qm", "base"]);
        std::fs::write(dir.path().join("a b.txt"), "one\n2\nthree\nfour\n").unwrap();
        std::fs::rename(dir.path().join("ünïcode.rs"), dir.path().join("moved.rs")).unwrap();
        git(&["add", "-A"]);
        let text = git(&[
            "-c",
            "diff.noprefix=true",
            "diff",
            "--cached",
            "-M",
            "--no-color",
            "--no-ext-diff",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ]);
        let diff = Diff::parse(&text).unwrap();
        let spaced = diff.file("a b.txt").unwrap();
        assert_eq!((spaced.change, spaced.hunks.clone()), (ChangeKind::Modified, vec![LineRange { start: 1, end: 4 }]));
        let moved = diff.file("moved.rs").unwrap();
        assert_eq!((moved.change, moved.old_path.as_deref()), (ChangeKind::Renamed, Some("ünïcode.rs")));
    }
}
