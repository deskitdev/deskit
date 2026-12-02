//! Reports for things that change files: a finished clean, undo, release,
//! and the history of all three.

use std::fmt::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

use deskit_core::format;
use deskit_core::held::{
    Failure, HOLD_PERIOD, ItemStatus, Leftover, Manifest, Outcome, Refusal, Released, Restored,
    RunState,
};
use deskit_core::status::Disk;

use super::{Style, columns, dir_mark, plural, squeeze, squeeze_start, tilde};

const FAILURES_SHOWN: usize = 8;

/// The words for one command that takes files away.
#[derive(Debug, Clone, Copy)]
pub struct Wording {
    /// Title of a run that moved something: `Cleaned`.
    pub done: &'static str,
    pub nothing_found: &'static str,
    pub nothing_moved: &'static str,
}

pub const CLEAN: Wording = Wording {
    done: "Cleaned",
    nothing_found: "Nothing to clean right now",
    nothing_moved: "Nothing was cleaned",
};

pub const PURGE: Wording = Wording {
    done: "Purged",
    nothing_found: "Nothing to purge right now",
    nothing_moved: "Nothing was purged",
};

pub const INSTALLERS: Wording = Wording {
    done: "Installers removed",
    nothing_found: "No installers to remove right now",
    nothing_moved: "No installers were removed",
};

pub const UNINSTALL: Wording = Wording {
    done: "Uninstalled",
    nothing_found: "Nothing to uninstall",
    nothing_moved: "Nothing was uninstalled",
};

pub struct CleanReport<'a> {
    pub wording: Wording,
    pub outcome: &'a Outcome,
    /// The run as recorded, for the per-rule breakdown.
    pub run: Option<&'a Manifest>,
    /// Older runs whose hold ran out and were released along the way.
    pub expired: &'a [Released],
    /// Display name for each rule or kind id that can appear in the run.
    pub labels: &'a [(&'a str, &'a str)],
    pub home: &'a Path,
    pub disk: Option<&'a Disk>,
}

pub fn render_clean(r: &CleanReport, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;
    let moved = r.outcome.moved_count;
    let (freed, held) = (r.outcome.freed_count > 0, r.outcome.held_count > 0);

    if moved == 0 {
        // Say which kind of nothing: there was nothing, or nothing would move.
        let title = if r.outcome.failed.is_empty() {
            r.wording.nothing_found
        } else {
            r.wording.nothing_moved
        };
        let _ = writeln!(o, "\n  {}\n", style.title(title));
    } else {
        let title = r.wording.done;
        let note = match (freed, held) {
            (true, true) => format!("part freed · part held for undo · {}", span(HOLD_PERIOD)),
            (_, true) => format!("held for undo · {}", span(HOLD_PERIOD)),
            _ => "space freed · cannot be undone".to_string(),
        };
        let _ = writeln!(
            o,
            "\n  {}{}{}\n",
            style.title(title),
            style.gap(title, &note),
            style.dim(&note)
        );
    }

    if moved > 0 {
        let verb = match (freed, held) {
            (true, true) => r.wording.done.to_lowercase(),
            (_, true) => "moved aside".to_string(),
            _ => "freed".to_string(),
        };
        let _ = writeln!(
            o,
            "  {}{}",
            style.bold(&format!("{} {verb}", format::bytes(r.outcome.moved_bytes))),
            style.dim(&format!(" · {}", plural(moved, "item", "items")))
        );
        if let Some(run) = r.run {
            for (name, bytes, count, rule_held) in by_rule(run, r.labels) {
                // Only worth saying which is which when the clean did both.
                let fate = match (freed && held, rule_held) {
                    (false, _) => "",
                    (true, true) => " · held",
                    (true, false) => " · freed",
                };
                let _ = writeln!(
                    o,
                    "  {:>9}  {} {}",
                    format::bytes(bytes),
                    name,
                    style.dim(&format!("({count}){fate}"))
                );
            }
        }
        if freed && held {
            let _ = writeln!(
                o,
                "\n  {} freed now {} {} held for undo",
                format::bytes(r.outcome.freed_bytes),
                style.dim("·"),
                format::bytes(r.outcome.held_bytes)
            );
        }
        let _ = writeln!(o);
    }

    failures(
        o,
        &r.outcome.failed,
        "could not be moved and was left alone",
        "could not be moved and were left alone",
        r.home,
        style,
    );

    for expired in r.expired {
        let _ = writeln!(
            o,
            "  {}\n",
            style.dim(&format!(
                "Also freed {} from run {}, whose undo period had ended.",
                format::bytes(expired.bytes),
                expired.run_id
            ))
        );
    }
    let left: Vec<&Leftover> = (r.outcome.left.iter())
        .chain(r.expired.iter().flat_map(|e| &e.left))
        .collect();
    leftovers(o, &left, r.home, style);

    if let Some(disk) = r.disk {
        let _ = writeln!(
            o,
            "  {} {} free\n",
            style.dim(&format!("Disk {} ·", disk.mount_point)),
            format::bytes(disk.available_bytes)
        );
    }

    if held {
        let (lead, undo) = if freed {
            (
                "The held part is not deleted yet. It is freed when the undo period ends, or:",
                "put the held items back",
            )
        } else {
            (
                "Nothing is deleted yet. The space is freed when the undo period ends, or:",
                "put everything back",
            )
        };
        let _ = writeln!(o, "  {}", style.dim(lead));
        hint(o, "dkit release", "free the space now, ends undo", style);
        hint(o, "dkit undo", undo, style);
    }
    out
}

/// Per rule, for what a run moved: bytes, item count and whether the items
/// are being held. Largest first.
fn by_rule<'a>(run: &Manifest, labels: &[(&str, &'a str)]) -> Vec<(&'a str, u64, usize, bool)> {
    let mut totals: Vec<(&str, u64, usize, bool)> = Vec::new();
    for item in &run.items {
        if matches!(item.status, ItemStatus::Failed(_)) {
            continue;
        }
        let held = item.status == ItemStatus::Held;
        let Some(&(_, name)) = labels.iter().find(|(id, _)| *id == item.rule_id) else {
            continue;
        };
        match totals.iter_mut().find(|(seen, ..)| *seen == name) {
            Some(total) => {
                total.1 += item.bytes;
                total.2 += 1;
                total.3 |= held;
            }
            None => totals.push((name, item.bytes, 1, held)),
        }
    }
    totals.sort_by_key(|&(_, bytes, ..)| std::cmp::Reverse(bytes));
    totals
}

fn failures(o: &mut String, failed: &[Failure], one: &str, many: &str, home: &Path, style: Style) {
    if failed.is_empty() {
        return;
    }
    let _ = writeln!(
        o,
        "  {}",
        style.warn(&format!(
            "{} {}",
            super::count(failed.len() as u64),
            if failed.len() == 1 {
                format!("item {one}")
            } else {
                format!("items {many}")
            }
        ))
    );
    for failure in failed.iter().take(FAILURES_SHOWN) {
        let reason = format!("  {}", failure.reason);
        let room = style.width.saturating_sub(4 + super::columns(&reason));
        let _ = writeln!(
            o,
            "  {}{}",
            squeeze(&tilde(&failure.path, home), room),
            style.dim(&reason)
        );
    }
    if failed.len() > FAILURES_SHOWN {
        let _ = writeln!(
            o,
            "  {}",
            style.dim(&format!(
                "+ {} more · --json lists them",
                failed.len() - FAILURES_SHOWN
            ))
        );
    }
    let _ = writeln!(o);
}

pub fn render_restored(r: &Restored, home: &Path, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;
    let title = if r.restored_count == 0 {
        "Nothing was put back"
    } else {
        "Undone"
    };
    let note = format!("run {}", r.run_id);
    let _ = writeln!(
        o,
        "\n  {}{}{}\n",
        style.title(title),
        style.gap(title, &note),
        style.dim(&note)
    );
    if r.restored_count > 0 {
        let _ = writeln!(
            o,
            "  {}{}\n",
            style.bold(&format!("{} put back", format::bytes(r.restored_bytes))),
            style.dim(&format!(" · {}", plural(r.restored_count, "item", "items")))
        );
    }
    failures(o, &r.kept, "is still held", "are still held", home, style);
    // Items that were not asked for, beyond the ones that could not go back.
    let left = r.held_count.saturating_sub(r.kept.len() as u64);
    if left > 0 {
        let _ = writeln!(
            o,
            "  {}\n",
            style.dim(&format!(
                "{} from this run {} still held ({}).",
                plural(left, "other item", "other items"),
                if left == 1 { "is" } else { "are" },
                format::bytes(r.held_bytes)
            ))
        );
        hint(
            o,
            &format!("dkit history {}", r.run_id),
            "see what is still held",
            style,
        );
        hint(
            o,
            &format!("dkit undo {}", r.run_id),
            "put the rest back",
            style,
        );
    } else if !r.kept.is_empty() {
        hint(o, "dkit release", "delete what is still held", style);
    }
    out
}

/// One run in full: every item and what became of it.
pub fn render_run(run: &Manifest, home: &Path, now: SystemTime, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;
    let title = format!("Run {}", run.id);
    let note = match run.state {
        RunState::Held => {
            let left = remaining(HOLD_PERIOD.saturating_sub(age(now, run.created())));
            format!("{} held · undo for {left}", format::bytes(run.held_bytes()))
        }
        RunState::Restored => "undone".to_string(),
        RunState::Released => "released".to_string(),
    };
    let _ = writeln!(
        o,
        "\n  {}{}{}\n",
        style.title(&title),
        style.gap(&title, &note),
        style.dim(&note)
    );

    // Held first, since those are the ones that can still be acted on.
    let mut items: Vec<_> = run.items.iter().collect();
    items.sort_by_key(|item| {
        (
            item.status != ItemStatus::Held,
            std::cmp::Reverse(item.bytes),
        )
    });
    for item in items {
        let (word, reason) = match &item.status {
            ItemStatus::Held | ItemStatus::Pending => ("held", None::<String>),
            ItemStatus::Restored => ("put back", None),
            ItemStatus::Released => ("freed", None),
            ItemStatus::Failed(reason) => ("not moved", Some(reason.to_string())),
            ItemStatus::Leftover => (
                "not freed",
                Some(format!(
                    "{} left, could not be deleted",
                    format::bytes(item.left_bytes.unwrap_or(item.bytes))
                )),
            ),
        };
        let mut path = tilde(&item.original, home);
        if item.is_dir {
            path.push(dir_mark(&path));
        }
        let tail = reason.map_or(String::new(), |reason| format!("  {reason}"));
        // 2 indent + 9 size + 2 + 9 status + 2 = where the path starts.
        let room = style.width.saturating_sub(24 + columns(&tail));
        let status = format!("{word:<9}");
        let _ = writeln!(
            o,
            "  {:>9}  {}  {}{}",
            format::bytes(item.bytes),
            match item.status {
                ItemStatus::Held => style.good(&status),
                ItemStatus::Leftover => style.warn(&status),
                _ => style.dim(&status),
            },
            squeeze_start(&path, room),
            style.dim(&tail)
        );
    }
    let _ = writeln!(o);

    if run.state == RunState::Held {
        let command = format!("dkit undo {}", run.id);
        hint(o, &command, "put everything held back", style);
        hint(
            o,
            &format!("{command} <path>"),
            "put back one item or folder",
            style,
        );
    }
    if run.left_count() > 0 {
        hint(
            o,
            &format!("dkit release {}", run.id),
            "try again to delete what is left",
            style,
        );
    }
    out
}

pub fn render_released(released: &[Released], home: &Path, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;
    let bytes: u64 = released.iter().map(|r| r.bytes).sum();
    let items: u64 = released.iter().map(|r| r.items as u64).sum();
    if released.is_empty() {
        let _ = writeln!(o, "\n  {}\n", style.title("Nothing is being held"));
        return out;
    }
    let (title, note) = ("Released", "cannot be undone");
    let _ = writeln!(
        o,
        "\n  {}{}{}\n",
        style.title(title),
        style.gap(title, note),
        style.dim(note)
    );
    let _ = writeln!(
        o,
        "  {}{}\n",
        style.bold(&format!("{} freed", format::bytes(bytes))),
        style.dim(&format!(
            " · {} from {}",
            plural(items, "item", "items"),
            plural(released.len() as u64, "run", "runs")
        ))
    );
    let left: Vec<&Leftover> = released.iter().flat_map(|r| &r.left).collect();
    leftovers(o, &left, home, style);
    out
}

/// What a release could not delete: each item, the entries in it that
/// refused and why, and for another user's files the one command that
/// deletes them, which only the person can run.
fn leftovers(o: &mut String, left: &[&Leftover], home: &Path, style: Style) {
    const ENTRIES_SHOWN: usize = 3;
    if left.is_empty() {
        return;
    }
    let bytes: u64 = left.iter().filter_map(|l| l.bytes).sum();
    let _ = writeln!(
        o,
        "  {}",
        style.warn(&format!(
            "{} could not be deleted in full · {} still held",
            plural(left.len() as u64, "item", "items"),
            format::bytes(bytes)
        ))
    );
    for item in left.iter().take(FAILURES_SHOWN) {
        let size = item
            .bytes
            .map_or(String::new(), |b| format!("  {}", format::bytes(b)));
        let mut path = tilde(&item.original, home);
        path.push(dir_mark(&path));
        let room = style.width.saturating_sub(2 + columns(&size));
        let _ = writeln!(o, "  {}{}", squeeze(&path, room), style.dim(&size));
        for refused in item.refused.iter().take(ENTRIES_SHOWN) {
            // Named where it was, which the person knows, not where it is held.
            let was = refused.path.strip_prefix(&item.held_at).map_or_else(
                |_| refused.path.clone(),
                |inside| item.original.join(inside),
            );
            let reason = format!("  {}", refused.reason);
            let room = style.width.saturating_sub(4 + columns(&reason));
            let _ = writeln!(
                o,
                "    {}{}",
                squeeze(&tilde(&was, home), room),
                style.dim(&reason)
            );
        }
        if item.refused.len() > ENTRIES_SHOWN {
            let more = item.refused.len() - ENTRIES_SHOWN;
            let _ = writeln!(
                o,
                "    {}",
                style.dim(&format!("+ {more} more · --json lists them"))
            );
        }
    }
    if left.len() > FAILURES_SHOWN {
        let more = left.len() - FAILURES_SHOWN;
        let _ = writeln!(
            o,
            "  {}",
            style.dim(&format!("+ {more} more · --json lists them"))
        );
    }
    let _ = writeln!(o);

    // Another user's files: only that user can delete them. A few are
    // named one by one; many, by the held items they are in.
    let theirs: Vec<&Path> = left
        .iter()
        .flat_map(|item| &item.refused)
        .filter(|r| matches!(r.reason, Refusal::NotOwner { .. }))
        .map(|r| r.path.as_path())
        .collect();
    if !theirs.is_empty() {
        let paths: Vec<&Path> = if theirs.len() <= ENTRIES_SHOWN {
            theirs
        } else {
            left.iter()
                .filter(|item| {
                    item.refused
                        .iter()
                        .any(|r| matches!(r.reason, Refusal::NotOwner { .. }))
                })
                .map(|item| item.held_at.as_path())
                .collect()
        };
        let quoted: Vec<String> = paths.iter().map(|p| shell_quoted(p)).collect();
        let _ = writeln!(
            o,
            "  {}",
            style.dim("Files of another user can be deleted only by that user, or with sudo:")
        );
        // Printed whole, however long: a command that is cut cannot be run.
        let _ = writeln!(
            o,
            "  {}\n",
            style.bold(&format!("sudo rm -rf {}", quoted.join(" ")))
        );
    }
    hint(o, "dkit release", "try again to delete what is left", style);
    let _ = writeln!(o);
}

/// `path` in single quotes for a POSIX shell.
fn shell_quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

pub fn render_history(runs: &[Manifest], now: SystemTime, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;
    if runs.is_empty() {
        let _ = writeln!(o, "\n  {}\n", style.dim("Nothing has been removed yet."));
        return out;
    }
    let held: u64 = runs.iter().map(Manifest::held_bytes).sum();
    let title = "History";
    let note = if held > 0 {
        format!("{} held for undo", format::bytes(held))
    } else {
        "nothing held".to_string()
    };
    let _ = writeln!(
        o,
        "\n  {}{}{}\n",
        style.title(title),
        style.gap(title, &note),
        style.dim(&note)
    );
    // Two runs in one second get ids with a suffix, `20261202-040316-1`.
    let id_width = runs.iter().map(|run| run.id.len()).max().unwrap_or(0);
    for run in runs {
        let state = match run.state {
            RunState::Held => {
                let left = remaining(HOLD_PERIOD.saturating_sub(age(now, run.created())));
                // Part of the run may have been freed when it was made.
                if run.held_bytes() == run.moved_bytes() {
                    style.good(&format!("held · undo for {left}"))
                } else {
                    let held = format::bytes(run.held_bytes());
                    style.good(&format!("{held} held for {left}"))
                }
            }
            RunState::Restored => style.dim("undone"),
            RunState::Released => style.dim("released"),
        };
        let state = if run.left_count() > 0 {
            let left = format!(" · {} not deleted", format::bytes(run.left_bytes()));
            format!("{state}{}", style.warn(&left))
        } else {
            state
        };
        let _ = writeln!(
            o,
            "  {:<id_width$}  {:>7}  {:<9}  {}  {}",
            run.id,
            format::bytes(run.moved_bytes()),
            plural(run.moved_count() as u64, "item", "items"),
            // Padded before it is styled, so colour codes do not count.
            style.dim(&format!("{:<14}", ago(now, run.created()))),
            state
        );
    }
    let _ = writeln!(o);
    if held > 0 {
        hint(o, "dkit undo [run]", "put a run back", style);
        hint(o, "dkit release", "free what is held, ends undo", style);
    } else if runs.iter().any(|run| run.left_count() > 0) {
        hint(o, "dkit release", "try again to delete what is left", style);
    }
    out
}

fn hint(o: &mut String, command: &str, what: &str, style: Style) {
    // Commands carrying a run id are longer than the usual column.
    let width = if columns(command) > 16 { 34 } else { 16 };
    let _ = writeln!(
        o,
        "  {}  {}",
        style.bold(&format!("{command:<width$}")),
        style.dim(what)
    );
}

fn age(now: SystemTime, then: SystemTime) -> Duration {
    now.duration_since(then).unwrap_or_default()
}

/// A length of time in its largest sensible unit: `7 days`, `3 hours`.
fn span(d: Duration) -> String {
    let secs = d.as_secs();
    match secs {
        0..60 => "under a minute".to_string(),
        60..3_600 => plural(secs / 60, "minute", "minutes"),
        3_600..86_400 => plural(secs / 3_600, "hour", "hours"),
        _ => plural(secs / 86_400, "day", "days"),
    }
}

/// Time left, rounded up: with 6 days and 23 hours to go, "7 days" is the
/// honest answer, and it never reads as zero while any time remains.
fn remaining(d: Duration) -> String {
    let secs = d.as_secs();
    let unit = match secs {
        0..60 => return span(d),
        60..3_600 => 60,
        3_600..86_400 => 3_600,
        _ => 86_400,
    };
    span(Duration::from_secs(secs.div_ceil(unit) * unit))
}

fn ago(now: SystemTime, then: SystemTime) -> String {
    let elapsed = age(now, then);
    if elapsed.as_secs() < 60 {
        "just now".to_string()
    } else {
        format!("{} ago", span(elapsed))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::UNIX_EPOCH;

    use deskit_core::clean::rules::{MACOS, parse};
    use deskit_core::held::HeldItem;

    use super::*;

    const GB: u64 = deskit_core::format::BASE.pow(3);

    fn run(id: &str, created: u64, state: RunState, status: ItemStatus) -> Manifest {
        let item = |index, rule: &str, bytes, status: &ItemStatus| HeldItem {
            index,
            rule_id: rule.into(),
            original: PathBuf::from(format!("/home/sam/Library/Caches/{index}")),
            bytes,
            is_dir: true,
            status: status.clone(),
            left_bytes: None,
        };
        Manifest {
            id: id.into(),
            created_unix: created,
            state,
            items: vec![
                item(0, "app-caches", 4 * GB, &status),
                item(1, "app-caches", GB, &status),
                item(2, "npm-cache", 2 * GB, &status),
                item(
                    3,
                    "app-logs",
                    9,
                    &ItemStatus::Failed("permission denied".into()),
                ),
            ],
        }
    }

    /// A clean that moved `freed + held` items of 1 GB each.
    fn outcome(freed: u64, held: u64) -> Outcome {
        let moved = freed + held;
        Outcome {
            run_id: (moved > 0).then(|| "20261128-153045".to_string()),
            moved_bytes: moved * GB,
            moved_count: moved,
            freed_bytes: freed * GB,
            freed_count: freed,
            held_bytes: held * GB,
            held_count: held,
            failed: vec![Failure {
                path: "/home/sam/Library/Logs/x.log".into(),
                reason: "permission denied".into(),
            }],
            left: Vec::new(),
        }
    }

    #[test]
    fn held_clean_explains_that_nothing_is_deleted_yet() {
        let rules = parse(MACOS).unwrap();
        let labels: Vec<(&str, &str)> = rules
            .iter()
            .map(|r| (r.id.as_str(), r.name.as_str()))
            .collect();
        let record = run("20261128-153045", 0, RunState::Held, ItemStatus::Held);
        let text = render_clean(
            &CleanReport {
                wording: CLEAN,
                outcome: &outcome(0, 7),
                run: Some(&record),
                expired: &[Released {
                    run_id: "20261101-000000".into(),
                    bytes: GB,
                    items: 3,
                    left: Vec::new(),
                }],
                labels: &labels,
                home: Path::new("/home/sam"),
                disk: None,
            },
            Style::plain(),
        );
        let position = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("{needle}\n{text}"))
        };
        assert!(text.contains("held for undo · 7 days"));
        assert!(text.contains("7.0 GB moved aside · 7 items"));
        assert!(position("App caches (2)") < position("npm download cache (1)"));
        assert!(!text.contains("App logs"));
        assert!(text.contains("1 item could not be moved and was left alone"));
        assert!(text.contains("~/Library/Logs/x.log  permission denied"));
        assert!(text.contains("Also freed 1.0 GB from run 20261101-000000"));
        assert!(text.contains("Nothing is deleted yet."));
        assert!(text.contains("dkit undo") && text.contains("dkit release"));
        assert!(!text.contains("· held") && !text.contains("freed now"));
        assert!(!text.contains('\x1b'));
    }

    #[test]
    fn mixed_clean_says_what_was_freed_and_what_is_held() {
        let rules = parse(MACOS).unwrap();
        let labels: Vec<(&str, &str)> = rules
            .iter()
            .map(|r| (r.id.as_str(), r.name.as_str()))
            .collect();
        let mut record = run("20261128-153045", 0, RunState::Held, ItemStatus::Released);
        record.items[2].status = ItemStatus::Held; // npm: has to be downloaded again
        let text = render_clean(
            &CleanReport {
                wording: CLEAN,
                outcome: &outcome(5, 2),
                run: Some(&record),
                expired: &[],
                labels: &labels,
                home: Path::new("/home/sam"),
                disk: None,
            },
            Style::plain(),
        );
        assert!(
            text.contains("part freed · part held for undo · 7 days"),
            "{text}"
        );
        assert!(text.contains("7.0 GB cleaned · 7 items"));
        assert!(text.contains("App caches (2) · freed"));
        assert!(text.contains("npm download cache (1) · held"));
        assert!(text.contains("5.0 GB freed now · 2.0 GB held for undo"));
        assert!(text.contains("The held part is not deleted yet."));
        assert!(text.contains("put the held items back"));
        assert!(
            text.lines().all(|l| super::super::columns(l) <= 80),
            "{text}"
        );
    }

    #[test]
    fn released_clean_says_it_is_final() {
        let text = render_clean(
            &CleanReport {
                wording: CLEAN,
                outcome: &outcome(7, 0),
                run: None,
                expired: &[],
                labels: &[],
                home: Path::new("/home/sam"),
                disk: None,
            },
            Style::plain(),
        );
        assert!(text.contains("space freed · cannot be undone"));
        assert!(text.contains("7.0 GB freed · 7 items"));
        assert!(!text.contains("dkit undo"));
    }

    #[test]
    fn clean_that_moved_nothing_does_not_claim_success() {
        let text = render_clean(
            &CleanReport {
                wording: CLEAN,
                outcome: &outcome(0, 0),
                run: None,
                expired: &[],
                labels: &[],
                home: Path::new("/home/sam"),
                disk: None,
            },
            Style::plain(),
        );
        assert!(text.contains("Nothing was cleaned"));
        assert!(!text.contains("moved aside") && !text.contains("dkit undo"));
        assert!(text.contains("could not be moved"));
        assert!(text.lines().all(|l| l == l.trim_end()), "{text:?}");

        let mut nothing = outcome(0, 0);
        nothing.failed.clear();
        let report = CleanReport {
            wording: CLEAN,
            outcome: &nothing,
            run: None,
            expired: &[],
            labels: &[],
            home: Path::new("/home/sam"),
            disk: None,
        };
        assert!(render_clean(&report, Style::plain()).contains("Nothing to clean right now"));
    }

    #[test]
    fn purge_report_uses_its_own_words_and_names() {
        let mut record = run("20261128-153045", 0, RunState::Held, ItemStatus::Held);
        for item in &mut record.items {
            item.rule_id = "node-modules".into();
        }
        let report = |outcome: &Outcome, run| {
            render_clean(
                &CleanReport {
                    wording: PURGE,
                    outcome,
                    run,
                    expired: &[],
                    labels: &[("node-modules", "Node packages")],
                    home: Path::new("/home/sam"),
                    disk: None,
                },
                Style::plain(),
            )
        };
        let text = report(&outcome(0, 3), Some(&record));
        assert!(
            text.contains("Purged") && !text.contains("Cleaned"),
            "{text}"
        );
        assert!(text.contains("3.0 GB moved aside · 3 items"));
        assert!(text.contains("Node packages (3)"));
        assert!(text.contains("dkit undo"));
        assert!(report(&outcome(0, 0), None).contains("Nothing was purged"));
        let mut nothing = outcome(0, 0);
        nothing.failed.clear();
        assert!(report(&nothing, None).contains("Nothing to purge right now"));
    }

    #[test]
    fn history_shows_state_and_time_left() {
        let now = UNIX_EPOCH + Duration::from_secs(10 * 86_400);
        let runs = [
            run(
                "20261128-153045",
                8 * 86_400,
                RunState::Held,
                ItemStatus::Held,
            ),
            run(
                "20261120-000000",
                3 * 86_400,
                RunState::Released,
                ItemStatus::Released,
            ),
            run(
                "20261119-000000",
                86_400,
                RunState::Restored,
                ItemStatus::Restored,
            ),
        ];
        let mut partly = run(
            "20261127-000000",
            7 * 86_400,
            RunState::Held,
            ItemStatus::Held,
        );
        partly.items[0].status = ItemStatus::Released;
        let text = render_history(&[partly], now, Style::plain());
        assert!(
            text.contains("7.0 GB") && text.contains("3.0 GB held for 4 days"),
            "{text}"
        );

        let text = render_history(&runs, now, Style::plain());
        assert!(text.contains("7.0 GB held for undo"), "{text}");
        assert!(text.contains("2 days ago") && text.contains("held · undo for 5 days"));
        assert!(text.contains("7 days ago") && text.contains("released"));
        assert!(text.contains("undone"));
        assert!(render_history(&[], now, Style::plain()).contains("Nothing has been removed yet."));

        // Rows fit the width, and an id with a suffix keeps the columns in line.
        let mut runs = runs.to_vec();
        runs.push(run(
            "20261128-153045-1",
            8 * 86_400,
            RunState::Held,
            ItemStatus::Held,
        ));
        let style = Style::plain();
        let text = render_history(&runs, now, style);
        let rows: Vec<&str> = text.lines().filter(|l| l.starts_with("  2026")).collect();
        assert_eq!(rows.len(), 4, "{text}");
        let size_ends: Vec<Option<usize>> = rows.iter().map(|row| row.find(" GB")).collect();
        assert!(size_ends.iter().all(|at| *at == size_ends[0]), "{text}");
        assert!(text.lines().all(|l| columns(l) <= style.width), "{text}");
    }

    #[test]
    fn undo_and_release_reports() {
        let restored = Restored {
            run_id: "20261128-153045".into(),
            restored_bytes: 3 * GB,
            restored_count: 2,
            kept: vec![Failure {
                path: "/home/sam/Library/Caches/app".into(),
                reason: "something new is already there".into(),
            }],
            held_bytes: GB,
            held_count: 1,
        };
        let text = render_restored(&restored, Path::new("/home/sam"), Style::plain());
        assert!(text.contains("3.0 GB put back · 2 items"));
        assert!(text.contains("1 item is still held"));
        assert!(text.contains("~/Library/Caches/app  something new is already there"));

        assert!(text.contains("dkit release") && !text.contains("other item"));

        // A partial undo says what is left and how to get at it.
        let partial = Restored {
            kept: Vec::new(),
            held_bytes: 5 * GB,
            held_count: 4,
            ..restored
        };
        let text = render_restored(&partial, Path::new("/home/sam"), Style::plain());
        assert!(
            text.contains("4 other items from this run are still held (5.0 GB)."),
            "{text}"
        );
        assert!(text.contains("dkit history 20261128-153045"));
        assert!(text.contains("dkit undo 20261128-153045"));
        assert!(!text.contains("dkit release"));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");

        let released = [
            Released {
                run_id: "a".into(),
                bytes: GB,
                items: 2,
                left: Vec::new(),
            },
            Released {
                run_id: "b".into(),
                bytes: GB,
                items: 1,
                left: Vec::new(),
            },
        ];
        let home = Path::new("/home/sam");
        let text = render_released(&released, home, Style::plain());
        assert!(text.contains("2.0 GB freed · 3 items from 2 runs"));
        assert!(!text.contains("could not be deleted") && !text.contains("sudo"));
        assert!(render_released(&[], home, Style::plain()).contains("Nothing is being held"));
    }

    // Paths are joined in the test, and another user's files and `sudo`
    // are a Unix matter.
    #[cfg(unix)]
    #[test]
    fn a_release_that_could_not_delete_everything_names_what_and_why() {
        use deskit_core::held::Refused;
        let home = Path::new("/home/sam");
        let held_at = PathBuf::from(
            "/home/sam/Library/Application Support/Deskit/runs/20261202-062511/items/104",
        );
        let theirs = held_at.join("com.example.recovery");
        let left = |refused: Vec<Refused>| Leftover {
            original: "/home/sam/Library/Caches/two".into(),
            held_at: held_at.clone(),
            bytes: Some(4 * deskit_core::format::BASE),
            refused,
        };
        let released = [Released {
            run_id: "20261202-062511".into(),
            bytes: 34 * GB,
            items: 359,
            left: vec![left(vec![Refused {
                path: theirs.clone(),
                reason: Refusal::NotOwner { owner: 0 },
            }])],
        }];
        let text = render_released(&released, home, Style::plain());
        assert!(
            text.contains("34.0 GB freed · 359 items from 1 run"),
            "{text}"
        );
        assert!(text.contains("1 item could not be deleted in full · 4.0 KB still held"));
        assert!(text.contains("~/Library/Caches/two/com.example.recovery  owned by root"));
        assert!(text.contains(
            "sudo rm -rf '/home/sam/Library/Application Support/Deskit/runs/\
             20261202-062511/items/104/com.example.recovery'"
        ));
        assert!(text.contains("dkit release") && text.contains("try again"));
        // Every line fits but the command, which is never cut.
        let style = Style::plain();
        assert!(
            text.lines()
                .filter(|l| !l.contains("sudo rm"))
                .all(|l| columns(l) <= style.width),
            "{text}"
        );

        // Other reasons get no command; many folders of another user are
        // named by the held item they are in.
        let others = [Released {
            left: vec![left(vec![
                Refused {
                    path: held_at.join("a"),
                    reason: Refusal::AccessControl,
                },
                Refused {
                    path: held_at.join("b"),
                    reason: Refusal::Locked,
                },
            ])],
            ..released[0].clone()
        }];
        let text = render_released(&others, home, style);
        assert!(text.contains("~/Library/Caches/two/a  an access-control list forbids"));
        assert!(text.contains("~/Library/Caches/two/b  locked against changes"));
        assert!(!text.contains("sudo"));
        let many: Vec<Refused> = (0..5)
            .map(|n| Refused {
                path: held_at.join(format!("d{n}")),
                reason: Refusal::NotOwner { owner: 0 },
            })
            .collect();
        let many = [Released {
            left: vec![left(many)],
            ..released[0].clone()
        }];
        let text = render_released(&many, home, style);
        assert!(text.contains("+ 2 more · --json lists them"));
        assert!(text.contains("items/104'\n"), "{text}");

        // A quote in a path stays a quote in the command.
        assert_eq!(shell_quoted(Path::new("/a/it's")), r"'/a/it'\''s'");
    }

    #[test]
    fn history_and_one_run_show_what_could_not_be_deleted() {
        let now = UNIX_EPOCH + Duration::from_secs(10 * 86_400);
        let mut record = run(
            "20261202-062511",
            9 * 86_400,
            RunState::Released,
            ItemStatus::Released,
        );
        record.items[1].status = ItemStatus::Leftover;
        record.items[1].left_bytes = Some(4 * deskit_core::format::BASE);
        let text = render_history(std::slice::from_ref(&record), now, Style::plain());
        assert!(text.contains("released · 4.0 KB not deleted"), "{text}");
        assert!(text.contains("try again to delete what is left"));
        let text = render_run(&record, Path::new("/home/sam"), now, Style::plain());
        assert!(
            text.contains("not freed  ~/Library/Caches/1/  4.0 KB left, could not be deleted"),
            "{text}"
        );
        assert!(text.contains("dkit release 20261202-062511"));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");
    }

    #[test]
    fn one_run_lists_every_item_and_what_became_of_it() {
        let now = UNIX_EPOCH + Duration::from_secs(10 * 86_400);
        let mut record = run(
            "20261128-153045",
            8 * 86_400,
            RunState::Held,
            ItemStatus::Held,
        );
        record.items[0].status = ItemStatus::Released;
        record.items[1].status = ItemStatus::Restored;
        record.items[2].original = PathBuf::from(format!("/home/sam/{}end", "deep/".repeat(30)));
        let text = render_run(&record, Path::new("/home/sam"), now, Style::plain());
        let position = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("{needle}\n{text}"))
        };
        assert!(text.contains("Run 20261128-153045"));
        assert!(text.contains("2.0 GB held · undo for 5 days"));
        // The held item leads, then the rest by size.
        assert!(position("held     ") < position("freed    "));
        assert!(position("4.0 GB  freed      ~/Library/Caches/0/") < position("put back"));
        assert!(text.contains("1.0 GB  put back   ~/Library/Caches/1/"));
        assert!(text.contains("not moved  ~/Library/Caches/3/  permission denied"));
        assert!(text.contains('…') && text.contains("deep/end/"));
        assert!(text.contains("dkit undo 20261128-153045 <path>"));
        assert!(text.lines().all(|l| columns(l) <= 80), "{text}");

        record.state = RunState::Released;
        let text = render_run(&record, Path::new("/home/sam"), now, Style::plain());
        assert!(text.contains("released") && !text.contains("dkit undo"));
    }

    #[test]
    fn time_spans() {
        assert_eq!(span(Duration::from_secs(5)), "under a minute");
        assert_eq!(span(Duration::from_secs(60)), "1 minute");
        assert_eq!(span(Duration::from_secs(7_200)), "2 hours");
        assert_eq!(span(HOLD_PERIOD), "7 days");
        assert_eq!(remaining(HOLD_PERIOD - Duration::from_secs(5)), "7 days");
        assert_eq!(remaining(Duration::from_secs(86_400)), "1 day");
        assert_eq!(remaining(Duration::from_secs(3_601)), "2 hours");
        assert_eq!(remaining(Duration::from_secs(30)), "under a minute");
        let now = UNIX_EPOCH + Duration::from_secs(100);
        assert_eq!(ago(now, UNIX_EPOCH + Duration::from_secs(90)), "just now");
        // A clock that went backwards must not panic.
        assert_eq!(ago(now, UNIX_EPOCH + Duration::from_secs(500)), "just now");
    }
}
