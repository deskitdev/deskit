//! The one-shot `dkit status` report.

use std::fmt::Write;

use deskit_core::format;
use deskit_core::status::Snapshot;

use super::{Style, fraction};

const METER: usize = 20;
const INTERFACES_SHOWN: usize = 4;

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

    if !s.disks.is_empty() {
        let _ = writeln!(o, "\n  {}", style.bold("Disks"));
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
mod tests {
    use deskit_core::status::snapshot;

    use super::*;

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
