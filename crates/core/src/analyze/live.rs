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
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use jwalk::{Parallelism, WalkDirGeneric};

use super::{Covered, File, real_root, threads};
use crate::Result;
use crate::fsutil::{LinkSet, disk_size, first_sighting};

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
    let path = real_root(dir)?;
    let entries = std::fs::read_dir(&path)
        .map_err(|e| crate::Error::io(format!("cannot read {}", path.display()), e))?;
    let mut rows = Vec::new();
    let mut unreadable = 0;
    for entry in entries {
        // Neither call follows a symbolic link, so a link to a folder is
        // listed as the link it is.
        let Ok(entry) = entry else {
            unreadable += 1;
            continue;
        };
        let Ok(kind) = entry.file_type() else {
            unreadable += 1;
            continue;
        };
        let is_dir = kind.is_dir();
        let bytes = if is_dir {
            0
        } else {
            match entry.metadata() {
                Ok(meta) => disk_size(&meta),
                Err(_) => {
                    unreadable += 1;
                    continue;
                }
            }
        };
        rows.push(Row {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: entry.path(),
            bytes,
            is_dir,
            file_count: u64::from(!is_dir),
            counting: is_dir,
            covered_by: None,
        });
    }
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
    bytes: u64,
    files: u64,
    dirs: u64,
    unreadable: u64,
    /// Folders directly inside, as indexes into [`Tree::nodes`].
    children: Vec<u32>,
    /// The walk has left this folder, so its numbers are final.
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
    tree: Mutex<Tree>,
    files: AtomicU64,
    stopped: Arc<AtomicBool>,
    ended: AtomicBool,
}

impl Live {
    /// Prepares a scan of `root`. Nothing is read until [`run`](Live::run).
    pub fn new(root: &Path) -> Result<Self> {
        let root = real_root(root)?;
        Ok(Self {
            root,
            tree: Mutex::new(Tree {
                nodes: vec![Node::default()],
                largest: BinaryHeap::new(),
            }),
            files: AtomicU64::new(0),
            stopped: Arc::new(AtomicBool::new(false)),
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

        let stopped = Arc::clone(&self.stopped);
        let walker = WalkDirGeneric::<((), Option<Metadata>)>::new(&self.root)
            .skip_hidden(false)
            .follow_links(false)
            .parallelism(Parallelism::RayonNewPool(threads()))
            .sort(false)
            // Runs on the reading threads, so file details are fetched side
            // by side there and not one at a time by the loop below.
            .process_read_dir(move |_, _, _, children| {
                if stopped.load(Ordering::Relaxed) {
                    children.clear();
                    return;
                }
                for child in children.iter_mut().flatten() {
                    if !child.file_type.is_dir() {
                        child.client_state = child.metadata().ok();
                    }
                }
            });

        let mut seen = LinkSet::new();
        // The folders the walk is inside, outermost first. Entries arrive
        // parent first and a folder's contents before its next sibling, so
        // an entry's depth says which of these it belongs to.
        let mut inside: Vec<u32> = vec![0];
        for item in walker {
            if self.was_stopped() {
                return;
            }
            let mut tree = self.tree();
            let item = match item {
                Ok(item) => item,
                Err(err) => {
                    let depth = err.depth().clamp(1, inside.len());
                    for &id in &inside[..depth] {
                        tree.nodes[id as usize].unreadable += 1;
                    }
                    continue;
                }
            };
            let depth = item.depth;
            if depth == 0 {
                continue;
            }
            while inside.len() > depth {
                if let Some(left) = inside.pop() {
                    tree.nodes[left as usize].done = true;
                }
            }
            if inside.len() < depth {
                // Would mean an entry arrived before its parent, which the
                // walker does not do. Counting it in the wrong place would be
                // worse than not counting it.
                continue;
            }

            if item.file_type.is_dir() {
                let id = tree.nodes.len() as u32;
                tree.nodes.push(Node {
                    name: item.file_name.clone(),
                    ..Node::default()
                });
                let parent = inside[depth - 1] as usize;
                tree.nodes[parent].children.push(id);
                for &above in &inside {
                    tree.nodes[above as usize].dirs += 1;
                }
                inside.push(id);
                continue;
            }

            let Some(meta) = &item.client_state else {
                for &above in &inside {
                    tree.nodes[above as usize].unreadable += 1;
                }
                continue;
            };
            self.files.fetch_add(1, Ordering::Relaxed);
            let bytes = if first_sighting(meta, &mut seen) {
                disk_size(meta)
            } else {
                0
            };
            for &above in &inside {
                let node = &mut tree.nodes[above as usize];
                node.files += 1;
                node.bytes += bytes;
            }

            let smallest = tree.largest.peek().map_or(0, |Reverse((least, _))| *least);
            if tree.largest.len() < LARGEST_KEPT || bytes > smallest {
                tree.largest.push(Reverse((bytes, item.path())));
                if tree.largest.len() > LARGEST_KEPT {
                    tree.largest.pop();
                }
            }
        }

        // A stop can also end the walk by drying it up, without the loop
        // above seeing it. The folders still open were not finished then.
        if self.was_stopped() {
            return;
        }
        let mut tree = self.tree();
        for id in inside {
            tree.nodes[id as usize].done = true;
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
}
