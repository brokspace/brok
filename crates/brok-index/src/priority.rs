//! Background indexing at low operating system priority (brokspace/brok#425).
//!
//! Indexing work runs on a dedicated rayon pool whose worker threads lower
//! their own priority when they start: nice 10 and best-effort I/O level 7
//! on Linux, the background QoS class on macOS,
//! `THREAD_PRIORITY_BELOW_NORMAL` on Windows. Parallel iterators inside the
//! work (reading and chunking files) run on that same pool, so they are
//! lowered too. The pool is created once and reused, and it is never shared
//! with the tokio blocking pool that searches use. The embedding model's own
//! worker threads are shared with searches and keep normal priority.

use anyhow::{Context, Result};
use std::sync::OnceLock;

/// The low priority pool, or the error that kept it from starting.
fn low_pool() -> Result<&'static rayon::ThreadPool> {
    static POOL: OnceLock<std::result::Result<rayon::ThreadPool, String>> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .thread_name(|n| format!("brok-index-low-{n}"))
            .start_handler(|_| {
                let (cpu, io) = lower_current_thread_parts();
                if !cpu {
                    tracing::debug!("could not lower the CPU priority of an indexing thread");
                }
                if !io {
                    tracing::debug!("could not lower the I/O priority of an indexing thread");
                }
            })
            .build()
            .map_err(|e| e.to_string())
    })
    .as_ref()
    .map_err(|e| anyhow::anyhow!("starting the low priority indexing pool: {e}"))
}

/// Runs `work` on the low priority pool when `low` is true (on the blocking
/// pool otherwise) and waits for it without blocking the async runtime.
pub(crate) async fn background<R, F>(low: bool, work: F) -> Result<R>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    if !low {
        return Ok(tokio::task::spawn_blocking(work).await?);
    }
    let (send, receive) = tokio::sync::oneshot::channel();
    low_pool()?.spawn(move || {
        let _ = send.send(work());
    });
    receive.await.context("the indexing work stopped without a result")
}

/// Lowers the CPU and I/O priority of the calling thread. Returns whether
/// the operating system accepted each, as `(cpu, io)`. Platforms without a
/// separate I/O priority report `io` the same as `cpu`.
#[allow(unsafe_code)]
fn lower_current_thread_parts() -> (bool, bool) {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: plain system calls on the calling thread, no pointers.
        unsafe {
            let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
            let cpu = libc::setpriority(libc::PRIO_PROCESS, tid, 10) == 0;
            // IOPRIO_WHO_PROCESS = 1, IOPRIO_CLASS_BE = 2 shifted by 13, level 7.
            let io = libc::syscall(libc::SYS_ioprio_set, 1, tid, (2 << 13) | 7) == 0;
            (cpu, io)
        }
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: changes the QoS class of the calling thread only.
        let ok = unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_BACKGROUND, 0) == 0 };
        (ok, ok)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        // SAFETY: the pseudo handle of the calling thread needs no closing.
        let ok = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) != 0 };
        (ok, ok)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        (false, false)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[allow(unsafe_code)]
    fn nice() -> i32 {
        // SAFETY: reads the priority of the calling thread.
        unsafe { libc::getpriority(libc::PRIO_PROCESS, libc::syscall(libc::SYS_gettid) as libc::id_t) }
    }

    #[tokio::test]
    async fn low_runs_at_a_higher_nice_value() {
        let before = nice();
        let during = background(true, nice).await.unwrap();
        assert!(during >= before.max(10), "nice {during} while indexing, {before} before");
        // The caller is untouched.
        assert_eq!(nice(), before);
    }

    #[tokio::test]
    async fn opt_out_keeps_the_normal_priority() {
        let before = nice();
        assert_eq!(background(false, nice).await.unwrap(), before);
    }

    #[tokio::test]
    async fn parallel_workers_inside_the_work_are_lowered() {
        use rayon::prelude::*;
        let before = nice();
        let nices = background(true, || (0..64).into_par_iter().map(|_| nice()).collect::<Vec<_>>()).await.unwrap();
        assert!(nices.iter().all(|&n| n >= before.max(10)), "{nices:?}");
        // The global rayon pool is untouched.
        let global: Vec<i32> = (0..64).into_par_iter().map(|_| nice()).collect();
        assert!(global.iter().all(|&n| n == before), "{global:?}");
    }

    #[test]
    fn io_priority_is_lowered() {
        let (_, io) = background_io();
        assert!(io, "ioprio_set failed on this kernel");
    }

    fn background_io() -> (bool, bool) {
        std::thread::spawn(lower_current_thread_parts).join().unwrap()
    }
}
