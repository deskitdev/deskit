//! The `dkit installers --dry-run` report and the list of what counts as an
//! installer.

use std::fmt::Write;
use std::path::Path;
use std::time::Duration;

use deskit_core::format;
use deskit_core::held::HOLD_PERIOD;
use deskit_core::installers::{Found, Kind, Plan};

use super::clean::recovery;
use super::{
    ROW_BAR, Style, age_text, fraction, more_line, plural, size_row, squeeze, synced_section, tilde,
};

pub struct Context<'a> {
    pub home: &'a Path,
    /// List every file instead of the largest few.
    pub all: bool,
    pub elapsed: Option<Duration>,
}

const SELECTED_SHOWN: usize = 12;
const RECENT_SHOWN: usize = 5;

pub fn render(plan: &Plan, ctx: &Context, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;

    let (title, note) = ("Installers preview", "nothing has been removed");
    let _ = writeln!(
        o,
        "\n  {}{}{}\n",
        style.title(title),
        style.gap(title, note),
        style.dim(note)
    );

    let (selected, recent): (Vec<&Found>, Vec<&Found>) =
        plan.found.iter().partition(|f| f.selected);

    if selected.is_empty() {
        // Names the two folders only when both were looked in.
        let all_looked_in = plan.skipped.iter().all(|s| s.synced_by.is_none());
        let text = if !recent.is_empty() {
            "No installers old enough to remove right now."
        } else if all_looked_in {
            "No installers found in Downloads or on the Desktop."
        } else {
            "No installers found."
        };
        let _ = writeln!(o, "  {}\n", style.bold(text));
    } else {
        summary(o, plan, ctx, style);
        let largest = selected.first().map_or(0, |found| found.bytes);
        let shown = if ctx.all {
            selected.len()
        } else {
            SELECTED_SHOWN
        };
        for found in selected.iter().take(shown) {
            let bar = style.share_bar(fraction(found.bytes, largest), ROW_BAR, |s| style.hue(0, s));
            row(o, found, Some(&bar), ctx, style);
        }
        more(o, &selected, shown, style);
        let _ = writeln!(o);
    }

    if !recent.is_empty() {
        let title = match plan.min_age_days {
            1 => "Arrived in the last day".to_string(),
            days => format!("Arrived in the last {days} days"),
        };
        let note = "not included · --min-age 0 includes them";
        let _ = writeln!(
            o,
            "  {}{}{}",
            style.bold(&title),
            style.gap(&title, note),
            style.dim(note)
        );
        let shown = if ctx.all { recent.len() } else { RECENT_SHOWN };
        for found in recent.iter().take(shown) {
            row(o, found, None, ctx, style);
        }
        more(o, &recent, shown, style);
        let _ = writeln!(o);
    }

    if !plan.unreadable.is_empty() {
        let _ = writeln!(o, "  {}", style.warn("Could not look inside"));
        for path in &plan.unreadable {
            let _ = writeln!(
                o,
                "  {}",
                squeeze(&tilde(path, ctx.home), style.width.saturating_sub(4))
            );
        }
        let _ = writeln!(o);
    }

    let synced = plan
        .skipped
        .iter()
        .filter_map(|s| Some((s.path.as_path(), s.synced_by.as_deref()?)));
    synced_section(o, synced, ctx.home, style);

    let others = plan
        .skipped
        .iter()
        .filter(|s| s.synced_by.is_none())
        .count();
    if others > 0 {
        let _ = writeln!(
            o,
            "  {}\n",
            style.dim(&format!(
                "{} left alone (kept, or not what the name says) · --json lists them",
                plural(others as u64, "entry", "entries")
            ))
        );
    }

    let mut hint = |command: &str, what: &str| {
        let _ = writeln!(
            o,
            "  {}  {}",
            style.bold(&format!("{command:<31}")),
            style.dim(what)
        );
    };
    if !ctx.all && (selected.len() > SELECTED_SHOWN || recent.len() > RECENT_SHOWN) {
        hint("dkit installers --dry-run --all", "list every file");
    }
    hint("dkit installers --kinds", "see what counts as an installer");
    out
}

fn summary(o: &mut String, plan: &Plan, ctx: &Context, style: Style) {
    let mut facts = format!(" · {}", plural(plan.item_count, "file", "files"));
    if let Some(elapsed) = ctx.elapsed {
        let _ = write!(facts, " · scanned in {:.1}s", elapsed.as_secs_f64());
    }
    let _ = writeln!(
        o,
        "  {}{}",
        style.bold(&format!(
            "{} can be removed",
            format::bytes(plan.total_bytes)
        )),
        style.dim(&facts)
    );
    if plan.min_age_days > 0 {
        let _ = writeln!(
            o,
            "  {}",
            style.dim(&format!(
                "Installers that arrived {} ago or earlier.",
                plural(u64::from(plan.min_age_days), "day", "days")
            ))
        );
    }

    // Nothing here is freed at once: an installer has to be downloaded
    // again, so all of it waits out the undo period.
    let days = HOLD_PERIOD.as_secs() / 86_400;
    let _ = writeln!(o);
    let _ = writeln!(
        o,
        "  {} {}",
        format::bytes(plan.total_bytes),
        style.dim(&format!(
            "has to be downloaded again: held {days} days for undo"
        ))
    );
    let _ = writeln!(
        o,
        "  {}",
        style.dim("The space is free after that, or once you run dkit release.")
    );
    let _ = writeln!(o);
}

/// One file: size, an optional bar, its path, and how long ago it arrived
/// at the right edge.
fn row(o: &mut String, found: &Found, bar: Option<&str>, ctx: &Context, style: Style) {
    let path = tilde(&found.path, ctx.home);
    let age = age_text(found.age_days);
    size_row(o, found.bytes, bar, &path, &age, ctx.all, style);
}

fn more(o: &mut String, list: &[&Found], shown: usize, style: Style) {
    let rest = &list[list.len().min(shown)..];
    more_line(o, rest.len(), rest.iter().map(|f| f.bytes).sum(), style);
}

pub fn render_kinds(kinds: &[Kind], style: Style) -> String {
    let mut out = String::new();
    for kind in kinds {
        let _ = writeln!(
            out,
            "\n  {}{}{}",
            style.title(kind.id),
            style.dim(" · "),
            recovery(kind.recovery, style)
        );
        for (index, line) in super::wrap(
            &format!("{}. {}", kind.name, kind.description),
            style.width.saturating_sub(4),
        )
        .iter()
        .enumerate()
        {
            // The kind's name leads, in bold, on the first line only.
            match line.strip_prefix(&format!("{}.", kind.name)) {
                Some(rest) if index == 0 => {
                    let _ = writeln!(out, "  {}{rest}", style.bold(&format!("{}.", kind.name)));
                }
                _ => {
                    let _ = writeln!(out, "  {line}");
                }
            }
        }
        let endings: Vec<String> = kind.extensions.iter().map(|e| format!(".{e}")).collect();
        let _ = writeln!(
            out,
            "    {} {}",
            endings.join(", "),
            style.dim(&format!("that {}", kind.proof))
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use deskit_core::held::Recovery;
    use deskit_core::installers::{KINDS, Skipped};

    use super::super::columns;
    use super::*;

    const GB: u64 = deskit_core::format::BASE.pow(3);
    const MB: u64 = deskit_core::format::BASE.pow(2);

    fn found(file: &str, kind: &str, bytes: u64, age: Option<u64>) -> Found {
        let kind = KINDS.iter().find(|k| k.id == kind).unwrap();
        Found {
            kind: kind.id,
            name: kind.name,
            path: PathBuf::from(format!("/home/sam/Downloads/{file}")),
            recovery: kind.recovery,
            bytes,
            age_days: age,
            selected: age.is_some_and(|days| days >= 7),
        }
    }

    fn sample() -> Plan {
        let found = vec![
            found("Editor 2.1.dmg", "disk-image", 4 * GB, Some(400)),
            found("Browser.dmg", "disk-image", 3 * GB, Some(2)),
            found("tool.pkg", "mac-package", 2 * GB, Some(45)),
            found("hello.deb", "debian-package", 5 * MB, Some(9)),
            found("new.msi", "windows-installer", 300 * MB, None),
        ];
        let selected: Vec<&Found> = found.iter().filter(|f| f.selected).collect();
        Plan {
            folders: vec![PathBuf::from("/home/sam/Downloads")],
            min_age_days: 7,
            total_bytes: selected.iter().map(|f| f.bytes).sum(),
            item_count: selected.len() as u64,
            found,
            skipped: vec![Skipped {
                path: PathBuf::from("/home/sam/Downloads/renamed.dmg"),
                reason: "its content is not what its name says".into(),
                synced_by: None,
            }],
            unreadable: vec![PathBuf::from("/home/sam/Desktop")],
        }
    }

    fn ctx(all: bool) -> Context<'static> {
        Context {
            home: Path::new("/home/sam"),
            all,
            elapsed: Some(Duration::from_millis(40)),
        }
    }

    #[test]
    fn a_synced_folder_is_named_with_its_service_and_the_reason() {
        let mut plan = sample();
        plan.skipped.push(Skipped {
            path: PathBuf::from("/home/sam/Desktop"),
            reason: "is kept in sync by iCloud Drive, so it was not looked in".into(),
            synced_by: Some("iCloud Drive".into()),
        });
        let text = render(&plan, &ctx(false), Style::plain());
        assert!(
            text.contains("Synced folders, left alone\n  ~/Desktop  iCloud Drive\n"),
            "{text}"
        );
        assert!(text.contains("devices too."));
        assert!(text.contains("1 entry left alone (kept, or not what the name says)"));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");
        assert!(!render(&sample(), &ctx(false), Style::plain()).contains("Synced"));
    }

    #[test]
    fn report_reads_top_down_from_total_to_detail() {
        let text = render(&sample(), &ctx(false), Style::plain());
        let position = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in:\n{text}"))
        };

        assert!(position("nothing has been removed") < position("6.0 GB can be removed"));
        assert!(text.contains("3 files · scanned in 0.0s"));
        assert!(text.contains("Installers that arrived 7 days ago or earlier."));
        assert!(text.contains("6.0 GB has to be downloaded again: held 7 days for undo"));
        assert!(text.contains("dkit release"));
        // Nothing is ever freed at once, and nothing offers to.
        assert!(!text.contains("freed at once") && !text.contains("--release"));
        // Largest first, each with how long ago it arrived.
        assert!(position("~/Downloads/Editor 2.1.dmg") < position("~/Downloads/tool.pkg"));
        assert!(position("~/Downloads/tool.pkg") < position("~/Downloads/hello.deb"));
        assert!(text.contains("13 months old") && text.contains("9 days old"));
        // Recent files are offered, not counted.
        assert!(position("Arrived in the last 7 days") > position("~/Downloads/hello.deb"));
        assert!(position("~/Downloads/Browser.dmg") > position("Arrived in the last 7 days"));
        assert!(text.contains("2 days old") && text.contains("age unknown"));
        assert!(text.contains("--min-age 0 includes them"));
        assert!(text.contains("Could not look inside\n  ~/Desktop"));
        assert!(text.contains("1 entry left alone (kept, or not what the name says)"));
        assert!(text.contains("dkit installers --kinds"));
        assert!(!text.contains("--dry-run --all"));
        assert!(!text.contains('\x1b'));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");
        assert!(text.lines().all(|l| l == l.trim_end()), "{text:?}");
    }

    #[test]
    fn long_lists_are_cut_and_all_shows_everything() {
        let mut plan = sample();
        let long = "very-long-name-".repeat(12);
        for n in 0..20u64 {
            plan.found.push(found(
                &format!("{long}old-{n}.dmg"),
                "disk-image",
                (n + 1) * MB,
                Some(90),
            ));
            plan.found
                .push(found(&format!("fresh-{n}.pkg"), "mac-package", MB, Some(1)));
        }
        let style = Style::plain();
        let text = render(&plan, &ctx(false), style);
        assert!(
            text.contains("+ 11 more ·") && text.contains("+ 17 more ·"),
            "{text}"
        );
        assert!(text.contains('…'));
        assert!(text.contains("dkit installers --dry-run --all"));
        assert!(text.lines().all(|l| columns(l) <= style.width), "{text}");

        let all = render(&plan, &ctx(true), style);
        assert!(!all.contains("more ·") && !all.contains("--dry-run --all"));
        assert!(all.contains(&format!("~/Downloads/{long}old-0.dmg")));
        assert!(all.contains("~/Downloads/fresh-19.pkg"));
    }

    #[test]
    fn says_which_kind_of_nothing() {
        let mut plan = sample();
        plan.found.retain(|f| !f.selected);
        (plan.total_bytes, plan.item_count) = (0, 0);
        let text = render(&plan, &ctx(false), Style::plain());
        assert!(text.contains("No installers old enough to remove right now."));
        assert!(text.contains("Arrived in the last 7 days"));
        assert!(!text.contains("can be removed"));

        plan.found.clear();
        let text = render(&plan, &ctx(false), Style::plain());
        assert!(text.contains("No installers found in Downloads or on the Desktop."));
        assert!(!text.contains("Arrived in the last"));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");
    }

    #[test]
    fn kind_list_shows_cost_endings_and_proof() {
        let text = render_kinds(KINDS, Style::plain());
        assert!(text.contains("disk-image · re-downloads when needed"));
        assert!(text.contains("Disk images. A macOS disk image"));
        assert!(text.contains(".dmg that ends with a disk image trailer"));
        assert!(text.contains(".pkg, .mpkg that starts with a package archive header"));
        assert!(text.contains(".deb that is an archive whose first entry is debian-binary"));
        assert!(text.contains(".rpm that starts with an RPM lead and header"));
        assert!(text.contains(".msi that is a compound file marked as an installer package"));
        assert!(!text.contains(".exe"));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");
        assert!(KINDS.iter().all(|k| k.recovery == Recovery::Download));
    }
}
