//! System health: one-off snapshots and continuous sampling.

use std::cmp::Ordering;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use serde::Serialize;
use sysinfo::{Disks, MINIMUM_CPU_UPDATE_INTERVAL, Networks, ProcessesToUpdate, System};

use crate::{Error, Result};

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub host: Host,
    pub cpu: Cpu,
    pub memory: Memory,
    pub disks: Vec<Disk>,
    /// Busiest interface first.
    pub networks: Vec<Network>,
    pub process_count: usize,
    pub top_processes: Vec<Process>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Host {
    pub name: Option<String>,
    pub os: Option<String>,
    pub os_version: Option<String>,
    pub kernel_version: Option<String>,
    pub arch: String,
    pub uptime_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Cpu {
    pub brand: String,
    pub cores: usize,
    /// Average load across all cores, 0–100.
    pub usage_percent: f32,
    pub per_core_percent: Vec<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Memory {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Disk {
    pub name: String,
    pub mount_point: String,
    pub file_system: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub used_bytes: u64,
    pub removable: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Network {
    pub interface: String,
    /// Totals since boot.
    pub received_bytes: u64,
    pub transmitted_bytes: u64,
    /// Rate over the last sampling interval.
    pub received_bytes_per_sec: u64,
    pub transmitted_bytes_per_sec: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Process {
    pub pid: u32,
    pub name: String,
    /// Percent of a single core, so a busy multi-threaded process can exceed 100.
    pub cpu_percent: f32,
    pub memory_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProcessSort {
    #[default]
    Cpu,
    Memory,
}

/// Keeps OS handles open so repeated samples are cheap and rates (CPU load,
/// network speed) can be computed from the change since the previous sample.
pub struct Monitor {
    sys: System,
    networks: Networks,
    disks: Disks,
    last_sample: Instant,
}

impl Monitor {
    /// The first [`sample`](Self::sample) should be taken at least
    /// [`MIN_SAMPLE_INTERVAL`] after this returns, otherwise CPU load reads as zero.
    pub fn new() -> Result<Self> {
        Ok(Self {
            sys: System::new_all()?,
            networks: Networks::new_with_refreshed_list()?,
            disks: Disks::new_with_refreshed_list()?,
            last_sample: Instant::now(),
        })
    }

    pub fn sample(&mut self, top_processes: usize, sort: ProcessSort) -> Snapshot {
        let elapsed = self.last_sample.elapsed().as_secs_f64().max(0.001);
        self.last_sample = Instant::now();

        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.sys.refresh_processes(ProcessesToUpdate::All, true);
        self.networks.refresh(true);
        self.disks.refresh(true);

        let per_sec = |bytes: u64| (bytes as f64 / elapsed) as u64;

        let cpus = self.sys.cpus();
        let cpu = Cpu {
            brand: cpus
                .first()
                .map(|c| c.brand().trim().to_string())
                .unwrap_or_default(),
            cores: cpus.len(),
            usage_percent: self.sys.global_cpu_usage(),
            per_core_percent: cpus.iter().map(|c| c.usage()).collect(),
        };

        let memory = Memory {
            total_bytes: self.sys.total_memory(),
            used_bytes: self.sys.used_memory(),
            available_bytes: self.sys.available_memory(),
            swap_total_bytes: self.sys.total_swap(),
            swap_used_bytes: self.sys.used_swap(),
        };

        let disks = self
            .disks
            .iter()
            .map(|d| {
                let total = d.total_space();
                let available = d.available_space();
                Disk {
                    name: d.name().to_string_lossy().into_owned(),
                    mount_point: d.mount_point().to_string_lossy().into_owned(),
                    file_system: d.file_system().to_string_lossy().into_owned(),
                    total_bytes: total,
                    available_bytes: available,
                    used_bytes: total.saturating_sub(available),
                    removable: d.is_removable(),
                }
            })
            .filter(|d| d.total_bytes > 0 && !is_internal_volume(&d.mount_point))
            .collect();

        let mut networks: Vec<Network> = self
            .networks
            .iter()
            .map(|(name, data)| Network {
                interface: name.to_string_lossy().into_owned(),
                received_bytes: data.total_received(),
                transmitted_bytes: data.total_transmitted(),
                received_bytes_per_sec: per_sec(data.received()),
                transmitted_bytes_per_sec: per_sec(data.transmitted()),
            })
            .filter(|n| n.received_bytes > 0 || n.transmitted_bytes > 0)
            .collect();
        networks.sort_by(|a, b| {
            let rate = |n: &Network| n.received_bytes_per_sec + n.transmitted_bytes_per_sec;
            let total = |n: &Network| n.received_bytes + n.transmitted_bytes;
            rate(b)
                .cmp(&rate(a))
                .then(total(b).cmp(&total(a)))
                .then_with(|| a.interface.cmp(&b.interface))
        });

        let own_pid = std::process::id();
        let mut processes: Vec<Process> = self
            .sys
            .processes()
            .values()
            // Threads show up as separate entries on Linux; keep real processes only.
            .filter(|p| p.thread_kind().is_none())
            // Sampling makes this process look busy for a moment; that is noise.
            .filter(|p| p.pid().as_u32() != own_pid)
            .map(|p| Process {
                pid: p.pid().as_u32(),
                name: p.name().to_string_lossy().into_owned(),
                cpu_percent: p.cpu_usage(),
                memory_bytes: p.memory(),
            })
            .collect();
        let process_count = processes.len();
        let by_cpu = |a: &Process, b: &Process| {
            b.cpu_percent
                .partial_cmp(&a.cpu_percent)
                .unwrap_or(Ordering::Equal)
        };
        let by_memory = |a: &Process, b: &Process| b.memory_bytes.cmp(&a.memory_bytes);
        match sort {
            ProcessSort::Cpu => processes.sort_by(|a, b| by_cpu(a, b).then(by_memory(a, b))),
            ProcessSort::Memory => processes.sort_by(|a, b| by_memory(a, b).then(by_cpu(a, b))),
        }
        processes.truncate(top_processes);

        Snapshot {
            host: Host {
                name: System::host_name().ok(),
                os: System::name().ok(),
                os_version: System::os_version().ok(),
                kernel_version: System::kernel_version().ok(),
                arch: System::cpu_arch(),
                uptime_secs: System::uptime().ok(),
            },
            cpu,
            memory,
            disks,
            networks,
            process_count,
            top_processes: processes,
        }
    }
}

/// Shortest gap between two samples that still yields a meaningful CPU reading.
pub const MIN_SAMPLE_INTERVAL: std::time::Duration = MINIMUM_CPU_UPDATE_INTERVAL;

/// Collects a single snapshot. Blocks for a fraction of a second because CPU
/// load and network speed are measured as a change between two samples.
pub fn snapshot(top_processes: usize) -> Result<Snapshot> {
    let mut monitor = Monitor::new()?;
    std::thread::sleep(MIN_SAMPLE_INTERVAL);
    Ok(monitor.sample(top_processes, ProcessSort::Cpu))
}

/// How often [`watch`] samples when the caller does not say. The dashboard
/// refreshes every second for a person watching it; a stream that is logged
/// or fed to a program is read less closely, and at this pace an hour is
/// 1,800 lines.
pub const WATCH_INTERVAL: Duration = Duration::from_secs(2);

/// The longest gap [`watch`] accepts, so that a mistyped number is refused
/// instead of sleeping for years.
const WATCH_INTERVAL_MAX: Duration = Duration::from_secs(86_400);

/// Turns a number of seconds into a sampling interval for [`watch`].
///
/// Anything shorter than [`MIN_SAMPLE_INTERVAL`] is refused: CPU load is
/// the change between two readings of the system's counters, and closer
/// together than that the system has nothing new to report, so the figures
/// would be wrong rather than fresh.
pub fn watch_interval(seconds: f64) -> Result<Duration> {
    let allowed = MIN_SAMPLE_INTERVAL.as_secs_f64()..=WATCH_INTERVAL_MAX.as_secs_f64();
    if !seconds.is_finite() || !allowed.contains(&seconds) {
        return Err(Error::InvalidInterval {
            least: MIN_SAMPLE_INTERVAL.as_secs_f64(),
            most: WATCH_INTERVAL_MAX.as_secs(),
        });
    }
    Ok(Duration::from_secs_f64(seconds))
}

/// Samples the system every `interval` and hands each snapshot to
/// `on_sample`, until that says to stop.
///
/// The first snapshot comes after [`MIN_SAMPLE_INTERVAL`], exactly as
/// [`snapshot`] takes it, so its CPU load and network speeds are real
/// measurements over that short window and not zeros. Every later one
/// covers the interval since the one before.
pub fn watch(
    top_processes: usize,
    interval: Duration,
    on_sample: &mut dyn FnMut(&Snapshot) -> ControlFlow<()>,
) -> Result<()> {
    let mut monitor = Monitor::new()?;
    let mut due = Instant::now() + MIN_SAMPLE_INTERVAL;
    loop {
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let snap = monitor.sample(top_processes, ProcessSort::Cpu);
        if on_sample(&snap).is_break() {
            return Ok(());
        }
        // Counted from when the sample was due, not from when handling it
        // finished, so the pace does not drift. A reader that falls behind
        // gets the next sample at once and the pace starts again from there.
        due = (due + interval).max(Instant::now());
    }
}

/// The program file of every running process that reveals one.
pub fn running_programs() -> Result<Vec<std::path::PathBuf>> {
    let mut sys = System::new()?;
    sys.refresh_processes(ProcessesToUpdate::All, true);
    Ok(sys
        .processes()
        .values()
        .filter_map(|process| process.exe().map(std::path::Path::to_path_buf))
        .collect())
}

/// The disk that holds `path`, for showing free space next to an action that
/// changes it. `None` when no mounted disk contains the path.
pub fn disk_for(path: &std::path::Path) -> Result<Option<Disk>> {
    let disks = Disks::new_with_refreshed_list()?;
    Ok(disks
        .iter()
        .filter(|d| d.total_space() > 0 && path.starts_with(d.mount_point()))
        // The deepest mount point containing the path is the one it lives on.
        .max_by_key(|d| d.mount_point().components().count())
        .map(|d| {
            let total = d.total_space();
            let available = d.available_space();
            Disk {
                name: d.name().to_string_lossy().into_owned(),
                mount_point: d.mount_point().to_string_lossy().into_owned(),
                file_system: d.file_system().to_string_lossy().into_owned(),
                total_bytes: total,
                available_bytes: available,
                used_bytes: total.saturating_sub(available),
                removable: d.is_removable(),
            }
        }))
}

/// macOS exposes the system and data halves of the boot volume, plus several
/// helper volumes, as separate mounts that all report the same space.
fn is_internal_volume(mount_point: &str) -> bool {
    cfg!(target_os = "macos") && mount_point.starts_with("/System/Volumes/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_reports_sane_values() {
        let snap = snapshot(3).unwrap();
        assert!(snap.cpu.cores > 0);
        assert_eq!(snap.cpu.per_core_percent.len(), snap.cpu.cores);
        assert!(snap.memory.total_bytes > 0);
        assert!(snap.memory.used_bytes <= snap.memory.total_bytes);
        assert!(snap.top_processes.len() <= 3);
        assert!(snap.process_count >= snap.top_processes.len());
        assert!(snap.disks.iter().all(|d| d.used_bytes <= d.total_bytes));
    }

    #[test]
    fn watching_hands_over_samples_at_the_pace_asked_for_until_told_to_stop() {
        let interval = watch_interval(0.25).unwrap();
        let started = Instant::now();
        let mut times = Vec::new();
        watch(2, interval, &mut |snap| {
            assert!(snap.cpu.cores > 0 && snap.top_processes.len() <= 2);
            times.push(started.elapsed());
            if times.len() == 3 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap();
        assert_eq!(times.len(), 3);
        // The first comes as soon as a reading means something, the rest
        // an interval apart.
        assert!(times[0] >= MIN_SAMPLE_INTERVAL && times[0] < interval * 3);
        assert!(times[2] >= MIN_SAMPLE_INTERVAL + interval * 2);
    }

    #[test]
    fn intervals_too_short_to_measure_or_not_numbers_are_refused() {
        assert_eq!(watch_interval(2.0).unwrap(), Duration::from_secs(2));
        assert_eq!(watch_interval(0.5).unwrap(), Duration::from_millis(500));
        assert_eq!(
            watch_interval(MIN_SAMPLE_INTERVAL.as_secs_f64()).unwrap(),
            MIN_SAMPLE_INTERVAL
        );
        assert!(watch_interval(86_400.0).is_ok());
        for bad in [0.0, -1.0, 0.01, 86_401.0, f64::NAN, f64::INFINITY] {
            let error = watch_interval(bad).unwrap_err().to_string();
            assert!(error.contains("--interval"), "{bad}: {error}");
        }
        assert!(WATCH_INTERVAL >= MIN_SAMPLE_INTERVAL);
    }

    #[test]
    fn finds_the_disk_holding_a_path() {
        let here = std::env::current_dir().unwrap();
        let disk = disk_for(&here)
            .unwrap()
            .expect("current directory is on a disk");
        assert!(here.starts_with(&disk.mount_point));
        assert!(disk.available_bytes <= disk.total_bytes);
    }

    #[test]
    fn memory_sort_orders_by_memory() {
        let mut monitor = Monitor::new().unwrap();
        let snap = monitor.sample(10, ProcessSort::Memory);
        let sizes: Vec<u64> = snap.top_processes.iter().map(|p| p.memory_bytes).collect();
        assert!(sizes.windows(2).all(|w| w[0] >= w[1]), "{sizes:?}");
    }
}
