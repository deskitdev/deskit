//! The one-shot `dkit analyze` report.

use std::fmt::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deskit_core::analyze::{Command, Covered, Report, Rescan, Scanned};
use deskit_core::format;

use super::{Style, columns, count, fraction, plural, span, squeeze, squeeze_start, wrap};

const BAR: usize = 16;
/// Columns before an entry's name: indent, size, bar and share.
const LEAD: usize = 2 + 9 + 2 + BAR + 2 + 6 + 2;

/// The short mark beside a covered entry: `clean: app-caches`.
pub fn mark(covered: &Covered) -> String {
    let command = match covered.command {
        Command::Clean => "clean",
        Command::Purge => "purge",
    };
    let off = if covered.on_by_default { "" } else { ", off" };
    format!("{command}: {}{off}", covered.id)
}

/// What a mark means for this entry and how to find out more. It never
/// says the entry would be removed: only the command's preview knows.
pub fn hint(covered: &Covered) -> String {
    let id = &covered.id;
    match (covered.command, covered.on_by_default) {
        (Command::Clean, true) => format!(
            "`dkit clean` covers this (rule {id}). `dkit clean --dry-run` shows whether it \
             would be removed now."
        ),
        (Command::Clean, false) => format!(
            "`dkit clean` covers this only when asked: rule {id} is off by default. \
             `dkit clean --include {id} --dry-run` shows what it would remove."
        ),
        (Command::Purge, _) => format!(
            "`dkit purge` covers this ({id}). `dkit purge <folder> --dry-run` on the folder \
             that holds the project shows whether it would be removed now."
        ),
    }
}

/// How a report was made, when it is not a full count made just now: the
/// note under its heading says so.
#[derive(Debug, Clone, Copy, Default)]
pub struct Made {
    /// How old the report is, when it is a saved one.
    pub saved: Option<Duration>,
    /// What a quick rescan read again, and how long ago the full count it
    /// took the rest from was made.
    pub rescan: Option<(Rescan, Duration)>,
}

impl Made {
    /// From what `scan_or_saved` answered, `now` being when it was asked.
    pub fn of(scanned: &Scanned, now: SystemTime) -> Self {
        let ago = |unix: u64| {
            now.duration_since(UNIX_EPOCH + Duration::from_secs(unix))
                .unwrap_or_default()
        };
        Self {
            saved: scanned.from_saved.then(|| ago(scanned.scanned_unix)),
            rescan: scanned
                .rescan
                .map(|rescan| (rescan, ago(rescan.full_scan_unix))),
        }
    }

    fn note(&self) -> Option<String> {
        match (self.saved, self.rescan) {
            (None, None) => None,
            (Some(age), None) => Some(from_saved(age)),
            (saved, Some((rescan, full))) => Some(quick(saved, &rescan, full)),
        }
    }
}

fn ago(age: Duration) -> String {
    format!("{} ago", span(age))
}

/// Says that the report is a saved one, how old it is, and how to have a
/// new one.
fn from_saved(age: Duration) -> String {
    format!("From a scan {}. `--fresh` scans again.", ago(age))
}

/// Says that only some folders were read, what the rest is from, what that
/// can miss, and how to count everything. `saved` is set when the quick
/// rescan's report is itself a saved one.
fn quick(saved: Option<Duration>, rescan: &Rescan, full: Duration) -> String {
    // The scanned folder is always read, and the heading counts only the
    // folders inside it: so does this, so the two numbers agree.
    let read = rescan.folders_read.saturating_sub(1);
    let of = (rescan.folders_reused + rescan.folders_read).saturating_sub(1);
    let read = format!(
        "{} of {} again",
        count(read),
        plural(of, "folder", "folders")
    );
    let start = match saved {
        None => format!("Read {read}"),
        Some(age) => format!("From a scan {} that read {read}", ago(age)),
    };
    format!(
        "{start}; the rest is from the full count {}. A file that only grew or shrank in place \
         may be missed. `--fresh` counts everything.",
        ago(full)
    )
}

/// `limit` caps how many entries are listed; the totals always cover
/// everything. `made` says whether the report is a saved one or a quick
/// rescan, for the note under the heading.
pub fn render(r: &Report, limit: usize, made: Made, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;

    let total = format::bytes(r.total_bytes);
    let counts = format!(
        " · {} · {}",
        plural(r.file_count, "file", "files"),
        plural(r.dir_count, "folder", "folders")
    );
    // A long path gives way from its start, so the line stays in the width
    // and the folder's own name stays readable.
    let room = style
        .width
        .saturating_sub(4 + columns(&total) + columns(&counts));
    let _ = writeln!(
        o,
        "\n  {}  {}{}",
        style.title(&squeeze_start(&r.root.display().to_string(), room)),
        style.bold(&total),
        style.dim(&counts)
    );
    if let Some(note) = made.note() {
        for line in wrap(&note, style.width.saturating_sub(4)) {
            let _ = writeln!(o, "  {}", style.dim(&line));
        }
    }
    let _ = writeln!(o);

    let (mut clean, mut purge, mut off) = (false, false, false);
    for e in r.entries.iter().take(limit) {
        let share = fraction(e.bytes, r.total_bytes);
        let mut name = format!("{}{}", e.name, if e.is_dir { "/" } else { "" });
        let mut note = String::new();
        if let Some(covered) = &e.covered_by {
            match covered.command {
                Command::Clean => clean = true,
                Command::Purge => purge = true,
            }
            off |= !covered.on_by_default;
            note = format!("  {}", mark(covered));
            // The name gives way so the mark stays whole and in the width.
            let room = style.width.saturating_sub(LEAD + columns(&note));
            name = squeeze(&name, room.max(8));
        }
        let _ = writeln!(
            o,
            "  {:>9}  {}  {}  {name}{}",
            format::bytes(e.bytes),
            style.share_bar(share, BAR, |s| style.title(s)),
            style.dim(&format!("{:>5.1}%", share * 100.0)),
            style.dim(&note)
        );
    }
    if r.entries.len() > limit {
        let rest = &r.entries[limit..];
        let _ = writeln!(
            o,
            "  {:>9}  {}",
            "",
            style.dim(&format!(
                "+ {} more · {}",
                rest.len(),
                format::bytes(rest.iter().map(|e| e.bytes).sum())
            ))
        );
    }
    if r.entries.is_empty() {
        let _ = writeln!(o, "  {}", style.dim("This folder is empty."));
    }

    if !r.largest_files.is_empty() {
        let _ = writeln!(o, "\n  {}", style.bold("Largest files"));
        for f in &r.largest_files {
            let shown = match f.path.strip_prefix(&r.root) {
                Ok(inside) => super::slashes(inside),
                Err(_) => f.path.display().to_string(),
            };
            let shown = squeeze(&shown, style.width.saturating_sub(13));
            let _ = writeln!(o, "  {:>9}  {shown}", format::bytes(f.bytes));
        }
    }

    if clean || purge {
        let mut text = String::from(
            "Marked entries are ones a cleanup command covers. That does not mean they would \
             be removed now:",
        );
        let previews: Vec<&str> = [
            clean.then_some("`dkit clean --dry-run`"),
            purge.then_some("`dkit purge <folder> --dry-run`"),
        ]
        .into_iter()
        .flatten()
        .collect();
        text.push_str(&format!(
            " {} {} that.",
            previews.join(" and "),
            if previews.len() == 1 { "shows" } else { "show" }
        ));
        if off {
            text.push_str(
                " A rule marked off only runs when named: `dkit clean --include <rule>`.",
            );
        }
        let _ = writeln!(o);
        for line in wrap(&text, style.width.saturating_sub(4)) {
            let _ = writeln!(o, "  {}", style.dim(&line));
        }
    }

    if r.unreadable > 0 {
        let _ = writeln!(
            o,
            "\n  {}",
            style.warn(&format!(
                "{} could not be read (permission denied).",
                plural(r.unreadable, "item", "items")
            ))
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fs;

    use deskit_core::analyze::{Options, scan};

    use super::*;

    #[test]
    fn lists_largest_first_and_summarises_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        for (name, len) in [("big", 400_000), ("mid", 90_000), ("small", 20_000)] {
            fs::create_dir(dir.path().join(name)).unwrap();
            fs::write(dir.path().join(name).join("f.bin"), vec![1u8; len]).unwrap();
        }
        let report = scan(dir.path(), &Options { top_files: 2 }).unwrap();

        let text = render(&report, 2, Made::default(), Style::plain());
        let position = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("{needle}\n{text}"))
        };
        assert!(position("big/") < position("mid/"));
        assert!(!text.contains("small/"));
        assert!(text.contains("+ 1 more ·"));
        assert!(text.contains("3 files · 3 folders"));
        assert!(text.contains("Largest files") && text.contains("big/f.bin"));
        assert!(!text.contains('\x1b'));

        assert!(render(&report, 10, Made::default(), Style::plain()).contains("small/"));

        // A file deep in the tree is shortened to fit, keeping its name.
        let deep = dir.path().join("a".repeat(40)).join("b".repeat(40));
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("huge.bin"), vec![1u8; 900_000]).unwrap();
        let report = scan(dir.path(), &Options { top_files: 2 }).unwrap();
        let style = Style::plain();
        let text = render(&report, 10, Made::default(), style);
        assert!(text.contains("…") && text.contains("huge.bin"), "{text}");
        assert!(text.lines().all(|l| columns(l) <= style.width), "{text}");
    }

    fn covered(command: Command, id: &str, on: bool) -> Covered {
        Covered {
            command,
            id: id.into(),
            name: "A name".into(),
            on_by_default: on,
        }
    }

    #[test]
    fn covered_entries_are_marked_and_the_report_says_what_a_mark_means() {
        let dir = tempfile::tempdir().unwrap();
        let long = "a-very-long-folder-name-".repeat(6);
        for name in ["node_modules", "cache", "src", long.as_str()] {
            fs::create_dir(dir.path().join(name)).unwrap();
            fs::write(dir.path().join(name).join("f.bin"), vec![1u8; 5_000]).unwrap();
        }
        let mut report = scan(dir.path(), &Options { top_files: 0 }).unwrap();
        let plain = render(&report, 10, Made::default(), Style::plain());
        assert!(
            !plain.contains("Marked") && !plain.contains("clean"),
            "{plain}"
        );

        let mark_on = |report: &mut Report, name: &str, covered: Covered| {
            let entry = report.entries.iter_mut().find(|e| e.name == name).unwrap();
            entry.covered_by = Some(covered);
        };
        mark_on(
            &mut report,
            "node_modules",
            covered(Command::Purge, "node-modules", true),
        );
        let text = render(&report, 10, Made::default(), Style::plain());
        assert!(
            text.contains("node_modules/  purge: node-modules\n"),
            "{text}"
        );
        assert!(text.contains("src/\n"));
        // The explanation wraps, so it is read here without its line breaks.
        let flat = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let said = flat(&text);
        assert!(said.contains("That does not mean they would be removed now"));
        assert!(said.contains("`dkit purge <folder> --dry-run` shows that."));
        assert!(!text.contains("dkit clean"), "{text}");

        mark_on(
            &mut report,
            "cache",
            covered(Command::Clean, "app-caches", true),
        );
        mark_on(
            &mut report,
            &long,
            covered(Command::Clean, "model-downloads", false),
        );
        let text = render(&report, 10, Made::default(), Style::plain());
        assert!(text.contains("cache/  clean: app-caches\n"), "{text}");
        assert!(text.contains("…") && text.contains("  clean: model-downloads, off\n"));
        let said = flat(&text);
        assert!(said.contains("`dkit clean --dry-run` and `dkit purge <folder> --dry-run` show"));
        assert!(said.contains("`dkit clean --include <rule>`"));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");
        assert!(text.lines().all(|l| l == l.trim_end()), "{text:?}");

        // A mark on an entry the limit leaves out brings no explanation.
        let cut = render(&report, 0, Made::default(), Style::plain());
        assert!(!cut.contains("Marked"), "{cut}");
    }

    #[test]
    fn a_hint_points_at_the_preview_and_never_promises_removal() {
        let on = hint(&covered(Command::Clean, "app-caches", true));
        assert!(on.contains("rule app-caches") && on.contains("`dkit clean --dry-run`"));
        let off = hint(&covered(Command::Clean, "model-downloads", false));
        assert!(off.contains("off by default"));
        assert!(off.contains("`dkit clean --include model-downloads --dry-run`"));
        let purge = hint(&covered(Command::Purge, "node-modules", true));
        assert!(purge.contains("`dkit purge <folder> --dry-run`"));
        for text in [on, off, purge] {
            assert!(
                !text.contains("will be") && !text.contains("safe to"),
                "{text}"
            );
        }
        assert_eq!(
            mark(&covered(Command::Purge, "rust-target", true)),
            "purge: rust-target"
        );
    }

    fn saved(secs: u64) -> Made {
        Made {
            saved: Some(Duration::from_secs(secs)),
            rescan: None,
        }
    }

    #[test]
    fn a_saved_report_says_how_old_it_is_under_the_heading() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("big")).unwrap();
        fs::write(dir.path().join("big/f.bin"), vec![1u8; 4_000]).unwrap();
        let report = scan(dir.path(), &Options::default()).unwrap();

        let fresh = render(&report, 10, Made::default(), Style::plain());
        assert!(!fresh.contains("From a scan"), "{fresh}");

        let style = Style::plain();
        let text = render(&report, 10, saved(200), style);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[2], "  From a scan 3 minutes ago. `--fresh` scans again.",
            "{text}"
        );
        assert_eq!(lines[3], "");
        assert!(text.lines().all(|l| columns(l) <= style.width), "{text}");
        let soon = render(&report, 10, saved(20), style);
        assert!(soon.contains("From a scan under a minute ago."), "{soon}");
        let one = render(&report, 10, saved(61), style);
        assert!(one.contains("From a scan 1 minute ago."), "{one}");
    }

    #[test]
    fn a_quick_rescan_says_what_it_read_again_and_what_it_may_miss() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("big")).unwrap();
        fs::write(dir.path().join("big/f.bin"), vec![1u8; 4_000]).unwrap();
        let report = scan(dir.path(), &Options::default()).unwrap();
        let now = UNIX_EPOCH + Duration::from_secs(1_900_000_000);
        let unix = |ago: u64| 1_900_000_000 - ago;
        // The scanned folder is among those read, and the heading counts
        // only the folders inside it; the note counts as the heading does.
        let scanned = |from_saved: bool, reused: u64, read: u64| Scanned {
            report: report.clone(),
            from_saved,
            scanned_unix: unix(if from_saved { 200 } else { 0 }),
            rescan: Some(Rescan {
                full_scan_unix: unix(5 * 3_600 + 600),
                folders_reused: reused,
                folders_read: read,
            }),
        };
        let flat = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");

        let style = Style::plain();
        let made = Made::of(&scanned(false, 183_270, 1_205), now);
        let text = render(&report, 10, made, style);
        let lines: Vec<&str> = text.lines().collect();
        assert!(
            lines[2].starts_with("  Read 1,204 of 184,474 folders again;"),
            "{text}"
        );
        assert!(
            flat(&text).contains(
                "Read 1,204 of 184,474 folders again; the rest is from the full count 5 hours \
                 ago. A file that only grew or shrank in place may be missed. `--fresh` counts \
                 everything."
            ),
            "{text}"
        );
        assert!(!text.contains("From a scan"), "{text}");

        // Asked again within minutes: the saved report of a quick rescan
        // says both how old it is and what it read.
        let made = Made::of(&scanned(true, 183_270, 1_205), now);
        let said = flat(&render(&report, 10, made, style));
        assert!(
            said.contains(
                "From a scan 3 minutes ago that read 1,204 of 184,474 folders again; the rest \
                 is from the full count 5 hours ago."
            ),
            "{said}"
        );
        assert!(!said.contains("scans again"), "{said}");

        // A full count made now says nothing; a saved one only its age.
        let full = Scanned {
            rescan: None,
            ..scanned(false, 0, 0)
        };
        assert!(Made::of(&full, now).note().is_none());
        let saved_full = Scanned {
            rescan: None,
            ..scanned(true, 0, 0)
        };
        assert_eq!(
            Made::of(&saved_full, now).note().unwrap(),
            "From a scan 3 minutes ago. `--fresh` scans again."
        );

        // The note wraps within every width, whatever the numbers.
        for reused in [183_270, 98_765_432_100] {
            for width in [60, 80, 96] {
                let style = Style {
                    width,
                    ..Style::plain()
                };
                for from_saved in [false, true] {
                    let made = Made::of(&scanned(from_saved, reused, 12_345_678_901), now);
                    let text = render(&report, 10, made, style);
                    assert!(text.lines().all(|l| columns(l) <= width), "{text}");
                    assert!(text.lines().all(|l| l == l.trim_end()), "{text:?}");
                }
            }
        }
        let made = Made::of(&scanned(false, 98_765_432_100, 12_345_678_901), now);
        let said = flat(&render(&report, 10, made, style));
        assert!(
            said.contains("Read 12,345,678,900 of 111,111,111,000 folders again;"),
            "{said}"
        );
    }

    #[test]
    fn empty_folder() {
        let dir = tempfile::tempdir().unwrap();
        let report = scan(dir.path(), &Options::default()).unwrap();
        assert!(
            render(&report, 10, Made::default(), Style::plain()).contains("This folder is empty.")
        );
    }
}
