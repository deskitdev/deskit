//! Disk usage analysis. Read-only: nothing in this module modifies the filesystem.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use jwalk::{Parallelism, WalkDir};
use serde::Serialize;

mod live;
mod marks;

pub use live::{Folder, Listing, Live, Row, list};
pub use marks::{Command, Covered, Marker};

use crate::fsutil::{disk_size, first_sighting};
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

#[derive(Debug, Clone, Serialize)]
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

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub is_dir: bool,
    /// Files contained in this entry (1 for a plain file).
    pub file_count: u64,
    /// The cleanup rule or purge kind that covers this entry, once a
    /// [`Marker`] has looked. Covered is not the same as "would be removed
    /// now": the command's own preview says that.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub covered_by: Option<Covered>,
}

#[derive(Debug, Clone, Serialize)]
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

/// How many threads read folders at once. A scan of a whole home folder with
/// every core busy leaves the machine hard to use, and past a handful of
/// threads the disk, not the processor, sets the pace.
pub(crate) fn threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    (cores / 2).clamp(1, 6)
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
    let root = real_root(root)?;

    let mut children: HashMap<PathBuf, Entry> = HashMap::new();
    let mut largest: BinaryHeap<Reverse<(u64, PathBuf)>> = BinaryHeap::new();
    let mut seen_links = HashSet::new();
    let mut report = Report {
        root: root.clone(),
        total_bytes: 0,
        file_count: 0,
        dir_count: 0,
        unreadable: 0,
        entries: Vec::new(),
        largest_files: Vec::new(),
    };

    let walker = WalkDir::new(&root)
        .skip_hidden(false)
        .follow_links(false)
        .parallelism(Parallelism::RayonNewPool(threads()))
        .sort(false);

    for item in walker {
        if progress.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let Ok(item) = item else {
            report.unreadable += 1;
            continue;
        };
        if item.depth == 0 {
            continue;
        }

        let path = item.path();
        let is_dir = item.file_type.is_dir();
        let Some(top_name) = path
            .strip_prefix(&root)
            .ok()
            .and_then(|rel| rel.components().next())
        else {
            continue;
        };
        let child = children
            .entry(PathBuf::from(top_name.as_os_str()))
            .or_insert_with_key(|name| Entry {
                name: name.to_string_lossy().into_owned(),
                path: root.join(name),
                bytes: 0,
                is_dir: false,
                file_count: 0,
                covered_by: None,
            });
        if item.depth == 1 {
            child.is_dir = is_dir;
        }

        if is_dir {
            report.dir_count += 1;
            continue;
        }

        let Ok(meta) = item.metadata() else {
            report.unreadable += 1;
            continue;
        };
        report.file_count += 1;
        progress.files.fetch_add(1, Ordering::Relaxed);
        child.file_count += 1;

        if !first_sighting(&meta, &mut seen_links) {
            continue;
        }
        let bytes = disk_size(&meta);
        report.total_bytes += bytes;
        child.bytes += bytes;

        if options.top_files > 0 {
            largest.push(Reverse((bytes, path)));
            if largest.len() > options.top_files {
                largest.pop();
            }
        }
    }

    report.entries = children.into_values().collect();
    report
        .entries
        .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    report.largest_files = largest
        .into_sorted_vec()
        .into_iter()
        .map(|Reverse((bytes, path))| File { path, bytes })
        .collect();

    Ok(report)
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
