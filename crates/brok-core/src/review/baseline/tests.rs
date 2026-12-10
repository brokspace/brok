use std::path::{Path, PathBuf};

use super::*;
use crate::review::{Options, RunStatus, Severity, Source, Target, TargetKind, analyze};

const FIXTURE: &str = "tests/auth.test.ts";
const PASSWORD_A: &str = "S3cretPassw0rdA1";
const PASSWORD_B: &str = "Other0therV4lue99";

fn secret_line(value: &str) -> String {
    format!("const password = \"{value}\";")
}

/// The fixture, the secret on its third line.
fn fixture(value: &str) -> Vec<String> {
    vec![
        "import { login } from './auth';".into(),
        "// the helpers".into(),
        secret_line(value),
        "login(password);".into(),
    ]
}

/// The same lines with the secret first: git shows the secret as moved, not the others.
fn moved(value: &str) -> Vec<String> {
    vec![
        secret_line(value),
        "import { login } from './auth';".into(),
        "// the helpers".into(),
        "login(password);".into(),
    ]
}

fn key_block(body: &str) -> Vec<String> {
    vec![
        format!("-----{} RSA {}-----", "BEGIN", "PRIVATE KEY"),
        body.to_owned(),
        format!("-----{} RSA {}-----", "END", "PRIVATE KEY"),
    ]
}

/// A repository in a temporary folder, committed to with real git.
struct Repo {
    dir: tempfile::TempDir,
}

impl Repo {
    fn new() -> Self {
        let repo = Self { dir: tempfile::tempdir().unwrap() };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["config", "core.autocrlf", "false"]);
        repo
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn git(&self, args: &[&str]) -> String {
        let mut all = vec!["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"];
        all.extend_from_slice(args);
        crate::git::run(self.root(), &all).unwrap()
    }

    fn write(&self, path: &str, lines: &[String]) {
        let path: PathBuf = self.root().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lines.join("\n") + "\n").unwrap();
    }

    fn commit(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
        self.git(&["rev-parse", "HEAD"]).trim().to_owned()
    }

    /// Reviews `base..head` as `brok review --base --head` does.
    fn review(&self, base: &str, head: &str) -> (Report, Diff) {
        let text = self.git(&[
            "-c",
            "core.quotePath=true",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-relative",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-M",
            &format!("{base}...{head}"),
            "--",
        ]);
        let diff = Diff::parse(&text).unwrap();
        let target = Target {
            kind: TargetKind::Range,
            base: Some(base.into()),
            head: Some(head.into()),
            repository: None,
            pull_request: None,
        };
        let source = Source::Commit { root: self.root().to_path_buf(), commit: head.into() };
        (analyze(&diff, &source, target, Options::default()), diff)
    }

    /// Reviews and applies the baseline of `base`.
    fn gate(&self, base: &str, head: &str) -> Report {
        let (mut report, diff) = self.review(base, head);
        apply_trusted(&mut report, &diff, self.root(), Some(base));
        report
    }

    /// A baseline accepting every baselinable finding of `commit` (a test
    /// shortcut: the CLI never accepts in bulk), written to the working tree.
    fn accept_all(&self, commit: &str) -> Baseline {
        let (report, diff) = self.review_tree(commit);
        let mut baseline = Baseline::new().unwrap();
        for candidate in baseline.clone().candidates(&report, &diff) {
            baseline.add(&candidate, Some("made-up value of a test")).unwrap();
        }
        baseline
    }

    /// The whole tree of `commit` as a change from nothing.
    fn review_tree(&self, commit: &str) -> (Report, Diff) {
        let empty = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
        let text = self.git(&[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-M",
            empty,
            commit,
            "--",
        ]);
        let diff = Diff::parse(&text).unwrap();
        let target = Target {
            kind: TargetKind::Range,
            base: None,
            head: Some(commit.into()),
            repository: None,
            pull_request: None,
        };
        let source = Source::Commit { root: self.root().to_path_buf(), commit: commit.into() };
        (analyze(&diff, &source, target, Options::default()), diff)
    }

    fn put_baseline(&self, baseline: &Baseline) {
        std::fs::create_dir_all(self.root().join(".brokspace")).unwrap();
        std::fs::write(self.root().join(BASELINE_PATH), baseline.to_json()).unwrap();
    }
}

/// A repository whose base holds the accepted fixture, and the base commit.
fn accepted_base() -> (Repo, String, Baseline) {
    let repo = Repo::new();
    repo.write("README.md", &["# project".into()]);
    repo.write(FIXTURE, &fixture(PASSWORD_A));
    let first = repo.commit("fixture");
    let baseline = repo.accept_all(&first);
    assert_eq!(baseline.findings.len(), 1, "{baseline:?}");
    repo.put_baseline(&baseline);
    let base = repo.commit("baseline");
    repo.git(&["switch", "-q", "-c", "feature"]);
    (repo, base, baseline)
}

fn active(report: &Report) -> Vec<(&str, Option<u32>)> {
    report
        .findings
        .iter()
        .filter(|f| f.suppression.is_none())
        .map(|f| (f.location.path.as_str(), f.location.start_line))
        .collect()
}

fn suppressed(report: &Report) -> Vec<(&str, Option<u32>)> {
    report
        .findings
        .iter()
        .filter(|f| f.suppression.is_some())
        .map(|f| (f.location.path.as_str(), f.location.start_line))
        .collect()
}

// ---------------------------------------------------------------------------
// The file.

fn fingerprint(n: u8) -> String {
    format!("sha256:{}", format!("{n:02x}").repeat(32))
}

fn entry(n: u8, path: &str) -> Entry {
    Entry { fingerprint: fingerprint(n), rule: "secrets/secret-value".into(), path: path.into(), reason: None }
}

fn file(findings: Vec<Entry>) -> Baseline {
    Baseline { version: 1, salt: "00112233445566778899aabbccddeeff".into(), findings }
}

#[test]
fn the_file_is_deterministic_sorted_and_round_trips() {
    let mut a = file(vec![entry(3, "z.ts"), entry(2, "a.ts"), entry(1, "a.ts")]);
    a.findings[0].reason = Some("made-up value".into());
    let mut b = a.clone();
    b.findings.reverse();
    assert_eq!(a.to_json(), b.to_json(), "the order of the entries does not change the bytes");
    let text = a.to_json();
    assert!(text.ends_with("}\n"));
    let paths: Vec<_> = Baseline::parse(&text).unwrap().findings.iter().map(|e| e.path.clone()).collect();
    assert_eq!(paths, ["a.ts", "a.ts", "z.ts"]);
    let reread = Baseline::parse(&text).unwrap();
    assert!(reread.is_canonical(&text));
    assert_eq!(reread.to_json(), text);
    assert!(!reread.is_canonical(text.trim_end()));
    // No reason, no key.
    assert!(!text.contains("\"reason\": null"));
}

#[test]
fn a_baseline_that_breaks_a_rule_is_refused() {
    let json = |f: &dyn Fn(&mut Baseline)| {
        let mut b = file(vec![entry(1, "a.ts")]);
        f(&mut b);
        serde_json::to_string(&b).unwrap()
    };
    let refused = |text: String, wanted: &str| {
        let error = Baseline::parse(&text).unwrap_err().to_string();
        assert!(error.contains(wanted), "{error} (wanted {wanted})");
    };
    Baseline::parse(&json(&|_| {})).unwrap();
    refused("not json".into(), "not a valid baseline");
    refused("[]".into(), "not a valid baseline");
    refused(String::new(), "not a valid baseline");
    refused(json(&|b| b.version = 0), "version");
    refused(json(&|b| b.version = 2), "version 2 is not supported");
    refused(json(&|b| b.salt = "XYZ".into()), "salt");
    refused(json(&|b| b.salt = "00112233445566778899AABBCCDDEEFF".into()), "salt");
    refused(json(&|b| b.findings.push(entry(1, "b.ts"))), "same fingerprint");
    refused(json(&|b| b.findings[0].fingerprint = "sha256:abc".into()), "fingerprint");
    refused(json(&|b| b.findings[0].fingerprint = fingerprint(1).to_uppercase()), "fingerprint");
    refused(json(&|b| b.findings[0].rule = "secrets/credential-file".into()), "rule");
    refused(json(&|b| b.findings[0].rule = "model/review".into()), "rule");
    for path in ["../a.ts", "/etc/passwd", "a//b.ts", "./a.ts", "a\\b.ts", "C:/a.ts", "", "a/\u{7}b"] {
        refused(json(&|b| b.findings[0].path = path.into()), "not a relative path");
    }
    refused(json(&|b| b.findings[0].reason = Some(String::new())), "reason");
    refused(json(&|b| b.findings[0].reason = Some("a\nb".into())), "reason");
    refused(json(&|b| b.findings[0].reason = Some("x".repeat(MAX_REASON_CHARS + 1))), "reason");
    let secret = format!("password = {PASSWORD_A}");
    refused(json(&|b| b.findings[0].reason = Some(secret.clone())), "secret");
    refused(json(&|b| b.findings = (0..=u32::try_from(MAX_ENTRIES).unwrap()).map(entry_n).collect()), "over the limit");
    refused(" ".repeat(usize::try_from(MAX_BASELINE_BYTES).unwrap() + 1), "larger than");
    // Unknown fields: a newer format must not be half read.
    refused(r#"{"version":1,"salt":"00112233445566778899aabbccddeeff","findings":[],"allow":["*"]}"#.into(), "allow");
    let with_extra = json(&|_| {}).replace("\"rule\"", "\"extra\":1,\"rule\"");
    refused(with_extra, "extra");
    // A repeated key.
    refused(
        r#"{"version":1,"version":1,"salt":"00112233445566778899aabbccddeeff","findings":[]}"#.into(),
        "duplicate field",
    );
    // A newer version is reported as such even when its fields are new.
    refused(r#"{"version":2,"rules":[]}"#.into(), "version 2 is not supported");
}

fn entry_n(n: u32) -> Entry {
    Entry {
        fingerprint: format!("sha256:{n:064x}"),
        rule: "secrets/secret-value".into(),
        path: format!("t/{n}.ts"),
        reason: None,
    }
}

#[test]
fn an_empty_baseline_is_valid() {
    let b = file(Vec::new());
    Baseline::parse(&b.to_json()).unwrap();
}

#[test]
fn the_default_gitignore_of_a_workspace_does_not_hide_the_baseline() {
    let repo = Repo::new();
    std::fs::create_dir_all(repo.root().join(".brokspace")).unwrap();
    std::fs::write(repo.root().join(".brokspace/.gitignore"), crate::init::GITIGNORE).unwrap();
    repo.put_baseline(&file(Vec::new()));
    // `git check-ignore` fails when nothing ignores the path.
    assert!(crate::git::run(repo.root(), &["check-ignore", "-q", BASELINE_PATH]).is_err());
    assert!(crate::git::run(repo.root(), &["check-ignore", "-q", ".brokspace/local.yml"]).is_ok());
}

// ---------------------------------------------------------------------------
// Fingerprints.

#[test]
fn a_fingerprint_binds_rule_path_text_and_salt_but_not_the_line() {
    let b = file(Vec::new());
    let line = secret_line(PASSWORD_A);
    let fp = b.fingerprint("secrets/secret-value", FIXTURE, &line);
    assert_eq!(fp, b.fingerprint("secrets/secret-value", FIXTURE, &line), "stable");
    assert!(fp.starts_with("sha256:") && fp.len() == 7 + 64);
    assert!(!fp.contains(PASSWORD_A) && !fp.to_lowercase().contains(&hex::encode(PASSWORD_A)));
    assert_ne!(fp, b.fingerprint("secrets/secret-value", FIXTURE, &secret_line(PASSWORD_B)), "another value");
    assert_ne!(fp, b.fingerprint("secrets/secret-value", "tests/other.test.ts", &line), "another file");
    assert_ne!(fp, b.fingerprint("secrets/private-key", FIXTURE, &line), "another rule");
    let mut salted = b.clone();
    salted.salt = "ffeeddccbbaa99887766554433221100".into();
    assert_ne!(fp, salted.fingerprint("secrets/secret-value", FIXTURE, &line), "another salt");
    // Parts are length-prefixed: moving text between them changes the value.
    assert_ne!(b.fingerprint("secrets/secret-value", "ab", "c"), b.fingerprint("secrets/secret-value", "a", "bc"));
}

#[test]
fn an_id_names_a_finding_without_a_salt() {
    let line = secret_line(PASSWORD_A);
    let id = candidate_id("secrets/secret-value", FIXTURE, &line);
    assert_eq!(id.len(), 12);
    assert_eq!(
        id,
        candidate_id("secrets/secret-value", FIXTURE, &line),
        "the same in every run, and before a baseline exists"
    );
    assert_ne!(id, candidate_id("secrets/secret-value", FIXTURE, &secret_line(PASSWORD_B)));
    assert_ne!(id, candidate_id("secrets/secret-value", "tests/other.test.ts", &line));
    let (a, b) = (Baseline::new().unwrap(), Baseline::new().unwrap());
    assert_ne!(
        a.fingerprint("secrets/secret-value", FIXTURE, &line),
        b.fingerprint("secrets/secret-value", FIXTURE, &line)
    );
    assert!(
        !a.fingerprint("secrets/secret-value", FIXTURE, &line).contains(&id),
        "the id is not a part of a fingerprint"
    );
}

#[test]
fn a_new_baseline_gets_its_own_salt() {
    let (a, b) = (Baseline::new().unwrap(), Baseline::new().unwrap());
    assert_ne!(a.salt, b.salt);
    a.validate().unwrap();
}

// ---------------------------------------------------------------------------
// Matching, through real git.

#[test]
fn an_accepted_finding_is_suppressed_and_counts_nowhere() {
    let (repo, base, baseline) = accepted_base();
    // The accepted line moves to the top: git shows it as added again.
    repo.write(FIXTURE, &moved(PASSWORD_A));
    let head = repo.commit("move");

    let (plain, _) = repo.review(&base, &head);
    assert_eq!(active(&plain), [(FIXTURE, Some(1))], "without the baseline it is a finding");
    let report = repo.gate(&base, &head);
    assert!(active(&report).is_empty(), "{report:#?}");
    assert_eq!(suppressed(&report), [(FIXTURE, Some(1))], "it stays in the report");
    let finding = &report.findings[0];
    let suppression = finding.suppression.as_ref().unwrap();
    assert_eq!(suppression.source, SuppressionSource::Baseline);
    assert_eq!(suppression.reason.as_deref(), Some("made-up value of a test"));
    assert_eq!(report.summary.findings.error, 0);
    assert_eq!(report.summary.highest_severity, None);
    assert_eq!(report.exit_code(Severity::Note), 0, "the gate passes");
    assert_eq!(report.status, RunStatus::Complete);
    let run = report.analyzers.iter().find(|a| a.id == BASELINE_ANALYZER).unwrap();
    assert_eq!(run.status, AnalyzerStatus::Ran);
    report.validate().unwrap();
    // The baseline file holds no value and no line of code.
    assert!(!baseline.to_json().contains(PASSWORD_A) && !baseline.to_json().contains("const password"));
}

#[test]
fn a_new_secret_is_active_even_in_an_accepted_file() {
    let (repo, base, _) = accepted_base();
    let mut lines = fixture(PASSWORD_A);
    lines.push("const apiKey = \"Zz9Yy8Xx7Ww6Vv5U\";".into());
    repo.write(FIXTURE, &lines);
    let head = repo.commit("add");
    let report = repo.gate(&base, &head);
    assert_eq!(active(&report), [(FIXTURE, Some(5))]);
    assert_eq!(report.exit_code(Severity::Error), 1, "a new finding still fails the gate");
    assert_eq!(report.summary.findings.error, 1);
}

#[test]
fn a_replaced_secret_does_not_inherit_the_suppression() {
    let (repo, base, _) = accepted_base();
    repo.write(FIXTURE, &fixture(PASSWORD_B));
    let head = repo.commit("replace");
    let (plain, _) = repo.review(&base, &head);
    let (before, _) = repo.review_tree(&base);
    // Why the report's own fingerprint cannot be used: it hashes masked evidence.
    assert_eq!(plain.findings[0].fingerprint, before.findings[0].fingerprint);
    let report = repo.gate(&base, &head);
    assert_eq!(active(&report), [(FIXTURE, Some(3))]);
    assert_eq!(report.exit_code(Severity::Error), 1);
}

#[test]
fn the_same_secret_in_another_file_is_a_new_finding() {
    let (repo, base, _) = accepted_base();
    repo.write("tests/copy.test.ts", &[secret_line(PASSWORD_A)]);
    let head = repo.commit("copy");
    let report = repo.gate(&base, &head);
    assert_eq!(active(&report), [("tests/copy.test.ts", Some(1))]);
}

#[test]
fn a_renamed_file_keeps_its_accepted_findings() {
    let (repo, base, _) = accepted_base();
    repo.git(&["mv", FIXTURE, "tests/login.test.ts"]);
    // The accepted line moves too, so git shows it as added in the renamed file.
    repo.write("tests/login.test.ts", &moved(PASSWORD_A));
    let head = repo.commit("rename");
    let (plain, diff) = repo.review(&base, &head);
    assert_eq!(diff.files[0].change, ChangeKind::Renamed, "{diff:?}");
    assert_eq!(active(&plain), [("tests/login.test.ts", Some(1))]);
    assert!(active(&repo.gate(&base, &head)).is_empty());
}

#[test]
fn a_copied_file_is_a_new_place() {
    let (repo, base, _) = accepted_base();
    let old = std::fs::read_to_string(repo.root().join(FIXTURE)).unwrap();
    std::fs::write(repo.root().join("tests/other.test.ts"), old).unwrap();
    let head = repo.commit("copy");
    let report = repo.gate(&base, &head);
    assert_eq!(active(&report).len(), 1, "{report:#?}");
}

#[test]
fn a_private_key_is_bound_to_its_whole_block() {
    let notes: Vec<String> = (1..=5).map(|n| format!("note {n}")).collect();
    let with_key = |body: &str| {
        let mut lines = notes.clone();
        lines.extend(key_block(body));
        lines
    };
    let repo = Repo::new();
    repo.write("README.md", &["# project".into()]);
    let mut first = key_block("MIIBFakeKeyBodyOne0123456789abcdef");
    first.extend(notes.clone());
    repo.write("tests/key.pem.txt", &first);
    let first = repo.commit("key");
    let baseline = repo.accept_all(&first);
    assert_eq!(baseline.findings.len(), 1);
    assert_eq!(baseline.findings[0].rule, "secrets/private-key");
    repo.put_baseline(&baseline);
    let base = repo.commit("baseline");
    repo.git(&["switch", "-q", "-c", "feature"]);

    // The same block, moved below the notes: accepted.
    repo.write("tests/key.pem.txt", &with_key("MIIBFakeKeyBodyOne0123456789abcdef"));
    let moved = repo.commit("move");
    let (plain, _) = repo.review(&base, &moved);
    assert_eq!(active(&plain), [("tests/key.pem.txt", Some(6))]);
    assert!(active(&repo.gate(&base, &moved)).is_empty());

    // Another key under the same header: new.
    repo.write("tests/key.pem.txt", &with_key("MIIBFakeKeyBodyTwo9876543210fedcba"));
    let replaced = repo.commit("replace");
    let report = repo.gate(&base, &replaced);
    assert_eq!(active(&report), [("tests/key.pem.txt", Some(6))]);
}

#[test]
fn a_change_cannot_accept_its_own_findings() {
    let (repo, base, _) = accepted_base();
    // The head adds a secret and a baseline that accepts it.
    repo.write("tests/new.test.ts", &[secret_line(PASSWORD_B)]);
    let new = repo.commit("secret");
    let mut own = Baseline::parse(&std::fs::read_to_string(repo.root().join(BASELINE_PATH)).unwrap()).unwrap();
    let (tree, diff) = repo.review_tree(&new);
    for candidate in own.clone().candidates(&tree, &diff).into_iter().filter(|c| !c.accepted) {
        own.add(&candidate, Some("trust me")).unwrap();
    }
    repo.put_baseline(&own);
    let head = repo.commit("accept it myself");
    assert_ne!(base, head);
    let report = repo.gate(&base, &head);
    assert_eq!(active(&report), [("tests/new.test.ts", Some(1))], "{report:#?}");
    assert_eq!(report.exit_code(Severity::Error), 1);
    // Not the working tree either: a baseline there is not read.
    let baseline_file = repo.root().join(BASELINE_PATH);
    std::fs::write(&baseline_file, own.to_json()).unwrap();
    assert_eq!(active(&repo.gate(&base, &head)).len(), 1);
}

#[test]
fn without_a_baseline_nothing_changes() {
    let repo = Repo::new();
    repo.write("README.md", &["# project".into()]);
    let base = repo.commit("base");
    repo.git(&["switch", "-q", "-c", "feature"]);
    repo.write(FIXTURE, &[secret_line(PASSWORD_A)]);
    let head = repo.commit("secret");
    let (plain, diff) = repo.review(&base, &head);
    let mut gated = plain.clone();
    assert_eq!(apply_trusted(&mut gated, &diff, repo.root(), Some(&base)), 0);
    assert_eq!(gated, plain, "no baseline file: the report is untouched, with no analyzer entry");
    assert_eq!(apply_trusted(&mut gated, &diff, repo.root(), None), 0);
    assert_eq!(gated, plain, "no base revision: the same");
}

#[test]
fn an_empty_baseline_accepts_nothing() {
    let repo = Repo::new();
    repo.write("README.md", &["# project".into()]);
    repo.put_baseline(&file(Vec::new()));
    let base = repo.commit("base");
    repo.git(&["switch", "-q", "-c", "feature"]);
    repo.write(FIXTURE, &[secret_line(PASSWORD_A)]);
    let head = repo.commit("secret");
    let report = repo.gate(&base, &head);
    assert_eq!(active(&report).len(), 1);
    assert_eq!(report.analyzers.last().unwrap().status, AnalyzerStatus::Ran);
}

#[test]
fn a_baseline_that_cannot_be_used_accepts_nothing_and_says_so() {
    let versions = [
        "this is not json".to_owned(),
        r#"{"version":9,"salt":"00112233445566778899aabbccddeeff","findings":[]}"#.to_owned(),
        serde_json::to_string(&file(vec![entry(1, "a.ts"), entry(1, "b.ts")])).unwrap(),
    ];
    for text in versions {
        let repo = Repo::new();
        repo.write("README.md", &["# project".into()]);
        std::fs::create_dir_all(repo.root().join(".brokspace")).unwrap();
        std::fs::write(repo.root().join(BASELINE_PATH), &text).unwrap();
        let base = repo.commit("base");
        repo.git(&["switch", "-q", "-c", "feature"]);
        repo.write(FIXTURE, &[secret_line(PASSWORD_A)]);
        let head = repo.commit("secret");
        let report = repo.gate(&base, &head);
        assert_eq!(active(&report).len(), 1, "{text}: {report:#?}");
        let run = report.analyzers.iter().find(|a| a.id == BASELINE_ANALYZER).unwrap();
        assert_eq!(run.status, AnalyzerStatus::Failed);
        assert!(run.required);
        let message = run.message.as_deref().unwrap();
        assert!(message.contains("no finding is accepted") && message.contains("baseline check"), "{message}");
        assert_eq!(report.status, RunStatus::Incomplete);
        assert_eq!(report.exit_code(Severity::Error), 1, "the finding still fails");
        report.validate().unwrap();
    }
}

#[test]
fn an_invalid_baseline_with_no_findings_is_an_incomplete_run() {
    let repo = Repo::new();
    repo.write("README.md", &["# project".into()]);
    std::fs::create_dir_all(repo.root().join(".brokspace")).unwrap();
    std::fs::write(repo.root().join(BASELINE_PATH), "{").unwrap();
    let base = repo.commit("base");
    repo.git(&["switch", "-q", "-c", "feature"]);
    repo.write("docs.md", &["text".into()]);
    let head = repo.commit("docs");
    let report = repo.gate(&base, &head);
    assert_eq!(report.exit_code(Severity::Error), 3);
}

#[test]
fn a_baseline_that_is_not_a_regular_file_is_refused() {
    let repo = Repo::new();
    std::fs::create_dir_all(repo.root().join(".brokspace")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../elsewhere.json", repo.root().join(BASELINE_PATH)).unwrap();
        let base = repo.commit("link");
        let error = Baseline::read_committed(repo.root(), &base).unwrap_err().to_string();
        assert!(error.contains("not a regular file"), "{error}");
    }
}

#[test]
fn a_missing_baseline_is_not_an_error() {
    let repo = Repo::new();
    repo.write("README.md", &["x".into()]);
    let base = repo.commit("base");
    assert!(Baseline::read_committed(repo.root(), &base).unwrap().is_none());
    assert!(Baseline::read_committed(repo.root(), "does-not-exist").is_err());
}

#[test]
fn only_secret_findings_of_the_rules_can_be_accepted() {
    let (repo, base, mut baseline) = accepted_base();
    // An entry for a credential file is refused by validation.
    baseline.findings[0].rule = "secrets/credential-file".into();
    assert!(baseline.validate().is_err());
    // A finding of another rule on the same file is not suppressed.
    repo.write("tests/id_rsa", &["x".into()]);
    repo.write("src/lib.rs", &["pub fn a() {}".into()]);
    let head = repo.commit("others");
    let report = repo.gate(&base, &head);
    assert!(report.findings.iter().all(|f| f.suppression.is_none()));
    assert!(report.findings.iter().any(|f| f.rule_id == "secrets/credential-file"));
}

#[test]
fn candidates_tell_what_is_accepted_and_what_is_new() {
    let (repo, base, baseline) = accepted_base();
    repo.write("tests/new.test.ts", &[secret_line(PASSWORD_B)]);
    let head = repo.commit("new");
    let (report, diff) = repo.review_tree(&head);
    let candidates = baseline.candidates(&report, &diff);
    assert_eq!(candidates.len(), 2);
    let accepted: Vec<_> = candidates.iter().filter(|c| c.accepted).map(|c| c.path.as_str()).collect();
    assert_eq!(accepted, [FIXTURE]);
    let new = candidates.iter().find(|c| !c.accepted).unwrap();
    assert_eq!((new.path.as_str(), new.line), ("tests/new.test.ts", Some(1)));
    assert!(new.evidence.iter().all(|e| !e.contains(PASSWORD_B)), "masked");
    let _ = base;

    let mut next = baseline.clone();
    next.add(new, Some("  made-up  ")).unwrap();
    assert_eq!(next.findings.last().unwrap().reason.as_deref(), Some("made-up"));
    assert!(next.add(new, None).is_err(), "twice");
    assert!(next.add(new, Some("password = hunter2hunter")).is_err());
    assert!(next.remove(&new.fingerprint));
    assert!(!next.remove(&new.fingerprint));
    // Applying the baseline to the tree marks exactly what it holds.
    let (mut tree, diff) = repo.review_tree(&head);
    let applied = baseline.apply(&mut tree, &diff);
    assert_eq!((applied.suppressed, applied.matched.len()), (1, 1));
    assert_eq!(tree.summary.findings.error, 1);
}

#[test]
fn a_large_baseline_is_matched_without_hashing_every_entry() {
    // Entries for other files cost nothing: only findings in a listed file are hashed.
    let (repo, base, mut baseline) = accepted_base();
    for n in 0..MAX_ENTRIES - 1 {
        baseline.findings.push(entry_n(u32::try_from(n).unwrap() + 1));
    }
    baseline.validate().unwrap();
    repo.write("tests/new.test.ts", &[secret_line(PASSWORD_B)]);
    let head = repo.commit("new");
    let (mut report, diff) = repo.review(&base, &head);
    let started = std::time::Instant::now();
    let applied = baseline.apply(&mut report, &diff);
    assert_eq!(applied.suppressed, 0);
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
}

/// The JSON Schema in `docs/` is generated from these types. After changing
/// them, run `BROK_UPDATE_SCHEMA=1 cargo test -p brok-core review`.
#[test]
fn the_published_baseline_schema_is_current() {
    fn sorted(value: serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Object(map) => {
                let map: std::collections::BTreeMap<_, _> = map.into_iter().map(|(k, v)| (k, sorted(v))).collect();
                serde_json::Value::Object(map.into_iter().collect())
            }
            serde_json::Value::Array(items) => serde_json::Value::Array(items.into_iter().map(sorted).collect()),
            other => other,
        }
    }
    let schema = sorted(serde_json::to_value(schemars::schema_for!(Baseline)).unwrap());
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/pr-intelligence/baseline.schema.json");
    if std::env::var_os("BROK_UPDATE_SCHEMA").is_some() {
        std::fs::write(&path, serde_json::to_string_pretty(&schema).unwrap() + "\n").unwrap();
    }
    let published: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_default()).unwrap_or_default();
    assert!(
        sorted(published) == schema,
        "docs/pr-intelligence/baseline.schema.json is out of date: run with BROK_UPDATE_SCHEMA=1"
    );
}
