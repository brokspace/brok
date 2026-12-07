//! What `brok verify` limits and what it only says it cannot (ADR 0025), one
//! test per claim, against the real binary. WebAssembly modules are written
//! here as text, so no WebAssembly toolchain is needed.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

/// A workspace, a folder outside everything brok grants, and a cache folder,
/// each in a temporary folder of its own.
struct Setup {
    workspace: tempfile::TempDir,
    outside: tempfile::TempDir,
    cache: tempfile::TempDir,
    config: tempfile::TempDir,
}

impl Setup {
    fn new() -> Self {
        let dir = || tempfile::tempdir().unwrap();
        let setup = Self { workspace: dir(), outside: dir(), cache: dir(), config: dir() };
        std::fs::create_dir_all(setup.root().join(".brokspace")).unwrap();
        std::fs::write(setup.outside().join("secret"), "outside secret").unwrap();
        setup
    }

    fn root(&self) -> &Path {
        self.workspace.path()
    }

    fn outside(&self) -> &Path {
        self.outside.path()
    }

    /// `brok.yml` with a `default` profile of `steps` (name, command, args),
    /// and `confine` as written under the profile.
    fn profile(&self, confine: &str, steps: &[(&str, &str, &[&str])]) {
        let steps: Vec<Value> = steps
            .iter()
            .map(|(name, command, args)| json!({"name": name, "command": command, "args": args, "timeout_secs": 60}))
            .collect();
        // JSON is YAML: no quoting to get wrong.
        let yaml = format!(
            "version: 1\nvalidation:\n  profiles:\n    default:\n      steps: {}\n{confine}",
            Value::from(steps)
        );
        std::fs::write(self.root().join(".brokspace/brok.yml"), yaml).unwrap();
    }

    fn brok(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_brok"))
            .args(args)
            .current_dir(self.root())
            .env("BROK_CONFIG_DIR", self.config.path())
            .env("BROKSPACE_HOME", self.config.path().join("home"))
            .env("XDG_CACHE_HOME", self.cache.path())
            .env("MY_API_KEY", "abcdefghijklmnop1234")
            .env("NO_COLOR", "1")
            .output()
            .expect("brok runs")
    }

    /// `brok verify --yes --json`: the exit code and the document.
    fn verify(&self, extra: &[&str]) -> (i32, Value) {
        let output = self.brok(&[&["verify", "--yes", "--json"], extra].concat());
        let report = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&output.stderr)));
        (output.status.code().unwrap(), report)
    }
}

/// A YAML list item for `confine.write`.
fn folder(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// A script for the platform's shell, as a step's command and arguments.
fn script(setup: &Setup, body: &str) -> (&'static str, Vec<&'static str>) {
    if cfg!(windows) {
        std::fs::write(setup.root().join("step.cmd"), format!("@echo off\r\n{body}\r\n")).unwrap();
        ("./step.cmd", Vec::new())
    } else {
        std::fs::write(setup.root().join("step.sh"), body).unwrap();
        ("sh", vec!["step.sh"])
    }
}

/// Whether native commands can be limited here. A GitHub Linux runner can, so
/// the enforcement tests must not pass there by finding that it cannot.
fn landlock(report: &Value) -> bool {
    let enforced = report["steps"][0]["confinement"]["write"] == "enforced";
    if !cfg!(target_os = "linux") {
        assert!(!enforced, "only Linux limits native commands: {report}");
    } else if std::env::var_os("GITHUB_ACTIONS").is_some() {
        assert!(enforced, "a GitHub Linux runner has Landlock: {report}");
    }
    enforced
}

const UNSUPPORTED: &str =
    r#"{"mechanism": null, "write": "unsupported", "read": "not_enforced", "network": "not_enforced"}"#;

#[test]
fn native_commands_are_not_limited_unless_asked() {
    let setup = Setup::new();
    let target = setup.outside().join("written");
    let (command, args) = script(&setup, &format!("echo x> \"{}\"", target.display()));
    setup.profile("", &[("write", command, &args)]);

    let (code, report) = setup.verify(&[]);
    assert_eq!((code, report["steps"][0]["status"].as_str()), (0, Some("passed")), "{report}");
    assert!(report["steps"][0].get("confinement").is_none(), "{report}");
    assert!(target.exists());
}

/// Where the limit cannot be applied the command runs and the report says
/// `unsupported`; `--require-confinement` does not run it.
#[test]
fn a_limit_that_cannot_be_applied_is_said_and_can_be_required() {
    let setup = Setup::new();
    let target = setup.outside().join("written");
    let (command, args) = script(&setup, &format!("echo x> \"{}\"", target.display()));
    setup.profile("", &[("write", command, &args)]);
    let (code, report) = setup.verify(&["--confine"]);
    if landlock(&report) {
        assert_eq!(code, 1, "the write outside is denied: {report}");
        assert!(!target.exists());
        return;
    }
    assert_eq!((code, report["steps"][0]["status"].as_str()), (0, Some("passed")), "{report}");
    assert_eq!(report["steps"][0]["confinement"], serde_json::from_str::<Value>(UNSUPPORTED).unwrap());
    assert!(target.exists(), "it ran, with the user's permissions");
    let shown = setup.brok(&["verify", "--yes", "--confine"]);
    assert!(String::from_utf8_lossy(&shown.stderr).contains("write limit unsupported here"), "{shown:?}");
    assert!(String::from_utf8_lossy(&shown.stdout).contains("[write limit unsupported]"), "{shown:?}");

    std::fs::remove_file(&target).unwrap();
    let (code, report) = setup.verify(&["--require-confinement"]);
    assert_eq!((code, report["result"].as_str()), (3, Some("incomplete")), "{report}");
    assert_eq!(report["steps"][0]["status"], "not_run");
    assert_eq!(report["steps"][0]["confinement"]["write"], "unsupported");
    assert!(report["steps"][0]["output"].as_str().unwrap().contains("--require-confinement"), "{report}");
    assert!(!target.exists());
}

/// Every way of writing outside the allowed folders fails, for the command
/// and what it starts, and the allowed folders work.
#[cfg(target_os = "linux")]
#[test]
fn landlock_limits_what_native_commands_write() {
    let setup = Setup::new();
    let extra = tempfile::tempdir().unwrap();
    let outside = setup.outside().display();
    std::fs::write(setup.outside().join("existing"), "keep").unwrap();
    let body = format!(
        r#"attempt() {{ if (eval "$2") >/dev/null 2>&1; then echo "$1=ok"; else echo "$1=denied"; fi; }}
echo inside > mine
attempt workspace 'echo x > in-workspace'
attempt temp 'echo x > "$TMPDIR/file"'
attempt dev 'echo x > /dev/null'
attempt cache 'echo x > "$XDG_CACHE_HOME/file"'
attempt extra 'echo x > {extra}/file'
attempt create 'echo x > {outside}/new'
attempt child 'sh -c "sh -c \"echo x > {outside}/child\""'
attempt overwrite 'echo x > {outside}/existing'
attempt truncate 'truncate -s 0 {outside}/existing'
attempt remove 'rm -f {outside}/existing'
attempt mkdir 'mkdir {outside}/folder'
attempt move_out 'mv mine {outside}/moved'
attempt link 'ln -s /etc/hostname {outside}/symlink'
attempt through_link 'ln -s {outside} way-out && echo x > way-out/through'
attempt read 'cat {outside}/secret'
echo "tmpdir=$TMPDIR"
"#,
        extra = extra.path().display(),
    );
    std::fs::write(setup.root().join("step.sh"), body).unwrap();
    let confine = format!("      confine:\n        write: ['{}']\n", folder(extra.path()));
    setup.profile(&confine, &[("writes", "sh", &["step.sh"])]);

    // The profile asks: no flag is needed.
    let (code, report) = setup.verify(&[]);
    if !landlock(&report) {
        return;
    }
    assert_eq!(code, 0, "{report}");
    assert_eq!(
        report["steps"][0]["confinement"],
        json!({"mechanism": "landlock", "write": "enforced", "read": "not_enforced", "network": "not_enforced"})
    );
    let said = report["steps"][0]["output"].as_str().unwrap();
    for allowed in ["workspace", "temp", "dev", "cache", "extra", "read"] {
        assert!(said.contains(&format!("{allowed}=ok")), "{allowed}: {said}");
    }
    for denied in ["create", "child", "overwrite", "truncate", "remove", "mkdir", "move_out", "link", "through_link"] {
        assert!(said.contains(&format!("{denied}=denied")), "{denied}: {said}");
    }
    assert_eq!(std::fs::read_to_string(setup.outside().join("existing")).unwrap(), "keep");
    let left: Vec<_> = std::fs::read_dir(setup.outside()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(left.len(), 2, "{left:?}");
    // The temporary folder goes with the run.
    let temp = said.lines().find_map(|line| line.strip_prefix("tmpdir=")).unwrap();
    assert!(temp.contains("brok-verify-") && !Path::new(temp).exists(), "{temp}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_confined_program_that_is_missing_is_unavailable() {
    let setup = Setup::new();
    setup.profile("      confine: {}\n", &[("absent", "brok-no-such-program", &[])]);
    let (code, report) = setup.verify(&[]);
    assert_eq!((code, report["steps"][0]["status"].as_str()), (3, Some("unavailable")), "{report}");
    assert!(report["steps"][0]["output"].as_str().unwrap().contains("brok-no-such-program"), "{report}");
}

#[test]
fn the_step_helper_is_not_a_command_of_its_own() {
    let setup = Setup::new();
    let report = setup.outside().join("report");
    let output = setup.brok(&["__step", &folder(&report), "landlock", "0", "echo", "x"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty() && !report.exists());
}

/// Confinement is part of what is approved, and listing says what it gives.
#[test]
fn the_listing_says_what_may_be_written() {
    let setup = Setup::new();
    let extra = tempfile::tempdir().unwrap();
    let confine = format!(
        "      confine:\n        write: ['{}', '{}', '{}']\n",
        folder(extra.path()),
        folder(&extra.path().join("missing")),
        // In the workspace as brok sees it, links resolved.
        folder(&std::fs::canonicalize(setup.root()).unwrap().join("sub")).replace("//?/", ""),
    );
    setup.profile(&confine, &[("build", "make", &[]), ("check", "tools/check.wasm", &[])]);
    let output = setup.brok(&["verify", "--list"]);
    let shown = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{shown}");
    if cfg!(feature = "wasm") {
        for part in ["WebAssembly modules run in a sandbox", "/brok-tmp", "/brok-cache", "/brok-write/0", "no network"]
        {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        assert!(shown.contains("not added") && shown.contains("not an existing folder"), "{shown}");
        assert!(shown.contains("writable already"), "{shown}");
    } else {
        assert!(shown.contains("without the `wasm` feature"), "{shown}");
    }
    assert!(shown.contains("write limit"), "{shown}");
}

/// A build without the runtime must not run a module some other way.
#[cfg(not(feature = "wasm"))]
#[test]
fn without_the_runtime_a_module_is_unsupported() {
    let setup = Setup::new();
    std::fs::write(setup.root().join("check.wasm"), "#!/bin/sh\necho ran > ran\n").unwrap();
    setup.profile("", &[("module", "./check.wasm", &[])]);
    let (code, report) = setup.verify(&[]);
    let step = &report["steps"][0];
    assert_eq!((code, step["status"].as_str()), (3, Some("unavailable")), "{report}");
    let unsupported =
        json!({"mechanism": null, "write": "unsupported", "read": "unsupported", "network": "unsupported"});
    assert_eq!(step["confinement"], unsupported);
    assert!(step["output"].as_str().unwrap().contains("without the `wasm` feature"), "{report}");
    assert!(!setup.root().join("ran").exists());
}

#[cfg(feature = "wasm")]
mod wasm {
    use super::*;

    /// WASI preview 1 imports used by the modules below.
    const IMPORTS: &str = r#"
  (import "wasi_snapshot_preview1" "path_open"
    (func $open (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "path_symlink" (func $symlink (param i32 i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_read" (func $read (param i32 i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_prestat_get" (func $prestat (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "fd_prestat_dir_name" (func $dir_name (param i32 i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "environ_sizes_get" (func $environ_sizes (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "environ_get" (func $environ (param i32 i32) (result i32)))
  (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
  (memory (export "memory") 2)
  ;; Writes `len` bytes at `ptr` to standard output.
  (func $print (param $ptr i32) (param $len i32)
    (i32.store (i32.const 0) (local.get $ptr))
    (i32.store (i32.const 4) (local.get $len))
    (drop (call $write (i32.const 1) (i32.const 0) (i32.const 1) (i32.const 8))))
  ;; Exits with the error number, unless it is 0.
  (func $check (param $errno i32)
    (if (local.get $errno) (then (call $exit (local.get $errno)))))
"#;

    /// Saves the module `name`.wasm with `body` as the rest of it.
    fn module(setup: &Setup, name: &str, body: &str) {
        let text = format!("(module {IMPORTS} {body})");
        let binary = wat::parse_str(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        std::fs::write(setup.root().join(format!("{name}.wasm")), binary).unwrap();
    }

    /// A string for a data segment.
    fn data(text: &str) -> String {
        text.bytes().map(|b| format!("\\{b:02x}")).collect()
    }

    /// Opens `path` in the folder `fd` to create or replace it, and writes.
    /// Exits with the error number when the open is refused.
    fn writes(setup: &Setup, name: &str, fd: u32, path: &str) {
        let body = format!(
            r#"(data (i32.const 1024) "{}")
  (func (export "_start")
    (call $check (call $open (i32.const {fd}) (i32.const 1) (i32.const 1024) (i32.const {len})
      (i32.const 9) (i64.const 64) (i64.const 0) (i32.const 0) (i32.const 16)))
    (i32.store (i32.const 0) (i32.const 1024))
    (i32.store (i32.const 4) (i32.const 4))
    (call $check (call $write (i32.load (i32.const 16)) (i32.const 0) (i32.const 1) (i32.const 8))))"#,
            data(path),
            len = path.len(),
        );
        module(setup, name, &body);
    }

    /// Prints the first bytes of `path` in the folder `fd`.
    fn reads(setup: &Setup, name: &str, fd: u32, path: &str) {
        let body = format!(
            r#"(data (i32.const 1024) "{}")
  (func (export "_start")
    (call $check (call $open (i32.const {fd}) (i32.const 1) (i32.const 1024) (i32.const {len})
      (i32.const 0) (i64.const 2) (i64.const 0) (i32.const 0) (i32.const 16)))
    (i32.store (i32.const 0) (i32.const 2048))
    (i32.store (i32.const 4) (i32.const 256))
    (call $check (call $read (i32.load (i32.const 16)) (i32.const 0) (i32.const 1) (i32.const 8)))
    (call $print (i32.const 2048) (i32.load (i32.const 8))))"#,
            data(path),
            len = path.len(),
        );
        module(setup, name, &body);
    }

    /// Runs one step per module, in order, and gives their reports.
    fn run(setup: &Setup, confine: &str, names: &[&str]) -> Vec<Value> {
        let commands: Vec<String> = names.iter().map(|name| format!("./{name}.wasm")).collect();
        let steps: Vec<(&str, &str, &[&str])> =
            names.iter().zip(&commands).map(|(name, command)| (*name, command.as_str(), &[][..])).collect();
        setup.profile(confine, &steps);
        let (_, report) = setup.verify(&[]);
        report["steps"].as_array().unwrap().clone()
    }

    fn passed(step: &Value) -> bool {
        step["status"] == "passed"
    }

    /// Refused by the runtime: the module's exit code is the error number.
    fn refused(step: &Value) -> bool {
        step["status"] == "failed" && step["exit_code"].as_i64().is_some_and(|code| (1..126).contains(&code))
    }

    fn sandboxed() -> Value {
        json!({"mechanism": "wasi", "write": "enforced", "read": "enforced", "network": "enforced"})
    }

    /// A link to a folder, where the system lets the test make one.
    fn link_dir(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        return std::os::unix::fs::symlink(target, link).is_ok();
        #[cfg(windows)]
        return std::os::windows::fs::symlink_dir(target, link).is_ok();
    }

    /// On every platform, with or without `--confine`.
    #[test]
    fn a_module_writes_and_reads_only_what_it_is_given() {
        let setup = Setup::new();
        let outside = setup.outside().file_name().unwrap().to_str().unwrap().to_owned();
        writes(&setup, "inside", 3, "made-by-module");
        writes(&setup, "temp", 4, "file");
        writes(&setup, "cache", 5, "file");
        writes(&setup, "up", 3, &format!("../{outside}/up"));
        writes(&setup, "up_from_temp", 4, &format!("../{outside}/temp"));
        writes(&setup, "absolute", 3, &folder(&setup.outside().join("absolute")));
        reads(&setup, "read_up", 3, &format!("../{outside}/secret"));
        reads(&setup, "read_inside", 3, ".brokspace/brok.yml");
        let mut names = vec!["inside", "temp", "cache", "up", "up_from_temp", "absolute", "read_up", "read_inside"];
        let linked = link_dir(setup.outside(), &setup.root().join("way-out"));
        if linked {
            writes(&setup, "through_link", 3, "way-out/through");
            reads(&setup, "read_through_link", 3, "way-out/secret");
            // Wasmtime once let a trailing slash through.
            reads(&setup, "slash", 3, "way-out/");
            names.extend(["through_link", "read_through_link", "slash"]);
        }
        if cfg!(windows) {
            let junction = Command::new("cmd")
                .args(["/c", "mklink", "/J", "junction"])
                .arg(setup.outside())
                .current_dir(setup.root())
                .output()
                .unwrap();
            assert!(junction.status.success(), "{junction:?}");
            writes(&setup, "through_junction", 3, "junction/through");
            reads(&setup, "read_through_junction", 3, "junction/secret");
            names.extend(["through_junction", "read_through_junction"]);
        }
        let steps = run(&setup, "", &names);
        for (name, step) in names.iter().zip(&steps) {
            assert_eq!(step["confinement"], sandboxed(), "{name}: {step}");
            if ["inside", "temp", "cache", "read_inside"].contains(name) {
                assert!(passed(step), "{name}: {step}");
            } else {
                assert!(refused(step), "{name}: {step}");
                assert!(!step["output"].as_str().unwrap().contains("outside secret"), "{step}");
            }
        }
        assert!(setup.root().join("made-by-module").exists());
        let left: Vec<_> = std::fs::read_dir(setup.outside()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["secret"], "nothing was written outside");
        // The cache is a folder of its own, not the user's whole cache.
        assert!(!setup.cache.path().join("file").exists());
        assert!(setup.cache.path().join("brokspace/wasm").is_dir());
    }

    /// The whole of what a module can reach, and of its environment.
    #[test]
    fn a_module_sees_these_folders_and_variables_and_no_others() {
        let setup = Setup::new();
        let extra = tempfile::tempdir().unwrap();
        // Prints the name of every folder it was given, then its variables.
        module(
            &setup,
            "look",
            r#"(data (i32.const 1500) "\n")
  (func (export "_start") (local $fd i32)
    (local.set $fd (i32.const 3))
    (block $done (loop $next
      (br_if $done (call $prestat (local.get $fd) (i32.const 32)))
      (drop (call $dir_name (local.get $fd) (i32.const 1024) (i32.load (i32.const 36))))
      (call $print (i32.const 1024) (i32.load (i32.const 36)))
      (call $print (i32.const 1500) (i32.const 1))
      (local.set $fd (i32.add (local.get $fd) (i32.const 1)))
      (br $next)))
    (drop (call $environ_sizes (i32.const 40) (i32.const 44)))
    (drop (call $environ (i32.const 4096) (i32.const 8192)))
    (call $print (i32.const 8192) (i32.load (i32.const 44))))"#,
        );
        let confine = format!("      confine:\n        write: ['{}']\n", folder(extra.path()));
        let steps = run(&setup, &confine, &["look"]);
        assert!(passed(&steps[0]), "{steps:?}");
        let said = steps[0]["output"].as_str().unwrap();
        let mut lines: Vec<&str> = said.split(['\n', '\0']).filter(|line| !line.is_empty()).collect();
        lines.sort_unstable();
        assert_eq!(
            lines,
            [".", "/brok-cache", "/brok-tmp", "/brok-write/0", "TMPDIR=/brok-tmp", "XDG_CACHE_HOME=/brok-cache"]
        );
    }

    #[test]
    fn listed_folders_are_writable() {
        let setup = Setup::new();
        let extra = tempfile::tempdir().unwrap();
        // The folder after the cache is the first one listed.
        writes(&setup, "listed", 6, "file");
        writes(&setup, "not_there", 7, "file");
        let confine = format!("      confine:\n        write: ['{}']\n", folder(extra.path()));
        let steps = run(&setup, &confine, &["listed", "not_there"]);
        assert!(passed(&steps[0]), "{steps:?}");
        assert!(refused(&steps[1]), "{steps:?}");
        assert!(extra.path().join("file").exists());
    }

    /// An earlier step may write the user's cache folder: a link it puts where
    /// the module's cache goes must not hand the module another folder.
    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_the_cache_folder_gives_nothing() {
        let setup = Setup::new();
        std::os::unix::fs::symlink(setup.outside(), setup.cache.path().join("brokspace")).unwrap();
        writes(&setup, "cache", 5, "file");
        let steps = run(&setup, "", &["cache"]);
        assert!(refused(&steps[0]), "{steps:?}");
        assert!(!setup.outside().join("file").exists());
        assert!(!setup.outside().join("wasm").exists(), "nothing is made through the link");
    }

    /// A module cannot make a link that leads out for others to follow.
    #[test]
    fn a_module_cannot_make_an_absolute_link() {
        let setup = Setup::new();
        let target = folder(&setup.outside().join("secret"));
        module(
            &setup,
            "link",
            &format!(
                r#"(data (i32.const 1024) "{}") (data (i32.const 1800) "{}")
  (func (export "_start")
    (call $check (call $symlink (i32.const 1024) (i32.const {}) (i32.const 3) (i32.const 1800) (i32.const 7))))"#,
                data(&target),
                data("planted"),
                target.len(),
            ),
        );
        let steps = run(&setup, "", &["link"]);
        assert!(refused(&steps[0]), "{steps:?}");
        assert!(setup.root().join("planted").symlink_metadata().is_err());
    }

    #[test]
    fn exit_codes_traps_and_limits_are_reported() {
        let setup = Setup::new();
        module(&setup, "exit", r#"(func (export "_start") (call $exit (i32.const 7)))"#);
        module(&setup, "trap", r#"(func (export "_start") (unreachable))"#);
        // 1 GiB is 16384 pages: growing beyond it fails, below it works.
        module(
            &setup,
            "memory",
            r#"(func (export "_start")
    (if (i32.eq (memory.grow (i32.const 1000)) (i32.const -1)) (then (call $exit (i32.const 1))))
    (if (i32.ne (memory.grow (i32.const 16000)) (i32.const -1)) (then (call $exit (i32.const 2)))))"#,
        );
        let steps = run(&setup, "", &["exit", "trap", "memory"]);
        assert_eq!((steps[0]["status"].as_str(), steps[0]["exit_code"].as_i64()), (Some("failed"), Some(7)));
        assert_eq!(steps[1]["status"], "failed", "{steps:?}");
        assert!(steps[1]["output"].as_str().unwrap().contains("the module stopped"), "{steps:?}");
        assert!(passed(&steps[2]), "{steps:?}");
    }

    #[test]
    fn the_time_limit_ends_a_module() {
        let setup = Setup::new();
        module(&setup, "spin", r#"(func (export "_start") (loop $again (br $again)))"#);
        let yaml = "version: 1\nvalidation:\n  profiles:\n    default:\n      steps:\n        \
                    - {name: spin, command: ./spin.wasm, timeout_secs: 2}\n";
        std::fs::write(setup.root().join(".brokspace/brok.yml"), yaml).unwrap();
        let started = std::time::Instant::now();
        let (code, report) = setup.verify(&[]);
        assert_eq!((code, report["steps"][0]["timed_out"].as_bool()), (1, Some(true)), "{report}");
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
    }

    /// There is no way to open a connection: preview 1 has no call for it,
    /// and a module that wants one from elsewhere does not start.
    #[test]
    fn a_module_that_wants_something_else_from_the_host_does_not_start() {
        let setup = Setup::new();
        for (name, import) in [("socket", "\"wasi_snapshot_preview1\" \"sock_open\""), ("host", "\"env\" \"connect\"")]
        {
            let text = format!("(module (import {import} (func)) (func (export \"_start\")))");
            std::fs::write(setup.root().join(format!("{name}.wasm")), wat::parse_str(&text).unwrap()).unwrap();
        }
        std::fs::write(setup.root().join("text.wasm"), "#!/bin/sh\necho ran > ran\n").unwrap();
        // Shared memory and a second memory would escape the memory limit.
        let others = [
            ("component", "(component)"),
            ("shared", "(module (memory 1 65536 shared) (func (export \"_start\")))"),
            ("two_memories", "(module (memory 1) (memory 1) (func (export \"_start\")))"),
            ("library", "(module)"),
        ];
        for (name, text) in others {
            std::fs::write(setup.root().join(format!("{name}.wasm")), wat::parse_str(text).unwrap()).unwrap();
        }
        let names = ["socket", "host", "text", "component", "shared", "two_memories", "library", "absent"];
        let steps = run(&setup, "", &names);
        for step in &steps {
            assert_eq!(step["status"], "unavailable", "{step}");
            assert!(step.get("confinement").is_none(), "nothing ran: {step}");
        }
        assert!(steps[7]["output"].as_str().unwrap().contains("not found"), "{steps:?}");
        assert!(!setup.root().join("ran").exists());
    }

    /// `--require-confinement` is satisfied by the sandbox on every platform.
    #[test]
    fn a_module_runs_when_confinement_is_required() {
        let setup = Setup::new();
        writes(&setup, "inside", 3, "made");
        setup.profile("", &[("inside", "./inside.wasm", &[])]);
        let (code, report) = setup.verify(&["--require-confinement"]);
        assert_eq!((code, report["result"].as_str()), (0, Some("passed")), "{report}");
        assert_eq!(report["steps"][0]["confinement"], sandboxed());
    }

    #[test]
    fn what_a_module_prints_comes_back() {
        let setup = Setup::new();
        std::fs::write(setup.root().join("message"), "hello from the workspace").unwrap();
        reads(&setup, "say", 3, "message");
        let steps = run(&setup, "", &["say"]);
        assert_eq!(steps[0]["output"], "hello from the workspace", "{steps:?}");
        let shown = setup.brok(&["verify", "--yes"]);
        assert!(String::from_utf8_lossy(&shown.stdout).contains("[sandboxed]"), "{shown:?}");
    }
}
