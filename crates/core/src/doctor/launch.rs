//! Startup items whose program is gone (macOS).
//!
//! Looks only at the person's own `~/Library/LaunchAgents`. The folders
//! under `/Library` hold the same kind of file, but changing those takes
//! administrator rights, so a note about them is one nobody could act on.
//!
//! The one claim made here is "this file names a program that is not
//! there". Everything that falls short of proving it is left as not
//! checked, since a wrong claim could lead someone to remove a working item.

use std::io;
use std::path::{Path, PathBuf};

use super::{Check, Item, counted, listed};
use crate::Env;
use crate::env::below;
use crate::plist::{self, Value};

const ID: &str = "startup_items";
const TITLE: &str = "Startup items";

/// What one startup item came to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Verdict {
    /// Names a program that is there.
    Present,
    /// Names a program, by a full path, that is not there.
    Missing(String),
    /// A property list with no program in it.
    NoProgram,
    /// Names something whose presence or absence proves nothing.
    Indirect,
    /// The file could not be read as a property list.
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    name: String,
    path: PathBuf,
    verdict: Verdict,
}

/// Programs that run something else. Whether they exist says nothing about
/// whether the thing they run still does.
const LAUNCHERS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "csh",
    "tcsh",
    "fish",
    "env",
    "open",
    "osascript",
    "nice",
    "nohup",
    "caffeinate",
    "arch",
    "xcrun",
    "python",
    "ruby",
    "perl",
    "node",
    "deno",
    "bun",
    "php",
    "java",
    "swift",
    "tclsh",
];

fn is_launcher(program: &str) -> bool {
    let name = program.rsplit('/').next().unwrap_or(program);
    // `python3` and `python3.12` are `python`.
    let name = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    LAUNCHERS.iter().any(|l| name.eq_ignore_ascii_case(l))
}

/// Judges one file. `value` reads a key from it and `exists` asks whether a
/// program is there, so both can be supplied by a test.
fn judge(
    file: &Path,
    value: &dyn Fn(&Path, &str) -> Value,
    exists: &dyn Fn(&str) -> io::Result<bool>,
) -> Verdict {
    let program = match value(file, "Program") {
        Value::Found(program) => program,
        Value::Unreadable => return Verdict::Unreadable,
        Value::Absent => match value(file, "ProgramArguments.0") {
            Value::Found(program) => program,
            Value::Unreadable => return Verdict::Unreadable,
            Value::Absent => {
                return match value(file, "BundleProgram") {
                    Value::Found(_) => Verdict::Indirect,
                    Value::Absent => Verdict::NoProgram,
                    Value::Unreadable => Verdict::Unreadable,
                };
            }
        },
    };
    // These are macOS paths whatever system the code is compiled for, so
    // they are read as text and not through `Path::is_absolute`.
    let relative = !program.starts_with('/');
    // A disk that is not plugged in looks exactly like a program removed.
    let on_other_disk = program == "/Volumes" || program.starts_with("/Volumes/");
    if relative || on_other_disk || is_launcher(&program) {
        return Verdict::Indirect;
    }
    match exists(&program) {
        Ok(true) => Verdict::Present,
        Err(_) => Verdict::Indirect,
        // A path inside an app's bundle can be given next to the program;
        // which of the two is used is the system's business, so its
        // presence takes the claim away.
        Ok(false) => match value(file, "BundleProgram") {
            Value::Absent => Verdict::Missing(program),
            Value::Found(_) | Value::Unreadable => Verdict::Indirect,
        },
    }
}

/// Judges every `.plist` directly in `dir`, in name order. `Ok(empty)` when
/// the folder is not there, which is the usual state of a new account.
fn inspect(
    dir: &Path,
    value: &dyn Fn(&Path, &str) -> Value,
    exists: &dyn Fn(&str) -> io::Result<bool>,
) -> Result<Vec<Found>, &'static str> {
    let entries = match dir.read_dir() {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err("your LaunchAgents folder cannot be read"),
    };
    let mut found: Vec<Found> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "plist"))
        .filter_map(|path| {
            let name = path.file_stem()?.to_string_lossy().into_owned();
            let verdict = judge(&path, value, exists);
            Some(Found {
                name,
                path,
                verdict,
            })
        })
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

fn summarise(found: Result<Vec<Found>, &'static str>) -> Check {
    let found = match found {
        Ok(found) => found,
        Err(reason) => return Check::unknown(ID, TITLE, reason),
    };
    if found.is_empty() {
        return Check::ok(ID, TITLE, "You have no startup items of your own.");
    }
    let total = found.len();
    let unreadable = count(&found, |v| *v == Verdict::Unreadable);
    // Every file failing the same way points at the tool, not at the files.
    if unreadable == total {
        return Check::unknown(
            ID,
            TITLE,
            &format!(
                "none of your {} could be read",
                counted(total, "startup item", "startup items")
            ),
        );
    }
    let unchecked = unreadable + count(&found, |v| *v == Verdict::Indirect);
    let aside = if unchecked == 0 {
        String::new()
    } else {
        format!(" {unchecked} could not be checked (started through a shell, for instance).")
    };
    let missing: Vec<Item> = found
        .into_iter()
        .filter_map(|found| match found.verdict {
            Verdict::Missing(program) => Some(Item {
                name: found.name,
                path: Some(found.path),
                detail: Some(program),
            }),
            _ => None,
        })
        .collect();
    if missing.is_empty() {
        return Check::ok(
            ID,
            TITLE,
            format!(
                "{}, none pointing to a missing program.{aside}",
                counted(total, "startup item", "startup items")
            ),
        );
    }
    let summary = format!(
        "{} to a program that is no longer there: {}.{aside}",
        counted(missing.len(), "startup item points", "startup items point"),
        listed(&missing)
    );
    Check::note(
        ID,
        TITLE,
        summary,
        missing,
        "Removing the item's file from ~/Library/LaunchAgents, or installing the app again, \
         resolves it. Deskit leaves these files alone.",
    )
}

fn count(found: &[Found], which: impl Fn(&Verdict) -> bool) -> usize {
    found.iter().filter(|f| which(&f.verdict)).count()
}

pub(super) fn check(env: &Env) -> Check {
    let dir = below(env.home(), "Library/LaunchAgents");
    summarise(inspect(&dir, &plist::read, &|program| {
        Path::new(program).try_exists()
    }))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::super::State;
    use super::*;

    /// A property list as a list of the keys it has.
    fn plist(keys: &[(&str, &str)]) -> impl Fn(&Path, &str) -> Value + use<> {
        let keys: Vec<(String, String)> = keys
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect();
        move |_, key| {
            keys.iter()
                .find(|(name, _)| name == key)
                .map_or(Value::Absent, |(_, value)| Value::Found(value.clone()))
        }
    }

    fn gone(_: &str) -> io::Result<bool> {
        Ok(false)
    }

    fn there(_: &str) -> io::Result<bool> {
        Ok(true)
    }

    fn verdict(keys: &[(&str, &str)]) -> Verdict {
        judge(Path::new("x.plist"), &plist(keys), &gone)
    }

    #[test]
    fn only_a_full_path_to_an_absent_program_counts_as_missing() {
        let app = "/Applications/Gone.app/Contents/MacOS/helper";
        assert_eq!(
            verdict(&[("Program", app)]),
            Verdict::Missing(app.to_string())
        );
        assert_eq!(
            verdict(&[("ProgramArguments.0", app)]),
            Verdict::Missing(app.to_string())
        );
        assert_eq!(
            judge(Path::new("x"), &plist(&[("Program", app)]), &there),
            Verdict::Present
        );
        // `Program` is what runs when both are given.
        let both: &[(&str, &str)] = &[("Program", "/bin/sh"), ("ProgramArguments.0", app)];
        assert_eq!(verdict(both), Verdict::Indirect);
    }

    #[test]
    fn a_file_with_no_program_is_its_own_state_never_missing() {
        assert_eq!(verdict(&[]), Verdict::NoProgram);
        assert_eq!(verdict(&[("Label", "com.example.x")]), Verdict::NoProgram);
    }

    #[test]
    fn a_launcher_as_the_program_proves_nothing() {
        for launcher in [
            "/bin/sh",
            "/bin/bash",
            "/bin/zsh",
            "/usr/bin/env",
            "/usr/bin/open",
            "/usr/bin/python3",
            "/opt/homebrew/bin/python3.12",
            "/usr/bin/ruby",
            "/usr/local/bin/node",
            "/usr/bin/osascript",
        ] {
            // Not missing when it is absent, and not fine when it is there.
            assert_eq!(
                verdict(&[("ProgramArguments.0", launcher)]),
                Verdict::Indirect,
                "{launcher}"
            );
            assert_eq!(
                judge(Path::new("x"), &plist(&[("Program", launcher)]), &there),
                Verdict::Indirect,
                "{launcher}"
            );
        }
        // Near misses: programs whose names only resemble a launcher.
        for program in [
            "/Applications/Open.app/Contents/MacOS/opener",
            "/usr/local/bin/shell-helper",
            "/usr/local/bin/nodemon",
            "/Applications/Env.app/Contents/MacOS/env2x",
        ] {
            assert_eq!(
                verdict(&[("Program", program)]),
                Verdict::Missing(program.to_string()),
                "{program}"
            );
        }
    }

    #[test]
    fn relative_paths_bundle_programs_and_other_disks_prove_nothing() {
        for program in [
            "helper",
            "Contents/MacOS/helper",
            "~/bin/helper",
            "",
            "/Volumes/Backup/Tools/helper",
            "/Volumes",
        ] {
            assert_eq!(
                verdict(&[("ProgramArguments.0", program)]),
                Verdict::Indirect,
                "{program:?}"
            );
        }
        assert_eq!(
            verdict(&[("BundleProgram", "Contents/MacOS/helper")]),
            Verdict::Indirect
        );
        let with_bundle: &[(&str, &str)] = &[
            ("BundleProgram", "Contents/MacOS/helper"),
            ("ProgramArguments.0", "/Applications/Gone.app/helper"),
        ];
        assert_eq!(verdict(with_bundle), Verdict::Indirect);
        // A near miss: a folder that only begins like the one for disks.
        assert_eq!(
            verdict(&[("Program", "/VolumesOld/helper")]),
            Verdict::Missing("/VolumesOld/helper".into())
        );
        // A program that cannot be looked at is not known to be gone.
        let denied = |_: &str| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(
            judge(
                Path::new("x"),
                &plist(&[("Program", "/private/x/helper")]),
                &denied
            ),
            Verdict::Indirect
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_missing() {
        let unreadable = |_: &Path, _: &str| Value::Unreadable;
        assert_eq!(
            judge(Path::new("x"), &unreadable, &gone),
            Verdict::Unreadable
        );
        // Readable at first, then not: still no claim.
        let later = |_: &Path, key: &str| match key {
            "Program" => Value::Absent,
            _ => Value::Unreadable,
        };
        assert_eq!(judge(Path::new("x"), &later, &gone), Verdict::Unreadable);
    }

    /// Reads a test's stand-in for a property list: `key=value` lines, or
    /// the word `broken`.
    fn fake(file: &Path, key: &str) -> Value {
        let text = fs::read_to_string(file).unwrap();
        if text.starts_with("broken") {
            return Value::Unreadable;
        }
        text.lines()
            .filter_map(|line| line.split_once('='))
            .find(|(name, _)| *name == key)
            .map_or(Value::Absent, |(_, value)| Value::Found(value.into()))
    }

    #[test]
    fn a_folder_is_summed_up_with_the_missing_ones_named() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("LaunchAgents");
        // No folder at all is the usual state of a new account.
        let none = summarise(inspect(&dir, &fake, &gone));
        assert_eq!(none.state, State::Ok);
        assert_eq!(none.summary, "You have no startup items of your own.");

        fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, text: &str| fs::write(dir.join(name), text).unwrap();
        write("com.example.shell.plist", "ProgramArguments.0=/bin/sh\n");
        write("com.example.empty.plist", "");
        write("com.example.broken.plist", "broken");
        write("notes.txt", "Program=/Applications/Gone.app/x\n");
        let quiet = summarise(inspect(&dir, &fake, &gone));
        assert_eq!(quiet.state, State::Ok, "{quiet:?}");
        assert_eq!(
            quiet.summary,
            "3 startup items, none pointing to a missing program. 2 could not be checked \
             (started through a shell, for instance)."
        );
        assert!(quiet.items.is_empty() && quiet.advice.is_none());

        write("com.example.b.plist", "Program=/Applications/B.app/b\n");
        write(
            "com.example.a.plist",
            "ProgramArguments.0=/Applications/A.app/a\n",
        );
        let all_there = summarise(inspect(&dir, &fake, &there));
        assert_eq!(all_there.state, State::Ok);

        let noted = summarise(inspect(&dir, &fake, &gone));
        assert_eq!(noted.state, State::Note);
        assert_eq!(
            noted.summary,
            "2 startup items point to a program that is no longer there: com.example.a, \
             com.example.b. 2 could not be checked (started through a shell, for instance)."
        );
        assert_eq!(noted.items.len(), 2);
        assert_eq!(noted.items[0].name, "com.example.a");
        assert_eq!(
            noted.items[0].path.as_deref(),
            Some(dir.join("com.example.a.plist").as_path())
        );
        assert_eq!(
            noted.items[0].detail.as_deref(),
            Some("/Applications/A.app/a")
        );
        let advice = noted.advice.unwrap();
        assert!(advice.contains("installing the app again") && advice.contains("leaves"));

        fs::remove_file(dir.join("com.example.a.plist")).unwrap();
        let one = summarise(inspect(&dir, &fake, &gone));
        assert!(
            one.summary.starts_with(
                "1 startup item points to a program that is no longer there: com.example.b."
            ),
            "{}",
            one.summary
        );
    }

    #[test]
    fn a_tool_that_reads_nothing_makes_the_check_unknown() {
        let home = tempfile::tempdir().unwrap();
        fs::write(home.path().join("a.plist"), "broken").unwrap();
        fs::write(home.path().join("b.plist"), "broken").unwrap();
        let check = summarise(inspect(home.path(), &fake, &gone));
        assert_eq!(check.state, State::Unknown);
        assert_eq!(
            check.summary,
            "Could not be checked: none of your 2 startup items could be read."
        );
        let unreadable = summarise(Err("your LaunchAgents folder cannot be read"));
        assert_eq!(unreadable.state, State::Unknown);
    }

    /// The real tool against real files, to hold the reading of its answers
    /// to what it prints. Only where the tool exists.
    #[cfg(target_os = "macos")]
    #[test]
    fn real_property_lists_are_read_with_the_systems_tool() {
        const HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">";
        let home = tempfile::tempdir().unwrap();
        let env = Env::new(crate::env::real_path(home.path()).unwrap());
        let dir = below(env.home(), "Library/LaunchAgents");
        fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, body: &str| {
            fs::write(dir.join(name), format!("{HEAD}{body}</plist>\n")).unwrap();
        };
        let gone = dir.join("no-such-program");
        write(
            "com.example.gone.plist",
            &format!(
                "<dict><key>ProgramArguments</key><array><string>{}</string></array></dict>",
                gone.display()
            ),
        );
        write(
            "com.example.shell.plist",
            "<dict><key>ProgramArguments</key><array><string>/bin/sh</string>\
             <string>-c</string></array></dict>",
        );
        write(
            "com.example.there.plist",
            "<dict><key>Program</key><string>/bin/ls</string></dict>",
        );
        write("com.example.empty.plist", "<dict/>");
        write(
            "com.example.noargs.plist",
            "<dict><key>ProgramArguments</key><array/></dict>",
        );
        fs::write(dir.join("com.example.corrupt.plist"), "not a plist {{{").unwrap();

        let exists = |program: &str| Path::new(program).try_exists();
        let found = inspect(&dir, &plist::read, &exists).unwrap();
        let verdicts: Vec<(&str, &Verdict)> = found
            .iter()
            .map(|f| (f.name.as_str(), &f.verdict))
            .collect();
        assert_eq!(
            verdicts,
            [
                ("com.example.corrupt", &Verdict::Unreadable),
                ("com.example.empty", &Verdict::NoProgram),
                (
                    "com.example.gone",
                    &Verdict::Missing(gone.display().to_string())
                ),
                ("com.example.noargs", &Verdict::NoProgram),
                ("com.example.shell", &Verdict::Indirect),
                ("com.example.there", &Verdict::Present),
            ]
        );
        let check = check(&env);
        assert_eq!(check.state, State::Note);
        assert_eq!(check.items.len(), 1);
    }
}
