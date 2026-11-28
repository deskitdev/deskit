//! Interactive terminal screens. Each screen keeps drawing (`draw`) separate
//! from input handling so the layout can be tested without a real terminal.

pub mod analyze;
pub mod apps;
pub mod clean;
pub mod home;
pub mod status;

use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::crossterm::terminal;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType};

pub const ACCENT: Color = Color::Cyan;
pub const DIM: Color = Color::DarkGray;

/// Green while there is headroom, amber when it is getting tight, red when full.
pub fn level_color(fraction: f64) -> Color {
    if fraction >= 0.85 {
        Color::Red
    } else if fraction >= 0.60 {
        Color::Yellow
    } else {
        Color::Green
    }
}

pub fn fraction(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 / whole as f64).clamp(0.0, 1.0)
    }
}

pub fn bar(fraction: f64, width: usize, color: Color) -> [Span<'static>; 2] {
    let filled = ((fraction.clamp(0.0, 1.0) * width as f64).round() as usize).min(width);
    [
        Span::styled("█".repeat(filled), Style::new().fg(color)),
        Span::styled("░".repeat(width - filled), Style::new().fg(DIM)),
    ]
}

pub fn panel(title: impl Into<String>) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(DIM))
        .title(Span::styled(
            format!(" {} ", title.into()),
            Style::new().add_modifier(Modifier::BOLD),
        ))
}

pub fn dim(text: impl Into<String>) -> Span<'static> {
    Span::styled(text.into(), Style::new().fg(DIM))
}

/// Footer hint line: `key` in accent colour followed by what it does.
pub fn hints(pairs: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::with_capacity(pairs.len() * 3);
    for (key, action) in pairs {
        spans.push(Span::styled(
            format!(" {key}"),
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ));
        spans.push(dim(format!(" {action}  ")));
    }
    Line::from(spans)
}

/// Set once the home menu has been shown. From then on leaving a screen
/// leads back to the menu rather than out of `dkit`, and the key hints say so.
static FROM_MENU: AtomicBool = AtomicBool::new(false);

pub fn opened_from_menu() {
    FROM_MENU.store(true, Ordering::Relaxed);
}

/// What the key that leaves a screen is called in its hints.
pub fn leave() -> &'static str {
    leave_word(FROM_MENU.load(Ordering::Relaxed))
}

fn leave_word(from_menu: bool) -> &'static str {
    if from_menu { "back" } else { "quit" }
}

/// Waits under a command's printed report, so it can be read before the menu
/// covers it. True to go back to the menu, false (ctrl-c) to leave `dkit`.
pub fn back_to_menu() -> anyhow::Result<bool> {
    println!("\n  q  back to the menu");
    terminal::enable_raw_mode()?;
    let back = wait_for_choice();
    terminal::disable_raw_mode()?;
    back
}

fn wait_for_choice() -> anyhow::Result<bool> {
    loop {
        if let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            if is_ctrl_c(&key) {
                return Ok(false);
            }
            // The same keys that leave a screen. Quitting is done from the
            // menu, as everywhere else once the menu has been shown.
            if matches!(
                key.code,
                KeyCode::Char('q' | ' ') | KeyCode::Enter | KeyCode::Esc | KeyCode::Backspace
            ) {
                return Ok(true);
            }
        }
    }
}

pub fn is_ctrl_c(key: &KeyEvent) -> bool {
    key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
}

#[cfg(test)]
pub fn render_to_string(width: u16, height: u16, draw: impl FnOnce(&mut ratatui::Frame)) -> String {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal.draw(draw).unwrap();
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buffer[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_leaving_key_is_named_for_where_it_leads() {
        assert_eq!(leave_word(false), "quit");
        assert_eq!(leave_word(true), "back");
        // Nothing in the tests shows the menu, so screens drawn here say quit.
        assert_eq!(leave(), "quit");
    }
}
