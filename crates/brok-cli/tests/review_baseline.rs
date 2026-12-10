//! `brok review baseline` and the baseline in `brok review --report`, against
//! real git repositories and the real binary (brokspace/brok#497, ADR 0028):
//! nothing is accepted without being named and confirmed, the exit codes say
//! what is wrong, and a review reads the baseline from its base revision only.

use std::path::Path;
use std::process::{Command, Output};

use brok_core::review::{AnalyzerStatus, Report, RunStatus, SuppressionSource};
use serde_json::Value;

const BASELINE: &str = ".brokspace/review-baseline.json";
const FIXTURE: &str = "tests/auth.test.ts";

fn brok(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_brok"))
        .args(args)
        .current_dir(dir)
        .env("BROK_MODELS_DIR", dir.join(".models"))
        .env("BROKSPACE_HOME", dir.join(".home"))
        .env("BROK_CONFIG_DIR", dir.join(".config"))
        .env("NO_COLOR", "1")
        // No terminal: nothing here can be answered by a person.
        .stdin(std::process::Stdio::null())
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

fn write(dir: &Path, path: &str, body: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn code(output: &Output) -> i32 {
    output.status.code().expect("brok ended by itself")
}

/// A made-up token in a provider's format, built from pieces so that no file
/// of the repository holds one.
fn token(tail: &str) -> String {
    format!("{}_{}", "ghp", tail.repeat(4))
}

const FIRST: &str = "a1B2c3D4e5";
const SECOND: &str = "Z9y8X7w6V5";

fn fixture(value: &str) -> String {
    format!("import {{ login }} from './auth';\n// the helpers\nconst token = \"{value}\";\nlogin(token);\n")
}

fn moved(value: &str) -> String {
    format!("const token = \"{value}\";\nimport {{ login }} from './auth';\n// the helpers\nlogin(token);\n")
}

/// A repository on `main` with the fixture committed.
fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    write(dir.path(), ".gitignore", ".home/\n.config/\n.models/\n");
    write(dir.path(), "README.md", "# project\n");
    write(dir.path(), FIXTURE, &fixture(&token(FIRST)));
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "base"]);
    dir
}

/// The ids of the new findings, from the JSON preview.
fn preview(dir: &Path) -> Value {
    let out = brok(dir, &["review", "baseline", "init", "--json"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    serde_json::from_slice(&out.stdout).expect("JSON")
}

fn first_id(dir: &Path) -> String {
    preview(dir)["new"][0]["id"].as_str().expect("a finding").to_owned()
}

/// A repository whose base branch commits a baseline that accepts the fixture.
fn accepted() -> tempfile::TempDir {
    let dir = repo();
    let id = first_id(dir.path());
    let out = brok(dir.path(), &["review", "baseline", "init", "--accept", &id, "--reason", "made-up token", "--yes"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "baseline"]);
    dir
}

fn review(dir: &Path, args: &[&str]) -> (Output, Report) {
    let mut all = vec!["review", "--report"];
    all.extend_from_slice(args);
    let out = brok(dir, &all);
    let report = Report::from_json(&String::from_utf8_lossy(&out.stdout))
        .unwrap_or_else(|e| panic!("not a report ({e}): {}", text(&out)));
    (out, report)
}

fn branch(dir: &Path, body: &str) {
    git(dir, &["switch", "-q", "-c", "feature"]);
    write(dir, FIXTURE, body);
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", "head"]);
    git(dir, &["switch", "-q", "main"]);
}

// ---------------------------------------------------------------------------
// Maintaining the file.

#[test]
fn a_preview_writes_nothing_and_shows_ids_without_values() {
    let dir = repo();
    let out = brok(dir.path(), &["review", "baseline", "init"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    let shown = text(&out);
    assert!(shown.contains("New findings, not accepted (1)") && shown.contains("tests/auth.test.ts:3"), "{shown}");
    assert!(shown.contains("secrets/secret-value") && shown.contains("Nothing is changed without a choice"), "{shown}");
    assert!(!shown.contains(&token(FIRST)), "a value is never shown: {shown}");
    assert!(!dir.path().join(BASELINE).exists());
    let json = preview(dir.path());
    assert_eq!(json["new"][0]["line"], 3);
    assert_eq!(json["new"][0]["id"].as_str().unwrap().len(), 12);
    assert!(!json.to_string().contains(&token(FIRST)));
}

#[test]
fn an_accepted_finding_is_named_confirmed_and_written_deterministically() {
    let dir = repo();
    let id = first_id(dir.path());

    // Without --yes and without a terminal nothing is written.
    let out = brok(dir.path(), &["review", "baseline", "init", "--accept", &id]);
    assert_eq!(code(&out), 2, "{}", text(&out));
    assert!(text(&out).contains("not a terminal: pass --yes"));
    assert!(!dir.path().join(BASELINE).exists());

    let out = brok(dir.path(), &["review", "baseline", "init", "--accept", &id, "--reason", "made-up token", "--yes"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    let file = std::fs::read_to_string(dir.path().join(BASELINE)).unwrap();
    assert!(!file.contains(&token(FIRST)) && !file.contains("const token"), "{file}");
    let parsed: Value = serde_json::from_str(&file).unwrap();
    assert_eq!(parsed["version"], 1);
    assert_eq!(parsed["findings"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["findings"][0]["path"], FIXTURE);
    assert_eq!(parsed["findings"][0]["reason"], "made-up token");
    assert!(parsed["findings"][0]["fingerprint"].as_str().unwrap().starts_with("sha256:"));
    assert!(file.ends_with("}\n"));

    // It exists now: init refuses, update has nothing to add, the id is accepted.
    let out = brok(dir.path(), &["review", "baseline", "init", "--accept", &id, "--yes"]);
    assert_eq!(code(&out), 2);
    assert!(text(&out).contains("exists already"), "{}", text(&out));
    let out = brok(dir.path(), &["review", "baseline", "update"]);
    assert_eq!(code(&out), 0);
    assert!(
        text(&out).contains("New findings, not accepted (0)")
            && text(&out).contains("Already accepted and still found: 1")
    );
    assert_eq!(std::fs::read_to_string(dir.path().join(BASELINE)).unwrap(), file, "nothing was rewritten");
}

#[test]
fn ids_must_name_exactly_one_new_finding_and_nothing_is_accepted_in_bulk() {
    let dir = repo();
    let id = first_id(dir.path());
    for bad in ["abc", "zzzzzzzzzzzz", "00000000", &format!("{}x", &id[..8])] {
        let out = brok(dir.path(), &["review", "baseline", "init", "--accept", bad, "--yes"]);
        assert_eq!(code(&out), 2, "{bad}: {}", text(&out));
    }
    // No flag accepts everything.
    for flag in ["--all", "--accept-all", "--yes-to-all"] {
        let out = brok(dir.path(), &["review", "baseline", "init", flag]);
        assert_eq!(code(&out), 2, "{flag}");
    }
    // A reason needs something to be a reason for.
    assert_eq!(code(&brok(dir.path(), &["review", "baseline", "init", "--reason", "x"])), 2);
    // The reason is checked as a baseline entry is.
    let out = brok(
        dir.path(),
        &["review", "baseline", "init", "--accept", &id, "--reason", "password = hunter2hunter", "--yes"],
    );
    assert_eq!(code(&out), 2, "{}", text(&out));
    assert!(!dir.path().join(BASELINE).exists());
}

#[test]
fn a_second_finding_is_added_by_update_and_a_stale_one_removed() {
    let dir = accepted();
    write(dir.path(), "tests/new.test.ts", &format!("const token = \"{}\";\n", token(SECOND)));
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "new"]);
    let out = brok(dir.path(), &["review", "baseline", "update", "--json"]);
    let update: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(update["new"].as_array().unwrap().len(), 1, "{update}");
    assert_eq!(update["accepted_and_found"], 1);
    let id = update["new"][0]["id"].as_str().unwrap().to_owned();
    let out = brok(
        dir.path(),
        &["review", "baseline", "update", "--accept", &id, "--reason", "second made-up token", "--yes"],
    );
    assert_eq!(code(&out), 0, "{}", text(&out));
    let list = brok(dir.path(), &["review", "baseline", "list"]);
    let shown = text(&list);
    assert_eq!(code(&list), 0);
    assert!(
        shown.contains("2 accepted finding(s)") && shown.contains(FIXTURE) && shown.contains("tests/new.test.ts"),
        "{shown}"
    );
    assert!(
        shown.contains("made-up token") && shown.contains("second made-up token") && !shown.contains(&token(FIRST)),
        "{shown}"
    );
    assert_eq!(code(&brok(dir.path(), &["review", "baseline", "check"])), 0);
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "accept the second"]);

    // The second file goes away: its entry is stale.
    git(dir.path(), &["rm", "-q", "tests/new.test.ts"]);
    git(dir.path(), &["commit", "-qm", "remove it"]);
    let out = brok(dir.path(), &["review", "baseline", "check"]);
    assert_eq!(code(&out), 1, "{}", text(&out));
    assert!(text(&out).contains("1 stale entry") && text(&out).contains("tests/new.test.ts"), "{}", text(&out));
    assert_eq!(code(&brok(dir.path(), &["review", "baseline", "check", "--allow-stale"])), 0);
    assert_eq!(code(&brok(dir.path(), &["review", "baseline", "check", "--no-stale"])), 0);
    // Removing needs --yes as everything else does.
    let before = std::fs::read_to_string(dir.path().join(BASELINE)).unwrap();
    let out = brok(dir.path(), &["review", "baseline", "update", "--remove-stale"]);
    assert_eq!(code(&out), 2, "{}", text(&out));
    assert_eq!(std::fs::read_to_string(dir.path().join(BASELINE)).unwrap(), before);
    let out = brok(dir.path(), &["review", "baseline", "update", "--remove-stale", "--yes"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    assert!(text(&out).contains("1 removed"), "{}", text(&out));
    assert_eq!(code(&brok(dir.path(), &["review", "baseline", "check"])), 0);
    let after: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join(BASELINE)).unwrap()).unwrap();
    assert_eq!(after["findings"].as_array().unwrap().len(), 1);
    assert_eq!(after["salt"], serde_json::from_str::<Value>(&before).unwrap()["salt"], "the salt is kept");
}

#[test]
fn an_entry_is_removed_by_id() {
    let dir = accepted();
    let list = brok(dir.path(), &["review", "baseline", "list"]);
    let shown = text(&list);
    let fingerprint = shown.split_whitespace().find(|w| w.starts_with("sha256:")).unwrap().to_owned();
    let out = brok(dir.path(), &["review", "baseline", "update", "--remove", &fingerprint[7..19], "--yes"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    let after: Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join(BASELINE)).unwrap()).unwrap();
    assert!(after["findings"].as_array().unwrap().is_empty());
    assert_eq!(code(&brok(dir.path(), &["review", "baseline", "update", "--remove", "ffffffffffff", "--yes"])), 2);
}

#[test]
fn check_says_what_is_wrong_with_a_baseline() {
    let dir = repo();
    // No file: nothing is accepted, and that is fine.
    let out = brok(dir.path(), &["review", "baseline", "check"]);
    assert_eq!(code(&out), 0);
    assert!(text(&out).contains("no finding is accepted"));
    let salt = "00112233445566778899aabbccddeeff";
    let fp = format!("sha256:{}", "ab".repeat(32));
    let entry =
        |path: &str| format!("{{\"fingerprint\":\"{fp}\",\"rule\":\"secrets/secret-value\",\"path\":\"{path}\"}}");
    for (body, wanted) in [
        ("{".to_owned(), "not a valid baseline"),
        (format!("{{\"version\":2,\"salt\":\"{salt}\",\"findings\":[]}}"), "version 2 is not supported"),
        (
            format!("{{\"version\":1,\"salt\":\"{salt}\",\"findings\":[{},{}]}}", entry("a.ts"), entry("b.ts")),
            "same fingerprint",
        ),
        (format!("{{\"version\":1,\"salt\":\"{salt}\",\"findings\":[{}]}}", entry("../a.ts")), "not a relative path"),
        (format!("{{\"version\":1,\"salt\":\"{salt}\",\"findings\":[],\"allow\":[\"*\"]}}"), "allow"),
    ] {
        write(dir.path(), BASELINE, &body);
        let out = brok(dir.path(), &["review", "baseline", "check"]);
        assert_eq!(code(&out), 1, "{body}: {}", text(&out));
        assert!(text(&out).contains(wanted), "{body}: {}", text(&out));
        // list says so too, and update refuses to build on a broken file.
        assert_eq!(code(&brok(dir.path(), &["review", "baseline", "list"])), 1);
        assert_eq!(code(&brok(dir.path(), &["review", "baseline", "update", "--remove-stale", "--yes"])), 1);
        assert_eq!(std::fs::read_to_string(dir.path().join(BASELINE)).unwrap(), body, "a broken file is left as it is");
    }
}

#[test]
fn check_at_reads_the_committed_file() {
    let dir = accepted();
    assert_eq!(code(&brok(dir.path(), &["review", "baseline", "check", "--at", "HEAD"])), 0);
    write(dir.path(), BASELINE, "{");
    assert_eq!(code(&brok(dir.path(), &["review", "baseline", "check"])), 1);
    assert_eq!(
        code(&brok(dir.path(), &["review", "baseline", "check", "--at", "HEAD"])),
        0,
        "HEAD still has the good one"
    );
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "break it"]);
    assert_eq!(code(&brok(dir.path(), &["review", "baseline", "check", "--at", "HEAD"])), 1);
    assert_eq!(code(&brok(dir.path(), &["review", "baseline", "check", "--at", "nope"])), 2);
}

#[test]
fn a_path_limits_the_scan_and_does_not_judge_other_entries() {
    let dir = accepted();
    let out = brok(dir.path(), &["review", "baseline", "check", "--path", "docs"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    let out = brok(dir.path(), &["review", "baseline", "update", "--path", "docs", "--json"]);
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(json["new"].as_array().unwrap().is_empty() && json["stale"].as_array().unwrap().is_empty(), "{json}");
    assert_eq!(code(&brok(dir.path(), &["review", "baseline", "update", "--path", "--bad", "--json"])), 2);
}

// ---------------------------------------------------------------------------
// In a review.

#[test]
fn a_review_suppresses_what_the_base_accepts_in_every_format() {
    let dir = accepted();
    branch(dir.path(), &moved(&token(FIRST)));
    let (out, report) = review(dir.path(), &["--head", "feature"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    assert_eq!(report.status, RunStatus::Complete);
    assert_eq!(report.findings.len(), 1);
    let finding = &report.findings[0];
    let suppression = finding.suppression.as_ref().expect("accepted");
    assert_eq!(suppression.source, SuppressionSource::Baseline);
    assert_eq!(suppression.reason.as_deref(), Some("made-up token"));
    assert_eq!((report.summary.findings.error, report.summary.highest_severity), (0, None));
    assert!(report.analyzers.iter().any(|a| a.id == "baseline" && a.status == AnalyzerStatus::Ran));
    assert!(text(&out).contains("1 finding(s) accepted by the baseline"));
    assert!(!String::from_utf8_lossy(&out.stdout).contains(&token(FIRST)));

    // The other formats keep it visible too.
    let md = brok(dir.path(), &["review", "--report", "--head", "feature", "--format", "markdown"]);
    let md = String::from_utf8_lossy(&md.stdout).into_owned();
    assert!(md.contains("Suppressed in the baseline: made-up token.") && md.contains("**Accepted:** 1"), "{md}");
    let sarif = brok(dir.path(), &["review", "--report", "--head", "feature", "--format", "sarif"]);
    let sarif: Value = serde_json::from_slice(&sarif.stdout).unwrap();
    let result = &sarif["runs"][0]["results"][0];
    assert_eq!(result["suppressions"][0]["kind"], "external");
    assert_eq!(result["suppressions"][0]["justification"], "made-up token");
    // And --fail-on note does not bring it back.
    assert_eq!(code(&brok(dir.path(), &["review", "--report", "--head", "feature", "--fail-on", "note"])), 0);
}

#[test]
fn a_new_secret_still_fails_after_a_match() {
    let dir = accepted();
    branch(dir.path(), &format!("{}const backup = \"{}\";\n", moved(&token(FIRST)), token(SECOND)));
    let (out, report) = review(dir.path(), &["--head", "feature"]);
    assert_eq!(code(&out), 1, "{}", text(&out));
    let active: Vec<_> = report.findings.iter().filter(|f| f.suppression.is_none()).collect();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].location.start_line, Some(5));
    assert_eq!(report.findings.len(), 2);
    assert_eq!(report.summary.findings.error, 1);
}

#[test]
fn a_change_cannot_accept_its_own_finding() {
    let dir = accepted();
    // The head adds a new token and a baseline that accepts it.
    git(dir.path(), &["switch", "-q", "-c", "feature"]);
    write(dir.path(), "tests/new.test.ts", &format!("const token = \"{}\";\n", token(SECOND)));
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "token"]);
    let id = update_id(dir.path());
    let out = brok(dir.path(), &["review", "baseline", "update", "--accept", &id, "--reason", "trust me", "--yes"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "accept it myself"]);
    git(dir.path(), &["switch", "-q", "main"]);

    let (out, report) = review(dir.path(), &["--head", "feature"]);
    assert_eq!(code(&out), 1, "{}", text(&out));
    let active: Vec<_> =
        report.findings.iter().filter(|f| f.suppression.is_none()).map(|f| f.location.path.as_str()).collect();
    assert_eq!(active, ["tests/new.test.ts"]);
}

fn update_id(dir: &Path) -> String {
    let out = brok(dir, &["review", "baseline", "update", "--json"]);
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    json["new"][0]["id"].as_str().expect("a new finding").to_owned()
}

#[test]
fn a_baseline_in_the_working_tree_or_the_head_is_never_read() {
    let dir = repo();
    // The base has no baseline. The working tree gets one, uncommitted.
    let id = first_id(dir.path());
    let out = brok(dir.path(), &["review", "baseline", "init", "--accept", &id, "--yes"]);
    assert_eq!(code(&out), 0, "{}", text(&out));
    git(dir.path(), &["switch", "-q", "-c", "feature"]);
    write(dir.path(), FIXTURE, &moved(&token(FIRST)));
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "move, with its own baseline"]);
    git(dir.path(), &["switch", "-q", "main"]);
    let _ = std::fs::remove_file(dir.path().join(BASELINE));
    let (out, report) = review(dir.path(), &["--head", "feature"]);
    assert_eq!(code(&out), 1, "{}", text(&out));
    assert!(report.findings.iter().all(|f| f.suppression.is_none()));
    assert!(report.analyzers.iter().all(|a| a.id != "baseline"), "no baseline in the base: no analyzer entry");
    // An uncommitted file next to a local review of the working tree is not read either.
    let id = first_id(dir.path());
    brok(dir.path(), &["review", "baseline", "init", "--accept", &id, "--yes"]);
    write(dir.path(), "tests/other.test.ts", &format!("const token = \"{}\";\n", token(FIRST)));
    git(dir.path(), &["add", "tests/other.test.ts"]);
    let (out, report) = review(dir.path(), &[]);
    assert_eq!(code(&out), 1, "{}", text(&out));
    assert!(report.findings.iter().all(|f| f.suppression.is_none()), "{report:#?}");
}

#[test]
fn a_baseline_that_cannot_be_used_accepts_nothing() {
    let dir = accepted();
    write(dir.path(), BASELINE, "{ not a baseline");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "corrupt"]);
    branch(dir.path(), &moved(&token(FIRST)));
    let (out, report) = review(dir.path(), &["--head", "feature"]);
    assert_eq!(code(&out), 1, "{}", text(&out));
    assert_eq!(report.status, RunStatus::Incomplete);
    assert!(report.findings.iter().all(|f| f.suppression.is_none()));
    let run = report.analyzers.iter().find(|a| a.id == "baseline").unwrap();
    assert_eq!(run.status, AnalyzerStatus::Failed);
    assert!(text(&out).contains("no finding is accepted"), "{}", text(&out));

    // With nothing else to find, an unusable baseline is an incomplete run: exit code 3.
    git(dir.path(), &["switch", "-q", "feature"]);
    write(dir.path(), FIXTURE, "// nothing\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-qm", "clean"]);
    git(dir.path(), &["switch", "-q", "main"]);
    let (out, report) = review(dir.path(), &["--head", "feature"]);
    assert_eq!(code(&out), 3, "{}", text(&out));
    assert_eq!(report.status, RunStatus::Incomplete);
}

#[test]
fn a_review_without_a_baseline_is_what_it_was() {
    let dir = repo();
    branch(dir.path(), &moved(&token(SECOND)));
    let (out, report) = review(dir.path(), &["--head", "feature"]);
    assert_eq!(code(&out), 1);
    assert!(report.analyzers.iter().all(|a| a.id != "baseline"));
    assert_eq!(report.summary.findings.error, 1);
    assert!(!text(&out).contains("accepted by the baseline"));
}

#[test]
fn review_flags_and_the_baseline_command_do_not_mix() {
    let dir = repo();
    assert_eq!(code(&brok(dir.path(), &["review", "--staged", "baseline", "check"])), 2);
    assert_eq!(code(&brok(dir.path(), &["review", "baseline"])), 2);
    let help = brok(dir.path(), &["review", "baseline", "--help"]);
    let help = text(&help);
    assert!(
        help.contains("init") && help.contains("update") && help.contains("list") && help.contains("check"),
        "{help}"
    );
    assert!(!help.contains("--all"));
}

#[test]
fn the_baseline_commands_leave_brok_state_alone() {
    let dir = repo();
    brok(dir.path(), &["review", "baseline", "check"]);
    brok(dir.path(), &["review", "baseline", "init", "--json"]);
    let status = git(dir.path(), &["status", "--porcelain"]);
    assert!(status.trim().is_empty(), "{status}");
}
