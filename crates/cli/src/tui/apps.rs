//! Choosing which app to uninstall. This screen only picks one; the review
//! of what would go, and the removal, come after it.

use anyhow::Result;
use deskit_core::uninstall::App;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::layout::{Alignment, Constraint, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};
use ratatui::{DefaultTerminal, Frame};

use super::{ACCENT, dim, hints, is_ctrl_c, panel};

pub struct Picker {
    /// Apps that can be removed, by name.
    apps: Vec<App>,
    /// How many more were found that cannot be.
    blocked: usize,
    /// What has been typed to narrow the list.
    filter: String,
    list: ListState,
}

impl Picker {
    pub fn new(all: Vec<App>) -> Self {
        let blocked = all.iter().filter(|app| app.blocked.is_some()).count();
        let apps: Vec<App> = all
            .into_iter()
            .filter(|app| app.blocked.is_none())
            .collect();
        let mut list = ListState::default();
        list.select((!apps.is_empty()).then_some(0));
        Self {
            apps,
            blocked,
            filter: String::new(),
            list,
        }
    }

    /// The apps the filter leaves, in order.
    fn shown(&self) -> Vec<&App> {
        let wanted = self.filter.to_lowercase();
        self.apps
            .iter()
            .filter(|app| {
                app.name.to_lowercase().contains(&wanted)
                    || app.bundle_id.to_lowercase().contains(&wanted)
            })
            .collect()
    }

    fn refilter(&mut self) {
        self.list.select((!self.shown().is_empty()).then_some(0));
    }

    /// Handles a key. `Some` ends the screen: with the chosen app, or `None`
    /// inside to leave without choosing.
    fn on_key(&mut self, key: KeyEvent) -> Option<Option<App>> {
        if is_ctrl_c(&key) {
            return Some(None);
        }
        let count = self.shown().len();
        let at = self.list.selected().unwrap_or(0);
        match key.code {
            // Letters go to the filter, so only esc leaves.
            KeyCode::Esc if self.filter.is_empty() => return Some(None),
            KeyCode::Esc => {
                self.filter.clear();
                self.refilter();
            }
            KeyCode::Up => self.list.select(Some(at.saturating_sub(1))),
            KeyCode::Down if count > 0 => self.list.select(Some((at + 1).min(count - 1))),
            KeyCode::Enter => {
                if let Some(app) = self.shown().get(at) {
                    return Some(Some((*app).clone()));
                }
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.refilter();
            }
            KeyCode::Char(typed) => {
                self.filter.push(typed);
                self.refilter();
            }
            _ => {}
        }
        None
    }
}

/// Shows the list. Returns the chosen app, or `None` if the user left.
pub fn run(apps: Vec<App>) -> Result<Option<App>> {
    let mut terminal = ratatui::init();
    let result = session(&mut terminal, Picker::new(apps));
    ratatui::restore();
    result
}

fn session(terminal: &mut DefaultTerminal, mut picker: Picker) -> Result<Option<App>> {
    loop {
        terminal.draw(|frame| draw(frame, &mut picker))?;
        if let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
            && let Some(result) = picker.on_key(key)
        {
            return Ok(result);
        }
    }
}

pub fn draw(frame: &mut Frame, picker: &mut Picker) {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    let mut head = vec![
        Span::styled(
            " Uninstall",
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        dim(format!("  {} apps", picker.apps.len())),
    ];
    if picker.blocked > 0 {
        head.push(dim(format!(
            " · {} more cannot be removed (dkit uninstall --list says why)",
            picker.blocked
        )));
    }
    frame.render_widget(Paragraph::new(Line::from(head)), header);

    let title = if picker.filter.is_empty() {
        "Choose an app · type to search".to_string()
    } else {
        format!("Apps matching \"{}\"", picker.filter)
    };
    let shown = picker.shown();
    if shown.is_empty() {
        let text = if picker.apps.is_empty() {
            "No apps that Deskit can remove."
        } else {
            "No app matches. Press esc to clear the search."
        };
        let empty = Paragraph::new(dim(text))
            .alignment(Alignment::Center)
            .block(panel(title));
        frame.render_widget(empty, body);
    } else {
        let width = shown
            .iter()
            .map(|app| app.name.chars().count())
            .max()
            .unwrap_or(0)
            .min(32);
        let items: Vec<ListItem> = shown
            .iter()
            .map(|app| {
                let name: String = app.name.chars().take(width).collect();
                ListItem::new(Line::from(vec![
                    Span::raw(format!(" {name:<width$}  ")),
                    dim(format!(
                        "{:<10}  {}",
                        app.version.as_deref().unwrap_or(""),
                        app.bundle_id
                    )),
                ]))
            })
            .collect();
        let list = List::new(items)
            .block(panel(title))
            .highlight_style(Style::new().fg(ACCENT).add_modifier(Modifier::BOLD))
            .highlight_symbol("▌");
        frame.render_stateful_widget(list, body, &mut picker.list);
    }

    let keys = hints(&[
        ("↑↓", "move"),
        ("enter", "see what would be removed"),
        ("esc", super::leave()),
    ]);
    frame.render_widget(Paragraph::new(keys), footer);
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ratatui::crossterm::event::KeyModifiers;

    use super::*;
    use crate::tui::render_to_string;

    fn app(name: &str, id: &str, blocked: Option<&str>) -> App {
        App {
            name: name.into(),
            bundle_id: id.into(),
            version: Some("1.2".into()),
            path: PathBuf::from(format!("/Applications/{name}.app")),
            blocked: blocked.map(str::to_string),
        }
    }

    fn picker() -> Picker {
        Picker::new(vec![
            app("Chat", "com.example.chat", None),
            app("Notes", "org.sample.notes", None),
            app("Player", "org.sample.player", None),
            app("Safari", "com.apple.Safari", Some("is part of macOS")),
        ])
    }

    fn press(picker: &mut Picker, code: KeyCode) -> Option<Option<App>> {
        picker.on_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn screen(picker: &mut Picker) -> String {
        render_to_string(96, 12, |frame| draw(frame, picker))
    }

    #[test]
    fn lists_only_apps_that_can_be_removed() {
        let mut p = picker();
        let text = screen(&mut p);
        assert!(text.contains("3 apps") && text.contains("1 more cannot be removed"));
        assert!(text.contains("Chat") && text.contains("org.sample.player"));
        assert!(!text.contains("Safari"));
        assert!(text.contains("type to search"));

        press(&mut p, KeyCode::Down);
        let chosen = press(&mut p, KeyCode::Enter).unwrap().unwrap();
        assert_eq!(chosen.name, "Notes");
    }

    #[test]
    fn typing_narrows_the_list_by_name_or_identifier() {
        let mut p = picker();
        for typed in "sample".chars() {
            assert!(press(&mut p, KeyCode::Char(typed)).is_none());
        }
        let text = screen(&mut p);
        assert!(text.contains("Apps matching \"sample\""), "{text}");
        assert!(text.contains("Notes") && text.contains("Player") && !text.contains("Chat"));
        // Moving stops at the end of what is shown.
        for _ in 0..5 {
            press(&mut p, KeyCode::Down);
        }
        assert_eq!(
            press(&mut p, KeyCode::Enter).unwrap().unwrap().name,
            "Player"
        );

        // `q` is a letter here, not a way out.
        let mut p = picker();
        assert!(press(&mut p, KeyCode::Char('q')).is_none());
        assert!(screen(&mut p).contains("No app matches"));
        assert!(press(&mut p, KeyCode::Enter).is_none());
        press(&mut p, KeyCode::Backspace);
        assert_eq!(p.shown().len(), 3);

        // Esc clears a search first, then leaves.
        press(&mut p, KeyCode::Char('c'));
        assert!(press(&mut p, KeyCode::Esc).is_none());
        assert!(p.filter.is_empty());
        assert!(matches!(press(&mut p, KeyCode::Esc), Some(None)));
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert!(matches!(picker().on_key(ctrl_c), Some(None)));
    }

    #[test]
    fn nothing_to_remove_and_tiny_terminals_draw_without_panicking() {
        let mut none = Picker::new(vec![app("Safari", "com.apple.Safari", Some("x"))]);
        assert!(screen(&mut none).contains("No apps that Deskit can remove."));
        assert!(press(&mut none, KeyCode::Enter).is_none());
        assert!(press(&mut none, KeyCode::Down).is_none());
        let mut p = picker();
        for (w, h) in [(1, 1), (10, 3), (40, 6), (300, 8)] {
            render_to_string(w, h, |frame| draw(frame, &mut p));
        }
    }
}
