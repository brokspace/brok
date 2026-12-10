//! What a shard process uses, sampled while `brok run` supervises it (brokspace/brok#96).
//!
//! Local only: one `shard-run` event per run of a shard is appended to the workspace's metrics (`metrics.enabled: false`
//! records nothing), and nothing leaves the machine. An event holds the shard's name and version, how the run ended
//! and numbers (run time, peak resident memory, CPU time, threads). It never holds output, messages, file contents,
//! prompts, paths or environment values: [`EVENT_FIELDS`] is the whole list, and a test keeps it that way.
//!
//! Memory and CPU come from `/proc` on Linux and are sampled every [`INTERVAL`], so they are a lower bound of the peak.
//! Elsewhere they are absent from the event (not zero): brok does not measure them there.

use std::time::Duration;

use serde_json::{Map, Value, json};

/// How often a running shard is sampled.
pub const INTERVAL: Duration = Duration::from_secs(5);

/// Every field a `shard-run` event may have (besides `at`, `kind` and `ms`, the run time).
pub const EVENT_FIELDS: &[&str] =
    &["shard", "version", "outcome", "exit_code", "restart", "peak_rss_kb", "cpu_ms", "peak_threads", "samples"];

/// One reading of a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// Resident memory, in KiB.
    pub rss_kb: u64,
    /// CPU time used so far (user and system), in milliseconds.
    pub cpu_ms: u64,
    /// Threads.
    pub threads: u64,
}

/// The peaks over a run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Peaks {
    /// Highest resident memory sampled.
    pub rss_kb: u64,
    /// Latest CPU time sampled.
    pub cpu_ms: u64,
    /// Most threads sampled.
    pub threads: u64,
    /// Readings taken.
    pub samples: u32,
}

impl Peaks {
    /// Adds one reading.
    pub fn add(&mut self, sample: Sample) {
        self.rss_kb = self.rss_kb.max(sample.rss_kb);
        self.cpu_ms = self.cpu_ms.max(sample.cpu_ms);
        self.threads = self.threads.max(sample.threads);
        self.samples += 1;
    }
}

/// Reads process `pid`, or `None` where brok does not measure (not Linux) or the process is gone.
pub fn sample(pid: u32) -> Option<Sample> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        parse(&status, &stat, clock_ticks())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

#[cfg(target_os = "linux")]
fn clock_ticks() -> u64 {
    // USER_HZ is 100 on every Linux architecture brok runs on; reading it needs libc, which brok-shard does not use.
    100
}

/// `/proc/<pid>/status` and `/proc/<pid>/stat` as text, to a [`Sample`].
pub fn parse(status: &str, stat: &str, ticks_per_second: u64) -> Option<Sample> {
    let field = |name: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|rest| rest.trim_start_matches(':').split_whitespace().next()?.parse::<u64>().ok())
    };
    // The command name is in parentheses and may hold spaces: the fields after it start after the last ')'.
    let after = &stat[stat.rfind(')')? + 1..];
    let fields: Vec<&str> = after.split_whitespace().collect();
    // After the name: state is field 3, utime 14, stime 15 (1-based in proc(5)): indexes 0, 11 and 12 here.
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some(Sample {
        rss_kb: field("VmRSS")?,
        cpu_ms: (utime + stime) * 1000 / ticks_per_second.max(1),
        threads: field("Threads").unwrap_or(1),
    })
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Exited on its own with status 0.
    Exited,
    /// Exited with a failure, or was lost.
    Crashed,
    /// Stopped by `brok stop` within the grace period.
    Stopped,
    /// Killed because it did not stop in time.
    Killed,
}

impl Outcome {
    /// The word recorded.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exited => "exited",
            Self::Crashed => "crashed",
            Self::Stopped => "stopped",
            Self::Killed => "killed",
        }
    }
}

/// The data of one `shard-run` event.
pub fn event(
    shard: &str,
    version: &str,
    outcome: Outcome,
    exit_code: Option<i32>,
    restart: u32,
    peaks: &Peaks,
) -> Value {
    let mut data = Map::new();
    data.insert("shard".into(), json!(shard));
    data.insert("version".into(), json!(version));
    data.insert("outcome".into(), json!(outcome.as_str()));
    if let Some(code) = exit_code {
        data.insert("exit_code".into(), json!(code));
    }
    data.insert("restart".into(), json!(restart));
    // Absent, not zero, where nothing was measured.
    if peaks.samples > 0 {
        data.insert("peak_rss_kb".into(), json!(peaks.rss_kb));
        data.insert("cpu_ms".into(), json!(peaks.cpu_ms));
        data.insert("peak_threads".into(), json!(peaks.threads));
        data.insert("samples".into(), json!(peaks.samples));
    }
    Value::Object(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str = "Name:\tmy shard\nVmRSS:\t   20480 kB\nThreads:\t4\n";
    // pid (comm with spaces and a parenthesis) state ppid ... utime=150 stime=50 at fields 14 and 15.
    const STAT: &str = "42 (my (odd) shard) S 1 42 42 0 -1 4194304 100 0 0 0 150 50 0 0 20 0 4 0 100 1000 5 0";

    #[test]
    fn proc_files_are_read_even_with_a_hard_name() {
        let s = parse(STATUS, STAT, 100).unwrap();
        assert_eq!(s, Sample { rss_kb: 20480, cpu_ms: 2000, threads: 4 });
    }

    #[test]
    fn garbage_is_none_not_a_panic() {
        assert!(parse("", "", 100).is_none());
        assert!(parse(STATUS, "no parenthesis", 100).is_none());
        assert!(parse(STATUS, "1 (x) S 1", 100).is_none());
    }

    #[test]
    fn peaks_keep_the_highest_memory_and_the_latest_cpu() {
        let mut p = Peaks::default();
        p.add(Sample { rss_kb: 10, cpu_ms: 5, threads: 1 });
        p.add(Sample { rss_kb: 30, cpu_ms: 9, threads: 3 });
        p.add(Sample { rss_kb: 20, cpu_ms: 12, threads: 2 });
        assert_eq!(p, Peaks { rss_kb: 30, cpu_ms: 12, threads: 3, samples: 3 });
    }

    #[test]
    fn an_event_holds_only_the_listed_fields_and_no_text_of_the_shard() {
        let peaks = Peaks { rss_kb: 1, cpu_ms: 2, threads: 3, samples: 4 };
        let value = event("demo", "1.0.0", Outcome::Crashed, Some(2), 1, &peaks);
        for key in value.as_object().unwrap().keys() {
            assert!(EVENT_FIELDS.contains(&key.as_str()), "{key} is not a listed field");
        }
        // Without a measurement the fields are absent, not zero.
        let bare = event("demo", "1.0.0", Outcome::Exited, None, 0, &Peaks::default());
        assert!(bare.get("peak_rss_kb").is_none() && bare.get("exit_code").is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_can_be_sampled() {
        let s = sample(std::process::id()).unwrap();
        assert!(s.rss_kb > 0 && s.threads >= 1);
    }
}
