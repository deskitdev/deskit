//! Interactive disk usage explorer. Read-only: it never modifies files.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::Result;
use deskit_core::analyze::{Options, Progress, Report, scan_with_progress};
use deskit_core::{Error, format};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Row, Table, TableState};
use ratatui::{DefaultTerminal, Frame};

use super::{ACCENT, bar, dim, fraction, hints, is_ctrl_c, panel};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Entries,
    LargestFiles,
}

struct Scan {
    path: PathBuf,
    progress: Arc<Progress>,
    result: Receiver<deskit_core::Result<Report>>,
    started: Instant,
    /// Entry to highlight once the scan lands, used when moving to a parent.
    reselect: Option<PathBuf>,
}

pub struct App {
    options: Options,
    report: Option<Arc<Report>>,
    /// Finished scans by directory, so going back is instant.
    cache: HashMap<PathBuf, Arc<Report>>,
    view: View,
    entries: TableState,
    files: TableState,
    scan: Option<Scan>,
    notice: Option<String>,
}

impl App {
    pub fn new(root: PathBuf, options: Options) -> Self {
        let mut app = Self {
            options,
            report: None,
            cache: HashMap::new(),
            view: View::Entries,
            entries: TableState::default(),
            files: TableState::default(),
            scan: None,
            notice: None,
        };
        app.start_scan(root, None);
        app
    }

    fn start_scan(&mut self, path: PathBuf, reselect: Option<PathBuf>) {
        self.cancel_scan();
        let progress = Arc::new(Progress::default());
        let (sender, result) = mpsc::channel();
        std::thread::spawn({
            let path = path.clone();
            let options = self.options.clone();
            let progress = Arc::clone(&progress);
            move || {
                // The receiver is gone if the user quit or moved on; nothing to do then.
                let _ = sender.send(scan_with_progress(&path, &options, &progress));
            }
        });
        self.scan = Some(Scan {
            path,
            progress,
            result,
            started: Instant::now(),
            reselect,
        });
    }

    fn cancel_scan(&mut self) {
        if let Some(scan) = self.scan.take() {
            scan.progress.cancel();
        }
    }

    /// Picks up a finished background scan, if there is one.
    fn poll_scan(&mut self) {
        let Some(scan) = &self.scan else { return };
        let outcome = match scan.result.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.scan = None;
                self.notice = Some("scan stopped unexpectedly".to_string());
                return;
            }
        };
        let Some(scan) = self.scan.take() else { return };
        match outcome {
            Ok(report) => {
                let report = Arc::new(report);
                self.cache.insert(report.root.clone(), Arc::clone(&report));
                self.show(report, scan.reselect.as_deref());
            }
            Err(Error::Cancelled) => {}
            Err(err) => self.notice = Some(err.to_string()),
        }
    }

    fn show(&mut self, report: Arc<Report>, reselect: Option<&Path>) {
        let index = reselect
            .and_then(|path| report.entries.iter().position(|e| e.path == path))
            .unwrap_or(0);
        self.entries
            .select((!report.entries.is_empty()).then_some(index));
        self.files
            .select((!report.largest_files.is_empty()).then_some(0));
        self.view = View::Entries;
        self.report = Some(report);
    }

    fn open(&mut self, path: PathBuf, reselect: Option<PathBuf>) {
        match self.cache.get(&path).cloned() {
            Some(report) => {
                self.cancel_scan();
                self.show(report, reselect.as_deref());
            }
            None => self.start_scan(path, reselect),
        }
    }

    fn open_selected(&mut self) {
        if self.view != View::Entries {
            return;
        }
        let Some(report) = &self.report else { return };
        let Some(entry) = self.entries.selected().and_then(|i| report.entries.get(i)) else {
            return;
        };
        if entry.is_dir {
            self.open(entry.path.clone(), None);
        } else {
            self.notice = Some(format!("{} is a file", entry.name));
        }
    }

    fn go_up(&mut self) {
        let Some(report) = &self.report else { return };
        let current = report.root.clone();
        match current.parent() {
            Some(parent) => self.open(parent.to_path_buf(), Some(current)),
            None => self.notice = Some("already at the top".to_string()),
        }
    }

    fn rescan(&mut self) {
        let Some(report) = &self.report else { return };
        let root = report.root.clone();
        self.cache.remove(&root);
        let reselect = self
            .entries
            .selected()
            .and_then(|i| report.entries.get(i))
            .map(|e| e.path.clone());
        self.start_scan(root, reselect);
    }

    fn toggle_view(&mut self) {
        self.view = match self.view {
            View::Entries => View::LargestFiles,
            View::LargestFiles => View::Entries,
        };
    }

    fn row_count(&self) -> usize {
        match (&self.report, self.view) {
            (Some(r), View::Entries) => r.entries.len(),
            (Some(r), View::LargestFiles) => r.largest_files.len(),
            (None, _) => 0,
        }
    }

    fn select(&mut self, target: impl FnOnce(usize, usize) -> usize) {
        let count = self.row_count();
        if count == 0 {
            return;
        }
        let state = match self.view {
            View::Entries => &mut self.entries,
            View::LargestFiles => &mut self.files,
        };
        let current = state.selected().unwrap_or(0);
        state.select(Some(target(current, count).min(count - 1)));
    }

    /// Returns true when the app should exit.
    fn on_key(&mut self, key: KeyEvent) -> bool {
        self.notice = None;
        match key.code {
            _ if is_ctrl_c(&key) => return true,
            KeyCode::Char('q') => return true,
            KeyCode::Esc => {
                // Esc backs out of a running scan first, but only if there is
                // something to go back to.
                if self.scan.is_some() && self.report.is_some() {
                    self.cancel_scan();
                } else {
                    return true;
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.select(|i, _| i.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.select(|i, _| i + 1),
            KeyCode::PageUp => self.select(|i, _| i.saturating_sub(10)),
            KeyCode::PageDown => self.select(|i, _| i + 10),
            KeyCode::Home | KeyCode::Char('g') => self.select(|_, _| 0),
            KeyCode::End | KeyCode::Char('G') => self.select(|_, count| count - 1),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.open_selected(),
            KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h') => self.go_up(),
            KeyCode::Char('f') | KeyCode::Tab => self.toggle_view(),
            KeyCode::Char('r') => self.rescan(),
            _ => {}
        }
        false
    }
}

pub fn run(root: PathBuf, options: Options) -> Result<()> {
    let mut app = App::new(root, options);
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    app.cancel_scan();
    result
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    loop {
        app.poll_scan();
        // The very first scan failing leaves nothing to show; report it instead.
        if app.report.is_none() && app.scan.is_none() {
            anyhow::bail!(app.notice.take().unwrap_or_else(|| "scan failed".into()));
        }
        terminal.draw(|frame| draw(frame, app))?;

        // Wake often while scanning so the counter and spinner keep moving.
        let wait = if app.scan.is_some() { 80 } else { 500 };
        if event::poll(Duration::from_millis(wait))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
            && app.on_key(key)
        {
            return Ok(());
        }
    }
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    match app.report.clone() {
        Some(report) => {
            draw_header(frame, header, &report);
            match app.view {
                View::Entries => draw_entries(frame, body, &report, &mut app.entries),
                View::LargestFiles => draw_files(frame, body, &report, &mut app.files),
            }
        }
        None => frame.render_widget(panel("Disk usage"), body),
    }
    draw_footer(frame, footer, app);
}

fn draw_header(frame: &mut Frame, area: Rect, report: &Report) {
    let mut spans = vec![
        Span::styled(
            format!(" {}", report.root.display()),
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  {}", format::bytes(report.total_bytes)),
            Style::new().add_modifier(Modifier::BOLD),
        ),
        dim(format!(
            " · {} files · {} folders",
            count(report.file_count),
            count(report.dir_count)
        )),
    ];
    if report.unreadable > 0 {
        spans.push(Span::styled(
            format!(" · {} unreadable", count(report.unreadable)),
            Style::new().fg(Color::Yellow),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn selected_style() -> Style {
    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
}

fn draw_entries(frame: &mut Frame, area: Rect, report: &Report, state: &mut TableState) {
    let block = panel(format!("Contents · {}", count(report.entries.len() as u64)));
    if report.entries.is_empty() {
        let empty = Paragraph::new(dim("This folder is empty"))
            .alignment(Alignment::Center)
            .block(block);
        frame.render_widget(empty, area);
        return;
    }

    let bar_width = (area.width / 4).clamp(8, 30) as usize;
    let rows = report.entries.iter().map(|e| {
        let share = fraction(e.bytes, report.total_bytes);
        let [filled, empty] = bar(share, bar_width, ACCENT);
        Row::new([
            Line::from(format!("{:>9}", format::bytes(e.bytes))),
            Line::from(vec![filled, empty]),
            Line::from(dim(format!("{:>5.1}%", share * 100.0))),
            Line::from(if e.is_dir {
                format!("{}/", e.name)
            } else {
                e.name.clone()
            }),
        ])
    });
    let table = Table::new(
        rows,
        [
            Constraint::Length(9),
            Constraint::Length(bar_width as u16),
            Constraint::Length(6),
            Constraint::Min(8),
        ],
    )
    .column_spacing(2)
    .row_highlight_style(selected_style())
    .highlight_symbol("▌ ")
    .block(block);
    frame.render_stateful_widget(table, area, state);
}

fn draw_files(frame: &mut Frame, area: Rect, report: &Report, state: &mut TableState) {
    let block = panel("Largest files");
    if report.largest_files.is_empty() {
        let empty = Paragraph::new(dim("No files here"))
            .alignment(Alignment::Center)
            .block(block);
        frame.render_widget(empty, area);
        return;
    }
    let rows = report.largest_files.iter().map(|f| {
        let shown = match f.path.strip_prefix(&report.root) {
            Ok(inside) => crate::plain::slashes(inside),
            Err(_) => f.path.display().to_string(),
        };
        Row::new([format!("{:>9}", format::bytes(f.bytes)), shown])
    });
    let table = Table::new(rows, [Constraint::Length(9), Constraint::Min(8)])
        .column_spacing(2)
        .row_highlight_style(selected_style())
        .highlight_symbol("▌ ")
        .block(block);
    frame.render_stateful_widget(table, area, state);
}

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    let line = if let Some(scan) = &app.scan {
        let frame_index = (scan.started.elapsed().as_millis() / 80) as usize % SPINNER.len();
        let mut spans = vec![
            Span::styled(
                format!(" {} ", SPINNER[frame_index]),
                Style::new().fg(ACCENT),
            ),
            Span::raw(format!("Scanning {}", scan.path.display())),
            dim(format!(" · {} files", count(scan.progress.files_seen()))),
        ];
        if app.report.is_some() {
            spans.push(dim(" · esc to cancel"));
        }
        Line::from(spans)
    } else if let Some(notice) = &app.notice {
        Line::from(Span::styled(
            format!(" {notice}"),
            Style::new().fg(Color::Yellow),
        ))
    } else {
        let toggle = match app.view {
            View::Entries => "largest files",
            View::LargestFiles => "folders",
        };
        hints(&[
            ("↑↓", "move"),
            ("enter", "open"),
            ("←", "back"),
            ("f", toggle),
            ("r", "rescan"),
            ("q", super::leave()),
        ])
    };
    frame.render_widget(Paragraph::new(line), area);
}

/// Formats a count with thousands separators: `1234567` → `1,234,567`.
fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ratatui::crossterm::event::KeyModifiers;

    use super::*;
    use crate::tui::render_to_string;

    fn write(path: &Path, len: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![7u8; len]).unwrap();
    }

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("big/a.bin"), 400_000);
        write(&dir.path().join("big/nested/b.bin"), 200_000);
        write(&dir.path().join("small/c.bin"), 50_000);
        write(&dir.path().join("loose.txt"), 10);
        dir
    }

    fn settle(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.scan.is_some() {
            assert!(Instant::now() < deadline, "scan did not finish");
            app.poll_scan();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn press(app: &mut App, code: KeyCode) -> bool {
        let quit = app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        settle(app);
        quit
    }

    fn root_name(app: &App) -> String {
        let root = &app.report.as_ref().unwrap().root;
        root.file_name().unwrap().to_string_lossy().into_owned()
    }

    #[test]
    fn shows_scanning_then_contents() {
        let dir = fixture();
        let mut app = App::new(dir.path().to_path_buf(), Options::default());
        let screen = render_to_string(90, 12, |frame| draw(frame, &mut app));
        assert!(screen.contains("Scanning"), "{screen}");

        settle(&mut app);
        let screen = render_to_string(90, 12, |frame| draw(frame, &mut app));
        for expected in ["big/", "small/", "loose.txt", "4 files", "▌", "quit"] {
            assert!(
                screen.contains(expected),
                "missing {expected:?} in:\n{screen}"
            );
        }
    }

    #[test]
    fn navigates_into_folders_and_back() {
        let dir = fixture();
        let mut app = App::new(dir.path().to_path_buf(), Options::default());
        settle(&mut app);
        let top = root_name(&app);

        assert!(!press(&mut app, KeyCode::Enter));
        assert_eq!(root_name(&app), "big");
        let screen = render_to_string(90, 12, |frame| draw(frame, &mut app));
        assert!(
            screen.contains("nested/") && screen.contains("a.bin"),
            "{screen}"
        );

        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(root_name(&app), "nested");

        // Going back highlights the folder we came from.
        press(&mut app, KeyCode::Left);
        assert_eq!(root_name(&app), "big");
        let report = app.report.clone().unwrap();
        assert_eq!(
            report.entries[app.entries.selected().unwrap()].name,
            "nested"
        );

        press(&mut app, KeyCode::Backspace);
        assert_eq!(root_name(&app), top);
        let report = app.report.clone().unwrap();
        assert_eq!(report.entries[app.entries.selected().unwrap()].name, "big");
    }

    #[test]
    fn selection_stays_in_bounds_and_files_do_not_open() {
        let dir = fixture();
        let mut app = App::new(dir.path().to_path_buf(), Options::default());
        settle(&mut app);

        press(&mut app, KeyCode::Up);
        assert_eq!(app.entries.selected(), Some(0));
        press(&mut app, KeyCode::End);
        assert_eq!(app.entries.selected(), Some(2));
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.entries.selected(), Some(2));

        let before = app.report.clone().unwrap().root.clone();
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.report.as_ref().unwrap().root, before);
        assert_eq!(app.notice.as_deref(), Some("loose.txt is a file"));
    }

    #[test]
    fn toggles_largest_files_view() {
        let dir = fixture();
        let mut app = App::new(dir.path().to_path_buf(), Options::default());
        settle(&mut app);

        press(&mut app, KeyCode::Char('f'));
        let screen = render_to_string(90, 12, |frame| draw(frame, &mut app));
        assert!(screen.contains("Largest files"), "{screen}");
        assert!(screen.contains("big/nested/b.bin"), "{screen}");
        // Enter does nothing in this view.
        press(&mut app, KeyCode::Enter);
        assert!(app.scan.is_none());
    }

    #[test]
    fn quit_keys_and_missing_root() {
        let dir = fixture();
        let mut app = App::new(dir.path().to_path_buf(), Options::default());
        settle(&mut app);
        assert!(press(&mut app, KeyCode::Char('q')));
        assert!(app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)));

        let mut missing = App::new(dir.path().join("nope"), Options::default());
        settle(&mut missing);
        assert!(missing.report.is_none());
        assert!(
            missing
                .notice
                .as_deref()
                .unwrap()
                .contains("does not exist")
        );
    }

    #[test]
    fn survives_tiny_terminals() {
        let dir = fixture();
        let mut app = App::new(dir.path().to_path_buf(), Options::default());
        settle(&mut app);
        for (w, h) in [(1, 1), (8, 2), (20, 4), (300, 5)] {
            render_to_string(w, h, |frame| draw(frame, &mut app));
        }
    }

    /// Prints the explorer so layout changes can be eyeballed:
    /// `cargo test -p deskit preview -- --ignored --nocapture`
    #[test]
    #[ignore = "prints a preview, asserts nothing"]
    fn preview_analyze() {
        let dir = fixture();
        let mut app = App::new(dir.path().to_path_buf(), Options::default());
        settle(&mut app);
        println!(
            "{}",
            render_to_string(100, 10, |frame| draw(frame, &mut app))
        );
        press(&mut app, KeyCode::Char('f'));
        println!(
            "{}",
            render_to_string(100, 8, |frame| draw(frame, &mut app))
        );
    }

    #[test]
    fn formats_counts() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1000), "1,000");
        assert_eq!(count(1234567), "1,234,567");
    }
}
