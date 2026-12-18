//! Runs the shared test vectors (`tests/vectors/README.md`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn vectors(kind: &str) -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors").join(kind);
    let mut dirs: Vec<PathBuf> =
        std::fs::read_dir(root).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    assert!(!dirs.is_empty());
    dirs
}

#[test]
fn valid_vectors_compile_to_the_expected_bytes() {
    let bless = std::env::var_os("BROK_POCKET_BLESS").is_some();
    for dir in vectors("valid") {
        let name = dir.file_name().unwrap().to_str().unwrap();
        let report = brok_pocket::check_dir(&dir);
        assert!(report.is_ok(), "{name}: {:?}", report.all_problems().collect::<Vec<_>>());
        let json = report.pockets[0].model.as_ref().unwrap().to_json();
        let expected = dir.join("pocket.json");
        if bless {
            std::fs::write(&expected, &json).unwrap();
        }
        assert_eq!(json, std::fs::read_to_string(&expected).unwrap(), "{name}");
    }
}

#[test]
fn invalid_vectors_give_exactly_the_expected_codes() {
    for dir in vectors("invalid") {
        let name = dir.file_name().unwrap().to_str().unwrap();
        let expected: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.with_extension("json")).unwrap()).unwrap();
        let expected: BTreeSet<String> =
            expected["codes"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_owned()).collect();
        let report = brok_pocket::check_dir(&dir);
        let found: BTreeSet<String> = report.all_problems().map(|p| p.code.to_owned()).collect();
        assert_eq!(found, expected, "{name}: {:?}", report.all_problems().collect::<Vec<_>>());
        for problem in report.all_problems() {
            assert!(!problem.message.is_empty() && !problem.path.contains('\\'), "{name}: {problem:?}");
        }
    }
}

#[test]
fn every_problem_code_has_a_failing_vector() {
    let covered: BTreeSet<String> = vectors("invalid")
        .iter()
        .flat_map(|dir| {
            let json: serde_json::Value =
                serde_json::from_slice(&std::fs::read(dir.with_extension("json")).unwrap()).unwrap();
            json["codes"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_owned()).collect::<Vec<_>>()
        })
        .collect();
    let source = include_str!("../src/lib.rs");
    let module = &source[source.find("pub mod codes").unwrap()..];
    for line in module.lines().filter(|l| l.contains("pub const")) {
        let code = line.split('"').nth(1).unwrap();
        // `io` needs a file the system refuses to read: not something a vector can hold.
        if code != "io" {
            assert!(covered.contains(code), "no vector for `{code}`");
        }
    }
}
