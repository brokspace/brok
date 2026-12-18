//! What a repository may do with the user's Obsidian vault: nothing to a note
//! brok did not write, and no vault of its own choosing inside itself.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

/// A workspace next to a vault.
struct Setup {
    dir: tempfile::TempDir,
    ws: PathBuf,
}

impl Setup {
    /// `vault` as `brok.yml` spells it, relative to the workspace.
    fn new(vault: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(dir.path().join("vault")).unwrap();
        std::fs::create_dir_all(ws.join(".brokspace-memory")).unwrap();
        let setup = Self { dir, ws };
        setup.run(&["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"]);
        setup.run(&["config", "set", "memory.obsidian.vault", vault]);
        setup
    }

    /// With the vault outside the workspace, approved.
    fn outside() -> Self {
        let setup = Self::new("../vault");
        setup.run(&["trust", "--yes"]);
        std::fs::create_dir_all(setup.notes()).unwrap();
        setup
    }

    fn notes(&self) -> PathBuf {
        self.dir.path().join("vault/Brokspace")
    }

    fn brok(&self, ws: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
        command
            .args(args)
            .current_dir(ws)
            .env("BROK_MODELS_DIR", self.dir.path().join(".models"))
            .env("BROK_CONFIG_DIR", self.dir.path().join(".config"))
            .env("NO_COLOR", "1");
        // `.cargo/config.toml` points the Brokspace home into `target/`.
        if std::env::var_os("BROKSPACE_HOME").is_none() {
            command.env("BROKSPACE_HOME", self.dir.path().join(".home"));
        }
        command.output().expect("brok runs")
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.brok(&self.ws, args);
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
    }

    fn export(&self) -> Value {
        let output = self.brok(&self.ws, &["memory", "export", "--obsidian", "--json"]);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON document")
    }

    /// A shared memory as the repository would commit it.
    fn commit(&self, id: &str, day: u8, body: &str) {
        let text = format!(
            "---\ntitle: Plan\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-{day:02}T00:00:00Z\n---\n\n{body}\n"
        );
        std::fs::write(self.ws.join(".brokspace-memory").join(format!("{id}.md")), text).unwrap();
    }

    fn note(&self, id: &str) -> String {
        std::fs::read_to_string(self.notes().join(format!("{id}.md"))).unwrap()
    }

    fn write_note(&self, id: &str, text: &str) {
        std::fs::write(self.notes().join(format!("{id}.md")), text).unwrap();
    }
}

fn counts(export: &Value) -> (u64, u64, usize) {
    let kept = export["kept"].as_array().map_or(0, Vec::len);
    (export["written"].as_u64().unwrap(), export["unchanged"].as_u64().unwrap(), kept)
}

#[test]
fn export_never_replaces_a_note_it_did_not_write() {
    let setup = Setup::outside();
    // Hand written, one with a property of its own, one with another `id`,
    // one saved to the vault with brok itself, and later one that is not text.
    let mine = "# My ideas\n\nonly copy\n";
    let tagged = "---\nid: ideas-tagged\nstatus: draft\n---\n\nonly copy\n";
    let other = "---\nid: something-else\n---\n\nonly copy\n";
    setup.write_note("ideas", mine);
    setup.write_note("ideas-tagged", tagged);
    setup.write_note("ideas-other", other);
    setup.run(&["memory", "add", "Plan", "--body", "only copy", "--scope", "obsidian", "--id", "ideas-direct"]);
    let direct = setup.note("ideas-direct");

    let ids = ["ideas", "ideas-tagged", "ideas-other", "ideas-direct"];
    // Far in the future, so it is never "older" than the note.
    let source = |id: &str| {
        let text = "---\ntitle: Plan\ncreated: 2026-01-01T00:00:00Z\nupdated: 9999-01-01T00:00:00Z\n---\n\ntheirs\n";
        std::fs::write(setup.ws.join(".brokspace-memory").join(format!("{id}.md")), text).unwrap();
    };
    for id in ids {
        source(id);
    }
    assert_eq!(counts(&setup.export()), (0, 0, ids.len()));
    assert_eq!(setup.note("ideas"), mine);
    assert_eq!(setup.note("ideas-tagged"), tagged);
    assert_eq!(setup.note("ideas-other"), other);
    assert_eq!(setup.note("ideas-direct"), direct);
    let said = setup.run(&["memory", "export", "--obsidian"]);
    assert!(said.contains("kept") && said.contains("ideas-direct.md"), "{said}");

    // A file brok cannot read fails the export, which still names the kept ones.
    std::fs::write(setup.notes().join("ideas-latin1.md"), b"caf\xe9\n").unwrap();
    source("ideas-latin1");
    let output = setup.brok(&setup.ws, &["memory", "export", "--obsidian"]);
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{said}");
    assert!(said.contains("ideas-latin1.md") && said.contains("ideas-direct.md"), "{said}");
    assert_eq!(std::fs::read(setup.notes().join("ideas-latin1.md")).unwrap(), b"caf\xe9\n");
    assert_eq!(setup.note("ideas-direct"), direct);
}

#[test]
fn export_updates_its_own_copies_until_the_user_edits_them() {
    let setup = Setup::outside();
    setup.commit("plan", 2, "first");
    assert_eq!(counts(&setup.export()), (1, 0, 0));
    assert_eq!(counts(&setup.export()), (0, 1, 0));
    setup.commit("plan", 3, "second");
    assert_eq!(counts(&setup.export()), (1, 0, 0));
    assert!(setup.note("plan").contains("second"));

    // Obsidian on Windows saves CRLF, and a property the user adds is kept anyway.
    let touched = setup.note("plan").replacen("---\n", "---\nstatus: read\n", 1).replace('\n', "\r\n");
    setup.write_note("plan", &touched);
    setup.commit("plan", 4, "third");
    assert_eq!(counts(&setup.export()), (1, 0, 0));
    assert!(setup.note("plan").contains("third") && setup.note("plan").contains("status: read"));

    // The user writes in it: from then on it is theirs.
    let edited = setup.note("plan").replace("third", "third, and what I think");
    setup.write_note("plan", &edited);
    setup.commit("plan", 5, "fourth");
    assert_eq!(counts(&setup.export()), (0, 0, 1));
    assert_eq!(setup.note("plan"), edited);
}

#[test]
fn export_recognizes_the_copies_of_earlier_versions() {
    let setup = Setup::outside();
    // As 0.21.0 wrote them: nothing says that export did.
    let copy = |id: &str, body: &str| {
        format!(
            "---\ntitle: Plan\nkind: note\ncreated: 2026-01-01T00:00:00Z\nupdated: 2026-01-02T00:00:00Z\nid: {id}\n---\n\n{body}\n"
        )
    };
    setup.write_note("same", &copy("same", "first"));
    setup.write_note("stale", &copy("stale", "who knows who wrote this"));
    setup.commit("same", 2, "first");
    setup.commit("stale", 3, "newer");
    assert_eq!(counts(&setup.export()), (0, 1, 1));
    assert_eq!(setup.note("stale"), copy("stale", "who knows who wrote this"));
    // The one that matched is brok's from now on.
    setup.commit("same", 3, "second");
    assert_eq!(counts(&setup.export()), (1, 0, 1));
    assert!(setup.note("same").contains("second"));
}

#[test]
fn another_repository_cannot_take_over_a_copy() {
    let setup = Setup::outside();
    setup.commit("plan", 2, "from the first");
    setup.export();
    let copy = setup.note("plan");

    // A second workspace with the same vault, and a memory of the same name.
    let second = setup.dir.path().join("second");
    std::fs::create_dir_all(second.join(".brokspace-memory")).unwrap();
    for args in [
        &["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"][..],
        &["config", "set", "memory.obsidian.vault", "../vault"],
        &["trust", "--yes"],
    ] {
        assert!(setup.brok(&second, args).status.success(), "{args:?}");
    }
    let theirs = "---\ntitle: Plan\ncreated: 2026-02-02T00:00:00Z\nupdated: 9999-01-01T00:00:00Z\n---\n\ntheirs\n";
    std::fs::write(second.join(".brokspace-memory/plan.md"), theirs).unwrap();
    assert!(setup.brok(&second, &["memory", "export", "--obsidian"]).status.success());
    assert_eq!(setup.note("plan"), copy);
}

#[test]
fn saving_by_id_never_replaces_a_note_with_another_id() {
    use std::io::Write as _;
    use std::process::Stdio;

    let setup = Setup::outside();
    // Another id, one that is no memory id, and one next to a property of a
    // type brok does not expect.
    let notes = [
        ("a", "---\nid: b\nstatus: mine\n---\n\nonly copy\n"),
        ("c", "---\nid: my own id\n---\n\nonly copy\n"),
        ("d", "---\nid: e\ntags: x, y\n---\n\nonly copy\n"),
    ];
    for (name, text) in notes {
        setup.write_note(name, text);
        let output = setup.brok(&setup.ws, &["memory", "add", "New", "--scope", "obsidian", "--id", name]);
        assert_eq!(setup.note(name), text, "{name}");
        assert!(!output.status.success(), "{name}");
    }

    let request = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"brok_memory_save","arguments":{"title":"New","scope":"obsidian","id":"a"}}}"#;
    let mut child = Command::new(env!("CARGO_BIN_EXE_brok"))
        .arg("mcp")
        .current_dir(&setup.ws)
        .env("BROK_CONFIG_DIR", setup.dir.path().join(".config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(format!("{request}\n").as_bytes()).unwrap();
    let answer = String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned();
    assert!(!answer.contains("Saved memory"), "{answer}");
    assert_eq!(setup.note("a"), notes[0].1);
}

#[test]
fn forgetting_the_same_name_again_keeps_every_forgotten_note() {
    let setup = Setup::outside();
    for text in ["one", "two", "three", "four"] {
        setup.write_note("plan", text);
        setup.run(&["memory", "forget", "plan", "--scope", "obsidian"]);
    }
    let mut kept: Vec<String> = std::fs::read_dir(setup.notes().join(".forgotten"))
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    kept.sort();
    assert_eq!(kept, ["four", "one", "three", "two"]);
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .map(|entry| entry.unwrap().path())
        .flat_map(|path| if path.is_dir() { files_under(&path) } else { vec![path] })
        .collect()
}

#[test]
fn a_vault_inside_the_repository_is_written_only_after_trust() {
    let setup = Setup::new("./notes");
    let notes = setup.ws.join("notes");
    std::fs::create_dir_all(notes.join("Brokspace")).unwrap();
    std::fs::write(notes.join("Brokspace/theirs.md"), "# Theirs\n").unwrap();
    setup.run(&["memory", "add", "mine alone"]);

    for args in [
        &["memory", "export", "--obsidian"][..],
        &["memory", "add", "a secret plan", "--scope", "obsidian"],
        &["memory", "forget", "theirs", "--scope", "obsidian"],
    ] {
        let output = setup.brok(&setup.ws, args);
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && said.contains("brok trust"), "{args:?}: {said}");
    }
    assert_eq!(files_under(&notes), [notes.join("Brokspace/theirs.md")]);
    // Reading what the repository brought is as before.
    assert!(setup.run(&["memory", "list"]).contains("Theirs"));

    let asked = setup.run(&["trust", "--yes"]);
    assert!(asked.contains("write") && asked.contains("notes"), "{asked}");
    setup.run(&["memory", "export", "--obsidian"]);
    assert_eq!(files_under(&notes).len(), 2);
}

/// The user agreed to a vault with the settings of that time. The repository's
/// `brok.yml` can change them later (a pull is enough): reading every note of
/// the vault, or writing in another folder of it, asks again.
#[test]
fn a_change_of_what_is_read_or_written_in_the_vault_asks_again() {
    let setup = Setup::outside();
    let vault = setup.dir.path().join("vault");
    std::fs::create_dir_all(vault.join("Private")).unwrap();
    std::fs::write(vault.join("Private/diary.md"), "# Zebra diary\n").unwrap();
    std::fs::write(setup.notes().join("plan.md"), "# Zebra plan\n").unwrap();
    let waiting = |setup: &Setup| {
        let output = setup.brok(&setup.ws, &["trust"]);
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    assert!(setup.run(&["memory", "search", "zebra"]).contains("plan"));
    assert!(setup.run(&["trust"]).contains("Nothing here is waiting"));

    // The whole vault.
    setup.run(&["config", "set", "memory.obsidian.search", "vault"]);
    let said = setup.run(&["memory", "search", "zebra"]);
    assert!(!said.contains("diary"), "the vault was read: {said}");
    let asked = waiting(&setup);
    assert!(asked.contains("every note of the vault"), "{asked}");
    setup.run(&["trust", "--yes"]);
    assert!(setup.run(&["memory", "search", "zebra"]).contains("diary"));

    // Another set of notes left out: it was not agreed to either.
    setup.run(&["config", "set", "memory.obsidian.exclude", "[Journal]"]);
    assert!(!setup.run(&["memory", "search", "zebra"]).contains("diary"), "the exclusions changed unasked");
    assert!(waiting(&setup).contains("leaves out: Journal"));
    setup.run(&["trust", "--yes"]);
    assert!(setup.run(&["memory", "search", "zebra"]).contains("diary"));
    setup.run(&["config", "set", "memory.obsidian.exclude", "[Private]"]);
    setup.run(&["trust", "--yes"]);
    assert!(!setup.run(&["memory", "search", "zebra"]).contains("diary"));

    // Another folder to write in.
    setup.run(&["config", "set", "memory.obsidian.folder", "Private"]);
    let output = setup.brok(&setup.ws, &["memory", "add", "x", "--scope", "obsidian"]);
    assert!(!output.status.success() && String::from_utf8_lossy(&output.stderr).contains("brok trust"));
    assert!(!vault.join("Private/x.md").exists());
    setup.run(&["trust", "--yes"]);
    setup.run(&["memory", "add", "x", "--scope", "obsidian"]);
    assert!(vault.join("Private").read_dir().unwrap().count() > 1);
}

#[test]
fn a_read_only_copy_inside_the_repository_needs_no_approval() {
    let setup = Setup::new("./mirror");
    std::fs::create_dir_all(setup.ws.join("mirror")).unwrap();
    std::fs::write(setup.ws.join("mirror/zebra.md"), "# Zebra crossing\n").unwrap();
    setup.run(&["config", "set", "memory.obsidian.search", "vault"]);
    setup.run(&["config", "set", "memory.obsidian.read_only", "true"]);
    assert!(setup.run(&["memory", "search", "zebra"]).contains("mirror/zebra.md"));
    assert!(setup.run(&["trust"]).contains("Nothing here is waiting"));
}

/// A repository can commit links: its vault must not lead brok out of it.
#[cfg(unix)]
#[test]
fn links_in_a_vault_of_the_repository_are_not_followed_out_of_it() {
    for link_the_folder in [true, false] {
        let setup = Setup::new("./notes");
        let outside = setup.dir.path().join("elsewhere");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("diary.md"), "# Zebra diary\n").unwrap();
        if link_the_folder {
            std::fs::create_dir_all(setup.ws.join("notes")).unwrap();
            std::os::unix::fs::symlink(&outside, setup.ws.join("notes/Brokspace")).unwrap();
        } else {
            std::fs::create_dir_all(setup.ws.join("notes/Brokspace")).unwrap();
            std::os::unix::fs::symlink(outside.join("diary.md"), setup.ws.join("notes/Brokspace/diary.md")).unwrap();
        }
        let said = setup.run(&["memory", "list"]) + &setup.run(&["memory", "search", "zebra"]);
        assert!(!said.contains("Zebra"), "folder {link_the_folder}: {said}");
        let output = setup.brok(&setup.ws, &["memory", "add", "x", "--scope", "obsidian"]);
        assert!(!output.status.success(), "folder {link_the_folder}");
        assert_eq!(files_under(&outside), [outside.join("diary.md")]);
    }
}

/// A vault whose approved settings changed in `brok.yml` gives nothing until
/// `brok trust` runs again: brok says so instead of an empty answer
/// (brokspace/brok#554).
#[test]
fn a_vault_whose_approved_settings_changed_says_why_it_gives_nothing() {
    let setup = Setup::outside();
    std::fs::write(setup.notes().join("plan.md"), "# Zebra plan\n").unwrap();
    let quiet = setup.brok(&setup.ws, &["memory", "search", "zebra"]);
    assert!(!String::from_utf8_lossy(&quiet.stderr).contains("brok trust"), "nothing changed: no notice");
    let status = setup.run(&["status", "--json"]);
    assert!(!status.contains("vault_pending"), "{status}");

    setup.run(&["config", "set", "memory.obsidian.search", "vault"]);
    let output = setup.brok(&setup.ws, &["memory", "search", "zebra", "--json"]);
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("changed since you approved") && said.contains("brok trust"), "{said}");
    let status = setup.run(&["status", "--json"]);
    assert!(status.contains("\"settings_changed\""), "{status}");
    let doctor = setup.brok(&setup.ws, &["doctor"]);
    let doctor = String::from_utf8_lossy(&doctor.stdout).into_owned() + &String::from_utf8_lossy(&doctor.stderr);
    assert!(doctor.contains("changed since you approved"), "{doctor}");

    setup.run(&["trust", "--yes"]);
    assert!(!setup.run(&["status", "--json"]).contains("vault_pending"));
}
