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
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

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

/// A pool of `threads` workers, at low priority or not, created once and
/// reused (`index.max_parallel_files`).
fn sized_pool(low: bool, threads: usize) -> Result<Arc<rayon::ThreadPool>> {
    type Pools = HashMap<(bool, usize), Arc<rayon::ThreadPool>>;
    static POOLS: Mutex<Option<Pools>> = Mutex::new(None);
    let mut pools = POOLS.lock().unwrap_or_else(PoisonError::into_inner);
    let pools = pools.get_or_insert_with(HashMap::new);
    if let Some(pool) = pools.get(&(low, threads)) {
        return Ok(Arc::clone(pool));
    }
    let builder = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(move |n| format!("brok-index-{}{threads}-{n}", if low { "low-" } else { "" }));
    let builder = if low {
        builder.start_handler(|_| {
            let (cpu, io) = lower_current_thread_parts();
            if !cpu || !io {
                tracing::debug!(cpu, io, "could not lower the priority of an indexing thread");
            }
        })
    } else {
        builder
    };
    let pool = Arc::new(builder.build().context("starting the indexing pool")?);
    pools.insert((low, threads), Arc::clone(&pool));
    Ok(pool)
}

/// Runs `work` on the low priority pool when `low` is true (on the blocking
/// pool otherwise) and waits for it without blocking the async runtime.
/// With `threads` set, parallel iterators inside `work` use that many
/// threads instead of one per core (`index.max_parallel_files`).
pub(crate) async fn background<R, F>(low: bool, threads: Option<usize>, work: F) -> Result<R>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    let (send, receive) = tokio::sync::oneshot::channel();
    match (low, threads) {
        (false, None) => return Ok(tokio::task::spawn_blocking(work).await?),
        (true, None) => low_pool()?.spawn(move || {
            let _ = send.send(work());
        }),
        (low, Some(threads)) => {
            let pool = sized_pool(low, threads.max(1))?;
            let on = Arc::clone(&pool);
            pool.spawn(move || {
                // Inside `install`, parallel iterators use this pool, not rayon's global one.
                let _ = send.send(on.install(work));
            });
        }
    }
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
        let during = background(true, None, nice).await.unwrap();
        assert!(during >= before.max(10), "nice {during} while indexing, {before} before");
        // The caller is untouched.
        assert_eq!(nice(), before);
    }

    #[tokio::test]
    async fn opt_out_keeps_the_normal_priority() {
        let before = nice();
        assert_eq!(background(false, None, nice).await.unwrap(), before);
    }

    #[tokio::test]
    async fn parallel_workers_inside_the_work_are_lowered() {
        use rayon::prelude::*;
        let before = nice();
        let nices =
            background(true, None, || (0..64).into_par_iter().map(|_| nice()).collect::<Vec<_>>()).await.unwrap();
        assert!(nices.iter().all(|&n| n >= before.max(10)), "{nices:?}");
        // The global rayon pool is untouched.
        let global: Vec<i32> = (0..64).into_par_iter().map(|_| nice()).collect();
        assert!(global.iter().all(|&n| n == before), "{global:?}");
    }

    #[tokio::test]
    async fn a_pool_of_n_threads_runs_at_most_n_files_at_once() {
        use rayon::prelude::*;
        use std::sync::atomic::{AtomicUsize, Ordering};
        for low in [false, true] {
            let running = Arc::new(AtomicUsize::new(0));
            let most = Arc::new(AtomicUsize::new(0));
            let (r, m) = (Arc::clone(&running), Arc::clone(&most));
            background(low, Some(2), move || {
                (0..32).into_par_iter().for_each(|_| {
                    let now = r.fetch_add(1, Ordering::SeqCst) + 1;
                    m.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    r.fetch_sub(1, Ordering::SeqCst);
                });
            })
            .await
            .unwrap();
            assert!(most.load(Ordering::SeqCst) <= 2, "low {low}: {} at once", most.load(Ordering::SeqCst));
        }
    }

    #[tokio::test]
    async fn one_worker_uses_one_thread() {
        use rayon::prelude::*;
        let threads = background(true, Some(1), || {
            (0..16).into_par_iter().map(|_| std::thread::current().id()).collect::<Vec<_>>()
        })
        .await
        .unwrap();
        assert!(threads.iter().all(|t| *t == threads[0]));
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
