//! The one-shot `dkit analyze` report.

use std::fmt::Write;

use deskit_core::analyze::Report;
use deskit_core::format;

use super::{Style, fraction, plural};

const BAR: usize = 16;

/// `limit` caps how many entries are listed; the totals always cover everything.
pub fn render(r: &Report, limit: usize, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;

    let _ = writeln!(
        o,
        "\n  {}  {}{}\n",
        style.title(&r.root.display().to_string()),
        style.bold(&format::bytes(r.total_bytes)),
        style.dim(&format!(
            " · {} · {}",
            plural(r.file_count, "file", "files"),
            plural(r.dir_count, "folder", "folders")
        ))
    );

    for e in r.entries.iter().take(limit) {
        let share = fraction(e.bytes, r.total_bytes);
        let _ = writeln!(
            o,
            "  {:>9}  {}  {}  {}{}",
            format::bytes(e.bytes),
            style.share_bar(share, BAR, |s| style.title(s)),
            style.dim(&format!("{:>5.1}%", share * 100.0)),
            e.name,
            if e.is_dir { "/" } else { "" }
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
            let _ = writeln!(o, "  {:>9}  {shown}", format::bytes(f.bytes));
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

        let text = render(&report, 2, Style::plain());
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

        assert!(render(&report, 10, Style::plain()).contains("small/"));
    }

    #[test]
    fn empty_folder() {
        let dir = tempfile::tempdir().unwrap();
        let report = scan(dir.path(), &Options::default()).unwrap();
        assert!(render(&report, 10, Style::plain()).contains("This folder is empty."));
    }
}
