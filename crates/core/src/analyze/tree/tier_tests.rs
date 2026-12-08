//! When `dkit analyze` answers from what it saved: the whole report within
//! ten minutes, a quick rescan from the folder tree within a day of the last
//! full count, a full scan otherwise and whenever asked to count afresh.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::quick_tests::{HOUR, crowded, fixture, grow, hours, rewrite, seen, unlisted};
use super::scan_tests::{ANY, Home};
use super::*;
use crate::analyze::saved::scan_or_saved_with;
use crate::analyze::{Options, Rescan, Scanned, forget_saved, scan};

const MINUTE: Duration = Duration::from_secs(60);

fn unix(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn ask(home: &Home, root: &Path, fresh: bool, now: SystemTime) -> Scanned {
    scan_or_saved_with(&home.env(), root, &Options::default(), fresh, now, &ANY).unwrap()
}

/// A full scan's answer: no saved report, no rescan, the same as `scan`.
fn full(scanned: &Scanned, root: &Path, now: SystemTime) {
    assert!(!scanned.from_saved);
    assert_eq!(scanned.rescan, None);
    assert_eq!(scanned.scanned_unix, unix(now));
    assert_eq!(
        seen(&scanned.report),
        seen(&scan(root, &Options::default()).unwrap())
    );
}

/// A quick rescan's answer, from the full count made at `counted`.
fn quick(scanned: &Scanned, root: &Path, now: SystemTime, counted: SystemTime) -> Rescan {
    assert!(!scanned.from_saved);
    let rescan = scanned.rescan.expect("a quick rescan");
    assert_eq!(rescan.full_scan_unix, unix(counted));
    assert_eq!(scanned.scanned_unix, unix(now));
    assert_eq!(
        rescan.folders_reused + rescan.folders_read,
        scanned.report.dir_count + 1
    );
    assert_eq!(
        seen(&scanned.report),
        seen(&scan(root, &Options::default()).unwrap())
    );
    rescan
}

#[test]
fn past_ten_minutes_a_repeat_ask_reads_only_what_changed_and_says_so() {
    let home = Home::new();
    let work = fixture(&home);
    let t0 = hours(1);
    full(&ask(&home, &work, false, t0), &work, t0);

    home.file("work/a/b/c/new.bin", 45_000);
    let later = t0 + 11 * MINUTE;
    let scanned = ask(&home, &work, false, later);
    let rescan = quick(&scanned, &work, later, t0);
    assert_eq!(rescan.folders_read, 2, "the root and the folder changed");

    // Within ten minutes of that, the whole report saved answers, and still
    // says it came from a quick rescan.
    let again = ask(&home, &work, false, later + MINUTE);
    assert!(again.from_saved);
    assert_eq!(again.scanned_unix, unix(later));
    assert_eq!(again.rescan, Some(rescan));
    assert_eq!(seen(&again.report), seen(&scanned.report));
}

#[test]
fn fresh_counts_everything_and_the_window_starts_again_from_it() {
    let home = Home::new();
    let work = fixture(&home);
    let t0 = hours(1);
    ask(&home, &work, false, t0);
    let t1 = t0 + 11 * MINUTE;
    full(&ask(&home, &work, true, t1), &work, t1);
    let t2 = t1 + 11 * MINUTE;
    quick(&ask(&home, &work, false, t2), &work, t2, t1);
}

#[test]
fn the_window_counts_from_the_last_full_count_through_a_chain_of_quick_rescans() {
    let home = Home::new();
    let work = fixture(&home);
    let t0 = hours(1);
    full(&ask(&home, &work, false, t0), &work, t0);
    for (step, after) in [11 * MINUTE, 12 * HOUR, 24 * HOUR - 11 * MINUTE]
        .into_iter()
        .enumerate()
    {
        home.file(&format!("work/a/step{step}.bin"), 1_000 * (step + 1));
        let now = t0 + after;
        quick(&ask(&home, &work, false, now), &work, now, t0);
    }
    // A day after the full count, a full count again, whatever came between.
    let t1 = t0 + 24 * HOUR;
    full(&ask(&home, &work, false, t1), &work, t1);
    let t2 = t1 + 11 * MINUTE;
    quick(&ask(&home, &work, false, t2), &work, t2, t1);
}

#[test]
fn a_tree_of_another_folder_or_disk_or_from_later_than_now_is_not_used() {
    let home = Home::new();
    let work = fixture(&home);
    let t0 = hours(1);
    ask(&home, &work, false, t0);

    // Another folder, even one inside it.
    let inner = work.join("a");
    let now = t0 + 11 * MINUTE;
    full(&ask(&home, &inner, false, now), &inner, now);
    // Both trees are kept: each folder gets its own quick rescan.
    let now = t0 + 22 * MINUTE;
    quick(&ask(&home, &work, false, now), &work, now, t0);
    quick(
        &ask(&home, &inner, false, now),
        &inner,
        now,
        t0 + 11 * MINUTE,
    );

    // A tree said to be of another disk.
    let tree = home.tree(&work).unwrap();
    let slot = tree_slots(&home.data())
        .into_iter()
        .find(|slot| super::file::head(slot, &home.data()).is_some_and(|t| t.root == work))
        .unwrap();
    let elsewhere = rewrite(&tree, |_, _| {}, |trailer| trailer.dev ^= 1);
    drop(tree);
    fs::write(&slot, elsewhere).unwrap();
    assert!(home.tree(&work).is_some(), "a sound tree, of another disk");
    let now = t0 + 33 * MINUTE;
    full(&ask(&home, &work, false, now), &work, now);

    // A tree made later than now: the clock was set back.
    let home = Home::new();
    let work = fixture(&home);
    let t0 = hours(3);
    ask(&home, &work, false, t0);
    let now = hours(1);
    full(&ask(&home, &work, false, now), &work, now);
}

#[test]
fn after_files_are_moved_the_next_ask_is_a_full_count() {
    let home = Home::new();
    let work = fixture(&home);
    let t0 = hours(1);
    ask(&home, &work, false, t0);
    forget_saved(&home.env());
    assert!(home.tree(&work).is_none());
    let now = t0 + 11 * MINUTE;
    full(&ask(&home, &work, false, now), &work, now);
}

#[test]
fn a_quick_rescan_that_cannot_answer_exactly_is_a_full_count_that_saves_a_fresh_tree() {
    let home = Home::new();
    let work = crowded(&home, |_| {});
    let t0 = hours(1);
    ask(&home, &work, false, t0);
    let single = unlisted(&home.tree(&work).unwrap(), &work);
    fs::hard_link(&single, work.join("big/linked")).unwrap();
    let now = t0 + 11 * MINUTE;
    let counted = ask(&home, &work, false, now);
    assert!(!counted.from_saved);
    assert_eq!(counted.rescan, None);
    assert_eq!(counted.scanned_unix, unix(now));
    // The file is now in two top folders, and a scan counts it in whichever
    // it reads first: the totals are compared, not the two folders' shares.
    let again = scan(&work, &Options::default()).unwrap();
    let totals = |report: &crate::analyze::Report| {
        (
            report.total_bytes,
            report.file_count,
            report.dir_count,
            report.unreadable,
        )
    };
    assert_eq!(totals(&counted.report), totals(&again));
    assert_eq!(
        home.tree(&work).unwrap().trailer().full_scan_unix,
        unix(now)
    );
}

#[test]
fn a_file_grown_in_place_in_a_quiet_folder_is_missed_until_fresh_or_a_day_on() {
    let home = Home::new();
    let work = crowded(&home, |_| {});
    let t0 = hours(1);
    let first = ask(&home, &work, false, t0);
    let quiet = unlisted(&home.tree(&work).unwrap(), &work);
    grow(&quiet, 500_000);

    let now = t0 + 11 * MINUTE;
    let missed = ask(&home, &work, false, now);
    assert!(missed.rescan.is_some());
    assert_eq!(missed.report.total_bytes, first.report.total_bytes);

    let now = t0 + 22 * MINUTE;
    let fresh = ask(&home, &work, true, now);
    full(&fresh, &work, now);
    assert!(fresh.report.total_bytes > first.report.total_bytes);

    // The same, missed again, then seen a day after the last full count.
    let home = Home::new();
    let work = crowded(&home, |_| {});
    ask(&home, &work, false, t0);
    let quiet = unlisted(&home.tree(&work).unwrap(), &work);
    grow(&quiet, 500_000);
    assert!(ask(&home, &work, false, t0 + 12 * HOUR).rescan.is_some());
    let now = t0 + 24 * HOUR;
    full(&ask(&home, &work, false, now), &work, now);
}

#[test]
fn the_json_carries_rescan_only_for_a_quick_rescan() {
    let home = Home::new();
    let work = fixture(&home);
    let t0 = hours(1);
    let first = serde_json::to_value(ask(&home, &work, false, t0)).unwrap();
    assert!(first.get("rescan").is_none());
    assert_eq!(first["from_saved"], false);

    let now = t0 + 11 * MINUTE;
    let second = serde_json::to_value(ask(&home, &work, false, now)).unwrap();
    let rescan = &second["rescan"];
    assert_eq!(rescan["full_scan_unix"], unix(t0));
    assert_eq!(rescan["folders_read"], 1);
    assert!(rescan["folders_reused"].as_u64().unwrap() > 10);
    assert_eq!(rescan.as_object().unwrap().len(), 3);
    assert_eq!(second["from_saved"], false);
    assert_eq!(second["scanned_unix"], unix(now));
}
