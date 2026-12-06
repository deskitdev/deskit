//! What `dkit remove` shows before it deletes anything, and afterwards.

use std::fmt::Write;
use std::path::Path;

use deskit_core::format;
use deskit_core::held::Failure;
use deskit_core::remove::{Item, Outcome, Plan, Program, What};

use super::{Style, dir_mark, plural, squeeze, tilde, wrap};

/// Wide enough for the longest label.
const LABEL: usize = 22;
const LEFT_SHOWN: usize = 8;

fn label(what: What) -> &'static str {
    match what {
        What::Runs => "Held files and history",
        What::KeepList => "Keep list",
        What::PurgeFolders => "Saved purge folders",
        What::DebugLog => "Debug log",
        What::AnalyzeResults => "Saved analyze results",
        What::Unfinished => "Unfinished save",
        What::FinderFile => "Finder's folder file",
    }
}

fn header(o: &mut String, note: &str, style: Style) {
    let title = "Remove Deskit";
    let _ = writeln!(
        o,
        "\n  {}{}{}\n",
        style.title(title),
        style.gap(title, note),
        style.dim(note)
    );
}

fn row(o: &mut String, bytes: u64, label: &str, path: &Path, is_dir: bool, home: &Path, s: Style) {
    // 2 indent + 9 size + 2 + the label + 2.
    let room = s.width.saturating_sub(15 + LABEL);
    let mut shown = tilde(path, home);
    if is_dir {
        shown.push(dir_mark(&shown));
    }
    let _ = writeln!(
        o,
        "  {:>9}  {label:<LABEL$}  {}",
        format::bytes(bytes),
        s.dim(&squeeze(&shown, room))
    );
}

fn rows(o: &mut String, items: &[Item], program: Option<&Program>, home: &Path, style: Style) {
    for item in items {
        row(
            o,
            item.bytes,
            label(item.what),
            &item.path,
            item.is_dir,
            home,
            style,
        );
    }
    if let Some(program) = program {
        row(
            o,
            program.bytes,
            "The dkit program",
            &program.install.path,
            false,
            home,
            style,
        );
    }
}

/// How many held runs are named before the rest are counted.
const SHOWN_RUNS: usize = 5;

fn paragraph(o: &mut String, text: &str, style: Style) {
    for line in wrap(text, style.width.saturating_sub(4)) {
        let _ = writeln!(o, "  {line}");
    }
}

/// What stayed and why, one entry over two lines so long paths fit.
fn left(o: &mut String, heading: &str, left: &[Failure], home: &Path, style: Style) {
    if left.is_empty() {
        return;
    }
    let _ = writeln!(o, "  {}", style.bold(heading));
    let room = style.width.saturating_sub(6);
    for entry in left.iter().take(LEFT_SHOWN) {
        let _ = writeln!(o, "    {}", squeeze(&tilde(&entry.path, home), room));
        for line in wrap(&entry.reason, room.saturating_sub(2)) {
            let _ = writeln!(o, "      {}", style.dim(&line));
        }
    }
    if left.len() > LEFT_SHOWN {
        let _ = writeln!(
            o,
            "    {}",
            style.dim(&format!(
                "+ {} more · --json lists them",
                left.len() - LEFT_SHOWN
            ))
        );
    }
    let _ = writeln!(o);
}

/// The program, when this command leaves it in place: why, and the command
/// that removes it if there is one.
fn program_stays(o: &mut String, program: &Program, removed: bool, home: &Path, style: Style) {
    if removed {
        return;
    }
    let Some(reason) = &program.left_because else {
        return;
    };
    let shown = tilde(&program.install.path, home);
    paragraph(
        o,
        &format!("The dkit program stays at {shown}: {reason}."),
        style,
    );
    if let Some(command) = &program.command {
        let _ = writeln!(o, "  To remove it, run:\n\n    {}", style.bold(command));
    }
    let _ = writeln!(o);
}

const STARTUP_NOTE: &str = "Your shell's startup files are not touched. If you added a line \
                            there for dkit, such as tab completion, remove it yourself.";

/// The preview. `asking` is true when a question follows it at once, where
/// naming the command to run next would only be in the way.
pub fn render(plan: &Plan, home: &Path, asking: bool, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;
    header(o, "nothing has been removed", style);

    let deleted_program = plan.program.delete.then_some(&plan.program);
    if plan.items.is_empty() && deleted_program.is_none() {
        let _ = writeln!(
            o,
            "  {}\n",
            style.bold("Deskit has no files of its own on this machine.")
        );
    } else {
        let _ = writeln!(
            o,
            "  {}",
            style.bold(&format!(
                "This would delete {}:",
                format::bytes(plan.total_bytes)
            ))
        );
        rows(o, &plan.items, deleted_program, home, style);
        let _ = writeln!(o);
    }

    if plan.held_run_count > 0 {
        paragraph(
            o,
            &format!(
                "{} {} holding {} ({}) that `dkit undo` can still put back. Deleting them \
                 ends undo for good. To put one back first:",
                plural(plan.held_run_count as u64, "run", "runs"),
                if plan.held_run_count == 1 {
                    "is"
                } else {
                    "are"
                },
                plural(plan.held_count as u64, "item", "items"),
                format::bytes(plan.held_bytes),
            ),
            style,
        );
        let _ = writeln!(o);
        for run in plan.held_runs.iter().take(SHOWN_RUNS) {
            let _ = writeln!(
                o,
                "    {}  {}",
                style.bold(&format!("dkit undo {}", run.id)),
                style.dim(&format!(
                    "{} · {}",
                    format::bytes(run.bytes),
                    plural(run.count as u64, "item", "items")
                )),
            );
        }
        if plan.held_runs.len() > SHOWN_RUNS {
            let _ = writeln!(
                o,
                "    {}",
                style.dim(&format!(
                    "+ {} more · dkit history lists them",
                    plan.held_runs.len() - SHOWN_RUNS
                )),
            );
        }
        let _ = writeln!(o);
        paragraph(
            o,
            "`dkit history <run>` shows what a run is holding.",
            style,
        );
        let _ = writeln!(o);
    }

    left(o, "Left where it is", &plan.left_alone, home, style);
    program_stays(o, &plan.program, false, home, style);

    if !plan.items.is_empty() || deleted_program.is_some() {
        paragraph(o, STARTUP_NOTE, style);
        if !asking {
            let _ = writeln!(
                o,
                "\n  {}  {}",
                style.bold("dkit remove"),
                style.dim("delete what is listed above")
            );
        }
    }
    out
}

pub fn render_done(outcome: &Outcome, home: &Path, style: Style) -> String {
    let mut out = String::new();
    let o = &mut out;
    let removed_program = outcome.program_removed.then_some(&outcome.program);
    let nothing = outcome.removed.is_empty() && removed_program.is_none();
    header(
        o,
        if nothing {
            "nothing was removed"
        } else {
            "removed"
        },
        style,
    );

    if nothing {
        let _ = writeln!(o, "  {}\n", style.bold("There was nothing to delete."));
    } else {
        let _ = writeln!(
            o,
            "  {}",
            style.good(&format!(
                "Deleted {}:",
                format::bytes(outcome.removed_bytes)
            ))
        );
        rows(o, &outcome.removed, removed_program, home, style);
        let _ = writeln!(o);
    }

    left(o, "Left where it is", &outcome.failed, home, style);
    program_stays(o, &outcome.program, outcome.program_removed, home, style);
    if outcome.program_removed {
        paragraph(o, STARTUP_NOTE, style);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use deskit_core::install::{Install, Origin};
    use deskit_core::remove::HeldRun;

    use super::*;

    const DATA: &str = "/home/sam/Library/Application Support/Deskit";

    fn item(what: What, name: &str, bytes: u64) -> Item {
        Item {
            what,
            path: PathBuf::from(DATA).join(name),
            bytes,
            is_dir: what == What::Runs,
        }
    }

    fn program(origin: Origin) -> Program {
        let install = Install {
            path: PathBuf::from("/home/sam/.local/bin/dkit"),
            origin,
        };
        Program {
            bytes: 3_100_000,
            delete: origin == Origin::Standalone,
            left_because: install.managed_by().map(|how| format!("it {how}")),
            command: install.uninstall_command(),
            install,
        }
    }

    fn plan(origin: Origin) -> Plan {
        Plan {
            data_dir: PathBuf::from(DATA),
            items: vec![
                item(What::Runs, "runs", 12_300_000),
                item(What::KeepList, "keep.txt", 164),
                item(What::Unfinished, "keep.txt.tmp", 20),
                item(What::DebugLog, "debug.log", 4_000),
            ],
            total_bytes: 15_404_184,
            run_count: 5,
            held_run_count: 2,
            held_bytes: 12_000_000,
            held_count: 4,
            held_runs: vec![
                HeldRun {
                    id: "20260102-000000".into(),
                    bytes: 9_000_000,
                    count: 3,
                },
                HeldRun {
                    id: "20260101-000000".into(),
                    bytes: 3_000_000,
                    count: 1,
                },
            ],
            left_alone: vec![Failure {
                path: PathBuf::from(DATA).join("notes.txt"),
                reason: "is not one of Deskit's files".into(),
            }],
            program: program(origin),
        }
    }

    fn fits(text: &str) {
        assert!(!text.contains('\x1b') && !text.contains('!'), "{text}");
        for line in text.lines() {
            assert!(line.chars().count() <= 80, "too wide: {line}");
        }
    }

    #[test]
    fn the_preview_lists_everything_and_says_what_ends_with_it() {
        let home = Path::new("/home/sam");
        let text = render(&plan(Origin::Standalone), home, false, Style::plain());
        let asked = render(&plan(Origin::Standalone), home, true, Style::plain());
        assert!(!asked.contains("delete what is listed above"), "{asked}");
        assert!(asked.contains("ends undo for good"));
        for expected in [
            "Remove Deskit",
            "nothing has been removed",
            "This would delete",
            "Held files and history",
            "Keep list",
            "Unfinished save",
            "Debug log",
            "The dkit program",
            "~/.local/bin/dkit",
            "2 runs are holding 4 items",
            "dkit undo 20260102-000000",
            "dkit undo 20260101-000000",
            "ends undo for good",
            "`dkit undo`",
            "Left where it is",
            "is not one of Deskit's files",
            "startup files are not touched",
            "dkit remove",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
        fits(&text);

        // A Homebrew copy: the program is not in the list, and the command
        // that removes it is given.
        let text = render(&plan(Origin::Homebrew), home, false, Style::plain());
        assert!(!text.contains("The dkit program  "), "{text}");
        assert!(
            text.contains("The dkit program stays at ~/.local/bin/dkit")
                && text.contains("was installed with Homebrew")
                && text.contains("    brew uninstall deskitdev/tap/deskit"),
            "{text}"
        );
        fits(&text);

        let mut one = plan(Origin::Standalone);
        (one.held_run_count, one.held_count) = (1, 1);
        let text = render(&one, home, false, Style::plain());
        assert!(text.contains("1 run is holding 1 item ("), "{text}");
    }

    #[test]
    fn a_machine_with_nothing_of_deskits_says_so() {
        let home = Path::new("/home/sam");
        let mut empty = plan(Origin::Cargo);
        empty.items.clear();
        empty.left_alone.clear();
        (empty.held_run_count, empty.total_bytes) = (0, 0);
        let text = render(&empty, home, false, Style::plain());
        assert!(
            text.contains("Deskit has no files of its own on this machine.")
                && text.contains("cargo uninstall deskit")
                && !text.contains("holding")
                && !text.contains("delete what is listed"),
            "{text}"
        );
        fits(&text);
    }

    #[test]
    fn the_result_says_what_went_and_what_stayed() {
        let home = Path::new("/home/sam");
        let planned = plan(Origin::Standalone);
        let mut done = Outcome {
            removed: planned.items.clone(),
            removed_bytes: planned.total_bytes,
            data_dir_removed: false,
            program_removed: true,
            failed: planned.left_alone.clone(),
            program: planned.program.clone(),
        };
        let text = render_done(&done, home, Style::plain());
        for expected in [
            "Deleted ",
            "Held files and history",
            "The dkit program",
            "Left where it is",
            "notes.txt",
            "startup files are not touched",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
        fits(&text);

        done.program = program(Origin::Cargo);
        done.program_removed = false;
        let text = render_done(&done, home, Style::plain());
        assert!(
            text.contains("The dkit program stays") && text.contains("cargo uninstall deskit"),
            "{text}"
        );
        fits(&text);

        done.removed.clear();
        let text = render_done(&done, home, Style::plain());
        assert!(text.contains("There was nothing to delete."), "{text}");
    }
}
