//! Live system dashboard.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use anyhow::Result;
use deskit_core::format;
use deskit_core::status::{MIN_SAMPLE_INTERVAL, Monitor, ProcessSort, Snapshot};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Row, Sparkline, Table};
use ratatui::{DefaultTerminal, Frame};

use super::{ACCENT, bar, dim, fraction, hints, is_ctrl_c, level_color, panel};
use crate::plain::status::{
    battery_facts, battery_wear, core_kind_facts, cpu_time_facts, disk_io_text, fan_facts,
    gpu_memory, temperature_facts, wrap_facts,
};

/// How many temperatures the processor panel has room to name.
const TEMPERATURES_SHOWN: usize = 3;

const REFRESH: Duration = Duration::from_secs(1);
const HISTORY: usize = 240;
/// More than fit on any screen; the table shows as many as there is room for.
const PROCESS_ROWS: usize = 60;

pub struct App {
    monitor: Monitor,
    snap: Snapshot,
    sort: ProcessSort,
    cpu_history: VecDeque<u64>,
    net_history: VecDeque<u64>,
}

impl App {
    pub fn new() -> Result<Self> {
        let mut monitor = Monitor::new()?;
        std::thread::sleep(MIN_SAMPLE_INTERVAL);
        let sort = ProcessSort::default();
        let snap = monitor.sample(PROCESS_ROWS, sort);
        let mut app = Self {
            monitor,
            snap,
            sort,
            cpu_history: VecDeque::with_capacity(HISTORY),
            net_history: VecDeque::with_capacity(HISTORY),
        };
        app.record_history();
        Ok(app)
    }

    fn refresh(&mut self) {
        self.snap = self.monitor.sample(PROCESS_ROWS, self.sort);
        self.record_history();
    }

    fn record_history(&mut self) {
        push_capped(
            &mut self.cpu_history,
            self.snap.cpu.usage_percent.round() as u64,
        );
        push_capped(&mut self.net_history, total_rate(&self.snap).0);
    }

    fn set_sort(&mut self, sort: ProcessSort) {
        if self.sort != sort {
            self.sort = sort;
            // Re-sorting needs every process, which only the monitor has.
            self.snap = self.monitor.sample(PROCESS_ROWS, self.sort);
        }
    }
}

fn push_capped(history: &mut VecDeque<u64>, value: u64) {
    if history.len() == HISTORY {
        history.pop_front();
    }
    history.push_back(value);
}

/// Download and upload speed of the busiest interface. Summing interfaces
/// would count VPN traffic twice (once on the tunnel, once on the real link).
fn total_rate(snap: &Snapshot) -> (u64, u64) {
    snap.networks
        .iter()
        .filter(|n| !n.interface.starts_with("lo"))
        .map(|n| (n.received_bytes_per_sec, n.transmitted_bytes_per_sec))
        .max_by_key(|(rx, tx)| rx + tx)
        .unwrap_or((0, 0))
}

pub fn run() -> Result<()> {
    let mut app = App::new()?;
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    let mut last_refresh = Instant::now();
    loop {
        terminal.draw(|frame| draw(frame, app))?;

        let wait = REFRESH.saturating_sub(last_refresh.elapsed());
        if event::poll(wait)?
            && let Event::Key(key) = event::read()?
        {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match key.code {
                _ if is_ctrl_c(&key) => return Ok(()),
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char('c') => app.set_sort(ProcessSort::Cpu),
                KeyCode::Char('m') => app.set_sort(ProcessSort::Memory),
                _ => {}
            }
        }
        if last_refresh.elapsed() >= REFRESH {
            app.refresh();
            last_refresh = Instant::now();
        }
    }
}

/// The lines under the processor's load, wrapped to `width` columns, each
/// group only where the system gives what it shows.
fn cpu_lines(snap: &Snapshot, width: u16) -> Vec<String> {
    let mut sensors = temperature_facts(snap, TEMPERATURES_SHOWN);
    sensors.extend(fan_facts(snap));
    // One column is the space before each line.
    let room = usize::from(width.saturating_sub(1));
    [
        cpu_time_facts(&snap.cpu),
        core_kind_facts(&snap.cpu),
        sensors,
    ]
    .iter()
    .flat_map(|facts| wrap_facts(facts, room))
    .collect()
}

/// Rows inside the processor and memory panels: room for every line they
/// have, and for at least two rows of the load graph.
fn gauge_rows(snap: &Snapshot, cpu_width: u16) -> u16 {
    let cpu = 1 + cpu_lines(snap, cpu_width).len() + 2;
    let memory = 3 + usize::from(snap.memory.swap_total_bytes > 0) + snap.gpus.len();
    cpu.max(memory).max(5) as u16
}

pub fn draw(frame: &mut Frame, app: &App) {
    let snap = &app.snap;
    let disk_rows = snap.disks.len().clamp(1, 5) as u16;
    let halves = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]);
    // The processor panel's width decides how many lines its facts take.
    let [cpu_probe, _] = halves.areas(Rect::new(0, 0, frame.area().width, 1));
    let cpu_width = cpu_probe.width.saturating_sub(2);
    let [header, gauges, storage, processes, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(gauge_rows(snap, cpu_width) + 2),
        Constraint::Length(disk_rows + 2),
        Constraint::Min(4),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    let [cpu_area, memory_area] = halves.areas(gauges);
    let [disk_area, network_area] = halves.areas(storage);

    draw_header(frame, header, snap);
    draw_cpu(frame, cpu_area, app);
    draw_memory(frame, memory_area, snap);
    draw_disks(frame, disk_area, snap);
    draw_network(frame, network_area, app);
    draw_processes(frame, processes, app);
    frame.render_widget(
        Paragraph::new(hints(&[
            ("q", super::leave()),
            ("c", "sort by CPU"),
            ("m", "sort by memory"),
        ])),
        footer,
    );
}

fn draw_header(frame: &mut Frame, area: Rect, snap: &Snapshot) {
    let host = &snap.host;
    let mut spans = vec![
        Span::styled(
            format!(" {}", host.name.as_deref().unwrap_or("this machine")),
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        dim(format!(
            "  {} {} · {}",
            host.os.as_deref().unwrap_or("unknown OS"),
            host.os_version.as_deref().unwrap_or(""),
            host.arch
        )),
    ];
    if let Some(secs) = host.uptime_secs {
        spans.push(dim(format!(" · up {}", format::duration(secs))));
    }
    // Last on the line, so a narrow terminal cuts it before anything else.
    if let Some(battery) = &snap.battery {
        let mut facts = battery_facts(battery);
        facts.extend(battery_wear(battery));
        spans.push(dim(format!(" · battery {}", facts.join(", "))));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// Bar width that leaves room for the text sharing its line.
fn bar_width(area: Rect, reserved: u16) -> usize {
    area.width.saturating_sub(reserved).clamp(6, 40) as usize
}

fn draw_cpu(frame: &mut Frame, area: Rect, app: &App) {
    let cpu = &app.snap.cpu;
    let block = panel(if cpu.brand.is_empty() {
        "CPU".to_string()
    } else {
        format!("CPU · {}", cpu.brand)
    });
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return;
    }
    // The time split, the kinds of core and the sensors each get a line
    // only on a machine that reports them.
    let details = cpu_lines(&app.snap, inner.width);
    let [summary, lines, history] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(details.len() as u16),
        Constraint::Min(0),
    ])
    .areas(inner);
    frame.render_widget(
        Paragraph::new(
            details
                .into_iter()
                .map(|line| Line::from(dim(format!(" {line}"))))
                .collect::<Vec<_>>(),
        ),
        lines,
    );

    let load = f64::from(cpu.usage_percent) / 100.0;
    let color = level_color(load);
    let [filled, empty] = bar(load, bar_width(inner, 22), color);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::raw(" "),
            filled,
            empty,
            Span::styled(
                format!(" {:>5.1}%", cpu.usage_percent),
                Style::new().add_modifier(Modifier::BOLD),
            ),
            dim(format!("  {} cores", cpu.cores)),
        ])),
        summary,
    );
    frame.render_widget(
        Sparkline::default()
            .data(recent(&app.cpu_history, history.width))
            .max(100)
            .style(Style::new().fg(color)),
        history,
    );
}

/// The newest samples that fit in `width` columns, oldest first.
fn recent(history: &VecDeque<u64>, width: u16) -> Vec<u64> {
    let skip = history.len().saturating_sub(width as usize);
    history.iter().skip(skip).copied().collect()
}

fn draw_memory(frame: &mut Frame, area: Rect, snap: &Snapshot) {
    let memory = &snap.memory;
    let block = panel(if snap.gpus.is_empty() {
        "Memory"
    } else {
        "Memory · GPU"
    });
    let inner = block.inner(area);
    let width = bar_width(inner, 36);

    let used = fraction(memory.used_bytes, memory.total_bytes);
    let mut lines = vec![usage_line(
        "RAM ",
        used,
        width,
        memory.used_bytes,
        memory.total_bytes,
    )];
    if memory.swap_total_bytes > 0 {
        lines.push(usage_line(
            "Swap",
            fraction(memory.swap_used_bytes, memory.swap_total_bytes),
            width,
            memory.swap_used_bytes,
            memory.swap_total_bytes,
        ));
    }
    for gpu in &snap.gpus {
        let in_use = gpu_memory(gpu).unwrap_or_default();
        lines.push(match gpu.usage_percent {
            Some(load) => {
                let load = f64::from(load) / 100.0;
                let [filled, empty] = bar(load, width, level_color(load));
                Line::from(vec![
                    dim(" GPU  "),
                    filled,
                    empty,
                    Span::styled(
                        format!(" {:>5.1}%", load * 100.0),
                        Style::new().add_modifier(Modifier::BOLD),
                    ),
                    dim(format!("  {in_use}")),
                ])
            }
            None => Line::from(dim(format!(" GPU  {in_use}"))),
        });
    }
    lines.push(Line::default());
    lines.push(Line::from(dim(format!(
        " {} available",
        format::bytes(memory.available_bytes)
    ))));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn usage_line(label: &str, used: f64, width: usize, used_bytes: u64, total: u64) -> Line<'static> {
    let [filled, empty] = bar(used, width, level_color(used));
    Line::from(vec![
        dim(format!(" {label} ")),
        filled,
        empty,
        Span::styled(
            format!(" {:>5.1}%", used * 100.0),
            Style::new().add_modifier(Modifier::BOLD),
        ),
        dim(format!(
            "  {} of {}",
            format::bytes(used_bytes),
            format::bytes(total)
        )),
    ])
}

fn draw_disks(frame: &mut Frame, area: Rect, snap: &Snapshot) {
    let block = panel(match &snap.disk_io {
        Some(io) => format!("Disks · {}", disk_io_text(io)),
        None => "Disks".to_string(),
    });
    let inner = block.inner(area);
    let width = bar_width(inner, 44);
    let lines: Vec<Line> = if snap.disks.is_empty() {
        vec![Line::from(dim(" no disks found"))]
    } else {
        snap.disks
            .iter()
            .map(|d| {
                let used = fraction(d.used_bytes, d.total_bytes);
                let [filled, empty] = bar(used, width, level_color(used));
                Line::from(vec![
                    Span::raw(" "),
                    filled,
                    empty,
                    Span::styled(
                        format!(" {:>5.1}%", used * 100.0),
                        Style::new().add_modifier(Modifier::BOLD),
                    ),
                    dim(format!("  {} free  ", format::bytes(d.available_bytes))),
                    Span::raw(d.mount_point.clone()),
                ])
            })
            .collect()
    };
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_network(frame: &mut Frame, area: Rect, app: &App) {
    let (rx, tx) = total_rate(&app.snap);
    let interface = app
        .snap
        .networks
        .iter()
        .find(|n| !n.interface.starts_with("lo"))
        .map(|n| n.interface.as_str())
        .unwrap_or("offline");
    let block = panel(format!("Network · {interface}"));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return;
    }
    let [summary, history] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" ↓ ", Style::new().fg(ACCENT)),
            Span::styled(
                format!("{}/s", format::bytes(rx)),
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Span::styled("   ↑ ", Style::new().fg(ACCENT)),
            Span::styled(
                format!("{}/s", format::bytes(tx)),
                Style::new().add_modifier(Modifier::BOLD),
            ),
        ])),
        summary,
    );
    frame.render_widget(
        Sparkline::default()
            .data(recent(&app.net_history, history.width))
            .style(Style::new().fg(ACCENT)),
        history,
    );
}

fn draw_processes(frame: &mut Frame, area: Rect, app: &App) {
    let snap = &app.snap;
    let active = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let idle = Style::new().fg(super::DIM);
    let (cpu_style, memory_style) = match app.sort {
        ProcessSort::Cpu => (active, idle),
        ProcessSort::Memory => (idle, active),
    };
    let header = Row::new([
        Span::styled(format!("{:>7}", "PID"), idle),
        Span::styled(format!("{:>7}", "CPU %"), cpu_style),
        Span::styled(format!("{:>10}", "MEMORY"), memory_style),
        Span::styled("NAME", idle),
    ]);
    let rows = snap.top_processes.iter().map(|p| {
        Row::new([
            format!("{:>7}", p.pid),
            format!("{:>7.1}", p.cpu_percent),
            format!("{:>10}", format::bytes(p.memory_bytes)),
            p.name.clone(),
        ])
    });
    let table = Table::new(
        rows,
        [
            Constraint::Length(8),
            Constraint::Length(7),
            Constraint::Length(10),
            Constraint::Min(10),
        ],
    )
    .header(header)
    .column_spacing(2)
    .block(panel(format!("Processes · {}", snap.process_count)));
    frame.render_widget(table, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::render_to_string;

    #[test]
    fn dashboard_shows_every_panel() {
        let app = App::new().unwrap();
        let screen = render_to_string(110, 34, |frame| draw(frame, &app));
        for expected in [
            "CPU",
            "Memory",
            "RAM",
            "Disks",
            "Network",
            "Processes",
            "PID",
            "quit",
        ] {
            assert!(
                screen.contains(expected),
                "missing {expected:?} in:\n{screen}"
            );
        }
    }

    #[test]
    fn dashboard_survives_tiny_and_narrow_terminals() {
        let app = App::new().unwrap();
        for (w, h) in [(1, 1), (10, 3), (30, 8), (200, 12), (40, 60)] {
            render_to_string(w, h, |frame| draw(frame, &app));
        }
    }

    #[test]
    fn readings_show_only_when_the_system_gives_them() {
        use deskit_core::status::{Battery, BatteryState, DiskIo};

        use crate::plain::status::tests::{bare, battery, reading, with_processor_readings};

        let mut app = App::new().unwrap();
        app.snap = bare();
        let without = render_to_string(110, 34, |frame| draw(frame, &app));
        for absent in [
            "battery",
            "°C",
            "read ",
            "load average",
            "user ",
            "GPU",
            "rpm",
            "performance",
        ] {
            assert!(!without.contains(absent), "{absent:?} in:\n{without}");
        }

        app.snap.battery = Some(Battery {
            time_to_empty_secs: Some(16_140),
            cycle_count: Some(36),
            health_percent: Some(99.79),
            ..battery(BatteryState::Discharging)
        });
        app.snap.temperatures = vec![
            reading("NAND CH0 temp", 35.2),
            reading("PMU tdie1", 37.1),
            reading("PMU tdie6", 38.4),
        ];
        app.snap.disk_io = Some(DiskIo {
            read_bytes_per_sec: 0,
            written_bytes_per_sec: 0,
        });
        let screen = render_to_string(110, 34, |frame| draw(frame, &app));
        for expected in [
            "battery 57%, on battery, 4h 29m left, 36 cycles",
            "PMU tdie6 38°C · NAND CH0 temp 35°C",
            "Disks · read 0 B/s · write 0 B/s",
            "CPU",
            "12.5%",
        ] {
            assert!(
                screen.contains(expected),
                "missing {expected:?} in:\n{screen}"
            );
        }
        for (w, h) in [(1, 1), (10, 3), (30, 8), (200, 12), (40, 60), (80, 24)] {
            render_to_string(w, h, |frame| draw(frame, &app));
        }

        app.snap = with_processor_readings(app.snap.clone());
        app.snap.fans = vec![deskit_core::status::Fan {
            label: "thinkpad fan1".into(),
            rpm: 2105,
        }];
        let screen = render_to_string(110, 34, |frame| draw(frame, &app));
        for expected in [
            "│ user 47% · system 6% · idle 47%",
            "│ load average 3.18 3.83 3.39",
            "│ 2 performance cores at 10%",
            "│ 2 efficiency cores at 15%",
            "│ PMU tdie6 38°C · NAND CH0 temp 35°C",
            "│ thinkpad fan1 2105 rpm",
            "Memory · GPU",
            "99.0%  2.0 GB in use",
            "12.5%",
            "Processes",
        ] {
            assert!(
                screen.contains(expected),
                "missing {expected:?} in:\n{screen}"
            );
        }
        for (w, h) in [(1, 1), (10, 3), (30, 8), (200, 12), (40, 60), (80, 24)] {
            render_to_string(w, h, |frame| draw(frame, &app));
        }
        // Everything still has its place on an ordinary terminal.
        let small = render_to_string(80, 24, |frame| draw(frame, &app));
        for expected in ["CPU", "Memory · GPU", "Disks", "Processes", "quit"] {
            assert!(
                small.contains(expected),
                "missing {expected:?} in:\n{small}"
            );
        }
    }

    /// Prints the dashboard so layout changes can be eyeballed:
    /// `cargo test -p deskit preview -- --ignored --nocapture`
    #[test]
    #[ignore = "prints a preview, asserts nothing"]
    fn preview_status() {
        let mut app = App::new().unwrap();
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            app.refresh();
        }
        println!("{}", render_to_string(110, 30, |frame| draw(frame, &app)));
    }

    #[test]
    fn history_is_capped() {
        let mut history = VecDeque::new();
        for i in 0..(HISTORY as u64 + 50) {
            push_capped(&mut history, i);
        }
        assert_eq!(history.len(), HISTORY);
        assert_eq!(recent(&history, 3), [287, 288, 289]);
    }
}
