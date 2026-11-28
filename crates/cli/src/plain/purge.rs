//! The `dkit purge --dry-run` report and the list of what purge looks for.

use std::fmt::Write;
use std::path::Path;
use std::time::Duration;

use deskit_core::format;
use deskit_core::held::{HOLD_PERIOD, Hold};
use deskit_core::purge::{Found, Kind, Plan};
use deskit_core::status::Disk;

use super::clean::recovery;
use super::{Style, columns, dir_mark, fraction, idle_text, plural, squeeze, squeeze_start, tilde};

pub struct Context<'a> {
    pub home: &'a Path,
    /// List every folder instead of the largest few.
    pub all: bool,
    pub elapsed: Option<Duration>,
    /// The disk the home folder is on, to show free space before and after.
    pub disk: Option<&'a Disk>,
}

const SELECTED_SHOWN: usize = 12;
const ACTIVE_SHOWN: usize = 5;
const UNREADABLE_SHOWN: usize = 5;
const BAR: usize = 14;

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
            let bar = style.share_bar(fraction(found.bytes, largest), BAR, |s| style.hue(0, s));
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

    if !plan.skipped.is_empty() {
        let _ = writeln!(
            o,
            "  {}\n",
            style.dim(&format!(
                "{} left alone (kept or out of reach) · --json lists them",
                plural(plan.skipped.len() as u64, "folder", "folders")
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
    // 2 indent + 9 size + 2, then the bar and its 2 when there is one.
    let lead = 13 + bar.map_or(0, |_| BAR + 2);
    let room = style.width.saturating_sub(lead + 2 + columns(&idle));
    // --all is for reading or copying exact paths, so leave them whole.
    // Otherwise keep the end: the project's name is what tells folders apart.
    let path = if ctx.all {
        path
    } else {
        squeeze_start(&path, room)
    };
    let pad = " ".repeat(room.saturating_sub(columns(&path)));
    let _ = writeln!(
        o,
        "  {:>9}  {}{path}{pad}  {}",
        format::bytes(found.bytes),
        bar.map_or(String::new(), |bar| format!("{bar}  ")),
        style.dim(&idle)
    );
}

fn more(o: &mut String, list: &[&Found], shown: usize, style: Style) {
    if list.len() > shown {
        let rest = &list[shown..];
        let _ = writeln!(
            o,
            "  {:>9}  {}",
            "",
            style.dim(&format!(
                "+ {} more · {}",
                rest.len(),
                format::bytes(rest.iter().map(|f| f.bytes).sum())
            ))
        );
    }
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
        };
        let mut plan = sample();
        // Make the part that rebuilds itself big enough to show.
        plan.found[4].bytes = 3 * GB;
        let context = Context {
            disk: Some(&disk),
            ..ctx(false)
        };
        let text = render(&plan, &context, Style::plain());
        assert!(
            text.contains("Disk / · 100 GB free now → 103 GB after purging"),
            "{text}"
        );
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
