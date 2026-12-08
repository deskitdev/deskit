//! A full scan's tree against the folder it was made of, read again with
//! `std` alone. Made-up folders under a temporary home by its real path;
//! `now` is the real time an hour on, so the folders made here are settled
//! whatever the clock's granule.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::*;
use crate::analyze::{Options, Progress, Report, real_root};
use crate::env::{real_path, set_modified};

pub(super) struct Home {
    _dir: tempfile::TempDir,
    pub(super) path: PathBuf,
}

pub(super) const ANY: Limits = Limits {
    min_folders: 0,
    cap: CAP,
};

pub(super) fn later() -> SystemTime {
    SystemTime::now() + Duration::from_secs(3600)
}

impl Home {
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = real_path(dir.path()).unwrap();
        Self { _dir: dir, path }
    }

    pub(super) fn env(&self) -> Env {
        Env::new(&self.path)
    }

    pub(super) fn data(&self) -> PathBuf {
        self.env().data_dir()
    }

    pub(super) fn file(&self, relative: &str, len: usize) -> PathBuf {
        let path = self.path.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![7u8; len]).unwrap();
        path
    }

    pub(super) fn dir(&self, relative: &str) -> PathBuf {
        let path = self.path.join(relative);
        fs::create_dir_all(&path).unwrap();
        path
    }

    pub(super) fn try_save(
        &self,
        root: &Path,
        top: usize,
        now: SystemTime,
        limits: Limits,
    ) -> Report {
        let options = Options { top_files: top };
        let root = real_root(root).unwrap();
        scan_and_save(
            &self.env(),
            &root,
            &options,
            now,
            &limits,
            &Progress::default(),
        )
        .unwrap()
    }

    pub(super) fn save(&self, root: &Path) -> Report {
        self.try_save(root, 10, later(), ANY)
    }

    pub(super) fn tree(&self, root: &Path) -> Option<Tree> {
        Tree::find(&self.data(), &real_root(root).unwrap())
    }

    /// Everything in Deskit's folder, by name.
    pub(super) fn kept(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.data()) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

/// One folder as `std` reads it.
#[derive(Debug, Default)]
struct Expected {
    readable: bool,
    files: u64,
    single: u64,
    links: Vec<(u64, u64)>,
    folders: Vec<Vec<u8>>,
}

/// Every folder under `root` as `std` reads it, and every file's size and
/// path.
fn read_all(root: &Path) -> (HashMap<PathBuf, Expected>, Vec<(u64, PathBuf)>) {
    let mut folders = HashMap::new();
    let mut files = Vec::new();
    let mut queue = vec![root.to_path_buf()];
    while let Some(dir) = queue.pop() {
        let mut expected = Expected::default();
        if let Ok(entries) = fs::read_dir(&dir) {
            expected.readable = true;
            for entry in entries {
                let path = entry.unwrap().path();
                let meta = path.symlink_metadata().unwrap();
                if meta.is_dir() {
                    expected
                        .folders
                        .push(path.file_name().unwrap().as_encoded_bytes().to_vec());
                    queue.push(path);
                    continue;
                }
                let size = meta.blocks() * 512;
                expected.files += 1;
                if meta.nlink() > 1 {
                    expected.links.push((meta.ino(), size));
                } else {
                    expected.single += size;
                }
                files.push((size, path));
            }
        }
        expected.links.sort_unstable();
        expected.folders.sort();
        folders.insert(dir, expected);
    }
    files.sort_by_key(|(size, _)| std::cmp::Reverse(*size));
    (folders, files)
}

#[test]
fn a_full_scan_s_tree_describes_every_folder_exactly() {
    let home = Home::new();
    let outside = home.file("outside/huge.bin", 900_000);
    home.file("work/a/one.bin", 10_000);
    home.file("work/a/b/two.bin", 50_000);
    home.dir("work/a/b/c");
    home.file("work/café 東京/ü.txt", 10);
    home.file("work/with spaces/x y.bin", 3000);
    home.file(&format!("work/{}/f", "n".repeat(200)), 20);
    // Hard links within one folder and across two.
    let orig = home.file("work/a/orig.bin", 30_000);
    fs::hard_link(&orig, home.path.join("work/a/same.bin")).unwrap();
    fs::hard_link(&orig, home.path.join("work/a/b/link.bin")).unwrap();
    symlink(
        outside.parent().unwrap(),
        home.path.join("work/a/to-folder"),
    )
    .unwrap();
    symlink(&outside, home.path.join("work/to-file")).unwrap();
    let shut = home.file("work/shut/hidden.bin", 10);
    let shut = shut.parent().unwrap();
    fs::set_permissions(shut, fs::Permissions::from_mode(0o000)).unwrap();

    let work = home.path.join("work");
    let report = home.save(&work);
    let (mut expected, files) = read_all(&work);
    fs::set_permissions(shut, fs::Permissions::from_mode(0o755)).unwrap();
    let tree = home.tree(&work).expect("a tree");

    assert_eq!(tree.root(), work);
    assert_eq!(tree.len() as u64, report.dir_count + 1);
    for id in 0..tree.len() as u32 {
        let path = tree.path(id).unwrap();
        let want = expected.remove(&path).unwrap_or_else(|| panic!("{path:?}"));
        let saved = tree.folder(id);
        assert_eq!(u64::from(saved.files), want.files, "{path:?}");
        assert_eq!(saved.bytes_single, want.single, "{path:?}");
        assert_eq!(tree.links(id).unwrap(), want.links, "{path:?}");
        let children: Vec<Vec<u8>> = tree
            .children(id)
            .iter()
            .map(|child| tree.name(*child).to_vec())
            .collect();
        assert_eq!(children, want.folders, "{path:?}");
        assert_eq!(saved.unreadable, u32::from(!want.readable), "{path:?}");
        assert_eq!(saved.flags & UNREAD != 0, !want.readable, "{path:?}");
        assert_eq!(saved.flags & OTHER_DEV, 0);
    }
    assert!(expected.is_empty(), "{:?}", expected.keys());

    // The tree adds up to the report, hard links counted once.
    let mut linked = HashMap::new();
    let (mut sum_files, mut sum_single, mut sum_unreadable) = (0, 0, 0);
    for id in 0..tree.len() as u32 {
        let saved = tree.folder(id);
        sum_files += u64::from(saved.files);
        sum_single += saved.bytes_single;
        sum_unreadable += u64::from(saved.unreadable);
        linked.extend(tree.links(id).unwrap());
    }
    assert_eq!(sum_files, report.file_count);
    assert_eq!(sum_unreadable, report.unreadable);
    assert_eq!(
        sum_single + linked.values().sum::<u64>(),
        report.total_bytes
    );
    let totals = &tree.trailer().totals;
    assert_eq!(
        (totals.files, totals.dirs, totals.unreadable, totals.bytes),
        (
            report.file_count,
            report.dir_count,
            report.unreadable,
            report.total_bytes
        )
    );

    // Every file is listed among the largest (there are fewer than kept),
    // each at its own place with its own size.
    assert_eq!(tree.trailer().floor, None);
    let sizes: Vec<u64> = tree.largest().iter().map(|big| big.bytes).collect();
    assert_eq!(
        sizes,
        files.iter().map(|(size, _)| *size).collect::<Vec<_>>()
    );
    for big in tree.largest() {
        let path = tree
            .path(big.folder)
            .unwrap()
            .join(super::format::path_of(&big.name).unwrap());
        let meta = path.symlink_metadata().unwrap();
        assert_eq!(meta.blocks() * 512, big.bytes, "{path:?}");
        assert_eq!(big.ino, (meta.nlink() > 1).then(|| meta.ino()), "{path:?}");
        assert!(big.modified_ns.is_some());
    }
}

#[test]
fn the_largest_kept_are_the_true_largest_and_the_floor_bounds_the_rest() {
    let home = Home::new();
    for i in 0..4200 {
        home.file(&format!("work/many/{}/f{i}", i % 7), 1);
    }
    for i in 0..20 {
        home.file(&format!("work/big/{i}.bin"), 5000 + i * 4096);
    }
    let work = home.path.join("work");
    let (_, files) = read_all(&work);
    let sizes: Vec<u64> = files.iter().map(|(size, _)| *size).collect();

    home.save(&work);
    let tree = home.tree(&work).unwrap();
    let kept: Vec<u64> = tree.largest().iter().map(|big| big.bytes).collect();
    assert_eq!(kept, sizes[..LARGEST]);
    assert_eq!(tree.trailer().kept, LARGEST as u32);
    assert_eq!(tree.trailer().floor, Some(sizes[LARGEST]));

    // Asked for more than are kept by default, that many are kept.
    home.try_save(&work, 5000, later(), ANY);
    let tree = home.tree(&work).unwrap();
    assert_eq!(tree.largest().len(), sizes.len());
    assert_eq!(tree.trailer().floor, None);
}

/// The details of a folder as a time: its later of modified and changed.
fn latest_time(path: &Path) -> SystemTime {
    let meta = path.symlink_metadata().unwrap();
    let at = |secs: i64, nanos: i64| UNIX_EPOCH + Duration::new(secs as u64, nanos as u32);
    at(meta.mtime(), meta.mtime_nsec()).max(at(meta.ctime(), meta.ctime_nsec()))
}

#[test]
fn a_folder_is_settled_only_well_before_now_and_marked_when_written_in_place() {
    let home = Home::new();
    let quiet = home.file("work/quiet/f", 10);
    let written = home.file("work/written/f", 10);
    let fresh = home.dir("work/fresh");
    let shut = home.dir("work/shut");
    let work = home.path.join("work");
    let base = SystemTime::now() - Duration::from_secs(86_400);
    set_modified(&quiet, base);
    set_modified(quiet.parent().unwrap(), base);
    // A file changed a minute after its folder last did.
    set_modified(&written, base + Duration::from_secs(60));
    set_modified(written.parent().unwrap(), base);
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
    let refused = fs::read_dir(&shut).is_err();

    let flags_at = |now: SystemTime| {
        home.try_save(&work, 10, now, ANY);
        let tree = home.tree(&work).unwrap();
        let of = |name: &str| tree.folder(tree.child(0, name.as_bytes()).unwrap()).flags;
        (of("quiet"), of("written"), of("fresh"), of("shut"))
    };
    let (quiet_flags, written_flags, fresh_flags, shut_flags) = flags_at(later());
    assert_eq!(quiet_flags, SETTLED);
    assert_eq!(written_flags, SETTLED | IN_PLACE);
    assert_eq!(fresh_flags, SETTLED);
    if refused {
        assert_eq!(shut_flags, SETTLED | UNREAD);
    }

    // A folder whose times are within the margin of the scan's start.
    let made = latest_time(&fresh);
    assert_eq!(flags_at(made + Duration::from_secs(1)).2, 0);
    assert_eq!(flags_at(made + Duration::from_millis(1900)).2, 0);
    assert_eq!(flags_at(made + Duration::from_secs(3)).2, SETTLED);

    // A folder with a time after the scan's start.
    set_modified(
        quiet.parent().unwrap(),
        SystemTime::now() + Duration::from_secs(86_400),
    );
    assert_eq!(flags_at(later()).0, 0);
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_folder_with_more_hard_links_than_a_thread_holds_is_saved_whole() {
    use super::format::CHUNK;

    let home = Home::new();
    let sources: Vec<PathBuf> = (0..3)
        .map(|i| home.file(&format!("work/store/{i}.bin"), 5000 * (i + 1)))
        .collect();
    let many = home.dir("work/many");
    let count = 2 * CHUNK + 3;
    for n in 0..count {
        fs::hard_link(&sources[n % 3], many.join(format!("{n}.bin"))).unwrap();
    }
    let work = home.path.join("work");
    let report = home.save(&work);
    let (expected, _) = read_all(&work);
    let tree = home.tree(&work).unwrap();

    let id = tree.child(0, b"many").unwrap();
    let links = tree.links(id).unwrap();
    assert_eq!(links.len(), count);
    assert_eq!(links, expected[&many].links);
    assert_eq!(u64::from(tree.folder(id).files), count as u64);
    let store = tree.child(0, b"store").unwrap();
    assert_eq!(
        tree.links(store).unwrap(),
        expected[&work.join("store")].links
    );
    let distinct: HashMap<u64, u64> = (0..tree.len() as u32)
        .flat_map(|id| tree.links(id).unwrap())
        .collect();
    assert_eq!(distinct.len(), 3);
    assert_eq!(distinct.values().sum::<u64>(), report.total_bytes);
}
