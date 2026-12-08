//! The tree's file read back: what is written comes back whole, and a file
//! that is damaged, cut short, of another version or made to name anything
//! outside its root is refused whole, never with a panic.

use super::file::Source;
use super::format::{
    Big, RecordOut, Totals, Trailer, header, put_big, put_links_entry, put_record, put_trailer,
    seal,
};
use super::*;
use crate::fsutil::Fnv;

/// One folder's record, owned, to build files from.
#[derive(Clone)]
struct Rec {
    id: u32,
    parent: u32,
    stamp: u64,
    flags: u8,
    name: Vec<u8>,
    files: u64,
    bytes_single: u64,
    unreadable: u64,
    links: Vec<(u64, u64)>,
    /// More hard links, as entries of their own written before the record:
    /// the folder each names, and its links.
    more: Vec<(u32, Vec<(u64, u64)>)>,
}

impl Rec {
    /// Every hard link of the folder, sorted, as the tree gives them.
    fn all_links(&self) -> Vec<(u64, u64)> {
        let mut all = self.links.clone();
        for (_, more) in &self.more {
            all.extend(more);
        }
        all.sort_unstable();
        all
    }
}

fn rec(id: u32, parent: u32, name: &[u8]) -> Rec {
    Rec {
        id,
        parent,
        stamp: 0x1234_5678_9abc_def0 ^ u64::from(id),
        flags: SETTLED,
        name: name.to_vec(),
        files: 0,
        bytes_single: 0,
        unreadable: 0,
        links: Vec::new(),
        more: Vec::new(),
    }
}

/// A whole file: the records in the order given, the largest list, the
/// trailer with its totals and counts made to agree with the records.
fn build(records: &[Rec], largest: &[Big], floor: Option<u64>) -> Vec<u8> {
    build_with(records, largest, floor, |_| {})
}

fn build_with(
    records: &[Rec],
    largest: &[Big],
    floor: Option<u64>,
    change: impl FnOnce(&mut Trailer),
) -> Vec<u8> {
    let mut out = header().to_vec();
    for r in records {
        for (folder, links) in &r.more {
            put_links_entry(&mut out, *folder, links);
        }
        put_record(
            &mut out,
            &RecordOut {
                id: r.id,
                parent: r.parent,
                stamp: r.stamp,
                flags: r.flags,
                name: &r.name,
                files: r.files,
                bytes_single: r.bytes_single,
                unreadable: r.unreadable,
                links: &r.links,
            },
        );
    }
    let records_end = out.len() as u64;
    for big in largest {
        put_big(&mut out, big);
    }
    let mut distinct: Vec<(u64, u64)> = records.iter().flat_map(Rec::all_links).collect();
    distinct.sort_unstable();
    distinct.dedup_by_key(|(ino, _)| *ino);
    let mut trailer = Trailer {
        root: crate::env::abs("/made/up/root"),
        dev: 7,
        scanned_ns: 1_900_000_000_123_456_789,
        full_scan_unix: 1_900_000_000,
        kept: LARGEST as u32,
        records: records.len() as u32,
        totals: Totals {
            files: records.iter().map(|r| r.files).sum(),
            dirs: records.len() as u64 - 1,
            unreadable: records.iter().map(|r| r.unreadable).sum(),
            bytes: records.iter().map(|r| r.bytes_single).sum::<u64>()
                + distinct.iter().map(|(_, size)| size).sum::<u64>(),
        },
        records_end,
        largest: largest.len() as u32,
        floor,
    };
    change(&mut trailer);
    let mut end = Vec::new();
    put_trailer(&mut end, &trailer);
    out.extend_from_slice(&end);
    close(&mut out, end.len() as u32);
    out
}

/// Adds the tail: the trailer's length, then the checksum of everything.
fn close(out: &mut Vec<u8>, trailer_len: u32) {
    out.extend_from_slice(&trailer_len.to_le_bytes());
    sealed(out);
}

fn sealed(out: &mut Vec<u8>) {
    let mut hash = Fnv::new();
    hash.write(out);
    out.extend_from_slice(&seal(hash.finish()));
}

/// The checksum made right again after a change, so the change reaches the
/// checks behind it.
fn reseal(bytes: &[u8]) -> Vec<u8> {
    let mut out = bytes[..bytes.len() - 16].to_vec();
    sealed(&mut out);
    out
}

fn read(bytes: Vec<u8>) -> Option<Tree> {
    Tree::read(Source::Bytes(bytes)).ok()
}

fn big(bytes: u64, folder: u32, name: &str) -> Big {
    Big {
        bytes,
        folder,
        name: name.as_bytes().into(),
        modified_ns: Some(1_800_000_000_000_000_000),
        ino: None,
    }
}

/// A tree with names of every kind, every flag, link lists and a largest
/// list, its records out of order as threads would hand them over.
fn sample() -> (Vec<Rec>, Vec<Big>) {
    let long = vec![b'n'; 255];
    let mut root = rec(0, 0, b"");
    root.files = 4;
    root.bytes_single = 4096;
    // The same file twice in one folder, and one more.
    root.links = vec![(5, 8192), (5, 8192), (900_000_000_000, 12_288)];
    // More of the root's links, in two entries of their own, as a folder
    // with very many is written.
    root.more = vec![(0, vec![(3, 4096), (70, 4096)]), (0, vec![(6, 4096)])];
    root.files += 3;
    let mut a = rec(1, 0, &long);
    a.flags = SETTLED | IN_PLACE;
    a.files = 1;
    a.bytes_single = 1 << 40;
    let mut b = rec(2, 1, "café 東京 ü".as_bytes());
    b.flags = UNREAD;
    b.unreadable = 2;
    b.links = vec![(5, 8192)];
    b.more = vec![(2, vec![(1 << 40, 8192)])];
    b.files = 2;
    let mut c = rec(3, 0, b"with  spaces ");
    c.flags = OTHER_DEV;
    let mut d = rec(4, 2, b"-");
    d.flags = 0;
    d.stamp = u64::MAX;
    d.files = u64::from(u32::MAX);
    let records = vec![d, b, root, c, a];
    let largest = vec![
        big(1 << 40, 1, "huge.bin"),
        Big {
            bytes: 12_288,
            folder: 0,
            name: b"linked".as_slice().into(),
            modified_ns: Some(-5),
            ino: Some(900_000_000_000),
        },
        Big {
            modified_ns: None,
            ..big(4096, 4, "no time")
        },
        big(4096, 2, "ü.txt"),
    ];
    (records, largest)
}

#[test]
fn what_is_written_comes_back_whole() {
    let (records, largest) = sample();
    let tree = read(build(&records, &largest, Some(4000))).expect("a sound tree");

    assert_eq!(tree.len(), 5);
    for r in &records {
        let saved = tree.folder(r.id);
        assert_eq!(saved.parent, r.parent);
        assert_eq!(saved.stamp, r.stamp);
        assert_eq!(saved.flags, r.flags);
        assert_eq!(u64::from(saved.files), r.files);
        assert_eq!(saved.bytes_single, r.bytes_single);
        assert_eq!(u64::from(saved.unreadable), r.unreadable);
        assert_eq!(tree.name(r.id), &r.name[..]);
        assert_eq!(tree.links(r.id).unwrap(), r.all_links(), "{}", r.id);
    }
    // Children by name; the root's sorted.
    let mut root_children: Vec<&[u8]> = tree.children(0).iter().map(|c| tree.name(*c)).collect();
    root_children.sort();
    assert_eq!(tree.children(0).len(), 2);
    assert_eq!(
        tree.children(0)
            .iter()
            .map(|c| tree.name(*c))
            .collect::<Vec<_>>(),
        root_children
    );
    assert_eq!(tree.child(1, "café 東京 ü".as_bytes()), Some(2));
    assert_eq!(tree.child(0, b"with  spaces "), Some(3));
    assert_eq!(tree.child(0, b"with spaces"), None);
    assert_eq!(tree.child(2, b"-"), Some(4));
    assert!(tree.children(4).is_empty());
    assert_eq!(
        tree.path(4).unwrap(),
        crate::env::abs("/made/up/root")
            .join("n".repeat(255))
            .join("café 東京 ü")
            .join("-")
    );
    assert_eq!(tree.path(0).unwrap(), crate::env::abs("/made/up/root"));

    assert_eq!(tree.largest(), &largest[..]);
    let trailer = tree.trailer();
    assert_eq!(trailer.floor, Some(4000));
    assert_eq!(trailer.dev, 7);
    assert_eq!(trailer.scanned_ns, 1_900_000_000_123_456_789);
    assert_eq!(trailer.full_scan_unix, 1_900_000_000);
    assert_eq!(trailer.kept, LARGEST as u32);
    assert_eq!(trailer.totals.dirs, 4);
    assert_eq!(trailer.totals.unreadable, 2);
    assert_eq!(
        trailer.totals.bytes,
        4096 + (1 << 40) + 8192 + 12_288 + 3 * 4096 + 8192
    );
    assert_eq!(tree.root(), crate::env::abs("/made/up/root"));

    // No floor: every file is listed.
    let tree = read(build(&records, &largest, None)).unwrap();
    assert_eq!(tree.trailer().floor, None);
    // The smallest tree: the root alone.
    let tree = read(build(&[rec(0, 0, b"")], &[], None)).unwrap();
    assert_eq!((tree.len(), tree.children(0).len()), (1, 0));
}

#[cfg(unix)]
#[test]
fn a_name_that_is_not_text_comes_back_as_its_bytes() {
    use std::os::unix::ffi::OsStrExt;

    let records = [rec(0, 0, b""), rec(1, 0, &[0xff, 0xfe, b'x'])];
    let tree = read(build(&records, &[], None)).unwrap();
    assert_eq!(tree.name(1), &[0xff, 0xfe, b'x']);
    let path = tree.path(1).unwrap();
    assert_eq!(path.file_name().unwrap().as_bytes(), &[0xff, 0xfe, b'x']);
}

/// Each change makes a file that is sealed right but is not what a scan
/// writes, and must be refused whole.
#[test]
fn a_tree_that_is_not_the_shape_a_scan_writes_is_refused() {
    let (records, largest) = sample();
    assert!(read(build(&records, &largest, Some(4000))).is_some());
    let named = |id: u32, name: &[u8]| {
        let mut changed = records.clone();
        changed.iter_mut().find(|r| r.id == id).unwrap().name = name.to_vec();
        changed
    };
    let with = |change: &dyn Fn(&mut Vec<Rec>)| {
        let mut changed = records.clone();
        change(&mut changed);
        changed
    };
    let cases: Vec<(&str, Vec<Rec>)> = vec![
        ("up a level", named(2, b"..")),
        ("this level", named(2, b".")),
        ("no name", named(2, b"")),
        ("a separator", named(2, b"a/b")),
        ("the root", named(2, b"/")),
        ("a NUL", named(2, b"a\0b")),
        ("too long", named(2, &vec![b'x'; 2000])),
        ("a named root", named(0, b"root")),
        (
            "a root with a parent",
            with(&|r| r.iter_mut().find(|r| r.id == 0).unwrap().parent = 1),
        ),
        (
            "a parent younger than its child",
            with(&|r| r.iter_mut().find(|r| r.id == 1).unwrap().parent = 2),
        ),
        (
            "its own parent",
            with(&|r| r.iter_mut().find(|r| r.id == 3).unwrap().parent = 3),
        ),
        (
            "two of one id",
            with(&|r| r.iter_mut().find(|r| r.id == 3).unwrap().id = 4),
        ),
        (
            "an id out of range",
            with(&|r| r.iter_mut().find(|r| r.id == 4).unwrap().id = 9),
        ),
        (
            "two siblings of one name",
            with(&|r| r.iter_mut().find(|r| r.id == 3).unwrap().name = vec![b'n'; 255]),
        ),
        (
            "an unknown flag",
            with(&|r| r.iter_mut().find(|r| r.id == 1).unwrap().flags = 16),
        ),
        (
            "more files than a folder holds",
            with(&|r| r.iter_mut().find(|r| r.id == 4).unwrap().files = 1 << 32),
        ),
        (
            "links of no folder",
            with(&|r| r.iter_mut().find(|r| r.id == 3).unwrap().more = vec![(5, vec![(1, 1)])]),
        ),
        (
            "an empty list of links",
            with(&|r| r.iter_mut().find(|r| r.id == 3).unwrap().more = vec![(3, vec![])]),
        ),
    ];
    for (what, changed) in cases {
        assert!(
            read(build(&changed, &largest, Some(4000))).is_none(),
            "{what}"
        );
    }

    // Totals that disagree with the records.
    let changes: [fn(&mut Trailer); 14] = [
        |t| t.totals.files += 1,
        |t| t.totals.dirs += 1,
        |t| t.totals.unreadable -= 1,
        |t| t.totals.bytes = 1,
        |t| t.records += 1,
        |t| t.records -= 1,
        |t| t.records = 0,
        |t| t.records = u32::MAX,
        |t| t.records_end += 1,
        |t| t.records_end -= 1,
        |t| t.records_end = 3,
        |t| t.largest += 1,
        |t| t.kept = 2,
        |t| t.root = "relative/root".into(),
    ];
    for (at, change) in changes.into_iter().enumerate() {
        let bytes = build_with(&records, &largest, Some(4000), change);
        assert!(read(bytes).is_none(), "change {at}");
    }

    // The largest files out of order, below the floor, in no folder, or
    // named outside their folder.
    let mut unordered = largest.clone();
    unordered.swap(0, 1);
    for (what, list, floor) in [
        ("out of order", unordered, Some(4000)),
        ("below the floor", largest.clone(), Some(5000)),
        ("in no folder", vec![big(10, 5, "x")], None),
        ("up a level", vec![big(10, 1, "..")], None),
        ("with a separator", vec![big(10, 1, "../x")], None),
    ] {
        assert!(read(build(&records, &list, floor)).is_none(), "{what}");
    }

    // Another version, sealed right.
    let mut other = build(&records, &largest, Some(4000));
    other[8..12].copy_from_slice(&(format::VERSION + 1).to_le_bytes());
    assert!(read(reseal(&other)).is_none());
    // Another kind of file altogether.
    let mut other = build(&records, &largest, Some(4000));
    other[..8].copy_from_slice(b"DKITTRE!");
    assert!(read(reseal(&other)).is_none());
}

/// Whatever byte is changed, and wherever the file is cut, the answer is no
/// tree: the checksum and the marks at both ends see to it.
#[test]
fn a_damaged_or_cut_tree_is_never_used() {
    let (records, largest) = sample();
    let good = build(&records, &largest, Some(4000));
    for at in 0..good.len() {
        for mask in [0x01, 0x80, 0xff] {
            let mut bad = good.clone();
            bad[at] ^= mask;
            assert!(read(bad).is_none(), "byte {at} ^ {mask:#x}");
        }
    }
    for len in 0..good.len() {
        assert!(read(good[..len].to_vec()).is_none(), "cut at {len}");
    }
    let mut longer = good.clone();
    longer.push(0);
    assert!(read(longer).is_none());
    let mut doubled = good.clone();
    doubled.extend_from_slice(&good);
    assert!(read(doubled).is_none());
}

/// With the checksum made right after each change, the change reaches the
/// checks of shape behind it. None may panic, and whatever passes them is a
/// tree every question can be asked of.
#[test]
fn a_tree_changed_and_sealed_again_is_refused_or_sound() {
    let (records, largest) = sample();
    let good = build(&records, &largest, Some(4000));
    let body = good.len() - 20;
    let mut sound = 0;
    for at in 0..body {
        for mask in [0x01, 0x02, 0x10, 0x40, 0x80, 0xff] {
            let mut bad = good.clone();
            bad[at] ^= mask;
            if let Some(tree) = read(reseal(&bad)) {
                sound += 1;
                ask_everything(&tree);
            }
        }
    }
    // Stamps and some figures are free to take any value; that is all.
    assert!(sound > 0);
}

/// Asks the tree everything it answers, which must never panic.
fn ask_everything(tree: &Tree) {
    let n = tree.len() as u32;
    for id in 0..n {
        let _ = tree.folder(id);
        let name = tree.name(id).to_vec();
        let _ = tree.path(id);
        let _ = tree.links(id);
        for &child in tree.children(id) {
            assert!(child < n && child != 0);
            assert_eq!(tree.folder(child).parent, id);
            assert_eq!(tree.child(id, tree.name(child)), Some(child));
        }
        if id != 0 {
            let parent = tree.folder(id).parent;
            assert_eq!(tree.child(parent, &name), Some(id));
        }
    }
    for big in tree.largest() {
        assert!(big.folder < n);
    }
}
