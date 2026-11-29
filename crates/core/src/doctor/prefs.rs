//! Settings files that cannot be read as property lists (macOS).
//!
//! Looks only at the files directly in `~/Library/Preferences`, and only at
//! whether each one parses. What a file says is never read.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;

use super::{Check, Item, counted, listed};
use crate::Env;
use crate::env::below;
use crate::plist::PLUTIL;
use crate::program::{self, Ran};

const ID: &str = "settings_files";
const TITLE: &str = "Settings files";

/// Files handed to one run of the tool, to stay well inside the length a
/// command line may have however many settings files there are.
const PER_RUN: usize = 200;

/// The names of the files worth checking, in order.
///
/// Left out: empty files, which apps create as placeholders and read as "no
/// settings yet"; lock files and half-written copies, which do not end in
/// `.plist`; and files this user may not open, which macOS keeps private to
/// itself. That last group fails the same way a damaged file does, and
/// telling them apart afterwards would mean trusting the wording of an
/// error message, so they are taken out before the tool sees them.
fn candidates(dir: &Path) -> Result<Vec<String>, &'static str> {
    let entries = match dir.read_dir() {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err("your Preferences folder cannot be read"),
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension() != Some(OsStr::new("plist")) {
                return None;
            }
            let meta = path.metadata().ok()?;
            if !meta.is_file() || meta.len() == 0 {
                return None;
            }
            fs::File::open(&path).ok()?;
            entry.file_name().into_string().ok()
        })
        .collect();
    names.sort();
    Ok(names)
}

/// Reads what `plutil -lint -s` printed for `names`: one line for each file
/// that failed, as `name: (reason)`. Returns those as `(name, reason)`.
///
/// A line is only believed when it starts with a name that was asked about.
fn parse_lint(said: &str, names: &[String]) -> Vec<(String, String)> {
    let asked: HashSet<&str> = names.iter().map(String::as_str).collect();
    let mut failed = Vec::new();
    for line in said.lines() {
        // A name may itself hold ": ", so every split is tried.
        let split = line
            .match_indices(": ")
            .map(|(at, _)| (&line[..at], &line[at + 2..]))
            .find(|(name, _)| asked.contains(name));
        let Some((name, rest)) = split else { continue };
        let rest = rest.trim();
        if rest == "OK" {
            continue;
        }
        let reason = rest
            .strip_prefix('(')
            .and_then(|r| r.strip_suffix(')'))
            .unwrap_or(rest);
        failed.push((name.to_string(), reason.to_string()));
    }
    failed
}

/// What one run of the tool came to: the files that failed, or why the run
/// tells nothing.
fn read_lint(ran: &Ran, names: &[String]) -> Result<Vec<(String, String)>, String> {
    let failed = parse_lint(&format!("{}{}", ran.stdout, ran.stderr), names);
    // It says a file failed without saying which in a way we can read.
    if !ran.success && failed.is_empty() {
        return Err("plutil gave an answer Deskit does not understand".to_string());
    }
    Ok(failed)
}

fn lint(dir: &Path, names: &[String]) -> Result<Vec<(String, String)>, String> {
    let mut failed = Vec::new();
    for chunk in names.chunks(PER_RUN) {
        // `--` so that a file whose name starts with a dash is not an option.
        let mut args = vec!["-lint", "-s", "--"];
        args.extend(chunk.iter().map(String::as_str));
        let ran = program::run(PLUTIL, &args, Some(dir), program::LIMIT)?;
        failed.extend(read_lint(&ran, chunk)?);
    }
    Ok(failed)
}

fn summarise(dir: &Path, total: usize, failed: Result<Vec<(String, String)>, String>) -> Check {
    let failed = match failed {
        Ok(failed) => failed,
        Err(reason) => return Check::unknown(ID, TITLE, &reason),
    };
    if total == 0 {
        return Check::ok(ID, TITLE, "No settings files to check.");
    }
    if failed.is_empty() {
        return Check::ok(
            ID,
            TITLE,
            format!(
                "{}, all readable.",
                counted(total, "settings file", "settings files")
            ),
        );
    }
    let items: Vec<Item> = failed
        .into_iter()
        .map(|(name, reason)| Item {
            path: Some(dir.join(&name)),
            name,
            detail: Some(reason),
        })
        .collect();
    let summary = format!(
        "{} cannot be read as a property list: {}.",
        counted(items.len(), "settings file", "settings files"),
        listed(&items)
    );
    Check::note(
        ID,
        TITLE,
        summary,
        items,
        "An app usually makes its settings file again if the file is moved away, starting \
         from its defaults. Deskit leaves these files alone.",
    )
}

pub(super) fn check(env: &Env) -> Check {
    let dir = below(env.home(), "Library/Preferences");
    match candidates(&dir) {
        Ok(names) => summarise(&dir, names.len(), lint(&dir, &names)),
        Err(reason) => Check::unknown(ID, TITLE, reason),
    }
}

#[cfg(test)]
mod tests {
    use super::super::State;
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|n| (*n).to_string()).collect()
    }

    fn ran(success: bool, stderr: &str) -> Ran {
        Ran {
            success,
            stdout: String::new(),
            stderr: stderr.into(),
        }
    }

    /// The lines are those plutil printed on macOS 26.
    #[test]
    fn only_real_parse_failures_of_files_asked_about_are_counted() {
        let asked = names(&["a.plist", "bad one.plist", "odd: (x).plist", "zero.plist"]);
        let said = "a.plist: OK\n\
                    bad one.plist: (Unexpected character t at line 1)\n\
                    zero.plist: (Cannot parse a NULL or zero-length data)\n\
                    odd: (x).plist: (Unexpected character < at line 3)\n\
                    other.plist: (Unexpected character t at line 1)\n\
                    some line that is not about a file\n\n";
        assert_eq!(
            parse_lint(said, &asked),
            [
                (
                    "bad one.plist".to_string(),
                    "Unexpected character t at line 1".to_string()
                ),
                (
                    "zero.plist".to_string(),
                    "Cannot parse a NULL or zero-length data".to_string()
                ),
                (
                    "odd: (x).plist".to_string(),
                    "Unexpected character < at line 3".to_string()
                ),
            ]
        );
        assert!(parse_lint("", &asked).is_empty());
        assert!(parse_lint("a.plist: OK\n", &asked).is_empty());
    }

    #[test]
    fn a_failure_that_names_no_file_makes_the_check_unknown() {
        let asked = names(&["a.plist"]);
        assert_eq!(read_lint(&ran(true, ""), &asked), Ok(Vec::new()));
        assert_eq!(
            read_lint(&ran(false, "a.plist: (broken)\n"), &asked).map(|f| f.len()),
            Ok(1)
        );
        for strange in ["", "usage: plutil ...\n", "elsewhere.plist: (broken)\n"] {
            assert!(
                read_lint(&ran(false, strange), &asked).is_err(),
                "{strange}"
            );
        }
        let check = summarise(
            Path::new("/p"),
            1,
            Err("plutil did not answer in time".into()),
        );
        assert_eq!(check.state, State::Unknown);
        assert_eq!(
            check.summary,
            "Could not be checked: plutil did not answer in time."
        );
    }

    #[test]
    fn empty_files_lock_files_and_folders_are_not_candidates() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("Preferences");
        assert_eq!(candidates(&dir), Ok(Vec::new()));

        fs::create_dir_all(dir.join("ByHost.plist")).unwrap();
        fs::write(dir.join("com.example.b.plist"), "x").unwrap();
        fs::write(dir.join("com.example.a.plist"), "x").unwrap();
        fs::write(dir.join("com.example.empty.plist"), "").unwrap();
        fs::write(dir.join("com.example.a.plist.lockfile"), "x").unwrap();
        fs::write(dir.join("com.example.a.plist.Xy12Ab"), "x").unwrap();
        fs::write(dir.join("notes.txt"), "x").unwrap();
        fs::write(dir.join("ByHost.plist").join("inner.plist"), "x").unwrap();
        assert_eq!(
            candidates(&dir),
            Ok(names(&["com.example.a.plist", "com.example.b.plist"]))
        );
    }

    /// A file this user may not open is one macOS keeps to itself, not a
    /// damaged one.
    #[cfg(unix)]
    #[test]
    fn a_file_that_may_not_be_opened_is_left_out() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let private = home.path().join("com.example.private.plist");
        fs::write(&private, "x").unwrap();
        fs::write(home.path().join("com.example.open.plist"), "x").unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o000)).unwrap();
        // Whoever runs the tests as root can open anything.
        if fs::File::open(&private).is_ok() {
            return;
        }
        assert_eq!(
            candidates(home.path()),
            Ok(names(&["com.example.open.plist"]))
        );
    }

    #[test]
    fn the_summary_names_the_files_and_says_what_usually_helps() {
        let dir = Path::new("/home/sam/Library/Preferences");
        assert_eq!(
            summarise(dir, 0, Ok(Vec::new())).summary,
            "No settings files to check."
        );
        let fine = summarise(dir, 481, Ok(Vec::new()));
        assert_eq!(fine.state, State::Ok);
        assert_eq!(fine.summary, "481 settings files, all readable.");

        let failed = vec![("com.example.app.plist".to_string(), "broken".to_string())];
        let noted = summarise(dir, 481, Ok(failed));
        assert_eq!(noted.state, State::Note);
        assert_eq!(
            noted.summary,
            "1 settings file cannot be read as a property list: com.example.app.plist."
        );
        assert_eq!(
            noted.items[0].path.as_deref(),
            Some(dir.join("com.example.app.plist").as_path())
        );
        assert_eq!(noted.items[0].detail.as_deref(), Some("broken"));
        assert!(noted.advice.unwrap().contains("moved away"));
    }

    /// The real tool against real files. Only where the tool exists.
    #[cfg(target_os = "macos")]
    #[test]
    fn real_files_are_checked_with_the_systems_tool() {
        let home = tempfile::tempdir().unwrap();
        let env = Env::new(crate::env::real_path(home.path()).unwrap());
        let dir = below(env.home(), "Library/Preferences");
        fs::create_dir_all(&dir).unwrap();
        let good = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\
                    <dict><key>a</key><true/></dict></plist>\n";
        fs::write(dir.join("com.example.good.plist"), good).unwrap();
        fs::write(dir.join("-dash.plist"), good).unwrap();
        fs::write(dir.join("com.example.empty.plist"), "").unwrap();
        let fine = check(&env);
        assert_eq!(fine.state, State::Ok, "{fine:?}");
        assert_eq!(fine.summary, "2 settings files, all readable.");

        fs::write(dir.join("com.example.bad one.plist"), "not a plist {{{").unwrap();
        let noted = check(&env);
        assert_eq!(noted.state, State::Note, "{noted:?}");
        assert_eq!(noted.items.len(), 1);
        assert_eq!(noted.items[0].name, "com.example.bad one.plist");
    }
}
