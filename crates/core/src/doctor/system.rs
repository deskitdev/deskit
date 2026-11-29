//! What two of macOS's own tools say: local snapshots and disk health.
//!
//! Both answer without administrator rights. Each tool's text is read by a
//! function of its own, tested on text the tool printed.

use super::{Check, counted};
use crate::program::{self, Ran};

const TMUTIL: &str = "/usr/bin/tmutil";
const DISKUTIL: &str = "/usr/sbin/diskutil";

const SNAPSHOTS: (&str, &str) = ("local_snapshots", "Time Machine snapshots");
const HEALTH: (&str, &str) = ("disk_health", "Disk health");

/// Snapshots with other names on the same list belong to system updates.
/// They come and go with those and are not the person's backups.
const TIME_MACHINE: &str = "com.apple.TimeMachine.";

pub(super) fn snapshots() -> Check {
    let ran = program::run(TMUTIL, &["listlocalsnapshots", "/"], None, program::LIMIT);
    snapshots_from(ran)
}

/// How many Time Machine snapshots `tmutil listlocalsnapshots` listed, and
/// the day of the oldest, which is part of each one's name.
fn parse_snapshots(said: &str) -> (usize, Option<String>) {
    let ours = said
        .lines()
        .filter_map(|line| line.trim().strip_prefix(TIME_MACHINE));
    let (mut count, mut oldest) = (0, None::<String>);
    for rest in ours {
        count += 1;
        // `2026-11-20-101500.local`: the day sorts as text.
        let day = rest.get(..10).filter(|day| {
            day.bytes().enumerate().all(|(at, byte)| match at {
                4 | 7 => byte == b'-',
                _ => byte.is_ascii_digit(),
            })
        });
        if let Some(day) = day
            && oldest.as_deref().is_none_or(|known| day < known)
        {
            oldest = Some(day.to_string());
        }
    }
    (count, oldest)
}

fn snapshots_from(ran: Result<Ran, String>) -> Check {
    let (id, title) = SNAPSHOTS;
    let ran = match ran {
        Ok(ran) if ran.success => ran,
        Ok(_) => return Check::unknown(id, title, "tmutil reported a failure"),
        Err(reason) => return Check::unknown(id, title, &reason),
    };
    let (count, oldest) = parse_snapshots(&ran.stdout);
    if count == 0 {
        return Check::ok(id, title, "No Time Machine snapshots on this disk.");
    }
    // Having snapshots is how Time Machine normally works, and macOS clears
    // them when it needs the room. Calling that out on every run would be
    // nagging, so the count is stated without asking for attention.
    let kept = counted(count, "Time Machine snapshot", "Time Machine snapshots");
    let summary = match oldest {
        Some(day) if count == 1 => format!("{kept} on this disk, from {day}."),
        Some(day) => format!("{kept} on this disk, oldest from {day}."),
        None => format!("{kept} on this disk."),
    };
    Check::ok(id, title, summary)
}

pub(super) fn disk_health() -> Check {
    health_from(program::run(DISKUTIL, &["info", "/"], None, program::LIMIT))
}

/// The value of the `SMART Status` line of `diskutil info`.
fn parse_smart(said: &str) -> Option<&str> {
    said.lines()
        .find_map(|line| line.trim().strip_prefix("SMART Status:"))
        .map(str::trim)
        .filter(|status| !status.is_empty())
}

fn health_from(ran: Result<Ran, String>) -> Check {
    let (id, title) = HEALTH;
    let ran = match ran {
        Ok(ran) if ran.success => ran,
        Ok(_) => return Check::unknown(id, title, "diskutil reported a failure"),
        Err(reason) => return Check::unknown(id, title, &reason),
    };
    match parse_smart(&ran.stdout) {
        None => Check::unknown(id, title, "diskutil gave no SMART status"),
        Some("Verified") => Check::ok(id, title, "The startup disk reports itself as healthy."),
        // External and virtual disks commonly have nothing to report.
        Some("Not Supported") => {
            Check::ok(id, title, "The startup disk does not report its health.")
        }
        Some(status) => Check::note(
            id,
            title,
            format!("The startup disk reports its SMART status as \"{status}\"."),
            Vec::new(),
            "Anything other than \"Verified\" is a reason to make sure your backup is up to \
             date.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::super::State;
    use super::*;

    fn said(stdout: &str) -> Result<Ran, String> {
        Ok(Ran {
            success: true,
            stdout: stdout.into(),
            stderr: String::new(),
        })
    }

    fn failed() -> Result<Ran, String> {
        Ok(Ran {
            success: false,
            stdout: String::new(),
            stderr: "something went wrong\n".into(),
        })
    }

    /// As printed on macOS 26 with three snapshots left by system updates.
    const UPDATES_ONLY: &str = "Snapshots for volume group containing disk /:\n\
        com.apple.os.update-60587424F5399FC05D957DF05B4D2F65543462495C77AEF520F790FBB57CB212\n\
        com.apple.os.update-751864A221021F72A9C85028734E3C5EF4A5C9A6F6C0FF55976F5C51145BA02B\n\
        com.apple.os.update-MSUPrepareUpdate\n";

    #[test]
    fn snapshots_left_by_system_updates_are_not_counted() {
        assert_eq!(parse_snapshots(UPDATES_ONLY), (0, None));
        assert_eq!(parse_snapshots(""), (0, None));
        let check = snapshots_from(said(UPDATES_ONLY));
        assert_eq!(check.state, State::Ok);
        assert_eq!(check.summary, "No Time Machine snapshots on this disk.");
    }

    #[test]
    fn time_machine_snapshots_are_counted_with_the_oldest_day() {
        let text = format!(
            "{UPDATES_ONLY}com.apple.TimeMachine.2026-11-28-091500.local\n\
             com.apple.TimeMachine.2026-11-20-101500.local\n\
             com.apple.TimeMachine.2026-11-29-081500.local\n"
        );
        assert_eq!(parse_snapshots(&text), (3, Some("2026-11-20".into())));
        let check = snapshots_from(said(&text));
        // Counted, but not something that asks for attention.
        assert_eq!(check.state, State::Ok);
        assert_eq!(
            check.summary,
            "3 Time Machine snapshots on this disk, oldest from 2026-11-20."
        );
        assert!(check.advice.is_none() && check.items.is_empty());

        let one = snapshots_from(said("com.apple.TimeMachine.2026-11-20-101500.local\n"));
        assert_eq!(
            one.summary,
            "1 Time Machine snapshot on this disk, from 2026-11-20."
        );
        // A name without a day in it is still a snapshot.
        for odd in ["soon", "2026-11-2x-101500", "20261120-101500.local", ""] {
            let text = format!("com.apple.TimeMachine.{odd}\n");
            assert_eq!(parse_snapshots(&text), (1, None), "{odd}");
        }
        assert_eq!(
            snapshots_from(said("com.apple.TimeMachine.soon\n")).summary,
            "1 Time Machine snapshot on this disk."
        );
    }

    #[test]
    fn a_tool_that_fails_or_is_missing_makes_its_check_unknown() {
        for check in [snapshots_from(failed()), health_from(failed())] {
            assert_eq!(check.state, State::Unknown);
            assert!(check.summary.ends_with("reported a failure."), "{check:?}");
        }
        let gone = || Err("tmutil could not be started".to_string());
        assert_eq!(
            snapshots_from(gone()).summary,
            "Could not be checked: tmutil could not be started."
        );
        assert_eq!(health_from(gone()).state, State::Unknown);
        let silent = health_from(said("   Device Node:   /dev/disk3s1s1\n"));
        assert_eq!(silent.state, State::Unknown);
        assert_eq!(
            silent.summary,
            "Could not be checked: diskutil gave no SMART status."
        );
    }

    #[test]
    fn disk_health_speaks_only_when_it_is_neither_verified_nor_unsupported() {
        let info = |status: &str| {
            format!(
                "   Device Identifier:         disk3s1s1\n   Device Node:               \
                 /dev/disk3s1s1\n   SMART Status:              {status}\n   Solid State:      \
                          Yes\n"
            )
        };
        assert_eq!(parse_smart(&info("Verified")), Some("Verified"));
        assert_eq!(parse_smart("SMART Status:\n"), None);
        assert_eq!(health_from(said(&info("Verified"))).state, State::Ok);
        assert_eq!(health_from(said(&info("Not Supported"))).state, State::Ok);
        let failing = health_from(said(&info("Failing")));
        assert_eq!(failing.state, State::Note);
        assert_eq!(
            failing.summary,
            "The startup disk reports its SMART status as \"Failing\"."
        );
        assert!(failing.advice.unwrap().contains("backup"));
    }
}
