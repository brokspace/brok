//! `brok review --report` against real git repositories: every analyzer,
//! every exit code, `--head` read from git objects, the three formats, and
//! `brok review` without `--report` working as before.

use std::path::Path;
use std::process::{Command, Output};

use brok_core::review::{AnalyzerStatus, ChangeKind, Report, RunStatus, TargetKind, VerificationResult};
use serde_json::Value;

fn brok(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_brok"))
        .args(args)
        .current_dir(dir)
        // Keep the test away from the user's models, defaults and approvals.
        .env("BROK_MODELS_DIR", dir.join(".models"))
        .env("BROKSPACE_HOME", dir.join(".home"))
        .env("BROK_CONFIG_DIR", dir.join(".config"))
        .env("NO_COLOR", "1")
        .output()
        .expect("brok runs")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

/// A repository with one commit holding `files`.
fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    // The test's own folders are not part of the change.
    write(dir.path(), ".gitignore", ".home/\n.config/\n.models/\n");
    for (path, body) in files {
        write(dir.path(), path, body);
    }
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "base"]);
    dir
}

fn write(dir: &Path, path: &str, body: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Runs `brok review --report <args>` and reads the report it printed.
fn report(dir: &Path, args: &[&str], code: i32) -> Report {
    let mut all = vec!["review", "--report"];
    all.extend(args);
    let output = brok(dir, &all);
    assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
    Report::from_json(&String::from_utf8(output.stdout).unwrap()).expect("a valid report")
}

fn rules(report: &Report) -> Vec<(&str, &str, Option<u32>)> {
    report.findings.iter().map(|f| (f.rule_id.as_str(), f.location.path.as_str(), f.location.start_line)).collect()
}

fn file<'a>(report: &'a Report, path: &str) -> &'a brok_core::review::ReportFile {
    report.files.iter().find(|f| f.path == path).unwrap_or_else(|| panic!("{path} not in the report"))
}

fn analyzer(report: &Report, id: &str) -> AnalyzerStatus {
    report.analyzers.iter().find(|a| a.id == id).unwrap_or_else(|| panic!("no analyzer {id}")).status
}

#[test]
fn secrets_are_found_masked_and_placeholders_are_not() {
    let dir = repo(&[("src/app.rs", "fn main() {}\n")]);
    let token = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
    write(
        dir.path(),
        "src/app.rs",
        &format!(
            "fn main() {{}}\nconst TOKEN: &str = \"{token}\";\nlet password = \"${{DB_PASSWORD}}\";\nlet api_key = \"changeme\";\napi_key: \"hunter2hunter2\"\n"
        ),
    );
    write(dir.path(), "keys/test.txt", "-----BEGIN RSA PRIVATE KEY-----\nMIIB\n-----END RSA PRIVATE KEY-----\n");
    write(dir.path(), ".env", "SECRET=zebra-value\n");
    write(dir.path(), ".env.example", "SECRET=\n");
    git(dir.path(), &["add", "-A"]);

    let r = report(dir.path(), &[], 1);
    assert_eq!(r.target.kind, TargetKind::WorkingTree);
    assert_eq!(
        rules(&r).into_iter().filter(|(rule, ..)| rule.starts_with("secrets/")).collect::<Vec<_>>(),
        [
            ("secrets/credential-file", ".env", None),
            ("secrets/private-key", "keys/test.txt", Some(1)),
            ("secrets/secret-value", "src/app.rs", Some(2)),
            ("secrets/secret-value", "src/app.rs", Some(5)),
        ],
        "the placeholders on lines 3 and 4 and .env.example are not secrets"
    );
    let text = serde_json::to_string(&r).unwrap();
    for secret in [token.as_str(), "hunter2hunter2", "zebra-value", "MIIB"] {
        assert!(!text.contains(secret), "{secret} leaked into the report");
    }
    let value = r.findings.iter().find(|f| f.rule_id == "secrets/secret-value").unwrap();
    assert_eq!(
        (value.severity, value.confidence),
        (brok_core::review::Severity::Error, brok_core::review::Confidence::Low)
    );
    assert!(value.evidence[0].contains("[secret]"), "{:?}", value.evidence);
    let env = file(&r, ".env");
    assert!(!env.analyzed && env.reason.as_deref().unwrap().contains("credentials"));
    assert_eq!(analyzer(&r, "secrets"), AnalyzerStatus::Ran);
}

#[test]
fn binary_generated_and_large_files_are_not_analyzed() {
    let dir = repo(&[("README.md", "# x\n")]);
    std::fs::write(dir.path().join("logo.png"), [0_u8, 159, 146, 150, 0, 1]).unwrap();
    write(dir.path(), "Cargo.lock", "password = \"hunter2hunter2\"\n");
    write(
        dir.path(),
        "gen/api.go",
        "// Code generated by protoc. DO NOT EDIT.\npackage api\nvar token = \"hunter2hunter2\"\n",
    );
    // 1.2 MB in 6,000 lines: over the size limit, under the line limit.
    let big = format!("let password = \"hunter2hunter2\";\n{}", format!("{}\n", "y".repeat(199)).repeat(6_000));
    write(dir.path(), "data/big.txt", &big);
    write(dir.path(), "docs/guide.md", "Plain text.\n");
    git(dir.path(), &["add", "-A"]);

    let r = report(dir.path(), &[], 0);
    assert_eq!(r.status, RunStatus::Partial, "some files were not analyzed");
    assert!(r.findings.iter().all(|f| !f.rule_id.starts_with("secrets/")), "{:?}", rules(&r));
    let reason = |path| file(&r, path).reason.clone().unwrap_or_default();
    assert!(file(&r, "logo.png").binary && reason("logo.png") == "binary");
    assert!(reason("Cargo.lock").contains("generated"));
    assert!(reason("gen/api.go").contains("generated"), "{}", reason("gen/api.go"));
    assert!(reason("data/big.txt").contains("bytes"), "{}", reason("data/big.txt"));
    // Many changed lines are a reason too.
    write(dir.path(), "data/many.txt", &"z\n".repeat(10_001));
    git(dir.path(), &["add", "-A"]);
    let r = report(dir.path(), &[], 0);
    assert!(file(&r, "data/many.txt").reason.as_deref().unwrap().contains("changed lines"));
    assert!(file(&r, "docs/guide.md").analyzed);
    assert_eq!(analyzer(&r, "files"), AnalyzerStatus::Ran);
}

#[test]
fn source_without_a_nearby_test_change_is_a_low_confidence_note() {
    let dir = repo(&[
        ("crates/a/src/lib.rs", "pub fn a() {}\n"),
        ("crates/b/src/lib.rs", "pub fn b() {}\n"),
        ("crates/c/src/lib.rs", "pub fn c() {}\n"),
        ("crates/b/tests/b.rs", "#[test]\nfn b() {}\n"),
    ]);
    write(dir.path(), "crates/a/src/lib.rs", "pub fn a() {}\npub fn renamed_a() {}\n");
    write(dir.path(), "crates/b/src/lib.rs", "pub fn b() {}\npub fn more_b() {}\n");
    write(dir.path(), "crates/b/tests/b.rs", "#[test]\nfn b() {}\n#[test]\nfn more() {}\n");
    write(dir.path(), "crates/c/src/lib.rs", "pub fn c() {}\n#[cfg(test)]\nmod tests {}\n");
    write(dir.path(), "docs/notes.md", "Not source.\n");
    git(dir.path(), &["add", "-A"]);

    let r = report(dir.path(), &[], 0);
    assert_eq!(rules(&r), [("tests/source-without-test", "crates/a/src/lib.rs", None)]);
    let note = &r.findings[0];
    assert_eq!(
        (note.severity, note.confidence),
        (brok_core::review::Severity::Note, brok_core::review::Confidence::Low)
    );
    assert!(note.evidence[0].contains("crates/a/"), "{:?}", note.evidence);
    assert_eq!(file(&r, "crates/a/src/lib.rs").symbols, ["renamed_a"]);
    assert_eq!((file(&r, "crates/b/tests/b.rs").additions, file(&r, "crates/b/tests/b.rs").deletions), (2, 0));
    assert_eq!(r.status, RunStatus::Complete);

    // --fail-on note fails the same run.
    report(dir.path(), &["--fail-on", "note"], 1);
    report(dir.path(), &["--fail-on", "warning"], 0);
}

#[test]
fn an_empty_change_is_a_complete_clean_report() {
    let dir = repo(&[("a.rs", "fn a() {}\n")]);
    let r = report(dir.path(), &[], 0);
    assert!(r.files.is_empty() && r.findings.is_empty());
    assert_eq!(r.status, RunStatus::Complete);
    assert!(r.analyzers.iter().all(|a| a.status == AnalyzerStatus::Skipped), "{:?}", r.analyzers);
    assert!(r.verification.is_none());
}

#[test]
fn renames_and_staged_changes() {
    let dir = repo(&[("old.rs", "fn kept() {}\n"), ("tests/t.rs", "#[test]\nfn t() {}\n")]);
    git(dir.path(), &["mv", "old.rs", "new.rs"]);
    write(dir.path(), "tests/t.rs", "#[test]\nfn t() {}\n#[test]\nfn u() {}\n");
    let r = report(dir.path(), &["--staged"], 0);
    assert_eq!(r.target.kind, TargetKind::Staged);
    let renamed = file(&r, "new.rs");
    assert_eq!((renamed.change, renamed.old_path.as_deref()), (ChangeKind::Renamed, Some("old.rs")));
    // The unstaged test change is not part of a staged review.
    assert!(r.files.iter().all(|f| f.path != "tests/t.rs"));
}

#[test]
fn head_is_read_from_git_objects_without_a_checkout() {
    let dir = repo(&[("src/lib.rs", "pub fn a() {}\n")]);
    git(dir.path(), &["switch", "-q", "-c", "feature"]);
    write(dir.path(), "src/lib.rs", "pub fn a() {}\nlet password = \"hunter2hunter2\";\n");
    write(dir.path(), "src/gen.rs", "// @generated by a tool\nlet password = \"hunter2hunter2\";\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "feature"]);
    let head = git(dir.path(), &["rev-parse", "HEAD"]).trim().to_owned();
    git(dir.path(), &["switch", "-q", "main"]);
    let base = git(dir.path(), &["rev-parse", "HEAD"]).trim().to_owned();
    // On disk the generated file does not exist: only the objects can say it is generated.
    assert!(!dir.path().join("src/gen.rs").exists());
    let before = git(dir.path(), &["status", "--porcelain", "--ignored"]);

    let r = report(dir.path(), &["--head", "feature"], 1);
    assert_eq!(r.target.kind, TargetKind::Range);
    assert_eq!((r.target.base.as_deref(), r.target.head.as_deref()), (Some(base.as_str()), Some(head.as_str())));
    assert_eq!(
        rules(&r),
        [("secrets/secret-value", "src/lib.rs", Some(2)), ("tests/source-without-test", "src/lib.rs", None)]
    );
    assert!(file(&r, "src/gen.rs").reason.as_deref().unwrap().contains("generated"));
    // Same with an explicit base and a full commit id.
    let again = report(dir.path(), &["--base", "main", "--head", &head], 1);
    assert_eq!((again.target, again.findings, again.files), (r.target, r.findings, r.files));

    // Nothing changed: same branch, same files, no new files.
    assert_eq!(git(dir.path(), &["rev-parse", "--abbrev-ref", "HEAD"]).trim(), "main");
    assert_eq!(git(dir.path(), &["status", "--porcelain", "--ignored"]), before);
}

#[test]
fn formats_and_report_files() {
    let dir = repo(&[("src/a b.rs", "fn a() {}\n")]);
    write(dir.path(), "src/a b.rs", "fn a() {}\nlet password = \"hunter2hunter2\";\n");

    let out = brok(dir.path(), &["review", "--report", "out/report.md", "--format", "markdown"]);
    assert_eq!(out.status.code(), Some(1), "the folder does not exist: {}", stderr(&out));
    assert!(stderr(&out).contains("cannot write"), "{}", stderr(&out));
    std::fs::create_dir(dir.path().join("out")).unwrap();

    let out = brok(dir.path(), &["review", "--report", "out/report.md", "--format", "markdown"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(out.stdout.is_empty(), "the report goes to the file only");
    assert!(stderr(&out).contains("1 error(s)"), "{}", stderr(&out));
    let markdown = std::fs::read_to_string(dir.path().join("out/report.md")).unwrap();
    assert!(markdown.starts_with("# brok review\n"), "{markdown}");
    assert!(markdown.contains("## Findings") && markdown.contains("`secrets/secret-value` in `src/a b.rs:2`"));
    assert!(markdown.contains("## Analyzers") && markdown.contains("## Files"));
    assert!(!markdown.contains("hunter2hunter2"));

    let out = brok(dir.path(), &["review", "--report", "--format", "sarif"]);
    assert_eq!(out.status.code(), Some(1));
    let sarif: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(sarif["version"], "2.1.0");
    let run = &sarif["runs"][0];
    assert_eq!(run["tool"]["driver"]["name"], "brok");
    let rules: Vec<&str> =
        run["tool"]["driver"]["rules"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert!(rules.contains(&"secrets/secret-value"), "{rules:?}");
    let result = run["results"].as_array().unwrap().iter().find(|r| r["ruleId"] == "secrets/secret-value").unwrap();
    assert_eq!(result["level"], "error");
    assert_eq!(rules[result["ruleIndex"].as_u64().unwrap() as usize], "secrets/secret-value");
    let location = &result["locations"][0]["physicalLocation"];
    assert_eq!(location["artifactLocation"]["uri"], "src/a%20b.rs");
    assert_eq!(location["region"]["startLine"], 2);
    assert!(result["partialFingerprints"]["brokFingerprint/v1"].as_str().is_some_and(|f| f.len() == 32));
    assert_eq!(run["invocations"][0]["executionSuccessful"], true);

    // JSON is the default.
    let json = report(dir.path(), &["--format", "json"], 1);
    assert_eq!(json.findings, report(dir.path(), &[], 1).findings);
}

#[test]
fn usage_errors_exit_with_2() {
    let dir = repo(&[("a.rs", "fn a() {}\n")]);
    for args in [
        &["review", "--report", "--head", "no-such-branch"][..],
        &["review", "--report", "--base=--upload-pack=x"],
        &["review", "--head", "main"],
        &["review", "--format", "sarif"],
        &["review", "--report", "--json"],
        &["review", "--report", "--provider", "ollama"],
        &["review", "--report", "--staged", "--head", "main"],
        &["review", "--report", "--fail-on", "fatal"],
        &["review", "--yes"],
        &["review", "--report", "--verify", "default"],
    ] {
        let out = brok(dir.path(), args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
    }
    let outside = tempfile::tempdir().unwrap();
    let out = brok(outside.path(), &["review", "--report"]);
    assert_eq!(out.status.code(), Some(1), "an operational error: {}", stderr(&out));
    assert!(stderr(&out).contains("not in a git repository"));
}

/// A repository with a brok workspace and checks: `passes`, `fails` and `absent`.
fn repo_with_checks() -> tempfile::TempDir {
    let dir = repo(&[("src/lib.rs", "pub fn a() {}\n"), ("tests/a.rs", "#[test]\nfn a() {}\n")]);
    let init = brok(
        dir.path(),
        &["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"],
    );
    assert!(init.status.success(), "init failed: {}", stderr(&init));
    let config = dir.path().join(".brokspace/brok.yml");
    let mut yaml = std::fs::read_to_string(&config).unwrap();
    yaml.push_str(
        "validation:\n  profiles:\n    passes:\n      steps:\n        - name: version\n          command: git\n          args: ['--version']\n    fails:\n      steps:\n        - name: broken\n          command: git\n          args: [no-such-command]\n    absent:\n      steps:\n        - name: missing\n          command: brok-no-such-program\n",
    );
    std::fs::write(config, yaml).unwrap();
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "checks"]);
    write(dir.path(), "src/lib.rs", "pub fn a() {}\npub fn b() {}\n");
    write(dir.path(), "tests/a.rs", "#[test]\nfn a() {}\n#[test]\nfn b() {}\n");
    dir
}

#[test]
fn verify_runs_a_profile_only_when_approved() {
    let dir = repo_with_checks();
    let path = dir.path();

    // Not approved, no terminal: the required analyzer is unavailable.
    let r = report(path, &["--verify", "passes"], 3);
    assert_eq!(r.status, RunStatus::Incomplete);
    let checks = r.verification.as_ref().unwrap();
    assert!(!checks.approved);
    assert_eq!(checks.steps[0].status, "not_run");
    assert_eq!(analyzer(&r, "verify"), AnalyzerStatus::Unavailable);

    let r = report(path, &["--verify", "passes", "--yes"], 0);
    assert_eq!(r.verification.as_ref().unwrap().result, VerificationResult::Passed);
    assert_eq!(r.status, RunStatus::Complete);

    let r = report(path, &["--verify", "fails", "--yes"], 1);
    let checks = r.verification.unwrap();
    assert_eq!((checks.result, checks.steps[0].status.as_str()), (VerificationResult::Failed, "failed"));
    assert!(checks.steps[0].output.contains("no-such-command"), "{}", checks.steps[0].output);

    let r = report(path, &["--verify", "absent", "--yes"], 3);
    assert_eq!(r.verification.unwrap().steps[0].status, "unavailable");

    let unknown = brok(path, &["review", "--report", "--verify", "nope"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(stderr(&unknown).contains("absent, fails, passes"), "{}", stderr(&unknown));

    // Markdown shows the checks.
    let out = brok(path, &["review", "--report", "--format", "markdown", "--verify", "fails", "--yes"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("## Checks: profile `fails`"));
}

#[test]
fn verify_needs_the_reviewed_head_on_disk() {
    let dir = repo_with_checks();
    git(dir.path(), &["stash", "-q"]);
    git(dir.path(), &["switch", "-q", "-c", "feature"]);
    git(dir.path(), &["stash", "pop", "-q"]);
    git(dir.path(), &["commit", "-qam", "feature"]);
    git(dir.path(), &["switch", "-q", "main"]);

    let r = report(dir.path(), &["--head", "feature", "--verify", "passes", "--yes"], 3);
    let run = r.analyzers.iter().find(|a| a.id == "verify").unwrap();
    assert_eq!(run.status, AnalyzerStatus::Unavailable);
    assert!(run.message.as_deref().unwrap().contains("not the reviewed head"));
    assert!(r.verification.is_none());

    git(dir.path(), &["switch", "-q", "feature"]);
    report(dir.path(), &["--base", "main", "--head", "feature", "--verify", "passes", "--yes"], 0);
}

#[test]
fn review_without_report_works_as_before() {
    let dir = repo(&[("a.rs", "fn a() {}\n")]);
    let init = brok(
        dir.path(),
        &["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"],
    );
    assert!(init.status.success(), "init failed: {}", stderr(&init));
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "workspace"]);

    let out = brok(dir.path(), &["review"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(String::from_utf8_lossy(&out.stdout).contains("Nothing to review: the uncommitted changes are empty."));

    let out = brok(dir.path(), &["review", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let events: Vec<Value> =
        String::from_utf8_lossy(&out.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(events[0]["type"], "chunk");
    assert_eq!(events[1], serde_json::json!({"type": "done", "sources": []}));

    let out = brok(dir.path(), &["review", "--staged", "--base", "main"]);
    assert_eq!(out.status.code(), Some(2), "--staged and --base still conflict");
    let outside = tempfile::tempdir().unwrap();
    let out = brok(outside.path(), &["review"]);
    assert_eq!(out.status.code(), Some(1));
}
