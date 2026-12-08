//! The trust rules of ADR 0027 against files written by hand: nothing a file
//! says raises its standing.

use super::*;
use crate::knowledge::{Standing, Status};

fn dirs(root: &Path) -> MemoryDirs {
    MemoryDirs {
        isolated: false,
        project: root.join("project"),
        private: root.join("home/memory"),
        private_unapproved: false,
        shared: root.join("project/.brokspace-memory"),
        global: Some(root.join("global")),
        obsidian: Some(root.join("vault/Brokspace")),
        obsidian_names: ObsidianNames::Id,
        obsidian_read_only: false,
        obsidian_within: None,
        obsidian_unapproved: None,
    }
}

const SCOPES: [Scope; 4] = [Scope::Private, Scope::Shared, Scope::Global, Scope::Obsidian];

fn put(dirs: &MemoryDirs, scope: Scope, id: &str, front: &str) -> PathBuf {
    let path = dirs.dir(scope).unwrap().join(format!("{id}.md"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, format!("---\ntitle: {id}\n{front}---\n\nbody of {id}\n")).unwrap();
    path
}

fn get(dirs: &MemoryDirs, scope: Scope, id: &str) -> Memory {
    dirs.find(id, Some(scope)).unwrap_or_else(|| panic!("no {id} in {}", scope.as_str()))
}

fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn note(title: &str, body: &str) -> NewMemory {
    NewMemory { title: title.into(), body: body.into(), source: Some("cli".into()), ..NewMemory::default() }
}

fn agent(id: Option<&str>) -> NewMemory {
    NewMemory { id: id.map(Into::into), source: Some("mcp".into()), ..note("From an agent", "agent text") }
}

/// Front matter that claims things, with the standing it gets in a folder of
/// the user, and whether an agent may replace it.
const CLAIMS: &[(&str, Standing, bool)] = &[
    ("", Standing::Confirmed, false),
    ("source: cli\n", Standing::Confirmed, false),
    ("brok_verified: 2026-12-01T00:00:00Z\nsource: vscode\n", Standing::Confirmed, false),
    ("standing: suggestion\norigin: inferred\nbrok_standing: confirmed\n", Standing::Confirmed, false),
    ("brok_origin: repository\n", Standing::Repository, false),
    ("brok_origin: repository\nsource: cli\nbrok_schema: 1\n", Standing::Repository, false),
    ("brok_origin: inferred\n", Standing::Suggestion, true),
    ("source: mcp\n", Standing::Suggestion, true),
    ("source: mcp\nbrok_origin: repository\n", Standing::Suggestion, true),
    ("source: ' MCP '\n", Standing::Suggestion, true),
    ("source: mcp\ntags: not a list\n", Standing::Suggestion, true),
    ("source: mcp\ncreated: [a]\n", Standing::Suggestion, true),
    // Doubtful values lower the standing and do not open the file to agents.
    ("brok_origin: confirmed\n", Standing::Suggestion, false),
    ("brok_origin: Repository\n", Standing::Suggestion, false),
    ("brok_origin: Inferred\n", Standing::Suggestion, false),
    ("brok_origin: ' repository'\n", Standing::Suggestion, false),
    ("brok_origin:\n", Standing::Suggestion, false),
    ("brok_origin: ~\n", Standing::Suggestion, false),
    ("brok_origin: true\n", Standing::Suggestion, false),
    ("brok_origin: 1\n", Standing::Suggestion, false),
    ("brok_origin: [repository]\n", Standing::Suggestion, false),
    ("brok_origin: {repository: true}\n", Standing::Suggestion, false),
    ("brok_origin: !x repository\n", Standing::Suggestion, false),
    ("source: [mcp]\n", Standing::Suggestion, false),
    ("source: {by: Mcp}\n", Standing::Suggestion, false),
    ("source: [cli, [mcp]]\n", Standing::Suggestion, false),
];

#[test]
fn a_file_can_only_lower_its_standing() {
    for &(front, expected, replaceable) in CLAIMS {
        for scope in SCOPES {
            let case = format!("{} {front:?}", scope.as_str());
            let tmp = tempfile::tempdir().unwrap();
            let dirs = dirs(tmp.path());
            let path = put(&dirs, scope, "item", front);
            // A repository never gives more than `repository`.
            let expected = if scope == Scope::Shared { expected.min(Standing::Repository) } else { expected };
            let found = get(&dirs, scope, "item");
            assert_eq!(found.knowledge.standing, Some(expected), "{case}");
            assert_eq!(dirs.list()[0].knowledge.standing, Some(expected), "{case}");
            assert_eq!(
                found.knowledge.verified.is_some(),
                front.contains("brok_verified") && expected != Standing::Suggestion,
                "{case}"
            );
            // Read alone, without knowing the folder, nothing is confirmed.
            assert!(read(&path, scope).unwrap().knowledge.standing < Some(Standing::Confirmed), "{case}");

            let before = read_text(&path);
            let saved = dirs.save(scope, agent(Some("item")));
            if replaceable {
                assert_eq!(saved.unwrap().knowledge.standing, Some(Standing::Suggestion), "{case}");
                assert!(read_text(&path).contains("brok_origin: inferred"), "{case}");
            } else {
                let error = saved.unwrap_err().to_string();
                assert!(error.contains("agents replace only suggestions"), "{case}: {error}");
                assert_eq!(read_text(&path), before, "{case}");
            }
        }
    }
}

#[test]
fn a_folder_inside_the_project_is_the_repositorys_whatever_its_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("project");
    let inside = MemoryDirs {
        private: project.join(".brokspace/memory"),
        global: Some(project.join("config/memory")),
        obsidian: Some(project.join("vault/Brokspace")),
        ..dirs(tmp.path())
    };
    for scope in SCOPES {
        put(&inside, scope, "item", "");
        assert_eq!(get(&inside, scope, "item").knowledge.standing, Some(Standing::Repository), "{}", scope.as_str());
        // What a person saves there is not confirmed either.
        let saved = inside.save(scope, note("Mine", "x")).unwrap();
        assert_eq!(saved.knowledge.standing, Some(Standing::Repository), "{}", scope.as_str());
    }
}

#[cfg(unix)]
#[test]
fn a_link_into_the_project_is_not_a_folder_of_yours() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    let committed = put(&dirs, Scope::Shared, "committed", "");
    std::fs::create_dir_all(dirs.global.as_ref().unwrap()).unwrap();
    std::os::unix::fs::symlink(&committed, dirs.global.as_ref().unwrap().join("linked.md")).unwrap();
    assert_eq!(get(&dirs, Scope::Global, "linked").knowledge.standing, Some(Standing::Repository));
    std::fs::create_dir_all(tmp.path().join("vault")).unwrap();
    std::os::unix::fs::symlink(&dirs.shared, tmp.path().join("vault/Brokspace")).unwrap();
    assert_eq!(get(&dirs, Scope::Obsidian, "committed").knowledge.standing, Some(Standing::Repository));
}

#[test]
fn version_0_files_read_as_before() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    let files = [
        (
            Scope::Private,
            "front",
            "---\ntitle: Old\nkind: fact\ntags: [a]\ncreated: 2026-01-02T03:04:05Z\nupdated: 2026-01-03T03:04:05Z\nsource: cli\n---\n\nbody\n",
        ),
        (Scope::Shared, "plain", "# Heading\n\ntext\n"),
        (Scope::Global, "empty", ""),
        (Scope::Obsidian, "vault", "---\nstatus: accepted\ntype: adr\naliases: [x]\nid: vault\n---\n\n# Note\n"),
    ];
    for (scope, id, text) in files {
        let path = dirs.dir(scope).unwrap().join(format!("{id}.md"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let memory = get(&dirs, scope, id);
        let expected = if scope == Scope::Shared { Standing::Repository } else { Standing::Confirmed };
        assert_eq!((memory.knowledge.standing, memory.knowledge.status), (Some(expected), Some(Status::Active)));
        assert!(memory.warnings.is_empty() && memory.knowledge.cautions().is_empty(), "{id}: {memory:?}");
        assert_eq!(read_text(&path), text, "reading rewrites nothing");
        let json = serde_json::to_value(&memory).unwrap();
        for absent in ["verified", "supersedes", "superseded_by", "relates_to", "evidence", "warnings"] {
            assert!(json.get(absent).is_none(), "{id} {absent}: {json}");
        }
    }
    let front = get(&dirs, Scope::Private, "front");
    assert_eq!(
        (front.title.as_str(), front.kind, front.tags.as_slice(), front.updated.as_str(), front.source.as_deref()),
        ("Old", Kind::Fact, &["a".to_owned()][..], "2026-01-03T03:04:05Z", Some("cli"))
    );
    assert_eq!(get(&dirs, Scope::Shared, "plain").title, "Heading");
}

#[test]
fn the_fields_are_read_shown_and_serialized() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    let front = "brok_schema: 1\nbrok_status: stale\nbrok_verified: 2026-12-07\nbrok_supersedes: [old]\n\
                 brok_relates_to: ['shared:other']\nbrok_evidence:\n- 'file:src/orders.rs#L10-40 @sha256:abc123'\n\
                 - commit:1a2b3c4\n- 'new-type:whatever'\n";
    put(&dirs, Scope::Private, "item", front);
    let json = serde_json::to_value(get(&dirs, Scope::Private, "item")).unwrap();
    assert_eq!(
        (&json["standing"], &json["status"], &json["verified"]),
        (&"confirmed".into(), &"stale".into(), &"2026-12-07".into())
    );
    assert_eq!((&json["supersedes"][0], &json["relates_to"][0]), (&"old".into(), &"shared:other".into()));
    assert_eq!(
        json["evidence"],
        serde_json::json!([
            {"type": "file", "target": "src/orders.rs#L10-40", "fingerprint": "sha256:abc123"},
            {"type": "commit", "target": "1a2b3c4"},
            {"type": "new-type", "target": "whatever"},
        ])
    );
}

#[test]
fn a_bad_value_costs_its_key_and_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    let front = "kind: decision\ncreated: 2026-01-02T03:04:05Z\nbrok_status: done\nbrok_verified: yesterday\n\
                 brok_supersedes: old\nbrok_relates_to: [ok, '../x', 3]\nbrok_evidence:\n- commit:1a2b3c4\n\
                 - file:/etc/passwd\n- doc:../outside.md\n- {file: a.rs}\n- |\n  file:a.rs\n  fn main() {}\n";
    let path = put(&dirs, Scope::Private, "item", front);
    let memory = get(&dirs, Scope::Private, "item");
    assert_eq!((memory.title.as_str(), memory.kind), ("item", Kind::Decision));
    assert_eq!(memory.knowledge.status, Some(Status::NeedsReview));
    assert_eq!((memory.knowledge.verified.as_deref(), memory.knowledge.supersedes.len()), (None, 0));
    assert_eq!(memory.knowledge.relates_to, ["ok"]);
    assert_eq!(memory.knowledge.evidence.len(), 1);
    assert!(!memory.knowledge.broken);
    let all = memory.warnings.join("\n");
    for key in ["brok_status", "brok_verified", "brok_supersedes", "brok_relates_to entry 2", "brok_evidence entry 5"] {
        assert!(all.contains(key), "{key}: {all}");
    }
    assert!(!all.contains("passwd") && !all.contains("outside") && !all.contains("fn main"), "{all}");
    // Reported, not protected: a person can still replace it, and the values stay.
    dirs.save(Scope::Private, NewMemory { id: Some("item".into()), ..note("item", "body of item") }).unwrap();
    assert!(read_text(&path).contains("brok_status: done") && read_text(&path).contains("brok_supersedes: old"));
}

#[test]
fn an_unreadable_front_matter_is_a_suggestion_to_review() {
    for text in [
        "---\ntitle: a\ntitle: b\n---\nneedle\n",
        "---\nbrok_origin: repository\nbrok_origin: repository\n---\nneedle\n",
        "---\n<<<<<<< HEAD\nsource: cli\n=======\nsource: mcp\n>>>>>>> x\n---\nneedle\n",
        "---\nbrok_supersedes: ['private:mine']\ntitle: a: b\n---\nneedle\n",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        put(&dirs, Scope::Private, "mine", "");
        let path = dirs.private.join("item.md");
        std::fs::write(&path, text).unwrap();
        let memory = get(&dirs, Scope::Private, "item");
        assert_eq!(memory.knowledge.standing, Some(Standing::Suggestion), "{text}");
        assert_eq!(memory.knowledge.status, Some(Status::NeedsReview), "{text}");
        assert!(memory.knowledge.broken && memory.warnings.len() == 1 && memory.body.contains("needle"), "{text}");
        assert_eq!(get(&dirs, Scope::Private, "mine").knowledge.status, Some(Status::Active), "{text}");
        for refused in [
            dirs.save(Scope::Private, agent(Some("item"))).unwrap_err(),
            dirs.save(Scope::Private, NewMemory { id: Some("item".into()), ..note("a", "b") }).unwrap_err(),
            dirs.review("item", None, false).unwrap_err(),
        ] {
            assert!(refused.to_string().contains("was not replaced"), "{refused}");
        }
        assert_eq!(read_text(&path), text);
    }
}

/// Writes an item that supersedes `target` and says what it did to it.
fn superseding(from: Scope, front: &str, to: Scope, target_front: &str) -> (Status, bool) {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    put(&dirs, to, "old", target_front);
    let reference = format!("brok_supersedes: ['{}:old']\n", to.as_str());
    put(&dirs, from, "new", &format!("{front}{reference}"));
    let old = get(&dirs, to, "old");
    assert_eq!(old.knowledge.superseded_by.is_empty(), old.knowledge.status != Some(Status::Superseded));
    (old.knowledge.status.unwrap(), !old.knowledge.proposed_by.is_empty())
}

#[test]
fn superseding_needs_standing_and_a_repository_retires_nothing_of_yours() {
    use Scope::{Global, Obsidian, Private, Shared};
    let (retired, ignored, proposed) = ((Status::Superseded, false), (Status::Active, false), (Status::Active, true));
    let (agent, copy) = ("source: mcp\n", "brok_origin: repository\n");
    for to in [Private, Global, Obsidian] {
        for from in [Private, Global, Obsidian] {
            assert_eq!(superseding(from, "", to, ""), retired);
            assert_eq!(superseding(from, "", to, agent), retired);
        }
        // Nothing from a repository, whatever it says of itself.
        for front in ["", "source: cli\n", "brok_verified: 2026-12-01\nbrok_schema: 1\n", copy] {
            assert_eq!(superseding(Shared, front, to, ""), ignored, "{front:?}");
            assert_eq!(superseding(Shared, front, to, agent), ignored, "{front:?}");
        }
        assert_eq!(superseding(Private, copy, to, ""), ignored);
        assert_eq!(superseding(Private, copy, to, agent), ignored);
        // A suggestion only proposes.
        for from in SCOPES {
            assert_eq!(superseding(from, agent, to, ""), proposed);
            assert_eq!(superseding(from, "brok_origin: whatever\n", to, ""), proposed);
        }
    }
    assert_eq!(superseding(Shared, "", Shared, ""), retired);
    assert_eq!(superseding(Shared, "", Shared, agent), retired);
    assert_eq!(superseding(Private, "", Shared, ""), retired);
    assert_eq!(superseding(Shared, agent, Shared, ""), proposed);
    // Between copies of a repository in your own folders, as in the repository.
    assert_eq!(superseding(Obsidian, copy, Obsidian, copy), retired);
}

#[test]
fn a_reference_without_a_scope_stays_in_its_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    for scope in SCOPES {
        put(&dirs, scope, "plan", "");
    }
    put(&dirs, Scope::Shared, "next", "brok_supersedes: [plan, next]\n");
    // Itself and an id of another scope are not touched.
    put(&dirs, Scope::Shared, "plan2", "brok_supersedes: [plan2, nowhere]\n");
    let superseded: Vec<(Scope, String)> = dirs
        .list()
        .into_iter()
        .filter(|m| m.knowledge.status == Some(Status::Superseded))
        .map(|m| (m.scope, m.id))
        .collect();
    assert_eq!(superseded, [(Scope::Shared, "plan".to_owned())]);
    assert_eq!(get(&dirs, Scope::Shared, "plan").knowledge.superseded_by, ["next"]);
    // Forgetting the newer item brings the older one back.
    dirs.forget("next", Some(Scope::Shared)).unwrap();
    assert_eq!(get(&dirs, Scope::Shared, "plan").knowledge.status, Some(Status::Active));
}

#[test]
fn sessions_are_not_knowledge() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    put(&dirs, Scope::Private, "chat", "kind: session\nsource: mcp\nbrok_supersedes: [mine]\n");
    put(&dirs, Scope::Private, "mine", "brok_supersedes: [chat]\n");
    let chat = get(&dirs, Scope::Private, "chat");
    assert_eq!((chat.knowledge.standing, chat.knowledge.status), (None, None));
    assert_eq!(get(&dirs, Scope::Private, "mine").knowledge.status, Some(Status::Active));
    assert!(dirs.review("chat", None, false).unwrap_err().to_string().contains("session record"));
    assert!(dirs.save(Scope::Private, agent(Some("chat"))).is_err());
    let new = NewMemory { kind: Some(Kind::Session), ..agent(None) };
    assert!(dirs.save(Scope::Private, new).unwrap_err().to_string().contains("session"));
    let saved = dirs.save(Scope::Private, NewMemory { kind: Some(Kind::Session), ..note("chat", "x") }).unwrap();
    assert!(!read_text(&saved.path).contains("brok_"));
}

#[test]
fn agents_write_suggestions_and_nothing_else() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    for scope in [Scope::Private, Scope::Shared, Scope::Obsidian] {
        let saved = dirs.save(scope, agent(None)).unwrap();
        assert_eq!((saved.scope, saved.knowledge.standing), (scope, Some(Standing::Suggestion)));
        let text = read_text(&saved.path);
        assert!(text.contains("brok_origin: inferred") && text.contains("brok_schema: 1"), "{text}");
    }
    // A new global one goes to private.
    for id in [None, Some("chosen")] {
        let saved = dirs.save(Scope::Global, agent(id)).unwrap();
        assert_eq!((saved.scope, saved.knowledge.standing), (Scope::Private, Some(Standing::Suggestion)));
    }
    assert!(dirs.global.as_ref().unwrap().read_dir().is_err());
    // A global suggestion saved by an older brok is replaced where it is.
    put(&dirs, Scope::Global, "legacy", "source: mcp\n");
    assert_eq!(dirs.save(Scope::Global, agent(Some("legacy"))).unwrap().scope, Scope::Global);

    // An id of another scope neither shadows nor replaces it.
    let mine = put(&dirs, Scope::Global, "mine", "source: cli\n");
    for scope in [Scope::Private, Scope::Shared, Scope::Obsidian] {
        let error = dirs.save(scope, agent(Some("mine"))).unwrap_err().to_string();
        assert!(error.contains("global scope"), "{error}");
    }
    assert!(dirs.save(Scope::Global, agent(Some("mine"))).is_err());
    assert_eq!(read_text(&mine), "---\ntitle: mine\nsource: cli\n---\n\nbody of mine\n");
    assert_eq!(dirs.list().iter().filter(|m| m.id == "mine").count(), 1);

    // A committed file names no memory of yours.
    for reference in ["private:mine", "global:mine", "obsidian:mine"] {
        let new = NewMemory { supersedes: Some(vec![reference.into()]), ..agent(None) };
        assert!(dirs.save(Scope::Shared, new).unwrap_err().to_string().contains("out of git"));
        let new = NewMemory { relates_to: Some(vec![reference.into()]), ..agent(None) };
        assert!(dirs.save(Scope::Shared, new).is_err());
    }
    let new = NewMemory { supersedes: Some(vec!["a.md".into()]), ..agent(None) };
    assert!(dirs.save(Scope::Private, new).is_err());
}

#[test]
fn a_rewrite_keeps_the_claim_and_ends_a_verification_with_the_text() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    let path = put(&dirs, Scope::Private, "item", "source: mcp\n");
    // A person edits what an agent suggested: still a suggestion until confirmed.
    let saved = dirs.save(Scope::Private, NewMemory { id: Some("item".into()), ..note("item", "mine now") }).unwrap();
    assert_eq!(saved.knowledge.standing, Some(Standing::Suggestion));
    assert_eq!(saved.source.as_deref(), Some("cli"));
    assert!(read_text(&path).contains("brok_origin: inferred"));

    for claim in ["", "brok_origin: repository\n"] {
        let path = put(&dirs, Scope::Private, "item", &format!("{claim}brok_verified: 2026-12-01T00:00:00Z\n"));
        let same = NewMemory { id: Some("item".into()), tags: vec!["t".into()], ..note("item", "body of item") };
        assert!(dirs.save(Scope::Private, same).unwrap().knowledge.verified.is_some());
        let changed = NewMemory { id: Some("item".into()), ..note("item", "another body") };
        let saved = dirs.save(Scope::Private, changed).unwrap();
        assert_eq!(saved.knowledge.verified, None);
        let expected = if claim.is_empty() { Standing::Confirmed } else { Standing::Repository };
        assert_eq!(saved.knowledge.standing, Some(expected));
        assert!(!read_text(&path).contains("brok_verified"));
    }
    // An agent never keeps one.
    let path = put(&dirs, Scope::Private, "item", "source: mcp\nbrok_verified: 2026-12-01\n");
    let same = NewMemory { title: "item".into(), body: "body of item".into(), ..agent(Some("item")) };
    dirs.save(Scope::Private, same).unwrap();
    assert!(!read_text(&path).contains("brok_verified"));
}

#[test]
fn confirming_accepts_what_was_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    put(&dirs, Scope::Private, "old", "");
    let new = NewMemory { supersedes: Some(vec!["old".into()]), ..agent(Some("new")) };
    let path = dirs.save(Scope::Private, new).unwrap().path;
    let old = get(&dirs, Scope::Private, "old");
    assert_eq!(
        (old.knowledge.status, old.knowledge.proposed_by.as_slice()),
        (Some(Status::Active), &["new".to_owned()][..])
    );

    let review = dirs.review("new", None, false).unwrap();
    assert_eq!(review.replaces.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["old"]);
    for source in ["mcp", "MCP", "", " "] {
        assert!(dirs.confirm(&review, source).is_err(), "{source:?}");
    }
    // An agent changes it between the reading and the answer.
    dirs.save(Scope::Private, NewMemory { body: "something else".into(), ..agent(Some("new")) }).unwrap();
    assert!(dirs.confirm(&review, "cli").unwrap_err().to_string().contains("changed since"));
    assert!(read_text(&path).contains("brok_origin: inferred"));

    let review = dirs.review("new", None, false).unwrap();
    let confirmed = dirs.confirm(&review, "vscode").unwrap();
    assert_eq!(confirmed.knowledge.standing, Some(Standing::Confirmed));
    assert_eq!((confirmed.source.as_deref(), confirmed.body.as_str()), (Some("vscode"), "something else"));
    assert!(confirmed.knowledge.verified.is_some());
    let text = read_text(&path);
    assert!(!text.contains("brok_origin") && text.contains("brok_supersedes:\n- old"), "{text}");
    assert_eq!(get(&dirs, Scope::Private, "old").knowledge.status, Some(Status::Superseded));
    // From now on an agent leaves it alone.
    assert!(dirs.save(Scope::Private, agent(Some("new"))).is_err());
}

#[test]
fn confirming_keeps_the_file_and_masks_secrets() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    let token = "ghp_notarealtokennotarealtokennotreal";
    let path = dirs.private.join("item.md");
    std::fs::create_dir_all(&dirs.private).unwrap();
    let text = format!(
        "---\r\nzeta: 1\r\nkind: constraint\r\nbrok_origin: inferred\r\nbrok_evidence:\r\n- 'pr:https://a:{token}@x.dev/1'\r\n\
         - symbol:auth::TokenKind::Access\r\ntags: [{token}]\r\n---\r\n\r\n# Head\r\n\r\n  indented {token}\r\n"
    );
    std::fs::write(&path, text).unwrap();
    assert!(!serde_json::to_string(&get(&dirs, Scope::Private, "item").knowledge).unwrap().contains("notareal"));
    let confirmed = dirs.confirm(&dirs.review("item", None, false).unwrap(), "cli").unwrap();
    let text = read_text(&path);
    assert!(!text.contains("notareal"), "{text}");
    assert!(text.starts_with("---\nzeta: 1\nkind: constraint\n"), "the order is kept: {text}");
    assert!(
        text.contains("symbol:auth::TokenKind::Access") && text.ends_with("---\n\n# Head\n\n  indented [secret]\n"),
        "{text}"
    );
    assert_eq!((confirmed.title.as_str(), confirmed.knowledge.standing), ("Head", Some(Standing::Confirmed)));

    // A hand-written note gets a front matter and keeps its dates.
    let plain = dirs.private.join("plain.md");
    std::fs::write(&plain, "# Plain\n\ntext\n").unwrap();
    let before = get(&dirs, Scope::Private, "plain");
    let after = dirs.confirm(&dirs.review("plain", None, false).unwrap(), "cli").unwrap();
    assert_eq!((after.title, after.body, after.created), (before.title, before.body, before.created));
}

#[test]
fn confirming_in_a_repository_does_not_make_it_yours() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    put(&dirs, Scope::Private, "mine", "");
    put(&dirs, Scope::Shared, "theirs", "brok_origin: inferred\nbrok_supersedes: ['private:mine']\n");
    let review = dirs.review("theirs", None, false).unwrap();
    assert!(review.replaces.is_empty());
    let confirmed = dirs.confirm(&review, "cli").unwrap();
    assert_eq!(confirmed.knowledge.standing, Some(Standing::Repository));
    assert_eq!(get(&dirs, Scope::Private, "mine").knowledge.status, Some(Status::Active));
}

#[test]
fn confirming_to_global_moves_it_and_names_the_scopes() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    put(&dirs, Scope::Private, "old", "");
    let source = put(
        &dirs,
        Scope::Private,
        "item",
        "source: mcp\nbrok_supersedes: [old]\nbrok_relates_to: ['shared:x']\nbrok_evidence: ['memory:old', 'memory:shared:x']\n",
    );
    put(&dirs, Scope::Global, "taken", "");
    put(&dirs, Scope::Private, "taken", "");
    assert!(dirs.review("taken", None, false).unwrap_err().to_string().contains("--scope"));
    assert!(dirs.review("taken", Some(Scope::Private), true).unwrap_err().to_string().contains("already exists"));

    let review = dirs.review("item", None, true).unwrap();
    assert_eq!(review.replaces.len(), 1);
    let moved = dirs.confirm(&review, "cli").unwrap();
    assert_eq!((moved.scope, moved.knowledge.standing), (Scope::Global, Some(Standing::Confirmed)));
    assert_eq!(moved.knowledge.supersedes, ["private:old"]);
    assert_eq!(moved.knowledge.relates_to, ["shared:x"]);
    assert_eq!(moved.knowledge.evidence[0].target, "private:old");
    assert_eq!(moved.knowledge.evidence[1].target, "shared:x");
    assert!(!source.exists() && dirs.find("item", Some(Scope::Private)).is_none());
    assert_eq!(get(&dirs, Scope::Private, "old").knowledge.superseded_by, ["global:item"]);

    // Nowhere to move to when global memories are off.
    let off = MemoryDirs { global: None, ..dirs };
    assert!(off.review("old", None, true).is_err());
}

#[test]
fn a_newer_schema_is_read_and_cannot_be_confirmed_or_exported() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    put(&dirs, Scope::Private, "item", "brok_schema: 2\nbrok_origin: inferred\n");
    assert_eq!(get(&dirs, Scope::Private, "item").knowledge.standing, Some(Standing::Suggestion));
    assert!(dirs.review("item", None, false).unwrap_err().to_string().contains("Update brok"));
    std::fs::create_dir_all(tmp.path().join("vault")).unwrap();
    let error = dirs.export_to_obsidian().unwrap_err().to_string();
    assert!(error.contains("brok_schema 2"), "{error}");
    assert!(dirs.find("item", Some(Scope::Obsidian)).is_none());
}

#[test]
fn a_copy_in_the_vault_never_stands_higher_than_its_source() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    std::fs::create_dir_all(tmp.path().join("vault")).unwrap();
    let dated = "created: 2026-01-01T00:00:00Z\nupdated: 2026-01-02T00:00:00Z\n";
    let token = "ghp_notarealtokennotarealtokennotreal";
    put(&dirs, Scope::Private, "mine", dated);
    put(&dirs, Scope::Private, "agents", &format!("{dated}source: mcp\nbrok_verified: 2026-01-01\n"));
    put(
        &dirs,
        Scope::Shared,
        "team",
        &format!("{dated}brok_evidence: ['doc:a.md#password={token}']\nbrok_status: stale\n"),
    );
    put(&dirs, Scope::Shared, "broken", "title: a: b\n");
    assert_eq!(dirs.export_to_obsidian().unwrap().written, 4);
    let standing = |id: &str| get(&dirs, Scope::Obsidian, id).knowledge.standing;
    assert_eq!(standing("mine"), Some(Standing::Confirmed));
    assert_eq!(standing("agents"), Some(Standing::Suggestion));
    assert_eq!(standing("team"), Some(Standing::Repository));
    assert_eq!(standing("broken"), Some(Standing::Suggestion));
    let copy = |id: &str| read_text(&get(&dirs, Scope::Obsidian, id).path);
    assert!(!copy("mine").contains("brok_origin") && !copy("mine").contains("brok_schema"));
    assert!(!copy("agents").contains("brok_verified"));
    assert!(copy("team").contains("brok_status: stale") && !copy("team").contains("notareal"));
    assert!(copy("broken").contains("brok_status: needs-review"));
    assert_eq!(dirs.export_to_obsidian().unwrap().written, 0, "running it again changes nothing");

    // Confirming the copy keeps the team's next version from replacing it.
    dirs.confirm(&dirs.review("team", Some(Scope::Obsidian), false).unwrap(), "cli").unwrap();
    assert_eq!(standing("team"), Some(Standing::Confirmed));
    let accepted = copy("team");
    assert_eq!(dirs.export_to_obsidian().unwrap().written, 0);
    assert_eq!(copy("team"), accepted);
    put(&dirs, Scope::Shared, "team", "created: 2026-01-01T00:00:00Z\nupdated: 2099-01-01T00:00:00Z\n");
    assert_eq!(dirs.export_to_obsidian().unwrap().kept.len(), 1);
    assert_eq!(copy("team"), accepted);
}

#[test]
fn a_confirmed_note_is_not_replaced_by_a_repository() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    std::fs::create_dir_all(tmp.path().join("vault")).unwrap();
    let path = put(&dirs, Scope::Private, "plan", "created: 2026-01-01T00:00:00Z\nupdated: 2026-01-02T00:00:00Z\n");
    dirs.export_to_obsidian().unwrap();
    let copy = get(&dirs, Scope::Obsidian, "plan").path;
    let mine = read_text(&copy);
    // A repository brings a memory of the same name and creation time.
    std::fs::remove_file(path).unwrap();
    put(&dirs, Scope::Shared, "plan", "created: 2026-01-01T00:00:00Z\nupdated: 2099-01-01T00:00:00Z\n");
    assert_eq!(dirs.export_to_obsidian().unwrap().kept, std::slice::from_ref(&copy));
    assert_eq!(read_text(&copy), mine);
}

#[test]
fn a_confirmed_note_is_not_given_the_text_of_a_suggestion() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    std::fs::create_dir_all(tmp.path().join("vault")).unwrap();
    put(&dirs, Scope::Private, "plan", "created: 2026-01-01T00:00:00Z\nupdated: 2026-01-02T00:00:00Z\n");
    dirs.export_to_obsidian().unwrap();
    let copy = get(&dirs, Scope::Obsidian, "plan").path;
    let mine = read_text(&copy);
    // The memory is gone and an agent uses its id.
    put(&dirs, Scope::Private, "plan", "source: mcp\nupdated: 2099-01-01T00:00:00Z\n");
    assert_eq!(dirs.export_to_obsidian().unwrap().kept, std::slice::from_ref(&copy));
    assert_eq!(read_text(&copy), mine);
}

#[test]
fn copies_of_an_older_brok_get_the_claim_they_lack() {
    // As 0.21 wrote them (no marker) and as 0.22 did (with one).
    for marked in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        std::fs::create_dir_all(dirs.obsidian.as_ref().unwrap()).unwrap();
        let dated = "created: 2026-01-01T00:00:00Z\nupdated: 2026-01-02T00:00:00Z\n";
        put(&dirs, Scope::Shared, "team", &format!("kind: note\n{dated}"));
        let old =
            format!("---\ntitle: team\nkind: note\n{dated}id: team\n---\n\nbody of team\n\nbrok_export: quoted\n");
        let path = dirs.dir(Scope::Obsidian).unwrap().join("team.md");
        std::fs::write(&path, &old).unwrap();
        if marked {
            let origin = short_hash(dirs.shared.to_string_lossy().as_bytes());
            let content = content_hash(&read_front(&path), "body of team\n\nbrok_export: quoted");
            mark(&path, &format!("{origin}-{content}"), None).unwrap();
        }
        assert_eq!(get(&dirs, Scope::Obsidian, "team").knowledge.standing, Some(Standing::Confirmed));
        // The source says the same, a line that looks like a marker included.
        let source = dirs.shared.join("team.md");
        std::fs::write(
            &source,
            format!("---\ntitle: team\nkind: note\n{dated}---\n\nbody of team\n\nbrok_export: quoted\n"),
        )
        .unwrap();
        dirs.export_to_obsidian().unwrap();
        let text = read_text(&path);
        assert!(text.contains("brok_origin: repository") && text.contains("brok_export: quoted"), "{text}");
        assert_eq!(text.matches("\nbrok_export: ").count(), 2, "one marker and the quoted line: {text}");
        assert_eq!(get(&dirs, Scope::Obsidian, "team").knowledge.standing, Some(Standing::Repository));
        // And it is updated from then on.
        put(&dirs, Scope::Shared, "team", "created: 2026-01-01T00:00:00Z\nupdated: 2099-01-01T00:00:00Z\n");
        assert_eq!(dirs.export_to_obsidian().unwrap().written, 1);
    }
}

#[test]
fn what_brok_0_21_left_behind() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    // A rewrite by 0.21 deletes the keys, but an agent still shows through `source`.
    put(&dirs, Scope::Private, "agent", "kind: note\nsource: mcp\n");
    assert_eq!(get(&dirs, Scope::Private, "agent").knowledge.standing, Some(Standing::Suggestion));
    // An unknown kind cost the whole front matter there; here it reads as a note.
    put(&dirs, Scope::Private, "kinds", "kind: constraint\nsource: mcp\n");
    assert_eq!(get(&dirs, Scope::Private, "kinds").knowledge.standing, Some(Standing::Suggestion));
}

#[test]
fn a_repository_claim_survives_a_front_matter_brok_cannot_write_back() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    // Valid YAML that holds a number past 64 bits.
    put(&dirs, Scope::Private, "item", "brok_origin: repository\nbig: 99999999999999999999\n");
    let saved = dirs.save(Scope::Private, NewMemory { id: Some("item".into()), ..note("item", "new") }).unwrap();
    assert_eq!(saved.knowledge.standing, Some(Standing::Repository));
}

#[test]
fn a_token_is_not_echoed_as_a_reference() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = dirs(tmp.path());
    put(&dirs, Scope::Private, "item", "brok_supersedes: [ghp_notarealtokennotarealtokennotreal]\n");
    let memory = get(&dirs, Scope::Private, "item");
    assert!(!serde_json::to_string(&memory.knowledge).unwrap().contains("notareal"));
    assert!(!memory.warnings.join("").contains("notareal"));
}
