//! The review report contract against its fixtures: what a reader must accept,
//! what it must refuse, and what later versions may add.

use std::path::{Path, PathBuf};

use brok_core::review::{
    AnalyzerStatus, Category, ChangeKind, ContextBasis, ContextKind, ContextMethod, ContextStatus, Finding, Report,
    ReportError, TargetKind,
};

fn fixtures(kind: &str) -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/review").join(kind);
    let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    files.sort();
    assert!(!files.is_empty());
    files
}

fn read(path: &Path) -> Result<Report, ReportError> {
    Report::from_json(&std::fs::read_to_string(path).unwrap())
}

#[test]
fn valid_reports_are_read_and_written_back_the_same() {
    for path in fixtures("valid") {
        let report = read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let again = Report::from_json(&serde_json::to_string(&report).unwrap()).unwrap();
        assert_eq!(again, report, "{}", path.display());
        for finding in &report.findings {
            assert_eq!(
                finding.fingerprint,
                Finding::fingerprint_of(&finding.rule_id, &finding.location.path, &finding.evidence),
                "{}",
                path.display()
            );
        }
    }
}

#[test]
fn values_added_by_a_later_version_are_kept_as_other() {
    let report = read(&fixtures("valid").into_iter().find(|p| p.ends_with("later-additions.json")).unwrap()).unwrap();
    assert_eq!(report.target.kind, TargetKind::Other);
    assert_eq!(report.findings[0].category, Category::Other);
    assert_eq!(report.analyzers[1].status, AnalyzerStatus::Other);
    assert_eq!(report.files[0].change, ChangeKind::Other);
}

#[test]
fn context_kinds_added_by_a_later_version_are_kept_as_other() {
    let report = read(&fixtures("valid").into_iter().find(|p| p.ends_with("with-context.json")).unwrap()).unwrap();
    let context = report.context.expect("the fixture has a context");
    assert_eq!((context.status, context.basis), (ContextStatus::Partial, ContextBasis::Base));
    assert_eq!((context.items[2].kind, context.items[2].found_by), (ContextKind::Other, ContextMethod::Other));
    assert!(context.items[1].approximate && context.items[0].location.start_line.is_none());
}

#[test]
fn a_report_without_any_model_is_complete_on_its_own() {
    let report = read(&fixtures("valid").into_iter().find(|p| p.ends_with("deterministic.json")).unwrap()).unwrap();
    assert!(report.findings.iter().all(|f| f.provenance.kind == brok_core::review::ProvenanceKind::Rule));
}

#[test]
fn invalid_reports_are_refused_with_the_reason() {
    let expected = [
        ("absolute-path", "relative path"),
        ("bad-rule-id", "rule_id"),
        ("context-outside", "context item 1"),
        ("end-before-start", "end_line is before"),
        ("line-zero", "counted from 1"),
        ("missing-rule-id", "missing field `rule_id`"),
        ("model-observed", "hypothesis"),
        ("newer-version", "newer than this brok"),
        ("no-evidence", "needs evidence"),
        ("parent-path", "relative path"),
        ("short-commit", "full commit id"),
        ("summary-mismatch", "summary does not match"),
        ("unknown-severity", "unknown variant `critical`"),
    ];
    let files = fixtures("invalid");
    assert_eq!(files.len(), expected.len(), "every invalid fixture has an expected reason");
    for (path, (name, reason)) in files.iter().zip(expected) {
        assert!(path.ends_with(format!("{name}.json")), "{}", path.display());
        let error = read(path).expect_err(name).to_string();
        assert!(error.contains(reason), "{name}: {error}");
    }
}
