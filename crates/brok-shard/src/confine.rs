//! Confining the steps of `brok verify`
//! ([ADR 0025](https://github.com/brokspace/brok/blob/staging/docs/adr/0025-optional-confinement-for-verify.md)):
//! a Landlock write limit for native programs on Linux, and the WebAssembly
//! runtime for `.wasm` modules everywhere. Shard permissions are not enforced
//! by any of this.
//!
//! A step to be confined is started through brok itself
//! (`brok __step`, [`step_main`]), which limits its own process and then
//! becomes the program, or runs the module. The time limit, interruption and
//! output of a step work as for any other.

use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use brok_core::validation::{ValidationProfile, ValidationStep};
use brok_core::verify::{
    Access, Confinement, Mechanism, StepResult, StepStatus, Wrapper, run_step, run_step_with, visible,
};
use brok_core::workspace::dunce_canonicalize;
use sha2::{Digest, Sha256};

mod native;
#[cfg(feature = "wasm")]
mod wasm;

/// The hidden argument that makes brok start a confined step.
pub const STEP_COMMAND: &str = "__step";
/// Set by brok for [`STEP_COMMAND`] only, so that it is not a way to run a
/// program by writing `brok` in front of it.
const GUARD: &str = "BROK_STEP";
/// Whether this build can run `.wasm` modules.
pub const WASM_SUPPORTED: bool = cfg!(feature = "wasm");

/// Where a module finds the temporary folder of the run.
const TEMP_GUEST: &str = "/brok-tmp";
/// Where a module finds its cache folder.
const CACHE_GUEST: &str = "/brok-cache";

/// The confinement of one run of a validation profile.
#[derive(Debug)]
pub struct Confiner {
    brok: PathBuf,
    root: PathBuf,
    /// `root` with links resolved: what the limits are given.
    real_root: PathBuf,
    requested: bool,
    required: bool,
    /// Whether native programs can be limited here; else why not.
    native: Result<(), String>,
    cache: Option<PathBuf>,
    extra: Vec<Extra>,
    scratch: OnceLock<Result<Scratch, String>>,
    steps: AtomicUsize,
}

#[derive(Debug)]
struct Scratch {
    /// Writable by the steps; removed with the run.
    temp: tempfile::TempDir,
    /// Not writable by them: where [`STEP_COMMAND`] says what went wrong.
    control: tempfile::TempDir,
}

/// A folder of `confine.write`.
#[derive(Debug)]
struct Extra {
    entry: String,
    /// Where a module finds it.
    guest: String,
    /// The folder itself, links resolved; else why it is not added.
    folder: Result<PathBuf, &'static str>,
    /// Whether it leads somewhere else than it says.
    linked: bool,
}

impl Confiner {
    /// The confinement of `profile` in `root`. `confine` and `require` are
    /// `--confine` and `--require-confinement`; the profile can ask too.
    /// `brok` is the brok program, which starts the confined steps.
    pub fn new(brok: PathBuf, root: &Path, profile: &ValidationProfile, confine: bool, require: bool) -> Self {
        let real_root = dunce_canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let folders = profile.confine.as_ref().map_or(&[][..], |config| &config.write);
        let extra = folders.iter().enumerate().map(|(n, entry)| Extra::new(n, entry, [root, &real_root])).collect();
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| dirs::home_dir().map(|home| home.join(".cache")));
        Self {
            brok,
            root: root.to_path_buf(),
            real_root,
            requested: confine || require || profile.confine.is_some(),
            required: require,
            native: native::support(),
            cache,
            extra,
            scratch: OnceLock::new(),
            steps: AtomicUsize::new(0),
        }
    }

    /// What would be limited for `step`. `None`: a native program nobody asked
    /// to confine, which runs as it always did.
    pub fn confinement(&self, step: &ValidationStep) -> Option<Confinement> {
        let nothing =
            |write| Confinement { mechanism: None, write, read: Access::NotEnforced, network: Access::NotEnforced };
        if step.is_wasm() {
            return Some(if WASM_SUPPORTED {
                Confinement {
                    mechanism: Some(Mechanism::Wasi),
                    write: Access::Enforced,
                    read: Access::Enforced,
                    network: Access::Enforced,
                }
            } else {
                Confinement { read: Access::Unsupported, network: Access::Unsupported, ..nothing(Access::Unsupported) }
            });
        }
        if !self.requested {
            return None;
        }
        Some(match self.native {
            Ok(()) => Confinement { mechanism: Some(Mechanism::Landlock), ..nothing(Access::Enforced) },
            Err(_) => nothing(Access::Unsupported),
        })
    }

    /// Why a native program cannot be limited, when that was asked for.
    pub fn unsupported(&self) -> Option<&str> {
        self.native.as_ref().err().filter(|_| self.requested).map(String::as_str)
    }

    /// What the user should know before approving or running `steps`. Empty
    /// when nothing is confined.
    pub fn describe<'a>(&self, steps: impl IntoIterator<Item = &'a ValidationStep>) -> Vec<String> {
        let (modules, programs): (Vec<_>, Vec<_>) = steps.into_iter().partition(|step| step.is_wasm());
        let workspace = shown(&self.real_root);
        let mut lines = Vec::new();
        let limited = self.requested && !programs.is_empty() && self.native.is_ok();
        if limited {
            let mut folders = vec![workspace.clone(), "a temporary folder (TMPDIR)".into(), "/dev".into()];
            folders.extend(self.cache.as_deref().map(shown));
            folders.extend(self.extra.iter().filter(|e| e.folder.is_ok()).map(Extra::shown));
            lines.push(format!(
                "write limit (Landlock): native commands, and what they start, may write only to {}. \
                 Reading and the network are not limited.",
                folders.join(", ")
            ));
        } else if self.requested && !programs.is_empty() {
            let reason = self.native.as_ref().err().map_or("", String::as_str);
            let then = if self.required { "will not run" } else { "run with your permissions" };
            lines.push(format!("write limit unsupported here: {reason}. Native commands {then}."));
        }
        if !modules.is_empty() && !WASM_SUPPORTED {
            lines.push("WebAssembly steps cannot run: this brok was built without the `wasm` feature.".into());
        } else if !modules.is_empty() {
            let mut folders = vec![workspace, format!("a temporary folder ({TEMP_GUEST})")];
            folders.extend(self.module_cache_path().map(|path| format!("{} ({CACHE_GUEST})", shown(&path))));
            folders
                .extend(self.extra.iter().filter(|e| e.folder.is_ok()).map(|e| format!("{} ({})", e.shown(), e.guest)));
            lines.push(format!(
                "WebAssembly modules run in a sandbox: they can read and write only {}; no network, and none of \
                 your environment variables.",
                folders.join(", ")
            ));
        }
        if limited || (!modules.is_empty() && WASM_SUPPORTED) {
            for extra in &self.extra {
                if let Err(reason) = extra.folder {
                    lines.push(format!("not added: {}: {reason}.", visible(&extra.entry)));
                }
            }
        }
        lines
    }

    /// Runs `step` with the limits of [`Self::confinement`], as
    /// [`run_step`]. The caller must have the user's approval.
    pub fn run_step(&self, step: &ValidationStep, cancel: &AtomicBool) -> StepResult {
        let confinement = self.confinement(step);
        let held_back = |status, output: String| StepResult {
            status,
            output,
            confinement,
            refused: self.required,
            ..StepResult::not_run(step)
        };
        if cancel.load(Ordering::Relaxed) {
            return StepResult::not_run(step);
        }
        if step.is_wasm() && !WASM_SUPPORTED {
            let why = format!(
                "`{}` is a WebAssembly module, and this brok was built without the `wasm` feature",
                step.command
            );
            return held_back(StepStatus::Unavailable, why);
        }
        if self.required && confinement.is_none_or(|c| c.write != Access::Enforced) {
            let reason = self.native.as_ref().err().map_or("", String::as_str);
            let why = format!("not run: --require-confinement, and the write limit is unsupported here: {reason}");
            return held_back(StepStatus::NotRun, why);
        }
        let mut result = match confinement.and_then(|c| c.mechanism) {
            None => run_step(&self.root, step, cancel),
            Some(mechanism) => match self.wrapper(mechanism) {
                Ok(wrapper) => run_step_with(&self.root, step, Some(&wrapper), cancel),
                Err(reason) => {
                    StepResult { status: StepStatus::Unavailable, output: reason, ..StepResult::not_run(step) }
                }
            },
        };
        match result.status {
            // Limits are reported only for what ran.
            StepStatus::Passed | StepStatus::Failed => result.confinement = confinement,
            StepStatus::Unavailable => result.refused = self.required,
            StepStatus::Skipped | StepStatus::NotRun => {}
        }
        result
    }

    fn wrapper(&self, mechanism: Mechanism) -> Result<Wrapper, String> {
        let scratch = self
            .scratch
            .get_or_init(|| {
                let folder = |prefix| tempfile::Builder::new().prefix(prefix).tempdir();
                folder("brok-verify-")
                    .and_then(|temp| Ok(Scratch { temp, control: folder("brok-step-")? }))
                    .map_err(|e| format!("cannot create the temporary folder of the run: {e}"))
            })
            .as_ref()
            .map_err(Clone::clone)?;
        let report = scratch.control.path().join(self.steps.fetch_add(1, Ordering::Relaxed).to_string());
        let temp = scratch.temp.path();
        let mut env = vec![(OsString::from(GUARD), report.clone().into_os_string())];
        let mut args: Vec<OsString> = vec![STEP_COMMAND.into(), report.clone().into()];
        let extra = self.extra.iter().filter_map(|e| Some((e.folder.as_ref().ok()?, &e.guest)));
        match mechanism {
            Mechanism::Landlock => {
                let mut folders = vec![self.real_root.clone(), temp.to_path_buf(), "/dev".into()];
                // A tool that finds no cache folder makes one, which the
                // limit would stop.
                folders.extend(self.cache.as_ref().and_then(|cache| {
                    std::fs::create_dir_all(cache).ok()?;
                    dunce_canonicalize(cache).ok()
                }));
                folders.extend(extra.map(|(folder, _)| folder.clone()));
                env.push(("TMPDIR".into(), temp.into()));
                args.push("landlock".into());
                args.push(folders.len().to_string().into());
                args.extend(folders.into_iter().map(PathBuf::into_os_string));
            }
            Mechanism::Wasi => {
                // The workspace first: relative paths of the module start there.
                let mut folders = vec![(self.real_root.clone(), ".".to_owned()), (temp.into(), TEMP_GUEST.into())];
                folders.extend(self.module_cache().map(|cache| (cache, CACHE_GUEST.to_owned())));
                folders.extend(extra.map(|(folder, guest)| (folder.clone(), guest.clone())));
                args.push("wasi".into());
                args.push(folders.len().to_string().into());
                for (host, guest) in folders {
                    args.extend([host.into_os_string(), guest.into()]);
                }
            }
        }
        Ok(Wrapper { program: self.brok.clone(), args, env, setup_error: report })
    }

    /// A module's cache folder: its own part of the user cache folder, one per
    /// workspace. It cannot be given writing without reading, so the rest of
    /// the cache folder, with other programs' data, is left out.
    fn module_cache_path(&self) -> Option<PathBuf> {
        let id = hex::encode(&Sha256::digest(self.real_root.as_os_str().as_encoded_bytes())[..8]);
        Some(self.cache.as_ref()?.join("brokspace").join("wasm").join(id))
    }

    /// Makes [`Self::module_cache_path`], one folder at a time: an earlier
    /// step may write the cache folder, and a link it put in the place of one
    /// of these would hand the module another folder.
    fn module_cache(&self) -> Option<PathBuf> {
        let cache = self.cache.as_ref()?;
        let own = self.module_cache_path()?;
        std::fs::create_dir_all(cache).ok()?;
        let mut folder = dunce_canonicalize(cache).ok()?;
        for part in own.strip_prefix(cache).ok()?.components() {
            folder.push(part);
            // It may exist: what it is matters.
            let _ = std::fs::create_dir(&folder);
            if !std::fs::symlink_metadata(&folder).ok()?.is_dir() {
                return None;
            }
        }
        Some(folder)
    }
}

impl Extra {
    fn new(n: usize, entry: &str, roots: [&Path; 2]) -> Self {
        let path = match entry.strip_prefix("~/") {
            Some(rest) => dirs::home_dir().map(|home| home.join(rest)),
            None => Some(PathBuf::from(entry)),
        };
        let mut linked = false;
        let folder = match &path {
            None => Err("there is no home folder"),
            Some(path) if !path.is_absolute() => Err("not an absolute path on this system"),
            // The repository could hold a link there, leading anywhere.
            Some(path) if roots.iter().any(|root| path.starts_with(root)) => {
                Err("it is in the workspace, which is writable already")
            }
            Some(path) => match dunce_canonicalize(path) {
                Ok(real) if real.is_dir() => {
                    linked = real != *path;
                    Ok(real)
                }
                _ => Err("not an existing folder"),
            },
        };
        Self { entry: entry.to_owned(), guest: format!("/brok-write/{n}"), folder, linked }
    }

    fn shown(&self) -> String {
        match &self.folder {
            Ok(real) if self.linked => format!("{} (which leads to {})", visible(&self.entry), shown(real)),
            _ => visible(&self.entry),
        }
    }
}

/// A path as shown to the user: it may hold characters from a repository.
fn shown(path: &Path) -> String {
    visible(&path.display().to_string())
}

/// `brok __step <report> <mechanism> <count> <folders> <program> <args>`:
/// limits this process and becomes the program, or runs the module. `args` is
/// everything after `__step`. What keeps the step from starting is written to
/// `<report>`, which is opened before any limit applies.
pub fn step_main(args: Vec<OsString>) -> ExitCode {
    let mut args = args.into_iter();
    let report = args.next();
    if report.is_none() || std::env::var_os(GUARD) != report {
        eprintln!("`brok {STEP_COMMAND}` is how `brok verify` starts a confined step, not a command to run");
        return ExitCode::from(2);
    }
    let Some(mut report) = report.and_then(|path| std::fs::File::create(path).ok()) else {
        eprintln!("brok: cannot write the report of this step");
        return ExitCode::from(126);
    };
    match start(args) {
        Ok(code) => ExitCode::from(code),
        Err(reason) => {
            let _ = report.write_all(reason.as_bytes());
            ExitCode::from(126)
        }
    }
}

fn start(mut args: impl Iterator<Item = OsString>) -> Result<u8, String> {
    const BAD: &str = "brok started this step with arguments it cannot read";
    let mut next = || args.next().ok_or(BAD);
    let mechanism = next()?;
    let count: usize = next()?.to_str().and_then(|n| n.parse().ok()).ok_or(BAD)?;
    match mechanism.to_str() {
        Some("landlock") => {
            let folders = (0..count).map(|_| next().map(PathBuf::from)).collect::<Result<Vec<_>, _>>()?;
            let program = next()?;
            Err(native::exec(&folders, &program, args))
        }
        Some("wasi") => {
            let mut folders = Vec::new();
            for _ in 0..count {
                let host = PathBuf::from(next()?);
                folders.push((host, next()?.into_string().map_err(|_| BAD)?));
            }
            let module = PathBuf::from(next()?);
            run_module(folders, module, args.collect())
        }
        _ => Err(BAD.into()),
    }
}

#[cfg(feature = "wasm")]
fn run_module(folders: Vec<(PathBuf, String)>, module: PathBuf, args: Vec<OsString>) -> Result<u8, String> {
    wasm::run(folders, module, args)
}

#[cfg(not(feature = "wasm"))]
fn run_module(_: Vec<(PathBuf, String)>, _: PathBuf, _: Vec<OsString>) -> Result<u8, String> {
    Err("this brok was built without the `wasm` feature".into())
}
