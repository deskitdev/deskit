//! A short report of things about this machine that are worth knowing.
//!
//! It only looks. Nothing here changes a file or asks for administrator
//! rights, and nothing it finds is ranked as an emergency: a check either
//! has nothing to say, has something to note, or could not be made.
//!
//! Each check is split in two: collecting (reading a folder, running one of
//! the system's own tools) and judging what was collected. The judging is
//! pure, so tests feed it canned text and never depend on the machine they
//! run on.

mod launch;
mod prefs;
mod system;

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::env::below;
use crate::status::{self, Disk};
use crate::{Env, format, fsutil};

/// What a check came to. There is deliberately no level above `Note`: this
/// report informs, and leaves deciding what matters to the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Nothing to say.
    Ok,
    /// Something the person may want to know about.
    Note,
    /// The check could not be made. Says nothing either way.
    Unknown,
}

/// One thing a check points at, such as a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    pub name: String,
    pub path: Option<PathBuf>,
    /// What about it, such as the program a startup item names.
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub id: &'static str,
    pub title: &'static str,
    pub state: State,
    /// One or two plain sentences. For `Unknown`, why it could not be made.
    pub summary: String,
    /// What a note is about. Empty unless `state` is `Note`.
    pub items: Vec<Item>,
    /// What the person can do about a note. Deskit does none of it.
    pub advice: Option<String>,
}

impl Check {
    fn ok(id: &'static str, title: &'static str, summary: impl Into<String>) -> Self {
        Self {
            id,
            title,
            state: State::Ok,
            summary: summary.into(),
            items: Vec::new(),
            advice: None,
        }
    }

    fn note(
        id: &'static str,
        title: &'static str,
        summary: impl Into<String>,
        items: Vec<Item>,
        advice: &str,
    ) -> Self {
        Self {
            id,
            title,
            state: State::Note,
            summary: summary.into(),
            items,
            advice: Some(advice.to_string()),
        }
    }

    fn unknown(id: &'static str, title: &'static str, reason: &str) -> Self {
        Self {
            id,
            title,
            state: State::Unknown,
            summary: format!("Could not be checked: {reason}."),
            items: Vec::new(),
            advice: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub checked_unix: u64,
    pub checks: Vec<Check>,
    /// Set on systems where only some of the checks exist, saying so.
    pub limits: Option<String>,
}

impl Report {
    pub fn notes(&self) -> usize {
        self.count(State::Note)
    }

    pub fn unknown(&self) -> usize {
        self.count(State::Unknown)
    }

    fn count(&self, state: State) -> usize {
        self.checks.iter().filter(|c| c.state == state).count()
    }
}

/// Makes every check this system has. Nothing is modified, and a check that
/// cannot be made is reported as such instead of failing the others.
pub fn run(env: &Env, now: SystemTime) -> Report {
    let macos = cfg!(target_os = "macos");
    let disk = status::disk_for(env.home()).map_err(|_| "the disks could not be listed");
    let mut checks = vec![disk_space(disk, macos)];
    // The rest read places and tools only macOS has, and were observed
    // there. Other systems get no guessed equivalents.
    if macos {
        checks.push(system::disk_health());
        checks.push(launch::check(env));
        checks.push(prefs::check(env));
        checks.push(system::snapshots());
        checks.push(logs(&below(env.home(), "Library/Logs")));
    }
    for check in &checks {
        log::debug!(
            "doctor: {} is {:?}: {}",
            check.id,
            check.state,
            check.summary
        );
    }
    Report {
        checked_unix: now
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs()),
        checks,
        limits: limits(macos),
    }
}

fn limits(macos: bool) -> Option<String> {
    (!macos).then(|| {
        "Only disk space is checked on this system so far. The other checks (startup items, \
         settings files, snapshots, logs, disk health) exist for macOS only."
            .to_string()
    })
}

const DISK_SPACE: (&str, &str) = ("disk_space", "Disk space");
/// Below either of these the disk counts as nearly full.
const LOW_FRACTION: u64 = 10;
const LOW_BYTES: u64 = 10 * format::BASE.pow(3);

fn disk_space(disk: Result<Option<Disk>, &str>, macos: bool) -> Check {
    let (id, title) = DISK_SPACE;
    let disk = match disk {
        Ok(Some(disk)) => disk,
        Ok(None) => return Check::unknown(id, title, "no disk was found for your home folder"),
        Err(reason) => return Check::unknown(id, title, reason),
    };
    let which = if macos {
        "Startup disk"
    } else {
        "The disk holding your home folder"
    };
    let summary = format!(
        "{which} has {} free of {}.",
        format::bytes(disk.available_bytes),
        format::bytes(disk.total_bytes)
    );
    let low =
        disk.available_bytes < disk.total_bytes / LOW_FRACTION || disk.available_bytes < LOW_BYTES;
    if low {
        Check::note(
            id,
            title,
            summary,
            Vec::new(),
            "`dkit analyze` shows what is using the space, and `dkit clean --dry-run` what \
             could be removed.",
        )
    } else {
        Check::ok(id, title, summary)
    }
}

const LOGS: (&str, &str) = ("logs", "Logs");
/// Logs below this are not worth a line of anyone's attention.
const LOGS_WORTH_NOTING: u64 = 500 * format::BASE.pow(2);

fn logs(dir: &Path) -> Check {
    if !dir.is_dir() {
        return Check::ok(LOGS.0, LOGS.1, "No log folder.");
    }
    logs_of(dir, fsutil::measure(dir).bytes)
}

fn logs_of(dir: &Path, bytes: u64) -> Check {
    let (id, title) = LOGS;
    let summary = format!("Your logs hold {}.", format::bytes(bytes));
    if bytes < LOGS_WORTH_NOTING {
        return Check::ok(id, title, summary);
    }
    let item = Item {
        name: "Logs".to_string(),
        path: Some(dir.to_path_buf()),
        detail: None,
    };
    Check::note(
        id,
        title,
        summary,
        vec![item],
        "`dkit clean --dry-run` shows which of them can be removed.",
    )
}

/// `3 files` or `1 file`.
fn counted(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The first few names in a sentence, and how many were left out.
fn listed(items: &[Item]) -> String {
    const SHOWN: usize = 5;
    let mut names: Vec<&str> = items.iter().take(SHOWN).map(|i| i.name.as_str()).collect();
    let more = items.len().saturating_sub(SHOWN);
    let rest = format!("{more} more");
    if more > 0 {
        names.push(&rest);
    }
    match names.as_slice() {
        [] => String::new(),
        [one] => (*one).to_string(),
        [first @ .., last] if more > 0 => format!("{} and {last}", first.join(", ")),
        all => all.join(", "),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const GB: u64 = format::BASE.pow(3);
    const MB: u64 = format::BASE.pow(2);

    fn disk(available: u64, total: u64) -> Result<Option<Disk>, &'static str> {
        Ok(Some(Disk {
            name: "disk".into(),
            mount_point: "/".into(),
            file_system: "apfs".into(),
            total_bytes: total,
            available_bytes: available,
            used_bytes: total - available,
            removable: false,
            io: None,
        }))
    }

    #[test]
    fn a_disk_is_noted_under_a_tenth_or_ten_gigabytes_free() {
        let healthy = disk_space(disk(400 * GB, 926 * GB), true);
        assert_eq!(healthy.state, State::Ok);
        assert_eq!(
            healthy.summary,
            format!(
                "Startup disk has {} free of {}.",
                format::bytes(400 * GB),
                format::bytes(926 * GB)
            )
        );
        assert!(healthy.advice.is_none() && healthy.items.is_empty());

        // Under a tenth of a large disk, though far more than 10 GB.
        let tenth = disk_space(disk(80 * GB, 926 * GB), true);
        assert_eq!(tenth.state, State::Note);
        assert!(tenth.advice.as_deref().unwrap().contains("dkit analyze"));
        // Under 10 GB of a small disk, though more than a tenth of it.
        assert_eq!(disk_space(disk(8 * GB, 32 * GB), true).state, State::Note);
        // Near misses on both limits.
        assert_eq!(disk_space(disk(10 * GB, 100 * GB), true).state, State::Ok);
        assert_eq!(disk_space(disk(93 * GB, 926 * GB), true).state, State::Ok);

        let elsewhere = disk_space(disk(8 * GB, 926 * GB), false);
        assert!(
            elsewhere
                .summary
                .starts_with("The disk holding your home folder has"),
            "{}",
            elsewhere.summary
        );
    }

    #[test]
    fn a_disk_that_cannot_be_found_is_unknown_not_a_failure() {
        for (input, reason) in [
            (Ok(None), "no disk was found for your home folder"),
            (
                Err("the disks could not be listed"),
                "the disks could not be listed",
            ),
        ] {
            let check = disk_space(input, true);
            assert_eq!(check.state, State::Unknown);
            assert_eq!(check.summary, format!("Could not be checked: {reason}."));
        }
    }

    #[test]
    fn logs_are_mentioned_only_when_large() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("Library").join("Logs");
        assert_eq!(logs(&dir).summary, "No log folder.");
        assert_eq!(logs(&dir).state, State::Ok);

        fs::create_dir_all(dir.join("app")).unwrap();
        fs::write(dir.join("app").join("a.log"), vec![1u8; 20_000]).unwrap();
        let small = logs(&dir);
        assert_eq!(small.state, State::Ok);
        assert!(small.summary.starts_with("Your logs hold "), "{small:?}");
        assert!(small.items.is_empty());

        let below = logs_of(&dir, 499 * MB);
        assert_eq!(below.state, State::Ok);
        let large = logs_of(&dir, 1_200 * MB);
        assert_eq!(large.state, State::Note);
        assert_eq!(
            large.summary,
            format!("Your logs hold {}.", format::bytes(1_200 * MB))
        );
        assert_eq!(large.items[0].path.as_deref(), Some(dir.as_path()));
        assert!(large.advice.unwrap().contains("dkit clean --dry-run"));
    }

    #[test]
    fn other_systems_are_told_that_fewer_checks_exist() {
        assert_eq!(limits(true), None);
        assert!(limits(false).unwrap().contains("macOS only"));
    }

    #[test]
    fn the_report_holds_this_systems_checks_and_serializes() {
        let home = tempfile::tempdir().unwrap();
        let env = Env::new(crate::env::real_path(home.path()).unwrap());
        let now = UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        let report = run(&env, now);
        assert_eq!(report.checked_unix, 1_800_000_000);
        let ids: Vec<&str> = report.checks.iter().map(|c| c.id).collect();
        assert_eq!(ids[0], "disk_space");
        assert_eq!(ids.len(), if cfg!(target_os = "macos") { 6 } else { 1 });
        assert_eq!(report.limits.is_none(), cfg!(target_os = "macos"));
        // The home folder is empty, so what reads it has nothing to note.
        for id in ["startup_items", "settings_files", "logs"] {
            if let Some(check) = report.checks.iter().find(|c| c.id == id) {
                assert_eq!(check.state, State::Ok, "{check:?}");
            }
        }

        let json = serde_json::to_value(&report).unwrap();
        assert!(json["checks"][0]["summary"].is_string());
        let states = ["ok", "note", "unknown"];
        for check in json["checks"].as_array().unwrap() {
            assert!(states.contains(&check["state"].as_str().unwrap()));
            assert!(check["items"].is_array());
        }
        assert_eq!(report.notes() + report.unknown(), {
            let quiet = report.checks.iter().filter(|c| c.state == State::Ok);
            report.checks.len() - quiet.count()
        });
    }

    #[test]
    fn names_are_listed_up_to_a_few() {
        let items = |n: usize| -> Vec<Item> {
            (1..=n)
                .map(|i| Item {
                    name: format!("n{i}"),
                    path: None,
                    detail: None,
                })
                .collect()
        };
        assert_eq!(listed(&items(1)), "n1");
        assert_eq!(listed(&items(3)), "n1, n2, n3");
        assert_eq!(listed(&items(8)), "n1, n2, n3, n4, n5 and 3 more");
        assert_eq!(counted(1, "file", "files"), "1 file");
        assert_eq!(counted(2, "file", "files"), "2 files");
    }
}
