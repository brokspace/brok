//! How a shard is started: the program itself, or a runtime that runs it.
//!
//! A shard whose `shard.json` has no `runtime` list is a program: brok starts
//! the `entrypoint` (with `.exe` added on Windows when it has no extension) as
//! it always did. With `"runtime": ["python3"]`, `["node"]` or
//! `["java", "-jar"]`, brok starts that command with the entrypoint, as the
//! path of the installed file, after it and the manifest's `args` after that.
//! It is the same on every system, which is the point: Windows does not read a
//! `#!` line, so a script cannot be started on its own there.
//!
//! The first entry of the list is a bare program name, looked up on the `PATH`
//! the shard is given (relative directories of it are skipped, so a file in the
//! workspace cannot stand in for the runtime). There is never a shell. On
//! Windows only `.exe` programs are found: `node`, `python`, `java`, `deno` and
//! `bun` are, the `.cmd` and `.bat` shims of npm (`npx`, `tsx`) are not.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use anyhow::Result;
use brok_sdk::ShardManifest;

/// The file brok starts, or hands to the runtime: `entrypoint` in `dir`. For a
/// program on Windows it ends in `.exe` when it has no extension; a file a
/// runtime reads is exactly the file the manifest names.
pub fn entrypoint_path(manifest: &ShardManifest, runtime: &[String], dir: &Path) -> Option<PathBuf> {
    if runtime.is_empty() { manifest.entrypoint_path(dir) } else { Some(dir.join(manifest.entrypoint.as_deref()?)) }
}

/// `path` with `.exe` added when it names a program that Windows would not run
/// without one. A file a runtime reads is left alone.
pub(crate) fn with_exe_suffix(path: PathBuf, runtime: &[String]) -> PathBuf {
    if cfg!(windows) && runtime.is_empty() && path.extension().is_none() { path.with_extension("exe") } else { path }
}

/// What to start for a shard: the program and its arguments, for
/// [`std::process::Command`] and no shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// The program: the entrypoint, or the runtime found on `PATH`.
    pub program: PathBuf,
    /// Its arguments: the rest of the runtime, the entrypoint (with a
    /// runtime), then the `args` of the manifest.
    pub args: Vec<OsString>,
}

/// How to start the shard in `dir`. A runtime is looked up on `path`, the
/// `PATH` of the shard's environment; failing to find it is an error that says
/// what to install. `None` for a shard that only ships skills.
pub fn launch(
    manifest: &ShardManifest,
    runtime: &[String],
    dir: &Path,
    path: Option<&OsStr>,
) -> Result<Option<Launch>> {
    launch_on(manifest, runtime, dir, path, cfg!(windows))
}

/// [`launch`] for the given kind of system, so that both can be tested anywhere.
fn launch_on(
    manifest: &ShardManifest,
    runtime: &[String],
    dir: &Path,
    path: Option<&OsStr>,
    windows: bool,
) -> Result<Option<Launch>> {
    let Some(entrypoint) = entrypoint_path(manifest, runtime, dir) else { return Ok(None) };
    let args = manifest.args.iter().map(OsString::from);
    let Some((first, rest)) = runtime.split_first() else {
        return Ok(Some(Launch { program: entrypoint, args: args.collect() }));
    };
    let name = start_name(first, windows);
    let Some(program) = find_on_path(name, path, windows) else { return Err(not_found(first, name)) };
    let args = rest.iter().map(OsString::from).chain([entrypoint.into_os_string()]).chain(args).collect();
    Ok(Some(Launch { program, args }))
}

/// The program that is looked up for the runtime `name`. On Windows `python3`
/// is `python`: the installers there (python.org, winget, conda) provide
/// `python.exe` and `py.exe` but no `python3.exe`, and the `python3.exe` that
/// Windows puts on `PATH` is a stub that opens the Microsoft Store. So one
/// manifest can say `python3`, which is what Linux and macOS have.
pub fn start_name(name: &str, windows: bool) -> &str {
    if windows && name == "python3" { "python" } else { name }
}

fn not_found(wanted: &str, looked_up: &str) -> anyhow::Error {
    let also = if wanted == looked_up { String::new() } else { format!(" (`{wanted}` is `{looked_up}` on Windows)") };
    anyhow::anyhow!(
        "the runtime `{looked_up}`{also} named by `runtime` in shard.json is not on PATH: install it, open a new \
         terminal so that PATH is read again, and run `brok restart`"
    )
}

/// Finds the program `name` on `path`, as a file brok can run. On Windows
/// that is `name.exe` (or `name` when it ends in `.exe`), never a script or a
/// shim. Directories of `path` that are not absolute are skipped.
pub fn find_on_path(name: &str, path: Option<&OsStr>, windows: bool) -> Option<PathBuf> {
    let is_exe = name.len() > 4 && name.to_ascii_lowercase().ends_with(".exe");
    let file = if windows && !is_exe { format!("{name}.exe") } else { name.to_owned() };
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&file))
        .find(|candidate| runnable(candidate))
}

#[cfg(unix)]
fn runnable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn runnable(path: &Path) -> bool {
    path.is_file()
}

/// The line of the approval text that says what runs the shard, or `None`
/// for a program. It names every entry, so that a change of runtime is
/// something the user reads.
pub fn runs_with(runtime: &[String]) -> Option<String> {
    (!runtime.is_empty()).then(|| format!("runs with:       {} <entrypoint> (no shell)", runtime.join(" ")))
}

/// The capability report with what runs the shard: what the user reads before
/// approving. A runtime that is not on this machine's `PATH` is a warning, so
/// the user hears it now and not from a shard that does not start.
pub fn capability_report(manifest: &ShardManifest, runtime: &[String]) -> Vec<String> {
    let mut report = manifest.capability_report();
    report.extend(runs_with(runtime));
    if let Some(first) = runtime.first() {
        let name = start_name(first, cfg!(windows));
        if find_on_path(name, std::env::var_os("PATH").as_deref(), cfg!(windows)).is_none() {
            report.push(format!("warning: `{name}` is not on PATH here: the shard cannot start until it is installed"));
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(args: &[&str]) -> ShardManifest {
        let json = serde_json::json!({
            "name": "demo-shard", "version": "0.1.0", "entrypoint": "bin/demo", "args": args
        });
        ShardManifest::from_json(&json.to_string()).unwrap()
    }

    fn runtime(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| (*entry).to_owned()).collect()
    }

    /// A file a system would run: executable on Unix.
    fn program(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    /// A folder holding the runtimes a Linux and a Windows machine would have,
    /// and the shims that Windows cannot start by name.
    fn runtimes() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        for name in ["python3", "node", "java", "python.exe", "node.exe", "java.exe", "tsx.cmd", "npx.cmd", "npx"] {
            program(&path, name);
        }
        (dir, path)
    }

    #[test]
    fn a_shard_without_a_runtime_is_started_as_before() {
        let manifest = manifest(&["--fast"]);
        let dir = Path::new("shards").join("demo");
        let started = launch(&manifest, &[], &dir, None).unwrap().unwrap();
        let expected = if cfg!(windows) { "bin/demo.exe" } else { "bin/demo" };
        assert_eq!(started.program, dir.join(expected));
        assert_eq!(started.args, ["--fast"]);
        assert_eq!(entrypoint_path(&manifest, &[], &dir), Some(dir.join(expected)));
    }

    #[test]
    fn a_runtime_gets_the_entrypoint_as_written_on_every_system() {
        let (_runtimes, path) = runtimes();
        let manifest = manifest(&["--fast", "x"]);
        let dir = Path::new("shards").join("demo");
        let paths = std::env::join_paths([&path]).unwrap();
        for windows in [false, true] {
            let started =
                launch_on(&manifest, &runtime(&["java", "-jar"]), &dir, Some(&paths), windows).unwrap().unwrap();
            let java = path.join(if windows { "java.exe" } else { "java" });
            assert_eq!(started.program, java);
            // The runtime's own arguments, the file, then the manifest's `args`.
            let entrypoint = dir.join("bin/demo").into_os_string();
            assert_eq!(started.args, [OsString::from("-jar"), entrypoint, "--fast".into(), "x".into()]);
        }
        // Whatever the system, no `.exe` is added to a file the runtime reads.
        let listed = runtime(&["node"]);
        assert_eq!(entrypoint_path(&manifest, &listed, &dir), Some(dir.join("bin/demo")));
        assert_eq!(with_exe_suffix(PathBuf::from("dist/shard"), &listed), PathBuf::from("dist/shard"));
        let native = with_exe_suffix(PathBuf::from("dist/shard"), &[]);
        assert_eq!(native, PathBuf::from(if cfg!(windows) { "dist/shard.exe" } else { "dist/shard" }));
        assert_eq!(with_exe_suffix(PathBuf::from("dist/shard.pyz"), &[]), PathBuf::from("dist/shard.pyz"));
    }

    #[test]
    fn python3_is_python_on_windows_only() {
        assert_eq!(start_name("python3", true), "python");
        assert_eq!(start_name("python3", false), "python3");
        assert_eq!(start_name("python", true), "python");
        assert_eq!(start_name("python3.12", true), "python3.12");
        assert_eq!(start_name("node", true), "node");

        let (_runtimes, path) = runtimes();
        let manifest = manifest(&[]);
        let paths = std::env::join_paths([&path]).unwrap();
        let python = |windows| {
            launch_on(&manifest, &runtime(&["python3"]), Path::new("d"), Some(&paths), windows)
                .unwrap()
                .unwrap()
                .program
        };
        assert_eq!(python(false), path.join("python3"));
        assert_eq!(python(true), path.join("python.exe"));
    }

    #[test]
    fn only_programs_are_found_on_windows_not_shims() {
        let (_runtimes, path) = runtimes();
        let paths = std::env::join_paths([&path]).unwrap();
        let find = |name, windows| find_on_path(name, Some(&paths), windows);
        assert_eq!(find("node", true), Some(path.join("node.exe")));
        assert_eq!(find("node.exe", true), Some(path.join("node.exe")));
        assert_eq!(find("node", false), Some(path.join("node")));
        // `npx.cmd` and `tsx.cmd` exist, and a file called `npx` too, which Windows does not run.
        for shim in ["tsx", "npx", "tsx.cmd"] {
            assert_eq!(find(shim, true), None, "{shim}");
        }
        assert_eq!(find("tsx", false), None);
        assert_eq!(find("absent", false), None);
        assert_eq!(find_on_path("node", None, false), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_run_is_not_a_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        std::fs::write(path.join("python3"), b"").unwrap();
        std::fs::create_dir(path.join("node")).unwrap();
        let paths = std::env::join_paths([&path]).unwrap();
        assert_eq!(find_on_path("python3", Some(&paths), false), None, "not executable");
        assert_eq!(find_on_path("node", Some(&paths), false), None, "a folder");
    }

    #[test]
    fn a_relative_directory_of_path_never_supplies_the_runtime() {
        // A shard's own folder, or the workspace, must not stand in for `node`.
        let here = tempfile::tempdir_in(".").unwrap();
        program(here.path(), if cfg!(windows) { "fakert.exe" } else { "fakert" });
        let relative = here.path().file_name().unwrap().to_owned();
        let paths = std::env::join_paths([Path::new(""), Path::new("."), Path::new(&relative)]).unwrap();
        assert_eq!(find_on_path("fakert", Some(&paths), cfg!(windows)), None);
        let absolute = std::env::join_paths([here.path().canonicalize().unwrap()]).unwrap();
        assert!(find_on_path("fakert", Some(&absolute), cfg!(windows)).is_some());
    }

    #[test]
    fn a_missing_runtime_says_what_to_do() {
        let manifest = manifest(&[]);
        let err = launch_on(&manifest, &runtime(&["python3"]), Path::new("d"), Some(OsStr::new("")), true)
            .unwrap_err()
            .to_string();
        assert!(err.contains("`python`") && err.contains("`python3` is `python` on Windows"), "{err}");
        assert!(err.contains("not on PATH") && err.contains("brok restart"), "{err}");
        let err = launch_on(&manifest, &runtime(&["node"]), Path::new("d"), None, false).unwrap_err().to_string();
        assert!(err.contains("`node`") && !err.contains("on Windows"), "{err}");
    }

    #[test]
    fn a_shard_with_only_skills_has_nothing_to_start() {
        let skills =
            ShardManifest::from_json(r#"{"name":"acme-skills","version":"1.0.0","skills":["skills"]}"#).unwrap();
        assert_eq!(launch(&skills, &[], Path::new("d"), None).unwrap(), None);
        assert_eq!(entrypoint_path(&skills, &[], Path::new("d")), None);
    }

    #[test]
    fn the_approval_text_names_the_runtime() {
        let manifest = manifest(&[]);
        assert_eq!(runs_with(&[]), None);
        let line = runs_with(&runtime(&["java", "-jar"])).unwrap();
        assert_eq!(line, "runs with:       java -jar <entrypoint> (no shell)");
        let missing = capability_report(&manifest, &runtime(&["brok-no-such-runtime-4f2a", "-x"]));
        assert!(missing.contains(&"runs with:       brok-no-such-runtime-4f2a -x <entrypoint> (no shell)".to_owned()));
        assert!(
            missing.iter().any(|l| l.starts_with("warning:") && l.contains("brok-no-such-runtime-4f2a")),
            "{missing:?}"
        );
        assert_eq!(capability_report(&manifest, &[]), manifest.capability_report());
    }
}
