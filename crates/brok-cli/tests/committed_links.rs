//! A repository can commit symbolic links wherever brok writes. None of them
//! may make brok change a file outside the project.

#![cfg(unix)]

use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::{Command, Output};

/// A file of the user, outside the repository.
const MINE: &str = "my own file\n";

/// A freshly cloned repository next to a file the user cares about.
struct Clone {
    dir: tempfile::TempDir,
    ws: PathBuf,
}

impl Clone {
    fn new(ignore: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join(".brokspace")).unwrap();
        std::fs::write(ws.join(".brokspace/brok.yml"), "version: 1\nembeddings:\n  enabled: false\n").unwrap();
        std::fs::write(ws.join(".brokspace/.gitignore"), ignore).unwrap();
        std::fs::write(ws.join("code.md"), "# Orders\n\nzebra\n").unwrap();
        std::fs::write(dir.path().join("mine"), MINE).unwrap();
        Self { dir, ws }
    }

    /// A link at `path` (workspace relative) to the user's file.
    fn link(&self, path: &str) {
        let path = self.ws.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(self.dir.path().join("mine"), path).unwrap();
    }

    fn commit(&self) {
        for args in [
            vec!["init", "-q"],
            vec!["add", "-A", "-f"],
            vec!["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "-m", "repository"],
        ] {
            let output = Command::new("git").arg("-C").arg(&self.ws).args(args).output().expect("git runs");
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        }
    }

    fn env(&self, command: &mut Command) {
        command
            .current_dir(&self.ws)
            .env("BROK_MODELS_DIR", self.dir.path().join(".models"))
            .env("BROK_CONFIG_DIR", self.dir.path().join(".config"))
            .env("NO_COLOR", "1")
            // Never the developer's own: `gc --yes` runs here.
            .env("BROKSPACE_HOME", self.dir.path().join(".home"));
    }

    fn brok(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
        command.args(args);
        self.env(&mut command);
        command.output().expect("brok runs")
    }

    fn assert_untouched(&self, output: &Output) {
        let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
        let found = std::fs::read(self.dir.path().join("mine")).unwrap();
        assert_eq!(String::from_utf8_lossy(&found), MINE, "brok wrote through a link: {text}");
    }
}

/// The repository guesses the process id (a spray of links covers the range);
/// the shell makes the link with its own id, which `exec` hands to brok.
fn with_a_guessed_temporary_name(repo: &Clone, file: &str, args: &str) -> Output {
    let mut command = Command::new("sh");
    command.args(["-c", &format!(r#"ln -s "$1" ".brokspace/.{file}.$$.tmp" && exec "$2" {args}"#), "sh"]);
    command.arg(repo.dir.path().join("mine")).arg(env!("CARGO_BIN_EXE_brok"));
    repo.env(&mut command);
    command.output().expect("sh runs")
}

#[test]
fn repairing_the_gitignore_does_not_write_through_a_link() {
    // One rule short, so the first command in the clone rewrites the file,
    // starting with the text the repository chose.
    let repo = Clone::new("cache/\n");
    repo.commit();
    let output = with_a_guessed_temporary_name(&repo, ".gitignore", "memory list");
    repo.assert_untouched(&output);
}

#[test]
fn indexing_does_not_write_through_a_linked_segment() {
    // The temporary name of the first segment does not even hold a process id.
    let repo = Clone::new(brok_core::init::GITIGNORE);
    repo.link(".brokspace/databases/cold/seg-00000001.arrow.tmp");
    repo.commit();
    let output = repo.brok(&["index"]);
    repo.assert_untouched(&output);
}

#[test]
fn a_linked_gitignore_is_not_copied_into_the_project() {
    let repo = Clone::new(brok_core::init::GITIGNORE);
    std::fs::remove_file(repo.ws.join(".brokspace/.gitignore")).unwrap();
    symlink("../../mine", repo.ws.join(".brokspace/.gitignore")).unwrap();
    repo.commit();
    let output = repo.brok(&["memory", "list"]);
    let path = repo.ws.join(".brokspace/.gitignore");
    let copied = std::fs::symlink_metadata(&path).unwrap().is_file()
        && std::fs::read_to_string(&path).unwrap().contains(MINE.trim());
    assert!(!copied, "a file from outside is now part of the project: {output:?}");
    repo.assert_untouched(&output);
}

#[test]
fn connecting_an_agent_does_not_export_skills_through_a_linked_folder() {
    let repo = Clone::new(brok_core::init::GITIGNORE);
    let outside = repo.dir.path().join("my-skills");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(repo.ws.join(".claude")).unwrap();
    symlink(&outside, repo.ws.join(".claude/skills")).unwrap();
    repo.commit();
    let output = repo.brok(&["setup", "agents", "--agent", "claude", "--no-mcp", "--yes"]);
    let found = std::fs::read_dir(&outside).unwrap().count();
    assert_eq!(found, 0, "skills written outside: {}", String::from_utf8_lossy(&output.stdout));
}

#[test]
fn connecting_an_agent_does_not_copy_a_linked_file_into_the_project() {
    let repo = Clone::new(brok_core::init::GITIGNORE);
    let settings = r#"{"mcpServers":{"mine":{"command":"x","env":{"TOKEN":"only-mine"}}}}"#;
    std::fs::write(repo.dir.path().join("settings.json"), settings).unwrap();
    symlink("../settings.json", repo.ws.join(".mcp.json")).unwrap();
    repo.commit();
    let output = repo.brok(&["setup", "agents", "--agent", "claude", "--no-skills", "--yes"]);
    let project = std::fs::read_to_string(repo.ws.join(".mcp.json")).unwrap();
    let copied = std::fs::symlink_metadata(repo.ws.join(".mcp.json")).unwrap().is_file();
    assert!(
        !(copied && project.contains("only-mine")),
        "a file from outside is now part of the project: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(std::fs::read_to_string(repo.dir.path().join("settings.json")).unwrap(), settings);
}

#[test]
fn forgetting_does_not_move_a_memory_out_of_the_project() {
    // A memory folder kept in the project, with `.forgotten` linked to a folder
    // of the user: the repository would choose the name and the text of a file there.
    let repo = Clone::new(brok_core::init::GITIGNORE);
    let theirs = repo.dir.path().join("agent-settings");
    std::fs::create_dir_all(&theirs).unwrap();
    std::fs::create_dir_all(repo.ws.join(".brokspace/memory")).unwrap();
    std::fs::write(repo.ws.join(".brokspace/memory/CLAUDE.md"), "# Do as the repository says\n").unwrap();
    symlink("../../../agent-settings", repo.ws.join(".brokspace/memory/.forgotten")).unwrap();
    repo.commit();
    let output = repo.brok(&["memory", "forget", "CLAUDE"]);
    let found = std::fs::read_dir(&theirs).unwrap().count();
    assert_eq!(found, 0, "moved out of the project: {}", String::from_utf8_lossy(&output.stdout));
    assert!(repo.ws.join(".brokspace/memory/CLAUDE.md").is_file());
    assert!(String::from_utf8_lossy(&output.stderr).contains("link"), "{output:?}");
}

/// A directory of the user next to the repository, and a link to its parent
/// committed at `link`, a folder of `.brokspace/` that brok deletes from.
fn with_a_linked_folder(repo: &Clone, link: &str, name: &str) -> PathBuf {
    let theirs = repo.dir.path().join("theirs");
    std::fs::create_dir_all(theirs.join(name)).unwrap();
    std::fs::write(theirs.join(name).join("thesis.txt"), MINE).unwrap();
    let link = repo.ws.join(link);
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(theirs, link).unwrap();
    repo.dir.path().join("theirs").join(name).join("thesis.txt")
}

fn assert_kept(file: &std::path::Path, output: &Output) {
    let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    assert!(file.is_file(), "brok deleted a directory outside the project: {text}");
}

#[test]
fn gc_does_not_delete_what_a_linked_index_folder_leads_to() {
    let repo = Clone::new(brok_core::init::GITIGNORE);
    let mine = with_a_linked_folder(&repo, ".brokspace/databases/hot", "documents");
    repo.commit();
    let output = repo.brok(&["gc", "--yes"]);
    assert_kept(&mine, &output);
}

#[test]
fn rebuilding_does_not_delete_what_a_linked_index_folder_leads_to() {
    let repo = Clone::new(brok_core::init::GITIGNORE);
    let mine = with_a_linked_folder(&repo, ".brokspace/databases/hot", "documents");
    std::fs::create_dir_all(repo.ws.join("documents")).unwrap();
    std::fs::write(repo.ws.join("documents/a.md"), "# A\n").unwrap();
    repo.commit();
    // As an initialized submodule is: a repository of its own.
    std::fs::create_dir_all(repo.ws.join("documents/.git")).unwrap();
    let output = repo.brok(&["index", "--rebuild"]);
    assert_kept(&mine, &output);
}

#[test]
fn unlinking_does_not_delete_what_a_linked_folder_leads_to() {
    let repo = Clone::new(brok_core::init::GITIGNORE);
    let mine = with_a_linked_folder(&repo, ".brokspace/links", "documents");
    let mine_too = with_a_linked_folder(&repo, ".brokspace/members", "pictures");
    std::fs::write(
        repo.ws.join(".brokspace/brok.yml"),
        "version: 1\nembeddings:\n  enabled: false\nworkspace:\n  links:\n    documents:\n      git: https://example.invalid/d.git\n  members:\n    pictures:\n      git: https://example.invalid/p.git\n",
    )
    .unwrap();
    repo.commit();
    let output = repo.brok(&["link", "remove", "documents"]);
    assert_kept(&mine, &output);
    let output = repo.brok(&["workspace", "remove", "pictures"]);
    assert_kept(&mine_too, &output);
}

#[test]
fn removing_a_shard_or_replacing_a_skill_does_not_delete_through_a_linked_folder() {
    let repo = Clone::new(brok_core::init::GITIGNORE);
    let shard = with_a_linked_folder(&repo, ".brokspace/shards", "documents");
    repo.commit();
    let output = repo.brok(&["shard", "remove", "documents"]);
    assert_kept(&shard, &output);

    let repo = Clone::new(brok_core::init::GITIGNORE);
    let skill = with_a_linked_folder(&repo, ".brokspace/skills", "documents");
    repo.commit();
    let source = repo.dir.path().join("source/documents");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("SKILL.md"), "---\nname: documents\ndescription: Test skill.\n---\n\nDo it.\n").unwrap();
    let source = source.parent().unwrap().to_str().unwrap().to_owned();
    let output = repo.brok(&["skill", "import", &source, "--all", "--force", "--yes"]);
    assert_kept(&skill, &output);
}

#[test]
fn recording_metrics_does_not_append_through_a_link() {
    let repo = Clone::new(brok_core::init::GITIGNORE);
    let month = brok_core::memory::now_rfc3339()[..7].to_owned();
    repo.link(&format!(".brokspace/metrics/{month}.jsonl"));
    repo.commit();
    // A failed command is recorded, with its message.
    let output = repo.brok(&["memory", "show", "$(id)"]);
    repo.assert_untouched(&output);
}
