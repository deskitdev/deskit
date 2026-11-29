//! The `dkit purge --dry-run` report and the list of what purge looks for.

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use deskit_core::format;
use deskit_core::held::{HOLD_PERIOD, Hold};
use deskit_core::purge::{Found, Kind, Plan, Unusable};
use deskit_core::status::Disk;

use super::clean::recovery;
use super::{
    ROW_BAR, Style, dir_mark, fraction, idle_text, more_line, plural, size_row, squeeze,
    synced_section, tilde, wrap,
};

pub struct Context<'a> {
    pub home: &'a Path,
    /// List every folder instead of the largest few.
    pub all: bool,
    pub elapsed: Option<Duration>,
    /// The disk the home folder is on, to show free space before and after.
    pub disk: Option<&'a Disk>,
    /// Set when no folder was named and the saved ones were searched.
    pub saved: Option<&'a [Unusable]>,
}

/// Which saved folders were searched and which could not be. Said whenever
/// the saved list decided where a purge looked, since nobody typed it.
pub fn render_saved(roots: &[PathBuf], unusable: &[Unusable], home: &Path, style: Style) -> String {
    let mut out = String::new();
    let room = style.width.saturating_sub(4);
    let names: Vec<String> = roots.iter().map(|root| tilde(root, home)).collect();
    let text = format!("Looked in your saved folders: {}", names.join(", "));
    for line in wrap(&text, room) {
        let _ = writeln!(out, "  {}", style.dim(&line));
    }
    for folder in unusable {
        let text = format!(
            "Not searched: {} ({})",
            tilde(&folder.path, home),
            reason_only(&folder.reason)
        );
        for line in wrap(&text, room) {
            let _ = writeln!(out, "  {}", style.warn(&line));
        }
    }
    let _ = writeln!(out);
    out
}

/// The reason without the path that follows it, which is already shown.
fn reason_only(reason: &str) -> &str {
    reason.split(": ").next().unwrap_or(reason)
}

pub struct FoldersReport<'a> {
    /// The list as it now stands.
    pub paths: &'a [PathBuf],
    pub added: &'a [PathBuf],
    pub removed: &'a [PathBuf],
    /// Paths given that changed nothing.
    pub unchanged: &'a [PathBuf],
    /// Saved folders that cannot be searched right now.
    pub unusable: &'a [Unusable],
    pub home: &'a Path,
}

/// The `dkit purge folders` report: the list, and what this command did.
pub fn render_folders(r: &FoldersReport, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;
    let (title, note) = ("Purge folders", "where purge looks");
    let _ = writeln!(
        o,
        "\n  {}{}{}\n",
        style.title(title),
        style.gap(title, note),
        style.dim(note)
    );

    let room = style.width.saturating_sub(4);
    let changes = [
        ("Added", r.added),
        ("Removed", r.removed),
        ("No change", r.unchanged),
    ];
    for (what, paths) in changes {
        for path in paths {
            let label = format!("{what}  ");
            let shown = squeeze(&tilde(path, r.home), room.saturating_sub(label.len()));
            let _ = writeln!(o, "  {}{shown}", style.bold(&label));
        }
    }
    if changes.iter().any(|(_, paths)| !paths.is_empty()) {
        let _ = writeln!(o);
    }

    if r.paths.is_empty() {
        for line in wrap(
            "No folders are saved. `dkit purge` looks in the folder you are in.",
            room,
        ) {
            let _ = writeln!(o, "  {}", style.dim(&line));
        }
        let _ = writeln!(o);
    } else {
        for path in r.paths {
            let gone = r.unusable.iter().find(|folder| &folder.path == path);
            let note = gone.map_or(String::new(), |folder| {
                format!("  {}", reason_only(&folder.reason))
            });
            let shown = squeeze(
                &tilde(path, r.home),
                room.saturating_sub(note.chars().count()),
            );
            let _ = writeln!(o, "  {shown}{}", style.warn(&note));
        }
        let _ = writeln!(o);
    }

    for (command, what) in [
        ("dkit purge folders add <path>", "save a folder to look in"),
        ("dkit purge folders remove <path>", "stop looking in it"),
        ("dkit purge", "look in the saved folders"),
    ] {
        let _ = writeln!(
            o,
            "  {}  {}",
            style.bold(&format!("{command:<32}")),
            style.dim(what)
        );
    }
    out
}

const SELECTED_SHOWN: usize = 12;
const ACTIVE_SHOWN: usize = 5;
const UNREADABLE_SHOWN: usize = 5;

pub fn render(plan: &Plan, ctx: &Context, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;

    let (title, note) = ("Purge preview", "nothing has been removed");
    let _ = writeln!(
        o,
        "\n  {}{}{}\n",
        style.title(title),
        style.gap(title, note),
        style.dim(note)
    );

    if let Some(unusable) = ctx.saved {
        o.push_str(&render_saved(&plan.roots, unusable, ctx.home, style));
    }

    let (selected, active): (Vec<&Found>, Vec<&Found>) =
        plan.found.iter().partition(|f| f.selected);

    if selected.is_empty() {
        let text = if active.is_empty() {
            "No build folders found."
        } else {
            "Nothing to purge right now."
        };
        let _ = writeln!(o, "  {}\n", style.bold(text));
    } else {
        summary(o, plan, &selected, ctx, style);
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

    if !active.is_empty() {
        let title = match plan.min_idle_days {
            1 => "Active in the last day".to_string(),
            days => format!("Active in the last {days} days"),
        };
        let note = "not included · --min-age 0 includes them";
        let _ = writeln!(
            o,
            "  {}{}{}",
            style.bold(&title),
            style.gap(&title, note),
            style.dim(note)
        );
        let shown = if ctx.all { active.len() } else { ACTIVE_SHOWN };
        for found in active.iter().take(shown) {
            row(o, found, None, ctx, style);
        }
        more(o, &active, shown, style);
        let _ = writeln!(o);
    }

    if !plan.unreadable.is_empty() {
        let _ = writeln!(o, "  {}", style.warn("Could not look inside"));
        for path in plan.unreadable.iter().take(UNREADABLE_SHOWN) {
            let _ = writeln!(
                o,
                "  {}",
                squeeze(&tilde(path, ctx.home), style.width.saturating_sub(4))
            );
        }
        if plan.unreadable.len() > UNREADABLE_SHOWN {
            let _ = writeln!(
                o,
                "  {}",
                style.dim(&format!(
                    "+ {} more · --json lists them",
                    plan.unreadable.len() - UNREADABLE_SHOWN
                ))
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
                "{} left alone (kept or out of reach) · --json lists them",
                plural(others as u64, "folder", "folders")
            ))
        );
    }

    let mut hint = |command: &str, what: &str| {
        let _ = writeln!(
            o,
            "  {}  {}",
            style.bold(&format!("{command:<26}")),
            style.dim(what)
        );
    };
    if !ctx.all && (selected.len() > SELECTED_SHOWN || active.len() > ACTIVE_SHOWN) {
        hint("dkit purge --dry-run --all", "list every folder");
    }
    hint("dkit purge --kinds", "see what purge looks for");
    out
}

fn summary(o: &mut String, plan: &Plan, selected: &[&Found], ctx: &Context, style: Style) {
    let mut projects: Vec<&Path> = selected.iter().map(|f| f.project.as_path()).collect();
    projects.sort();
    projects.dedup();
    let mut facts = format!(
        " · {} in {}",
        plural(plan.item_count, "folder", "folders"),
        plural(projects.len() as u64, "project", "projects")
    );
    if let Some(elapsed) = ctx.elapsed {
        let _ = write!(facts, " · scanned in {:.1}s", elapsed.as_secs_f64());
    }
    let _ = writeln!(
        o,
        "  {}{}",
        style.bold(&format!("{} can be freed", format::bytes(plan.total_bytes))),
        style.dim(&facts)
    );
    if plan.min_idle_days > 0 {
        let _ = writeln!(
            o,
            "  {}",
            style.dim(&format!(
                "From projects with no activity for {} or more.",
                plural(u64::from(plan.min_idle_days), "day", "days")
            ))
        );
    }

    // Held folders stay on the disk until their undo period ends, so only
    // what is freed at once counts towards the space right after purging.
    let (freed, held) = plan.split(Hold::Costly);
    let _ = writeln!(o);
    if let Some(disk) = ctx.disk {
        let after = disk.available_bytes.saturating_add(freed);
        let _ = writeln!(
            o,
            "  {} {} free now {} {}",
            style.dim(&format!("Disk {} ·", disk.mount_point)),
            format::bytes(disk.available_bytes),
            style.dim("→"),
            style.bold(&format!("{} after purging", format::bytes(after)))
        );
    }
    let days = HOLD_PERIOD.as_secs() / 86_400;
    if freed > 0 {
        let _ = writeln!(
            o,
            "  {} {}",
            format::bytes(freed),
            style.dim("rebuilds itself: freed at once, no undo")
        );
    }
    if held > 0 {
        let _ = writeln!(
            o,
            "  {} {}",
            format::bytes(held),
            style.dim(&format!(
                "has to be installed or built again: held {days} days for undo"
            ))
        );
        let _ = writeln!(
            o,
            "  {}",
            style.dim("Add --release to free that space at once instead.")
        );
    }
    let _ = writeln!(o);
}

/// One folder: size, an optional bar, its path, and how long the project has
/// been idle at the right edge.
fn row(o: &mut String, found: &Found, bar: Option<&str>, ctx: &Context, style: Style) {
    let mut path = tilde(&found.path, ctx.home);
    path.push(dir_mark(&path));
    let idle = idle_text(found.idle_days);
    size_row(o, found.bytes, bar, &path, &idle, ctx.all, style);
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
        let _ = writeln!(
            out,
            "  {} {}",
            style.bold(&format!("{}.", kind.name)),
            kind.description
        );
        let mut evidence = Vec::new();
        if !kind.beside.is_empty() {
            evidence.push(format!("next to {}", kind.beside.join(" and ")));
        }
        if !kind.inside.is_empty() {
            evidence.push(format!("containing {}", kind.inside.join(" and ")));
        }
        let _ = writeln!(
            out,
            "    {}/ {}",
            kind.folder,
            style.dim(&evidence.join(", "))
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use deskit_core::held::Recovery;
    use deskit_core::purge::{KINDS, Skipped};

    use super::super::columns;
    use super::*;

    const GB: u64 = deskit_core::format::BASE.pow(3);
    const MB: u64 = deskit_core::format::BASE.pow(2);

    fn found(project: &str, kind: &'static Kind, bytes: u64, idle: Option<u64>) -> Found {
        let project = PathBuf::from(format!("/home/sam/code/{project}"));
        Found {
            kind: kind.id,
            name: kind.name,
            path: project.join(kind.folder),
            project,
            recovery: kind.recovery,
            bytes,
            file_count: 10,
            idle_days: idle,
            selected: idle.is_some_and(|days| days >= 30),
        }
    }

    fn kind(id: &str) -> &'static Kind {
        KINDS.iter().find(|k| k.id == id).unwrap()
    }

    fn sample() -> Plan {
        let found = vec![
            found("shop", kind("node-modules"), 4 * GB, Some(400)),
            found("tool", kind("rust-target"), 3 * GB, Some(2)),
            found("shop", kind("composer-vendor"), 2 * GB, Some(400)),
            found("api", kind("python-venv"), GB, Some(45)),
            found("api", kind("ruff-cache"), 5 * MB, Some(45)),
            found("new", kind("node-modules"), 300 * MB, None),
        ];
        let selected: Vec<&Found> = found.iter().filter(|f| f.selected).collect();
        Plan {
            roots: vec![PathBuf::from("/home/sam/code")],
            min_idle_days: 30,
            total_bytes: selected.iter().map(|f| f.bytes).sum(),
            item_count: selected.len() as u64,
            found,
            skipped: vec![Skipped {
                path: PathBuf::from("/home/sam/code/kept/node_modules"),
                reason: "on your keep list".into(),
                synced_by: None,
            }],
            unreadable: vec![PathBuf::from("/home/sam/code/locked")],
        }
    }

    fn ctx(all: bool) -> Context<'static> {
        Context {
            home: Path::new("/home/sam"),
            all,
            elapsed: Some(Duration::from_millis(2_340)),
            disk: None,
            saved: None,
        }
    }

    #[test]
    fn report_reads_top_down_from_total_to_detail() {
        let text = render(&sample(), &ctx(false), Style::plain());
        let position = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in:\n{text}"))
        };

        assert!(position("nothing has been removed") < position("7.0 GB can be freed"));
        assert!(text.contains("4 folders in 2 projects · scanned in 2.3s"));
        assert!(text.contains("From projects with no activity for 30 days or more."));
        assert!(text.contains("5.0 MB rebuilds itself: freed at once, no undo"));
        assert!(text.contains("7.0 GB has to be installed or built again: held 7 days for undo"));
        assert!(text.contains("--release"));
        // Largest first, each with how long its project has been idle.
        assert!(position("~/code/shop/node_modules/") < position("~/code/shop/vendor/"));
        assert!(position("~/code/shop/vendor/") < position("~/code/api/.venv/"));
        assert!(text.contains("idle 13 months") && text.contains("idle 45 days"));
        // Active projects are offered, not counted.
        assert!(position("Active in the last 30 days") > position("~/code/api/.ruff_cache/"));
        assert!(position("~/code/tool/target/") > position("Active in the last 30 days"));
        assert!(text.contains("idle 2 days") && text.contains("activity unknown"));
        assert!(text.contains("Could not look inside\n  ~/code/locked"));
        assert!(text.contains("1 folder left alone (kept or out of reach)"));
        assert!(text.contains("dkit purge --kinds"));
        assert!(!text.contains("--dry-run --all"));
        assert!(!text.contains('\x1b'));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");
        assert!(text.lines().all(|l| l == l.trim_end()), "{text:?}");
    }

    #[test]
    fn synced_folders_are_named_with_their_service_and_the_reason() {
        let mut plan = sample();
        let long = "deep/".repeat(30);
        for (path, service) in [
            ("/home/sam/Documents".to_string(), "iCloud Drive"),
            (format!("/home/sam/{long}Dropbox (Personal)"), "Dropbox"),
        ] {
            plan.skipped.push(Skipped {
                path: PathBuf::from(path),
                reason: format!("kept in sync by {service}, so it was not looked in"),
                synced_by: Some(service.into()),
            });
        }
        let text = render(&plan, &ctx(false), Style::plain());
        assert!(
            text.contains("Synced folders, left alone\n  ~/Documents  iCloud Drive\n"),
            "{text}"
        );
        assert!(text.contains("  Dropbox\n") && text.contains("devices too."));
        // The other kind of left-alone folder is still only counted.
        assert!(text.contains("1 folder left alone (kept or out of reach)"));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");

        plan.skipped.remove(0);
        let text = render(&plan, &ctx(false), Style::plain());
        assert!(text.contains("Synced folders, left alone") && !text.contains("out of reach"));
        assert!(!render(&sample(), &ctx(false), Style::plain()).contains("Synced"));
    }

    #[test]
    fn long_lists_are_cut_and_all_shows_everything() {
        let mut plan = sample();
        let long = "deep/".repeat(30);
        for n in 0..20u64 {
            plan.found.push(found(
                &format!("{long}old-{n}"),
                kind("node-modules"),
                (n + 1) * MB,
                Some(90),
            ));
            plan.found
                .push(found(&format!("busy-{n}"), kind("next-build"), MB, Some(1)));
        }
        let style = Style::plain();
        let text = render(&plan, &ctx(false), style);
        assert!(
            text.contains("+ 12 more ·") && text.contains("+ 17 more ·"),
            "{text}"
        );
        assert!(text.contains('…'));
        assert!(text.contains("dkit purge --dry-run --all"));
        assert!(text.lines().all(|l| columns(l) <= style.width), "{text}");

        let all = render(&plan, &ctx(true), style);
        assert!(!all.contains("more ·") && !all.contains("--dry-run --all"));
        assert!(all.contains(&format!("~/code/{long}old-0/node_modules/")));
        assert!(all.contains("~/code/busy-19/.next/"));
    }

    #[test]
    fn says_which_kind_of_nothing() {
        let mut plan = sample();
        plan.found.retain(|f| !f.selected);
        (plan.total_bytes, plan.item_count) = (0, 0);
        let text = render(&plan, &ctx(false), Style::plain());
        assert!(text.contains("Nothing to purge right now."));
        assert!(text.contains("Active in the last 30 days"));
        assert!(!text.contains("can be freed"));

        plan.found.clear();
        let text = render(&plan, &ctx(false), Style::plain());
        assert!(text.contains("No build folders found."));
        assert!(!text.contains("Active in the last"));
    }

    #[test]
    fn shows_free_space_counting_only_what_is_freed_at_once() {
        let disk = Disk {
            name: "Macintosh HD".into(),
            mount_point: "/".into(),
            file_system: "apfs".into(),
            total_bytes: 900 * GB,
            available_bytes: 100 * GB,
            used_bytes: 800 * GB,
            removable: false,
            io: None,
        };
        let mut plan = sample();
        // Make the part that rebuilds itself big enough to show.
        plan.found[4].bytes = 3 * GB;
        let context = Context {
            disk: Some(&disk),
            saved: None,
            ..ctx(false)
        };
        let text = render(&plan, &context, Style::plain());
        assert!(
            text.contains("Disk / · 100 GB free now → 103 GB after purging"),
            "{text}"
        );
    }

    #[test]
    fn a_preview_from_the_saved_folders_says_where_it_looked() {
        let mut plan = sample();
        plan.roots = vec![
            PathBuf::from("/home/sam/code"),
            PathBuf::from("/home/sam/work/clients/a/long/way/down/in/some/folders"),
            PathBuf::from("/home/sam/experiments/with/another/long/name/as/well"),
        ];
        let gone = [Unusable {
            path: PathBuf::from("/home/sam/old"),
            reason: "path does not exist: /home/sam/old".into(),
        }];
        let context = Context {
            saved: Some(&gone),
            ..ctx(false)
        };
        let text = render(&plan, &context, Style::plain());
        assert!(
            text.contains("Looked in your saved folders: ~/code,")
                && text.contains("Not searched: ~/old (path does not exist)"),
            "{text}"
        );
        assert!(text.find("Looked in").unwrap() < text.find("can be freed").unwrap());
        for line in text.lines() {
            assert!(line.chars().count() <= 80, "too wide: {line}");
        }
        // Folders that were named are not repeated back.
        let text = render(&plan, &ctx(false), Style::plain());
        assert!(!text.contains("saved folders"), "{text}");
    }

    #[test]
    fn the_saved_list_shows_what_changed_and_what_cannot_be_searched() {
        let paths = [
            PathBuf::from("/home/sam/code"),
            PathBuf::from("/home/sam/old"),
        ];
        let gone = [Unusable {
            path: PathBuf::from("/home/sam/old"),
            reason: "path does not exist: /home/sam/old".into(),
        }];
        let report = FoldersReport {
            paths: &paths,
            added: &paths[..1],
            removed: &[PathBuf::from("/home/sam/work")],
            unchanged: &[],
            unusable: &gone,
            home: Path::new("/home/sam"),
        };
        let text = render_folders(&report, Style::plain());
        for expected in [
            "Purge folders",
            "Added  ~/code",
            "Removed  ~/work",
            "  ~/old  path does not exist",
            "dkit purge folders add <path>",
            "dkit purge folders remove <path>",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
        let empty = FoldersReport {
            paths: &[],
            added: &[],
            removed: &[],
            unchanged: &[],
            unusable: &[],
            home: Path::new("/home/sam"),
        };
        let none = render_folders(&empty, Style::plain());
        assert!(none.contains("No folders are saved."), "{none}");
        for line in text.lines().chain(none.lines()) {
            assert!(line.chars().count() <= 80, "too wide: {line}");
        }
    }

    #[test]
    fn kind_list_shows_cost_and_evidence() {
        let text = render_kinds(KINDS, Style::plain());
        assert!(text.contains("node-modules · re-downloads when needed"));
        assert!(text.contains("node_modules/ next to package.json"));
        assert!(text.contains("target/ next to Cargo.toml, containing CACHEDIR.TAG"));
        assert!(
            text.contains("vendor/ next to composer.json, containing autoload.php and composer")
        );
        assert!(text.contains("ruff-cache · rebuilds itself"));
        assert_eq!(kind("rust-target").recovery, Recovery::Slow);
    }
}
