use super::*;
use crate::config::BrokConfig;

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        Self { dir: tempfile::tempdir().unwrap() }
    }

    /// The project folder, so that tests can put things next to it.
    fn root(&self) -> PathBuf {
        self.dir.path().join("ws")
    }

    fn file(&self, path: &str, content: &str) -> &Self {
        let path = self.root().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
        self
    }

    fn read_with(&self, config: &BrokConfig) -> Records {
        std::fs::create_dir_all(self.root()).unwrap();
        read(&WorkspacePaths::new(self.root()), config)
    }

    fn read(&self) -> Records {
        self.read_with(&BrokConfig::default())
    }
}

fn folders(folders: &[&str]) -> BrokConfig {
    let mut config = BrokConfig::default();
    config.memory.adr_folders = Some(folders.iter().map(|f| (*f).to_owned()).collect());
    config
}

fn get<'r>(records: &'r Records, id: &str) -> &'r Adr {
    records.adrs.iter().find(|adr| adr.id == id).unwrap_or_else(|| panic!("no {id}: {records:#?}"))
}

fn targets(adr: &Adr) -> Vec<String> {
    adr.evidence.iter().map(Evidence::reference).collect()
}

/// The records of this repository are a real case of the format.
#[test]
fn the_records_of_this_repository_are_all_read() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // Not there in the published crate.
    let Ok(entries) = std::fs::read_dir(root.join("docs/adr")) else { return };
    let numbered = entries.filter_map(Result::ok).filter(|e| is_record_name(&e.file_name().to_string_lossy())).count();
    let records = read(&WorkspacePaths::new(&root), &BrokConfig::default());
    assert_eq!(records.warnings, Vec::<String>::new());
    assert_eq!(records.adrs.len(), numbered);
    for adr in &records.adrs {
        assert_eq!(adr.warnings, Vec::<String>::new(), "{}", adr.id);
        // A record still `Proposed` is a suggestion until the maintainer accepts it (ADR 0027); every other record
        // of the repository is an accepted decision.
        let proposed = adr.stated.as_deref().is_some_and(|s| s.starts_with("Proposed"));
        let standing = if proposed { Standing::Suggestion } else { Standing::Repository };
        assert_eq!((adr.standing, adr.status), (standing, Status::Active), "{}: {:?}", adr.id, adr.stated);
        assert!(!adr.date.is_empty() && !adr.title.starts_with(|c: char| c.is_ascii_digit()), "{adr:#?}");
        assert!(proposed || adr.stated.as_deref().is_some_and(|s| s.starts_with("Accepted")), "{}", adr.id);
    }
    let model = get(&records, "0027-engineering-knowledge-model");
    assert_eq!(model.number, Some(27));
    assert!(model.relates_to.contains(&"0023-workspace-state-in-the-user-home".to_owned()), "{:?}", model.relates_to);
    assert!(targets(model).contains(&"file:crates/brok-core/src/memory.rs".to_owned()), "{:?}", targets(model));
    assert!(alternatives(&model.body).is_some_and(|a| a.contains("Unprefixed names")));
    // A word of the text is not a claim about another record.
    assert!(records.adrs.iter().all(|adr| adr.supersedes.is_empty() && adr.superseded_by.is_empty()));
}

#[test]
fn the_status_of_every_format_maps_onto_the_model() {
    let project = Project::new();
    project
        // This repository and the domain-modeling skill.
        .file("docs/adr/0001-old.md", "# 0001. Old\n\n- Status: superseded by [0002](0002-new.md)\n- Date: 2026-01-02\n")
        .file("docs/adr/0002-new.md", "# 0002. New\n\n- **Status**: Accepted (temporary)\n- **Date**: 2026-02-03\n")
        // Nygard and adr-tools, which spell it `Supercedes`.
        .file("docs/adr/0003-a.md", "# 3. A\n\nDate: 2026-03-04\n\n## Status\n\nAccepted\n\nSupercedes [4. B](0004-b.md)\n\n## Context\n\nStatus: not this one\n")
        .file("docs/adr/0004-b.md", "# 4. B\n\n## Status\n\nSuperseded by [3. A](0003-a.md)\n")
        // MADR 3 and MADR 2.
        .file("docs/adr/0005-c.md", "---\nstatus: \"superseded by ADR-0006\"\ndate: 2026-05-06\ntags: [db]\n---\n\n# C\n")
        .file("docs/adr/0006-d.md", "# D\n\n* Status: accepted\n* Date: 2026-06-07\n")
        .file("docs/adr/0007-e.md", "# E\n\n* Status: proposed\n\nSupersedes ADR 0006\n\n## Context\n")
        .file("docs/adr/0008-f.md", "# F\n\n| Status | Rejected |\n|---|---|\n")
        .file("docs/adr/0009-g.md", "# G\n\nStatus: Deprecated\n")
        .file("docs/adr/0010-h.md", "# H\n\nStatus: Parked\n\nSupersedes: 2\n")
        .file("docs/adr/0011-i.md", "# I\n\nStatus: Accepted, partially superseded by 0002\n")
        .file("docs/adr/0012-j.md", "# J\n\nNo status at all.\n")
        .file("docs/adr/README.md", "# Index\n")
        .file("docs/adr/template.md", "# Title\n")
        .file("docs/adr/0000-adr-template.md", "# Title\n\nStatus: {proposed | accepted}\n");
    let records = project.read();
    assert_eq!(records.warnings, Vec::<String>::new());
    assert_eq!(records.adrs.len(), 12);
    let state = |id: &str| (get(&records, id).standing, get(&records, id).status);
    use Standing::{Repository, Suggestion};
    assert_eq!(state("0001-old"), (Repository, Status::Superseded));
    assert_eq!(get(&records, "0001-old").superseded_by, ["0002-new"]);
    assert_eq!(get(&records, "0002-new").supersedes, ["0001-old"]);
    // A proposed and an unknown one retire nothing.
    assert_eq!(state("0002-new"), (Repository, Status::Active));
    assert_eq!(state("0003-a"), (Repository, Status::Active));
    assert_eq!(
        (state("0004-b"), &get(&records, "0004-b").superseded_by[..]),
        ((Repository, Status::Superseded), &["0003-a".to_owned()][..])
    );
    assert_eq!(get(&records, "0003-a").supersedes, ["0004-b"]);
    assert_eq!(state("0005-c"), (Repository, Status::Superseded));
    let c = get(&records, "0005-c");
    assert_eq!(
        (&c.superseded_by[..], &c.date[..], &c.tags[..]),
        (&["0006-d".to_owned()][..], "2026-05-06", &["db".to_owned()][..])
    );
    assert_eq!(state("0006-d"), (Repository, Status::Active));
    assert_eq!(get(&records, "0006-d").proposed_by, ["0007-e"]);
    assert_eq!(state("0007-e"), (Suggestion, Status::Active));
    assert_eq!(state("0008-f"), (Suggestion, Status::Stale));
    assert_eq!(state("0009-g"), (Repository, Status::Stale));
    assert_eq!(state("0010-h"), (Repository, Status::NeedsReview));
    assert_eq!(get(&records, "0010-h").warnings.len(), 1);
    assert_eq!(state("0011-i"), (Repository, Status::Active));
    assert_eq!(get(&records, "0011-i").relates_to, ["0002-new"]);
    assert_eq!(state("0012-j"), (Repository, Status::Active));
}

#[test]
fn windows_line_ends_and_a_byte_order_mark_read_the_same() {
    let text = "# 1. One\n\n- Status: accepted\n- Date: 2026-01-01\n\n## Alternatives considered\n\n- Two.\n\n## Consequences\n\nNone.\n";
    let (unix, windows) = (Project::new(), Project::new());
    unix.file("docs/adr/0001-one.md", text);
    windows.file("docs/adr/0001-one.md", &format!("\u{feff}{}", text.replace('\n', "\r\n")));
    let (unix, windows) = (unix.read(), windows.read());
    let (a, b) = (&unix.adrs[0], &windows.adrs[0]);
    assert_eq!((&a.title, &a.date, &a.stated, &a.body), (&b.title, &b.date, &b.stated, &b.body));
    assert_eq!(alternatives(&b.body).unwrap(), "## Alternatives considered\n\n- Two.");
}

#[test]
fn a_malformed_record_is_skipped_with_a_warning_and_nothing_is_written() {
    let project = Project::new();
    let files = [
        ("0001-no-title.md", "Just text with a secret sauce.\n"),
        ("0002-conflict.md", "# T\n\n<<<<<<< HEAD\na\n=======\nb\n>>>>>>> other\n"),
        ("0003-front.md", "---\nstatus: a\nstatus: b\n---\n# T\n"),
        ("0004-empty.md", ""),
        ("0006-ok.md", "# Fine\n\n```\n<<<<<<< HEAD\n# not a title\n>>>>>>> x\n```\n"),
    ];
    for (name, text) in files {
        project.file(&format!("docs/adr/{name}"), text);
    }
    std::fs::write(project.root().join("docs/adr/0005-binary.md"), [0xff, 0xfe, 0x00]).unwrap();
    project.file("docs/adr/0007-large.md", &format!("# Large\n\n{}", "x".repeat(200 * 1024)));
    let records = project.read();
    let read: Vec<&str> = records.adrs.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(read, ["0006-ok"]);
    assert_eq!(records.warnings.len(), 6, "{:#?}", records.warnings);
    assert!(records.warnings.iter().all(|w| w.starts_with("docs/adr/000") && !w.contains("secret sauce")));
    for (name, text) in files {
        assert_eq!(std::fs::read_to_string(project.root().join("docs/adr").join(name)).unwrap(), text);
    }
}

#[test]
fn many_records_are_bounded() {
    let project = Project::new();
    for i in 0..MAX_RECORDS + 3 {
        project.file(&format!("docs/adr/{i:04}-x.md"), "# X\n");
    }
    let records = project.read();
    assert_eq!(records.adrs.len(), MAX_RECORDS);
    assert_eq!(records.warnings.len(), 1);
}

#[test]
fn the_folder_setting_stays_inside_the_project() {
    let project = Project::new();
    let outside = project.dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("0001-theirs.md"), "# Theirs\n").unwrap();
    project
        .file("docs/adr/0001-mine.md", "# Mine\n")
        .file(".git/adr/0001-git.md", "# Git\n")
        .file(".brokspace/adr/0001-state.md", "# State\n")
        .file("sub/.brokspace/memory/0001-member.md", "# Private of a member\n");
    let absolute = outside.to_string_lossy().into_owned();
    for folder in [
        "../outside",
        "docs/../../outside",
        "..\\outside",
        "\\\\server\\share",
        "C:\\adr",
        "~/adr",
        absolute.as_str(),
        ".git/adr",
        ".brokspace/adr",
        ".BrokSpace/adr",
        "sub/.brokspace/memory",
        ".",
        "",
    ] {
        let records = project.read_with(&folders(&[folder]));
        assert_eq!(records.adrs, Vec::new(), "{folder}");
        assert_eq!(records.warnings.len(), usize::from(true), "{folder}: {:?}", records.warnings);
    }
    // Chosen folders replace the default ones, and none can be chosen.
    assert_eq!(project.read_with(&folders(&[])), Records::default());
    assert_eq!(project.read_with(&folders(&["./docs/adr/", "docs\\adr"])).adrs.len(), 1);
    assert_eq!(project.read().adrs.len(), 1);
}

#[cfg(unix)]
#[test]
fn links_do_not_lead_out_of_the_project_or_to_a_credential() {
    use std::os::unix::fs::symlink;
    let project = Project::new();
    let outside = project.dir.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("0001-theirs.md"), "# Theirs\n").unwrap();
    project.file(".env", "# Env\n").file("notes/real.md", "# Real\n").file("docs/adr/0001-mine.md", "# Mine\n");
    let adr = project.root().join("docs/adr");
    symlink(outside.join("0001-theirs.md"), adr.join("0002-out.md")).unwrap();
    symlink("../../.env", adr.join("0003-env.md")).unwrap();
    symlink("../../notes/real.md", adr.join("0004-in.md")).unwrap();
    symlink("nowhere.md", adr.join("0005-gone.md")).unwrap();
    symlink(&outside, project.root().join("away")).unwrap();
    symlink(&outside, project.root().join("docs/decisions")).unwrap();
    let records = project.read();
    let read: Vec<&str> = records.adrs.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(read, ["0001-mine", "0004-in"], "{:#?}", records.warnings);
    assert_eq!(records.warnings.len(), 4, "{:#?}", records.warnings);
    assert_eq!(project.read_with(&folders(&["away"])).adrs, Vec::new());
}

#[test]
fn an_isolated_workspace_does_not_read_the_vault_through_the_setting() {
    let project = Project::new();
    project.file("vault/Brokspace/0001-note.md", "# Note\n");
    let mut config = folders(&["vault/Brokspace"]);
    config.memory.obsidian.vault = Some("vault".into());
    assert_eq!(project.read_with(&config).adrs.len(), 1);
    config.isolated = true;
    let records = project.read_with(&config);
    assert_eq!(records.adrs, Vec::new());
    assert!(records.warnings[0].contains("isolated"), "{:?}", records.warnings);
}

#[test]
fn links_and_code_paths_become_evidence_and_records_become_relations() {
    let project = Project::new();
    project
        .file("src/auth.rs", "fn a() {}\n")
        .file(".env", "KEY=1\n")
        .file("docs/adr/0001-a.md", "# A\n")
        .file(
            "docs/adr/0002-b.md",
            "# B\n\n- Status: accepted\n\nSee [A](0001-a.md), [the guide](../guide.md#set-up), [code](../../src/auth.rs#L1),\n\
             [a folder](../../src), [up](../../../etc/passwd), [web](https://example.com/x.md), `src/auth.rs:1-2`,\n\
             `src/missing.rs`, `.env` and [index](README.md).\n\n```\n[not](../../not.rs)\n```\n",
        );
    let records = project.read();
    let b = get(&records, "0002-b");
    assert_eq!(b.relates_to, ["0001-a"]);
    assert_eq!(targets(b), ["doc:docs/guide.md#set-up", "file:src/auth.rs#L1", "file:src/auth.rs"]);
}

#[test]
fn two_folders_with_one_name_keep_their_records_apart() {
    let project = Project::new();
    project.file("docs/adr/0001-a.md", "# One\n").file("docs/decisions/0001-a.md", "# Other\n\nSupersedes 1\n");
    let records = project.read();
    let ids: Vec<&str> = records.adrs.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["docs/adr/0001-a", "docs/decisions/0001-a"]);
    // A number names the record of the same folder first.
    assert!(records.adrs.iter().all(|a| a.supersedes.is_empty()), "{records:#?}");
}

#[test]
fn a_secret_in_a_record_is_masked() {
    let token = "ghp_notarealtokennotarealtokennotreal";
    let project = Project::new();
    project.file("docs/adr/0001-a.md", &format!("# Use {token}\n\nStatus: {token}\n\nTags: {token}\n\n{token}\n"));
    let records = project.read();
    assert!(!format!("{records:?}").contains(token), "{records:#?}");
}

#[test]
fn what_another_record_says_does_not_depend_on_the_order_of_the_files() {
    let project = Project::new();
    project
        .file("docs/adr/0001-a.md", "# A\n\nStatus: Accepted (replaced the old pool)\n")
        .file("docs/adr/0002-b.md", "# B\n\nStatus: Parked\n\nSupersedes 1\n")
        .file("docs/adr/0003-c.md", "# C\n\nStatus: Accepted\n\nSupersedes 2\n")
        .file("docs/adr/0004-d.md", "# D\n\nStatus: Replaced\n");
    let records = project.read();
    let status = |id: &str| get(&records, id).status;
    assert_eq!(status("0001-a"), Status::Active, "{records:#?}");
    assert_eq!(status("0002-b"), Status::Superseded);
    assert_eq!(status("0004-d"), Status::Superseded);
}
