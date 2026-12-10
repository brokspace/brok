//! The deterministic analyzers of `brok review --report`: no model, no
//! network, no credentials. Same diff and files, same report.
//!
//! - `changes`: lines added and removed per file, and the names of the
//!   definitions the change touches (patterns over the diff, not a parser).
//! - `files`: binary, generated and large files, and files that hold
//!   credentials, are marked as not analyzed, with the reason.
//! - `secrets`: credential files and added values that look like secrets.
//!   Evidence is masked. A pattern is not proof, so a value is reported with
//!   `low` confidence.
//! - `tests`: source changed without a test change nearby, as a `note` with
//!   `low` confidence.
//! - `verify`: the result of a `brok verify` profile, run by the caller only
//!   when asked for and approved ([`Checks`]).
//!
//! The new side of a file is read from a [`Source`]: the working tree, the
//! index, or a commit's objects (`git show <commit>:<path>`), never by
//! checking another revision out.

use std::path::PathBuf;
use std::process::Command;
use std::sync::LazyLock;
use std::time::Instant;

use regex::Regex;

use super::diff::{ChangeKind, Diff, DiffFile};
use super::report::{
    AnalyzerRun, AnalyzerStatus, Category, Confidence, Finding, FindingKind, Location, Provenance, ProvenanceKind,
    Report, ReportFile, SCHEMA_VERSION, Severity, Summary, Target, Tool, Verification, VerificationResult,
    VerificationStep,
};
use crate::fsutil::is_credential_file;
use crate::memory::{SecretMatch, find_secrets, mask_secrets};
use crate::verify::{Outcome, StepResult};

/// A file larger than this, on the new side, is not analyzed.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// A file with more changed lines than this is not analyzed.
pub const MAX_CHANGED_LINES: usize = 10_000;
/// At most this many secret findings per file.
const MAX_SECRETS_PER_FILE: usize = 20;
/// At most this many symbols per file.
const MAX_SYMBOLS: usize = 50;
/// Evidence is cut to this many characters.
const MAX_EVIDENCE_CHARS: usize = 200;
/// The end of a verification step's output kept in the report.
const MAX_OUTPUT_CHARS: usize = 4_000;
/// Lines longer than this are not searched for secrets (minified code).
const MAX_SCANNED_LINE: usize = 4_096;

/// Where the new side of the reviewed files is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Files on disk, under the repository's top level.
    WorkingTree(PathBuf),
    /// What is staged in the repository at this top level.
    Index(PathBuf),
    /// The objects of a commit (`git show <commit>:<path>`): nothing is
    /// checked out.
    Commit {
        /// Top level of the repository.
        root: PathBuf,
        /// Full commit id.
        commit: String,
    },
}

impl Source {
    /// Size in bytes of the new side of `path`; `None` when it is not there.
    fn size(&self, path: &str) -> Result<Option<u64>, String> {
        match self {
            Self::WorkingTree(root) => match std::fs::symlink_metadata(root.join(path)) {
                Ok(meta) if meta.file_type().is_symlink() => Err("a symbolic link, not followed".into()),
                Ok(meta) if meta.is_file() => Ok(Some(meta.len())),
                Ok(_) => Err("not a regular file".into()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.to_string()),
            },
            Self::Index(root) | Self::Commit { root, .. } => {
                let out = git(root, &["cat-file", "-s", &self.object(path)])?;
                Ok(String::from_utf8_lossy(&out).trim().parse().ok())
            }
        }
    }

    /// The new side of `path`. Call [`Source::size`] first: this reads it all.
    fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        match self {
            Self::WorkingTree(root) => std::fs::read(root.join(path)).map_err(|e| e.to_string()),
            Self::Index(root) | Self::Commit { root, .. } => git(root, &["show", "--no-textconv", &self.object(path)]),
        }
    }

    fn object(&self, path: &str) -> String {
        match self {
            Self::Commit { commit, .. } => format!("{commit}:{path}"),
            _ => format!(":{path}"),
        }
    }
}

pub(super) fn git(root: &std::path::Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output =
        Command::new("git").arg("-C").arg(root).args(args).output().map_err(|e| format!("cannot run git: {e}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(output.stdout)
}

/// The `verify` analyzer, run by the caller (it needs approval).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checks {
    /// The profile was looked at: run, or refused for lack of approval.
    Ran {
        /// Its result.
        verification: Verification,
        /// How long it took.
        duration_ms: u64,
    },
    /// It cannot run here, and why.
    Unavailable(String),
}

/// What the analyzers get besides the diff.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// The result of `--verify`, when asked for.
    pub checks: Option<Checks>,
}

impl Verification {
    /// The result of the steps of `profile`, as `brok verify` ran them.
    pub fn from_steps(profile: &str, approved: bool, results: &[StepResult]) -> Self {
        let result = match Outcome::of(results) {
            Outcome::Passed => VerificationResult::Passed,
            Outcome::Partial => VerificationResult::Partial,
            Outcome::Failed => VerificationResult::Failed,
            Outcome::Incomplete => VerificationResult::Incomplete,
        };
        let steps = results
            .iter()
            .map(|step| VerificationStep {
                name: step.name.clone(),
                required: step.required,
                status: serde_json::to_value(step.status)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "other".into()),
                exit_code: step.exit_code,
                timed_out: step.timed_out,
                duration_ms: u64::try_from(step.duration.as_millis()).unwrap_or(u64::MAX),
                output: tail(&mask_secrets(&step.output), MAX_OUTPUT_CHARS),
            })
            .collect();
        Self { profile: profile.to_owned(), result, approved, steps }
    }
}

/// Runs every deterministic analyzer on `diff` and returns the report, with
/// locations fitted to the diff ([`Report::check_locations`]).
pub fn analyze(diff: &Diff, source: &Source, target: Target, options: Options) -> Report {
    let mut files: Vec<ReportFile> = diff
        .files
        .iter()
        .map(|f| ReportFile {
            path: f.path.clone(),
            old_path: f.old_path.clone(),
            change: f.change,
            binary: f.binary,
            analyzed: true,
            reason: None,
            additions: u32::try_from(f.added.len()).unwrap_or(u32::MAX),
            deletions: u32::try_from(f.removed.len()).unwrap_or(u32::MAX),
            symbols: Vec::new(),
        })
        .collect();
    let mut findings = Vec::new();
    let mut analyzers = Vec::new();
    let anything = !diff.files.is_empty();

    let started = Instant::now();
    for (file, entry) in diff.files.iter().zip(&mut files) {
        if let Some(reason) = not_analyzed(file, source) {
            entry.analyzed = false;
            entry.reason = Some(reason);
        }
    }
    analyzers.push(run("files", true, anything, started));

    let started = Instant::now();
    for (file, entry) in diff.files.iter().zip(&mut files) {
        if entry.analyzed && is_source(&file.path) {
            entry.symbols = symbols(file);
        }
    }
    analyzers.push(run("changes", true, anything, started));

    let started = Instant::now();
    let present = diff.files.iter().any(|f| f.change != ChangeKind::Deleted);
    for (file, entry) in diff.files.iter().zip(&files) {
        secrets(file, entry.analyzed, &mut findings);
    }
    analyzers.push(run("secrets", true, present, started));

    let started = Instant::now();
    let untested = untested(diff, &files);
    let applies = untested.1;
    findings.extend(untested.0);
    analyzers.push(run("tests", false, applies, started));

    let mut verification = None;
    match options.checks {
        None => {}
        Some(Checks::Unavailable(message)) => analyzers.push(AnalyzerRun {
            id: "verify".into(),
            required: true,
            status: AnalyzerStatus::Unavailable,
            message: Some(message),
            duration_ms: 0,
        }),
        Some(Checks::Ran { verification: done, duration_ms }) => {
            let message = if !done.approved {
                Some(format!(
                    "the commands of profile `{}` are not approved: run `brok review` in a terminal, or pass --yes (for CI)",
                    done.profile
                ))
            } else if done.result == VerificationResult::Incomplete {
                Some("a required step could not run".into())
            } else {
                None
            };
            let status = if message.is_some() { AnalyzerStatus::Unavailable } else { AnalyzerStatus::Ran };
            analyzers.push(AnalyzerRun { id: "verify".into(), required: true, status, message, duration_ms });
            verification = Some(done);
        }
    }

    let every_file_analyzed = files.iter().all(|f| f.analyzed);
    let count = u32::try_from(files.len()).unwrap_or(u32::MAX);
    let mut report = Report {
        schema_version: SCHEMA_VERSION,
        tool: Tool { name: "brok".into(), version: env!("CARGO_PKG_VERSION").into() },
        target,
        status: Report::status_of(&analyzers, every_file_analyzed),
        summary: Summary::of(&findings, count),
        findings,
        analyzers,
        files,
        dropped_findings: 0,
        verification,
        context: None,
    };
    report.check_locations(diff);
    report
}

fn run(id: &str, required: bool, applies: bool, started: Instant) -> AnalyzerRun {
    AnalyzerRun {
        id: id.into(),
        required,
        status: if applies { AnalyzerStatus::Ran } else { AnalyzerStatus::Skipped },
        message: None,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

/// Why no analyzer looks at the content of `file`, if none does.
fn not_analyzed(file: &DiffFile, source: &Source) -> Option<String> {
    if file.change == ChangeKind::Deleted {
        return None;
    }
    if is_credential_file(&file.path) {
        return Some("holds credentials: its content is not read".into());
    }
    if file.binary {
        return Some("binary".into());
    }
    if is_generated_name(&file.path) {
        return Some("generated, by its name".into());
    }
    let changed = file.added.len() + file.removed.len();
    if changed > MAX_CHANGED_LINES {
        return Some(format!("large: {changed} changed lines, over the limit of {MAX_CHANGED_LINES}"));
    }
    if file.added.is_empty() {
        return None;
    }
    let size = match source.size(&file.path) {
        Ok(Some(size)) => size,
        // Not on the new side as read (a working tree file deleted since): the diff is what there is.
        Ok(None) => return None,
        Err(e) => return Some(format!("cannot be read: {}", clip(&e, 160))),
    };
    if size > MAX_FILE_BYTES {
        return Some(format!("large: {size} bytes, over the limit of {MAX_FILE_BYTES}"));
    }
    let content = match source.read(&file.path) {
        Ok(content) => content,
        Err(e) => return Some(format!("cannot be read: {}", clip(&e, 160))),
    };
    if content.iter().take(8_000).any(|&b| b == 0) {
        return Some("binary".into());
    }
    if says_generated(&content) {
        return Some("generated, as its first lines say".into());
    }
    None
}

fn is_generated_name(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    const LOCKS: [&str; 15] = [
        "cargo.lock",
        "package-lock.json",
        "npm-shrinkwrap.json",
        "yarn.lock",
        "pnpm-lock.yaml",
        "bun.lockb",
        "poetry.lock",
        "pipfile.lock",
        "uv.lock",
        "composer.lock",
        "gemfile.lock",
        "go.sum",
        "flake.lock",
        "packages.lock.json",
        "podfile.lock",
    ];
    const SUFFIXES: [&str; 8] =
        [".min.js", ".min.css", ".js.map", ".css.map", ".pb.go", "_pb2.py", ".g.dart", ".designer.cs"];
    LOCKS.contains(&name)
        || SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
        || lower.split('/').any(|part| part == "node_modules")
}

fn says_generated(content: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&content[..content.len().min(1_024)]).to_ascii_lowercase();
    head.lines().take(5).any(|line| {
        ["@generated", "do not edit", "code generated by", "auto-generated", "autogenerated"]
            .iter()
            .any(|marker| line.contains(marker))
    })
}

const SOURCE_EXTENSIONS: [&str; 38] = [
    "rs", "py", "js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "go", "java", "kt", "kts", "scala", "rb", "php",
    "cs", "fs", "swift", "c", "h", "cc", "cpp", "cxx", "hpp", "m", "mm", "dart", "ex", "exs", "erl", "hs", "ml", "lua",
    "zig", "vue", "svelte",
];

fn is_source(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && SOURCE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Whether `path` is a test, by the usual names and folders.
pub fn is_test(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let mut parts: Vec<&str> = lower.split('/').collect();
    let name = parts.pop().unwrap_or_default();
    let folder = parts.iter().any(|part| {
        matches!(*part, "test" | "tests" | "__tests__" | "spec" | "specs" | "testing" | "testdata" | "e2e")
    });
    let stem = path.rsplit('/').next().unwrap_or(path).split('.').next().unwrap_or_default();
    folder
        || name.starts_with("test_")
        || ["_test.", ".test.", ".spec.", "_spec.", "-test.", "-spec."].iter().any(|m| name.contains(m))
        || stem.ends_with("Test")
        || stem.ends_with("Tests")
        || stem.ends_with("Spec")
}

/// The folder whose tests count as near `path`: the part before `src/`,
/// `lib/` and the like, or else its own folder. Empty for the whole
/// repository.
fn package_root(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    let dirs = &parts[..parts.len().saturating_sub(1)];
    let cut = dirs
        .iter()
        .position(|part| matches!(*part, "src" | "lib" | "app" | "pkg" | "internal" | "cmd" | "source"))
        .unwrap_or(dirs.len());
    dirs[..cut].join("/")
}

/// `tests/source-without-test` findings, and whether any source file was
/// looked at.
fn untested(diff: &Diff, files: &[ReportFile]) -> (Vec<Finding>, bool) {
    let tests: Vec<&str> = diff
        .files
        .iter()
        .filter(|f| f.change != ChangeKind::Deleted && is_test(&f.path))
        .map(|f| f.path.as_str())
        .collect();
    let mut findings = Vec::new();
    let mut applies = false;
    for (file, entry) in diff.files.iter().zip(files) {
        if !entry.analyzed
            || file.change == ChangeKind::Deleted
            || file.added.is_empty()
            || !is_source(&file.path)
            || is_test(&file.path)
        {
            continue;
        }
        applies = true;
        let inline_tests = file.added.iter().any(|(_, line)| {
            let line = line.trim_start();
            line.starts_with("#[test]") || line.starts_with("#[cfg(test)]") || line.contains("::test]")
        });
        let root = package_root(&file.path);
        let stem = file.path.rsplit('/').next().unwrap_or(&file.path).split('.').next().unwrap_or_default();
        let near = tests.iter().any(|test| {
            root.is_empty()
                || test.starts_with(&format!("{root}/"))
                || (stem.len() >= 3 && test.rsplit('/').next().unwrap_or(test).contains(stem))
        });
        if inline_tests || near {
            continue;
        }
        let place = if root.is_empty() { "the repository".to_owned() } else { format!("{root}/") };
        let evidence = vec![format!("{} changed; no test file changed in {place}", file.path)];
        findings.push(finding(
            &SOURCE_WITHOUT_TEST,
            &file.path,
            None,
            format!(
                "No test file changed in {place}, and the file adds no tests of its own. A heuristic: the tests may \
                 live elsewhere, or the change may not need one."
            ),
            evidence,
        ));
    }
    (findings, applies)
}

static DEFINITION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^\s*(?:(?:pub(?:\([^)]*\))?|export|default|public|private|protected|internal|static|async|unsafe|const|abstract|final|override|open|sealed|data|inline|extern(?:\s+"[^"]*")?)\s+)*(?:fn|fun|def|class|struct|enum|trait|interface|type|function\*?|module|mod|object|record|protocol|union|func(?:\s*\([^)]*\))?)\s+([A-Za-z_$][A-Za-z0-9_$]*)"#,
    )
    .expect("valid definition pattern")
});

/// The name `line` defines, when it looks like a definition in a common
/// language (`fn`, `def`, `class`, `function`, `func` and the like). A
/// pattern, not a parser.
pub fn definition_name(line: &str) -> Option<&str> {
    DEFINITION.captures(line).and_then(|c| c.get(1)).map(|m| m.as_str())
}

/// Names of the definitions `file`'s change adds, removes or changes inside.
fn symbols(file: &DiffFile) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let lines = file
        .added
        .iter()
        .map(|(_, line)| line.as_str())
        .chain(file.removed.iter().map(String::as_str))
        .chain(file.sections.iter().map(String::as_str));
    for line in lines {
        if let Some(name) = definition_name(line)
            && !names.iter().any(|n| n == name)
        {
            names.push(name.to_owned());
            if names.len() == MAX_SYMBOLS {
                break;
            }
        }
    }
    names
}

/// `secrets/...` findings for `file`. Credential files are named, never read.
fn secrets(file: &DiffFile, analyzed: bool, findings: &mut Vec<Finding>) {
    if file.change == ChangeKind::Deleted {
        return;
    }
    if is_credential_file(&file.path) {
        findings.push(finding(
            &CREDENTIAL_FILE,
            &file.path,
            None,
            "Files with this name usually hold credentials (keys, tokens, passwords), and anyone who can read the \
             repository can read them. Its content was not read."
                .into(),
            vec![format!("{} ({})", file.path, change_word(file.change))],
        ));
        return;
    }
    if !analyzed {
        return;
    }
    let mut found = 0;
    for (line_no, line) in &file.added {
        if found == MAX_SECRETS_PER_FILE {
            break;
        }
        if line.len() > MAX_SCANNED_LINE {
            continue;
        }
        if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----") {
            found += 1;
            findings.push(finding(
                &PRIVATE_KEY,
                &file.path,
                Some(*line_no),
                "The added text starts a private key block. Only a pattern matched: it may be a test key or an \
                 example."
                    .into(),
                vec![clip(line.trim(), MAX_EVIDENCE_CHARS)],
            ));
            continue;
        }
        let kinds: Vec<&str> = find_secrets(line)
            .iter()
            .filter_map(|m| match m {
                SecretMatch::Token => Some("a token in a known format"),
                SecretMatch::Assigned { name, value }
                    if !is_placeholder(value) && !is_syntax(&file.path, line, name, value) =>
                {
                    Some("a value assigned to a secret's name")
                }
                SecretMatch::Assigned { .. } => None,
            })
            .collect();
        let Some(kind) = kinds.first() else { continue };
        found += 1;
        findings.push(finding(
            &SECRET_VALUE,
            &file.path,
            Some(*line_no),
            format!(
                "The added line holds {kind}. Only a pattern matched: it may be a placeholder, a test value or a \
                 public identifier."
            ),
            vec![clip(mask_secrets(line).trim(), MAX_EVIDENCE_CHARS)],
        ));
    }
}

/// Values that name where a secret comes from instead of holding one.
fn is_placeholder(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let reference = value.starts_with('$')
        || value.starts_with('<')
        || value.starts_with('{')
        || value.starts_with('%')
        || ["process.env", "os.environ", "os.getenv", "env(", "env::var", "getenv(", "secrets.", "vault("]
            .iter()
            .any(|r| lower.contains(r));
    let filler =
        ["changeme", "change-me", "change_me", "example", "placeholder", "your-", "your_", "dummy", "redacted"]
            .iter()
            .any(|f| lower.contains(f))
            || value.chars().all(|c| c == 'x' || c == 'X' || c == '*' || c == '.');
    // A name rather than a value: `token = get_token()`, `password: self.password`.
    let code =
        value.contains('(') || (value.contains('.') && value.chars().all(|c| c.is_alphanumeric() || "._".contains(c)));
    reference || filler || code
}

/// Whether what [`find_secrets`] took for `name` and its value is syntax that
/// cannot hold the value: a path (`a::b`), a type annotation, the name of an
/// environment variable under a key ending in `_env`, a workflow that passes
/// its secrets on, or a shell's `${NAME:?why}`. Only the finding is left out:
/// [`mask_secrets`] masks them all the same.
fn is_syntax(path: &str, line: &str, name: &str, value: &str) -> bool {
    let bare = value.trim_end_matches(['}', ')', ']', '>', '{', '`', '|']);
    let variable = (name.to_ascii_lowercase().ends_with("_env") || name.ends_with("Env"))
        && bare.starts_with(|c: char| c.is_ascii_uppercase())
        && bare.contains('_')
        && bare.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    let inherit = name == "secrets" && value == "inherit" && path.contains(".github/workflows/");
    let required = line.contains(&format!("${{{name}:?"));
    if variable || inherit || required {
        return true;
    }
    // The rest is about code. Still reported: a comment, which is prose; a line
    // with a string in it, which may hold the value after the type; and one
    // that ends with `=`, which has it on the next line.
    let comment = ["//", "/*", "*", "# ", "--"].iter().any(|mark| line.trim_start().starts_with(mark));
    let rust = path.ends_with(".rs");
    let string = line.contains('"') || (!rust && line.contains(['\'', '`']));
    if !is_source(path) || comment || string || line.trim_end().ends_with('=') {
        return false;
    }
    line.contains(&format!("{name}::")) && PATH_SEGMENT.is_match(value)
        || line.contains(&format!("{name}:")) && TYPE.is_match(value)
}

/// The value of `name::segment`, as [`find_secrets`] cuts it.
static PATH_SEGMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^:(?:\{|[A-Za-z_]\w*(?:$|\W))").expect("valid path pattern"));

/// A type: a reference, a generic or a common type by its name.
static TYPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:&(?:'|\[|str\b|mut\b|dyn\b|[A-Z])|[A-Za-z_][\w:]*<(?:['&\[(]|[A-Za-z_][\w:]*(?:$|[<>,]))|(?:String|string|boolean|number|Duration|PathBuf|Option|SecretString)(?:$|\W))",
    )
    .expect("valid type pattern")
});

fn change_word(change: ChangeKind) -> &'static str {
    match change {
        ChangeKind::Added => "added",
        ChangeKind::Renamed => "renamed",
        ChangeKind::Copied => "copied",
        _ => "changed",
    }
}

/// A rule of these analyzers.
struct Rule {
    analyzer: &'static str,
    id: &'static str,
    category: Category,
    severity: Severity,
    confidence: Confidence,
    title: &'static str,
    remediation: &'static str,
}

const CREDENTIAL_FILE: Rule = Rule {
    analyzer: "secrets",
    id: "secrets/credential-file",
    category: Category::Security,
    severity: Severity::Error,
    confidence: Confidence::High,
    title: "A file that holds credentials is committed",
    remediation: "Remove it from the change (and from the history if it was pushed), rotate what it holds, and add \
                  its name to .gitignore. Commit an example file without values instead.",
};

const SECRET_VALUE: Rule = Rule {
    analyzer: "secrets",
    id: "secrets/secret-value",
    category: Category::Security,
    severity: Severity::Error,
    confidence: Confidence::Low,
    title: "An added value looks like a secret",
    remediation: "If it is a real secret, remove it, rotate it, and read it from the environment or a secret store. \
                  If it is not, ignore this finding.",
};

const PRIVATE_KEY: Rule = Rule {
    analyzer: "secrets",
    id: "secrets/private-key",
    category: Category::Security,
    severity: Severity::Error,
    confidence: Confidence::Low,
    title: "A private key is added",
    remediation: "If it is a real key, remove it and replace the key pair. Test keys are better generated by the \
                  test itself.",
};

const SOURCE_WITHOUT_TEST: Rule = Rule {
    analyzer: "tests",
    id: "tests/source-without-test",
    category: Category::Testing,
    severity: Severity::Note,
    confidence: Confidence::Low,
    title: "Source changed without a test change nearby",
    remediation: "Add or update a test that covers the change, or say in the pull request why none is needed.",
};

fn finding(rule: &Rule, path: &str, line: Option<u32>, explanation: String, evidence: Vec<String>) -> Finding {
    Finding {
        fingerprint: Finding::fingerprint_of(rule.id, path, &evidence),
        rule_id: rule.id.into(),
        category: rule.category,
        severity: rule.severity,
        confidence: rule.confidence,
        kind: FindingKind::Observed,
        title: rule.title.into(),
        explanation,
        remediation: Some(rule.remediation.into()),
        location: Location { path: path.into(), start_line: line, end_line: line },
        location_adjusted: false,
        evidence,
        provenance: Provenance {
            analyzer: rule.analyzer.into(),
            kind: ProvenanceKind::Rule,
            model: None,
            provider: None,
        },
        suppression: None,
        related: Vec::new(),
    }
}

/// The first `max` characters of `text`, marked when cut.
pub(super) fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}...", &text[..at]),
        None => text.to_owned(),
    }
}

/// The last `max` characters of `text`, marked when cut.
fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let start = text.char_indices().nth(count - max).map_or(0, |(at, _)| at);
    format!("...{}", &text[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_are_recognized_by_name_and_folder() {
        for test in [
            "tests/cli.rs",
            "crates/x/tests/a.rs",
            "src/__tests__/a.ts",
            "pkg/a_test.go",
            "test_a.py",
            "a.test.ts",
            "a.spec.js",
            "src/FooTest.java",
            "FooTests.cs",
        ] {
            assert!(is_test(test), "{test}");
        }
        for source in ["src/latest.rs", "src/contest.py", "src/attestation.ts", "lib/spectrum.rb"] {
            assert!(!is_test(source), "{source}");
        }
    }

    /// The `path|line` rows of `table`, each with whether the line, added to
    /// that file, is reported as a secret. `{v}` is a made-up value, `{s}` the
    /// type `String`: written this way, this file is not reported itself.
    fn rows(table: &str) -> impl Iterator<Item = (String, bool)> {
        table.lines().map(str::trim).filter(|row| !row.is_empty()).map(|row| {
            let (path, line) = row.split_once('|').expect("path|line");
            let line = line.replace("{v}", "hunter2hunter2").replace("{s}", "String").replace("{i}", "inherit");
            let reported = find_secrets(&line).iter().any(|m| match m {
                SecretMatch::Token => true,
                SecretMatch::Assigned { name, value } => !is_placeholder(value) && !is_syntax(path, &line, name, value),
            });
            (format!("{path}: {line}"), reported)
        })
    }

    #[test]
    fn code_syntax_is_not_a_secret() {
        let table = r#"
            src/a.rs|use brok_core::secrets::{SecretScope, SecretStore};
            src/a.rs|        SecretScope::Global => None,
            src/a.cpp|    return token::Identifier;
            src/a.rs|    pub fn revoke(&self, token: &str) {
            src/a.rs|    secrets: &'a [SecretName],
            src/a.rs|    pub secret: String,
            src/a.rs|    pub api_key_env: Option<String>,
            src/a.rs|const TOKEN_TIMEOUT: Duration = Duration::from_secs(5);
            web/a.ts|export function login(password: string): void {
            web/a.ts|  apiKey?: string; token: boolean;
            brok.yml|    api_key_env: OPENAI_API_KEY
            docs/a.md|x: { base_url: u, api_key_env: LLM_API_KEY }
            src/a.rs|        access_key_env: "AWS_ACCESS_KEY_ID".into(),
            .github/workflows/a.yml|    secrets: {i}
            scripts/a.sh|: "${GH_TOKEN:?missing: set it first}"
        "#;
        for (row, reported) in rows(table) {
            assert!(!reported, "{row}");
        }
    }

    /// Next to each exception above, what must still be reported.
    #[test]
    fn the_exceptions_hide_no_value() {
        let table = r#"
            src/a.rs|const PASSWORD: {s} = "{v}";
            src/a.rs|const API_TOKEN: Option<&{s}> = Some("{v}");
            web/a.ts|const password: string = '{v}';
            web/a.ts|const token: string = `{v}`;
            src/a.rs|const PASSWORD: {s} =
            src/a.rs|// password: {v}
            src/a.rs|// password: &Hunter{v}
            web/a.ts| * token::{v}
            src/a.ts|let x = 1; password: Passw0rd<3{v}
            src/a.py|# password: &{v}
            src/a.rs|let url = "Server=db;Password={v};";
            config.yml|password: {s}<{v}
            config.yml|token::{v}
            .env|API_KEY_ENV={v}
            brok.yml|    api_key_env: {v}
            deploy.yml|    secrets: {i}
            scripts/a.sh|: "${GH_TOKEN:-{v}}"
            scripts/a.sh|PASSWORD=?{v}
        "#;
        for (row, reported) in rows(table) {
            assert!(reported, "{row}");
        }
    }

    #[test]
    fn the_package_root_is_before_src() {
        assert_eq!(package_root("crates/brok-core/src/review/a.rs"), "crates/brok-core");
        assert_eq!(package_root("src/a.rs"), "");
        assert_eq!(package_root("tools/script.py"), "tools");
        assert_eq!(package_root("a.py"), "");
    }

    #[test]
    fn definitions_are_found_in_common_languages() {
        let file = DiffFile {
            path: "x".into(),
            old_path: None,
            change: ChangeKind::Modified,
            binary: false,
            hunks: Vec::new(),
            added: [
                "pub(crate) async fn load_config() {",
                "    def parse(self):",
                "export default class Widget {",
                "func (s *Server) Serve() error {",
                "pub struct Report {",
                "let x = 1;",
            ]
            .iter()
            .enumerate()
            .map(|(i, l)| (u32::try_from(i).unwrap() + 1, (*l).to_owned()))
            .collect(),
            removed: vec!["fun oldName() {}".into()],
            sections: vec!["impl Report {".into(), "fn load_config() {".into()],
        };
        assert_eq!(symbols(&file), ["load_config", "parse", "Widget", "Serve", "Report", "oldName"]);
    }

    #[test]
    fn placeholders_are_not_secrets() {
        for value in ["${DB_PASSWORD}", "<your-token>", "process.env.TOKEN", "changeme", "xxxxxxxx", "get_token()"] {
            assert!(is_placeholder(value), "{value}");
        }
        for value in ["hunter2hunter2", "s3cr3t-v4lu3"] {
            assert!(!is_placeholder(value), "{value}");
        }
    }

    #[test]
    fn clip_and_tail_keep_characters_whole() {
        assert_eq!(clip("ééé", 2), "éé...");
        assert_eq!(clip("ab", 2), "ab");
        assert_eq!(tail("ééé", 2), "...éé");
        assert_eq!(tail("ab", 5), "ab");
    }
}
