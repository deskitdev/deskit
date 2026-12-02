//! What `dkit` shows when run on its own: a short menu of what it can do.
//!
//! The menu only chooses. It returns the command to run and the caller runs
//! it exactly as if it had been typed, so there is one path for each command
//! however it was started.

use std::path::{Path, PathBuf};

use anyhow::Result;
use deskit_core::format;
use deskit_core::status::Disk;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};
use ratatui::{DefaultTerminal, Frame};

use super::{ACCENT, dim, hints, is_ctrl_c, panel};
use crate::plain::{squeeze, tilde};

/// One thing the menu offers.
pub struct Entry {
    /// The command as typed after `dkit`.
    pub command: &'static str,
    key: char,
    title: &'static str,
    what: &'static str,
    /// Whether it works on the folder `dkit` was started in.
    here: bool,
}

pub const ENTRIES: [Entry; 8] = [
    Entry {
        command: "clean",
        key: 'c',
        title: "Clean",
        what: "Remove caches, logs and leftovers",
        here: false,
    },
    Entry {
        command: "purge",
        key: 'p',
        title: "Purge",
        what: "Remove build folders from old projects",
        here: true,
    },
    Entry {
        command: "uninstall",
        key: 'u',
        title: "Uninstall",
        // Said where it does not work yet, as the command list in the help says it.
        what: if cfg!(target_os = "macos") {
            "Remove an app with what it left behind"
        } else {
            "Remove an app with what it left behind (macOS)"
        },
        here: false,
    },
    Entry {
        command: "installers",
        key: 'i',
        title: "Installers",
        what: "Remove installer files you have finished with",
        here: false,
    },
    Entry {
        command: "analyze",
        key: 'a',
        title: "Analyze",
        what: "See what is using disk space",
        here: true,
    },
    Entry {
        command: "status",
        key: 's',
        title: "Status",
        what: "Live CPU, memory, disks and network",
        here: false,
    },
    Entry {
        command: "doctor",
        key: 'd',
        title: "Doctor",
        what: "Check a few things worth knowing; changes nothing",
        here: false,
    },
    Entry {
        command: "history",
        key: 'h',
        title: "History",
        what: "Past cleans, and what can still be undone",
        here: false,
    },
];

pub struct Menu {
    list: ListState,
    home: PathBuf,
    /// The folder `dkit` was started in.
    here: PathBuf,
    disk: Option<Disk>,
    /// How many folders are saved for purge, which then looks there and not
    /// in the folder `dkit` was started in.
    saved_folders: usize,
}

impl Menu {
    pub fn with_saved_folders(mut self, count: usize) -> Self {
        self.saved_folders = count;
        self
    }

    /// `last` is the command run from the menu before, so that coming back
    /// lands on the same line.
    pub fn new(home: PathBuf, here: PathBuf, disk: Option<Disk>, last: Option<&str>) -> Self {
        let at = last.and_then(|word| ENTRIES.iter().position(|entry| entry.command == word));
        let mut list = ListState::default();
        list.select(Some(at.unwrap_or(0)));
        Self {
            list,
            home,
            here,
            disk,
            saved_folders: 0,
        }
    }

    fn selected(&self) -> usize {
        self.list.selected().unwrap_or(0)
    }

    /// Handles a key. `Some` ends the menu: with the command to run, or
    /// `None` inside to leave without running anything.
    fn on_key(&mut self, key: KeyEvent) -> Option<Option<&'static str>> {
        if is_ctrl_c(&key) {
            return Some(None);
        }
        let last = ENTRIES.len() - 1;
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Some(None),
            KeyCode::Up | KeyCode::Char('k') => {
                self.list.select(Some(self.selected().saturating_sub(1)));
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.list.select(Some((self.selected() + 1).min(last)));
            }
            KeyCode::Home => self.list.select(Some(0)),
            KeyCode::End => self.list.select(Some(last)),
            KeyCode::Enter => return Some(Some(ENTRIES[self.selected()].command)),
            // A number or the entry's letter runs it straight away.
            KeyCode::Char(typed) => {
                let by_number = typed
                    .to_digit(10)
                    .and_then(|n| ENTRIES.get((n as usize).wrapping_sub(1)));
                let by_letter = ENTRIES.iter().find(|entry| entry.key == typed);
                if let Some(entry) = by_number.or(by_letter) {
                    return Some(Some(entry.command));
                }
            }
            _ => {}
        }
        None
    }
}

/// Shows the menu. Returns the chosen command, or `None` if the user left.
pub fn run(menu: Menu) -> Result<Option<&'static str>> {
    let mut terminal = ratatui::init();
    let result = session(&mut terminal, menu);
    ratatui::restore();
    result
}

fn session(terminal: &mut DefaultTerminal, mut menu: Menu) -> Result<Option<&'static str>> {
    loop {
        terminal.draw(|frame| draw(frame, &mut menu))?;
        if let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
            && let Some(result) = menu.on_key(key)
        {
            return Ok(result);
        }
    }
}

fn free_space(disk: &Disk) -> String {
    format!(
        "{} free of {} on {}",
        format::bytes(disk.available_bytes),
        format::bytes(disk.total_bytes),
        disk.mount_point
    )
}

fn folder(path: &Path, home: &Path) -> String {
    squeeze(&tilde(path, home), 40)
}

pub fn draw(frame: &mut Frame, menu: &mut Menu) {
    let [header, body, note, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(ENTRIES.len() as u16 + 2),
        Constraint::Length(2),
        Constraint::Min(1),
    ])
    .areas(frame.area());

    let mut head = vec![
        Span::styled(
            " Deskit",
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        dim(format!("  {}", env!("CARGO_PKG_VERSION"))),
    ];
    if let Some(disk) = &menu.disk {
        head.push(dim(format!("  ·  {}", free_space(disk))));
    }
    frame.render_widget(Paragraph::new(Line::from(head)), header);

    let width = ENTRIES.iter().map(|e| e.title.len()).max().unwrap_or(0);
    let here = folder(&menu.here, &menu.home);
    let items: Vec<ListItem> = ENTRIES
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let mut spans = vec![
                dim(format!(" {}  ", index + 1)),
                Span::styled(
                    format!("{:<width$}", entry.title),
                    Style::new().add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("   {}", entry.what)),
            ];
            if entry.command == "purge" && menu.saved_folders > 0 {
                let folders = match menu.saved_folders {
                    1 => "your saved folder".to_string(),
                    count => format!("your {count} saved folders"),
                };
                spans.push(dim(format!("  in {folders}")));
            } else if entry.here {
                spans.push(dim(format!("  in {here}")));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let list = List::new(items)
        .block(panel("What would you like to do?"))
        .highlight_style(Style::new().fg(ACCENT))
        .highlight_symbol("▌");
    frame.render_stateful_widget(list, body, &mut menu.list);

    let lines = vec![
        Line::from(dim(
            " Nothing is removed without a list to review and a confirmation.",
        )),
        Line::from(dim(
            " dkit --help shows every command, such as undo, keep and mcp.",
        )),
    ];
    frame.render_widget(Paragraph::new(lines), note);

    let keys = hints(&[("↑↓", "move"), ("enter", "open"), ("q", "quit")]);
    frame.render_widget(Paragraph::new(keys), footer);
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::KeyModifiers;

    use super::*;
    use crate::tui::render_to_string;

    const GB: u64 = deskit_core::format::BASE.pow(3);

    fn menu() -> Menu {
        let disk = Disk {
            name: "disk".into(),
            mount_point: "/".into(),
            file_system: "apfs".into(),
            total_bytes: 900 * GB,
            available_bytes: 100 * GB,
            used_bytes: 800 * GB,
            removable: false,
            io: None,
        };
        Menu::new(
            PathBuf::from("/home/sam"),
            PathBuf::from("/home/sam/code"),
            Some(disk),
            None,
        )
    }

    fn press(menu: &mut Menu, code: KeyCode) -> Option<Option<&'static str>> {
        menu.on_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn shows_what_dkit_can_do_and_where() {
        let mut m = menu();
        let text = render_to_string(96, 16, |frame| draw(frame, &mut m));
        assert!(text.contains("Deskit") && text.contains(env!("CARGO_PKG_VERSION")));
        assert!(text.contains("100 GB free of 900 GB on /"), "{text}");
        for entry in &ENTRIES {
            assert!(text.contains(entry.title) && text.contains(entry.what));
        }
        // Commands that work on a folder say which one.
        assert!(text.contains("Remove build folders from old projects  in ~/code"));
        assert!(!text.contains("leftovers  in"));
        // With folders saved, purge looks there wherever dkit was started.
        let mut saved = menu().with_saved_folders(2);
        let text_saved = render_to_string(96, 16, |frame| draw(frame, &mut saved));
        assert!(
            text_saved.contains("old projects  in your 2 saved folders")
                && text_saved.contains("disk space  in ~/code"),
            "{text_saved}"
        );
        assert!(text.contains("Nothing is removed without a list to review"));
        assert!(text.contains("dkit --help"));
        assert!(text.find("Clean").unwrap() < text.find("History").unwrap());
    }

    #[test]
    fn enter_numbers_and_letters_choose_a_command() {
        let mut m = menu();
        assert_eq!(press(&mut m, KeyCode::Enter), Some(Some("clean")));
        press(&mut m, KeyCode::Down);
        press(&mut m, KeyCode::Down);
        assert_eq!(press(&mut m, KeyCode::Enter), Some(Some("uninstall")));
        // Moving stops at both ends.
        for _ in 0..10 {
            assert!(press(&mut m, KeyCode::Down).is_none());
        }
        assert_eq!(press(&mut m, KeyCode::Enter), Some(Some("history")));
        for _ in 0..10 {
            press(&mut m, KeyCode::Up);
        }
        assert_eq!(press(&mut m, KeyCode::Enter), Some(Some("clean")));

        assert_eq!(press(&mut m, KeyCode::Char('2')), Some(Some("purge")));
        assert_eq!(press(&mut m, KeyCode::Char('4')), Some(Some("installers")));
        assert_eq!(press(&mut m, KeyCode::Char('7')), Some(Some("doctor")));
        assert_eq!(press(&mut m, KeyCode::Char('8')), Some(Some("history")));
        assert_eq!(press(&mut m, KeyCode::Char('i')), Some(Some("installers")));
        assert_eq!(press(&mut m, KeyCode::Char('d')), Some(Some("doctor")));
        assert_eq!(press(&mut m, KeyCode::Char('h')), Some(Some("history")));
        assert_eq!(press(&mut m, KeyCode::Char('u')), Some(Some("uninstall")));
        assert_eq!(press(&mut m, KeyCode::Char('s')), Some(Some("status")));
        assert_eq!(press(&mut m, KeyCode::Char('a')), Some(Some("analyze")));
        for other in ['0', '9', 'x', 'C', 'D', 'I'] {
            assert!(press(&mut m, KeyCode::Char(other)).is_none(), "{other}");
        }
    }

    #[test]
    fn coming_back_lands_on_the_command_just_used() {
        let at = |last| {
            let mut m = Menu::new(PathBuf::from("/h"), PathBuf::from("/h"), None, last);
            press(&mut m, KeyCode::Enter)
        };
        assert_eq!(at(Some("analyze")), Some(Some("analyze")));
        assert_eq!(at(Some("history")), Some(Some("history")));
        assert_eq!(at(Some("doctor")), Some(Some("doctor")));
        assert_eq!(at(Some("installers")), Some(Some("installers")));
        assert_eq!(at(Some("no-such-command")), Some(Some("clean")));
        assert_eq!(at(None), Some(Some("clean")));
    }

    #[test]
    fn every_entry_has_its_own_shortcut_and_is_a_real_command() {
        let mut keys: Vec<char> = ENTRIES.iter().map(|entry| entry.key).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), ENTRIES.len());
        // None may clash with the keys the menu itself uses.
        for key in keys {
            assert!(!['q', 'j', 'k'].contains(&key), "{key}");
        }
        use clap::CommandFactory;
        let known: Vec<String> = crate::Cli::command()
            .get_subcommands()
            .map(|command| command.get_name().to_string())
            .collect();
        for entry in &ENTRIES {
            assert!(
                known.contains(&entry.command.to_string()),
                "{}",
                entry.command
            );
        }
    }

    #[test]
    fn quitting_runs_nothing_and_tiny_terminals_do_not_panic() {
        for code in [KeyCode::Char('q'), KeyCode::Esc] {
            assert_eq!(press(&mut menu(), code), Some(None));
        }
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(menu().on_key(ctrl_c), Some(None));

        let mut m = menu();
        m.disk = None;
        for (w, h) in [(1, 1), (10, 3), (40, 6), (300, 8)] {
            render_to_string(w, h, |frame| draw(frame, &mut m));
        }
    }

    /// `cargo test -p deskit preview -- --ignored --nocapture`
    #[test]
    #[ignore = "prints a preview, asserts nothing"]
    fn preview_home() {
        let mut m = menu();
        println!("{}", render_to_string(96, 14, |frame| draw(frame, &mut m)));
    }
}
