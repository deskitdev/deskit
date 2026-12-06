//! The `dkit clean --dry-run` report.

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use deskit_core::clean::notes::{Note, Notes};
use deskit_core::clean::{Group, Plan, Rule};
use deskit_core::format;
use deskit_core::held::{HOLD_PERIOD, Hold, Recovery};
use deskit_core::status::Disk;

use super::{Style, cells, columns, dir_mark, fraction, plural, squeeze, tilde};

pub struct Context<'a> {
    pub home: &'a Path,
    /// List every item instead of the largest few per rule.
    pub all: bool,
    pub elapsed: Option<Duration>,
    /// The disk the home folder is on, to show free space before and after.
    pub disk: Option<&'a Disk>,
    /// What clean leaves to other tools, when it was looked for.
    pub notes: Option<&'a Notes>,
}

const ITEMS_SHOWN: usize = 5;
const ITEM_BAR: usize = 14;
/// Groups named in the summary bar before the rest are lumped together.
const LEGEND_GROUPS: usize = 5;
/// The short table of notes lists those of this size or more, at most
/// `NOTES_SHOWN` of them: what is smaller is not worth a person's attention
/// in a preview, and stays in the JSON.
const NOTE_FROM: u64 = deskit_core::format::BASE.pow(3);
const NOTES_SHOWN: usize = 6;
/// Columns kept for a note's command or menu path however long its title.
const HANDLER_ROOM: usize = 20;
/// A rule not included gets a line naming its tool's own command from this
/// size up: below it the gentler way saves too little to mention.
const OWN_CLEANUP_FROM: u64 = deskit_core::format::BASE.pow(3);

pub fn render(plan: &Plan, ctx: &Context, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;

    let (title, note) = ("Clean preview", "nothing has been removed");
    let _ = writeln!(
        o,
        "\n  {}{}{}\n",
        style.title(title),
        style.gap(title, note),
        style.dim(note)
    );

    // Biggest win first; a group keeps its colour everywhere it appears.
    let mut selected: Vec<&Group> = plan
        .groups
        .iter()
        .filter(|g| g.selected && !g.items.is_empty())
        .collect();
    selected.sort_by_key(|g| std::cmp::Reverse(g.bytes));
    // Empty folders are worth removing but not worth a section each.
    let (selected, empties): (Vec<&Group>, Vec<&Group>) =
        selected.into_iter().partition(|g| g.bytes > 0);

    if selected.is_empty() && empties.is_empty() {
        let _ = writeln!(o, "  {}\n", style.bold("Nothing to clean right now."));
    } else {
        summary(o, plan, &selected, ctx, style);
        for (hue, group) in selected.iter().enumerate() {
            group_block(o, group, hue, ctx, style);
        }
        if !empties.is_empty() {
            let list: Vec<String> = empties
                .iter()
                .map(|g| format!("{} ({})", g.name, g.items.len()))
                .collect();
            let _ = writeln!(
                o,
                "  {}\n",
                style.dim(&format!("Plus empty leftovers: {}", list.join(", ")))
            );
        }
    }

    off_by_default(o, plan, style);
    needs_permission(o, plan, ctx, style);

    if !plan.skipped.is_empty() {
        let _ = writeln!(
            o,
            "  {}\n",
            style.dim(&format!(
                "{} left alone (protected, kept or in use) · --json lists them",
                plural(plan.skipped.len() as u64, "item", "items")
            ))
        );
    }

    if let Some(notes) = ctx.notes {
        also_on_this_disk(o, notes, style);
    }

    let mut hint = |command: &str, what: &str| {
        let _ = writeln!(
            o,
            "  {}  {}",
            style.bold(&format!("{command:<26}")),
            style.dim(what)
        );
    };
    if !ctx.all && selected.iter().any(|g| g.items.len() > ITEMS_SHOWN) {
        hint("dkit clean --dry-run --all", "list every item");
    }
    hint("dkit clean --rules", "see what each rule covers");
    // Clean never looks inside projects, where much of a developer's
    // reclaimable space is. Looking is a scan of its own, so only point at it.
    hint("dkit purge --dry-run", "build folders in old projects");
    // Not sized here either: reading Downloads and Desktop makes macOS ask
    // the terminal for permission, which a clean preview must not cause.
    hint(
        "dkit installers --dry-run",
        "installer files in Downloads and Desktop",
    );
    hint("dkit analyze ~", "what is using the disk, folder by folder");
    out
}

pub struct KeepReport<'a> {
    /// The list as it now stands.
    pub paths: &'a [PathBuf],
    pub added: &'a [PathBuf],
    pub removed: &'a [PathBuf],
    /// Paths given that changed nothing.
    pub unchanged: &'a [PathBuf],
    pub home: &'a Path,
}

pub fn render_keep(r: &KeepReport, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;
    let (title, note) = ("Keep list", "never cleaned");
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
        // Which of the two it is follows from what is listed below.
        ("No change", r.unchanged),
    ];
    for (what, paths) in changes {
        for path in paths {
            let label = format!("{what}  ");
            let shown = squeeze(&tilde(path, r.home), room - columns(&label));
            let _ = writeln!(o, "  {}{shown}", style.bold(&label));
        }
    }
    if changes.iter().any(|(_, paths)| !paths.is_empty()) {
        let _ = writeln!(o);
    }

    if r.paths.is_empty() {
        let _ = writeln!(o, "  {}\n", style.dim("Nothing is on your keep list."));
    } else {
        for path in r.paths {
            let _ = writeln!(o, "  {}", squeeze(&tilde(path, r.home), room));
        }
        let _ = writeln!(o);
    }

    for (command, what) in [
        ("dkit keep add <path>", "never clean a folder or file"),
        ("dkit keep remove <path>", "allow it to be cleaned again"),
    ] {
        let _ = writeln!(
            o,
            "  {}  {}",
            style.bold(&format!("{command:<26}")),
            style.dim(what)
        );
    }
    out
}

fn summary(o: &mut String, plan: &Plan, selected: &[&Group], ctx: &Context, style: Style) {
    let mut facts = format!(" · {}", plural(plan.item_count, "item", "items"));
    if let Some(elapsed) = ctx.elapsed {
        let _ = write!(facts, " · scanned in {:.1}s", elapsed.as_secs_f64());
    }
    let _ = writeln!(
        o,
        "  {}{}",
        style.bold(&format!("{} can be freed", format::bytes(plan.total_bytes))),
        style.dim(&facts)
    );

    // The bar names the biggest groups and lumps the tail together, so it
    // stays readable however many rules found something.
    let mut parts: Vec<(String, u64)> = selected
        .iter()
        .take(LEGEND_GROUPS)
        .map(|g| (g.name.clone(), g.bytes))
        .collect();
    if selected.len() > LEGEND_GROUPS {
        let rest = &selected[LEGEND_GROUPS..];
        parts.push((
            format!("{} others", rest.len()),
            rest.iter().map(|g| g.bytes).sum(),
        ));
    }

    let width = (style.width - 4).min(72);
    let sizes: Vec<u64> = parts.iter().map(|(_, bytes)| *bytes).collect();
    if plan.total_bytes > 0 {
        let bar: String = segments(&sizes, width)
            .iter()
            .enumerate()
            .map(|(hue, &n)| style.hue(hue, &style.block(hue).repeat(n)))
            .collect();
        let _ = writeln!(o, "  {bar}");
    }

    // Legend, wrapped to the same width as the bar.
    let mut line_width = 0;
    let mut line = String::new();
    for (hue, (name, bytes)) in parts.iter().enumerate() {
        let text = format!("{name} {}", format::bytes(*bytes));
        let entry_width = 2 + columns(&text);
        if line_width > 0 && line_width + 3 + entry_width > width {
            let _ = writeln!(o, "  {line}");
            line.clear();
            line_width = 0;
        }
        if line_width > 0 {
            line.push_str("   ");
            line_width += 3;
        }
        let _ = write!(
            line,
            "{} {}",
            style.hue(hue, style.block(hue)),
            style.dim(&text)
        );
        line_width += entry_width;
    }
    let _ = writeln!(o, "  {line}");

    // Held items stay on the disk until their undo period ends, so only what
    // is freed at once counts towards the space right after cleaning.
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
            style.bold(&format!("{} after cleaning", format::bytes(after)))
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
                "costs something to get back: held {days} days for undo, then freed"
            ))
        );
    }
    let _ = writeln!(o);
}

/// Splits `width` cells between groups in proportion to their size. Every
/// group with any size gets at least one cell, so small ones stay visible.
fn segments(sizes: &[u64], width: usize) -> Vec<usize> {
    let total: u64 = sizes.iter().sum();
    if total == 0 || width == 0 {
        return vec![0; sizes.len()];
    }
    let mut out: Vec<usize> = sizes
        .iter()
        .map(|&size| match size {
            0 => 0,
            _ => cells(size as f64 / total as f64, width).max(1),
        })
        .collect();
    // Rounding and the one-cell minimum can leave the total off; settle the
    // difference on the largest segment, which shows it least.
    let used: usize = out.iter().sum();
    if let Some(largest) = (0..out.len()).max_by_key(|&i| out[i]) {
        if used > width {
            out[largest] = out[largest].saturating_sub(used - width).max(1);
        } else {
            out[largest] += width - used;
        }
    }
    out
}

pub(super) fn recovery(recovery: Recovery, style: Style) -> String {
    match recovery {
        Recovery::Automatic => style.good("rebuilds itself"),
        Recovery::Download => style.warn("re-downloads when needed"),
        Recovery::Slow => style.warn("slow to rebuild"),
        Recovery::Never => style.bad("cannot be undone"),
    }
}

fn recovery_text(recovery: Recovery) -> &'static str {
    match recovery {
        Recovery::Automatic => "rebuilds itself",
        Recovery::Download => "re-downloads when needed",
        Recovery::Slow => "slow to rebuild",
        Recovery::Never => "cannot be undone",
    }
}

fn group_block(o: &mut String, group: &Group, hue: usize, ctx: &Context, style: Style) {
    // Bars compare items within their group; the summary bar compares groups.
    let largest = group.items.first().map_or(0, |item| item.bytes);
    // Past the named groups, colours would repeat, so the tail shares one.
    let hue = hue.min(LEGEND_GROUPS);
    let left = format!("{} · {}", group.name, recovery_text(group.recovery));
    let size = format::bytes(group.bytes);
    let items = format!(" · {}", plural(group.items.len() as u64, "item", "items"));
    let _ = writeln!(
        o,
        "  {}{}{}{}{}{}",
        style.hue_bold(hue, &group.name),
        style.dim(" · "),
        recovery(group.recovery, style),
        style.gap(&left, &format!("{size}{items}")),
        style.bold(&size),
        style.dim(&items)
    );
    for line in wrap(&group.description, style.width - 2) {
        let _ = writeln!(o, "  {}", style.dim(&line));
    }

    let shown = if ctx.all {
        group.items.len()
    } else {
        ITEMS_SHOWN
    };
    for item in group.items.iter().take(shown) {
        let mut path = tilde(&item.path, ctx.home);
        if item.is_dir {
            path.push(dir_mark(&path));
        }
        // 2 indent + 9 size + 2 + bar + 2 = where the path starts.
        let room = style.width.saturating_sub(15 + ITEM_BAR);
        let _ = writeln!(
            o,
            "  {:>9}  {}  {}",
            format::bytes(item.bytes),
            style.share_bar(fraction(item.bytes, largest), ITEM_BAR, |s| style
                .hue(hue, s)),
            // --all is for reading or copying exact paths, so leave them whole.
            if ctx.all { path } else { squeeze(&path, room) }
        );
    }
    if group.items.len() > shown {
        let rest = &group.items[shown..];
        let _ = writeln!(
            o,
            "  {:>9}  {}",
            "",
            style.dim(&format!(
                "+ {} more · {}",
                rest.len(),
                format::bytes(rest.iter().map(|i| i.bytes).sum())
            ))
        );
    }
    let _ = writeln!(o);
}

fn off_by_default(o: &mut String, plan: &Plan, style: Style) {
    let mut groups: Vec<&Group> = plan
        .groups
        .iter()
        .filter(|g| !g.selected && !g.items.is_empty())
        .collect();
    if groups.is_empty() {
        return;
    }
    // Without sizes they stay in rule-file order, which groups related rules.
    let measured = groups.iter().all(|g| g.measured);
    if measured {
        groups.sort_by_key(|g| std::cmp::Reverse(g.bytes));
    }
    let (title, note) = ("Not included", "add with --include <rule>");
    let _ = writeln!(
        o,
        "  {}{}{}",
        style.bold(title),
        style.gap(title, note),
        style.dim(note)
    );
    let id_width = groups
        .iter()
        .map(|g| columns(&g.rule_id))
        .max()
        .unwrap_or(0);
    // Where the id starts: after the size column, or at the indent.
    let lead = if measured { 13 } else { 4 };
    for group in groups {
        // The name gives way first: the id and what it costs must stay whole.
        let cost = columns(recovery_text(group.recovery));
        let room = style.width.saturating_sub(lead + 2 + id_width + 3 + cost);
        let name = if columns(&group.name) > room && room > 1 {
            let kept: String = group.name.chars().take(room - 1).collect();
            format!("{kept}…")
        } else {
            group.name.clone()
        };
        let size = if group.measured {
            format!("{:>9}  ", format::bytes(group.bytes))
        } else {
            "  ".to_string()
        };
        let _ = writeln!(
            o,
            "  {size}{:<id_width$}  {}{}{}",
            group.rule_id,
            name,
            style.dim(" · "),
            recovery(group.recovery, style)
        );
        // A gentler way is worth a line only where the rule is large, or
        // where its size is not known.
        if let Some(command) = &group.own_cleanup
            && (!group.measured || group.bytes >= OWN_CLEANUP_FROM)
        {
            let text = format!("or `{command}`, which keeps what is still in use");
            let _ = writeln!(
                o,
                "  {:lead$}{}",
                "",
                style.dim(&squeeze(&text, style.width.saturating_sub(lead + 2))),
                lead = lead
            );
        }
    }
    if !measured {
        let _ = writeln!(
            o,
            "    {}",
            style.dim("Sizes not measured, to keep the preview quick · --sizes measures them")
        );
    }
    let _ = writeln!(o);
}

/// Space clean leaves, each with who handles it. Never counted, never
/// worded as space that can be freed: some of it is the person's data.
fn also_on_this_disk(o: &mut String, notes: &Notes, style: Style) {
    let large: Vec<&Note> = notes
        .notes
        .iter()
        .filter(|note| note.bytes.is_some_and(|bytes| bytes >= NOTE_FROM))
        .collect();
    if large.is_empty() && notes.unfinished.is_empty() {
        return;
    }
    let (title, aside) = ("Also on this disk", "clean leaves these · not counted");
    let _ = writeln!(
        o,
        "  {}{}{}",
        style.bold(title),
        style.gap(title, aside),
        style.dim(aside)
    );
    let shown = &large[..large.len().min(NOTES_SHOWN)];
    let label = |note: &Note| match note.count {
        Some(count) => format!("{}, {count}", note.title),
        None => note.title.to_string(),
    };
    // 2 indent + 9 size + 2 + title + 2 = where the handler starts. The
    // title gives way first, so the handler keeps at least a few words.
    let title_width = shown
        .iter()
        .map(|n| columns(&label(n)))
        .max()
        .unwrap_or(0)
        .min(style.width.saturating_sub(15 + HANDLER_ROOM));
    for note in shown {
        let handler = note.command.or(note.place).unwrap_or("");
        let mut label = label(note);
        if columns(&label) > title_width && title_width > 1 {
            label = label.chars().take(title_width - 1).collect::<String>() + "…";
        }
        let room = style.width.saturating_sub(15 + title_width);
        let _ = writeln!(
            o,
            "  {:>9}  {:<title_width$}  {}",
            format::bytes(note.bytes.unwrap_or(0)),
            label,
            style.dim(&squeeze(handler, room))
        );
    }
    let rest = notes.notes.len() - shown.len();
    if rest > 0 {
        let _ = writeln!(
            o,
            "  {:>9}  {}",
            "",
            style.dim(&format!("+ {rest} more · --json lists them"))
        );
    }
    if !notes.unfinished.is_empty() {
        let _ = writeln!(
            o,
            "  {:>9}  {}",
            "",
            style.dim("Some places were still being measured, so they are left out.")
        );
    }
    let _ = writeln!(o);
}

fn needs_permission(o: &mut String, plan: &Plan, ctx: &Context, style: Style) {
    let unreadable: Vec<_> = plan
        .groups
        .iter()
        .flat_map(|g| g.unreadable.iter().map(move |path| (g, path)))
        .collect();
    if unreadable.is_empty() {
        return;
    }
    let _ = writeln!(o, "  {}", style.warn("Could not look inside"));
    for (group, path) in unreadable {
        let _ = writeln!(
            o,
            "  {}  {}",
            tilde(path, ctx.home),
            style.dim(&format!("({})", group.name))
        );
    }
    if cfg!(target_os = "macos") {
        let _ = writeln!(
            o,
            "  {}",
            style.dim(
                "Grant your terminal Full Disk Access in System Settings › Privacy & Security."
            )
        );
    }
    let _ = writeln!(o);
}

pub fn render_rules(rules: &[Rule], style: Style) -> String {
    let mut out = String::new();
    for rule in rules {
        let _ = writeln!(
            out,
            "\n  {}{}{}{}",
            style.title(&rule.id),
            style.dim(" · "),
            recovery(rule.recovery, style),
            if rule.default {
                String::new()
            } else {
                style.dim(" · off by default")
            }
        );
        // Wrapped with the name in front, so the first line is as long as
        // the others; only then is the name made bold.
        let name = format!("{}.", rule.name);
        let text = format!("{name} {}", rule.description);
        for (i, line) in wrap(&text, style.width.saturating_sub(2))
            .into_iter()
            .enumerate()
        {
            let line = match line.strip_prefix(&name) {
                Some(rest) if i == 0 => format!("{}{rest}", style.bold(&name)),
                _ => line,
            };
            let _ = writeln!(out, "  {line}");
        }
        for path in &rule.paths {
            let _ = writeln!(out, "    {path}");
        }
        for path in &rule.exclude {
            let _ = writeln!(out, "    {}", style.dim(&format!("except {path}")));
        }
        if rule.min_age_days > 0 {
            let _ = writeln!(
                out,
                "    {}",
                style.dim(&format!(
                    "only if unchanged for {}",
                    plural(u64::from(rule.min_age_days), "day", "days")
                ))
            );
        }
        if rule.idle_minutes > 0 {
            let _ = writeln!(
                out,
                "    {}",
                style.dim(&format!(
                    "skipped while its app is running (changed in the last {})",
                    plural(u64::from(rule.idle_minutes), "minute", "minutes")
                ))
            );
        }
        if let Some(command) = &rule.own_cleanup {
            let _ = writeln!(
                out,
                "    {}",
                style.dim(&format!(
                    "or `{command}`, which keeps what is still in use; dkit never runs it"
                ))
            );
        }
    }
    out
}

/// Breaks `text` into lines of at most `width` columns, at spaces.
pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && columns(&line) + 1 + columns(word) > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use deskit_core::clean::{Category, Item, Skipped};

    use super::*;

    fn group(id: &str, name: &str, recovery: Recovery, selected: bool, sizes: &[u64]) -> Group {
        let mut items: Vec<Item> = sizes
            .iter()
            .enumerate()
            .map(|(i, &bytes)| Item {
                path: PathBuf::from(format!("/home/sam/Library/Caches/{id}-{i}")),
                bytes,
                is_dir: true,
                file_count: 3,
            })
            .collect();
        items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
        Group {
            rule_id: id.to_string(),
            name: name.to_string(),
            description: format!("About {name}."),
            category: Category::Caches,
            recovery,
            selected,
            measured: true,
            bytes: sizes.iter().sum(),
            file_count: 3 * sizes.len() as u64,
            items,
            unreadable: Vec::new(),
            own_cleanup: None,
        }
    }

    const GB: u64 = deskit_core::format::BASE.pow(3);
    const MB: u64 = deskit_core::format::BASE.pow(2);

    fn sample() -> Plan {
        let mut trash = group("trash", "Trash", Recovery::Never, false, &[]);
        trash.unreadable.push(PathBuf::from("/home/sam/.Trash"));
        let groups = vec![
            group("app-logs", "App logs", Recovery::Automatic, true, &[2 * MB]),
            group(
                "app-caches",
                "App caches",
                Recovery::Automatic,
                true,
                &[4 * GB, 2 * GB, GB, 500 * MB, 300 * MB, 200 * MB, 100 * MB],
            ),
            group(
                "ide-caches",
                "IDE caches",
                Recovery::Slow,
                false,
                &[40 * GB],
            ),
            group(
                "npm-cache",
                "npm cache",
                Recovery::Download,
                true,
                &[3 * GB],
            ),
            group("empty", "Empty rule", Recovery::Automatic, true, &[]),
            trash,
        ];
        let total = groups.iter().filter(|g| g.selected).map(|g| g.bytes).sum();
        Plan {
            total_bytes: total,
            item_count: 8,
            groups,
            skipped: vec![Skipped {
                rule_id: "app-caches".into(),
                path: PathBuf::from("/home/sam/Library/Caches/link"),
                reason: "is a symbolic link".into(),
            }],
        }
    }

    fn ctx(all: bool) -> Context<'static> {
        Context {
            home: Path::new("/home/sam"),
            all,
            elapsed: Some(Duration::from_millis(9_840)),
            disk: None,
            notes: None,
        }
    }

    #[test]
    fn report_reads_top_down_from_total_to_detail() {
        let text = render(&sample(), &ctx(false), Style::plain());
        let position = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in:\n{text}"))
        };

        assert!(position("nothing has been removed") < position("11.1 GB can be freed"));
        assert!(text.contains("8 items · scanned in 9.8s"));
        assert!(text.contains("8.1 GB rebuilds itself: freed at once, no undo"));
        assert!(
            text.contains("3.0 GB costs something to get back: held 7 days for undo, then freed")
        );
        // Largest group first, whatever order the rules were in.
        assert!(position("App caches · rebuilds itself") < position("App logs · rebuilds itself"));
        assert!(text.contains("~/Library/Caches/app-caches-0/"));
        assert!(text.contains("+ 2 more · 300 MB"));
        assert!(!text.contains("Empty rule"));
        // Opt-in rules are offered with their cost, not counted.
        assert!(position("Not included") > position("App logs · rebuilds itself"));
        assert!(text.contains("ide-caches  IDE caches · slow to rebuild"));
        assert!(text.contains("~/.Trash  (Trash)"));
        assert!(text.contains("1 item left alone (protected, kept or in use)"));
        assert!(text.contains("dkit clean --dry-run --all"));
        assert!(text.contains("dkit purge --dry-run        build folders in old projects"));
        assert!(!text.contains('\x1b'));
    }

    #[test]
    fn all_lists_every_item_and_drops_the_hint() {
        let text = render(&sample(), &ctx(true), Style::plain());
        assert!(text.contains("app-caches-6/"));
        assert!(!text.contains("more ·"));
        assert!(!text.contains("--dry-run --all"));
    }

    #[test]
    fn shows_free_space_before_and_after() {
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
        let context = Context {
            disk: Some(&disk),
            ..ctx(false)
        };
        let text = render(&sample(), &context, Style::plain());
        assert!(
            text.contains("Disk / · 100 GB free now → 108 GB after cleaning"),
            "{text}"
        );
    }

    #[test]
    fn empty_folders_and_long_paths_stay_compact() {
        let mut plan = sample();
        plan.groups.push(group(
            "xcode",
            "Xcode build data",
            Recovery::Slow,
            true,
            &[0, 0, 0],
        ));
        let long = PathBuf::from(format!(
            "/home/sam/Library/Caches/{}end",
            "deep/".repeat(30)
        ));
        let caches = plan
            .groups
            .iter_mut()
            .find(|g| g.rule_id == "app-caches")
            .unwrap();
        caches.items[0].path = long.clone();

        let text = render(&plan, &ctx(false), Style::plain());
        assert!(
            text.contains("Plus empty leftovers: Xcode build data (3)"),
            "{text}"
        );
        assert!(!text.contains("Xcode build data ·"));
        assert!(text.contains('…') && text.contains("/end/"));
        assert!(text.lines().all(|l| columns(l) <= 80));

        // --all keeps paths whole so they can be copied.
        let all = render(&plan, &ctx(true), Style::plain());
        let whole = format!("~/{}/", long.strip_prefix("/home/sam").unwrap().display());
        assert!(all.contains(&whole));
    }

    #[test]
    fn many_groups_share_one_tail_segment_and_long_text_wraps() {
        let mut plan = sample();
        for n in 0..7u64 {
            let mut extra = group(
                &format!("extra-{n}"),
                &format!("Extra {n}"),
                Recovery::Automatic,
                true,
                &[(n + 1) * 10 * MB],
            );
            extra.description = "word ".repeat(40);
            plan.groups.push(extra);
        }
        let style = Style::plain();
        let text = render(&plan, &ctx(false), style);
        // 10 groups found something: 5 are named in the legend, 5 are lumped.
        assert!(text.contains("5 others"), "{text}");
        assert!(text.contains("Extra 0 · rebuilds itself"));
        assert!(text.lines().all(|l| columns(l) <= style.width));

        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("", 10), Vec::<String>::new());
        assert_eq!(
            wrap("unbreakablylongword x", 5),
            ["unbreakablylongword", "x"]
        );
    }

    #[test]
    fn empty_plan_says_so() {
        let plan = Plan {
            total_bytes: 0,
            item_count: 0,
            groups: vec![group(
                "app-caches",
                "App caches",
                Recovery::Automatic,
                true,
                &[],
            )],
            skipped: Vec::new(),
        };
        let text = render(&plan, &ctx(false), Style::plain());
        assert!(text.contains("Nothing to clean right now."));
        assert!(!text.contains("can be freed"));
    }

    #[test]
    fn headline_lines_fit_the_width() {
        let style = Style::plain();
        let text = render(&sample(), &ctx(false), style);
        for line in text.lines() {
            assert!(
                columns(line) <= style.width,
                "{} wide: {line:?}",
                columns(line)
            );
        }
    }

    #[test]
    fn bar_segments_fill_the_width_and_keep_small_groups_visible() {
        assert_eq!(segments(&[50, 50], 10), [5, 5]);
        assert_eq!(segments(&[999, 1], 10), [9, 1]);
        assert_eq!(segments(&[1000, 1, 1, 1], 20), [17, 1, 1, 1]);
        assert_eq!(segments(&[5, 0], 10), [10, 0]);
        assert_eq!(segments(&[0, 0], 10), [0, 0]);
        assert_eq!(segments(&[1, 1, 1], 0), [0, 0, 0]);
        for sizes in [vec![7, 3, 1], vec![1; 9], vec![u64::MAX / 4; 3]] {
            assert_eq!(segments(&sizes, 40).iter().sum::<usize>(), 40, "{sizes:?}");
        }
    }

    #[test]
    fn keep_list_shows_what_changed_and_what_is_listed() {
        let paths = [
            PathBuf::from("/home/sam/.cache/models"),
            PathBuf::from(format!("/home/sam/{}end", "deep/".repeat(30))),
        ];
        let report = KeepReport {
            paths: &paths,
            added: &paths[..1],
            removed: &[PathBuf::from("/home/sam/.cache/old")],
            unchanged: &[PathBuf::from("/elsewhere/x")],
            home: Path::new("/home/sam"),
        };
        let text = render_keep(&report, Style::plain());
        assert!(text.contains("Added  ~/.cache/models"), "{text}");
        assert!(text.contains("Removed  ~/.cache/old"));
        assert!(text.contains("No change  /elsewhere/x"));
        assert!(text.contains("\n  ~/.cache/models\n"));
        assert!(text.contains("dkit keep add <path>"));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");

        let empty = KeepReport {
            paths: &[],
            added: &[],
            removed: &[],
            unchanged: &[],
            home: Path::new("/home/sam"),
        };
        let text = render_keep(&empty, Style::plain());
        assert!(text.contains("Nothing is on your keep list."));
        assert!(!text.contains("No change"));
    }

    #[test]
    fn rule_list_shows_cost_and_scope() {
        let rules = deskit_core::clean::rules::parse(deskit_core::clean::rules::MACOS).unwrap();
        let text = render_rules(&rules, Style::plain());
        assert!(text.contains("app-caches · rebuilds itself"));
        assert!(text.contains("trash · cannot be undone · off by default"));
        assert!(text.contains("except ~/Library/Caches/com.apple.*"));
        assert!(text.contains("only if unchanged for 7 days"));
        assert!(text.contains("\n  App caches. "), "{text}");
    }

    #[test]
    fn rules_not_included_fit_the_width() {
        let mut plan = sample();
        for (id, name) in [
            ("playwright-browsers", "Playwright browsers"),
            ("cargo-cache", "Cargo download cache"),
        ] {
            plan.groups
                .push(group(id, name, Recovery::Download, false, &[MB]));
        }
        let style = Style::plain();
        let text = render(&plan, &ctx(false), style);
        assert!(text.contains("Not included"), "{text}");
        assert!(text.contains("cargo-cache"), "{text}");
        assert!(text.contains("re-downloads when needed"), "{text}");
        for line in text.lines() {
            assert!(
                columns(line) <= style.width,
                "{} wide: {line:?}",
                columns(line)
            );
        }
    }

    #[test]
    fn rules_not_included_without_sizes_are_named_in_rule_order_with_their_cost() {
        let mut plan = sample();
        for group in plan.groups.iter_mut().filter(|g| !g.selected) {
            group.measured = false;
            group.bytes = 0;
            for item in &mut group.items {
                item.bytes = 0;
            }
        }
        plan.groups.push(group(
            "aaa-first-by-size",
            "Would sort first",
            Recovery::Download,
            false,
            &[0],
        ));
        plan.groups.last_mut().unwrap().measured = false;
        let style = Style::plain();
        let text = render(&plan, &ctx(false), style);
        let position = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in:\n{text}"))
        };
        assert!(
            text.contains("\n    ide-caches         IDE caches · slow to rebuild"),
            "{text}"
        );
        assert!(position("ide-caches") < position("aaa-first-by-size"));
        assert!(
            text.contains("Sizes not measured, to keep the preview quick · --sizes measures them")
        );
        // No size is shown for what was not measured, not even 0 B.
        assert!(!text.contains("0 B"), "{text}");
        assert!(text.lines().all(|l| columns(l) <= style.width), "{text}");
        // The selected part is as before.
        assert!(text.contains("11.1 GB can be freed"));
    }

    #[test]
    fn the_hints_name_installers_and_analyze() {
        let text = render(&sample(), &ctx(false), Style::plain());
        let position = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in:\n{text}"))
        };
        assert!(
            text.contains("dkit installers --dry-run   installer files in Downloads and Desktop")
        );
        assert!(
            text.contains("dkit analyze ~              what is using the disk, folder by folder")
        );
        assert!(position("dkit purge --dry-run") < position("dkit installers --dry-run"));
        assert!(position("dkit installers --dry-run") < position("dkit analyze ~"));
    }

    #[test]
    fn not_included_shows_a_tool_s_own_command_for_a_large_rule() {
        let mut plan = sample();
        let mut uv = group(
            "uv-cache",
            "uv package cache",
            Recovery::Download,
            false,
            &[90 * GB],
        );
        uv.own_cleanup = Some("uv cache prune".into());
        let mut pnpm = group(
            "pnpm-store",
            "pnpm package store",
            Recovery::Download,
            false,
            &[500 * MB],
        );
        pnpm.own_cleanup = Some("pnpm store prune".into());
        plan.groups.extend([uv, pnpm]);
        let style = Style::plain();

        let text = render(&plan, &ctx(false), style);
        assert!(
            text.contains("    90.0 GB  uv-cache    uv package cache · re-downloads when needed\n               or `uv cache prune`, which keeps what is still in use\n"),
            "{text}"
        );
        // Under a gigabyte the gentler way is not worth the line.
        assert!(!text.contains("pnpm store prune"), "{text}");
        assert!(text.lines().all(|l| columns(l) <= style.width), "{text}");

        // Not measured, the size is unknown, so the line is shown.
        for group in plan.groups.iter_mut().filter(|g| !g.selected) {
            group.measured = false;
        }
        let text = render(&plan, &ctx(false), style);
        assert!(text.contains("pnpm store prune"), "{text}");
        assert!(text.contains("\n      or `uv cache prune`"), "{text}");

        // The rule list says it too, and that dkit does not run it.
        let rules = deskit_core::clean::rules::parse(deskit_core::clean::rules::MACOS).unwrap();
        let text = render_rules(&rules, style);
        assert!(
            text.contains(
                "or `uv cache prune`, which keeps what is still in use; dkit never runs it"
            )
        );
    }

    fn note(id: &'static str, title: &'static str, bytes: Option<u64>, count: Option<u64>) -> Note {
        Note {
            id,
            title,
            bytes,
            count,
            paths: vec![PathBuf::from(format!("/home/sam/{id}"))],
            handled_by: deskit_core::clean::notes::Handler::Tool,
            command: Some("docker --context orbstack system df"),
            place: None,
            cost: "Some.",
            why_no_size: bytes.is_none().then_some("could not be read"),
        }
    }

    fn notes() -> Notes {
        Notes {
            notes: vec![
                note("orbstack_disk", "OrbStack's disk", Some(64 * GB), None),
                Note {
                    command: None,
                    place: Some("Help › Delete Leftover IDE Directories"),
                    ..note(
                        "jetbrains_settings",
                        "JetBrains settings",
                        Some(21 * GB),
                        Some(13),
                    )
                },
                Note {
                    command: Some("pyenv uninstall <version>"),
                    ..note(
                        "pyenv_versions",
                        "Python versions (pyenv)",
                        Some(2 * GB),
                        Some(2),
                    )
                },
                note(
                    "uv_python_versions",
                    "Python versions (uv)",
                    Some(135 * MB),
                    Some(2),
                ),
                note("simulator_devices", "Simulator devices", None, None),
            ],
            unfinished: Vec::new(),
        }
    }

    #[test]
    fn notes_come_after_not_included_and_before_the_hints() {
        let notes = notes();
        let context = Context {
            notes: Some(&notes),
            ..ctx(false)
        };
        let text = render(&sample(), &context, Style::plain());
        let position = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} in:\n{text}"))
        };
        assert!(position("Not included") < position("Also on this disk"));
        assert!(position("Also on this disk") < position("dkit clean --rules"));
        assert!(
            text.contains(
                "Also on this disk                             clean leaves these · not counted"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "    64.0 GB  OrbStack's disk             docker --context orbstack system df"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "    21.0 GB  JetBrains settings, 13      Help › Delete Leftover IDE Directories"
            ),
            "{text}"
        );
        assert!(
            text.contains("     2.0 GB  Python versions (pyenv), 2  pyenv uninstall <version>"),
            "{text}"
        );
        // Never added to what can be freed.
        assert!(text.contains("11.1 GB can be freed"));
    }

    #[test]
    fn only_notes_of_a_gigabyte_or_more_are_in_the_short_table_and_six_at_most() {
        let mut notes = notes();
        let text = render(
            &sample(),
            &Context {
                notes: Some(&notes),
                ..ctx(false)
            },
            Style::plain(),
        );
        assert!(!text.contains("Python versions (uv)"), "{text}");
        assert!(!text.contains("Simulator devices"), "{text}");
        assert!(text.contains("+ 2 more · --json lists them"), "{text}");

        const IDS: [&str; 8] = ["n0", "n1", "n2", "n3", "n4", "n5", "n6", "n7"];
        notes.notes = IDS
            .iter()
            .enumerate()
            .map(|(i, id)| note(id, "Big", Some((10 - i as u64) * GB), None))
            .collect();
        let text = render(
            &sample(),
            &Context {
                notes: Some(&notes),
                ..ctx(false)
            },
            Style::plain(),
        );
        assert_eq!(text.matches("  Big  ").count(), 6, "{text}");
        assert!(text.contains("+ 2 more · --json lists them"), "{text}");

        notes.unfinished = vec!["jetbrains_settings"];
        let text = render(
            &sample(),
            &Context {
                notes: Some(&notes),
                ..ctx(false)
            },
            Style::plain(),
        );
        assert!(text.contains("Some places were still being measured, so they are left out."));
    }

    #[test]
    fn a_preview_with_no_notes_has_no_section() {
        let small = Notes {
            notes: vec![note(
                "uv_python_versions",
                "Python versions (uv)",
                Some(135 * MB),
                Some(2),
            )],
            unfinished: Vec::new(),
        };
        for notes in [None, Some(&Notes::default()), Some(&small)] {
            let text = render(
                &sample(),
                &Context {
                    notes,
                    ..ctx(false)
                },
                Style::plain(),
            );
            assert!(!text.contains("Also on this disk"), "{text}");
            assert!(!text.contains("more · --json lists them"), "{text}");
        }
    }

    #[test]
    fn note_lines_fit_the_width() {
        let mut notes = notes();
        notes.notes[0].title = "A title much longer than any place has today";
        notes.notes[1].place =
            Some("A very long way through the menus › that goes on › and on and on");
        for width in [80, 60] {
            let style = Style {
                width,
                ..Style::plain()
            };
            let text = render(
                &sample(),
                &Context {
                    notes: Some(&notes),
                    ..ctx(false)
                },
                style,
            );
            let section = &text[text.find("Also on this disk").unwrap()..];
            let section = &section[..section.find("\n\n").unwrap()];
            assert!(section.lines().count() >= 4, "{section}");
            for line in section.lines() {
                assert!(columns(line) <= width, "{} wide: {line:?}", columns(line));
            }
        }
    }

    #[test]
    fn rule_list_fits_the_width_on_every_system() {
        use deskit_core::clean::rules::{LINUX, MACOS, WINDOWS, parse};
        let style = Style::plain();
        for file in [MACOS, LINUX, WINDOWS] {
            let text = render_rules(&parse(file).unwrap(), style);
            for line in text.lines() {
                assert!(
                    columns(line) <= style.width,
                    "{} wide: {line:?}",
                    columns(line)
                );
            }
        }
    }
}
