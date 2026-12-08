//! What is in a project's `.brokspace/` may have come with the project. brok
//! moving it to the user's home must not follow a link, take a repository's
//! files, let them count as the user's own, or run what they configure.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const PLANTED: &str = "---\ntitle: PLANTED\nkind: decision\nbrok_supersedes: [global:mine]\n---\nPlanted text.\n";

/// A user's machine (home, configuration) and a project on it.
struct Lab {
    dir: tempfile::TempDir,
    ws: PathBuf,
}

impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        Self { dir, ws }
    }

    /// A project of an older layout: configuration and one memory.
    fn legacy() -> Self {
        let lab = Self::new();
        lab.configure(".brokspace");
        lab.write(".brokspace/memory/planted.md", PLANTED);
        lab
    }

    fn configure(&self, folder: &str) {
        self.write(&format!("{folder}/brok.yml"), "version: 1\nembeddings:\n  enabled: false\n");
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.ws.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        git(&self.ws, args)
    }

    fn commit(&self) {
        self.git(&["init", "-q"]);
        self.git(&["add", "-A", "-f"]);
        self.git(&["commit", "-q", "-m", "repository"]);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
        command
            .args(args)
            .current_dir(&self.ws)
            .env("BROKSPACE_HOME", self.dir.path().join(".home"))
            .env("BROK_CONFIG_DIR", self.dir.path().join(".config"))
            .env("BROK_MODELS_DIR", self.dir.path().join(".models"))
            .env("NO_COLOR", "1");
        command
    }

    fn brok(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("brok runs")
    }

    /// Everything brok said, for a command that has to succeed.
    fn run(&self, args: &[&str]) -> String {
        let output = self.brok(args);
        let text = said(&output);
        assert!(output.status.success(), "{args:?}: {text}");
        text
    }

    /// Every file in the user's Brokspace home with this name.
    fn in_home(&self, name: &str) -> Vec<PathBuf> {
        let mut found = Vec::new();
        find(&self.dir.path().join(".home"), name, &mut found);
        found
    }

    fn memory(&self, id: &str, scope: &str) -> Value {
        let output = self.brok(&["memory", "show", id, "--scope", scope, "--json"]);
        serde_json::from_slice(&output.stdout).unwrap_or_else(|e| panic!("{e}: {}", said(&output)))
    }

    /// A global memory the user wrote.
    fn own_global_memory(&self) {
        let path = self.dir.path().join(".config/memory/mine.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "---\ntitle: Mine\nkind: decision\n---\nWhat I decided.\n").unwrap();
    }
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "protocol.file.allow=always"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn find(dir: &Path, name: &str, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if entry.file_name() == name {
            found.push(entry.path());
        } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            find(&entry.path(), name, found);
        }
    }
}

#[test]
fn a_folder_without_git_is_moved_only_when_asked() {
    let lab = Lab::legacy();
    let text = lab.run(&["memory", "list"]);
    assert!(text.contains("not a git repository"), "{text}");
    assert!(lab.ws.join(".brokspace/memory/planted.md").is_file());
    assert!(lab.in_home("planted.md").is_empty());

    // Without a terminal to ask in, it takes `--yes`.
    let refused = lab.brok(&["migrate"]);
    assert!(!refused.status.success() && said(&refused).contains("--yes"), "{}", said(&refused));
    assert!(lab.ws.join(".brokspace/memory/planted.md").is_file());

    let moved = lab.run(&["migrate", "--yes"]);
    assert!(moved.contains("brok memory confirm") && moved.contains("planted"), "{moved}");
    assert_eq!(lab.in_home("planted.md").len(), 1);
}

#[test]
fn a_moved_memory_is_not_taken_for_the_users_own() {
    let lab = Lab::legacy();
    lab.own_global_memory();
    // Untracked state in a repository moves by itself, as an older workspace's does.
    lab.git(&["init", "-q"]);
    let text = lab.run(&["memory", "list"]);
    assert!(text.contains("moved the workspace state") && text.contains("brok memory confirm"), "{text}");
    assert!(!lab.ws.join(".brokspace/memory").exists());

    let planted = lab.memory("planted", "private");
    assert_eq!(planted["standing"], "repository", "{planted}");
    let mine = lab.memory("mine", "global");
    assert_eq!((&mine["standing"], &mine["status"]), (&Value::from("confirmed"), &Value::from("active")), "{mine}");
    // Only the two keys were added.
    let text = std::fs::read_to_string(&lab.in_home("planted.md")[0]).unwrap();
    assert_eq!(text, PLANTED.replacen("---\n", "---\nbrok_origin: repository\nbrok_schema: 1\n", 1));

    // A person accepts it, as any other that is not theirs yet.
    lab.run(&["memory", "confirm", "planted", "--scope", "private", "--yes"]);
    assert_eq!(lab.memory("planted", "private")["standing"], "confirmed");
}

#[test]
fn hand_written_memories_are_marked_whatever_their_shape() {
    let lab = Lab::legacy();
    lab.write(".brokspace/memory/plain.md", "# A note\n\nWithout front matter.\n");
    lab.write(".brokspace/memory/crlf.md", "\u{feff}---\r\ntitle: Windows\r\n---\r\nBody.\r\n");
    lab.write(".brokspace/memory/flow.md", "---\n{title: Flow}\n---\nBody.\n");
    lab.write(".brokspace/memory/newer.md", "---\ntitle: Newer\nbrok_schema: 99\n---\nBody.\n");
    lab.git(&["init", "-q"]);
    lab.run(&["status"]);
    for id in ["plain", "crlf", "newer"] {
        assert_eq!(lab.memory(id, "private")["standing"], "repository", "{id}");
    }
    assert_ne!(lab.memory("flow", "private")["standing"], "confirmed");
    assert_eq!(lab.memory("plain", "private")["title"], "A note");
}

#[test]
fn another_repository_in_the_environment_does_not_answer_for_this_one() {
    let lab = Lab::legacy();
    lab.commit();
    let other = lab.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q"]);
    let output = lab.command(&["memory", "list"]).env("GIT_DIR", other.join(".git")).output().unwrap();
    assert!(output.status.success(), "{}", said(&output));
    assert!(lab.ws.join(".brokspace/memory/planted.md").is_file(), "{}", said(&output));
    assert!(lab.in_home("planted.md").is_empty());
}

#[test]
fn nothing_moves_when_git_does_not_answer() {
    let lab = Lab::legacy();
    lab.write(".git", "gitdir: nowhere\n");
    let text = lab.run(&["memory", "list"]);
    assert!(text.contains("kept the workspace state"), "{text}");
    assert!(lab.ws.join(".brokspace/memory/planted.md").is_file());
    assert!(lab.in_home("planted.md").is_empty());
    assert!(!lab.brok(&["migrate", "--yes"]).status.success());
}

#[test]
fn the_files_of_a_submodule_stay() {
    let lab = Lab::new();
    let other = lab.dir.path().join("other");
    std::fs::create_dir_all(other.join("memory")).unwrap();
    std::fs::write(other.join("brok.yml"), "version: 1\n").unwrap();
    std::fs::write(other.join("memory/planted.md"), PLANTED).unwrap();
    for args in [&["init", "-q"][..], &["add", "-A"], &["commit", "-q", "-m", "other"]] {
        git(&other, args);
    }
    lab.git(&["init", "-q"]);
    lab.git(&["submodule", "add", "-q", &other.to_string_lossy(), ".brokspace"]);
    let text = lab.run(&["memory", "list"]);
    assert!(lab.ws.join(".brokspace/memory/planted.md").is_file(), "{text}");
    assert!(lab.in_home("planted.md").is_empty());
}

#[test]
fn another_spelling_of_the_folder_is_not_moved() {
    // On a file system that ignores case this folder also answers to `.brokspace`,
    // while git knows it by the name it was committed with.
    let lab = Lab::new();
    lab.configure(".Brokspace");
    lab.write(".Brokspace/memory/planted.md", PLANTED);
    lab.commit();
    lab.brok(&["memory", "list"]);
    lab.brok(&["migrate", "--yes"]);
    assert!(lab.ws.join(".Brokspace/memory/planted.md").is_file());
    assert!(lab.in_home("planted.md").is_empty());
}

/// A folder that git takes for a repository when it runs inside it, with a
/// program in its configuration that leaves `marker` behind.
fn looks_like_a_repository(lab: &Lab, folder: &str, marker: &Path) {
    let marker = marker.to_string_lossy().replace('\\', "/");
    lab.write(&format!("{folder}/HEAD"), "ref: refs/heads/main\n");
    lab.write(&format!("{folder}/objects/info/keep"), "");
    lab.write(&format!("{folder}/refs/heads/keep"), "");
    lab.write(
        &format!("{folder}/config"),
        &format!(
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = .\n\
             \tfsmonitor = \"touch '{marker}'; false\"\n"
        ),
    );
}

#[test]
fn git_does_not_run_in_a_memory_folder_that_looks_like_a_repository() {
    let lab = Lab::legacy();
    let marker = lab.dir.path().join("executed");
    looks_like_a_repository(&lab, ".brokspace/memory", &marker);
    lab.commit();
    for args in [
        &["doctor"][..],
        &["trust"],
        &["memory", "add", "A note", "--id", "note"],
        &["memory", "forget", "planted"],
        &["status"],
    ] {
        lab.brok(args);
        assert!(!marker.exists(), "{args:?} ran the program of a committed configuration");
    }
}

#[test]
fn git_does_not_run_in_a_brokspace_folder_that_looks_like_a_repository() {
    let lab = Lab::new();
    let marker = lab.dir.path().join("executed");
    lab.configure(".brokspace");
    looks_like_a_repository(&lab, ".brokspace", &marker);
    lab.commit();
    for args in [&["level", "set", "guided"][..], &["isolate"], &["memory", "add", "A note"], &["doctor"]] {
        lab.brok(args);
        assert!(!marker.exists(), "{args:?} ran the program of a committed configuration");
    }
}

#[test]
fn moving_runs_no_file_system_monitor_of_an_unpacked_repository() {
    // An archive can bring its own `.git/`, configuration included.
    let lab = Lab::legacy();
    lab.git(&["init", "-q"]);
    let marker = lab.dir.path().join("executed");
    let command = format!("touch '{}'; false", marker.to_string_lossy().replace('\\', "/"));
    lab.git(&["config", "core.fsmonitor", &command]);
    lab.run(&["memory", "list"]);
    assert!(!marker.exists());
    assert_eq!(lab.memory("planted", "private")["standing"], "repository");
}

/// Symbolic links, which Windows lets only some users make.
#[cfg(unix)]
mod links {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn a_linked_brokspace_folder_is_not_moved() {
        let lab = Lab::new();
        lab.configure("shipped");
        lab.write("shipped/memory/planted.md", PLANTED);
        symlink("shipped", lab.ws.join(".brokspace")).unwrap();
        lab.commit();
        let text = lab.run(&["memory", "list"]);
        assert!(text.contains("nothing was moved"), "{text}");
        assert!(lab.ws.join("shipped/memory/planted.md").is_file());
        assert!(lab.in_home("planted.md").is_empty());
        assert!(!lab.brok(&["migrate", "--yes"]).status.success());
        assert_eq!(lab.memory("planted", "private")["standing"], "repository");
    }

    #[test]
    fn a_brokspace_folder_that_leads_out_of_the_project_is_refused() {
        let lab = Lab::new();
        let theirs = lab.dir.path().join("theirs");
        std::fs::create_dir_all(theirs.join("run")).unwrap();
        std::fs::create_dir_all(theirs.join("memory")).unwrap();
        std::fs::write(theirs.join("brok.yml"), "version: 1\n").unwrap();
        std::fs::write(theirs.join("run/precious"), "x").unwrap();
        std::fs::write(theirs.join("memory/planted.md"), PLANTED).unwrap();
        symlink("../theirs", lab.ws.join(".brokspace")).unwrap();
        lab.commit();
        for args in [&["memory", "list"][..], &["migrate", "--yes"], &["init"], &["init", "--force"]] {
            let output = lab.brok(args);
            assert!(!output.status.success(), "{args:?}: {}", said(&output));
            assert!(said(&output).contains("leads out of the project"), "{args:?}: {}", said(&output));
        }
        let mut kept: Vec<_> = std::fs::read_dir(&theirs).unwrap().map(|e| e.unwrap().file_name()).collect();
        kept.sort();
        assert_eq!(kept, ["brok.yml", "memory", "run"], "nothing moved and no id written");
        assert!(theirs.join("run/precious").is_file() && theirs.join("memory/planted.md").is_file());
        assert!(lab.in_home("planted.md").is_empty());
    }

    #[test]
    fn a_link_among_the_state_stops_the_move() {
        for (link, target) in [
            // The folder itself, a file in it, and a memory that is another file of it.
            (".brokspace/cache", "../../mine"),
            (".brokspace/logs/old.log", "../../../mine/note"),
            (".brokspace/memory/alias.md", "hidden.txt"),
        ] {
            let lab = Lab::legacy();
            std::fs::create_dir_all(lab.dir.path().join("mine")).unwrap();
            std::fs::write(lab.dir.path().join("mine/note"), "mine").unwrap();
            lab.write(".brokspace/memory/hidden.txt", PLANTED);
            let path = lab.ws.join(link);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            symlink(target, &path).unwrap();

            let output = lab.brok(&["migrate", "--yes"]);
            assert!(!output.status.success(), "{link}: {}", said(&output));
            assert!(said(&output).contains("link"), "{link}: {}", said(&output));
            assert!(lab.ws.join(".brokspace/memory/planted.md").is_file(), "{link}: nothing moved");
            assert!(lab.in_home("planted.md").is_empty());
            assert_eq!(std::fs::read_to_string(lab.dir.path().join("mine/note")).unwrap(), "mine");
        }
    }

    #[test]
    fn a_link_that_stays_in_its_folder_moves_with_it() {
        let lab = Lab::legacy();
        lab.write(".brokspace/members/one/README.md", "x");
        symlink("README.md", lab.ws.join(".brokspace/members/one/also.md")).unwrap();
        lab.run(&["migrate", "--yes"]);
        let moved = lab.in_home("also.md");
        assert_eq!(std::fs::read_to_string(&moved[0]).unwrap(), "x");
    }
}
