//! Executable scripts for tests that run a fake program.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Writes an executable file from a child process.
///
/// Writing it from the test process is not enough: a test on another thread
/// that starts a process while the file is open hands its fork the write
/// descriptor until that process execs, and running the file in the meantime
/// fails with "Text file busy" (ETXTBSY). Here only the child ever has the
/// file open for writing, and it has exited when this returns.
pub fn write(path: &Path, content: &str) {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("starting /bin/sh");
    child.stdin.take().expect("piped").write_all(content.as_bytes()).expect("sending the script");
    assert!(child.wait().expect("waiting for /bin/sh").success(), "could not write {}", path.display());
}
