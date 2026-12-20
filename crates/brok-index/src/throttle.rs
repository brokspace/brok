//! Adaptive throttling of indexing (brokspace/brok#72).
//!
//! A resource profile is fixed when indexing starts, but the machine changes
//! while it runs: an IDE or a build starts, memory runs short, the laptop is
//! unplugged. Between two batches the indexer samples free memory, the CPU
//! used by other programs and whether the machine runs on battery, and:
//!
//! - [`Pressure::Normal`]: the profile's limits, unchanged;
//! - [`Pressure::Gentle`] (on battery, memory below 15%, or other programs
//!   using most of the CPU): at most the limits of the `low` profile;
//! - [`Pressure::Critical`] (memory below 5% or 256 MiB): a quarter of those
//!   batches, after a pause of up to [`MAX_PAUSE`] waiting for memory.
//!
//! Every reading is optional: where the system cannot tell (no battery
//! information, a platform sysinfo does not cover), that signal counts as
//! "no pressure". Throttling never changes what is indexed, only how much at
//! a time, so results are the same (ADR 0028). `index.adaptive: false` turns
//! it off.

use std::time::{Duration, Instant};

use brok_core::resources::{ResourceProfile, Resources};

/// Readings older than this are taken again.
const SAMPLE_EVERY: Duration = Duration::from_secs(2);
/// Battery state changes rarely.
const BATTERY_EVERY: Duration = Duration::from_secs(30);
/// Longest wait for memory before indexing goes on with the smallest batches.
pub(crate) const MAX_PAUSE: Duration = Duration::from_secs(5);
const PAUSE_STEP: Duration = Duration::from_millis(500);

const MIB: u64 = 1024 * 1024;
/// Below this share of memory available, indexing gets gentler.
const GENTLE_MEMORY_PERCENT: u64 = 15;
/// Below this share (or [`CRITICAL_MEMORY_BYTES`]), it pauses.
const CRITICAL_MEMORY_PERCENT: u64 = 5;
const CRITICAL_MEMORY_BYTES: u64 = 256 * MIB;
/// CPU used by other programs, in percent of the whole machine.
const BUSY_CPU_PERCENT: f32 = 75.0;

/// How hard the machine is pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Pressure {
    Normal,
    Gentle,
    Critical,
}

/// One reading of the machine. `None`: not known here.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Sample {
    pub available_memory: Option<u64>,
    pub total_memory: Option<u64>,
    /// Percent of all cores used by other processes.
    pub other_cpu: Option<f32>,
    pub on_battery: Option<bool>,
}

impl Sample {
    pub(crate) fn pressure(&self) -> Pressure {
        if let (Some(available), Some(total)) = (self.available_memory, self.total_memory)
            && total > 0
        {
            if available < CRITICAL_MEMORY_BYTES || available * 100 < total * CRITICAL_MEMORY_PERCENT {
                return Pressure::Critical;
            }
            if available * 100 < total * GENTLE_MEMORY_PERCENT {
                return Pressure::Gentle;
            }
        }
        if self.on_battery == Some(true) || self.other_cpu.is_some_and(|cpu| cpu >= BUSY_CPU_PERCENT) {
            return Pressure::Gentle;
        }
        Pressure::Normal
    }
}

/// The limits to use under `pressure`: never more than `base`.
pub(crate) fn limit(base: Resources, pressure: Pressure) -> Resources {
    if pressure == Pressure::Normal {
        return base;
    }
    let low = Resources::of(ResourceProfile::Low);
    let mut r = base;
    r.file_batch = r.file_batch.min(low.file_batch);
    r.chunk_batch = r.chunk_batch.min(low.chunk_batch);
    let low_files = low.parallel_files.unwrap_or(2);
    let low_bytes = low.inflight_bytes.unwrap_or(8 * MIB);
    r.parallel_files = Some(r.parallel_files.map_or(low_files, |n| n.min(low_files)));
    r.inflight_bytes = Some(r.inflight_bytes.map_or(low_bytes, |b| b.min(low_bytes)));
    r.trim_each_batch = true;
    if pressure == Pressure::Critical {
        r.file_batch = (r.file_batch / 4).max(8);
        r.parallel_files = Some(1);
        r.inflight_bytes = r.inflight_bytes.map(|b| (b / 4).max(MIB));
    }
    r
}

/// Samples the machine between batches.
pub(crate) struct Throttle {
    enabled: bool,
    system: sysinfo::System,
    pid: Option<sysinfo::Pid>,
    sampled: Option<(Instant, Pressure)>,
    battery: Option<(Instant, Option<bool>)>,
    /// The last pressure that changed the limits, to log changes once.
    reported: Pressure,
}

impl Throttle {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            system: sysinfo::System::new(),
            pid: sysinfo::get_current_pid().ok(),
            sampled: None,
            battery: None,
            reported: Pressure::Normal,
        }
    }

    /// The pressure now, from a reading at most [`SAMPLE_EVERY`] old.
    pub(crate) fn pressure(&mut self) -> Pressure {
        if !self.enabled {
            return Pressure::Normal;
        }
        if let Some((at, pressure)) = self.sampled
            && at.elapsed() < SAMPLE_EVERY
        {
            return pressure;
        }
        let pressure = self.sample().pressure();
        self.sampled = Some((Instant::now(), pressure));
        if pressure != self.reported {
            tracing::info!(?pressure, "indexing adapts to the machine");
            self.reported = pressure;
        }
        pressure
    }

    /// The limits to use for the next batch. Under critical memory pressure,
    /// first waits up to [`MAX_PAUSE`] for memory to come back.
    pub(crate) async fn next_batch(&mut self, base: Resources) -> Resources {
        let mut pressure = self.pressure();
        let started = Instant::now();
        while pressure == Pressure::Critical && started.elapsed() < MAX_PAUSE {
            tokio::time::sleep(PAUSE_STEP).await;
            self.sampled = None;
            pressure = self.pressure();
        }
        limit(base, pressure)
    }

    fn sample(&mut self) -> Sample {
        self.system.refresh_memory();
        let (mut available, mut total) = (self.system.available_memory(), self.system.total_memory());
        // A container's limit is what counts, where there is one.
        if let Some(cgroup) = self.system.cgroup_limits()
            && cgroup.total_memory > 0
            && cgroup.total_memory < total
        {
            (available, total) = (cgroup.free_memory, cgroup.total_memory);
        }
        self.system.refresh_cpu_usage();
        let cores = self.system.cpus().len().max(1) as f32;
        let global = self.system.global_cpu_usage();
        let own = self.pid.and_then(|pid| {
            let refresh = sysinfo::ProcessRefreshKind::nothing().with_cpu();
            self.system.refresh_processes_specifics(sysinfo::ProcessesToUpdate::Some(&[pid]), false, refresh);
            self.system.process(pid).map(sysinfo::Process::cpu_usage)
        });
        // The first CPU reading has nothing to compare with and reads 0.
        let other_cpu = (global > 0.0).then(|| (global - own.unwrap_or(0.0) / cores).max(0.0));
        let on_battery = match self.battery {
            Some((at, state)) if at.elapsed() < BATTERY_EVERY => state,
            _ => {
                let state = on_battery();
                self.battery = Some((Instant::now(), state));
                state
            }
        };
        Sample {
            available_memory: (total > 0).then_some(available),
            total_memory: (total > 0).then_some(total),
            other_cpu,
            on_battery,
        }
    }
}

/// Whether the machine runs on battery. `None`: cannot tell (a desktop, a
/// server, or a platform without the information).
pub(crate) fn on_battery() -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        linux_on_battery(std::path::Path::new("/sys/class/power_supply"))
    }
    #[cfg(target_os = "macos")]
    {
        macos_on_battery()
    }
    #[cfg(windows)]
    {
        windows_on_battery()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

/// On battery when a battery discharges and no mains or USB supply is online.
#[cfg(any(target_os = "linux", test))]
fn linux_on_battery(dir: &std::path::Path) -> Option<bool> {
    let read = |path: std::path::PathBuf| std::fs::read_to_string(path).ok().map(|s| s.trim().to_owned());
    let mut discharging = false;
    let mut seen_battery = false;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        match read(path.join("type")).as_deref() {
            Some("Battery") => {
                seen_battery = true;
                discharging |= read(path.join("status")).as_deref() == Some("Discharging");
            }
            Some("Mains" | "USB") if read(path.join("online")).as_deref() == Some("1") => return Some(false),
            _ => {}
        }
    }
    seen_battery.then_some(discharging)
}

/// Asks IOKit which source powers the machine. No process is started: a
/// child forked while another thread holds the index lock would keep that
/// lock open for a moment (it broke a test that reopens an index at once).
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_on_battery() -> Option<bool> {
    use std::ffi::{CStr, c_char, c_void};

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> *const c_void;
        fn IOPSGetProvidingPowerSourceType(snapshot: *const c_void) -> *const c_void;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
        fn CFStringGetCString(string: *const c_void, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
    }
    const UTF8: u32 = 0x0800_0100;

    // SAFETY: a Copy call; the snapshot is released below and the string it
    // returns (owned by the snapshot) is copied before that.
    unsafe {
        let snapshot = IOPSCopyPowerSourcesInfo();
        if snapshot.is_null() {
            return None;
        }
        let kind = IOPSGetProvidingPowerSourceType(snapshot);
        let mut buffer = [0 as c_char; 64];
        let copied = !kind.is_null() && CFStringGetCString(kind, buffer.as_mut_ptr(), buffer.len() as isize, UTF8) != 0;
        let name = copied.then(|| CStr::from_ptr(buffer.as_ptr()).to_string_lossy().into_owned());
        CFRelease(snapshot);
        match name.as_deref() {
            Some("Battery Power") => Some(true),
            Some("AC Power") => Some(false),
            _ => None,
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_on_battery() -> Option<bool> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    // SAFETY: the structure is plain data that the call fills in.
    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: a valid pointer to a structure of the right type.
    if unsafe { GetSystemPowerStatus(&mut status) } == 0 {
        return None;
    }
    match status.ACLineStatus {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * MIB;

    fn memory(available: u64, total: u64) -> Sample {
        Sample { available_memory: Some(available), total_memory: Some(total), ..Sample::default() }
    }

    #[test]
    fn what_cannot_be_read_counts_as_no_pressure() {
        assert_eq!(Sample::default().pressure(), Pressure::Normal);
    }

    #[test]
    fn pressure_follows_memory_cpu_and_battery() {
        assert_eq!(memory(8 * GIB, 16 * GIB).pressure(), Pressure::Normal);
        assert_eq!(memory(2 * GIB, 16 * GIB).pressure(), Pressure::Gentle);
        assert_eq!(memory(512 * MIB, 16 * GIB).pressure(), Pressure::Critical);
        assert_eq!(memory(200 * MIB, 2 * GIB).pressure(), Pressure::Critical);
        let busy = Sample { other_cpu: Some(90.0), ..memory(8 * GIB, 16 * GIB) };
        assert_eq!(busy.pressure(), Pressure::Gentle);
        let idle = Sample { other_cpu: Some(10.0), on_battery: Some(false), ..memory(8 * GIB, 16 * GIB) };
        assert_eq!(idle.pressure(), Pressure::Normal);
        let battery = Sample { on_battery: Some(true), ..memory(8 * GIB, 16 * GIB) };
        assert_eq!(battery.pressure(), Pressure::Gentle);
    }

    #[test]
    fn limits_only_ever_shrink() {
        for profile in [ResourceProfile::Low, ResourceProfile::Balanced, ResourceProfile::Fast] {
            let base = Resources::of(profile);
            assert_eq!(limit(base, Pressure::Normal), base);
            let mut previous = base;
            for pressure in [Pressure::Gentle, Pressure::Critical] {
                let r = limit(base, pressure);
                assert!(r.file_batch <= previous.file_batch && r.file_batch >= 1, "{profile:?} {pressure:?}");
                assert!(r.chunk_batch <= previous.chunk_batch);
                assert!(r.parallel_files.unwrap() <= previous.parallel_files.unwrap_or(usize::MAX));
                assert!(r.inflight_bytes.unwrap() <= previous.inflight_bytes.unwrap_or(u64::MAX));
                previous = r;
            }
        }
        let gentle = limit(Resources::of(ResourceProfile::Balanced), Pressure::Gentle);
        let low = Resources::of(ResourceProfile::Low);
        assert_eq!(
            (gentle.file_batch, gentle.parallel_files, gentle.inflight_bytes),
            (low.file_batch, low.parallel_files, low.inflight_bytes)
        );
    }

    #[test]
    fn battery_is_read_from_power_supplies() {
        let dir = tempfile::tempdir().unwrap();
        let supply = |name: &str, kind: &str, file: &str, value: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("type"), format!("{kind}\n")).unwrap();
            std::fs::write(path.join(file), format!("{value}\n")).unwrap();
        };
        assert_eq!(linux_on_battery(dir.path()), None, "a desktop has no battery");
        supply("BAT0", "Battery", "status", "Discharging");
        assert_eq!(linux_on_battery(dir.path()), Some(true));
        supply("AC", "Mains", "online", "1");
        assert_eq!(linux_on_battery(dir.path()), Some(false));
        supply("AC", "Mains", "online", "0");
        supply("BAT0", "Battery", "status", "Charging");
        assert_eq!(linux_on_battery(dir.path()), Some(false));
    }

    #[test]
    fn a_disabled_throttle_never_presses() {
        assert_eq!(Throttle::new(false).pressure(), Pressure::Normal);
    }

    #[test]
    fn the_machine_can_be_sampled_here() {
        // Whatever this machine reads, sampling must not fail or panic.
        let _ = Throttle::new(true).pressure();
    }
}
