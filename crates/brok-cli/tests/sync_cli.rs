//! `brok sync` on the command line: configuration and credential errors, the shape of the
//! JSON failure, exit codes, and that no secret is written to `brok.yml` or printed. The engine
//! itself is tested against an object store in `brok-sync`.

use std::path::Path;
use std::process::{Command, Output};

const SECRET: &str = "wJalrXUtnFEMI-notarealsecretkey-0000";

fn brok(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_brok"));
    command
        .current_dir(dir)
        .env("BROK_MODELS_DIR", dir.join(".models"))
        .env("BROK_CONFIG_DIR", dir.join(".config"))
        .env("NO_COLOR", "1")
        .env_remove("AWS_ACCESS_KEY_ID")
        .env_remove("AWS_SECRET_ACCESS_KEY");
    // `.cargo/config.toml` points the Brokspace home into `target/`.
    if std::env::var_os("BROKSPACE_HOME").is_none() {
        command.env("BROKSPACE_HOME", dir.join(".home"));
    }
    command
}

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let output = brok(dir.path())
        .args(["init", "--yes", "--no-agent", "--skip-model", "--no-llm", "--no-integrations", "--no-index"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    dir
}

fn text(output: &Output) -> (String, String) {
    (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned())
}

#[test]
fn without_a_target_every_subcommand_says_how_to_set_one_up_and_fails() {
    let dir = workspace();
    for args in [vec!["status"], vec!["plan"], vec!["push"], vec!["pull"], vec!["history"], vec!["restore", "1"]] {
        let output = brok(dir.path()).arg("sync").args(&args).output().unwrap();
        let (_, err) = text(&output);
        assert!(!output.status.success(), "{args:?}");
        assert!(err.contains("brok setup sync"), "{args:?}: {err}");
    }
}

#[test]
fn credentials_come_from_the_environment_and_are_never_written_or_printed() {
    let dir = workspace();
    let setup = brok(dir.path())
        .args(["setup", "sync", "--backend", "minio", "--bucket", "team", "--endpoint", "http://127.0.0.1:1"])
        .args(["--workspace-name", "team-index"])
        .env("AWS_SECRET_ACCESS_KEY", SECRET)
        .output()
        .unwrap();
    let (out, err) = text(&setup);
    assert!(setup.status.success(), "{err}");
    assert!(!out.contains(SECRET) && !err.contains(SECRET));
    let config = std::fs::read_to_string(dir.path().join(".brokspace/brok.yml")).unwrap();
    assert!(
        config.contains("workspace: team-index") && config.contains("access_key_env: AWS_ACCESS_KEY_ID"),
        "{config}"
    );
    assert!(!config.contains(SECRET));

    // No credentials: the error names the variable, in text and in JSON, and the exit status is not 0.
    let output = brok(dir.path()).args(["sync", "status"]).output().unwrap();
    let (_, err) = text(&output);
    assert!(!output.status.success());
    assert!(err.contains("AWS_ACCESS_KEY_ID") && err.contains("never stores credentials"), "{err}");

    let output =
        brok(dir.path()).args(["sync", "status", "--json"]).env("AWS_ACCESS_KEY_ID", "AKIAEXAMPLE").output().unwrap();
    let (out, _) = text(&output);
    assert!(!output.status.success());
    let body: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["kind"], "credentials", "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("AWS_SECRET_ACCESS_KEY"), "{body}");

    // A storage that cannot be reached is a failure with the cause, and the key stays secret.
    let output = brok(dir.path())
        .args(["sync", "status", "--json"])
        .env("AWS_ACCESS_KEY_ID", "AKIAEXAMPLE")
        .env("AWS_SECRET_ACCESS_KEY", SECRET)
        .output()
        .unwrap();
    let (out, err) = text(&output);
    assert!(!output.status.success());
    assert!(!out.contains(SECRET) && !err.contains(SECRET), "{out}{err}");
    let body: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(body["error"]["kind"], "remote", "{body}");
}

#[test]
fn a_credential_pasted_into_brok_yml_is_refused_without_being_echoed() {
    let dir = workspace();
    let path = dir.path().join(".brokspace/brok.yml");
    let config = std::fs::read_to_string(&path).unwrap().replace(
        "sync:\n  backend: none\n",
        &format!("sync:\n  backend: s3\n  remote:\n    bucket: team\n    secret_key_env: \"{SECRET}\"\n"),
    );
    assert!(config.contains(SECRET));
    std::fs::write(&path, config).unwrap();
    let output = brok(dir.path()).args(["sync", "status"]).output().unwrap();
    let (out, err) = text(&output);
    assert!(!output.status.success());
    assert!(err.contains("NAME of an environment variable"), "{err}");
    assert!(!out.contains(SECRET) && !err.contains(SECRET), "{out}{err}");
}

#[test]
fn git_lfs_is_not_a_sync_target() {
    let dir = workspace();
    let path = dir.path().join(".brokspace/brok.yml");
    let config =
        std::fs::read_to_string(&path).unwrap().replace("sync:\n  backend: none\n", "sync:\n  backend: git-lfs\n");
    assert!(config.contains("git-lfs"));
    std::fs::write(&path, config).unwrap();
    let output = brok(dir.path()).args(["sync", "push"]).output().unwrap();
    let (_, err) = text(&output);
    assert!(!output.status.success());
    assert!(err.contains("git-lfs"), "{err}");
}
