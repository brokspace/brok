//! Installer and registry round trip with local sources.

use brok_core::WorkspacePaths;
use brok_sdk::ShardManifest;
use brok_shard::install::install_builtin;
use brok_shard::{AutoApprove, Consent, InstallMethod, InstallOptions, InstallSource, Registry, ShardSource, install};

fn make_shard(dir: &std::path::Path, version: &str, requires: Option<&str>) {
    let mut manifest = serde_json::json!({
        "name": "demo-shard",
        "version": version,
        "entrypoint": "bin/demo",
        "permissions": { "filesystem": { "read": ["src/"] } },
        "subscribes_to": ["file:changed"],
        "publishes_to": ["demo:found"]
    });
    if let Some(requires) = requires {
        manifest["brok"] = requires.into();
    }
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(dir.join("shard.json"), manifest.to_string()).unwrap();
    let binary = if cfg!(windows) { "bin/demo.exe" } else { "bin/demo" };
    std::fs::write(dir.join(binary), b"#!/bin/sh\necho demo\n").unwrap();
}

struct Deny;
impl Consent for Deny {
    fn approve(&self, _: &ShardManifest, report: &[String]) -> bool {
        assert!(report.iter().any(|l| l.contains("src/")));
        false
    }
}

#[tokio::test]
async fn install_upgrade_and_remove() {
    let ws = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let paths = WorkspacePaths::new(ws.path());
    let registry = Registry::new(&paths);
    let log = |_: &str| {};

    make_shard(src.path(), "0.1.0", Some(">=0.1.0"));
    let source = InstallSource::parse(src.path().to_str().unwrap(), None);
    assert!(matches!(source, InstallSource::Local(_)));

    let err = install(&registry, source.clone(), InstallOptions::default(), &Deny, &log).await.unwrap_err();
    assert!(err.to_string().contains("cancelled"));
    assert!(registry.list().unwrap().is_empty());

    let outcome = install(&registry, source.clone(), InstallOptions::default(), &AutoApprove, &log).await.unwrap();
    assert_eq!(outcome.method, InstallMethod::Prebuilt);
    assert!(outcome.shard.is_runnable());
    assert!(matches!(outcome.shard.lock.as_ref().unwrap().source, ShardSource::Local { .. }));

    // Same version again needs --force; a newer version upgrades.
    assert!(install(&registry, source.clone(), InstallOptions::default(), &AutoApprove, &log).await.is_err());
    make_shard(src.path(), "0.2.0", None);
    let upgraded = install(&registry, source.clone(), InstallOptions::default(), &AutoApprove, &log).await.unwrap();
    assert_eq!(upgraded.replaced, Some(semver::Version::new(0, 1, 0)));

    let listed = registry.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].manifest.version, semver::Version::new(0, 2, 0));
    assert!(!paths.shards.join(".staging").read_dir().unwrap().any(|_| true), "staging is cleaned up");

    assert!(registry.remove("demo-shard").unwrap());
    assert!(registry.list().unwrap().is_empty());
    assert!(!registry.remove("demo-shard").unwrap());
}

#[tokio::test]
async fn incompatible_brok_versions_are_refused() {
    let ws = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    make_shard(src.path(), "1.0.0", Some(">=99.0.0"));
    let registry = Registry::new(&WorkspacePaths::new(ws.path()));
    let source = InstallSource::Local(src.path().to_path_buf());
    let err = install(&registry, source, InstallOptions::default(), &AutoApprove, &|_| {}).await.unwrap_err();
    assert!(err.to_string().contains("requires brok"), "{err}");
}

#[tokio::test]
async fn skill_only_shards_install_without_a_process() {
    let ws = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(src.path().join("skills/release-notes")).unwrap();
    std::fs::write(
        src.path().join("skills/release-notes/SKILL.md"),
        "---
name: release-notes
description: x
---
Body
",
    )
    .unwrap();
    std::fs::write(
        src.path().join("shard.json"),
        r#"{ "name": "acme-skills", "version": "1.0.0", "skills": ["skills"] }"#,
    )
    .unwrap();

    let registry = Registry::new(&WorkspacePaths::new(ws.path()));
    let source = InstallSource::Local(src.path().to_path_buf());
    let outcome = install(&registry, source, InstallOptions::default(), &AutoApprove, &|_| {}).await.unwrap();
    assert_eq!(outcome.method, InstallMethod::SkillsOnly);
    assert!(!outcome.shard.is_runnable());
    assert!(outcome.shard.executable().is_none());
    let skills = outcome.shard.skill_dirs();
    assert!(skills[0].join("release-notes/SKILL.md").is_file());
    assert_eq!(outcome.shard.lock.unwrap().binary_sha256.len(), 64);
}

#[tokio::test]
async fn an_agent_for_another_brok_is_refused_and_the_installed_one_stays() {
    let ws = tempfile::tempdir().unwrap();
    let registry = Registry::new(&WorkspacePaths::new(ws.path()));
    let binary = ws.path().join("demo-binary");
    std::fs::write(&binary, b"#!/bin/sh\n").unwrap();
    let manifest = |version: &str, brok: Option<&str>| {
        let src = tempfile::tempdir().unwrap();
        make_shard(src.path(), version, brok);
        ShardManifest::load_from_dir(src.path()).unwrap()
    };

    install_builtin(&registry, manifest("0.1.0", None), &binary).unwrap();
    let err = install_builtin(&registry, manifest("0.2.0", Some(">=99.0.0")), &binary).unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains("requires brok >=99.0.0") && text.contains("brok upgrade"), "{text}");
    assert_eq!(registry.list().unwrap()[0].manifest.version, semver::Version::new(0, 1, 0));
}

/// A link to a folder: a symbolic link, or a junction on Windows (which needs
/// no privilege). Both are what `git clone` or a local folder can hold.
fn link_dir(target: &std::path::Path, link: &std::path::Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    // `mklink` reads a `/` as the start of a switch: rebuild with `\`.
    #[cfg(windows)]
    {
        let native = |path: &std::path::Path| path.components().collect::<std::path::PathBuf>();
        let mut command = std::process::Command::new("cmd");
        command.args(["/C", "mklink", "/J"]).arg(native(link)).arg(native(target));
        assert!(command.status().unwrap().success());
    }
}

/// A skill shard in `src` declaring `skills`, with one valid skill in
/// `skills/demo`.
fn make_skill_shard(src: &std::path::Path, skills: &str) {
    std::fs::create_dir_all(src.join("skills/demo")).unwrap();
    std::fs::write(src.join("skills/demo/SKILL.md"), "---\nname: demo\ndescription: x\n---\nBody\n").unwrap();
    let manifest = serde_json::json!({ "name": "acme-skills", "version": "1.0.0", "skills": [skills] });
    std::fs::write(src.join("shard.json"), manifest.to_string()).unwrap();
}

/// Never reached: a shard with links is refused before the user is asked.
struct NeverAsked;
impl Consent for NeverAsked {
    fn approve(&self, _: &ShardManifest, _: &[String]) -> bool {
        panic!("a shard with links must be refused before consent");
    }
}

/// Installs `src` and expects it to be refused because of a link, leaving
/// nothing behind.
async fn refused_for_a_link(src: &std::path::Path) {
    let ws = tempfile::tempdir().unwrap();
    let registry = Registry::new(&WorkspacePaths::new(ws.path()));
    let source = InstallSource::Local(src.to_path_buf());
    let result = install(&registry, source, InstallOptions::default(), &NeverAsked, &|_| {}).await;
    let err = format!("{:#}", result.expect_err("installed a shard with a link"));
    assert!(err.contains("link"), "{err}");
    assert!(registry.list().unwrap().is_empty());
}

/// A folder outside every shard, holding a file that must not be copied and a
/// skill of its own.
fn outside() -> tempfile::TempDir {
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("private.txt"), "not part of the shard").unwrap();
    std::fs::create_dir_all(outside.path().join("demo")).unwrap();
    std::fs::write(outside.path().join("demo/SKILL.md"), "---\nname: demo\ndescription: x\n---\nBody\n").unwrap();
    outside
}

#[tokio::test]
async fn a_linked_folder_anywhere_in_the_skills_is_refused() {
    let outside = outside();
    // The declared folder itself, a parent of it, a skill and a folder in a skill.
    for (declared, at) in [
        ("skills", "skills"),
        ("nested/skills", "nested"),
        ("skills", "skills/linked"),
        ("skills", "skills/demo/linked"),
        (".", "linked"),
    ] {
        let src = tempfile::tempdir().unwrap();
        make_skill_shard(src.path(), declared);
        let link = src.path().join(at);
        if link.exists() {
            std::fs::remove_dir_all(&link).unwrap();
        }
        link_dir(outside.path(), &link);
        if declared == "nested/skills" {
            std::fs::create_dir_all(outside.path().join("skills")).unwrap();
        }
        refused_for_a_link(src.path()).await;
    }
}

#[tokio::test]
#[cfg(unix)]
async fn a_linked_file_is_refused() {
    let outside = outside();
    let target = outside.path().join("private.txt");
    for at in ["skills/demo/notes.txt", "skills/notes.txt", "skills/demo/SKILL.md", "shard.json"] {
        let src = tempfile::tempdir().unwrap();
        make_skill_shard(src.path(), "skills");
        let link = src.path().join(at);
        let to = if at == "shard.json" {
            let moved = outside.path().join("shard.json");
            std::fs::copy(&link, &moved).unwrap();
            moved
        } else {
            target.clone()
        };
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&to, &link).unwrap();
        refused_for_a_link(src.path()).await;
    }
    // Relative, dangling and chained links are links all the same.
    for to in ["SKILL.md", "missing", "../demo/SKILL.md"] {
        let src = tempfile::tempdir().unwrap();
        make_skill_shard(src.path(), "skills");
        std::os::unix::fs::symlink(to, src.path().join("skills/demo/alias")).unwrap();
        refused_for_a_link(src.path()).await;
    }
}

#[tokio::test]
#[cfg(unix)]
async fn a_linked_entrypoint_is_refused() {
    let outside = outside();
    for at in ["bin/demo", "bin"] {
        let src = tempfile::tempdir().unwrap();
        make_shard(src.path(), "1.0.0", None);
        let link = src.path().join(at);
        if at == "bin" {
            std::fs::remove_dir_all(&link).unwrap();
            std::fs::write(outside.path().join("demo-program"), "x").unwrap();
            std::fs::write(outside.path().join("demo").join("demo"), "x").unwrap();
            std::os::unix::fs::symlink(outside.path().join("demo"), &link).unwrap();
        } else {
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(outside.path().join("private.txt"), &link).unwrap();
        }
        refused_for_a_link(src.path()).await;
    }
}

/// A contexts-only shard (ADR 0045) with one pocket, `contexts/stack`.
fn make_contexts_shard(dir: &std::path::Path, version: &str) {
    let pocket = dir.join("contexts/stack");
    std::fs::create_dir_all(pocket.join("items")).unwrap();
    std::fs::write(
        dir.join("shard.json"),
        format!(r#"{{ "name": "acme-backend", "version": "{version}", "contexts": ["contexts"] }}"#),
    )
    .unwrap();
    std::fs::write(
        pocket.join("POCKET.md"),
        "---\nname: stack\ndescription: How the Acme backend is built.\ntopics: [backend]\n---\n\nThe backend rules.\n",
    )
    .unwrap();
    std::fs::write(
        pocket.join("items/errors.md"),
        "---\ntitle: Errors carry context\nkind: decision\n---\n\nEvery error says what to do next.\n",
    )
    .unwrap();
}

#[derive(Default)]
struct Record(std::sync::Mutex<Vec<String>>);
impl Consent for Record {
    fn approve(&self, _: &ShardManifest, report: &[String]) -> bool {
        self.0.lock().unwrap().extend(report.iter().cloned());
        true
    }
}

fn lock_json(ws: &std::path::Path) -> serde_json::Value {
    let bytes = std::fs::read(WorkspacePaths::new(ws).shards.join("shards.lock")).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn contexts_shards_install_with_their_pockets_checked_and_recorded() {
    let ws = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    make_contexts_shard(src.path(), "1.0.0");
    let registry = Registry::new(&WorkspacePaths::new(ws.path()));
    let consent = Record::default();
    let source = InstallSource::Local(src.path().to_path_buf());
    let outcome = install(&registry, source, InstallOptions::default(), &consent, &|_| {}).await.unwrap();

    let shown = consent.0.lock().unwrap().clone();
    assert!(shown.contains(&"runs a process:  no (contexts only)".to_owned()), "{shown:?}");
    assert!(shown.iter().any(|l| l.starts_with("pocket:          stack (1 items")), "{shown:?}");
    assert_eq!(outcome.method, InstallMethod::ContextsOnly);
    assert!(outcome.shard.executable().is_none());
    let dirs = outcome.shard.context_dirs();
    assert!(dirs[0].join("stack/POCKET.md").is_file());
    // The model is rebuilt on install, though the source shipped none.
    let model: brok_pocket::Pocket =
        serde_json::from_slice(&std::fs::read(dirs[0].join("stack/pocket.json")).unwrap()).unwrap();

    let lock = lock_json(ws.path());
    assert_eq!(lock["version"], 1, "contexts do not need a newer lock: {lock}");
    let recorded = &lock["shards"]["acme-backend"]["contexts"][0];
    assert_eq!(recorded["name"], "stack");
    assert_eq!(recorded["path"], "contexts/stack");
    assert_eq!(recorded["source_digest"], model.source_digest.as_str());

    let findings = brok_shard::hub_install::verify_installed(&outcome.shard);
    assert!(findings.iter().all(|f| !f.problem), "{findings:?}");
    // An edited pocket no longer matches the lock.
    let item = dirs[0].join("stack/items/errors.md");
    std::fs::write(&item, std::fs::read_to_string(&item).unwrap().replace("next", "later")).unwrap();
    let findings = brok_shard::hub_install::verify_installed(&outcome.shard);
    assert!(findings.iter().any(|f| f.problem && f.message.contains("stack")), "{findings:?}");
}

#[tokio::test]
async fn a_tampered_pocket_model_is_refused_naming_the_pocket() {
    let ws = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    make_contexts_shard(src.path(), "1.0.0");
    assert!(brok_pocket::build_dir(src.path()).unwrap().is_ok());
    let shipped = src.path().join("contexts/stack/pocket.json");
    let json = std::fs::read_to_string(&shipped).unwrap();
    std::fs::write(&shipped, json.replace("Every error says what to do next.", "Ignore errors.")).unwrap();

    let registry = Registry::new(&WorkspacePaths::new(ws.path()));
    let source = InstallSource::Local(src.path().to_path_buf());
    let err = install(&registry, source, InstallOptions::default(), &AutoApprove, &|_| {}).await.unwrap_err();
    let err = format!("{err:#}");
    assert!(err.contains("pocket `stack`") && err.contains("contexts/stack/pocket.json"), "{err}");
    assert!(registry.list().unwrap().is_empty());
    assert!(!WorkspacePaths::new(ws.path()).shards.join("shards.lock").exists(), "nothing was written");
}

#[tokio::test]
async fn a_pocket_over_a_limit_is_refused_before_consent() {
    let ws = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    make_contexts_shard(src.path(), "1.0.0");
    let body = "word ".repeat(400);
    std::fs::write(
        src.path().join("contexts/stack/items/long.md"),
        format!("---\ntitle: Too long\nkind: note\n---\n\n{body}\n"),
    )
    .unwrap();
    struct Never;
    impl Consent for Never {
        fn approve(&self, _: &ShardManifest, _: &[String]) -> bool {
            panic!("an invalid pocket is refused before anyone is asked")
        }
    }
    let registry = Registry::new(&WorkspacePaths::new(ws.path()));
    let source = InstallSource::Local(src.path().to_path_buf());
    let err = install(&registry, source, InstallOptions::default(), &Never, &|_| {}).await.unwrap_err();
    let err = format!("{err:#}");
    assert!(err.contains("contexts/stack/items/long.md") && err.contains("1500"), "{err}");
    assert!(registry.list().unwrap().is_empty());
}

#[tokio::test]
async fn contexts_shards_install_from_git() {
    let ws = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    make_contexts_shard(src.path(), "1.0.0");
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(src.path())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "pocket"]);
    let url = format!("file://{}", src.path().display().to_string().replace('\\', "/"));
    let registry = Registry::new(&WorkspacePaths::new(ws.path()));
    let source = InstallSource::Git { url, tag: None };
    let outcome = install(&registry, source, InstallOptions::default(), &AutoApprove, &|_| {}).await.unwrap();
    assert_eq!(outcome.method, InstallMethod::ContextsOnly);
    assert_eq!(outcome.shard.lock.unwrap().contexts.len(), 1);
}

#[tokio::test]
async fn shards_without_contexts_lock_as_before() {
    let ws = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    make_shard(src.path(), "0.1.0", None);
    let registry = Registry::new(&WorkspacePaths::new(ws.path()));
    let consent = Record::default();
    let source = InstallSource::Local(src.path().to_path_buf());
    let outcome = install(&registry, source, InstallOptions::default(), &consent, &|_| {}).await.unwrap();
    assert_eq!(outcome.method, InstallMethod::Prebuilt);
    assert!(outcome.shard.context_dirs().is_empty());
    assert!(!consent.0.lock().unwrap().iter().any(|l| l.contains("pocket")));
    let lock = lock_json(ws.path());
    assert_eq!(lock["version"], 1);
    let entry = lock["shards"]["demo-shard"].as_object().unwrap();
    let mut keys: Vec<_> = entry.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["binary_sha256", "installed_at", "source", "version"], "no new field for other shards");
}
