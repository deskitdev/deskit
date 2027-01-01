//! A scan that can be read while it runs. Read-only, like the rest of analyze.
//!
//! [`scan`](super::scan) answers once, when every file has been counted, which
//! for a home folder is a long wait in front of an empty screen. Here the
//! sizes of every folder are kept as the walk goes, so a screen can list a
//! folder at once, show its sizes growing, and open any folder below it
//! without walking again.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use super::{Covered, File, real_root};
use crate::Result;
use crate::fsutil::{Folder as Walked, Item, LinkSet, Reader, Way, first_sighting, threads, walk};

/// How many of the largest files are remembered for the whole scan. More than
/// any one screen shows, so that folders further down have their own list.
const LARGEST_KEPT: usize = 1000;

/// One entry of a folder as a screen shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    pub path: PathBuf,
    /// Space on disk, as far as it has been counted.
    pub bytes: u64,
    pub is_dir: bool,
    /// Files inside, as far as they have been counted (1 for a plain file).
    pub file_count: u64,
    /// True while `bytes` may still grow: the scan has not finished here, or
    /// was stopped before it did. The size is then a lower bound.
    pub counting: bool,
    /// The cleanup rule or purge kind that covers this entry, once a
    /// [`Marker`](super::Marker) has looked.
    pub covered_by: Option<Covered>,
}

/// What one folder holds directly, from a single read of it. Files have
/// their sizes; folders do not, until a [`Live`] scan supplies them.
#[derive(Debug, Clone)]
pub struct Listing {
    pub path: PathBuf,
    pub rows: Vec<Row>,
    /// Entries that could not be read.
    pub unreadable: u64,
}

/// Reads what is directly inside `dir`. One read of one folder, so it is fast
/// however much lies below.
pub fn list(dir: &Path) -> Result<Listing> {
    list_by(dir, Way::Best)
}

fn list_by(dir: &Path, way: Way) -> Result<Listing> {
    let path = real_root(dir)?;
    let mut rows = Vec::new();
    let mut unreadable = 0;
    // A link to a folder is listed as the link it is: the reader never
    // follows one.
    Reader::new(way)
        .read(&path, |item| {
            let (name, bytes, is_dir) = match item {
                Item::Folder(name) => (name, 0, true),
                Item::Other(name, Some(facts)) => (name, facts.disk_size, false),
                Item::Other(_, None) | Item::Unreadable => {
                    unreadable += 1;
                    return;
                }
            };
            rows.push(Row {
                name: name.text(),
                path: name.path(),
                bytes,
                is_dir,
                file_count: u64::from(!is_dir),
                counting: is_dir,
                covered_by: None,
            });
        })
        .map_err(|e| crate::Error::io(format!("cannot read {}", path.display()), e))?;
    sort(&mut rows);
    Ok(Listing {
        path,
        rows,
        unreadable,
    })
}

fn sort(rows: &mut [Row]) {
    rows.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
}

/// A folder with the sizes known so far.
#[derive(Debug, Clone)]
pub struct Folder {
    pub path: PathBuf,
    pub bytes: u64,
    pub file_count: u64,
    pub dir_count: u64,
    pub unreadable: u64,
    /// True while the totals may still grow.
    pub counting: bool,
    /// Direct children, largest first.
    pub rows: Vec<Row>,
}

/// Everything counted below one folder.
#[derive(Debug, Default)]
struct Node {
    name: OsString,
    /// The folder this one is in, as an index into [`Tree::nodes`]; the
    /// root's is its own.
    parent: u32,
    bytes: u64,
    files: u64,
    dirs: u64,
    unreadable: u64,
    /// Folders directly inside, as indexes into [`Tree::nodes`].
    children: Vec<u32>,
    /// This folder's own read, if not done yet, and the folders directly
    /// inside it that are not done.
    pending: u32,
    /// This folder and every one below it have been read, so its numbers
    /// are final.
    done: bool,
}

#[derive(Debug)]
struct Tree {
    /// Every folder met so far. The root is first.
    nodes: Vec<Node>,
    largest: BinaryHeap<Reverse<(u64, PathBuf)>>,
}

impl Tree {
    fn find(&self, root: &Path, dir: &Path) -> Option<&Node> {
        let mut node = self.nodes.first()?;
        for part in dir.strip_prefix(root).ok()?.components() {
            node = self.child(node, part.as_os_str())?;
        }
        Some(node)
    }

    fn child(&self, node: &Node, name: &OsStr) -> Option<&Node> {
        node.children
            .iter()
            .map(|&id| &self.nodes[id as usize])
            .find(|child| child.name == name)
    }
}

/// A scan of one folder and everything below it, readable while it runs.
///
/// Create it, hand [`run`](Live::run) to a thread, and ask for
/// [`folder`](Live::folder) as often as the screen redraws.
#[derive(Debug)]
pub struct Live {
    root: PathBuf,
    way: Way,
    tree: Mutex<Tree>,
    files: AtomicU64,
    /// The smallest of the largest files kept, once [`LARGEST_KEPT`] are:
    /// a file no larger cannot enter, so the walk makes no path for it.
    floor: AtomicU64,
    stopped: AtomicBool,
    ended: AtomicBool,
}

impl Live {
    /// Prepares a scan of `root`. Nothing is read until [`run`](Live::run).
    pub fn new(root: &Path) -> Result<Self> {
        Self::new_by(root, Way::Best)
    }

    fn new_by(root: &Path, way: Way) -> Result<Self> {
        let root = real_root(root)?;
        Ok(Self {
            root,
            way,
            tree: Mutex::new(Tree {
                nodes: vec![Node {
                    pending: 1,
                    ..Node::default()
                }],
                largest: BinaryHeap::new(),
            }),
            files: AtomicU64::new(0),
            floor: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            ended: AtomicBool::new(false),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn files_seen(&self) -> u64 {
        self.files.load(Ordering::Relaxed)
    }

    /// Asks a running scan to end early. What it counted stays readable, with
    /// unfinished folders still marked as counting.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    pub fn was_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    /// True until [`run`](Live::run) has returned.
    pub fn is_running(&self) -> bool {
        !self.ended.load(Ordering::Relaxed)
    }

    /// Every folder was counted to the end.
    fn is_complete(&self) -> bool {
        !self.is_running() && !self.was_stopped()
    }

    fn tree(&self) -> MutexGuard<'_, Tree> {
        // The tree is only ever added to, so what a panicked writer left
        // behind is still worth showing.
        self.tree
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Walks the folder. Blocks until done or stopped; meant for a thread of
    /// its own.
    pub fn run(&self) {
        /// Marks the scan as over however `run` is left.
        struct Ended<'a>(&'a AtomicBool);
        impl Drop for Ended<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let _ended = Ended(&self.ended);

        let seen = Mutex::new(LinkSet::new());
        walk(
            threads(),
            Walked {
                path: self.root.clone(),
                tag: 0u32,
            },
            &|| self.was_stopped(),
            || Reader::new(self.way),
            |reader, folder, next| self.read(reader, folder, next, &seen),
        );
    }

    /// Reads one folder, then adds what it holds directly to it and to every
    /// folder above, in one turn of the lock.
    fn read(
        &self,
        reader: &mut Reader,
        folder: Walked<u32>,
        next: &mut Vec<Walked<u32>>,
        seen: &Mutex<LinkSet>,
    ) {
        let id = folder.tag;
        let mut inside: Vec<(OsString, PathBuf)> = Vec::new();
        let (mut bytes, mut files, mut unreadable) = (0u64, 0u64, 0u64);
        let mut large: Vec<(u64, PathBuf)> = Vec::new();
        let floor = self.floor.load(Ordering::Relaxed);
        let read = reader.read(&folder.path, |item| match item {
            Item::Folder(name) => inside.push((name.to_os_string(), name.path())),
            Item::Other(name, Some(facts)) => {
                files += 1;
                let size = if first_sighting(&facts, seen) {
                    facts.disk_size
                } else {
                    0
                };
                bytes += size;
                if size > floor || floor == 0 {
                    large.push((size, name.path()));
                }
            }
            Item::Other(_, None) | Item::Unreadable => unreadable += 1,
        });
        if read.is_err() {
            unreadable += 1;
        }
        self.files.fetch_add(files, Ordering::Relaxed);

        let mut tree = self.tree();
        let first_child = tree.nodes.len() as u32;
        let count = inside.len() as u32;
        for (offset, (name, path)) in inside.into_iter().enumerate() {
            let child = first_child + offset as u32;
            tree.nodes.push(Node {
                name,
                parent: id,
                pending: 1,
                ..Node::default()
            });
            tree.nodes[id as usize].children.push(child);
            next.push(Walked { path, tag: child });
        }
        // This folder's read is done; the folders found are not.
        tree.nodes[id as usize].pending += count;
        let mut at = id;
        loop {
            let node = &mut tree.nodes[at as usize];
            node.bytes += bytes;
            node.files += files;
            node.dirs += u64::from(count);
            node.unreadable += unreadable;
            if at == 0 {
                break;
            }
            at = node.parent;
        }
        let mut at = id;
        loop {
            let node = &mut tree.nodes[at as usize];
            node.pending -= 1;
            if node.pending > 0 {
                break;
            }
            node.done = true;
            if at == 0 {
                break;
            }
            at = node.parent;
        }

        for (size, path) in large {
            let smallest = tree.largest.peek().map_or(0, |Reverse((least, _))| *least);
            if tree.largest.len() < LARGEST_KEPT || size > smallest {
                tree.largest.push(Reverse((size, path)));
                if tree.largest.len() > LARGEST_KEPT {
                    tree.largest.pop();
                }
            }
        }
        if tree.largest.len() >= LARGEST_KEPT {
            let smallest = tree.largest.peek().map_or(0, |Reverse((least, _))| *least);
            self.floor.store(smallest.max(1), Ordering::Relaxed);
        }
    }

    /// The folder in `listing` with the sizes counted so far.
    ///
    /// A file with several hard links shows its full size on each row, while
    /// totals count it once, so rows can add up to more than the total.
    pub fn folder(&self, listing: &Listing) -> Folder {
        // Read before the tree, so a scan ending in between cannot leave a
        // row marked as final with a size that is not.
        let complete = self.is_complete();
        let tree = self.tree();
        let node = tree.find(&self.root, &listing.path);

        let known: HashMap<&OsStr, &Node> = node
            .map(|node| {
                node.children
                    .iter()
                    .map(|&id| &tree.nodes[id as usize])
                    .map(|child| (child.name.as_os_str(), child))
                    .collect()
            })
            .unwrap_or_default();

        let mut rows = listing.rows.clone();
        for row in rows.iter_mut().filter(|row| row.is_dir) {
            match row.path.file_name().and_then(|name| known.get(name)) {
                Some(child) => {
                    row.bytes = child.bytes;
                    row.file_count = child.files;
                    row.counting = !child.done;
                }
                // Not reached yet, or it appeared after the walk passed.
                None => row.counting = !complete,
            }
        }
        sort(&mut rows);

        match node {
            Some(node) => Folder {
                path: listing.path.clone(),
                bytes: node.bytes,
                file_count: node.files,
                dir_count: node.dirs,
                unreadable: node.unreadable,
                counting: !node.done,
                rows,
            },
            None => Folder {
                path: listing.path.clone(),
                bytes: rows.iter().map(|row| row.bytes).sum(),
                file_count: rows.iter().filter(|row| !row.is_dir).count() as u64,
                dir_count: rows.iter().filter(|row| row.is_dir).count() as u64,
                unreadable: listing.unreadable,
                counting: !complete,
                rows,
            },
        }
    }

    /// The largest files anywhere under `dir`, largest first, at most `limit`.
    ///
    /// The second value is false when the list may be missing files: only the
    /// largest files of the whole scan are remembered, so a folder of small
    /// files far down can have fewer of its own among them than it holds.
    pub fn largest(&self, dir: &Path, limit: usize) -> (Vec<File>, bool) {
        let tree = self.tree();
        let mut files: Vec<File> = tree
            .largest
            .iter()
            .filter(|Reverse((_, path))| path.starts_with(dir))
            .map(|Reverse((bytes, path))| File {
                path: path.clone(),
                bytes: *bytes,
            })
            .collect();
        files.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        files.truncate(limit);

        // A full list is exact: anything larger under `dir` would have been
        // remembered too. A short one is exact only if it is every file.
        let all_of_them = tree
            .find(&self.root, dir)
            .is_some_and(|node| node.files <= files.len() as u64);
        let exact = files.len() == limit || all_of_them || tree.largest.len() < LARGEST_KEPT;
        (files, exact)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::analyze::{Options, scan};
    use crate::fsutil::measure;

    fn write(path: &Path, len: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![7u8; len]).unwrap();
    }

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("big/a.bin"), 400_000);
        write(&dir.path().join("big/nested/b.bin"), 200_000);
        write(&dir.path().join("big/nested/deep/er/c.bin"), 30_000);
        write(&dir.path().join("small/d.bin"), 50_000);
        write(&dir.path().join("loose.txt"), 10);
        fs::create_dir_all(dir.path().join("empty/inner")).unwrap();
        dir
    }

    fn names(folder: &Folder) -> Vec<&str> {
        folder.rows.iter().map(|row| row.name.as_str()).collect()
    }

    #[test]
    fn lists_a_folder_before_anything_is_counted() {
        let dir = fixture();
        let live = Live::new(dir.path()).unwrap();
        let listing = list(dir.path()).unwrap();
        let folder = live.folder(&listing);

        // The file has its size already, so it leads; folders are pending.
        assert_eq!(names(&folder), ["loose.txt", "big", "empty", "small"]);
        assert!(folder.counting && live.is_running());
        for row in &folder.rows {
            assert_eq!(row.counting, row.is_dir, "{}", row.name);
        }
        assert!(folder.rows[0].bytes > 0 && folder.rows[1].bytes == 0);
    }

    #[test]
    fn a_finished_scan_agrees_with_the_one_shot_scan_at_every_level() {
        let dir = fixture();
        let live = Live::new(dir.path()).unwrap();
        live.run();
        assert!(!live.is_running() && !live.was_stopped());
        assert_eq!(live.files_seen(), 5);

        for inner in ["", "big", "big/nested", "big/nested/deep", "empty", "small"] {
            let path = live.root().join(inner);
            let folder = live.folder(&list(&path).unwrap());
            let report = scan(&path, &Options::default()).unwrap();
            assert_eq!(folder.bytes, report.total_bytes, "{inner}");
            assert_eq!(folder.file_count, report.file_count, "{inner}");
            assert_eq!(folder.dir_count, report.dir_count, "{inner}");
            assert!(!folder.counting, "{inner}");

            let rows: Vec<_> = folder.rows.iter().map(|r| (&r.name, r.bytes)).collect();
            let entries: Vec<_> = report.entries.iter().map(|e| (&e.name, e.bytes)).collect();
            assert_eq!(rows, entries, "{inner}");
            for row in &folder.rows {
                assert!(!row.counting, "{inner}/{}", row.name);
                assert_eq!(row.bytes, measure(&row.path).bytes, "{}", row.name);
            }
        }
        let top = live.folder(&list(live.root()).unwrap());
        assert_eq!(names(&top), ["big", "small", "loose.txt", "empty"]);
        assert_eq!(top.rows[0].file_count, 3);
    }

    #[test]
    fn a_stopped_scan_keeps_what_it_counted_and_says_it_is_partial() {
        let dir = fixture();
        let live = Live::new(dir.path()).unwrap();
        live.stop();
        live.run();
        assert!(!live.is_running() && live.was_stopped());

        let folder = live.folder(&list(live.root()).unwrap());
        assert!(folder.counting);
        for row in folder.rows.iter().filter(|row| row.is_dir) {
            assert!(row.counting, "{}", row.name);
        }
        // Files are sized by the listing, so they are known regardless.
        assert!(
            folder
                .rows
                .iter()
                .any(|r| r.name == "loose.txt" && !r.counting)
        );
    }

    #[test]
    fn folders_outside_the_scan_or_newer_than_it_are_still_listed() {
        let dir = fixture();
        let live = Live::new(&dir.path().join("big")).unwrap();
        live.run();

        // A folder made after the walk passed: listed, with nothing to add.
        write(&dir.path().join("big/late/x.bin"), 1_000);
        let folder = live.folder(&list(&dir.path().join("big")).unwrap());
        let late = folder.rows.iter().find(|row| row.name == "late").unwrap();
        assert_eq!((late.bytes, late.counting), (0, false));

        // Above the scanned folder there is no tree, only the listing.
        let above = live.folder(&list(dir.path()).unwrap());
        assert_eq!(above.rows.len(), 4);
        assert!(above.rows.iter().all(|row| !row.counting));
        assert_eq!(above.file_count, 1);
    }

    #[test]
    fn largest_files_are_per_folder_and_say_when_they_are_exact() {
        let dir = fixture();
        let live = Live::new(dir.path()).unwrap();
        live.run();

        let ends = |files: &[File]| -> Vec<String> {
            files
                .iter()
                .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        let (all, exact) = live.largest(live.root(), 3);
        assert_eq!(ends(&all), ["a.bin", "b.bin", "d.bin"]);
        assert!(exact);

        let (nested, exact) = live.largest(&live.root().join("big/nested"), 10);
        assert_eq!(ends(&nested), ["b.bin", "c.bin"]);
        assert!(exact);

        let (none, exact) = live.largest(&live.root().join("empty"), 10);
        assert!(none.is_empty() && exact);
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_count_once_and_links_are_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(&outside.path().join("huge.bin"), 900_000);
        write(&dir.path().join("in/orig.bin"), 300_000);
        fs::hard_link(
            dir.path().join("in/orig.bin"),
            dir.path().join("in/link.bin"),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("escape")).unwrap();

        let live = Live::new(dir.path()).unwrap();
        live.run();
        let folder = live.folder(&list(live.root()).unwrap());
        assert!(folder.bytes >= 300_000 && folder.bytes < 600_000);
        assert_eq!(folder.dir_count, 1);
        let escape = folder.rows.iter().find(|row| row.name == "escape").unwrap();
        assert!(!escape.is_dir && !escape.counting);
    }

    /// Read the bulk way or with `std` alone, the explorer shows the same
    /// listing and the same sizes in every folder of a tree holding each
    /// kind of entry. No file is linked from two folders here: which folder
    /// it counts in would depend on the threads, either way.
    #[test]
    fn the_explorer_shows_the_same_each_way() {
        use crate::fsutil::test_tree::{FOLDERS, Tree};

        let tree = Tree::new(false);
        let shown = |way| {
            let live = Live::new_by(&tree.root, way).unwrap();
            live.run();
            let mut out: Vec<String> = FOLDERS
                .iter()
                .map(|folder| match list_by(&tree.root.join(folder), way) {
                    Ok(listing) => format!("{folder}: {:?}", live.folder(&listing)),
                    Err(e) => format!("{folder}: {e}"),
                })
                .collect();
            let (largest, exact) = live.largest(live.root(), 10);
            let largest: Vec<_> = largest.iter().map(|f| (&f.path, f.bytes)).collect();
            out.push(format!("{largest:?} {exact} {}", live.files_seen()));
            out
        };
        let best = shown(Way::Best);
        assert_eq!(best, shown(Way::Std));
        assert!(best[0].contains("rows: ["), "{}", best[0]);
    }

    #[test]
    fn rejects_missing_and_non_directory_roots() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("file.txt"), 1);
        assert!(matches!(
            Live::new(&dir.path().join("nope")),
            Err(crate::Error::NotFound(_))
        ));
        assert!(matches!(
            list(&dir.path().join("file.txt")),
            Err(crate::Error::NotADirectory(_))
        ));
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_is_listed_and_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(&outside.path().join("huge.bin"), 900_000);
        write(&dir.path().join("in/orig.bin"), 300_000);
        crate::env::link_folder(outside.path(), dir.path().join("escape")).unwrap();

        let report = scan(dir.path(), &Options::default()).unwrap();
        assert!((300_000..600_000).contains(&report.total_bytes));
        let live = Live::new(dir.path()).unwrap();
        live.run();
        let folder = live.folder(&list(live.root()).unwrap());
        assert!((300_000..600_000).contains(&folder.bytes));
        assert_eq!(folder.dir_count, 1);
        let escape = folder.rows.iter().find(|row| row.name == "escape").unwrap();
        assert!(!escape.is_dir && !escape.counting);
    }
}
