//! One-shot text output: what `dkit` prints when it is not running an
//! interactive view. Each module renders to a `String`, so the layout can be
//! tested without a terminal.

pub mod analyze;
pub mod clean;
pub mod doctor;
pub mod installers;
pub mod purge;
pub mod remove;
pub mod runs;
pub mod status;
pub mod uninstall;
pub mod update;

use std::fmt::Write;
use std::io::IsTerminal;
use std::path::Path;
use std::time::Duration;

use deskit_core::format;

/// How to dress the output for wherever it is going.
#[derive(Debug, Clone, Copy)]
pub struct Style {
    pub color: bool,
    pub width: usize,
}

/// One colour per group in a breakdown. Chosen to stay distinct on both light
/// and dark terminal themes.
const HUES: [&str; 6] = ["36", "35", "33", "32", "34", "31"];
/// Stand-ins for the hues when colour is off, so segments stay tellable apart.
const SHADES: [&str; 4] = ["█", "▓", "▒", "░"];

impl Style {
    /// Colour and full width for a person at a terminal; neither when piped,
    /// when `NO_COLOR` is set, or on a terminal that cannot show it.
    pub fn detect() -> Self {
        let tty = std::io::stdout().is_terminal();
        let set = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
        // NO_COLOR and FORCE_COLOR are the conventions most tools follow.
        let color = !set("NO_COLOR")
            && (set("FORCE_COLOR")
                || (tty
                    && std::env::var("TERM").map_or(true, |term| term != "dumb")
                    && escapes_work()));
        let width = if tty {
            ratatui::crossterm::terminal::size().map_or(80, |(columns, _)| columns as usize)
        } else {
            80
        };
        Self {
            color,
            width: width.clamp(60, 96),
        }
    }

    #[cfg(test)]
    pub const fn plain() -> Self {
        Self {
            color: false,
            width: 80,
        }
    }

    fn paint(&self, code: &str, text: &str) -> String {
        if self.color && !text.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    pub fn bold(&self, text: &str) -> String {
        self.paint("1", text)
    }

    pub fn dim(&self, text: &str) -> String {
        self.paint("2", text)
    }

    pub fn title(&self, text: &str) -> String {
        self.paint("1;36", text)
    }

    pub fn good(&self, text: &str) -> String {
        self.paint("32", text)
    }

    pub fn warn(&self, text: &str) -> String {
        self.paint("33", text)
    }

    pub fn bad(&self, text: &str) -> String {
        self.paint("31", text)
    }

    /// Colour for the `index`-th group of a breakdown.
    pub fn hue(&self, index: usize, text: &str) -> String {
        self.paint(HUES[index % HUES.len()], text)
    }

    pub fn hue_bold(&self, index: usize, text: &str) -> String {
        self.paint(&format!("1;{}", HUES[index % HUES.len()]), text)
    }

    /// The block character for the `index`-th group: always solid in colour,
    /// a different shade per group without it.
    pub fn block(&self, index: usize) -> &'static str {
        if self.color {
            SHADES[0]
        } else {
            SHADES[index % SHADES.len()]
        }
    }

    /// Green with headroom, amber when tight, red when nearly full.
    pub fn level(&self, fraction: f64, text: &str) -> String {
        if fraction >= 0.85 {
            self.bad(text)
        } else if fraction >= 0.60 {
            self.warn(text)
        } else {
            self.good(text)
        }
    }

    /// A usage bar, coloured by how full it is.
    pub fn meter(&self, fraction: f64, width: usize) -> String {
        let filled = cells(fraction, width);
        format!(
            "{}{}",
            self.level(fraction, &"█".repeat(filled)),
            self.dim(&"░".repeat(width - filled))
        )
    }

    /// A proportional bar drawn to an eighth of a cell, so small shares still
    /// show as a sliver instead of vanishing. `paint` colours the filled part.
    pub fn share_bar(&self, fraction: f64, width: usize, paint: impl Fn(&str) -> String) -> String {
        const PARTIAL: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];
        let eighths = (fraction.clamp(0.0, 1.0) * (width * 8) as f64).round() as usize;
        // Anything above zero gets at least the thinnest sliver.
        let eighths = if fraction > 0.0 { eighths.max(1) } else { 0 };
        let (full, part) = (eighths / 8, eighths % 8);
        let used = full + usize::from(part > 0);
        format!(
            "{}{}",
            paint(&format!("{}{}", "█".repeat(full), PARTIAL[part])),
            self.dim(&"░".repeat(width - used))
        )
    }

    /// Spaces that push `right` to the right edge when it follows `left`.
    pub fn gap(&self, left: &str, right: &str) -> String {
        let used = 2 + columns(left) + columns(right);
        " ".repeat(self.width.saturating_sub(used).max(2))
    }
}

/// Whether the terminal acts on escape codes, for colour and for a line that
/// is written over. A classic Windows console shows them as text until the
/// program asks it not to, which this does; everywhere else they just work.
pub fn escapes_work() -> bool {
    #[cfg(windows)]
    {
        ratatui::crossterm::ansi_support::supports_ansi()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

pub fn cells(fraction: f64, width: usize) -> usize {
    ((fraction.clamp(0.0, 1.0) * width as f64).round() as usize).min(width)
}

pub fn fraction(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 / whole as f64).clamp(0.0, 1.0)
    }
}

/// Columns a string occupies. Counts characters, which is right for the
/// plain text measured here.
pub fn columns(text: &str) -> usize {
    text.chars().count()
}

/// Shortens `text` to `max` columns by replacing its middle with `…`, which
/// keeps both the start of a path and the file name at its end readable.
pub fn squeeze(text: &str, max: usize) -> String {
    let length = columns(text);
    if length <= max || max < 5 {
        return text.to_string();
    }
    let keep = max - 1;
    let head = keep / 2;
    let tail = keep - head;
    let chars: Vec<char> = text.chars().collect();
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[length - tail..]);
    out
}

/// `/Users/sam/Library/Caches/x` → `~/Library/Caches/x`.
///
/// The short form is written with `/` on every system, Windows included,
/// where shells accept it. A path outside home is shown as the system
/// writes it.
pub fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) => format!("~/{}", slashes(rest)),
        Err(_) => path.display().to_string(),
    }
}

/// A relative path written with `/` between its parts on every system.
pub fn slashes(path: &Path) -> String {
    let parts: Vec<_> = path
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect();
    parts.join("/")
}

/// The separator to end a shown folder path with: whichever it already uses.
pub fn dir_mark(shown: &str) -> char {
    if shown.contains('\\') { '\\' } else { '/' }
}

/// A number of whole days in its largest sensible unit: `45 days`,
/// `13 months`, `2 years`.
fn days_text(days: u64) -> String {
    match days {
        0..60 => plural(days, "day", "days"),
        60..730 => format!("{} months", days / 30),
        _ => format!("{} years", days / 365),
    }
}

/// How long a project has gone without activity, from whole days.
pub fn idle_text(days: Option<u64>) -> String {
    match days {
        None => "activity unknown".to_string(),
        Some(0) => "active today".to_string(),
        Some(days) => format!("idle {}", days_text(days)),
    }
}

/// How long ago a file arrived, from whole days.
pub fn age_text(days: Option<u64>) -> String {
    match days {
        None => "age unknown".to_string(),
        Some(0) => "arrived today".to_string(),
        Some(days) => format!("{} old", days_text(days)),
    }
}

/// Width of the bar beside each row of a preview.
pub const ROW_BAR: usize = 14;

/// One row of a preview: size, an optional share bar, a path, and a note at
/// the right edge. `whole` leaves a long path uncut, for reading or copying;
/// otherwise its start is cut, since the end is what tells paths apart.
pub fn size_row(
    o: &mut String,
    bytes: u64,
    bar: Option<&str>,
    path: &str,
    note: &str,
    whole: bool,
    style: Style,
) {
    // 2 indent + 9 size + 2, then the bar and its 2 when there is one.
    let lead = 13 + bar.map_or(0, |_| ROW_BAR + 2);
    let room = style.width.saturating_sub(lead + 2 + columns(note));
    let path = if whole {
        path.to_string()
    } else {
        squeeze_start(path, room)
    };
    let pad = " ".repeat(room.saturating_sub(columns(&path)));
    let _ = writeln!(
        o,
        "  {:>9}  {}{path}{pad}  {}",
        format::bytes(bytes),
        bar.map_or(String::new(), |bar| format!("{bar}  ")),
        style.dim(note)
    );
}

/// The folders a preview did not look in because a cloud service keeps them
/// in sync, each with its service, and one line saying why that matters.
pub fn synced_section<'a>(
    o: &mut String,
    folders: impl Iterator<Item = (&'a Path, &'a str)>,
    home: &Path,
    style: Style,
) {
    let room = style.width.saturating_sub(4);
    let mut any = false;
    for (path, service) in folders {
        if !any {
            let _ = writeln!(o, "  {}", style.bold("Synced folders, left alone"));
            any = true;
        }
        let note = format!("  {service}");
        let shown = squeeze(&tilde(path, home), room.saturating_sub(columns(&note)));
        let _ = writeln!(o, "  {shown}{}", style.dim(&note));
    }
    if any {
        let why = "Not looked in: removing something from a synced folder removes it from \
                   your other devices too.";
        for line in wrap(why, room) {
            let _ = writeln!(o, "  {}", style.dim(&line));
        }
        let _ = writeln!(o);
    }
}

/// The line that stands in for rows a preview did not list.
pub fn more_line(o: &mut String, count: usize, bytes: u64, style: Style) {
    if count > 0 {
        let _ = writeln!(
            o,
            "  {:>9}  {}",
            "",
            style.dim(&format!("+ {count} more · {}", format::bytes(bytes)))
        );
    }
}

/// Shortens `text` to `max` columns by cutting its start, for paths whose
/// last folders say more than their first.
pub fn squeeze_start(text: &str, max: usize) -> String {
    let length = columns(text);
    if length <= max || max < 5 {
        return text.to_string();
    }
    let tail: String = text.chars().skip(length - (max - 1)).collect();
    format!("…{tail}")
}

/// Breaks a sentence into lines of at most `width` columns, at spaces. A
/// single word longer than that, such as a path, is shortened to fit.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(5);
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let word = squeeze(word, width);
        match lines.last_mut() {
            Some(line) if columns(line) + 1 + columns(&word) <= width => {
                line.push(' ');
                line.push_str(&word);
            }
            _ => lines.push(word),
        }
    }
    lines
}

/// A length of time in its largest sensible unit: `7 days`, `3 hours`.
pub fn span(d: Duration) -> String {
    let secs = d.as_secs();
    match secs {
        0..60 => "under a minute".to_string(),
        60..3_600 => plural(secs / 60, "minute", "minutes"),
        3_600..86_400 => plural(secs / 3_600, "hour", "hours"),
        _ => plural(secs / 86_400, "day", "days"),
    }
}

pub fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", count(n), if n == 1 { one } else { many })
}

/// `1234567` → `1,234,567`.
pub fn count(n: u64) -> String {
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
    use super::*;

    #[test]
    fn plain_style_adds_no_escape_codes() {
        let style = Style::plain();
        for text in [
            style.bold("a"),
            style.dim("a"),
            style.title("a"),
            style.hue(3, "a"),
            style.level(0.9, "a"),
            style.meter(0.5, 10),
        ] {
            assert!(!text.contains('\x1b'), "{text:?}");
        }
        assert_eq!(style.meter(0.5, 10), "█████░░░░░");
    }

    #[test]
    fn colour_style_wraps_and_resets() {
        let style = Style {
            color: true,
            width: 80,
        };
        assert_eq!(style.bold("x"), "\x1b[1mx\x1b[0m");
        assert_eq!(style.bold(""), "");
        assert_eq!(style.block(2), "█");
        assert_eq!(Style::plain().block(2), "▒");
    }

    #[test]
    fn gap_right_aligns_and_never_collapses() {
        let style = Style::plain();
        let (left, right) = ("Title", "note");
        let line = format!("  {left}{}{right}", style.gap(left, right));
        assert_eq!(columns(&line), 80);
        assert_eq!(style.gap(&"x".repeat(200), "y"), "  ");
    }

    #[test]
    fn share_bar_shows_slivers_and_keeps_its_width() {
        let style = Style::plain();
        let bar = |fraction| style.share_bar(fraction, 8, |s| s.to_string());
        assert_eq!(bar(0.0), "░░░░░░░░");
        assert_eq!(bar(0.0001), "▏░░░░░░░");
        assert_eq!(bar(0.5), "████░░░░");
        assert_eq!(bar(0.56), "████▌░░░");
        assert_eq!(bar(1.0), "████████");
        assert_eq!(bar(9.0), "████████");
        for i in 0..=100 {
            assert_eq!(columns(&bar(f64::from(i) / 100.0)), 8, "{i}%");
        }
    }

    #[test]
    fn squeeze_keeps_both_ends() {
        assert_eq!(squeeze("short", 10), "short");
        assert_eq!(
            squeeze("~/Library/Developer/Xcode/file.txt", 21),
            "~/Library/…e/file.txt"
        );
        assert_eq!(columns(&squeeze(&"x".repeat(500), 40)), 40);
        assert_eq!(squeeze("abcdefgh", 3), "abcdefgh");
        assert_eq!(squeeze_start("short", 10), "short");
        assert_eq!(
            squeeze_start("~/Workspace/personal/app/node_modules/", 22),
            "…nal/app/node_modules/"
        );
        assert_eq!(columns(&squeeze_start(&"x".repeat(500), 40)), 40);
    }

    #[test]
    fn wrap_breaks_at_spaces_and_shortens_what_cannot_fit() {
        assert_eq!(wrap("one two three", 80), ["one two three"]);
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("one  two\nthree", 3), ["one", "two", "three"]);
        assert!(wrap("", 10).is_empty());
        let long = format!("see /a/{} now", "x".repeat(100));
        for line in wrap(&long, 20) {
            assert!(columns(&line) <= 20, "{line}");
        }
    }

    #[test]
    fn helpers() {
        assert_eq!(cells(0.5, 10), 5);
        assert_eq!(cells(7.0, 10), 10);
        assert_eq!(cells(-1.0, 10), 0);
        assert_eq!(fraction(1, 0), 0.0);
        assert_eq!(plural(1, "item", "items"), "1 item");
        assert_eq!(plural(1500, "item", "items"), "1,500 items");
        assert_eq!(count(1234567), "1,234,567");
        assert_eq!(
            tilde(Path::new("/home/sam/a/b"), Path::new("/home/sam")),
            "~/a/b"
        );
        assert_eq!(tilde(Path::new("/tmp/x"), Path::new("/home/sam")), "/tmp/x");
        assert_eq!(
            slashes(&Path::new("a").join("b").join("c.txt")),
            "a/b/c.txt"
        );
        assert_eq!(dir_mark("~/a/b"), '/');
        assert_eq!(dir_mark(r"D:\data\cache"), '\\');
        for (days, text) in [
            (None, "activity unknown"),
            (Some(0), "active today"),
            (Some(1), "idle 1 day"),
            (Some(59), "idle 59 days"),
            (Some(60), "idle 2 months"),
            (Some(729), "idle 24 months"),
            (Some(730), "idle 2 years"),
        ] {
            assert_eq!(idle_text(days), text);
        }
        for (days, text) in [
            (None, "age unknown"),
            (Some(0), "arrived today"),
            (Some(1), "1 day old"),
            (Some(59), "59 days old"),
            (Some(60), "2 months old"),
            (Some(730), "2 years old"),
        ] {
            assert_eq!(age_text(days), text);
        }
    }
}
