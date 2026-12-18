//! Behaviour of the library through its public interface, with real files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let (files, problems) = brok_pocket::read_pocket(dir);
    assert!(problems.is_empty(), "{problems:?}");
    files
}

fn linked() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/valid/linked")
}

#[test]
fn crlf_sources_compile_to_the_same_bytes() {
    let lf = files(&linked());
    let crlf: BTreeMap<String, Vec<u8>> = lf
        .iter()
        .map(|(p, b)| (p.clone(), String::from_utf8(b.clone()).unwrap().replace('\n', "\r\n").into_bytes()))
        .collect();
    let a = brok_pocket::compile("linked", &lf).unwrap();
    let b = brok_pocket::compile("linked", &crlf).unwrap();
    assert_eq!(a.to_json(), b.to_json());
}

#[test]
fn build_is_deterministic() {
    let sources = files(&linked());
    let first = brok_pocket::compile("linked", &sources).unwrap().to_json();
    let second = brok_pocket::compile("linked", &sources).unwrap().to_json();
    assert_eq!(first, second);
}

#[test]
fn md_and_yml_items_with_the_same_content_compile_to_the_same_item() {
    let mut sources = files(&linked());
    let md = sources.remove("items/pagination.md").unwrap();
    let as_md = brok_pocket::compile("linked", &{
        let mut s = sources.clone();
        s.insert("items/pagination.md".into(), md);
        s
    })
    .unwrap();
    sources.insert(
        "items/pagination.yml".into(),
        b"title: Lists are paginated with a cursor\nkind: note\ntags: [api]\nbody: >-\n  Never offset pagination on large tables: use an opaque cursor.\n"
            .to_vec(),
    );
    let as_yml = brok_pocket::compile("linked", &sources).unwrap();
    let item = |p: &brok_pocket::Pocket| p.items.iter().find(|i| i.id == "pagination").unwrap().clone();
    assert_eq!(item(&as_md), item(&as_yml));
}

#[test]
fn all_problems_are_reported_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let pocket = dir.path().join("many");
    std::fs::create_dir_all(pocket.join("items")).unwrap();
    std::fs::write(pocket.join("POCKET.md"), "---\nname: other\nbudget_tokens: 0\n---\n").unwrap();
    std::fs::write(pocket.join("items/a.md"), "---\ntitle: A\nkind: rule\n---\n\nText.\n").unwrap();
    let report = brok_pocket::check_dir(&pocket);
    let codes: BTreeSet<&str> = report.all_problems().map(|p| p.code).collect();
    for code in ["name_mismatch", "missing_field", "invalid_budget", "invalid_kind"] {
        assert!(codes.contains(code), "{codes:?}");
    }
}

#[test]
fn a_new_pocket_passes_check_and_build_writes_its_model() {
    let dir = tempfile::tempdir().unwrap();
    let pocket = brok_pocket::scaffold(dir.path(), "team-rest").unwrap();
    assert!(matches!(brok_pocket::scaffold(dir.path(), "team-rest"), Err(brok_pocket::ScaffoldError::Exists(_))));
    assert!(matches!(brok_pocket::scaffold(dir.path(), "Bad"), Err(brok_pocket::ScaffoldError::InvalidName(_))));
    let report = brok_pocket::build_dir(dir.path()).unwrap();
    assert!(report.is_ok(), "{:?}", report.all_problems().collect::<Vec<_>>());
    assert_eq!(report.pockets[0].path, "contexts/team-rest");
    let written = std::fs::read_to_string(pocket.join("pocket.json")).unwrap();
    // pocket.json is not a source: building again gives the same digest.
    let again = brok_pocket::check_dir(dir.path());
    assert_eq!(again.pockets[0].model.as_ref().unwrap().to_json(), written);
}

#[test]
fn nothing_is_written_when_a_pocket_has_a_problem() {
    let dir = tempfile::tempdir().unwrap();
    let pocket = brok_pocket::scaffold(dir.path(), "good").unwrap();
    std::fs::write(pocket.join("items/bad.md"), "no front matter\n").unwrap();
    let report = brok_pocket::build_dir(dir.path()).unwrap();
    assert!(!report.is_ok());
    assert!(!pocket.join("pocket.json").exists());
}

#[test]
fn preview_ranks_items_for_the_task_and_checks_applies_to() {
    let pocket = brok_pocket::compile("linked", &files(&linked())).unwrap();
    let none = brok_pocket::preview(&pocket, None, "add an idempotency key to the order endpoint");
    assert_eq!(none.active, None);
    assert_eq!(none.items[0].id, "idempotency");
    assert!(none.items.iter().all(|i| i.id != "pagination"));

    let rust = brok_pocket::WorkspaceView {
        languages: ["Rust".to_owned()].into(),
        files: vec!["Cargo.toml".into(), "src/main.rs".into()],
    };
    assert_eq!(brok_pocket::preview(&pocket, Some(&rust), "outbox").active, Some(true));
    let python = brok_pocket::WorkspaceView { languages: ["Python".to_owned()].into(), files: vec!["app.py".into()] };
    let off = brok_pocket::preview(&pocket, Some(&python), "outbox");
    assert_eq!(off.active, Some(false));
    assert!(off.items.iter().all(|i| i.tokens > 0) && off.tokens <= off.budget_tokens);
}

#[test]
fn a_contexts_folder_can_be_checked_on_its_own() {
    let dir = tempfile::tempdir().unwrap();
    brok_pocket::scaffold(dir.path(), "one").unwrap();
    std::fs::create_dir_all(dir.path().join("contexts/not-a-pocket")).unwrap();
    let report = brok_pocket::check_dir(&dir.path().join("contexts"));
    assert!(report.is_ok(), "{:?}", report.all_problems().collect::<Vec<_>>());
    assert_eq!(report.pockets[0].path, "one");
}
