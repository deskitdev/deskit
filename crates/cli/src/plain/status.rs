//! The one-shot `dkit status` report.

use std::fmt::Write;

use deskit_core::format;
use deskit_core::status::{Battery, BatteryState, DiskIo, Snapshot, notable_temperatures};

use super::{Style, columns, fraction};

const METER: usize = 20;
const INTERFACES_SHOWN: usize = 4;
/// The report has room for a few; `--json` has them all.
const TEMPERATURES_SHOWN: usize = 3;

/// What the battery is doing, in the words a person would use. Shared with
/// the dashboard so both say the same thing.
pub fn battery_facts(battery: &Battery) -> Vec<String> {
    let mut facts = vec![format!("{:.0}%", battery.charge_percent)];
    let doing = match (battery.state, battery.on_mains) {
        (BatteryState::Charging, _) => Some("charging"),
        (BatteryState::Discharging, _) => Some("on battery"),
        (BatteryState::Full, _) => Some("full, on mains"),
        (BatteryState::NotCharging, _) => Some("on mains, not charging"),
        (BatteryState::Unknown, Some(true)) => Some("on mains"),
        (BatteryState::Unknown, Some(false)) => Some("on battery"),
        (BatteryState::Unknown, None) => None,
    };
    facts.extend(doing.map(str::to_string));
    if let Some(secs) = battery.time_to_empty_secs {
        facts.push(format!("{} left", format::duration(secs)));
    }
    if let Some(secs) = battery.time_to_full_secs {
        facts.push(format!("{} to full", format::duration(secs)));
    }
    facts
}

/// What the battery says about its wear: figures, with no verdict on them.
pub fn battery_wear(battery: &Battery) -> Vec<String> {
    let mut facts = Vec::new();
    if let Some(cycles) = battery.cycle_count {
        facts.push(super::plural(u64::from(cycles), "cycle", "cycles"));
    }
    if let Some(health) = battery.health_percent {
        facts.push(format!("full charge is {health:.0}% of design capacity"));
    }
    facts
}

/// `read 16.3 KB/s · write 560 KB/s`.
pub fn disk_io_text(io: &DiskIo) -> String {
    format!(
        "read {}/s · write {}/s",
        format::bytes(io.read_bytes_per_sec),
        format::bytes(io.written_bytes_per_sec)
    )
}

/// `PMU tdie6 38°C`, each under the name the system gives the sensor.
pub fn temperature_facts(s: &Snapshot, most: usize) -> Vec<String> {
    notable_temperatures(&s.temperatures, most)
        .iter()
        .map(|reading| format!("{} {:.0}°C", reading.label, reading.celsius))
        .collect()
}

/// A labelled row of facts joined with ` · `, continued on further lines
/// under the first fact when they do not fit the width.
fn facts_row(o: &mut String, label: &str, facts: &[String], style: Style) {
    const LEAD: usize = 10;
    let room = style.width.saturating_sub(LEAD);
    let mut lines: Vec<String> = Vec::new();
    for fact in facts {
        let fact = super::squeeze(fact, room);
        match lines.last_mut() {
            Some(line) if columns(line) + 3 + columns(&fact) <= room => {
                line.push_str(" · ");
                line.push_str(&fact);
            }
            _ => lines.push(fact),
        }
    }
    for (index, line) in lines.iter().enumerate() {
        let label = if index == 0 { label } else { "" };
        let _ = writeln!(
            o,
            "  {}{}",
            style.bold(&format!("{label:<8}")),
            style.dim(line)
        );
    }
}

pub fn render(s: &Snapshot, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;

    let host = &s.host;
    let mut facts = format!(
        "  {} {} · {}",
        host.os.as_deref().unwrap_or("unknown OS"),
        host.os_version.as_deref().unwrap_or(""),
        host.arch
    );
    if let Some(secs) = host.uptime_secs {
        let _ = write!(facts, " · up {}", format::duration(secs));
    }
    let _ = writeln!(
        o,
        "\n  {}{}\n",
        style.title(host.name.as_deref().unwrap_or("This machine")),
        style.dim(&facts)
    );

    let mut usage = |label: &str, used: f64, detail: String| {
        let _ = writeln!(
            o,
            "  {}  {}  {}  {}",
            style.bold(&format!("{label:<6}")),
            style.meter(used, METER),
            style.level(used, &format!("{:>5.1}%", used * 100.0)),
            style.dim(&detail)
        );
    };
    usage(
        "CPU",
        f64::from(s.cpu.usage_percent) / 100.0,
        format!("{} · {} cores", s.cpu.brand, s.cpu.cores),
    );
    usage(
        "Memory",
        fraction(s.memory.used_bytes, s.memory.total_bytes),
        format!(
            "{} of {}",
            format::bytes(s.memory.used_bytes),
            format::bytes(s.memory.total_bytes)
        ),
    );
    if s.memory.swap_total_bytes > 0 {
        usage(
            "Swap",
            fraction(s.memory.swap_used_bytes, s.memory.swap_total_bytes),
            format!(
                "{} of {}",
                format::bytes(s.memory.swap_used_bytes),
                format::bytes(s.memory.swap_total_bytes)
            ),
        );
    }

    let temperatures = temperature_facts(s, TEMPERATURES_SHOWN);
    if !temperatures.is_empty() {
        facts_row(o, "Temp", &temperatures, style);
    }
    if let Some(battery) = &s.battery {
        let mut facts = battery_facts(battery);
        facts.extend(battery_wear(battery));
        facts_row(o, "Battery", &facts, style);
    }

    if !s.disks.is_empty() {
        let activity = s
            .disk_io
            .as_ref()
            .map(|io| format!(" · {}", disk_io_text(io)));
        let _ = writeln!(
            o,
            "\n  {}{}",
            style.bold("Disks"),
            style.dim(activity.as_deref().unwrap_or_default())
        );
        for d in &s.disks {
            let used = fraction(d.used_bytes, d.total_bytes);
            let _ = writeln!(
                o,
                "  {}  {}  {:>9} free {}  {}",
                style.meter(used, METER),
                style.level(used, &format!("{:>5.1}%", used * 100.0)),
                format::bytes(d.available_bytes),
                style.dim(&format!("of {}", format::bytes(d.total_bytes))),
                d.mount_point
            );
        }
    }

    if !s.networks.is_empty() {
        let _ = writeln!(o, "\n  {}", style.bold("Network"));
        // Busiest first; idle tunnel interfaces are only shown in --json.
        for n in s.networks.iter().take(INTERFACES_SHOWN) {
            let _ = writeln!(
                o,
                "  {:<10} {} {:>11}   {} {:>11}   {}",
                n.interface,
                style.title("↓"),
                format!("{}/s", format::bytes(n.received_bytes_per_sec)),
                style.title("↑"),
                format!("{}/s", format::bytes(n.transmitted_bytes_per_sec)),
                style.dim(&format!(
                    "{} in, {} out since boot",
                    format::bytes(n.received_bytes),
                    format::bytes(n.transmitted_bytes)
                ))
            );
        }
    }

    if !s.top_processes.is_empty() {
        let _ = writeln!(
            o,
            "\n  {} {}",
            style.bold("Processes"),
            style.dim(&format!("· busiest of {}", s.process_count))
        );
        let _ = writeln!(
            o,
            "  {}",
            style.dim(&format!(
                "{:>7}  {:>6}  {:>9}  NAME",
                "PID", "CPU %", "MEMORY"
            ))
        );
        for p in &s.top_processes {
            let _ = writeln!(
                o,
                "  {:>7}  {:>6.1}  {:>9}  {}",
                p.pid,
                p.cpu_percent,
                format::bytes(p.memory_bytes),
                p.name
            );
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use deskit_core::status::{Cpu, Disk, Host, Memory, Network, Process, Temperature, snapshot};

    use super::*;

    const GB: u64 = deskit_core::format::BASE.pow(3);

    /// A snapshot with nothing the system may leave out, to add readings to.
    pub(crate) fn bare() -> Snapshot {
        Snapshot {
            host: Host {
                name: Some("studio".into()),
                os: Some("macOS".into()),
                os_version: Some("26.1".into()),
                kernel_version: None,
                arch: "arm64".into(),
                uptime_secs: Some(90_000),
            },
            cpu: Cpu {
                brand: "Example M4".into(),
                cores: 4,
                usage_percent: 12.5,
                per_core_percent: vec![10.0, 20.0, 5.0, 15.0],
            },
            memory: Memory {
                total_bytes: 16 * GB,
                used_bytes: 8 * GB,
                available_bytes: 8 * GB,
                swap_total_bytes: 0,
                swap_used_bytes: 0,
            },
            disks: vec![Disk {
                name: "Disk".into(),
                mount_point: "/".into(),
                file_system: "apfs".into(),
                total_bytes: 500 * GB,
                available_bytes: 200 * GB,
                used_bytes: 300 * GB,
                removable: false,
                io: None,
            }],
            disk_io: None,
            networks: vec![Network {
                interface: "en0".into(),
                received_bytes: GB,
                transmitted_bytes: GB,
                received_bytes_per_sec: 1_000,
                transmitted_bytes_per_sec: 2_000,
            }],
            battery: None,
            temperatures: Vec::new(),
            process_count: 300,
            top_processes: vec![Process {
                pid: 1,
                name: "example".into(),
                cpu_percent: 3.0,
                memory_bytes: GB,
            }],
        }
    }

    pub(crate) fn battery(state: BatteryState) -> Battery {
        Battery {
            charge_percent: 57.4,
            state,
            on_mains: Some(state != BatteryState::Discharging),
            time_to_empty_secs: None,
            time_to_full_secs: None,
            cycle_count: None,
            health_percent: None,
        }
    }

    pub(crate) fn reading(label: &str, celsius: f32) -> Temperature {
        Temperature {
            label: label.into(),
            celsius,
        }
    }

    #[test]
    fn readings_the_system_did_not_give_are_left_out_not_shown_as_zero() {
        let text = render(&bare(), Style::plain());
        for absent in ["Battery", "Temp", "°C", "read ", "cycle"] {
            assert!(!text.contains(absent), "{absent:?} in:\n{text}");
        }
        assert!(text.contains("\n  Disks\n"), "{text}");
    }

    #[test]
    fn battery_temperatures_and_disk_activity_are_stated_as_read() {
        let mut snap = bare();
        snap.battery = Some(Battery {
            time_to_empty_secs: Some(16_140),
            cycle_count: Some(36),
            health_percent: Some(99.79),
            ..battery(BatteryState::Discharging)
        });
        snap.temperatures = vec![
            reading("NAND CH0 temp", 35.2),
            reading("PMU tdie1", 37.1),
            reading("PMU tdie6", 38.4),
            reading("gas gauge battery", 31.0),
            reading("PMU tcal", 51.8),
        ];
        snap.disk_io = Some(DiskIo {
            read_bytes_per_sec: 16 * 1_000,
            written_bytes_per_sec: 0,
        });
        let text = render(&snap, Style::plain());
        for expected in [
            "  Battery 57% · on battery · 4h 29m left · 36 cycles",
            "full charge is 100% of design capacity",
            "  Temp    PMU tdie6 38°C · PMU tcal 52°C · NAND CH0 temp 35°C",
            "  Disks · read ",
            "/s · write 0 B/s",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
        // The rest are in --json; the report does not list every sensor.
        assert!(!text.contains("gas gauge battery"));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");
        assert!(text.lines().all(|l| l == l.trim_end()), "{text:?}");

        // Long sensor names wrap or shorten; nothing runs past the edge.
        snap.temperatures = (0..4)
            .map(|n| {
                reading(
                    &format!("{} sensor {n}", "very long name ".repeat(n + 2)),
                    40.0,
                )
            })
            .collect();
        let text = render(&snap, Style::plain());
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");
    }

    #[test]
    fn each_battery_state_reads_as_what_it_is_with_no_verdict() {
        let facts = |battery: Battery| battery_facts(&battery).join(" · ");
        assert_eq!(
            facts(Battery {
                time_to_full_secs: Some(2_700),
                ..battery(BatteryState::Charging)
            }),
            "57% · charging · 45m to full"
        );
        assert_eq!(facts(battery(BatteryState::Full)), "57% · full, on mains");
        assert_eq!(
            facts(battery(BatteryState::NotCharging)),
            "57% · on mains, not charging"
        );
        assert_eq!(
            facts(battery(BatteryState::Discharging)),
            "57% · on battery"
        );
        assert_eq!(facts(battery(BatteryState::Unknown)), "57% · on mains");
        assert_eq!(
            facts(Battery {
                on_mains: None,
                ..battery(BatteryState::Unknown)
            }),
            "57%"
        );
        assert!(battery_wear(&battery(BatteryState::Full)).is_empty());
        let worn = Battery {
            cycle_count: Some(1),
            health_percent: Some(71.4),
            ..battery(BatteryState::Full)
        };
        assert_eq!(
            battery_wear(&worn),
            ["1 cycle", "full charge is 71% of design capacity"]
        );
    }

    #[test]
    fn report_has_every_section_and_no_colour_when_plain() {
        let snap = snapshot(3).unwrap();
        let text = render(&snap, Style::plain());
        for expected in ["CPU", "Memory", "Disks", "Processes", "PID", "cores"] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
        assert!(!text.contains('\x1b'));
    }
}
