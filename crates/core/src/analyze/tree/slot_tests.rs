//! Where trees are kept and when none is: two slots, the cap, too few
//! folders, a stopped or panicking scan, damage, `forget`, and that nothing
//! is read or written through a link.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::file::Source;
use super::scan_tests::{ANY, Home, later};
use super::*;
use crate::Error;
use crate::analyze::{Options, Progress, real_root};
use crate::fsutil::temp_beside;

#[test]
fn a_tree_is_kept_only_of_a_finished_scan_big_enough_and_within_the_cap() {
    // Through the saved results, as `dkit analyze` asks.
    let home = Home::new();
    home.file("work/a/f", 10);
    let work = home.path.join("work");
    crate::analyze::saved::scan_or_saved_with(
        &home.env(),
        &work,
        &Options::default(),
        false,
        later(),
        &ANY,
    )
    .unwrap();
    assert_eq!(
        home.kept(),
        ["analyze-tree-1.bin", "analyze.json"],
        "the tree beside the saved report"
    );
    assert!(home.tree(&work).is_some());

    // Too few folders, by default and by a limit.
    let home = Home::new();
    home.file("work/a/f", 10);
    crate::analyze::scan_or_saved(
        &home.env(),
        &work_of(&home),
        &Options::default(),
        false,
        later(),
    )
    .unwrap();
    assert_eq!(home.kept(), ["analyze.json"]);
    let limits = Limits {
        min_folders: 3,
        cap: CAP,
    };
    home.try_save(&work_of(&home), 10, later(), limits);
    assert_eq!(home.kept(), ["analyze.json"]);

    // Larger than the cap: nothing, and nothing half-written. This tree
    // takes about 250 bytes.
    let limits = Limits {
        min_folders: 0,
        cap: 100,
    };
    home.try_save(&work_of(&home), 10, later(), limits);
    assert_eq!(home.kept(), ["analyze.json"]);

    // A stopped scan writes nothing.
    let stopped = Progress::default();
    stopped.cancel();
    let root = real_root(&work_of(&home)).unwrap();
    let options = Options::default();
    let result = scan_and_save(&home.env(), &root, &options, later(), &ANY, &stopped);
    assert!(matches!(result, Err(Error::Cancelled)));
    assert_eq!(home.kept(), ["analyze.json"]);
}

fn work_of(home: &Home) -> PathBuf {
    home.path.join("work")
}

#[test]
fn the_file_being_written_goes_when_the_scan_stops_or_panics() {
    let home = Home::new();
    let root = home.dir("work");
    let long = root.join("x".repeat(200));
    let write_some = |sink: &Sink| {
        let mut taking = Taking::new(sink);
        for id in 1..=400 {
            taking.begin(&long, id, 0);
            taking.end(true);
        }
        let temp = sink.temp_path().expect("a file being written");
        assert!(temp.is_file());
        assert_eq!(temp, temp_beside(sink.slot()));
        temp
    };

    // Stopped: the sink is dropped without being finished.
    let sink = Sink::start(&home.env(), &root, 10, later(), &ANY).unwrap();
    let temp = write_some(&sink);
    drop(sink);
    assert!(!temp.exists());
    assert!(home.kept().is_empty(), "{:?}", home.kept());

    // A panic on the way.
    let mut seen = None;
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let sink = Sink::start(&home.env(), &root, 10, later(), &ANY).unwrap();
        seen = Some(write_some(&sink));
        panic!("a scan's thread panicked");
    }));
    assert!(caught.is_err());
    assert!(!seen.unwrap().exists());
    assert!(home.kept().is_empty(), "{:?}", home.kept());
}

#[test]
fn two_trees_are_kept_a_folder_s_own_replaced_else_the_older_and_forget_takes_both() {
    let home = Home::new();
    let [a, b, c] = ["a", "b", "c"].map(|name| {
        home.file(&format!("{name}/sub/f"), 10);
        home.path.join(name)
    });
    let at = |n: u64| later() + Duration::from_secs(n);
    home.try_save(&a, 10, at(1), ANY);
    home.try_save(&b, 10, at(2), ANY);
    // `a` again takes its own slot, which is now the newer.
    home.try_save(&a, 10, at(3), ANY);
    assert!(home.tree(&a).is_some() && home.tree(&b).is_some());
    // `c` takes the older: `b`'s.
    home.try_save(&c, 10, at(4), ANY);
    assert!(home.tree(&a).is_some() && home.tree(&c).is_some());
    assert!(home.tree(&b).is_none());
    assert_eq!(home.kept(), ["analyze-tree-1.bin", "analyze-tree-2.bin"]);

    crate::analyze::forget_saved(&home.env());
    assert!(home.kept().is_empty());
}

#[test]
fn a_damaged_cut_or_oversized_tree_is_ignored_and_replaced() {
    let home = Home::new();
    home.file("work/a/f", 10);
    let work = home.path.join("work");
    home.save(&work);
    let [slot, _] = tree_files(&home.env());
    let good = fs::read(&slot).unwrap();
    assert!(Tree::load(&slot, &home.data()).is_some());

    // Any byte changed or the file cut short: the same as no tree.
    let step = (good.len() / 500).max(1);
    for at in (0..good.len()).step_by(step) {
        let mut bad = good.clone();
        bad[at] ^= 0x5a;
        assert!(Tree::read(Source::Bytes(bad)).is_err(), "byte {at}");
        assert!(Tree::read(Source::Bytes(good[..at].to_vec())).is_err());
    }

    for damage in [
        |slot: &Path| fs::write(slot, b"not a tree").unwrap(),
        |slot: &Path| {
            let len = slot.metadata().unwrap().len();
            fs::File::options()
                .write(true)
                .open(slot)
                .unwrap()
                .set_len(len / 2)
                .unwrap();
        },
        // Past the cap, as a sparse file that takes no room.
        |slot: &Path| {
            fs::File::options()
                .write(true)
                .open(slot)
                .unwrap()
                .set_len(CAP + 1)
                .unwrap();
        },
    ] {
        home.save(&work);
        damage(&slot);
        assert!(Tree::load(&slot, &home.data()).is_none());
        assert!(home.tree(&work).is_none());
        home.save(&work);
        assert!(home.tree(&work).is_some());
        assert_eq!(home.kept(), ["analyze-tree-1.bin"]);
    }
}

#[test]
fn nothing_is_read_or_written_through_a_link() {
    let home = Home::new();
    home.file("work/a/f", 10);
    let work = home.path.join("work");
    home.save(&work);
    let [slot_1, slot_2] = tree_files(&home.env());
    let good = fs::read(&slot_1).unwrap();

    // The first slot is a link to a good tree elsewhere: it is not read, not
    // written through, and not forgotten; the tree goes in the other slot.
    let outside = home.path.join("Documents/tree.bin");
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    fs::write(&outside, &good).unwrap();
    fs::remove_file(&slot_1).unwrap();
    symlink(&outside, &slot_1).unwrap();
    assert!(home.tree(&work).is_none());
    assert!(Tree::load(&slot_1, &home.data()).is_none());
    home.save(&work);
    assert!(slot_1.symlink_metadata().unwrap().file_type().is_symlink());
    assert_eq!(fs::read(&outside).unwrap(), good);
    assert!(slot_2.symlink_metadata().unwrap().is_file());
    assert!(home.tree(&work).is_some());
    crate::analyze::forget_saved(&home.env());
    assert!(slot_1.symlink_metadata().is_ok() && !slot_2.exists());
    assert_eq!(fs::read(&outside).unwrap(), good);
    fs::remove_file(&slot_1).unwrap();

    // The file first written is a link: what it leads to is not written,
    // and the tree is made all the same.
    let decoy = home.path.join("Documents/decoy.txt");
    fs::write(&decoy, "mine").unwrap();
    symlink(&decoy, temp_beside(&slot_1)).unwrap();
    home.save(&work);
    assert_eq!(fs::read_to_string(&decoy).unwrap(), "mine");
    assert!(slot_1.symlink_metadata().unwrap().is_file());
    assert!(home.tree(&work).is_some());

    // Deskit's whole folder is a link to one elsewhere.
    let home = Home::new();
    home.file("work/a/f", 10);
    let work = home.path.join("work");
    let away = home.path.join("Documents/away");
    fs::create_dir_all(&away).unwrap();
    fs::create_dir_all(home.data().parent().unwrap()).unwrap();
    symlink(&away, home.data()).unwrap();
    home.save(&work);
    assert!(fs::read_dir(&away).unwrap().next().is_none());
    assert!(home.tree(&work).is_none());
}
