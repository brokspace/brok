//! Running a WASI (preview 1) module in Wasmtime. The module gets the folders
//! it is given and nothing else: no network, no variable of the user's
//! environment, no other program.

use std::ffi::OsString;
use std::io::{Read as _, Write as _};
use std::path::PathBuf;

use wasmtime::{Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, Trap};
use wasmtime_wasi::preview1::{self, WasiP1Ctx};
use wasmtime_wasi::{DirPerms, FilePerms, I32Exit, WasiCtxBuilder};

use super::{CACHE_GUEST, TEMP_GUEST};

/// Largest module read and compiled.
const MAX_MODULE_BYTES: u64 = 128 << 20;
/// Most memory a module may use.
const MAX_MEMORY_BYTES: usize = 1 << 30;
const MAX_TABLE_ELEMENTS: usize = 1_000_000;
/// Exit code of a module that trapped, as of a program that aborted.
const TRAPPED: u8 = 134;

struct State {
    wasi: WasiP1Ctx,
    limits: StoreLimits,
}

/// Runs `module` and gives its exit code. `Err`: it could not be started.
/// There is no time limit here: the step's ends this whole process.
pub fn run(folders: Vec<(PathBuf, String)>, module: PathBuf, args: Vec<OsString>) -> Result<u8, String> {
    // Windows gives the main thread too little stack for a compiler.
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || execute(&folders, &module, args))
        .map_err(|e| format!("cannot start the WebAssembly runtime: {e}"))?
        .join()
        .map_err(|_| "the WebAssembly runtime stopped unexpectedly".to_owned())?
}

fn execute(folders: &[(PathBuf, String)], path: &std::path::Path, args: Vec<OsString>) -> Result<u8, String> {
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
    let cannot = |what: &dyn std::fmt::Display| format!("cannot run the module `{name}`: {what}");

    // Counted while reading: some files do not say how large they are.
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_MODULE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| cannot(&e))?;
    if bytes.len() as u64 > MAX_MODULE_BYTES {
        return Err(cannot(&format!("it is larger than {} MiB", MAX_MODULE_BYTES >> 20)));
    }
    let engine = Engine::new(&Config::new()).map_err(|e| cannot(&format!("{e:#}")))?;
    let module = Module::from_binary(&engine, &bytes).map_err(|e| cannot(&format!("{e:#}")))?;

    // Nothing of this process is inherited but where the output goes.
    let mut wasi = WasiCtxBuilder::new();
    wasi.inherit_stdout().inherit_stderr().allow_blocking_current_thread(true).arg(&name);
    for arg in args {
        wasi.arg(arg.to_str().ok_or_else(|| cannot(&"an argument is not UTF-8"))?);
    }
    for (host, guest) in folders {
        wasi.preopened_dir(host, guest, DirPerms::all(), FilePerms::all())
            .map_err(|e| cannot(&format!("cannot open {}: {e:#}", host.display())))?;
        match guest.as_str() {
            TEMP_GUEST => wasi.env("TMPDIR", TEMP_GUEST),
            CACHE_GUEST => wasi.env("XDG_CACHE_HOME", CACHE_GUEST),
            _ => &mut wasi,
        };
    }

    let limits = StoreLimitsBuilder::new()
        .memory_size(MAX_MEMORY_BYTES)
        .memories(1)
        .table_elements(MAX_TABLE_ELEMENTS)
        .tables(16)
        .instances(1)
        .build();
    let mut store = Store::new(&engine, State { wasi: wasi.build_p1(), limits });
    store.limiter(|state| &mut state.limits);
    let mut linker: Linker<State> = Linker::new(&engine);
    preview1::add_to_linker_sync(&mut linker, |state| &mut state.wasi).map_err(|e| cannot(&format!("{e:#}")))?;

    // A start function runs here: it can end or trap like the rest.
    let instance = match linker.instantiate(&mut store, &module) {
        Ok(instance) => instance,
        Err(e) if e.is::<I32Exit>() || e.is::<Trap>() => return Ok(ended(e)),
        Err(e) => return Err(cannot(&format!("{e:#}"))),
    };
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .map_err(|_| cannot(&"it has no `_start`: build it as a WASI command (wasm32-wasip1)"))?;
    Ok(match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(e) => ended(e),
    })
}

/// The exit code of a module that asked to end, or trapped.
fn ended(error: anyhow::Error) -> u8 {
    let code = match error.downcast_ref::<I32Exit>() {
        Some(exit) => u8::try_from(exit.0).unwrap_or(1),
        None => {
            let _ = writeln!(std::io::stderr(), "the module stopped: {error:?}");
            TRAPPED
        }
    };
    let _ = std::io::stdout().flush();
    code
}
