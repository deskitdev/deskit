//! What the processor is doing beyond its overall load: the load average,
//! how its time divides between programs and the system, and, on a machine
//! with more than one kind of core, which cores are which.
//!
//! - Load average: `getloadavg` on macOS (the figures `sysctl vm.loadavg`
//!   prints), `/proc/loadavg` on Linux. Windows has no load average.
//! - Time split: on Linux the `cpu` line of `/proc/stat`, compared between
//!   two samples. On macOS the system keeps these counters where only a
//!   system call reaches them, so its own `iostat` measures them over one
//!   second, for a monitor that lasts only: a report taken once leaves the
//!   split out rather than wait for it. Not read on Windows.
//! - Core kinds: on macOS, `sysctl hw` gives the kinds and how many cores
//!   each has (`hw.nperflevels`, `hw.perflevelN.name`,
//!   `hw.perflevelN.logicalcpu`, which Apple documents), and the device tree
//!   in `ioreg` marks each processor's cluster `E` or `P`. On Linux, the
//!   `cpus` file of the `cpu_core` and `cpu_atom` units the kernel registers
//!   on Intel processors with both kinds of core. Other machines report no
//!   kinds.

use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::program;

const SYSCTL: &str = "/usr/sbin/sysctl";
const IOREG: &str = "/usr/sbin/ioreg";
const IOSTAT: &str = "/usr/sbin/iostat";
const PROC_LOADAVG: &str = "/proc/loadavg";
const PROC_STAT: &str = "/proc/stat";
const SYS_DEVICES: &str = "/sys/devices";

/// How many processes, on average, were running or waiting to run.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct LoadAverage {
    pub one: f64,
    pub five: f64,
    pub fifteen: f64,
}

/// How the processor's time divided, as shares of all of it, 0–100.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct CpuTime {
    /// Running programs.
    pub user_percent: f32,
    /// Running the system itself on their behalf.
    pub system_percent: f32,
    pub idle_percent: f32,
}

/// One kind of core on a machine that has more than one.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CoreKind {
    /// `Performance` or `Efficiency`.
    pub name: String,
    /// How many cores of this kind the system reports.
    pub cores: usize,
    /// Which entries of `per_core_percent` are this kind. Empty when the
    /// system does not say which cores are which.
    pub core_indexes: Vec<usize>,
    /// Average load across this kind's cores, 0–100. `None` when the system
    /// does not say which cores they are.
    pub usage_percent: Option<f32>,
}

/// The load average, where the system keeps one.
pub(super) fn load_average() -> Option<LoadAverage> {
    // Read directly on Linux: sysinfo puts zeros in place of figures
    // missing from the file.
    if cfg!(target_os = "linux") {
        parse_loadavg(&fs::read_to_string(PROC_LOADAVG).ok()?)
    } else {
        // Windows has no such figure, and says so with an error.
        let load = sysinfo::System::load_average().ok()?;
        plausible_load(load.one, load.five, load.fifteen)
    }
}

/// `/proc/loadavg`, as proc(5) documents it: `0.20 0.18 0.12 1/80 11206`.
pub(super) fn parse_loadavg(text: &str) -> Option<LoadAverage> {
    let mut fields = text.split_whitespace();
    let mut next = || fields.next()?.parse::<f64>().ok();
    plausible_load(next()?, next()?, next()?)
}

fn plausible_load(one: f64, five: f64, fifteen: f64) -> Option<LoadAverage> {
    [one, five, fifteen]
        .iter()
        .all(|load| load.is_finite() && *load >= 0.0)
        .then_some(LoadAverage { one, five, fifteen })
}

/// The kernel's counters of processor time since it started, summed over
/// every core, in its own ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Ticks {
    user: u64,
    system: u64,
    idle: u64,
    total: u64,
}

pub(super) fn read_ticks() -> Option<Ticks> {
    if cfg!(target_os = "linux") {
        parse_proc_stat(&fs::read_to_string(PROC_STAT).ok()?)
    } else {
        None
    }
}

/// The `cpu` line of `/proc/stat`, as proc(5) documents it: user, nice,
/// system, idle, iowait, irq, softirq, steal, guest, guest_nice. Older
/// kernels stop after fewer. Guest time is already counted in user and
/// nice, so it is not added again.
pub(super) fn parse_proc_stat(text: &str) -> Option<Ticks> {
    let line = text
        .lines()
        .find(|line| line.split_whitespace().next() == Some("cpu"))?;
    let values: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .map(|value| value.parse().ok())
        .collect::<Option<_>>()?;
    if values.len() < 4 {
        return None;
    }
    let at = |index: usize| values.get(index).copied().unwrap_or(0);
    // Niced programs are programs, interrupts are the system at work, and
    // waiting for a disk is time the processor had nothing to run.
    let user = at(0) + at(1);
    let system = at(2) + at(5) + at(6);
    let idle = at(3) + at(4);
    // Time a virtual machine's host gave to others belongs to none of the
    // three, so on such a machine they add up to less than 100.
    let total = user + system + idle + at(7);
    Some(Ticks {
        user,
        system,
        idle,
        total,
    })
}

/// The split over the time between two readings of the counters. `None`
/// when no time passed or a counter went backwards, as happens when a core
/// is switched off.
pub(super) fn split(before: Ticks, after: Ticks) -> Option<CpuTime> {
    let total = after.total.checked_sub(before.total)?;
    if total == 0 {
        return None;
    }
    let share = |now: u64, then: u64| {
        let ticks = now.checked_sub(then)?;
        Some((ticks as f64 / total as f64 * 100.0) as f32)
    };
    Some(CpuTime {
        user_percent: share(after.user, before.user)?,
        system_percent: share(after.system, before.system)?,
        idle_percent: share(after.idle, before.idle)?,
    })
}

/// The split as macOS's `iostat` measures it over one second.
pub(super) fn read_time_with_iostat() -> Option<CpuTime> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let args = ["-n", "0", "-c", "2", "-w", "1"];
    let ran = program::run(IOSTAT, &args, None, program::LIMIT).ok()?;
    if !ran.success {
        return None;
    }
    parse_iostat(&ran.stdout)
}

/// What `iostat -n 0 -c 2 -w 1` prints:
///
/// ```text
///       cpu    load average
///  us sy id   1m   5m   15m
///   5  4 91  4.34 4.12 3.67
///  47  6 47  4.79 4.22 3.71
/// ```
///
/// The first line of figures covers the whole time since the system
/// started, so only a later one is a measurement of now.
pub(super) fn parse_iostat(text: &str) -> Option<CpuTime> {
    let lines: Vec<Vec<&str>> = text
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    let header = lines
        .iter()
        .position(|words| ["us", "sy", "id"].iter().all(|name| words.contains(name)))?;
    let names = &lines[header];
    let rows: Vec<&Vec<&str>> = lines[header + 1..]
        .iter()
        .filter(|words| words.len() == names.len())
        .collect();
    if rows.len() < 2 {
        return None;
    }
    let last = rows.last()?;
    let column = |name: &str| {
        let index = names.iter().position(|word| *word == name)?;
        let value = last[index].parse::<f32>().ok()?;
        (0.0..=100.0).contains(&value).then_some(value)
    };
    Some(CpuTime {
        user_percent: column("us")?,
        system_percent: column("sy")?,
        idle_percent: column("id")?,
    })
}

/// One kind of core as the system describes it, before it is matched to
/// the per-core loads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Kind {
    name: String,
    cores: usize,
    /// The system's own numbers for these cores. Empty when it does not
    /// say which cores they are.
    ids: Vec<usize>,
}

/// The kinds of core this machine has. Empty on a machine with one kind
/// and where the system does not say. They do not change while it runs,
/// so this is read once.
pub(super) fn read_kinds() -> Vec<Kind> {
    if cfg!(target_os = "macos") {
        let Ok(hw) = program::run(SYSCTL, &["hw"], None, program::LIMIT) else {
            return Vec::new();
        };
        let kinds = parse_perflevels(&hw.stdout);
        if kinds.is_empty() {
            return kinds;
        }
        let args = [
            "-p",
            "IODeviceTree",
            "-r",
            "-k",
            "cluster-type",
            "-d",
            "1",
            "-w0",
        ];
        let clusters = program::run(IOREG, &args, None, program::LIMIT)
            .map(|tree| parse_clusters(&tree.stdout))
            .unwrap_or_default();
        assign_clusters(kinds, &clusters)
    } else if cfg!(target_os = "linux") {
        read_hybrid_units(Path::new(SYS_DEVICES))
    } else {
        Vec::new()
    }
}

/// The performance levels in what `sysctl hw` prints, as
/// `hw.perflevel0.name: Performance` and `hw.perflevel0.logicalcpu: 10`,
/// level 0 being the fastest. Fewer than two levels is one kind of core,
/// which is nothing to tell apart.
pub(super) fn parse_perflevels(text: &str) -> Vec<Kind> {
    let value = |key: &str| {
        text.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name.trim() == key).then(|| value.trim())
        })
    };
    let Some(levels) = value("hw.nperflevels").and_then(|n| n.parse::<usize>().ok()) else {
        return Vec::new();
    };
    if levels < 2 {
        return Vec::new();
    }
    (0..levels)
        .map(|level| {
            let name = value(&format!("hw.perflevel{level}.name"))?;
            let cores = value(&format!("hw.perflevel{level}.logicalcpu"))?
                .parse::<usize>()
                .ok()?;
            (!name.is_empty() && cores > 0).then(|| Kind {
                name: name.to_string(),
                cores,
                ids: Vec::new(),
            })
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

/// Each processor in what `ioreg -p IODeviceTree -r -k cluster-type`
/// prints: its `logical-cpu-id` and the `cluster-type` of the cluster it
/// sits in. The entry's own name (`cpu10@200`) is not its number.
pub(super) fn parse_clusters(text: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    for entry in text.split("+-o ").skip(1) {
        let property = |key: &str| {
            entry.lines().find_map(|line| {
                let rest = line.trim_start().strip_prefix('"')?;
                let (name, value) = rest.split_once("\" = ")?;
                (name == key).then(|| value.trim())
            })
        };
        let id = property("logical-cpu-id").and_then(|id| id.parse::<usize>().ok());
        // Printed as data holding a string: <"E">.
        let kind = property("cluster-type")
            .and_then(|value| value.strip_prefix("<\"")?.strip_suffix("\">"))
            .filter(|kind| !kind.is_empty());
        if let (Some(id), Some(kind)) = (id, kind) {
            found.push((id, kind.to_string()));
        }
    }
    found
}

/// Gives each kind its processors. A cluster's type is the first letter of
/// the kind's name: on an M4 Pro, work the system keeps to the efficiency
/// cores loaded exactly the processors marked `E`, and ordinary work the
/// ones marked `P`. Anything that does not fit (a letter no kind starts
/// with, two kinds with one letter, a count that differs from the one
/// `sysctl` gives, a processor listed twice) leaves every kind without its
/// processors rather than half matched.
pub(super) fn assign_clusters(kinds: Vec<Kind>, clusters: &[(usize, String)]) -> Vec<Kind> {
    let letter = |kind: &Kind| kind.name.chars().next().map(|c| c.to_ascii_uppercase());
    let letters: Vec<Option<char>> = kinds.iter().map(letter).collect();
    let distinct = letters
        .iter()
        .enumerate()
        .all(|(index, own)| own.is_some() && !letters[..index].contains(own));
    let all_known = clusters.iter().all(|(_, kind)| {
        let mut chars = kind.chars();
        let first = chars.next().map(|c| c.to_ascii_uppercase());
        chars.next().is_none() && letters.contains(&first)
    });
    let mut ids: Vec<usize> = clusters.iter().map(|(id, _)| *id).collect();
    ids.sort_unstable();
    ids.dedup();
    let unique = ids.len() == clusters.len();

    let matched: Vec<Kind> = kinds
        .iter()
        .map(|kind| Kind {
            ids: clusters
                .iter()
                .filter(|(_, cluster)| cluster.chars().next() == letter(kind))
                .map(|(id, _)| *id)
                .collect(),
            ..kind.clone()
        })
        .collect();
    let counts_agree = matched.iter().all(|kind| kind.ids.len() == kind.cores);
    if distinct && all_known && unique && counts_agree && !clusters.is_empty() {
        matched
    } else {
        log::debug!(
            "the processors' cluster types do not match the core kinds; leaving which is which out"
        );
        kinds
    }
}

/// The two units Linux registers on Intel processors with both kinds of
/// core, each with a `cpus` file listing its cores (`0-15`, `16-23`), as
/// the kernel's perf documentation for these processors describes.
pub(super) fn read_hybrid_units(devices: &Path) -> Vec<Kind> {
    let list = |unit: &str| {
        let text = fs::read_to_string(devices.join(unit).join("cpus")).ok()?;
        parse_cpu_list(&text).filter(|ids| !ids.is_empty())
    };
    let (Some(performance), Some(efficiency)) = (list("cpu_core"), list("cpu_atom")) else {
        return Vec::new();
    };
    [("Performance", performance), ("Efficiency", efficiency)]
        .into_iter()
        .map(|(name, ids)| Kind {
            name: name.to_string(),
            cores: ids.len(),
            ids,
        })
        .collect()
}

/// The kernel's list of cores: numbers and ranges separated by commas,
/// such as `0-3,8,10-11`.
pub(super) fn parse_cpu_list(text: &str) -> Option<Vec<usize>> {
    let text = text.trim();
    if text.is_empty() {
        return Some(Vec::new());
    }
    let mut ids = Vec::new();
    for part in text.split(',') {
        match part.split_once('-') {
            Some((first, last)) => {
                let (first, last) = (first.parse::<usize>().ok()?, last.parse::<usize>().ok()?);
                if first > last {
                    return None;
                }
                ids.extend(first..=last);
            }
            None => ids.push(part.parse().ok()?),
        }
    }
    Some(ids)
}

/// The system's number for the core at each position of the per-core
/// loads. On Linux the loads are named after the kernel's numbers (`cpu4`),
/// which skip a core that is switched off. On macOS they are in the
/// system's own order, which is the device tree's `logical-cpu-id`: work
/// kept to the efficiency cores loaded exactly the positions the tree marks
/// `E`.
pub(super) fn core_ids<'a>(names: impl Iterator<Item = &'a str>) -> Vec<Option<usize>> {
    names
        .enumerate()
        .map(|(position, name)| {
            if cfg!(target_os = "linux") {
                name.strip_prefix("cpu")?.parse().ok()
            } else {
                Some(position)
            }
        })
        .collect()
}

/// The kinds with their average load. Which cores are which is kept only
/// when every core is in exactly one kind; otherwise each kind has its
/// count and nothing more.
pub(super) fn kinds(kinds: &[Kind], ids: &[Option<usize>], per_core: &[f32]) -> Vec<CoreKind> {
    let position = |id: usize| ids.iter().position(|own| *own == Some(id));
    let placed: Option<Vec<Vec<usize>>> = kinds
        .iter()
        .map(|kind| {
            if kind.ids.is_empty() {
                return None;
            }
            kind.ids.iter().map(|id| position(*id)).collect()
        })
        .collect();
    let placed = placed.filter(|placed| {
        let mut all: Vec<usize> = placed.concat();
        let listed = all.len();
        all.sort_unstable();
        all.dedup();
        listed == all.len() && all.len() == per_core.len()
    });
    kinds
        .iter()
        .enumerate()
        .map(|(index, kind)| {
            let core_indexes = placed
                .as_ref()
                .map(|placed| placed[index].clone())
                .unwrap_or_default();
            let usage_percent = (!core_indexes.is_empty()).then(|| {
                let sum: f32 = core_indexes.iter().map(|at| per_core[*at]).sum();
                sum / core_indexes.len() as f32
            });
            CoreKind {
                name: kind.name.clone(),
                cores: kind.cores,
                core_indexes,
                usage_percent,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `sysctl hw` on a MacBook Pro with an M4 Pro (macOS 26), only the
    /// lines about processors kept.
    const SYSCTL_M4_PRO: &str = include_str!("fixtures/sysctl-hw-m4-pro.txt");
    /// `ioreg -p IODeviceTree -r -k cluster-type -d 1 -w0` on the same
    /// machine, each processor's entry cut to a few of its properties.
    const IOREG_CPUS_M4_PRO: &str = include_str!("fixtures/ioreg-cpus-m4-pro.txt");
    /// `iostat -n 0 -c 2 -w 1` on the same machine while seven of its
    /// fourteen cores ran a loop that makes no system calls.
    const IOSTAT_M4_PRO: &str = include_str!("fixtures/iostat-m4-pro.txt");

    fn kind(name: &str, cores: usize, ids: &[usize]) -> Kind {
        Kind {
            name: name.to_string(),
            cores,
            ids: ids.to_vec(),
        }
    }

    #[test]
    fn reads_the_load_average_linux_documents_and_nothing_less() {
        assert_eq!(
            parse_loadavg("0.20 0.18 0.12 1/80 11206\n"),
            Some(LoadAverage {
                one: 0.20,
                five: 0.18,
                fifteen: 0.12
            })
        );
        for text in [
            "",
            "0.20 0.18",
            "0.20 x 0.12 1/80 1",
            "-1 0 0 1/1 1",
            "NaN 1 1",
        ] {
            assert_eq!(parse_loadavg(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_time_split_is_the_change_in_the_counters_between_two_readings() {
        // user nice system idle iowait irq softirq steal guest guest_nice
        let before = parse_proc_stat(
            "cpu  1000 0 500 8000 100 0 0 0 0 0\ncpu0 1000 0 500 8000 100 0 0 0 0 0\n",
        )
        .unwrap();
        let after = parse_proc_stat(
            "cpu  1500 100 700 8500 100 50 50 0 40 0\ncpu0 1500 100 700 8500 100 50 50 0 40 0\nintr 1\n",
        )
        .unwrap();
        // 600 user, 300 system, 500 idle out of 1400.
        let time = split(before, after).unwrap();
        assert!((time.user_percent - 42.857).abs() < 0.01, "{time:?}");
        assert!((time.system_percent - 21.428).abs() < 0.01, "{time:?}");
        assert!((time.idle_percent - 35.714).abs() < 0.01, "{time:?}");

        // A virtual machine's stolen time is in none of the three.
        let stolen = parse_proc_stat("cpu 100 0 100 700 0 0 0 100\n").unwrap();
        let start = parse_proc_stat("cpu 0 0 0 0 0 0 0 0\n").unwrap();
        let time = split(start, stolen).unwrap();
        assert_eq!(
            (time.user_percent, time.system_percent, time.idle_percent),
            (10.0, 10.0, 70.0)
        );

        // An old kernel's four columns are enough.
        assert!(parse_proc_stat("cpu 1 2 3 4\n").is_some());
        // No time passed, or a counter went back: no figures.
        assert_eq!(split(after, after), None);
        assert_eq!(split(after, before), None);
        for text in ["", "cpu 1 2 3\n", "cpu0 1 2 3 4\n", "cpu 1 x 3 4\n"] {
            assert_eq!(parse_proc_stat(text), None, "{text:?}");
        }
    }

    #[test]
    fn reads_the_split_iostat_measured_and_not_the_one_since_startup() {
        assert_eq!(
            parse_iostat(IOSTAT_M4_PRO),
            Some(CpuTime {
                user_percent: 47.0,
                system_percent: 6.0,
                idle_percent: 47.0,
            })
        );
        let since_startup_only =
            "      cpu    load average\n us sy id   1m   5m   15m\n  5  4 91  4.34 4.12 3.67\n";
        for text in [
            since_startup_only,
            "",
            "iostat: wait time is < 1\n",
            "      cpu\n us sy id\n  5  4 91\n 400  4 91\n",
        ] {
            assert_eq!(parse_iostat(text), None, "{text:?}");
        }
    }

    #[test]
    fn reads_the_kinds_of_core_this_mac_reports_and_which_is_which() {
        let levels = parse_perflevels(SYSCTL_M4_PRO);
        assert_eq!(
            levels,
            [kind("Performance", 10, &[]), kind("Efficiency", 4, &[])]
        );
        let clusters = parse_clusters(IOREG_CPUS_M4_PRO);
        assert_eq!(clusters.len(), 14);
        // The entry named cpu10@200 is processor 9.
        assert!(clusters.contains(&(9, "P".to_string())));
        assert_eq!(
            assign_clusters(levels, &clusters),
            [
                kind("Performance", 10, &[4, 5, 6, 7, 8, 9, 10, 11, 12, 13]),
                kind("Efficiency", 4, &[0, 1, 2, 3]),
            ]
        );
    }

    #[test]
    fn a_mac_with_one_kind_of_core_or_a_tree_that_does_not_fit_is_not_matched_up() {
        // An Intel Mac has no performance levels; one level is one kind.
        assert!(parse_perflevels("hw.ncpu: 8\nhw.physicalcpu: 4\n").is_empty());
        assert!(
            parse_perflevels(
                "hw.nperflevels: 1\nhw.perflevel0.name: Performance\nhw.perflevel0.logicalcpu: 8\n"
            )
            .is_empty()
        );
        // A level it says it has but does not describe.
        assert!(
            parse_perflevels(
                "hw.nperflevels: 2\nhw.perflevel0.name: Performance\nhw.perflevel0.logicalcpu: 8\n"
            )
            .is_empty()
        );

        let levels = || vec![kind("Performance", 2, &[]), kind("Efficiency", 2, &[])];
        let cluster = |id: usize, kind: &str| (id, kind.to_string());
        let fits = [
            cluster(0, "E"),
            cluster(1, "E"),
            cluster(2, "P"),
            cluster(3, "P"),
        ];
        assert_eq!(
            assign_clusters(levels(), &fits),
            [
                kind("Performance", 2, &[2, 3]),
                kind("Efficiency", 2, &[0, 1])
            ]
        );
        for clusters in [
            // A type no kind starts with.
            vec![
                cluster(0, "E"),
                cluster(1, "E"),
                cluster(2, "P"),
                cluster(3, "S"),
            ],
            // Counts that differ from what sysctl says.
            vec![
                cluster(0, "E"),
                cluster(1, "P"),
                cluster(2, "P"),
                cluster(3, "P"),
            ],
            // One processor listed twice.
            vec![
                cluster(0, "E"),
                cluster(0, "E"),
                cluster(2, "P"),
                cluster(3, "P"),
            ],
            // Nothing in the tree.
            vec![],
        ] {
            assert_eq!(
                assign_clusters(levels(), &clusters),
                levels(),
                "{clusters:?}"
            );
        }
        // Two kinds that would share a letter.
        let alike = vec![kind("Performance", 2, &[]), kind("Power", 2, &[])];
        assert_eq!(assign_clusters(alike.clone(), &fits), alike);
    }

    #[test]
    fn reads_an_intel_hybrid_processor_from_the_units_linux_registers() {
        let dir = tempfile::tempdir().unwrap();
        let unit = |name: &str, cpus: &str| {
            fs::create_dir_all(dir.path().join(name)).unwrap();
            fs::write(dir.path().join(name).join("cpus"), cpus).unwrap();
        };
        assert!(read_hybrid_units(dir.path()).is_empty());
        unit("cpu_core", "0-15\n");
        // One unit alone is not two kinds.
        assert!(read_hybrid_units(dir.path()).is_empty());
        unit("cpu_atom", "16-23\n");
        assert_eq!(
            read_hybrid_units(dir.path()),
            [
                kind("Performance", 16, &(0..16).collect::<Vec<_>>()),
                kind("Efficiency", 8, &(16..24).collect::<Vec<_>>()),
            ]
        );
        unit("cpu_atom", "\n");
        assert!(read_hybrid_units(dir.path()).is_empty());

        assert_eq!(
            parse_cpu_list("0-3,8,10-11\n"),
            Some(vec![0, 1, 2, 3, 8, 10, 11])
        );
        assert_eq!(parse_cpu_list("5"), Some(vec![5]));
        for text in ["3-1", "a", "1,,2", "1-"] {
            assert_eq!(parse_cpu_list(text), None, "{text:?}");
        }
    }

    #[test]
    fn each_kind_gets_its_cores_average_only_when_every_core_is_placed() {
        let found = [
            kind("Performance", 2, &[2, 3]),
            kind("Efficiency", 2, &[0, 1]),
        ];
        let ids = [Some(0), Some(1), Some(2), Some(3)];
        let per_core = [90.0, 70.0, 10.0, 20.0];
        assert_eq!(
            kinds(&found, &ids, &per_core),
            [
                CoreKind {
                    name: "Performance".into(),
                    cores: 2,
                    core_indexes: vec![2, 3],
                    usage_percent: Some(15.0),
                },
                CoreKind {
                    name: "Efficiency".into(),
                    cores: 2,
                    core_indexes: vec![0, 1],
                    usage_percent: Some(80.0),
                },
            ]
        );
        // Linux numbers that skip a core that is switched off.
        let linux = [kind("Performance", 2, &[0, 1]), kind("Efficiency", 1, &[3])];
        let placed = kinds(&linux, &[Some(0), Some(1), Some(3)], &[50.0, 30.0, 5.0]);
        assert_eq!(placed[1].core_indexes, [2]);
        assert_eq!(placed[1].usage_percent, Some(5.0));

        let counts_only = |found: &[Kind], ids: &[Option<usize>], per_core: &[f32]| {
            kinds(found, ids, per_core)
                .iter()
                .all(|kind| kind.core_indexes.is_empty() && kind.usage_percent.is_none())
        };
        // Which is which not known.
        let unknown = [kind("Performance", 2, &[]), kind("Efficiency", 2, &[])];
        assert!(counts_only(&unknown, &ids, &per_core));
        // A core in no kind, a core the loads do not have, a core in two.
        assert!(counts_only(
            &[kind("Performance", 2, &[2, 3]), kind("Efficiency", 1, &[0])],
            &ids,
            &per_core
        ));
        assert!(counts_only(
            &[
                kind("Performance", 2, &[2, 9]),
                kind("Efficiency", 2, &[0, 1])
            ],
            &ids,
            &per_core
        ));
        assert!(counts_only(
            &[
                kind("Performance", 3, &[1, 2, 3]),
                kind("Efficiency", 2, &[0, 1])
            ],
            &ids,
            &per_core
        ));
        // A name the kernel's numbers could not be read from.
        assert!(counts_only(
            &found,
            &[Some(0), None, Some(2), Some(3)],
            &per_core
        ));
        assert!(kinds(&[], &ids, &per_core).is_empty());
    }

    #[test]
    fn per_core_numbers_come_from_the_names_on_linux_and_the_order_elsewhere() {
        let ids = core_ids(["cpu0", "cpu2", "x"].into_iter());
        if cfg!(target_os = "linux") {
            assert_eq!(ids, [Some(0), Some(2), None]);
        } else {
            assert_eq!(ids, [Some(0), Some(1), Some(2)]);
        }
    }
}
