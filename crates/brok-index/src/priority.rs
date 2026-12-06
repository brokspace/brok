//! Background indexing at low operating system priority (brokspace/brok#425).
//!
//! Indexing work runs on a thread of its own whose priority is lowered
//! before the work starts: nice 10 and best-effort I/O level 7 on Linux,
//! the background QoS class on macOS, `THREAD_PRIORITY_BELOW_NORMAL` on
//! Windows. The thread is never reused, so the tokio blocking pool that
//! searches use keeps its normal priority. The embedding model's own worker
//! threads are shared with searches and keep normal priority too: the
//! lowered thread is the one that reads, chunks and drives the model.

use anyhow::{Context, Result};

/// Runs `work` on a new thread, at low priority when `low` is true, and
/// waits for it without blocking the async runtime.
pub(crate) async fn background<R, F>(low: bool, work: F) -> Result<R>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    if !low {
        return Ok(tokio::task::spawn_blocking(work).await?);
    }
    let (send, receive) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("brok-index-low".into())
        .spawn(move || {
            if !lower_current_thread() {
                tracing::debug!("could not lower the priority of the indexing thread");
            }
            let _ = send.send(work());
        })
        .context("starting the indexing thread")?;
    receive.await.context("the indexing thread stopped without a result")
}

/// Lowers the CPU and I/O priority of the calling thread. Returns whether
/// the operating system accepted it.
#[allow(unsafe_code)]
pub(crate) fn lower_current_thread() -> bool {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: plain system calls on the calling thread, no pointers.
        unsafe {
            let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
            let cpu = libc::setpriority(libc::PRIO_PROCESS, tid, 10) == 0;
            // IOPRIO_WHO_PROCESS = 1, IOPRIO_CLASS_BE = 2 shifted by 13, level 7.
            let io = libc::syscall(libc::SYS_ioprio_set, 1, tid, (2 << 13) | 7) == 0;
            cpu && io
        }
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: changes the QoS class of the calling thread only.
        unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_BACKGROUND, 0) == 0 }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        // SAFETY: the pseudo handle of the calling thread needs no closing.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) != 0 }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        false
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
    async fn searches_after_indexing_keep_the_normal_priority() {
        let before = nice();
        background(true, || ()).await.unwrap();
        assert_eq!(tokio::task::spawn_blocking(nice).await.unwrap(), before);
    }
}
