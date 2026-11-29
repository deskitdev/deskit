//! Interactive disk usage explorer. Read-only: it never modifies files.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use deskit_core::analyze::{self, File, Folder, Listing, Live, Marker, Options};
use deskit_core::{Env, format};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Row, Table, TableState};
use ratatui::{DefaultTerminal, Frame};

use super::{ACCENT, bar, dim, fraction, hints, is_ctrl_c, panel};
use crate::plain::analyze::{hint, mark};
use crate::plain::squeeze_start;

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Entries,
    LargestFiles,
}

pub struct App {
    options: Options,
    /// The scan every folder on screen takes its sizes from. One walk covers
    /// everything below where it started, so moving around inside it never
    /// starts another.
    live: Option<Arc<Live>>,
    started: Instant,
    /// Whether scans run on a thread of their own. Tests run them in place.
    background: bool,
    /// The folder being shown, as read once when it was opened.
    listing: Option<Listing>,
    /// That folder with the sizes counted so far.
    folder: Option<Folder>,
    largest: Vec<File>,
    largest_exact: bool,
    /// The scan has ended and the screen shows its last numbers.
    settled: bool,
    /// The highlight was moved since this folder was opened. Until then it
    /// stays on the top line while rows change places under it.
    moved: bool,
    view: View,
    entries: TableState,
    files: TableState,
    notice: Option<String>,
    /// Says which entries a cleanup command covers. `None` when there is
    /// no home folder to resolve the rules against.
    marker: Option<Marker>,
}

impl App {
    pub fn new(root: PathBuf, options: Options) -> Self {
        let marker = Env::from_system().ok().map(|env| Marker::new(&env));
        Self::with(root, options, true, marker)
    }

    fn with(root: PathBuf, options: Options, background: bool, marker: Option<Marker>) -> Self {
        let mut app = Self {
            options,
            live: None,
            started: Instant::now(),
            background,
            listing: None,
            folder: None,
            largest: Vec::new(),
            largest_exact: true,
            settled: false,
            moved: false,
            view: View::Entries,
            entries: TableState::default(),
            files: TableState::default(),
            notice: None,
            marker,
        };
        app.scan(&root, None, None);
        app
    }

    /// Starts a scan of `root` and shows `dir` inside it (or `root` itself).
    fn scan(&mut self, root: &Path, dir: Option<PathBuf>, reselect: Option<PathBuf>) {
        let live = match Live::new(root) {
            Ok(live) => Arc::new(live),
            Err(err) => {
                self.notice = Some(err.to_string());
                return;
            }
        };
        self.stop_scan();
        if self.background {
            let live = Arc::clone(&live);
            std::thread::spawn(move || live.run());
        }
        let dir = dir.unwrap_or_else(|| live.root().to_path_buf());
        self.live = Some(live);
        self.started = Instant::now();
        self.settled = false;
        self.open(&dir, reselect.as_deref());
    }

    fn stop_scan(&mut self) {
        if let Some(live) = &self.live {
            live.stop();
        }
    }

    fn scanning(&self) -> bool {
        self.live.as_ref().is_some_and(|live| live.is_running())
    }

    /// Shows `dir`. One read of that folder, so it is on screen at once; the
    /// sizes of what is inside follow from the scan.
    fn open(&mut self, dir: &Path, reselect: Option<&Path>) {
        let mut listing = match analyze::list(dir) {
            Ok(listing) => listing,
            Err(err) => {
                self.notice = Some(err.to_string());
                return;
            }
        };
        // Once, for the entries of this one folder, when it is opened: the
        // marks need no sizes, so they do not wait for the scan or slow it.
        if let Some(marker) = &self.marker {
            marker.mark_listing(&mut listing);
        }
        self.listing = Some(listing);
        self.folder = None;
        self.view = View::Entries;
        self.entries.select(None);
        self.files.select(None);
        self.moved = false;
        self.refresh();
        if let (Some(path), Some(folder)) = (reselect, &self.folder)
            && let Some(index) = folder.rows.iter().position(|row| row.path == path)
        {
            self.entries.select(Some(index));
            self.moved = true;
        }
    }

    /// Takes the latest sizes from the scan. Rows move as they grow, so once
    /// the highlight has been put somewhere it stays on that entry, not on
    /// that line.
    fn refresh(&mut self) {
        let (Some(live), Some(listing)) = (&self.live, &self.listing) else {
            return;
        };
        // Read first: a scan that ends during the lines below gets one more
        // refresh, so its last numbers are never missed.
        let running = live.is_running();
        let folder = live.folder(listing);
        let (largest, exact) = live.largest(&listing.path, self.options.top_files);

        let held = self
            .folder
            .as_ref()
            .zip(self.entries.selected())
            .filter(|_| self.moved)
            .and_then(|(old, index)| old.rows.get(index))
            .and_then(|row| folder.rows.iter().position(|new| new.path == row.path));
        self.entries
            .select((!folder.rows.is_empty()).then_some(held.unwrap_or(0)));
        let file = self.files.selected().unwrap_or(0);
        self.files
            .select((!largest.is_empty()).then_some(file.min(largest.len().saturating_sub(1))));

        self.folder = Some(folder);
        self.largest = largest;
        self.largest_exact = exact;
        self.settled = !running;
    }

    /// Called between key presses: keeps the numbers moving while scanning.
    fn tick(&mut self) {
        if !self.settled {
            self.refresh();
        }
    }

    fn open_selected(&mut self) {
        if self.view != View::Entries {
            return;
        }
        let Some(folder) = &self.folder else { return };
        let Some(row) = self.entries.selected().and_then(|i| folder.rows.get(i)) else {
            return;
        };
        if row.is_dir {
            let path = row.path.clone();
            self.open(&path, None);
        } else {
            self.notice = Some(format!("{} is a file", row.name));
        }
    }

    fn go_up(&mut self) {
        let (Some(live), Some(listing)) = (&self.live, &self.listing) else {
            return;
        };
        let current = listing.path.clone();
        let Some(parent) = current.parent().map(Path::to_path_buf) else {
            self.notice = Some("already at the top".to_string());
            return;
        };
        if parent.starts_with(live.root()) {
            self.open(&parent, Some(&current));
        } else {
            // Above where the scan started nothing has been counted.
            self.scan(&parent, None, Some(current));
        }
    }

    /// Counts everything again, staying on the folder being shown.
    fn rescan(&mut self) {
        let (Some(live), Some(listing)) = (&self.live, &self.listing) else {
            return;
        };
        let root = live.root().to_path_buf();
        let dir = listing.path.clone();
        let reselect = self
            .folder
            .as_ref()
            .zip(self.entries.selected())
            .and_then(|(folder, index)| folder.rows.get(index))
            .map(|row| row.path.clone());
        self.scan(&root, Some(dir), reselect);
    }

    fn toggle_view(&mut self) {
        self.view = match self.view {
            View::Entries => View::LargestFiles,
            View::LargestFiles => View::Entries,
        };
    }

    fn row_count(&self) -> usize {
        match self.view {
            View::Entries => self.folder.as_ref().map_or(0, |folder| folder.rows.len()),
            View::LargestFiles => self.largest.len(),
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
        self.moved = true;
    }

    /// Returns true when the app should exit.
    fn on_key(&mut self, key: KeyEvent) -> bool {
        self.notice = None;
        match key.code {
            _ if is_ctrl_c(&key) => return true,
            KeyCode::Char('q') => return true,
            KeyCode::Esc => {
                // Esc first stops a running scan, leaving what it counted.
                if self.scanning() {
                    self.stop_scan();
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
    // Nothing to show means the folder could not be opened; say why.
    if app.folder.is_none() {
        anyhow::bail!(app.notice.take().unwrap_or_else(|| "scan failed".into()));
    }
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    app.stop_scan();
    result
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    loop {
        app.tick();
        terminal.draw(|frame| draw(frame, app))?;

        // Wake often while scanning so the sizes and spinner keep moving.
        let wait = if app.settled { 500 } else { 100 };
        if event::poll(Duration::from_millis(wait))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
            && app.on_key(key)
        {
            return Ok(());
        }
    }
}

/// What the mark on the highlighted entry means, if it has one.
fn selected_hint(app: &App) -> Option<String> {
    if app.view != View::Entries {
        return None;
    }
    let row = app.folder.as_ref()?.rows.get(app.entries.selected()?)?;
    row.covered_by.as_ref().map(hint)
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    // A line for the mark's meaning only while a marked entry is selected.
    let about = selected_hint(app);
    let [header, body, explain, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(u16::from(about.is_some())),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    if let Some(about) = about {
        frame.render_widget(Paragraph::new(dim(format!(" {about}"))), explain);
    }

    match &app.folder {
        Some(folder) => {
            draw_header(frame, header, folder, app);
            match app.view {
                View::Entries => draw_entries(frame, body, folder, &mut app.entries),
                View::LargestFiles => {
                    let exact = app.largest_exact;
                    draw_files(frame, body, folder, &app.largest, exact, &mut app.files)
                }
            }
        }
        None => frame.render_widget(panel("Disk usage"), body),
    }
    draw_footer(frame, footer, app);
}

/// A size, marked with `+` while more may still be added to it.
fn size(bytes: u64, counting: bool) -> String {
    match (counting, bytes) {
        (true, 0) => "…".to_string(),
        (true, _) => format!("{}+", format::bytes(bytes)),
        (false, _) => format::bytes(bytes),
    }
}

fn draw_header(frame: &mut Frame, area: Rect, folder: &Folder, app: &App) {
    let mut spans = vec![
        Span::styled(
            // The path gives way so the numbers and the scan's state fit.
            format!(
                " {}",
                squeeze_start(
                    &folder.path.display().to_string(),
                    (area.width as usize / 3).max(16)
                )
            ),
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  {}", size(folder.bytes, folder.counting)),
            Style::new().add_modifier(Modifier::BOLD),
        ),
        dim(format!(
            " · {} files · {} folders",
            count(folder.file_count),
            count(folder.dir_count)
        )),
    ];
    if folder.unreadable > 0 {
        spans.push(Span::styled(
            format!(" · {} unreadable", count(folder.unreadable)),
            Style::new().fg(Color::Yellow),
        ));
    }
    if app.scanning() {
        let step = (app.started.elapsed().as_millis() / 80) as usize % SPINNER.len();
        spans.push(Span::styled(
            format!("  {} ", SPINNER[step]),
            Style::new().fg(ACCENT),
        ));
        spans.push(dim("counting · esc to stop"));
    } else if app.live.as_ref().is_some_and(|live| live.was_stopped()) {
        spans.push(Span::styled(
            "  stopped early, + sizes are incomplete · r to count again",
            Style::new().fg(Color::Yellow),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn selected_style() -> Style {
    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
}

fn draw_entries(frame: &mut Frame, area: Rect, folder: &Folder, state: &mut TableState) {
    let block = panel(format!("Contents · {}", count(folder.rows.len() as u64)));
    if folder.rows.is_empty() {
        let empty = Paragraph::new(dim("This folder is empty"))
            .alignment(Alignment::Center)
            .block(block);
        frame.render_widget(empty, area);
        return;
    }

    let bar_width = (area.width / 4).clamp(8, 30) as usize;
    let rows = folder.rows.iter().map(|row| {
        let share = fraction(row.bytes, folder.bytes);
        let [filled, empty] = bar(share, bar_width, ACCENT);
        Row::new([
            Line::from(format!("{:>10}", size(row.bytes, row.counting))),
            Line::from(vec![filled, empty]),
            Line::from(dim(format!("{:>5.1}%", share * 100.0))),
            Line::from(vec![
                Span::raw(if row.is_dir {
                    format!("{}/", row.name)
                } else {
                    row.name.clone()
                }),
                dim(row
                    .covered_by
                    .as_ref()
                    .map_or(String::new(), |covered| format!("  {}", mark(covered)))),
            ]),
        ])
    });
    let table = Table::new(
        rows,
        [
            Constraint::Length(10),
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

fn draw_files(
    frame: &mut Frame,
    area: Rect,
    folder: &Folder,
    largest: &[File],
    exact: bool,
    state: &mut TableState,
) {
    let title = if folder.counting {
        "Largest files · so far".to_string()
    } else if !exact {
        // Only the largest files of the whole scan are remembered.
        "Largest files · only those among the largest of the whole scan".to_string()
    } else {
        "Largest files".to_string()
    };
    let block = panel(title);
    if largest.is_empty() {
        let text = if folder.counting {
            "None found yet"
        } else {
            "No files here"
        };
        let empty = Paragraph::new(dim(text))
            .alignment(Alignment::Center)
            .block(block);
        frame.render_widget(empty, area);
        return;
    }
    let rows = largest.iter().map(|f| {
        let shown = match f.path.strip_prefix(&folder.path) {
            Ok(inside) => crate::plain::slashes(inside),
            Err(_) => f.path.display().to_string(),
        };
        Row::new([format!("{:>10}", format::bytes(f.bytes)), shown])
    });
    let table = Table::new(rows, [Constraint::Length(10), Constraint::Min(8)])
        .column_spacing(2)
        .row_highlight_style(selected_style())
        .highlight_symbol("▌ ")
        .block(block);
    frame.render_stateful_widget(table, area, state);
}

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    let line = if let Some(notice) = &app.notice {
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
            ("r", "count again"),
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

    /// An app whose scans run only when the test says so.
    fn app(dir: &Path) -> App {
        App::with(dir.to_path_buf(), Options::default(), false, None)
    }

    /// Lets the scan run to its end, then shows the result.
    fn settle(app: &mut App) {
        if let Some(live) = app.live.clone()
            && live.is_running()
        {
            live.run();
        }
        app.tick();
    }

    fn settled(dir: &Path) -> App {
        let mut app = app(dir);
        settle(&mut app);
        app
    }

    fn press(app: &mut App, code: KeyCode) -> bool {
        let quit = app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        settle(app);
        quit
    }

    fn here(app: &App) -> String {
        let path = &app.folder.as_ref().unwrap().path;
        path.file_name().unwrap().to_string_lossy().into_owned()
    }

    fn selected(app: &App) -> String {
        let folder = app.folder.as_ref().unwrap();
        folder.rows[app.entries.selected().unwrap()].name.clone()
    }

    fn screen(app: &mut App) -> String {
        render_to_string(100, 12, |frame| draw(frame, app))
    }

    #[test]
    fn lists_the_folder_at_once_then_fills_in_sizes() {
        let dir = fixture();
        let mut app = app(dir.path());

        // Nothing has been counted, yet everything is already listed.
        let before = screen(&mut app);
        for expected in [
            "big/",
            "small/",
            "loose.txt",
            "counting",
            "esc to stop",
            "…",
        ] {
            assert!(before.contains(expected), "missing {expected:?}:\n{before}");
        }
        assert!(!app.settled);

        settle(&mut app);
        let after = screen(&mut app);
        for expected in ["big/", "small/", "loose.txt", "4 files", "▌", "quit"] {
            assert!(after.contains(expected), "missing {expected:?}:\n{after}");
        }
        for gone in ["counting", "… ", "+"] {
            assert!(!after.contains(gone), "still has {gone:?}:\n{after}");
        }
        assert!(app.settled);
        assert_eq!(selected(&app), "big", "an untouched highlight stays on top");

        // Once moved, it follows its entry through a recount.
        press(&mut app, KeyCode::End);
        assert_eq!(selected(&app), "loose.txt");
        app.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert_eq!(selected(&app), "loose.txt");
        assert_eq!(app.entries.selected(), Some(0), "sizes are pending again");
        settle(&mut app);
        assert_eq!(selected(&app), "loose.txt");
        assert_eq!(app.entries.selected(), Some(2));
    }

    #[test]
    fn opening_folders_inside_the_scan_starts_no_new_scan() {
        let dir = fixture();
        let mut app = settled(dir.path());
        let scan = Arc::as_ptr(app.live.as_ref().unwrap());
        let top = here(&app);
        press(&mut app, KeyCode::Home);

        assert!(!press(&mut app, KeyCode::Enter));
        assert_eq!(here(&app), "big");
        let text = screen(&mut app);
        assert!(text.contains("nested/") && text.contains("a.bin"), "{text}");
        assert!(text.contains("2 files"), "{text}");

        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(here(&app), "nested");

        // Going back highlights the folder we came from.
        press(&mut app, KeyCode::Left);
        assert_eq!(
            (here(&app), selected(&app)),
            ("big".into(), "nested".into())
        );
        press(&mut app, KeyCode::Backspace);
        assert_eq!((here(&app), selected(&app)), (top, "big".into()));

        assert_eq!(Arc::as_ptr(app.live.as_ref().unwrap()), scan);
    }

    #[test]
    fn going_above_the_scan_or_counting_again_starts_a_new_one() {
        let dir = fixture();
        let mut app = settled(&dir.path().join("big"));
        let first = Arc::as_ptr(app.live.as_ref().unwrap());

        press(&mut app, KeyCode::Left);
        assert_eq!(selected(&app), "big");
        let second = Arc::as_ptr(app.live.as_ref().unwrap());
        assert_ne!(first, second);
        assert!(screen(&mut app).contains("4 files"));

        // Counting again stays on the folder and entry being shown.
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Down);
        let entry = selected(&app);
        press(&mut app, KeyCode::Char('r'));
        assert_eq!((here(&app), selected(&app)), ("big".into(), entry));
        assert_ne!(Arc::as_ptr(app.live.as_ref().unwrap()), second);
        assert!(app.settled);
    }

    #[test]
    fn esc_stops_a_scan_and_says_the_sizes_are_incomplete() {
        let dir = fixture();
        let mut app = app(dir.path());
        assert!(app.scanning());

        assert!(!press(&mut app, KeyCode::Esc), "the first esc only stops");
        let text = render_to_string(140, 12, |frame| draw(frame, &mut app));
        assert!(text.contains("stopped early"), "{text}");
        assert!(text.contains("r to count again"), "{text}");
        assert!(!app.scanning() && app.settled);

        assert!(press(&mut app, KeyCode::Esc), "the second leaves");
    }

    #[test]
    fn selection_stays_in_bounds_and_files_do_not_open() {
        let dir = fixture();
        let mut app = settled(dir.path());

        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.entries.selected(), Some(0));
        press(&mut app, KeyCode::End);
        assert_eq!(app.entries.selected(), Some(2));
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.entries.selected(), Some(2));

        let before = here(&app);
        press(&mut app, KeyCode::Enter);
        assert_eq!(here(&app), before);
        assert_eq!(app.notice.as_deref(), Some("loose.txt is a file"));
    }

    #[test]
    fn toggles_largest_files_view() {
        let dir = fixture();
        let mut app = settled(dir.path());
        let scan = Arc::as_ptr(app.live.as_ref().unwrap());

        press(&mut app, KeyCode::Char('f'));
        let text = screen(&mut app);
        assert!(text.contains("Largest files"), "{text}");
        assert!(
            !text.contains("so far") && !text.contains("only those"),
            "{text}"
        );
        assert!(text.contains("big/nested/b.bin"), "{text}");
        // Enter does nothing in this view.
        press(&mut app, KeyCode::Enter);
        assert_eq!(Arc::as_ptr(app.live.as_ref().unwrap()), scan);

        // Each folder has its own list.
        press(&mut app, KeyCode::Char('f'));
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('f'));
        let text = screen(&mut app);
        assert!(
            text.contains("nested/b.bin") && !text.contains("c.bin"),
            "{text}"
        );
    }

    #[test]
    fn quit_keys_and_missing_root() {
        let dir = fixture();
        let mut app = settled(dir.path());
        assert!(press(&mut app, KeyCode::Char('q')));
        assert!(app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)));

        let missing = app_at(&dir.path().join("nope"));
        assert!(missing.folder.is_none());
        assert!(
            missing
                .notice
                .as_deref()
                .unwrap()
                .contains("does not exist")
        );
        assert!(run(dir.path().join("nope"), Options::default()).is_err());
    }

    #[test]
    fn marks_what_a_cleanup_command_covers_and_explains_the_selected_one() {
        let home = tempfile::tempdir().unwrap();
        let home = deskit_core::env::real_path(home.path()).unwrap();
        let project = home.join("code").join("web");
        write(&project.join("package.json"), 10);
        write(&project.join("node_modules/pkg/index.js"), 400_000);
        write(&project.join("src/main.js"), 20_000);
        // The right name without its proof, one folder along.
        write(&home.join("code/notes/node_modules/readme.txt"), 10);
        let marker = || Some(Marker::new(&Env::new(&home)));

        let mut app = App::with(project.clone(), Options::default(), false, marker());
        // The marks are there before any size is: they come with the
        // listing, not with the scan.
        let waiting = screen(&mut app);
        assert!(
            waiting.contains("node_modules/  purge: node-modules"),
            "{waiting}"
        );
        settle(&mut app);
        let text = screen(&mut app);
        assert!(
            text.contains("node_modules/  purge: node-modules"),
            "{text}"
        );
        assert!(
            !text.contains("src/  purge") && !text.contains("clean:"),
            "{text}"
        );
        // The largest entry is selected, and it is the marked one.
        assert_eq!(selected(&app), "node_modules");
        assert!(
            text.contains("`dkit purge` covers this (node-modules)"),
            "{text}"
        );
        assert!(text.contains("--dry-run"));
        // On an entry with no mark the line goes away.
        press(&mut app, KeyCode::Down);
        assert_ne!(selected(&app), "node_modules");
        assert!(!screen(&mut app).contains("covers this"));
        // Nor is it shown over the list of largest files.
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Char('f'));
        assert!(!screen(&mut app).contains("covers this"));

        let mut other = App::with(home.join("code/notes"), Options::default(), false, marker());
        settle(&mut other);
        let text = screen(&mut other);
        assert!(
            text.contains("node_modules/") && !text.contains("purge:"),
            "{text}"
        );
        for (w, h) in [(1, 1), (8, 2), (20, 4), (300, 5), (60, 12)] {
            render_to_string(w, h, |frame| draw(frame, &mut app));
        }
    }

    fn app_at(path: &Path) -> App {
        app(path)
    }

    #[test]
    fn survives_tiny_terminals() {
        let dir = fixture();
        let mut waiting = app(dir.path());
        let mut done = settled(dir.path());
        for (w, h) in [(1, 1), (8, 2), (20, 4), (300, 5)] {
            render_to_string(w, h, |frame| draw(frame, &mut waiting));
            render_to_string(w, h, |frame| draw(frame, &mut done));
        }
    }

    /// Prints the explorer so layout changes can be eyeballed:
    /// `cargo test -p deskit preview -- --ignored --nocapture`
    #[test]
    #[ignore = "prints a preview, asserts nothing"]
    fn preview_analyze() {
        let dir = fixture();
        let mut app = app(dir.path());
        println!("{}", screen(&mut app));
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
