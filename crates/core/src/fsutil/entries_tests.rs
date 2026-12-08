//! The engine's reader the bulk way equals the reader the `std` way, entry
//! for entry, and `measure` each way gives the same answer. Off macOS both
//! ways are `std`, so these hold trivially there.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;

use super::*;
use crate::fsutil::test_tree::{FOLDERS, Tree};
use crate::fsutil::{Facts, counted_in, measure_in};

/// What the reader handed over for one entry.
#[derive(Debug, PartialEq)]
enum Seen {
    Folder,
    Other(Option<Facts>),
}

/// One folder's read: each named entry, and how many could not be read at
/// all.
#[derive(Debug, PartialEq)]
struct Read {
    entries: BTreeMap<OsString, Seen>,
    unreadable: u64,
}

fn read(reader: &mut Reader, folder: &Path) -> Result<Read, io::ErrorKind> {
    let mut out = Read {
        entries: BTreeMap::new(),
        unreadable: 0,
    };
    reader
        .read(folder, |item| {
            let (name, seen) = match item {
                Item::Folder(name) => (name, Seen::Folder),
                Item::Other(name, facts) => (name, Seen::Other(facts)),
                Item::Unreadable => {
                    out.unreadable += 1;
                    return;
                }
            };
            let os = name.to_os_string();
            assert_eq!(name.path(), folder.join(&os));
            assert_eq!(name.text(), os.to_string_lossy());
            assert!(out.entries.insert(os, seen).is_none(), "an entry twice");
        })
        .map_err(|e| e.kind())?;
    Ok(out)
}

/// Every folder of the tree, read both ways, compared folder by folder.
fn same_both_ways(tree: &Tree) -> BTreeMap<&'static str, Result<Read, io::ErrorKind>> {
    let mut best = Reader::new(Way::Best);
    let mut by_std = Reader::new(Way::Std);
    let mut out = BTreeMap::new();
    for folder in FOLDERS {
        let path = tree.root.join(folder);
        let ours = read(&mut best, &path);
        assert_eq!(ours, read(&mut by_std, &path), "{folder}");
        out.insert(*folder, ours);
    }
    out
}

fn name(text: &str) -> OsString {
    OsString::from(text)
}

#[test]
fn the_bulk_way_reads_every_folder_as_std_does() {
    let tree = Tree::new(true);
    let reads = same_both_ways(&tree);

    let many = reads["many"].as_ref().unwrap();
    assert_eq!(many.entries.len(), 5000);
    assert!(
        many.entries
            .values()
            .all(|seen| matches!(seen, Seen::Other(Some(_))))
    );
    let names = reads["names"].as_ref().unwrap();
    assert_eq!(names.entries.len(), 6);
    assert!(names.entries.contains_key(&name(&"語".repeat(85))));
    assert!(names.entries.contains_key(&name("日本語.bin")));
    assert!(reads["empty"].as_ref().unwrap().entries.is_empty());
    let root = reads[""].as_ref().unwrap();
    assert_eq!(root.entries[&name("big")], Seen::Folder);
}

#[cfg(unix)]
#[test]
fn links_fifos_and_folders_without_rights_are_read_as_std_reads_them() {
    let tree = Tree::new(true);
    let reads = same_both_ways(&tree);

    let links = reads["links"].as_ref().unwrap();
    for link in ["to-file", "to-folder", "dangling"] {
        // The link itself, never what it points at.
        let Seen::Other(Some(facts)) = &links.entries[&name(link)] else {
            panic!("{link}: {:?}", links.entries[&name(link)]);
        };
        assert!(facts.disk_size < 30_000, "{link}");
    }
    assert_eq!(links.entries[&name("sub")], Seen::Folder);
    let (Seen::Other(Some(orig)), Seen::Other(Some(same))) = (
        &links.entries[&name("orig.bin")],
        &links.entries[&name("same.bin")],
    ) else {
        panic!("{links:?}");
    };
    assert_eq!((orig.links, orig.dev, orig.ino), (3, same.dev, same.ino));
    let odd = reads["odd"].as_ref().unwrap();
    assert!(matches!(odd.entries[&name("fifo")], Seen::Other(Some(_))));

    // Root reads every folder whatever its rights, so there is less to see.
    if std::fs::read_dir(tree.root.join("shut")).is_err() {
        assert_eq!(reads["shut"], Err(io::ErrorKind::PermissionDenied));
        assert_eq!(reads["blind/sub"], Err(io::ErrorKind::PermissionDenied));
        // Listed by name, with nothing inside looked up.
        let blind = reads["blind"].as_ref().unwrap();
        assert_eq!(blind.entries[&name("seen.bin")], Seen::Other(None));
        assert_eq!(blind.entries[&name("sub")], Seen::Folder);
    }
}

/// The bulk way really is the bulk way where the system has it, and a
/// folder it cannot answer for is read with `std`, once.
#[cfg(unix)]
#[test]
fn a_folder_the_bulk_call_cannot_answer_for_is_read_with_std() {
    let tree = Tree::new(false);
    let mut reader = Reader::new(Way::Best);
    assert_eq!(reader.bulk.is_some(), deskit_bulk::SUPPORTED);
    for folder in ["", "many", "links", "odd", "names"] {
        read(&mut reader, &tree.root.join(folder)).unwrap();
    }
    assert_eq!(reader.by_std, 0);
    if std::fs::read_dir(tree.root.join("shut")).is_ok() {
        return;
    }
    read(&mut reader, &tree.root.join("blind")).unwrap();
    assert_eq!(reader.by_std, u64::from(deskit_bulk::SUPPORTED));
    // A folder that cannot be opened is not tried again with `std`.
    assert!(read(&mut reader, &tree.root.join("shut")).is_err());
    assert_eq!(reader.by_std, u64::from(deskit_bulk::SUPPORTED));
}

/// The one difference from `std`, on purpose: a path that is a link to a
/// folder, as a folder replaced by a link after it was listed would be, is
/// not followed. `read_dir` follows it.
#[cfg(unix)]
#[test]
fn a_folder_replaced_by_a_link_is_not_followed() {
    let tree = Tree::new(false);
    let link = tree.root.join("links/to-folder");

    let by_std = read(&mut Reader::new(Way::Std), &link).unwrap();
    assert!(by_std.entries.contains_key(&name("a.bin")));

    let ours = read(&mut Reader::new(Way::Best), &link);
    if deskit_bulk::SUPPORTED {
        assert_eq!(ours, Err(io::ErrorKind::NotADirectory));
    } else {
        assert_eq!(ours, Ok(by_std));
    }
}

/// The same, as a walk meets it: a folder listed, then read once it has
/// become a link, counts as one unreadable folder and nothing beyond it.
#[cfg(unix)]
#[test]
fn a_walk_never_leaves_the_tree_through_a_folder_replaced_by_a_link() {
    use crate::fsutil::{LinkSet, Measured, read_into};

    let tree = Tree::new(false);
    let mut out = Measured::default();
    let seen = std::sync::Mutex::new(LinkSet::new());
    read_into(
        &mut out,
        &mut Reader::new(Way::Best),
        &tree.root.join("links/to-folder"),
        &seen,
        |_| {},
    );
    if deskit_bulk::SUPPORTED {
        assert_eq!(
            out,
            Measured {
                unreadable: 1,
                ..Measured::default()
            }
        );
    } else {
        assert_eq!(out.file_count, 3);
    }
}

#[test]
fn measure_gives_the_same_answer_each_way() {
    let tree = Tree::new(true);
    let mut paths: Vec<PathBuf> = FOLDERS.iter().map(|f| tree.root.join(f)).collect();
    paths.push(tree.root.join("files/a.bin"));
    paths.push(tree.root.join("never"));
    if cfg!(unix) {
        paths.push(tree.root.join("links/to-folder"));
        paths.push(tree.root.join("odd/fifo"));
    }
    for path in &paths {
        let by_std = measure_in(path, 1, Way::Std);
        for threads in [1, 4] {
            assert_eq!(
                measure_in(path, threads, Way::Best),
                by_std,
                "{} on {threads} threads",
                path.display()
            );
        }
    }
    assert!(measure_in(&tree.root, 4, Way::Best).file_count > 5000);
    assert_eq!(
        counted_in(&paths, 4, &AtomicU64::new(0), Way::Best),
        counted_in(&paths, 4, &AtomicU64::new(0), Way::Std)
    );
}

/// [`Way::Broken`]'s read: the real bulk read, of which only the first
/// `after` entries are handed on, then a failure saying how many were, as a
/// call failing after them would. With fewer entries than that, the failure
/// comes after the last.
pub(super) fn broken(
    bulk: &mut deskit_bulk::Reader,
    after: usize,
    folder: &Path,
    each: &mut impl FnMut(Item<'_>),
) -> Result<usize, Failed> {
    let mut handed_over = 0;
    bulk.read(folder, |entry| {
        if handed_over < after {
            handed_over += 1;
            each(item_of(folder, entry));
        }
    })?;
    Err(Failed {
        error: deskit_bulk::Error::Unsupported(io::Error::other("broken for a test")),
        handed_over,
    })
}

/// A folder whose bulk read stops after entries were handed over counts
/// those once and the folder as one unreadable entry; it is not read again
/// with `std`. One that stops before any were is read with `std`, whole.
#[test]
fn a_folder_whose_read_stops_partway_is_counted_once_and_unreadable_once() {
    use crate::fsutil::{LinkSet, Measured, read_into};

    let tree = Tree::new(false);
    let many = tree.root.join("many");
    let measured = |way| {
        let mut out = Measured::default();
        let seen = std::sync::Mutex::new(LinkSet::new());
        let mut reader = Reader::new(way);
        read_into(&mut out, &mut reader, &many, &seen, |_| {});
        (out, reader.by_std)
    };
    let (whole, _) = measured(Way::Std);
    assert_eq!((whole.file_count, whole.unreadable), (5000, 0));

    let (partway, by_std) = measured(Way::Broken(100));
    if deskit_bulk::SUPPORTED {
        assert_eq!((partway.file_count, partway.unreadable), (100, 1));
        assert!(partway.bytes > 0 && partway.bytes < whole.bytes);
        assert_eq!(by_std, 0);
    } else {
        assert_eq!(partway, whole);
    }

    // Before anything was handed over: `std` reads it all, once.
    let (at_once, by_std) = measured(Way::Broken(0));
    assert_eq!(at_once, whole);
    assert_eq!(by_std, u64::from(deskit_bulk::SUPPORTED));

    // As the listing and a walk see it.
    let mut reader = Reader::new(Way::Broken(100));
    let read = read(&mut reader, &many).unwrap();
    if deskit_bulk::SUPPORTED {
        assert_eq!((read.entries.len(), read.unreadable), (100, 1));
    }
    for threads in [1, 4] {
        assert_eq!(
            measure_in(&tree.root, threads, Way::Broken(0)),
            measure_in(&tree.root, 1, Way::Std),
            "{threads} threads"
        );
    }
}

/// However large the folder, the reader holds a buffer and one buffer's
/// entries between folders, never the folder's.
#[test]
fn a_reader_holds_no_more_after_a_large_folder() {
    let dir = tempfile::tempdir().unwrap();
    let large = dir.path().join("large");
    std::fs::create_dir(&large).unwrap();
    for i in 0..20_000 {
        std::fs::write(
            large.join(format!("a fairly ordinary file name {i:05}.txt")),
            b"",
        )
        .unwrap();
    }
    let small = dir.path().join("small");
    std::fs::create_dir(&small).unwrap();
    std::fs::write(small.join("one"), b"").unwrap();

    let mut reader = Reader::new(Way::Best);
    assert_eq!(read(&mut reader, &small).unwrap().entries.len(), 1);
    let read_large = read(&mut reader, &large).unwrap();
    assert_eq!(read_large.entries.len(), 20_000);
    let held = reader.held();
    if deskit_bulk::SUPPORTED {
        // The 64 KiB buffer and at most a few hundred KiB of scratch; all
        // 20,000 entries with their names would be several MB.
        assert!(held >= 64 * 1024, "{held}");
        assert!(held <= 320 * 1024, "{held}");
    } else {
        assert_eq!(held, 0);
    }
    read(&mut reader, &large).unwrap();
    read(&mut reader, &small).unwrap();
    assert_eq!(reader.held(), held);
}
