//! Disk usage analysis. Read-only: nothing in this module modifies the filesystem.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

mod live;
mod marks;
mod saved;
mod tree;

pub use live::{Folder, Listing, Live, Row, list};
pub use marks::{Command, Covered, Marker};
pub(crate) use saved::forget as forget_in;

/// Forgets every saved result of `analyze`. Everything that moves files
/// through the holding does this itself; a caller that moves files another
/// way (the desktop app's Finder step for an app installed for all users)
/// calls this after, so a saved result is never older than what it saw.
pub fn forget_saved(env: &crate::Env) {
    forget_in(&env.data_dir());
}
pub use saved::{KEPT_FOR, QUICK_FOR, Rescan, Scanned, saved_file, scan_or_saved};
pub use tree::tree_files;

use crate::fsutil::{Folder as Walked, Item, LinkSet, Reader, Way, first_sighting, threads, walk};
use crate::{Error, Result};

#[derive(Debug, Clone)]
pub struct Options {
    /// How many of the largest individual files to report.
    pub top_files: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self { top_files: 10 }
    }
}

// Read back as well as written: a report is kept for a few minutes by
// `saved`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub root: PathBuf,
    /// Space occupied on disk. Hard-linked files are counted once and symlinks
    /// are not followed.
    pub total_bytes: u64,
    pub file_count: u64,
    pub dir_count: u64,
    /// Entries that could not be read, usually because of permissions.
    pub unreadable: u64,
    /// Direct children of `root`, largest first.
    pub entries: Vec<Entry>,
    /// Largest individual files anywhere under `root`, largest first.
    pub largest_files: Vec<File>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub is_dir: bool,
    /// Files contained in this entry (1 for a plain file).
    pub file_count: u64,
    /// The cleanup rule or purge kind that covers this entry, once a
    /// [`Marker`] has looked. Covered is not the same as "would be removed
    /// now": the command's own preview says that. Never read back: a saved
    /// report is marked again each time it is used.
    #[serde(skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub covered_by: Option<Covered>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct File {
    pub path: PathBuf,
    pub bytes: u64,
}

/// Shared between a running scan and whoever is waiting on it, so a UI can
/// show progress and stop a scan the user no longer wants.
#[derive(Debug, Default)]
pub struct Progress {
    files: AtomicU64,
    cancelled: AtomicBool,
}

impl Progress {
    pub fn files_seen(&self) -> u64 {
        self.files.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// Checks that `root` is a folder that can be scanned and returns its real path.
pub(crate) fn real_root(root: &Path) -> Result<PathBuf> {
    let real = crate::env::real_path(root).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Error::NotFound(root.to_path_buf()),
        _ => Error::io(format!("cannot open {}", root.display()), e),
    })?;
    if !real.is_dir() {
        return Err(Error::NotADirectory(real));
    }
    Ok(real)
}

/// Walks `root` and reports how much space each direct child occupies.
pub fn scan(root: &Path, options: &Options) -> Result<Report> {
    scan_with_progress(root, options, &Progress::default())
}

/// Like [`scan`], but reports progress and returns [`Error::Cancelled`] soon
/// after [`Progress::cancel`] is called.
pub fn scan_with_progress(root: &Path, options: &Options, progress: &Progress) -> Result<Report> {
    scan_by(root, options, progress, Way::Best)
}

fn scan_by(root: &Path, options: &Options, progress: &Progress, way: Way) -> Result<Report> {
    scan_into(root, options, progress, way, None)
}

/// Where a folder is in the walk.
struct Tag {
    /// The root's child it is in, as an index into `Part::entries` of the
    /// part that read the root; the root has none.
    top: Option<u32>,
    /// Its id in the tree being saved, and its parent's; 0 when none is.
    id: u32,
    parent: u32,
    /// Its id in the base tree of a quick rescan, when the base has it.
    old: Option<u32>,
    /// Queued from the base's names by a folder that was not read again:
    /// it must still be there, as a folder.
    saved: bool,
}

/// A scan, writing its folder tree into `sink` when there is one. The
/// report is the same either way.
fn scan_into(
    root: &Path,
    options: &Options,
    progress: &Progress,
    way: Way,
    sink: Option<&tree::Sink>,
) -> Result<Report> {
    walk_into(root, options, progress, way, sink, None, threads()).map(|(report, _)| report)
}

/// What a walk counted besides the report: for a quick rescan, how many
/// folders it took from the base and how many it read, and the hard-linked
/// files it must answer for afterwards.
#[derive(Default)]
struct Tally {
    reused: u64,
    read: u64,
    sightings: Vec<tree::Sighting>,
}

/// The walk behind [`scan_into`], and behind a quick rescan when `quick`
/// is given: then each folder but the root is looked at first, and one the
/// base may answer for is taken from it rather than read.
fn walk_into(
    root: &Path,
    options: &Options,
    progress: &Progress,
    way: Way,
    sink: Option<&tree::Sink>,
    quick: Option<&tree::Quick<'_>>,
    threads: usize,
) -> Result<(Report, Tally)> {
    let root = real_root(root)?;
    let seen = Mutex::new(LinkSet::new());
    let top_files = options.top_files;
    let stopped = || progress.is_cancelled() || quick.is_some_and(tree::Quick::stopped);

    let parts = walk(
        threads,
        Walked {
            path: root.clone(),
            tag: Tag {
                top: None,
                id: 0,
                parent: 0,
                old: quick.map(|_| 0),
                saved: false,
            },
        },
        &stopped,
        || {
            (
                Reader::new(way),
                Part::default(),
                sink.map(tree::Taking::new),
            )
        },
        |(reader, part, taking): &mut (Reader, Part, Option<tree::Taking>),
         folder: Walked<Tag>,
         next| {
            // A quick rescan looks at every folder's own details first: they
            // decide whether it is read, and they are what its record keeps.
            let looked = quick.map(|quick| {
                let meta = folder.path.symlink_metadata();
                if folder.tag.saved && !meta.as_ref().is_ok_and(fs::Metadata::is_dir) {
                    quick.fail("a folder the tree holds is gone or is no longer a folder");
                }
                (quick, meta.ok())
            });
            if let Some((quick, meta)) = &looked {
                if quick.stopped() {
                    return;
                }
                if let (Some(top), Some(old), Some(meta)) = (folder.tag.top, folder.tag.old, meta)
                    && quick.reusable(old, meta)
                {
                    let mut reused = tree::Reused {
                        part,
                        taking: taking.as_mut(),
                        next,
                        seen: &seen,
                        top_files,
                        progress: &progress.files,
                    };
                    quick.reuse(&mut reused, &folder.path, &folder.tag, top, old);
                    return;
                }
                part.read += 1;
            }
            if let Some(taking) = taking.as_mut() {
                match &looked {
                    Some((_, meta)) => taking.begin_with(
                        &folder.path,
                        meta.as_ref(),
                        folder.tag.id,
                        folder.tag.parent,
                    ),
                    None => taking.begin(&folder.path, folder.tag.id, folder.tag.parent),
                }
            }
            let mut files = 0;
            let read = reader.read(&folder.path, |item| {
                let (name, is_dir) = match &item {
                    Item::Folder(name) => (name, true),
                    Item::Other(name, _) => (name, false),
                    Item::Unreadable => {
                        part.unreadable += 1;
                        if let Some(taking) = taking.as_mut() {
                            taking.unreadable();
                        }
                        return;
                    }
                };
                let top = match folder.tag.top {
                    Some(top) => top,
                    None => {
                        let name = name.to_os_string();
                        part.entries.push(Entry {
                            name: name.to_string_lossy().into_owned(),
                            path: root.join(&name),
                            bytes: 0,
                            is_dir,
                            file_count: 0,
                            covered_by: None,
                        });
                        (part.entries.len() - 1) as u32
                    }
                };
                let (name, facts) = match item {
                    Item::Folder(name) => {
                        part.dir_count += 1;
                        let id = taking.as_mut().map_or(0, tree::Taking::child);
                        let old = quick.and_then(|quick| quick.old_child(folder.tag.old, &name));
                        next.push(Walked {
                            path: name.path(),
                            tag: Tag {
                                top: Some(top),
                                id,
                                parent: folder.tag.id,
                                old,
                                saved: false,
                            },
                        });
                        return;
                    }
                    Item::Other(name, Some(facts)) => (name, facts),
                    Item::Other(_, None) | Item::Unreadable => {
                        part.unreadable += 1;
                        if let Some(taking) = taking.as_mut() {
                            taking.unreadable();
                        }
                        return;
                    }
                };
                files += 1;
                if let Some(taking) = taking.as_mut() {
                    taking.file(&name, &facts);
                }
                if let Some(quick) = quick
                    && let Some(sighting) = quick.sighting(&name, &facts)
                {
                    part.sightings.push(sighting);
                }
                let counted = part.top(top);
                counted.1 += 1;
                if !first_sighting(&facts, &seen) {
                    return;
                }
                let bytes = facts.disk_size;
                part.top(top).0 += bytes;
                part.total_bytes += bytes;
                // A file's path is made only when it may enter the largest.
                // A tie with the smallest kept goes in too, so the path
                // decides it, whatever order the walk handed the two over in.
                if part.may_enter(bytes, top_files) {
                    keep_largest(&mut part.largest, (bytes, name.path()), top_files);
                }
            });
            if let Some(taking) = taking.as_mut() {
                taking.end(read.is_ok());
            }
            if read.is_err() {
                part.unreadable += 1;
                return;
            }
            part.file_count += files;
            progress.files.fetch_add(files, Ordering::Relaxed);
        },
    );
    // A stopped walk saves nothing: what was written goes with the sink.
    if progress.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let mut tally = Tally::default();
    let parts: Vec<Part> = parts
        .into_iter()
        .map(|(_, mut part, taking)| {
            if let (Some(sink), Some(taking)) = (sink, taking) {
                sink.close(taking);
            }
            tally.reused += part.reused;
            tally.read += part.read;
            tally.sightings.append(&mut part.sightings);
            part
        })
        .collect();

    let mut report = Report {
        root,
        total_bytes: 0,
        file_count: 0,
        dir_count: 0,
        unreadable: 0,
        entries: Vec::new(),
        largest_files: Vec::new(),
    };
    let mut largest = BinaryHeap::new();
    let mut tops: Vec<(u64, u64)> = Vec::new();
    for part in parts {
        report.total_bytes += part.total_bytes;
        report.file_count += part.file_count;
        report.dir_count += part.dir_count;
        report.unreadable += part.unreadable;
        if !part.entries.is_empty() {
            report.entries = part.entries;
        }
        if tops.len() < part.tops.len() {
            tops.resize(part.tops.len(), (0, 0));
        }
        for (sum, (bytes, files)) in tops.iter_mut().zip(part.tops) {
            sum.0 += bytes;
            sum.1 += files;
        }
        for Reverse(file) in part.largest {
            keep_largest(&mut largest, file, top_files);
        }
    }
    for (entry, (bytes, files)) in report.entries.iter_mut().zip(tops) {
        entry.bytes = bytes;
        entry.file_count = files;
    }

    report
        .entries
        .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    report.largest_files = largest
        .into_sorted_vec()
        .into_iter()
        .map(|Reverse((bytes, path))| File { path, bytes })
        .collect();

    Ok((report, tally))
}

/// What one thread of a [`scan`] counted.
#[derive(Default)]
struct Part {
    /// The root's children, filled by the one part that read the root.
    entries: Vec<Entry>,
    /// Bytes and files counted for each of the root's children, by index.
    tops: Vec<(u64, u64)>,
    total_bytes: u64,
    file_count: u64,
    dir_count: u64,
    unreadable: u64,
    largest: BinaryHeap<Reverse<(u64, PathBuf)>>,
    /// Of a quick rescan: folders taken from the base, folders read, and
    /// the hard-linked files met that the base may also hold.
    reused: u64,
    read: u64,
    sightings: Vec<tree::Sighting>,
}

impl Part {
    /// Whether a file this size may enter the largest kept: while there is
    /// room, or when it is at least the smallest kept.
    fn may_enter(&self, bytes: u64, top_files: usize) -> bool {
        let smallest_kept = self.largest.peek().map(|Reverse((kept, _))| *kept);
        let enters =
            self.largest.len() < top_files || smallest_kept.is_some_and(|kept| bytes >= kept);
        top_files > 0 && enters
    }

    fn top(&mut self, index: u32) -> &mut (u64, u64) {
        let index = index as usize;
        if self.tops.len() <= index {
            self.tops.resize(index + 1, (0, 0));
        }
        &mut self.tops[index]
    }
}

/// Keeps the `most` largest files, by size and then by path, so which of
/// two files of the same size is kept never depends on the walk's order.
fn keep_largest(
    largest: &mut BinaryHeap<Reverse<(u64, PathBuf)>>,
    file: (u64, PathBuf),
    most: usize,
) {
    largest.push(Reverse(file));
    if largest.len() > most {
        largest.pop();
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn write(path: &Path, len: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![7u8; len]).unwrap();
    }

    #[test]
    fn ranks_children_by_size() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("big/a.bin"), 400_000);
        write(&dir.path().join("big/nested/b.bin"), 200_000);
        write(&dir.path().join("small/c.bin"), 50_000);
        write(&dir.path().join("loose.txt"), 10);
        fs::create_dir(dir.path().join("empty")).unwrap();

        let report = scan(dir.path(), &Options { top_files: 2 }).unwrap();

        assert_eq!(report.file_count, 4);
        assert_eq!(report.dir_count, 4);
        assert_eq!(report.unreadable, 0);
        let names: Vec<&str> = report.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["big", "small", "loose.txt", "empty"]);
        assert!(report.entries[0].is_dir);
        assert_eq!(report.entries[0].file_count, 2);
        assert!(!report.entries[2].is_dir);
        assert!(report.entries[0].bytes >= 600_000);
        assert_eq!(
            report.total_bytes,
            report.entries.iter().map(|e| e.bytes).sum::<u64>()
        );

        assert_eq!(report.largest_files.len(), 2);
        assert!(report.largest_files[0].path.ends_with("big/a.bin"));
        assert!(report.largest_files[1].path.ends_with("big/nested/b.bin"));
    }

    #[test]
    fn of_files_the_same_size_the_largest_kept_are_the_same_every_time() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c", "d", "e", "f"] {
            write(&dir.path().join(name).join("same.bin"), 40_000);
        }
        let kept = |report: Report| -> Vec<PathBuf> {
            report
                .largest_files
                .into_iter()
                .map(|file| file.path)
                .collect()
        };
        let first = kept(scan(dir.path(), &Options { top_files: 2 }).unwrap());
        assert_eq!(first.len(), 2);
        for _ in 0..20 {
            assert_eq!(
                kept(scan(dir.path(), &Options { top_files: 2 }).unwrap()),
                first
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn counts_hard_links_once_and_ignores_symlink_targets() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        write(&outside.path().join("huge.bin"), 900_000);
        write(&dir.path().join("orig.bin"), 300_000);
        fs::hard_link(dir.path().join("orig.bin"), dir.path().join("link.bin")).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("escape")).unwrap();

        let report = scan(dir.path(), &Options::default()).unwrap();

        assert!(report.total_bytes >= 300_000);
        assert!(report.total_bytes < 600_000, "got {}", report.total_bytes);
    }

    /// A folder the system will not list is counted, in the scan and in the
    /// explorer alike, so its sizes read as a lower bound.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_read_is_counted_as_unreadable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("open/a.bin"), 10);
        write(&dir.path().join("shut/b.bin"), 10);
        let shut = dir.path().join("shut");
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads every folder whatever its mode, so there is nothing to see.
        let refused = fs::read_dir(&shut).is_err();

        let report = scan(dir.path(), &Options::default());
        let live = Live::new(dir.path()).unwrap();
        live.run();
        let folder = live.folder(&list(live.root()).unwrap());
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o755)).unwrap();

        if !refused {
            return;
        }
        let report = report.unwrap();
        assert_eq!(
            (report.unreadable, report.file_count, report.dir_count),
            (1, 1, 2)
        );
        assert_eq!(
            (folder.unreadable, folder.file_count, folder.dir_count),
            (1, 1, 2)
        );
    }

    /// Read the bulk way or with `std` alone, a scan says the same of every
    /// folder of a tree holding each kind of entry.
    #[test]
    fn a_scan_gives_the_same_report_each_way() {
        use crate::fsutil::Way;
        use crate::fsutil::test_tree::{FOLDERS, Tree};

        let tree = Tree::new(true);
        let options = Options { top_files: 10 };
        let report = |path: &Path, way| {
            scan_by(path, &options, &Progress::default(), way)
                .map(|report| serde_json::to_value(report).unwrap())
                .map_err(|e| e.to_string())
        };
        for folder in FOLDERS {
            let path = tree.root.join(folder);
            assert_eq!(
                report(&path, Way::Best),
                report(&path, Way::Std),
                "{folder}"
            );
        }
        let whole = report(&tree.root, Way::Best).unwrap();
        assert!(whole["file_count"].as_u64().unwrap() > 5000);
        assert_eq!(whole["largest_files"].as_array().unwrap().len(), 10);
    }

    #[test]
    fn reports_progress_and_honours_cancel() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("a/one.bin"), 10);
        write(&dir.path().join("b/two.bin"), 10);

        let progress = Progress::default();
        scan_with_progress(dir.path(), &Options::default(), &progress).unwrap();
        assert_eq!(progress.files_seen(), 2);

        let cancelled = Progress::default();
        cancelled.cancel();
        assert!(matches!(
            scan_with_progress(dir.path(), &Options::default(), &cancelled),
            Err(Error::Cancelled)
        ));
    }

    #[test]
    fn rejects_missing_and_non_directory_roots() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("file.txt"), 1);

        assert!(matches!(
            scan(&dir.path().join("nope"), &Options::default()),
            Err(Error::NotFound(_))
        ));
        assert!(matches!(
            scan(&dir.path().join("file.txt"), &Options::default()),
            Err(Error::NotADirectory(_))
        ));
    }
}
