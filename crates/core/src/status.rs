//! System health: one-off snapshots and continuous sampling.
//!
//! A reading the system does not give is left out, never filled in: the
//! battery, the temperatures, the disk activity, the load average, the
//! processor's time split and kinds of core, the GPUs and the fans are each
//! absent on a machine that does not report them.

mod battery;
mod cpu;
mod fans;
mod gpu;

use std::cmp::Ordering;
use std::ops::ControlFlow;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::Serialize;
use sysinfo::{
    Components, CpuRefreshKind, Disks, MINIMUM_CPU_UPDATE_INTERVAL, MemoryRefreshKind, Networks,
    ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System, UpdateKind,
};

pub use self::battery::{Battery, BatteryState};
pub use self::cpu::{CoreKind, CpuTime, LoadAverage};
pub use self::fans::Fan;
pub use self::gpu::Gpu;
use crate::{Error, Result};

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub host: Host,
    pub cpu: Cpu,
    pub memory: Memory,
    pub disks: Vec<Disk>,
    /// Reading and writing across every disk over the last sampling
    /// interval. `None` when the system gives no figures.
    pub disk_io: Option<DiskIo>,
    /// Busiest interface first.
    pub networks: Vec<Network>,
    /// `None` on a machine with no battery, and where it cannot be read.
    pub battery: Option<Battery>,
    /// Every temperature the machine reports, under the name the system
    /// gives the sensor. Empty when it reports none.
    pub temperatures: Vec<Temperature>,
    /// Every GPU the system reports something about. Empty when it reports
    /// none.
    pub gpus: Vec<Gpu>,
    /// Every fan whose speed the system gives. Empty when it gives none.
    pub fans: Vec<Fan>,
    pub process_count: usize,
    pub top_processes: Vec<Process>,
}

/// Bytes read and written per second.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DiskIo {
    pub read_bytes_per_sec: u64,
    pub written_bytes_per_sec: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Temperature {
    /// The sensor, as the system names it.
    pub label: String,
    pub celsius: f32,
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
    /// Over the last 1, 5 and 15 minutes. `None` where the system keeps no
    /// load average.
    pub load_average: Option<LoadAverage>,
    /// How the processor's time divided between programs, the system and
    /// idling. `None` where the system does not say.
    pub time: Option<CpuTime>,
    /// On a machine with more than one kind of core, each kind with its
    /// count and, where the system says which cores they are, their load.
    /// Empty otherwise.
    pub kinds: Vec<CoreKind>,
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
    /// Reading and writing on the device this volume is on, over the last
    /// sampling interval. Volumes that share a device show the same figures.
    /// `None` when the system gives none, and outside a sample.
    pub io: Option<DiskIo>,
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
    /// The processor's time counters at the last sample, where the system
    /// lets them be read without starting a tool (Linux).
    ticks: Option<cpu::Ticks>,
    slow: Slow,
}

/// Readings that change slowly or cost more to take, kept between samples.
struct Slow {
    battery: Option<Battery>,
    battery_read: Option<Instant>,
    /// `None` when the system's sensors could not be opened.
    sensors: Option<Components>,
    temperatures: Vec<Temperature>,
    temperatures_read: Option<Instant>,
    /// Each `None` on a system it is never read from, so nothing is started
    /// there only to come back empty.
    gpus: Option<Background<Vec<Gpu>>>,
    fans: Option<Background<Vec<Fan>>>,
    cpu_time: Option<Background<Option<CpuTime>>>,
    kinds: Option<Background<Vec<cpu::Kind>>>,
}

/// A reading taken on a thread of its own, so that a tool that is slow or
/// stuck never holds up a sample: the sample takes whatever has arrived and
/// moves on. A tool that does not answer is stopped after the time limit
/// every tool has, and its reading is then absent.
struct Background<T> {
    read: fn() -> T,
    /// `None` for a reading taken once.
    every: Option<Duration>,
    value: T,
    arrived: bool,
    started: Option<Instant>,
    waiting: Option<mpsc::Receiver<T>>,
}

impl<T: Send + 'static> Background<T> {
    /// Starts the first reading at once.
    fn start(read: fn() -> T, every: Option<Duration>, empty: T) -> Self {
        let mut background = Self {
            read,
            every,
            value: empty,
            arrived: false,
            started: None,
            waiting: None,
        };
        background.begin();
        background
    }

    fn begin(&mut self) {
        let (sender, receiver) = mpsc::channel();
        let read = self.read;
        let thread = std::thread::Builder::new()
            .name("deskit-reading".into())
            .spawn(move || {
                // Nobody is left to tell once the monitor has gone.
                let _ = sender.send(read());
            });
        // A thread that cannot be started leaves the reading as it was,
        // and the next is tried when it is due.
        self.waiting = thread.is_ok().then_some(receiver);
        self.started = Some(Instant::now());
    }

    /// Takes a reading that has arrived, waiting up to `wait` for one under
    /// way, and starts the next when it is due.
    fn poll(&mut self, wait: Duration) {
        if let Some(waiting) = &self.waiting {
            match waiting.recv_timeout(wait) {
                Ok(value) => {
                    self.value = value;
                    self.arrived = true;
                    self.waiting = None;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => self.waiting = None,
            }
        }
        let again = self.every.is_some_and(|every| due(self.started, every));
        if self.waiting.is_none() && again {
            self.begin();
        }
    }

    /// Waits until `deadline` for the first reading, if it has not come.
    fn settle(&mut self, deadline: Instant) {
        if !self.arrived {
            self.poll(deadline.saturating_duration_since(Instant::now()));
        }
    }
}

/// How long a battery reading is kept. On macOS each one starts two of the
/// system's tools, which is too much to do once a second. The charge moves
/// about a percent in a minute or two at its fastest, so half a minute loses
/// nothing but shows a plug going in or out later than the system does.
const BATTERY_EVERY: Duration = Duration::from_secs(30);

/// How long temperature readings are kept. They are read in this process,
/// but on Windows through a query that is slow next to the rest of a sample,
/// and a temperature a few seconds old is still the temperature.
const TEMPERATURES_EVERY: Duration = Duration::from_secs(5);

/// How often the GPUs are read. On macOS each reading starts `ioreg`, about
/// 20 ms of a core, which once a second would cost about as much as the
/// rest of a sample; every 5 seconds it is under half a percent of one
/// core. GPU load moves quickly, so this is a recent figure rather than
/// this second's.
const GPUS_EVERY: Duration = Duration::from_secs(5);

/// How often the fans are read (Linux). Some sensor chips answer slowly,
/// and a fan's speed changes over seconds, as a temperature does.
const FANS_EVERY: Duration = Duration::from_secs(5);

/// How often the processor's time split is measured on macOS, for a
/// monitor that lasts (see [`Use`]). Each measurement is `iostat` watching
/// for one second, so a new one starts at most every 5 seconds and its
/// figures describe the second before it arrived.
const CPU_TIME_EVERY: Duration = Duration::from_secs(5);

/// How long the one-off [`snapshot`] waits for readings taken by a tool
/// that have not come yet. They answer within a few hundredths of a second
/// on an idle machine; the limit is for a busy one. One that has not
/// answered by then is left out of the report rather than holding it up.
const FIRST_READING_WAIT: Duration = Duration::from_secs(2);

/// What the readings are taken for, which decides what is worth starting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Use {
    /// One report, then the monitor is gone ([`snapshot`]). A reading that
    /// takes a tool longer to measure than the rest of the report takes is
    /// left out, and that tool is not started: started and not waited for,
    /// it would go on running after the report, and after the program that
    /// asked for it.
    Once,
    /// Samples taken again and again ([`Monitor::new`], [`watch`], the
    /// dashboard): every reading, each from the first sample after it
    /// arrives.
    Lasting,
}

/// The systems that differ in which readings they take with a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Platform {
    Mac,
    Linux,
    Other,
}

impl Platform {
    fn this() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
}

/// Which readings are taken by a tool on a thread of their own. A reading
/// that is not taken is absent, never zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Readers {
    gpus: bool,
    fans: bool,
    /// On macOS only: `iostat`, which cannot measure over less than a
    /// second. On Linux the split comes from `/proc/stat` without a tool,
    /// over the same window as the CPU load, so it is in a report taken
    /// once as well; Windows gives none.
    cpu_time: bool,
    kinds: bool,
}

impl Readers {
    fn for_use(platform: Platform, used: Use) -> Self {
        let (mac, linux) = (platform == Platform::Mac, platform == Platform::Linux);
        Self {
            gpus: mac || linux,
            fans: linux,
            // A report taken once is otherwise ready in a few tenths of a
            // second; waiting a second for this one would make it about
            // three times as slow.
            cpu_time: mac && used == Use::Lasting,
            kinds: mac || linux,
        }
    }
}

fn due(read: Option<Instant>, every: Duration) -> bool {
    read.is_none_or(|read| read.elapsed() >= every)
}

impl Slow {
    /// Starts the readers asked for, and no other.
    fn new(readers: Readers) -> Self {
        Self {
            battery: None,
            battery_read: None,
            // A machine whose sensors cannot be opened still has
            // everything else to report.
            sensors: Components::new().ok(),
            temperatures: Vec::new(),
            temperatures_read: None,
            gpus: readers
                .gpus
                .then(|| Background::start(gpu::read, Some(GPUS_EVERY), Vec::new())),
            fans: readers
                .fans
                .then(|| Background::start(fans::read, Some(FANS_EVERY), Vec::new())),
            cpu_time: readers
                .cpu_time
                .then(|| Background::start(cpu::read_time_with_iostat, Some(CPU_TIME_EVERY), None)),
            // They do not change while the machine runs.
            kinds: readers
                .kinds
                .then(|| Background::start(cpu::read_kinds, None, Vec::new())),
        }
    }

    /// Waits a little for readings that have not come in yet, for a report
    /// taken once.
    fn settle(&mut self, limit: Duration) {
        let deadline = Instant::now() + limit;
        if let Some(gpus) = &mut self.gpus {
            gpus.settle(deadline);
        }
        if let Some(fans) = &mut self.fans {
            fans.settle(deadline);
        }
        if let Some(time) = &mut self.cpu_time {
            time.settle(deadline);
        }
        if let Some(kinds) = &mut self.kinds {
            kinds.settle(deadline);
        }
    }

    fn refresh(&mut self) {
        if let Some(gpus) = &mut self.gpus {
            gpus.poll(Duration::ZERO);
        }
        if let Some(fans) = &mut self.fans {
            fans.poll(Duration::ZERO);
        }
        if let Some(time) = &mut self.cpu_time {
            time.poll(Duration::ZERO);
        }
        if let Some(kinds) = &mut self.kinds {
            kinds.poll(Duration::ZERO);
        }
        if due(self.battery_read, BATTERY_EVERY) {
            self.battery = battery::read();
            self.battery_read = Some(Instant::now());
        }
        if due(self.temperatures_read, TEMPERATURES_EVERY) {
            if let Some(sensors) = &mut self.sensors {
                sensors.refresh(true);
                self.temperatures = temperatures(
                    sensors
                        .iter()
                        .map(|sensor| (sensor.label(), sensor.temperature())),
                );
            }
            self.temperatures_read = Some(Instant::now());
        }
    }
}

/// What a sensor inside a working computer can read, in °C. A sensor that
/// is switched off answers with a figure far outside this (-9199 was seen
/// on a Mac), and that is a missing reading, not a temperature.
const PLAUSIBLE_CELSIUS: std::ops::RangeInclusive<f32> = -50.0..=200.0;

/// The readings worth keeping from what the sensors gave: those with a
/// name and a value a sensor can really have. Sorted by name so the list
/// reads the same from one sample to the next.
fn temperatures<'a>(readings: impl Iterator<Item = (&'a str, Option<f32>)>) -> Vec<Temperature> {
    let mut list: Vec<Temperature> = readings
        .filter_map(|(label, celsius)| {
            let celsius = celsius.filter(|value| PLAUSIBLE_CELSIUS.contains(value))?;
            let label = label.trim();
            (!label.is_empty()).then(|| Temperature {
                label: label.to_string(),
                celsius,
            })
        })
        .collect();
    list.sort_by(|a, b| a.label.cmp(&b.label).then(a.celsius.total_cmp(&b.celsius)));
    list
}

/// Words in a sensor's name that mean it sits on the processor, across the
/// names the three systems use: `coretemp Package id 0`, `k10temp Tctl`,
/// `PMU tdie1`, `CPU`.
const CPU_SENSOR: &[&str] = &["cpu", "package", "core", "tctl", "tdie"];

/// A few temperatures to show where there is no room for all of them: the
/// processor's first, then the warmest of the rest. Sensors named alike
/// (`PMU tdie1`, `PMU tdie2`) count as one, shown by its warmest reading.
pub fn notable_temperatures(all: &[Temperature], most: usize) -> Vec<&Temperature> {
    let family = |label: &str| {
        label
            .trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ')
            .to_lowercase()
    };
    let on_cpu = |label: &str| {
        let lower = label.to_lowercase();
        CPU_SENSOR.iter().any(|word| lower.contains(word))
    };
    let mut warmest: Vec<&Temperature> = Vec::new();
    for reading in all {
        match warmest
            .iter_mut()
            .find(|kept| family(&kept.label) == family(&reading.label))
        {
            Some(kept) if reading.celsius > kept.celsius => *kept = reading,
            Some(_) => {}
            None => warmest.push(reading),
        }
    }
    warmest.sort_by(|a, b| {
        on_cpu(&b.label)
            .cmp(&on_cpu(&a.label))
            .then(b.celsius.total_cmp(&a.celsius))
            .then_with(|| a.label.cmp(&b.label))
    });
    warmest.truncate(most);
    warmest
}

/// Turns the counters of each disk into rates. A disk whose counters are
/// both zero has not been read by the system at all, which is a missing
/// reading and not an idle disk.
fn disk_rate(usage: sysinfo::DiskUsage, elapsed: f64) -> Option<DiskIo> {
    if usage.total_read_bytes == 0 && usage.total_written_bytes == 0 {
        return None;
    }
    let per_sec = |bytes: u64| (bytes as f64 / elapsed) as u64;
    Some(DiskIo {
        read_bytes_per_sec: per_sec(usage.read_bytes),
        written_bytes_per_sec: per_sec(usage.written_bytes),
    })
}

/// The sum over every device. Volumes on one device each report that
/// device's counters, which would count it several times over, so volumes
/// whose totals since boot agree are taken as one. They are read a moment
/// apart, so "agree" allows a thousandth of difference; two separate
/// devices that close on both counters at once would be counted as one.
fn total_io(usages: &[sysinfo::DiskUsage], elapsed: f64) -> Option<DiskIo> {
    let close = |a: u64, b: u64| a.abs_diff(b) <= a.max(b) / 1_000;
    let mut seen: Vec<(u64, u64)> = Vec::new();
    let mut total: Option<DiskIo> = None;
    for usage in usages {
        let Some(rate) = disk_rate(*usage, elapsed) else {
            continue;
        };
        let device = (usage.total_read_bytes, usage.total_written_bytes);
        if seen
            .iter()
            .any(|(read, written)| close(*read, device.0) && close(*written, device.1))
        {
            continue;
        }
        seen.push(device);
        let sum = total.get_or_insert(DiskIo {
            read_bytes_per_sec: 0,
            written_bytes_per_sec: 0,
        });
        sum.read_bytes_per_sec += rate.read_bytes_per_sec;
        sum.written_bytes_per_sec += rate.written_bytes_per_sec;
    }
    total
}

/// What is read about each process, when the monitor starts and at every
/// sample: what `System::refresh_processes` reads. A sample shows each
/// one's name, load and memory, and on Linux leaves out its threads, which
/// it can tell only once they are read as tasks.
fn processes() -> ProcessRefreshKind {
    ProcessRefreshKind::nothing()
        .with_memory()
        .with_cpu()
        .with_disk_usage()
        .with_exe(UpdateKind::OnlyIfNotSet)
        .with_tasks()
}

impl Monitor {
    /// A monitor for samples taken again and again, which takes every
    /// reading the system gives, the processor's time split on macOS
    /// included (from the first sample after its first one-second
    /// measurement). For one report, use [`snapshot`].
    ///
    /// The first [`sample`](Self::sample) should be taken at least
    /// [`MIN_SAMPLE_INTERVAL`] after this returns, otherwise CPU load reads as zero.
    pub fn new() -> Result<Self> {
        Self::for_use(Use::Lasting)
    }

    fn for_use(used: Use) -> Result<Self> {
        // First, so that the readings taken by the system's tools run while
        // the rest is opened.
        Self::with_slow(Slow::new(Readers::for_use(Platform::this(), used)))
    }

    fn with_slow(slow: Slow) -> Result<Self> {
        // The processes are read as every sample reads them, and no more.
        // Everything about them (their command lines, environments, users
        // and folders) took about 0.47 s of a 0.5 s start on a Mac with 570
        // processes, for nothing a sample shows.
        let first = RefreshKind::nothing()
            .with_memory(MemoryRefreshKind::everything())
            .with_cpu(CpuRefreshKind::everything())
            .with_processes(processes());
        Ok(Self {
            sys: System::new_with_specifics(first)?,
            networks: Networks::new_with_refreshed_list()?,
            disks: Disks::new_with_refreshed_list()?,
            last_sample: Instant::now(),
            ticks: cpu::read_ticks(),
            slow,
        })
    }

    pub fn sample(&mut self, top_processes: usize, sort: ProcessSort) -> Snapshot {
        let elapsed = self.last_sample.elapsed().as_secs_f64().max(0.001);
        self.last_sample = Instant::now();

        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.sys
            .refresh_processes_specifics(ProcessesToUpdate::All, true, processes());
        self.networks.refresh(true);
        self.disks.refresh(true);
        self.slow.refresh();

        let per_sec = |bytes: u64| (bytes as f64 / elapsed) as u64;

        let time = if cfg!(target_os = "linux") {
            let ticks = cpu::read_ticks();
            let time = self
                .ticks
                .zip(ticks)
                .and_then(|(before, after)| cpu::split(before, after));
            self.ticks = ticks;
            time
        } else {
            self.slow.cpu_time.as_ref().and_then(|time| time.value)
        };
        let cpus = self.sys.cpus();
        let per_core_percent: Vec<f32> = cpus.iter().map(|c| c.usage()).collect();
        let kinds = match &self.slow.kinds {
            Some(kinds) => cpu::kinds(
                &kinds.value,
                &cpu::core_ids(cpus.iter().map(|c| c.name())),
                &per_core_percent,
            ),
            None => Vec::new(),
        };
        let cpu = Cpu {
            brand: cpus
                .first()
                .map(|c| c.brand().trim().to_string())
                .unwrap_or_default(),
            cores: cpus.len(),
            usage_percent: self.sys.global_cpu_usage(),
            per_core_percent,
            load_average: cpu::load_average(),
            time,
            kinds,
        };

        let memory = Memory {
            total_bytes: self.sys.total_memory(),
            used_bytes: self.sys.used_memory(),
            available_bytes: self.sys.available_memory(),
            swap_total_bytes: self.sys.total_swap(),
            swap_used_bytes: self.sys.used_swap(),
        };

        let usages: Vec<sysinfo::DiskUsage> = self.disks.iter().map(|d| d.usage()).collect();
        let disk_io = total_io(&usages, elapsed);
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
                    io: disk_rate(d.usage(), elapsed),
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
            disk_io,
            networks,
            battery: self.slow.battery.clone(),
            temperatures: self.slow.temperatures.clone(),
            gpus: self
                .slow
                .gpus
                .as_ref()
                .map(|gpus| gpus.value.clone())
                .unwrap_or_default(),
            fans: self
                .slow
                .fans
                .as_ref()
                .map(|fans| fans.value.clone())
                .unwrap_or_default(),
            process_count,
            top_processes: processes,
        }
    }
}

/// Shortest gap between two samples that still yields a meaningful CPU reading.
pub const MIN_SAMPLE_INTERVAL: std::time::Duration = MINIMUM_CPU_UPDATE_INTERVAL;

/// Collects a single snapshot. Blocks for a fraction of a second because CPU
/// load and network speed are measured as a change between two samples.
///
/// On macOS it leaves the processor's time split out (`cpu.time` is
/// `None`) and does not start `iostat`, which needs a second to measure
/// it: a [`Monitor`] that lasts, as [`watch`] uses, has it. On Linux the
/// split is read from the kernel's counters over the same window as the
/// CPU load, so a snapshot has it; Windows gives none.
pub fn snapshot(top_processes: usize) -> Result<Snapshot> {
    let mut monitor = Monitor::for_use(Use::Once)?;
    std::thread::sleep(MIN_SAMPLE_INTERVAL);
    monitor.slow.settle(FIRST_READING_WAIT);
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
                // A rate needs two readings some time apart.
                io: None,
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
    fn a_snapshot_never_fills_in_what_the_system_did_not_report() {
        let snap = snapshot(1).unwrap();
        // Whatever this machine has, each reading is either a real one or
        // absent. Nothing here depends on it having a battery or sensors.
        if let Some(battery) = &snap.battery {
            assert!((0.0..=100.0).contains(&battery.charge_percent));
            assert!(battery.health_percent.is_none_or(|health| health > 0.0));
            assert!(battery.time_to_empty_secs.is_none_or(|secs| secs > 0));
        }
        for reading in &snap.temperatures {
            assert!(reading.celsius.is_finite() && !reading.label.is_empty());
        }
        if let Some(load) = &snap.cpu.load_average {
            assert!(
                [load.one, load.five, load.fifteen]
                    .iter()
                    .all(|l| *l >= 0.0)
            );
        }
        if let Some(time) = &snap.cpu.time {
            for share in [time.user_percent, time.system_percent, time.idle_percent] {
                assert!((0.0..=100.0).contains(&share), "{time:?}");
            }
        }
        // A report taken once does not wait the second `iostat` needs.
        if cfg!(target_os = "macos") {
            assert_eq!(snap.cpu.time, None);
        }
        for kind in &snap.cpu.kinds {
            assert!(kind.cores > 0 && !kind.name.is_empty());
            assert_eq!(kind.usage_percent.is_some(), !kind.core_indexes.is_empty());
            assert!(kind.core_indexes.iter().all(|at| *at < snap.cpu.cores));
        }
        for gpu in &snap.gpus {
            assert!(
                gpu.usage_percent
                    .is_none_or(|load| (0.0..=100.0).contains(&load))
            );
        }
        let json = serde_json::to_value(&snap).unwrap();
        for key in ["battery", "temperatures", "disk_io", "gpus", "fans"] {
            assert!(json.get(key).is_some(), "{key} is missing from the shape");
        }
        for key in ["load_average", "time", "kinds"] {
            assert!(json["cpu"].get(key).is_some(), "cpu.{key} is missing");
        }
        assert!(json["temperatures"].is_array());
        assert!(json["gpus"].is_array() && json["fans"].is_array());
        assert!(
            json["disks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|d| d.get("io").is_some())
        );
    }

    #[test]
    fn slow_readings_are_kept_between_samples() {
        assert!(due(None, BATTERY_EVERY));
        assert!(!due(Some(Instant::now()), BATTERY_EVERY));
        assert!(due(Some(Instant::now()), Duration::ZERO));
        // Far slower than the dashboard samples, or it would start the
        // system's tools about as often as not caching at all.
        assert!(BATTERY_EVERY >= Duration::from_secs(10));
        assert!(TEMPERATURES_EVERY >= Duration::from_secs(1));

        let mut monitor = Monitor::new().unwrap();
        monitor.sample(1, ProcessSort::Cpu);
        let read = monitor.slow.battery_read;
        assert!(read.is_some());
        monitor.sample(1, ProcessSort::Cpu);
        monitor.sample(1, ProcessSort::Cpu);
        assert_eq!(monitor.slow.battery_read, read);
    }

    #[test]
    fn a_reading_on_its_own_thread_never_holds_up_a_sample() {
        // Slow enough that a sample which waited for it would show it.
        fn slow() -> u32 {
            std::thread::sleep(Duration::from_millis(300));
            7
        }
        let mut background = Background::start(slow, Some(Duration::from_secs(60)), 0);
        background.poll(Duration::ZERO);
        assert_eq!((background.value, background.arrived), (0, false));
        assert!(background.waiting.is_some());
        // A report taken once waits for it, up to a limit.
        background.settle(Instant::now() + Duration::from_secs(30));
        assert_eq!((background.value, background.arrived), (7, true));
        // Not due again for a minute, so nothing new is started.
        background.poll(Duration::ZERO);
        assert!(background.waiting.is_none());

        // Due at once: a new reading starts while the last value is kept.
        fn quick() -> u32 {
            3
        }
        let mut again = Background::start(quick, Some(Duration::ZERO), 0);
        again.settle(Instant::now() + Duration::from_secs(30));
        assert_eq!(again.value, 3);
        again.poll(Duration::ZERO);
        assert!(again.waiting.is_some());
        assert_eq!(again.value, 3);

        // Read once: never started a second time.
        let mut once = Background::start(quick, None, 0);
        once.settle(Instant::now() + Duration::from_secs(30));
        let started = once.started;
        once.poll(Duration::ZERO);
        once.poll(Duration::ZERO);
        assert!(once.waiting.is_none());
        assert_eq!(once.started, started);
        // A settle that has run out of time does not wait.
        let mut late = Background::start(slow, None, 0);
        late.settle(Instant::now());
        assert!(!late.arrived);

        // Tools are slow next to a sample, so none is due every second.
        for every in [GPUS_EVERY, FANS_EVERY, CPU_TIME_EVERY] {
            assert!(every >= Duration::from_secs(2));
        }
        // A stuck tool is left out of a report taken once before its own
        // time limit would stop it.
        assert!(FIRST_READING_WAIT < crate::program::LIMIT);
    }

    const NO_READERS: Readers = Readers {
        gpus: false,
        fans: false,
        cpu_time: false,
        kinds: false,
    };

    #[test]
    fn a_report_taken_once_starts_no_iostat_and_a_lasting_monitor_does() {
        let platforms = [Platform::Mac, Platform::Linux, Platform::Other];
        for platform in platforms {
            let once = Readers::for_use(platform, Use::Once);
            let lasting = Readers::for_use(platform, Use::Lasting);
            assert!(!once.cpu_time, "{platform:?}");
            // Nothing else is left out of a report taken once.
            assert_eq!(
                once,
                Readers {
                    cpu_time: false,
                    ..lasting
                },
                "{platform:?}"
            );
        }
        let mac = |used| Readers::for_use(Platform::Mac, used);
        assert_eq!(
            mac(Use::Lasting),
            Readers {
                gpus: true,
                fans: false,
                cpu_time: true,
                kinds: true,
            }
        );
        // The GPUs and which core is which still come in a report taken once.
        assert!(mac(Use::Once).gpus && mac(Use::Once).kinds);
        // Linux needs no tool for the split: it reads the kernel's counters
        // over the same window as the CPU load, in a report taken once too.
        assert!(!Readers::for_use(Platform::Linux, Use::Lasting).cpu_time);
        assert_eq!(Readers::for_use(Platform::Other, Use::Lasting), NO_READERS);

        // The readers started are exactly those asked for.
        let slow = Slow::new(NO_READERS);
        assert!(slow.cpu_time.is_none() && slow.gpus.is_none());
        assert!(slow.fans.is_none() && slow.kinds.is_none());
    }

    #[test]
    fn a_lasting_monitor_shows_the_time_split_from_the_first_sample_after_it_arrives() {
        use std::sync::atomic::{AtomicBool, Ordering};

        // Stands in for `iostat`, and answers only when told to.
        static MEASURED: AtomicBool = AtomicBool::new(false);
        fn measure() -> Option<CpuTime> {
            while !MEASURED.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Some(CpuTime {
                user_percent: 47.0,
                system_percent: 6.0,
                idle_percent: 47.0,
            })
        }
        let mut slow = Slow::new(NO_READERS);
        slow.cpu_time = Some(Background::start(measure, Some(CPU_TIME_EVERY), None));
        let mut monitor = Monitor::with_slow(slow).unwrap();
        let first = monitor.sample(1, ProcessSort::Cpu);
        MEASURED.store(true, Ordering::SeqCst);
        monitor.slow.settle(Duration::from_secs(30));
        let second = monitor.sample(1, ProcessSort::Cpu);
        // On Linux the split comes from the kernel's counters instead.
        if !cfg!(target_os = "linux") {
            assert_eq!(first.cpu.time, None);
            assert_eq!(second.cpu.time, measure());
        }
    }

    fn reading(label: &str, celsius: f32) -> Temperature {
        Temperature {
            label: label.to_string(),
            celsius,
        }
    }

    #[test]
    fn temperatures_keep_only_real_readings_under_the_systems_own_names() {
        let list = temperatures(
            [
                ("PMU tdie2", Some(48.5)),
                ("PMU tdie1", Some(51.0)),
                ("NAND CH0 temp", Some(33.25)),
                ("gas gauge battery", None),
                ("broken", Some(f32::NAN)),
                ("PMU tdev1", Some(-9199.4)),
                ("melted", Some(4000.0)),
                ("  ", Some(40.0)),
                ("acpitz temp1 ", Some(27.8)),
            ]
            .into_iter(),
        );
        assert_eq!(
            list,
            [
                reading("NAND CH0 temp", 33.25),
                reading("PMU tdie1", 51.0),
                reading("PMU tdie2", 48.5),
                reading("acpitz temp1", 27.8),
            ]
        );
        assert!(temperatures(std::iter::empty()).is_empty());
    }

    #[test]
    fn the_few_temperatures_shown_start_with_the_processor() {
        let mac = [
            reading("NAND CH0 temp", 61.0),
            reading("PMU tdev1", 40.0),
            reading("PMU tdev2", 44.0),
            reading("PMU tdie1", 50.0),
            reading("PMU tdie10", 58.5),
            reading("PMU tdie2", 55.0),
            reading("gas gauge battery", 31.0),
        ];
        let labels = |list: Vec<&Temperature>| -> Vec<(String, f32)> {
            list.iter().map(|t| (t.label.clone(), t.celsius)).collect()
        };
        assert_eq!(
            labels(notable_temperatures(&mac, 3)),
            [
                ("PMU tdie10".to_string(), 58.5),
                ("NAND CH0 temp".to_string(), 61.0),
                ("PMU tdev2".to_string(), 44.0),
            ]
        );
        let linux = [
            reading("acpitz temp1", 27.8),
            reading("coretemp Core 0", 52.0),
            reading("coretemp Core 1", 49.0),
            reading("coretemp Package id 0", 54.0),
            reading("nvme Composite", 38.0),
        ];
        assert_eq!(
            labels(notable_temperatures(&linux, 2)),
            [
                ("coretemp Package id 0".to_string(), 54.0),
                ("coretemp Core 0".to_string(), 52.0),
            ]
        );
        assert_eq!(notable_temperatures(&linux, 9).len(), 4);
        assert!(notable_temperatures(&[], 3).is_empty());
        assert!(notable_temperatures(&linux, 0).is_empty());
    }

    #[test]
    fn disk_activity_is_a_rate_and_missing_counters_are_not_idle() {
        let usage =
            |read: u64, written: u64, total_read: u64, total_written: u64| sysinfo::DiskUsage {
                read_bytes: read,
                written_bytes: written,
                total_read_bytes: total_read,
                total_written_bytes: total_written,
            };
        let rate = |read, written| {
            Some(DiskIo {
                read_bytes_per_sec: read,
                written_bytes_per_sec: written,
            })
        };
        assert_eq!(
            disk_rate(usage(1_000, 500, 9_000, 7_000), 0.5),
            rate(2_000, 1_000)
        );
        // Idle since the last sample is a reading of zero.
        assert_eq!(disk_rate(usage(0, 0, 9_000, 7_000), 1.0), rate(0, 0));
        // Never counted at all is no reading.
        assert_eq!(disk_rate(usage(0, 0, 0, 0), 1.0), None);

        // Two volumes of one device read a moment apart, a second device,
        // and one unread.
        let all = [
            usage(1_000, 500, 9_000_000, 7_000_000),
            usage(1_000, 500, 9_000_400, 7_000_000),
            usage(300, 0, 4_000_000, 100_000),
            usage(0, 0, 0, 0),
        ];
        assert_eq!(total_io(&all, 1.0), rate(1_300, 500));
        assert_eq!(total_io(&[usage(0, 0, 0, 0)], 1.0), None);
        assert_eq!(total_io(&[], 1.0), None);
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
        // The first comes once a reading means something, the rest an
        // interval apart. Only lower bounds are checked: how long a sample
        // takes depends on how busy the machine is.
        assert!(times[0] >= MIN_SAMPLE_INTERVAL);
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
