//! The `dkit doctor` report.
//!
//! What there is to note comes first, under its own heading, so it stands
//! out by where it is and what it says and not by colour. A check with
//! nothing to say gets one quiet line.

use std::fmt::Write;
use std::path::Path;

use deskit_core::doctor::{Check, Report, State};

use super::{Style, columns, plural, squeeze, tilde, wrap};

pub fn render(report: &Report, home: &Path, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;
    let (title, note) = (
        "Doctor",
        format!(
            "{} · changes nothing",
            plural(report.checks.len() as u64, "check", "checks")
        ),
    );
    let _ = writeln!(
        o,
        "\n  {}{}{}",
        style.title(title),
        style.gap(title, &note),
        style.dim(&note)
    );

    let of = |state: State| -> Vec<&Check> {
        report.checks.iter().filter(|c| c.state == state).collect()
    };
    let (notes, unknown, quiet) = (of(State::Note), of(State::Unknown), of(State::Ok));
    // Headings only earn their lines when there is more than one group.
    let grouped = !notes.is_empty() || !unknown.is_empty();
    let label = report
        .checks
        .iter()
        .map(|check| columns(check.title))
        .max()
        .unwrap_or(0);

    if !notes.is_empty() {
        let _ = writeln!(o, "\n  {}", style.bold("Worth knowing"));
        for check in &notes {
            noted(o, check, home, style);
        }
    }
    let mut lines = |heading: &str, checks: &[&Check]| {
        if checks.is_empty() {
            return;
        }
        let _ = writeln!(o);
        if grouped {
            let _ = writeln!(o, "  {}", style.bold(heading));
        }
        for check in checks {
            let room = style.width.saturating_sub(2 + label + 2);
            // Under its heading the reason alone says it.
            let summary = check
                .summary
                .strip_prefix("Could not be checked: ")
                .unwrap_or(&check.summary);
            for (at, line) in wrap(summary, room).iter().enumerate() {
                let name = if at == 0 { check.title } else { "" };
                let _ = writeln!(o, "  {name:<label$}  {}", style.dim(line));
            }
        }
    };
    lines("Could not be checked", &unknown);
    lines("Nothing to note", &quiet);

    let _ = writeln!(o);
    if !grouped {
        let _ = writeln!(o, "  {}", style.good("Nothing needs attention."));
    }
    if let Some(limits) = &report.limits {
        for line in wrap(limits, style.width.saturating_sub(2)) {
            let _ = writeln!(o, "  {}", style.dim(&line));
        }
    }
    out
}

/// One check that has something to say: what, about which files, and what
/// the person can do.
fn noted(o: &mut String, check: &Check, home: &Path, style: Style) {
    let room = style.width.saturating_sub(4);
    let _ = writeln!(o, "\n  {}", style.bold(check.title));
    for line in wrap(&check.summary, room) {
        let _ = writeln!(o, "    {line}");
    }
    for item in &check.items {
        let shown = match &item.path {
            Some(path) => tilde(path, home),
            None => item.name.clone(),
        };
        let shown = squeeze(&shown, room);
        let _ = writeln!(o, "    {shown}");
        // On a line of its own: beside a long path there is no room to
        // show either in full.
        if let Some(detail) = item.detail.as_deref() {
            let detail = squeeze(detail, room.saturating_sub(2));
            let _ = writeln!(o, "      {}", style.dim(&detail));
        }
    }
    if let Some(advice) = &check.advice {
        for line in wrap(advice, room) {
            let _ = writeln!(o, "    {}", style.dim(&line));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use deskit_core::doctor::Item;

    use super::*;

    fn check(id: &'static str, title: &'static str, state: State, summary: &str) -> Check {
        Check {
            id,
            title,
            state,
            summary: summary.to_string(),
            items: Vec::new(),
            advice: None,
        }
    }

    fn healthy() -> Report {
        Report {
            checked_unix: 1_800_000_000,
            checks: vec![
                check(
                    "disk_space",
                    "Disk space",
                    State::Ok,
                    "Startup disk has 421 GB free of 926 GB.",
                ),
                check(
                    "disk_health",
                    "Disk health",
                    State::Ok,
                    "The startup disk reports itself as healthy.",
                ),
                check(
                    "startup_items",
                    "Startup items",
                    State::Ok,
                    "14 startup items, none pointing to a missing program. 8 could not be \
                     checked (started through a shell, for instance).",
                ),
                check(
                    "local_snapshots",
                    "Time Machine snapshots",
                    State::Ok,
                    "No Time Machine snapshots on this disk.",
                ),
            ],
            limits: None,
        }
    }

    fn with_notes() -> Report {
        let mut report = healthy();
        let agents = PathBuf::from("/Users/sam/Library/LaunchAgents");
        report.checks[2] = Check {
            id: "startup_items",
            title: "Startup items",
            state: State::Note,
            summary: "2 startup items point to a program that is no longer there: \
                      com.example.updater, com.example.a-rather-long-name.helper-agent."
                .to_string(),
            items: vec![
                Item {
                    name: "com.example.updater".into(),
                    path: Some(agents.join("com.example.updater.plist")),
                    detail: Some("/Applications/Example.app/Contents/MacOS/updater".into()),
                },
                Item {
                    name: "com.example.a-rather-long-name.helper-agent".into(),
                    path: Some(agents.join("com.example.a-rather-long-name.helper-agent.plist")),
                    detail: Some(format!("/Applications/{}/helper", "Deep/".repeat(30))),
                },
            ],
            advice: Some(
                "Removing the item's file from ~/Library/LaunchAgents, or installing the app \
                 again, resolves it. Deskit leaves these files alone."
                    .into(),
            ),
        };
        report.checks[3] = check(
            "local_snapshots",
            "Time Machine snapshots",
            State::Unknown,
            "Could not be checked: tmutil did not answer in time.",
        );
        report
    }

    fn fits(text: &str, width: usize) {
        for line in text.lines() {
            assert!(columns(line) <= width, "too wide ({width}): {line:?}");
        }
    }

    #[test]
    fn a_healthy_machine_gets_one_quiet_line_per_check() {
        let text = render(&healthy(), Path::new("/Users/sam"), Style::plain());
        assert!(text.contains("Doctor") && text.contains("4 checks · changes nothing"));
        assert!(text.contains("  Disk space              Startup disk has 421 GB free of 926 GB."));
        assert!(text.contains("  Nothing needs attention."));
        for absent in ["Worth knowing", "Could not be checked", "Nothing to note"] {
            assert!(!text.contains(absent), "{absent} in:\n{text}");
        }
        // A long summary continues under its own text, not under the title.
        assert!(
            text.contains("\n                          8 could not be checked (started through"),
            "{text}"
        );
        assert!(!text.contains('\x1b') && !text.contains('!'));
        fits(&text, 80);
    }

    #[test]
    fn notes_come_first_then_what_is_unknown_then_the_rest() {
        let home = Path::new("/Users/sam");
        let text = render(&with_notes(), home, Style::plain());
        let at = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("no {needle:?} in:\n{text}"))
        };
        assert!(at("Worth knowing") < at("Could not be checked"));
        assert!(at("Could not be checked") < at("Nothing to note"));
        assert!(at("Worth knowing") < at("2 startup items point"));
        assert!(at("2 startup items point") < at("~/Library/LaunchAgents/com.example.updater"));
        assert!(
            text.contains(
                "    ~/Library/LaunchAgents/com.example.updater.plist\n      \
                 /Applications/Example.app/Contents/MacOS/updater\n"
            ),
            "{text}"
        );
        assert!(at("/Applications/Example.app") < at("Removing the"));
        assert!(at("Removing the") < at("Could not be checked"));
        assert!(text.contains("  Time Machine snapshots  tmutil did not answer in time.\n"));
        assert!(at("tmutil did not answer in time.") < at("Nothing to note"));
        assert!(at("Nothing to note") < at("Disk space"));
        // The closing line is for a report with nothing in it.
        assert!(!text.contains("Nothing needs attention"));
        assert!(!text.contains('!'));
        for width in [60, 80, 96] {
            let style = Style {
                color: false,
                width,
            };
            fits(&render(&with_notes(), home, style), width);
            fits(&render(&healthy(), home, style), width);
        }
    }

    #[test]
    fn a_system_with_fewer_checks_is_told_so() {
        let mut report = healthy();
        report.checks.truncate(1);
        report.limits = Some(
            "Only disk space is checked on this system so far. The other checks (startup \
             items, settings files, snapshots, logs, disk health) exist for macOS only."
                .into(),
        );
        let text = render(&report, Path::new("/home/sam"), Style::plain());
        assert!(text.contains("1 check · changes nothing"));
        assert!(text.contains("Only disk space is checked on this system so far."));
        assert!(text.contains("Nothing needs attention."));
        fits(&text, 80);
    }

    #[test]
    fn colour_is_never_the_only_thing_that_marks_a_note() {
        let style = Style {
            color: true,
            width: 80,
        };
        let coloured = render(&with_notes(), Path::new("/Users/sam"), style);
        let plain = render(&with_notes(), Path::new("/Users/sam"), Style::plain());
        // No red and no amber anywhere, and the same words either way.
        assert!(!coloured.contains("\x1b[31m") && !coloured.contains("\x1b[33m"));
        let mut stripped = coloured.clone();
        for code in ["\x1b[1m", "\x1b[2m", "\x1b[1;36m", "\x1b[32m", "\x1b[0m"] {
            stripped = stripped.replace(code, "");
        }
        assert_eq!(stripped, plain);
    }

    /// `cargo test -p deskit preview -- --ignored --nocapture`
    #[test]
    #[ignore = "prints a preview, asserts nothing"]
    fn preview_doctor() {
        let home = Path::new("/Users/sam");
        println!("{}", render(&healthy(), home, Style::plain()));
        println!("{}", render(&with_notes(), home, Style::plain()));
    }
}
