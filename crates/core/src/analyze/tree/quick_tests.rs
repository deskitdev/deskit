//! A quick rescan against a full scan of the same folder: after each kind of
//! change, its report is a fresh `scan`'s and the tree it writes is the one a
//! full scan writes; where it cannot be exact it gives no answer, and the
//! full scan is made. Made-up folders under a temporary home by its real
//! path. Every file and folder is given a time a day old before the base
//! scan, so what changes is told by its times whatever the clock's granule;
//! `now` is the real time an hour on for the base and two hours on for the
//! rescan, so every folder the base read is settled.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::file::Source;
use super::format::{RecordOut, Trailer, header, path_of, put_big, put_record, put_trailer, seal};
use super::quick::Quickly;
use super::scan_tests::{ANY, Home};
use super::*;
use crate::analyze::{Options, Progress, Report, real_root, scan};
use crate::fsutil::{Fnv, stamp_of};

pub(super) const HOUR: Duration = Duration::from_secs(3600);

/// The real time `hours` on.
pub(super) fn hours(hours: u64) -> SystemTime {
    SystemTime::now() + HOUR * hours as u32
}

/// A day ago.
pub(super) fn day_ago() -> SystemTime {
    SystemTime::now() - 24 * HOUR
}

/// What every file and folder is given before a base scan: far enough back
/// that a change made now is in another second, and close enough that a
/// link made just before, whose time `std` cannot set, is not later than
/// its folder by more than the margin.
pub(super) fn aged() -> SystemTime {
    SystemTime::now() - Duration::from_millis(1500)
}

pub(super) fn set_time(path: &Path, at: SystemTime) {
    if let Ok(file) = File::open(path) {
        let _ = file.set_modified(at);
    }
}

/// Gives every file and folder under `root`, `root` too, the time `at`,
/// deepest first, never through a link.
pub(super) fn age(root: &Path, at: SystemTime) {
    let Ok(meta) = root.symlink_metadata() else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    if meta.is_dir()
        && let Ok(entries) = fs::read_dir(root)
    {
        for entry in entries.flatten() {
            age(&entry.path(), at);
        }
    }
    set_time(root, at);
}

/// A folder with a bit of everything: nested folders, an empty one, links
/// to a folder and to a file, and a file hard-linked into two folders of
/// one top-level folder. Sizes differ, so the largest have one order.
pub(super) fn fixture(home: &Home) -> PathBuf {
    home.file("work/a/one.bin", 10_000);
    home.file("work/a/b/two.bin", 50_000);
    home.file("work/a/b/c/three.bin", 70_000);
    home.file("work/a/b/c/d/four.bin", 90_000);
    home.file("work/big/huge.bin", 300_000);
    home.file("work/big/mid.bin", 120_000);
    let orig = home.file("work/links/x/orig.bin", 30_000);
    home.dir("work/links/y");
    fs::hard_link(&orig, home.path.join("work/links/y/same.bin")).unwrap();
    home.file("work/links/z/single.bin", 20_000);
    home.file("work/loose.txt", 10);
    home.file("work/deep/1/2/3/4/5/f.bin", 140_000);
    home.dir("work/empty");
    home.dir("work/spare/inner");
    home.file("work/spare/s.bin", 160_000);
    symlink(home.path.join("work/a"), home.path.join("work/to-a")).unwrap();
    symlink(
        home.path.join("work/big/mid.bin"),
        home.path.join("work/a/b/to-mid"),
    )
    .unwrap();
    let work = home.path.join("work");
    age(&work, aged());
    work
}

/// A full scan of `root` by `dkit analyze`'s own path, saving its tree.
pub(super) fn base(home: &Home, root: &Path, top: usize, now: SystemTime) -> Report {
    home.try_save(root, top, now, ANY)
}

/// A quick rescan of `root` from the tree saved in `home`.
pub(super) fn quick(
    home: &Home,
    root: &Path,
    top: usize,
    now: SystemTime,
    threads: usize,
) -> Option<Quickly> {
    let tree = home.tree(root).expect("a tree to rescan from");
    quick_from(home, root, top, now, threads, &tree)
}

pub(super) fn quick_from(
    home: &Home,
    root: &Path,
    top: usize,
    now: SystemTime,
    threads: usize,
    tree: &Tree,
) -> Option<Quickly> {
    let root = real_root(root).unwrap();
    rescan(
        &home.env(),
        &root,
        &Options { top_files: top },
        now,
        &ANY,
        &Progress::default(),
        tree,
        threads,
        Duration::ZERO,
    )
    .unwrap()
}

/// The tree a full scan made at `now` would write, kept in a home of its
/// own so the one being tested is left alone.
pub(super) fn full_tree(root: &Path, top: usize, now: SystemTime) -> Tree {
    let other = Home::new();
    other.try_save(root, top, now, ANY);
    other.tree(root).expect("a full scan's tree")
}

/// A report as compared: totals, counts, entries, and the largest files,
/// a hard-linked one by its file id, since which of its names a scan
/// lists is whichever it met first.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Seen {
    figures: (u64, u64, u64, u64),
    entries: Vec<(String, u64, bool, u64)>,
    largest: Vec<(u64, String)>,
}

pub(super) fn seen(report: &Report) -> Seen {
    seen_but(report, &BTreeSet::new())
}

/// [`seen`], without the entries named in `apart`: those a hard-linked file
/// is in more than one of, which a scan puts in either.
fn seen_but(report: &Report, apart: &BTreeSet<String>) -> Seen {
    let mut largest: Vec<(u64, String)> = report
        .largest_files
        .iter()
        .map(|file| {
            let key = match file.path.symlink_metadata() {
                Ok(meta) if meta.nlink() > 1 => format!("#{}", meta.ino()),
                _ => file.path.display().to_string(),
            };
            (file.bytes, key)
        })
        .collect();
    largest.sort();
    Seen {
        figures: (
            report.total_bytes,
            report.file_count,
            report.dir_count,
            report.unreadable,
        ),
        entries: report
            .entries
            .iter()
            .filter(|entry| !apart.contains(&entry.name))
            .map(|entry| {
                (
                    entry.name.clone(),
                    entry.bytes,
                    entry.is_dir,
                    entry.file_count,
                )
            })
            .collect(),
        largest,
    }
}

/// One folder of a tree as compared, by its path.
type FolderView = (u64, u8, u32, u64, u32, Vec<(u64, u64)>, Vec<Vec<u8>>);

/// A tree as compared: every folder by path, the trailer but for when it
/// was made, and the largest files above the floor by path. Of files the
/// size of the floor, which are listed depends on the folders' ids, which
/// two trees give in different orders.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct View {
    folders: BTreeMap<PathBuf, FolderView>,
    trailer: (PathBuf, u64, Totals, u32, u32, Option<u64>),
    largest: Vec<(u64, PathBuf, Option<i64>, Option<u64>)>,
}

pub(super) fn view(tree: &Tree) -> View {
    let mut folders = BTreeMap::new();
    for id in 0..tree.len() as u32 {
        let saved = tree.folder(id);
        let children = tree
            .children(id)
            .iter()
            .map(|child| tree.name(*child).to_vec())
            .collect();
        folders.insert(
            tree.path(id).unwrap(),
            (
                saved.stamp,
                saved.flags,
                saved.files,
                saved.bytes_single,
                saved.unreadable,
                tree.links(id).unwrap(),
                children,
            ),
        );
    }
    let t = tree.trailer();
    let mut largest: Vec<_> = tree
        .largest()
        .iter()
        .filter(|big| t.floor.is_none_or(|floor| big.bytes > floor))
        .map(|big| {
            let path = tree
                .path(big.folder)
                .unwrap()
                .join(path_of(&big.name).unwrap());
            (big.bytes, path, big.modified_ns, big.ino)
        })
        .collect();
    largest.sort();
    View {
        folders,
        trailer: (t.root.clone(), t.dev, t.totals, t.records, t.kept, t.floor),
        largest,
    }
}

/// A quick rescan of `root` that must answer, checked against a fresh scan
/// and against the tree a full scan writes. Gives (reused, read).
pub(super) fn exact(
    home: &Home,
    root: &Path,
    top: usize,
    now: SystemTime,
    threads: usize,
    what: &str,
) -> (u64, u64) {
    let full_scan_unix = home.tree(root).unwrap().trailer().full_scan_unix;
    let quickly = quick(home, root, top, now, threads)
        .unwrap_or_else(|| panic!("{what}: the quick rescan gave no answer"));
    let fresh = scan(root, &Options { top_files: top }).unwrap();
    assert_eq!(seen(&quickly.report), seen(&fresh), "{what}");
    assert_eq!(
        quickly.reused + quickly.read,
        fresh.dir_count + 1,
        "{what}: every folder taken or read"
    );
    let written = home.tree(root).expect("the quick rescan's tree");
    assert_eq!(view(&written), view(&full_tree(root, top, now)), "{what}");
    assert_eq!(
        written.trailer().full_scan_unix,
        full_scan_unix,
        "{what}: the last full count stays the base's"
    );
    (quickly.reused, quickly.read)
}

/// Makes a base of the fixture, applies `change`, and checks the quick
/// rescan. Gives (reused, read).
fn after(what: &str, change: impl FnOnce(&Home, &Path)) -> (u64, u64) {
    let home = Home::new();
    let work = fixture(&home);
    base(&home, &work, 10, hours(1));
    change(&home, &work);
    exact(&home, &work, 10, hours(2), 4, what)
}

#[test]
fn with_nothing_changed_only_the_root_is_read() {
    let home = Home::new();
    let work = fixture(&home);
    let report = base(&home, &work, 10, hours(1));
    let (reused, read) = exact(&home, &work, 10, hours(2), 4, "nothing changed");
    assert_eq!((reused, read), (report.dir_count, 1));
    // And again from the tree the rescan wrote.
    let (reused, read) = exact(&home, &work, 10, hours(3), 1, "again");
    assert_eq!((reused, read), (report.dir_count, 1));
}

#[test]
fn files_added_removed_renamed_or_moved_are_counted_as_a_full_scan_counts_them() {
    after("a file added", |home, _| {
        home.file("work/a/b/c/new.bin", 45_000);
    });
    after("a file removed", |home, _| {
        fs::remove_file(home.path.join("work/a/b/two.bin")).unwrap();
    });
    after("a file renamed", |home, _| {
        fs::rename(
            home.path.join("work/a/b/c/three.bin"),
            home.path.join("work/a/b/c/renamed.bin"),
        )
        .unwrap();
    });
    let (_, read) = after("a file moved between folders", |home, _| {
        fs::rename(
            home.path.join("work/deep/1/2/3/4/5/f.bin"),
            home.path.join("work/spare/inner/f.bin"),
        )
        .unwrap();
    });
    // The root, and the two folders whose entries changed.
    assert_eq!(read, 3);
}

#[test]
fn folders_added_removed_renamed_or_changed_deep_down_are_counted_as_a_full_scan_counts_them() {
    after("a folder added", |home, _| {
        home.file("work/a/b/fresh/inside/x.bin", 33_000);
    });
    after("a folder removed", |home, _| {
        fs::remove_dir_all(home.path.join("work/a/b/c")).unwrap();
    });
    after("a folder renamed", |home, _| {
        fs::rename(home.path.join("work/a/b"), home.path.join("work/a/bee")).unwrap();
    });
    after("a folder at the top renamed", |home, _| {
        fs::rename(home.path.join("work/big"), home.path.join("work/large")).unwrap();
    });
    after("changes at several depths", |home, _| {
        home.file("work/a/n1.bin", 1_000);
        home.file("work/a/b/c/d/n4.bin", 4_000);
        fs::remove_file(home.path.join("work/deep/1/2/3/4/5/f.bin")).unwrap();
        fs::rename(
            home.path.join("work/spare/inner"),
            home.path.join("work/a/b/c/moved"),
        )
        .unwrap();
    });
    // Only the deepest folder changed: those above it are taken from the
    // tree, and it is still found and read.
    let (reused, read) = after("a changed folder under unchanged ones", |home, _| {
        home.file("work/deep/1/2/3/4/5/g.bin", 5_000);
    });
    assert_eq!(read, 2, "the root and the deepest folder");
    assert!(reused > 10);
}

#[test]
fn a_link_replaced_by_a_folder_and_a_folder_by_a_link_are_counted_as_a_full_scan_counts_them() {
    after("a link replaced by a folder", |home, work| {
        fs::remove_file(work.join("a/b/to-mid")).unwrap();
        home.file("work/a/b/to-mid/now-a-folder.bin", 8_000);
    });
    after("a folder replaced by a link", |home, work| {
        fs::remove_dir_all(work.join("a/b/c")).unwrap();
        symlink(home.path.join("work/big"), work.join("a/b/c")).unwrap();
    });
}

#[test]
fn a_folder_that_cannot_be_read_and_then_can_is_counted_as_a_full_scan_counts_it() {
    let home = Home::new();
    let work = fixture(&home);
    let shut = work.join("a/b/c");
    base(&home, &work, 10, hours(1));
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
    let refused = fs::read_dir(&shut).is_err();
    let checked = std::panic::catch_unwind(|| {
        exact(&home, &work, 10, hours(2), 4, "shut");
    });
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o755)).unwrap();
    checked.unwrap();
    if refused {
        let tree = home.tree(&work).unwrap();
        assert_eq!(tree.trailer().totals.unreadable, 1);
    }
    exact(&home, &work, 10, hours(3), 4, "open again");
    assert_eq!(home.tree(&work).unwrap().trailer().totals.unreadable, 0);
}

#[test]
fn a_folder_swapped_for_another_of_the_same_name_and_time_is_read() {
    let (_, read) = after("swapped", |home, work| {
        let c = work.join("a/b/c");
        let parent = work.join("a/b");
        let (was, parent_was) = (
            c.metadata().unwrap().modified().unwrap(),
            parent.metadata().unwrap().modified().unwrap(),
        );
        fs::rename(&c, home.path.join("away")).unwrap();
        home.file("work/a/b/c/other.bin", 66_000);
        home.dir("work/a/b/c/d");
        set_time(&c.join("other.bin"), was);
        set_time(&c.join("d"), was);
        set_time(&c, was);
        set_time(&parent, parent_was);
    });
    // The root, the parent (its changed time moved), the new folder (another
    // file id) and its own subfolder, which is not the saved one.
    assert_eq!(read, 4);
}

#[test]
fn hard_linked_files_count_once_whether_their_folders_are_read_or_not() {
    // Both folders taken from the tree.
    let (_, read) = after("both reused", |home, _| {
        home.file("work/a/elsewhere.bin", 1_000);
    });
    assert_eq!(read, 2);
    // One taken, one read: the file is met in both and counted once.
    let (_, read) = after("one reused, one read", |home, _| {
        home.file("work/links/y/beside.bin", 2_000);
    });
    assert_eq!(read, 2);
    // One link removed: the other is now a file of its own.
    after("a link removed", |_, work| {
        fs::remove_file(work.join("links/y/same.bin")).unwrap();
    });
    // A third link, in a folder that is read, to a file already linked.
    after("one more link", |_, work| {
        fs::hard_link(
            work.join("links/x/orig.bin"),
            work.join("links/z/third.bin"),
        )
        .unwrap();
    });
}

/// More small files than the largest kept, so most are not listed, and 20
/// larger ones that are; with `extra` made too, before everything is aged.
pub(super) fn crowded(home: &Home, extra: impl FnOnce(&Home)) -> PathBuf {
    for i in 0..(LARGEST + 100) {
        home.file(&format!("work/many/{}/f{i}", i % 7), 1);
    }
    for i in 0..20 {
        home.file(&format!("work/big/{i}.bin"), 50_000 + i * 4096);
    }
    extra(home);
    let work = home.path.join("work");
    age(&work, aged());
    work
}

/// A file in `work/many` that the tree does not list among its largest.
pub(super) fn unlisted(tree: &Tree, work: &Path) -> PathBuf {
    let listed: BTreeSet<PathBuf> = tree
        .largest()
        .iter()
        .map(|big| {
            tree.path(big.folder)
                .unwrap()
                .join(path_of(&big.name).unwrap())
        })
        .collect();
    let (_, files) = listing(&work.join("many"));
    files
        .into_iter()
        .find(|file| !listed.contains(file))
        .expect("an unlisted file")
}

pub(super) fn grow(path: &Path, by: usize) {
    let mut file = OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(&vec![1u8; by]).unwrap();
}

#[test]
fn a_new_link_to_a_file_of_a_folder_not_read_again_means_a_full_scan() {
    let home = Home::new();
    let work = crowded(&home, |_| {});
    base(&home, &work, 10, hours(1));
    // A file of its own in a folder that has not changed, and is not among
    // the largest; its new link is in a folder that is read.
    let single = unlisted(&home.tree(&work).unwrap(), &work);
    fs::hard_link(&single, work.join("big/linked")).unwrap();
    assert!(quick(&home, &work, 10, hours(2), 4).is_none());
    assert!(quick(&home, &work, 10, hours(2), 1).is_none());

    // Among the largest, it is looked at again, its folder is read, and the
    // file is met under both names: no full scan is needed.
    let home = Home::new();
    let work = fixture(&home);
    base(&home, &work, 10, hours(1));
    fs::hard_link(
        work.join("links/z/single.bin"),
        work.join("links/x/linked.bin"),
    )
    .unwrap();
    exact(&home, &work, 10, hours(2), 4, "a new link to a listed file");
}

/// A file only grown in place, in a folder where nothing was seen written in
/// place and not among the largest saved, is what a quick rescan misses.
/// The rest is the narrowing: each of the other cases is seen.
#[test]
fn a_file_grown_in_place_is_missed_only_in_a_quiet_folder_and_outside_the_largest_saved() {
    // In a quiet folder, outside the largest: not seen.
    let home = Home::new();
    let work = crowded(&home, |_| {});
    base(&home, &work, 10, hours(1));
    let tree = home.tree(&work).unwrap();
    assert!(tree.trailer().floor.is_some());
    let quiet = unlisted(&tree, &work);
    grow(&quiet, 500_000);
    let missed = quick(&home, &work, 10, hours(2), 4).unwrap();
    let fresh = scan(&work, &Options { top_files: 10 }).unwrap();
    assert!(missed.report.total_bytes < fresh.total_bytes, "not seen");
    assert_ne!(seen(&missed.report), seen(&fresh));
    assert_eq!(missed.read, 1, "only the root is read");

    // Among the largest saved: seen.
    let home = Home::new();
    let work = crowded(&home, |_| {});
    base(&home, &work, 10, hours(1));
    grow(&work.join("big/3.bin"), 500_000);
    exact(&home, &work, 10, hours(2), 4, "grown among the largest");

    // In a folder written in place: seen.
    let home = Home::new();
    let work = crowded(&home, |home| {
        home.file("work/written/old.bin", 1);
        // Empty: below the floor, so not listed.
        home.file("work/written/small.bin", 0);
    });
    // A file there changed a minute after its folder: written in place.
    set_time(
        &work.join("written/old.bin"),
        aged() + Duration::from_secs(60),
    );
    base(&home, &work, 10, hours(1));
    let tree = home.tree(&work).unwrap();
    let id = tree.child(0, b"written").unwrap();
    assert_eq!(tree.folder(id).flags, SETTLED | IN_PLACE);
    let small = work.join("written/small.bin");
    assert!(!tree.largest().iter().any(|big| &*big.name == b"small.bin"));
    grow(&small, 500_000);
    exact(
        &home,
        &work,
        10,
        hours(2),
        4,
        "grown where written in place",
    );
}

#[test]
fn a_folder_whose_times_were_within_the_margin_of_the_base_is_read_again() {
    let home = Home::new();
    let work = fixture(&home);
    // The base starts a second after every folder's changed time (set just
    // now by `age`): none is settled, so every one is read next time.
    let report = home.try_save(&work, 10, SystemTime::now() + Duration::from_secs(1), ANY);
    let (reused, read) = exact(&home, &work, 10, hours(2), 4, "unsettled base");
    assert_eq!((reused, read), (0, report.dir_count + 1));
    // That rescan's records are settled: the next one reads only the root.
    let (reused, read) = exact(&home, &work, 10, hours(3), 4, "settled now");
    assert_eq!((reused, read), (report.dir_count, 1));
}

#[test]
fn when_a_saved_list_of_hard_links_cannot_be_read_a_full_scan_is_made() {
    let home = Home::new();
    let work = fixture(&home);
    base(&home, &work, 10, hours(1));
    let tree = home.tree(&work).unwrap();
    // The file under the loaded tree is cut short: its link lists are gone.
    let slot = tree_slots(&home.data())
        .into_iter()
        .find(|slot| slot.exists())
        .unwrap();
    OpenOptions::new()
        .write(true)
        .open(&slot)
        .unwrap()
        .set_len(12)
        .unwrap();
    assert!(quick_from(&home, &work, 10, hours(2), 4, &tree).is_none());
}

/// A tree read back and written again from what it gives, with `change`
/// made to each record and `retrail` to the trailer: for a tree no scan
/// would write.
pub(super) fn rewrite(
    tree: &Tree,
    change: impl Fn(u32, &mut u64),
    retrail: impl FnOnce(&mut Trailer),
) -> Vec<u8> {
    let mut out = header().to_vec();
    for id in 0..tree.len() as u32 {
        let saved = tree.folder(id);
        let mut stamp = saved.stamp;
        change(id, &mut stamp);
        let links = tree.links(id).unwrap();
        put_record(
            &mut out,
            &RecordOut {
                id,
                parent: saved.parent,
                stamp,
                flags: saved.flags,
                name: tree.name(id),
                files: saved.files.into(),
                bytes_single: saved.bytes_single,
                unreadable: saved.unreadable.into(),
                links: &links,
            },
        );
    }
    let records_end = out.len() as u64;
    for big in tree.largest() {
        put_big(&mut out, big);
    }
    let mut trailer = Trailer {
        records_end,
        ..tree.trailer().clone()
    };
    retrail(&mut trailer);
    let mut end = Vec::new();
    put_trailer(&mut end, &trailer);
    out.extend_from_slice(&end);
    out.extend_from_slice(&(end.len() as u32).to_le_bytes());
    let mut hash = Fnv::new();
    hash.write(&out);
    out.extend_from_slice(&seal(hash.finish()));
    out
}

#[test]
fn when_a_saved_folder_is_gone_although_its_parent_did_not_change_a_full_scan_is_made() {
    for replace in [false, true] {
        let home = Home::new();
        let work = fixture(&home);
        base(&home, &work, 10, hours(1));
        let tree = home.tree(&work).unwrap();
        let parent = work.join("a/b");
        let parent_id = tree.child(tree.child(0, b"a").unwrap(), b"b").unwrap();
        fs::remove_dir_all(parent.join("c")).unwrap();
        if replace {
            fs::write(parent.join("c"), "a file now").unwrap();
        }
        // A tree that says the parent is as it is now, and still has `c`:
        // what a parent changed with its times put back exactly would give.
        let now = stamp_of(&parent.symlink_metadata().unwrap())
            .unwrap()
            .digest;
        let bytes = rewrite(
            &tree,
            |id, stamp| {
                if id == parent_id {
                    *stamp = now;
                }
            },
            |_| {},
        );
        let made_up = Tree::read(Source::Bytes(bytes)).unwrap();
        assert!(
            quick_from(&home, &work, 10, hours(2), 4, &made_up).is_none(),
            "replaced by a file: {replace}"
        );
        // The same tree with the parent's true stamp is read as usual.
        let true_one = Tree::read(Source::Bytes(rewrite(&tree, |_, _| {}, |_| {}))).unwrap();
        assert!(quick_from(&home, &work, 10, hours(2), 4, &true_one).is_some());
    }
}

#[test]
fn when_the_largest_cannot_be_told_from_the_tree_a_full_scan_is_made() {
    let home = Home::new();
    // Every file the same size: the tenth largest is at the floor, and an
    // unlisted file of a folder not read could rank above it by name.
    for i in 0..(LARGEST + 100) {
        home.file(&format!("work/many/{}/f{i}", i % 7), 1);
    }
    let work = home.path.join("work");
    age(&work, aged());
    base(&home, &work, 10, hours(1));
    assert!(home.tree(&work).unwrap().trailer().floor.is_some());
    assert!(quick(&home, &work, 10, hours(2), 4).is_none());
    // Asking for none needs no largest.
    base(&home, &work, 0, hours(1));
    assert!(quick(&home, &work, 0, hours(2), 4).is_some());
}

/// Every file `std` finds under `root`, by size, with whether it is listed
/// among the tree's largest.
fn floor_holds(tree: &Tree, root: &Path) {
    let listed: BTreeSet<PathBuf> = tree
        .largest()
        .iter()
        .map(|big| {
            tree.path(big.folder)
                .unwrap()
                .join(path_of(&big.name).unwrap())
        })
        .collect();
    let floor = tree.trailer().floor;
    for big in tree.largest() {
        assert!(floor.is_none_or(|floor| big.bytes >= floor));
    }
    let mut queue = vec![root.to_path_buf()];
    let mut unlisted = 0;
    while let Some(dir) = queue.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = path.symlink_metadata().unwrap();
            if meta.is_dir() {
                queue.push(path);
            } else if !listed.contains(&path) {
                unlisted += 1;
                let floor = floor.expect("an unlisted file means a floor");
                assert!(meta.blocks() * 512 <= floor, "{path:?}");
            }
        }
    }
    if floor.is_none() {
        assert_eq!(unlisted, 0);
    }
}

#[test]
fn the_floor_of_a_quick_rescan_s_tree_bounds_every_file_it_does_not_list() {
    let many = |home: &Home, count: usize, size: usize, folder: &str| {
        for i in 0..count {
            home.file(&format!("work/{folder}/{}/f{i}", i % 7), size);
        }
    };
    let bigs = |home: &Home| {
        for i in 0..20 {
            home.file(&format!("work/big/{i}.bin"), 50_000 + i * 4096);
        }
    };

    // Every file listed before and after: no floor.
    let home = Home::new();
    let work = fixture(&home);
    base(&home, &work, 10, hours(1));
    home.file("work/a/extra.bin", 1_000);
    exact(&home, &work, 10, hours(2), 4, "all listed");
    assert_eq!(home.tree(&work).unwrap().trailer().floor, None);

    // Every file listed before; more than are kept now, all in folders
    // read: the floor is the largest one dropped, as a full scan's.
    let home = Home::new();
    bigs(&home);
    let work = home.path.join("work");
    age(&work, aged());
    base(&home, &work, 10, hours(1));
    assert_eq!(home.tree(&work).unwrap().trailer().floor, None);
    many(&home, LARGEST + 50, 1, "many");
    exact(&home, &work, 10, hours(2), 4, "now more than kept");
    let tree = home.tree(&work).unwrap();
    assert_eq!(tree.trailer().floor, Some(4096));
    floor_holds(&tree, &work);

    // A floor before, and nothing dropped now: the floor stays, though a
    // full scan, which sees that every file now fits, has none.
    let home = Home::new();
    bigs(&home);
    many(&home, LARGEST + 50, 1, "many");
    let work = home.path.join("work");
    age(&work, aged());
    base(&home, &work, 10, hours(1));
    let before = home.tree(&work).unwrap().trailer().floor;
    assert_eq!(before, Some(4096));
    fs::remove_dir_all(work.join("many/3")).unwrap();
    let quickly = quick(&home, &work, 10, hours(2), 4).unwrap();
    assert_eq!(
        seen(&quickly.report),
        seen(&scan(&work, &Options { top_files: 10 }).unwrap())
    );
    let tree = home.tree(&work).unwrap();
    assert_eq!(tree.trailer().floor, before);
    assert!(tree.largest().len() < LARGEST);
    floor_holds(&tree, &work);

    // A floor before, and larger files dropped now: the larger of the two.
    let home = Home::new();
    bigs(&home);
    many(&home, LARGEST + 50, 1, "many");
    let work = home.path.join("work");
    age(&work, aged());
    base(&home, &work, 10, hours(1));
    many(&home, LARGEST + 50, 6_000, "more");
    exact(&home, &work, 10, hours(2), 4, "larger dropped");
    let tree = home.tree(&work).unwrap();
    assert_eq!(tree.trailer().floor, Some(8192));
    floor_holds(&tree, &work);
}

/// A small generator of numbers, the same for the same seed.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        (!items.is_empty()).then(|| &items[self.below(items.len())])
    }
}

/// Every folder (`root` first) and every other entry under `root`, as `std`
/// lists them, never through a link, in a fixed order.
fn listing(root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut folders, mut files) = (vec![root.to_path_buf()], Vec::new());
    let mut at = 0;
    while at < folders.len() {
        let dir = folders[at].clone();
        at += 1;
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.map(|e| e.unwrap().path()).collect();
        paths.sort();
        for path in paths {
            if path.symlink_metadata().unwrap().is_dir() {
                folders.push(path);
            } else {
                files.push(path);
            }
        }
    }
    (folders, files)
}

/// The top-level entries a hard-linked file is in more than one of.
fn linked_across(root: &Path) -> BTreeSet<String> {
    let (_, files) = listing(root);
    let mut tops: BTreeMap<u64, BTreeSet<String>> = BTreeMap::new();
    for file in files {
        let meta = file.symlink_metadata().unwrap();
        if meta.nlink() > 1 {
            let top = file
                .strip_prefix(root)
                .unwrap()
                .components()
                .next()
                .unwrap();
            tops.entry(meta.ino())
                .or_default()
                .insert(top.as_os_str().to_string_lossy().into_owned());
        }
    }
    tops.into_values()
        .filter(|set| set.len() > 1)
        .flatten()
        .collect()
}

/// Makes random changes of every kind a quick rescan must see, and gives a
/// time to each folder whose entries it changed, later each time, so the
/// change shows whatever the clock's granule.
struct Changes {
    rng: Rng,
    root: PathBuf,
    outside: PathBuf,
    made: u64,
    shut: Vec<PathBuf>,
}

impl Changes {
    fn touched(&mut self, folder: &Path) {
        self.made += 1;
        set_time(folder, day_ago() + Duration::from_secs(3 * self.made));
    }

    fn name(&mut self, prefix: &str) -> String {
        self.made += 1;
        format!("{prefix}{}", self.made)
    }

    fn size(&mut self) -> usize {
        [0, 100, 5_000, 9_000, 40_000, 70_000, 200_000][self.rng.below(7)]
    }

    fn file_in(&mut self, folder: &Path) {
        let path = folder.join(self.name("f"));
        let size = self.size();
        fs::write(&path, vec![3u8; size]).unwrap();
        // Made earlier than the folder's new time, so the folder is not
        // taken as written in place.
        set_time(&path, day_ago());
        self.touched(folder);
    }

    /// One random change; what it was, for a failure's message.
    fn one(&mut self) -> String {
        let (folders, files) = listing(&self.root);
        let below_root = &folders[1..];
        let plain: Vec<PathBuf> = files
            .iter()
            .filter(|f| f.symlink_metadata().unwrap().is_file())
            .cloned()
            .collect();
        let kind = self.rng.below(12);
        let parent = |path: &Path| path.parent().unwrap().to_path_buf();
        match kind {
            0 => {
                let folder = self.rng.pick(&folders).unwrap().clone();
                self.file_in(&folder);
                format!("file added in {folder:?}")
            }
            1 => {
                let Some(file) = self.rng.pick(&files).cloned() else {
                    return "nothing".into();
                };
                fs::remove_file(&file).unwrap();
                self.touched(&parent(&file));
                format!("file removed: {file:?}")
            }
            2 => {
                let Some(file) = self.rng.pick(&files).cloned() else {
                    return "nothing".into();
                };
                let to = parent(&file).join(self.name("r"));
                fs::rename(&file, &to).unwrap();
                self.touched(&parent(&file));
                format!("file renamed: {file:?}")
            }
            3 => {
                let Some(file) = self.rng.pick(&files).cloned() else {
                    return "nothing".into();
                };
                let folder = self.rng.pick(&folders).unwrap().clone();
                let to = folder.join(self.name("m"));
                fs::rename(&file, &to).unwrap();
                self.touched(&parent(&file));
                self.touched(&folder);
                format!("file moved: {file:?} to {folder:?}")
            }
            4 => {
                let folder = self.rng.pick(&folders).unwrap().clone();
                let new = folder.join(self.name("d"));
                fs::create_dir(&new).unwrap();
                for _ in 0..self.rng.below(3) {
                    self.file_in(&new);
                }
                self.touched(&folder);
                format!("folder added: {new:?}")
            }
            5 => {
                let Some(folder) = self.rng.pick(below_root).cloned() else {
                    return "nothing".into();
                };
                fs::remove_dir_all(&folder).unwrap();
                self.touched(&parent(&folder));
                format!("folder removed: {folder:?}")
            }
            6 => {
                let Some(folder) = self.rng.pick(below_root).cloned() else {
                    return "nothing".into();
                };
                let to = parent(&folder).join(self.name("n"));
                fs::rename(&folder, &to).unwrap();
                self.touched(&parent(&folder));
                format!("folder renamed: {folder:?}")
            }
            7 => {
                let Some(folder) = self.rng.pick(below_root).cloned() else {
                    return "nothing".into();
                };
                let into = self.rng.pick(&folders).unwrap().clone();
                if into.starts_with(&folder) {
                    return "nothing".into();
                }
                let to = into.join(self.name("v"));
                fs::rename(&folder, &to).unwrap();
                self.touched(&parent(&folder));
                self.touched(&into);
                format!("folder moved: {folder:?} into {into:?}")
            }
            8 => {
                // A folder becomes a link, or a link a folder.
                let links: Vec<PathBuf> = files
                    .iter()
                    .filter(|f| f.symlink_metadata().unwrap().file_type().is_symlink())
                    .cloned()
                    .collect();
                if self.rng.below(2) == 0
                    && let Some(link) = self.rng.pick(&links).cloned()
                {
                    fs::remove_file(&link).unwrap();
                    fs::create_dir(&link).unwrap();
                    self.file_in(&link);
                    self.touched(&parent(&link));
                    return format!("link made a folder: {link:?}");
                }
                let Some(folder) = self.rng.pick(below_root).cloned() else {
                    return "nothing".into();
                };
                fs::remove_dir_all(&folder).unwrap();
                symlink(&self.outside, &folder).unwrap();
                self.touched(&parent(&folder));
                format!("folder made a link: {folder:?}")
            }
            9 => {
                // A hard link in the same top-level folder (or the root).
                let Some(file) = self.rng.pick(&plain).cloned() else {
                    return "nothing".into();
                };
                let top = file.strip_prefix(&self.root).unwrap().components().next();
                let same_top: Vec<PathBuf> = folders
                    .iter()
                    .filter(|f| {
                        f.strip_prefix(&self.root).unwrap().components().next() == top
                            || top.is_some_and(|_| file.parent() == Some(&self.root))
                    })
                    .cloned()
                    .collect();
                let Some(folder) = self.rng.pick(&same_top).cloned() else {
                    return "nothing".into();
                };
                let to = folder.join(self.name("h"));
                fs::hard_link(&file, &to).unwrap();
                self.touched(&folder);
                format!("hard link to {file:?} in {folder:?}")
            }
            10 => {
                // Grown in place: every file is among the largest kept here,
                // so it is seen.
                let Some(file) = self.rng.pick(&plain).cloned() else {
                    return "nothing".into();
                };
                let mut out = OpenOptions::new().append(true).open(&file).unwrap();
                out.write_all(&vec![5u8; 9_000]).unwrap();
                format!("grown in place: {file:?}")
            }
            _ => {
                // Swapped for another folder of the same name and time.
                let Some(folder) = self.rng.pick(below_root).cloned() else {
                    return "nothing".into();
                };
                let was = folder.symlink_metadata().unwrap().modified().unwrap();
                let away = self.name("away");
                let away = self.outside.join(away);
                fs::rename(&folder, &away).unwrap();
                fs::create_dir(&folder).unwrap();
                self.file_in(&folder);
                set_time(&folder, was);
                self.touched(&parent(&folder));
                format!("folder swapped: {folder:?}")
            }
        }
    }

    /// Shuts a random folder, to be opened again at the next round.
    fn shut_one(&mut self) {
        let (folders, _) = listing(&self.root);
        if let Some(folder) = self.rng.pick(&folders[1..]).cloned() {
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).unwrap();
            self.shut.push(folder);
        }
    }

    fn open_all(&mut self) {
        for folder in self.shut.drain(..) {
            let _ = fs::set_permissions(&folder, fs::Permissions::from_mode(0o755));
        }
    }
}

fn random_rounds(seed: u64, threads: usize) {
    let home = Home::new();
    let work = fixture(&home);
    for i in 0..30 {
        home.file(&format!("work/t{}/s{}/f{i}.bin", i % 3, i % 5), 1_000 * i);
    }
    age(&work, aged());
    let top = 5_000;
    base(&home, &work, top, hours(1));
    let mut changes = Changes {
        rng: Rng(seed),
        root: work.clone(),
        outside: home.dir("outside"),
        made: 0,
        shut: Vec::new(),
    };
    let (mut quick_rounds, mut full_rounds) = (0, 0);
    let mut done = Vec::new();
    for round in 0..24u64 {
        changes.open_all();
        for _ in 0..1 + changes.rng.below(5) {
            done.push(changes.one());
        }
        if changes.rng.below(4) == 0 {
            changes.shut_one();
        }
        let now = hours(2) + Duration::from_secs(60 * round);
        let what = format!("seed {seed}, {threads} threads, round {round}: {done:?}");
        let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match quick(&home, &work, top, now, threads) {
                Some(quickly) => {
                    let fresh = scan(&work, &Options { top_files: top }).unwrap();
                    let apart = linked_across(&work);
                    assert_eq!(
                        seen_but(&quickly.report, &apart),
                        seen_but(&fresh, &apart),
                        "{what}"
                    );
                    let written = home.tree(&work).unwrap();
                    assert_eq!(view(&written), view(&full_tree(&work, top, now)), "{what}");
                    true
                }
                None => {
                    // The full scan a caller makes, and the next base.
                    base(&home, &work, top, now);
                    false
                }
            }
        }));
        let quickly = match checked {
            Ok(quickly) => quickly,
            Err(panic) => {
                changes.open_all();
                std::panic::resume_unwind(panic);
            }
        };
        if quickly {
            quick_rounds += 1;
        } else {
            full_rounds += 1;
        }
        done.clear();
    }
    changes.open_all();
    assert!(
        quick_rounds > full_rounds,
        "seed {seed}: {quick_rounds} quick, {full_rounds} full"
    );
}

#[test]
fn random_changes_are_counted_as_a_full_scan_counts_them_on_one_thread() {
    for seed in [0x9e37_79b9_7f4a_7c15, 0x2545_f491_4f6c_dd1d] {
        random_rounds(seed, 1);
    }
}

#[test]
fn random_changes_are_counted_as_a_full_scan_counts_them_on_four_threads() {
    for seed in [0xd1b5_4a32_d192_ed03, 0x8cb9_2ba7_2f3d_8dd7] {
        random_rounds(seed, 4);
    }
}

#[test]
fn a_stopped_rescan_saves_nothing() {
    let home = Home::new();
    let work = fixture(&home);
    base(&home, &work, 10, hours(1));
    let before = fs::read(
        tree_slots(&home.data())
            .into_iter()
            .find(|slot| slot.exists())
            .unwrap(),
    )
    .unwrap();
    let tree = home.tree(&work).unwrap();
    let stopped = Progress::default();
    stopped.cancel();
    let result = rescan(
        &home.env(),
        &work,
        &Options::default(),
        hours(2),
        &ANY,
        &stopped,
        &tree,
        4,
        Duration::ZERO,
    );
    assert!(matches!(result, Err(crate::Error::Cancelled)));
    let after = fs::read(
        tree_slots(&home.data())
            .into_iter()
            .find(|slot| slot.exists())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(before, after);
    assert!(!home.kept().iter().any(|name| name.ends_with(".tmp")));
}

/// Times a quick rescan of a real folder from the tree saved for it, read
/// only: `DESKIT_TIME_TREE` names the folder, and its tree is read from the
/// real data folder but nothing is written there (the new tree goes to a
/// temporary home's). `DESKIT_TIME_STAGE` stops after `load` or `plan`, so
/// each stage's memory can be read with `/usr/bin/time -l`. Never part of
/// the normal suite.
#[test]
#[ignore]
fn time_a_quick_rescan_of_a_real_folder() {
    let Some(root) = std::env::var_os("DESKIT_TIME_TREE") else {
        return;
    };
    let root = real_root(Path::new(&root)).unwrap();
    let stage = std::env::var("DESKIT_TIME_STAGE").unwrap_or_default();
    let real = crate::Env::from_system().unwrap();
    if stage == "scan" {
        let report = scan(&root, &Options::default()).unwrap();
        eprintln!("scan: {} files", report.file_count);
        return;
    }
    let started = std::time::Instant::now();
    let tree = Tree::find(&real.data_dir(), &root).expect("a saved tree for the folder");
    eprintln!("load {} ms", started.elapsed().as_millis());
    if stage == "load" {
        return;
    }
    let started = std::time::Instant::now();
    let quick = Quick::new(&tree, crate::fsutil::threads());
    eprintln!("plan {} ms", started.elapsed().as_millis());
    drop(quick);
    if stage == "plan" {
        return;
    }
    if stage == "tree-and-scan" {
        let report = scan(&root, &Options::default()).unwrap();
        eprintln!("scan: {} files, tree of {}", report.file_count, tree.len());
        return;
    }
    let scratch = Home::new();
    let started = std::time::Instant::now();
    let done = rescan(
        &scratch.env(),
        &root,
        &Options::default(),
        SystemTime::now() + Duration::from_secs(11 * 60),
        &Limits::default(),
        &Progress::default(),
        &tree,
        crate::fsutil::threads(),
        Duration::ZERO,
    )
    .unwrap()
    .expect("an answer");
    eprintln!(
        "rescan {} ms: {} reused, {} read; {} files, {} bytes",
        started.elapsed().as_millis(),
        done.reused,
        done.read,
        done.report.file_count,
        done.report.total_bytes
    );
    if stage == "pair" {
        let fresh = scan(&root, &Options::default()).unwrap();
        eprintln!(
            "scan right after: {} files, {} bytes, {} folders, {} unreadable; rescan's: {} folders, {} unreadable",
            fresh.file_count,
            fresh.total_bytes,
            fresh.dir_count,
            fresh.unreadable,
            done.report.dir_count,
            done.report.unreadable
        );
    }
}
