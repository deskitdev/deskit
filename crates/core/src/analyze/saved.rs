//! A scan's result, kept for a few minutes so that asking again about the
//! same folder answers at once.
//!
//! The last few folders' reports are kept in one file of Deskit's own,
//! `analyze.json` in its data folder, each with what the folder looked like
//! at the top when it was scanned. A saved report is used only while it is
//! still the answer as far as can be told without a walk: the same folder,
//! made less than [`KEPT_FOR`] ago, kept with at least as many largest files
//! as are asked for, and the folder's own listing unchanged: no entry added
//! or gone, none of a different kind or with another modification time. A
//! change further down is not seen; the age limit is what bounds that.
//!
//! The report is saved as the scan made it, before any marks. The rules can
//! change in between, so whoever shows it marks it each time.
//!
//! Every command that moves, deletes or puts back files forgets all of it
//! before it starts ([`forget`], from `held`), since sizes change under it.
//! The file is never read or written through a link, and one that is
//! damaged or of another version is ignored and replaced.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(test)]
use super::scan;
use super::tree::{self, Limits, Tree};
use super::{Options, Progress, Report, real_root};
use crate::Result;
use crate::env::{Env, real_path};
use crate::fsutil::{device_of, temp_beside, threads, time_ns};

/// How long a saved result is used for.
pub const KEPT_FOR: Duration = Duration::from_secs(10 * 60);

/// How many folders' results are kept. The oldest goes first.
const MOST: usize = 8;

/// Raised when what is saved changes shape; a file of another version is
/// ignored and replaced.
const VERSION: u64 = 1;

const FILE_NAME: &str = "analyze.json";

/// A folder with more entries than this directly inside is not saved: the
/// file would grow large, and reading the listing to check it would cost a
/// good part of what the scan does.
const MOST_ENTRIES: usize = 10_000;

/// How long after a folder's last full count a repeat scan may read only
/// the folders that changed since, from the folder tree that count saved.
/// A chain of such scans never moves it: it counts from the last full one.
pub const QUICK_FOR: Duration = Duration::from_secs(24 * 60 * 60);

/// A report, and whether it is one saved earlier.
#[derive(Debug, Clone, Serialize)]
pub struct Scanned {
    #[serde(flatten)]
    pub report: Report,
    /// True when the report is a saved one rather than a scan made now.
    pub from_saved: bool,
    /// When the scan that made the report started, in seconds since 1970.
    pub scanned_unix: u64,
    /// Set when the report was made by a quick rescan: the folders that
    /// changed since the last full count were read again, and the rest
    /// taken from it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rescan: Option<Rescan>,
}

/// What a quick rescan read again and what it took from the last full
/// count. A file that only grew or shrank in place, in a folder not read
/// again, may be missed; a fresh scan counts everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rescan {
    /// When the last full count started, in seconds since 1970.
    pub full_scan_unix: u64,
    /// Folders taken from the last full count as they were.
    pub folders_reused: u64,
    /// Folders read again, the scanned folder itself among them.
    pub folders_read: u64,
}

/// Where saved results are kept for `env`, whether or not the file exists.
pub fn saved_file(env: &Env) -> PathBuf {
    file_in(&env.data_dir())
}

fn file_in(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE_NAME)
}

/// The report for `root`: a saved one while it is still the answer (see the
/// module's notes), otherwise a new scan, which is saved in its place.
/// `fresh` scans whatever is saved.
///
/// The report comes back without marks. [`scan`] stays a plain scan that
/// saves nothing; this is for asking once and getting an answer.
pub fn scan_or_saved(
    env: &Env,
    root: &Path,
    options: &Options,
    fresh: bool,
    now: SystemTime,
) -> Result<Scanned> {
    scan_or_saved_with(env, root, options, fresh, now, &Limits::default())
}

/// [`scan_or_saved`] with the limits on when a folder tree is kept given,
/// so tests can keep one of a small folder.
pub(super) fn scan_or_saved_with(
    env: &Env,
    root: &Path,
    options: &Options,
    fresh: bool,
    now: SystemTime,
    limits: &Limits,
) -> Result<Scanned> {
    let root = real_root(root)?;
    let data_dir = env.data_dir();
    // Read before the walk, so a change made while it runs is a change.
    let top = Top::read(&root, &data_dir);
    let mut records = load(&data_dir);

    if !fresh
        && let Some(top) = &top
        && let Some(record) = records.iter().find(|record| record.root == root)
    {
        match unusable(record, options, top, now) {
            None => {
                log::debug!(
                    "analyze: the saved result for {} is used, from {} s ago",
                    root.display(),
                    unix(now).saturating_sub(record.scanned_unix)
                );
                let mut report = record.report.clone();
                report.largest_files.truncate(options.top_files);
                return Ok(Scanned {
                    report,
                    from_saved: true,
                    scanned_unix: record.scanned_unix,
                    rescan: record.rescan,
                });
            }
            Some(why) => log::debug!("analyze: the saved result is not used: {why}"),
        }
    }

    let progress = Progress::default();
    let mut load = Duration::ZERO;
    let quick = if fresh {
        None
    } else {
        quick(env, &root, options, now, limits, &progress, &mut load)?
    };
    let (report, rescan) = match quick {
        Some(quick) => quick,
        None => (
            tree::scan_and_save_timed(env, &root, options, now, limits, &progress, load)?,
            None,
        ),
    };
    let scanned_unix = unix(now);
    match top {
        Some(top) => {
            records.retain(|record| record.root != root);
            records.insert(
                0,
                Record {
                    root,
                    scanned_unix,
                    top_files: options.top_files,
                    top,
                    report: report.clone(),
                    rescan,
                },
            );
            records.truncate(MOST);
            match write(&data_dir, &records) {
                Ok(()) => log::debug!("analyze: result saved, {} kept", records.len()),
                Err(why) => log::debug!("analyze: the result was not saved: {why}"),
            }
        }
        None => log::debug!("analyze: the result is not saved: the folder's listing was not read"),
    }
    Ok(Scanned {
        report,
        from_saved: false,
        scanned_unix,
        rescan,
    })
}

/// A quick rescan of `root` (a real path) from the tree its last full count
/// saved, or `None` when there is none to use or it cannot answer exactly:
/// then a full scan is the answer. Only on Unix, for a tree of this very
/// folder on the home folder's device whose last full count is less than
/// [`QUICK_FOR`] old and not later than now. `load` is set to the time spent
/// finding the tree, for the debug log.
fn quick(
    env: &Env,
    root: &Path,
    options: &Options,
    now: SystemTime,
    limits: &Limits,
    progress: &Progress,
    load: &mut Duration,
) -> Result<Option<(Report, Option<Rescan>)>> {
    if !cfg!(unix) {
        return Ok(None);
    }
    let started = Instant::now();
    let base = Tree::find(&env.data_dir(), root);
    *load = started.elapsed();
    let Some(base) = base else {
        return Ok(None);
    };
    if let Some(why) = not_for_now(&base, env, root, now) {
        log::debug!("analyze: the saved folder tree is not used: {why}");
        return Ok(None);
    }
    let full_scan_unix = base.trailer().full_scan_unix;
    let done = tree::rescan(
        env,
        root,
        options,
        now,
        limits,
        progress,
        &base,
        threads(),
        *load,
    )?;
    Ok(done.map(|done| {
        let rescan = Rescan {
            full_scan_unix,
            folders_reused: done.reused,
            folders_read: done.read,
        };
        (done.report, Some(rescan))
    }))
}

/// Why the tree `base` saved for `root` is not to be used now, or `None`.
fn not_for_now(base: &Tree, env: &Env, root: &Path, now: SystemTime) -> Option<&'static str> {
    let trailer = base.trailer();
    let dev = |path: &Path| path.symlink_metadata().ok().as_ref().and_then(device_of);
    if dev(env.home()) != Some(trailer.dev) || dev(root) != Some(trailer.dev) {
        return Some("the folder is not on the disk it was, or not on home's");
    }
    // A tree from the future means the clock moved: what it judged settled
    // may not be.
    if trailer.full_scan_unix > unix(now) || i128::from(trailer.scanned_ns) > time_ns(now) {
        return Some("it was made later than now");
    }
    if unix(now) - trailer.full_scan_unix >= QUICK_FOR.as_secs() {
        return Some("its last full count is 24 hours old or more");
    }
    None
}

/// Forgets every saved result. Called before anything is moved, deleted or
/// put back, since the sizes saved may no longer be true afterwards.
pub(crate) fn forget(data_dir: &Path) {
    tree::forget(data_dir);
    let file = file_in(data_dir);
    // Only what this module could have written: a link or a folder by that
    // name was never read, so there is nothing of it to forget.
    let plain = file.symlink_metadata().is_ok_and(|meta| meta.is_file());
    if !plain || !own_folder(data_dir) {
        return;
    }
    match fs::remove_file(&file) {
        Ok(()) => log::debug!("analyze: saved results forgotten"),
        Err(e) => log::debug!("analyze: saved results could not be forgotten: {e}"),
    }
}

/// One folder's saved result.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    root: PathBuf,
    scanned_unix: u64,
    /// How many largest files the report was made with.
    top_files: usize,
    top: Top,
    report: Report,
    /// Set when the report was made by a quick rescan. Missing from a file
    /// written before there were any, which is what they were not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rescan: Option<Rescan>,
}

/// The folder as it was at the top: its own modification time, and each
/// entry directly inside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Top {
    modified: Option<u64>,
    /// Sorted by name.
    children: Vec<Stamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    name: String,
    kind: Kind,
    /// Nanoseconds since 1970. `None` only for Deskit's own folder.
    modified: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Folder,
    File,
    Link,
    Other,
}

impl Top {
    /// `None` when any of it cannot be read, a name is not text, or there
    /// are too many entries: then nothing is saved or used.
    fn read(root: &Path, data_dir: &Path) -> Option<Self> {
        // Deskit's folder changes with every save, so its time is not
        // compared. Everything else about it is.
        let time = |path: &Path, meta: &fs::Metadata| -> Option<Option<u64>> {
            if path == data_dir {
                return Some(None);
            }
            nanos(meta.modified().ok()?).map(Some)
        };
        let modified = time(root, &root.symlink_metadata().ok()?)?;
        let mut children = Vec::new();
        for entry in fs::read_dir(root).ok()? {
            let path = entry.ok()?.path();
            let meta = path.symlink_metadata().ok()?;
            let kind = if meta.file_type().is_symlink() {
                Kind::Link
            } else if meta.is_dir() {
                Kind::Folder
            } else if meta.is_file() {
                Kind::File
            } else {
                Kind::Other
            };
            children.push(Stamp {
                name: path.file_name()?.to_str()?.to_string(),
                kind,
                modified: time(&path, &meta)?,
            });
            if children.len() > MOST_ENTRIES {
                return None;
            }
        }
        children.sort_by(|a, b| a.name.cmp(&b.name));
        Some(Self { modified, children })
    }
}

/// Why `record` is not the answer now, or `None` when it is.
fn unusable(
    record: &Record,
    options: &Options,
    top: &Top,
    now: SystemTime,
) -> Option<&'static str> {
    if record.top_files < options.top_files {
        return Some("it has fewer largest files than asked for");
    }
    let made = UNIX_EPOCH + Duration::from_secs(record.scanned_unix);
    // A result from the future means the clock moved; it is not trusted.
    match now.duration_since(made) {
        Ok(age) if age < KEPT_FOR => {}
        Ok(_) => return Some("it is 10 minutes old or more"),
        Err(_) => return Some("it was made later than now"),
    }
    if record.top != *top {
        return Some("the folder changed at the top since");
    }
    None
}

/// Every result in the file that can be read. Anything else, a file that is
/// damaged, of another version or reached through a link, gives nothing.
fn load(data_dir: &Path) -> Vec<Record> {
    let file = file_in(data_dir);
    match file.symlink_metadata() {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            log::debug!(
                "analyze: {} is not a plain file, so it is not read",
                file.display()
            );
            return Vec::new();
        }
        Err(_) => return Vec::new(),
    }
    if !own_folder(data_dir) {
        log::debug!("analyze: Deskit's folder is reached through a link; nothing saved is read");
        return Vec::new();
    }
    let value: Value = match fs::read(&file).map(|bytes| serde_json::from_slice(&bytes)) {
        Ok(Ok(value)) => value,
        _ => {
            log::debug!("analyze: saved results could not be read; they will be replaced");
            return Vec::new();
        }
    };
    if value.get("version").and_then(Value::as_u64) != Some(VERSION) {
        log::debug!("analyze: saved results are of another version; they will be replaced");
        return Vec::new();
    }
    let Some(scans) = value.get("scans").and_then(Value::as_array) else {
        return Vec::new();
    };
    // Each result is read by itself, so one that is damaged costs only itself.
    scans
        .iter()
        .filter_map(|scan| Record::deserialize(scan).ok())
        .filter(sound)
        .take(MOST)
        .collect()
}

/// A record is only shown as what it says it is: a report of its own
/// folder, with everything in it inside that folder.
fn sound(record: &Record) -> bool {
    let report = &record.report;
    report.root == record.root
        && report.largest_files.len() <= record.top_files
        && report
            .entries
            .iter()
            .all(|entry| entry.path == record.root.join(&entry.name))
        && report
            .largest_files
            .iter()
            .all(|file| file.path.starts_with(&record.root))
}

/// Writes the whole file anew: to a file beside it first, which then takes
/// its place, so a crash never leaves half of one.
fn write(data_dir: &Path, records: &[Record]) -> std::result::Result<(), String> {
    fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    if !own_folder(data_dir) {
        return Err("Deskit's folder is reached through a link".into());
    }
    let file = file_in(data_dir);
    if file.symlink_metadata().is_ok_and(|meta| !meta.is_file()) {
        return Err(format!(
            "{} is not a plain file, so it is left alone",
            file.display()
        ));
    }
    let text = serde_json::to_vec(&json!({ "version": VERSION, "scans": records }))
        .map_err(|e| e.to_string())?;
    let temp = temp_beside(&file);
    // What an interrupted save left, or a link put in its place, goes; the
    // new file is made only where nothing is, so nothing is written
    // through a link.
    if temp.symlink_metadata().is_ok_and(|meta| !meta.is_dir()) {
        let _ = fs::remove_file(&temp);
    }
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    let written = out.write_all(&text).and_then(|()| fs::rename(&temp, &file));
    written.map_err(|e| {
        let _ = fs::remove_file(&temp);
        e.to_string()
    })
}

/// Deskit's folder must be a real folder at its own address.
pub(super) fn own_folder(data_dir: &Path) -> bool {
    let folder = data_dir.symlink_metadata().is_ok_and(|meta| meta.is_dir());
    folder && real_path(data_dir).is_ok_and(|real| real == data_dir)
}

fn unix(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn nanos(time: SystemTime) -> Option<u64> {
    u64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_nanos()).ok()
}

#[cfg(test)]
mod tests {
    use super::super::Marker;
    use super::*;
    use crate::clean;
    use crate::env::set_modified;
    use crate::held::{self, Hold, Recovery, Store, Target};

    struct Home {
        _dir: tempfile::TempDir,
        path: PathBuf,
    }

    impl Home {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = real_path(dir.path()).unwrap();
            Self { _dir: dir, path }
        }

        fn env(&self) -> Env {
            Env::new(&self.path)
        }

        fn file(&self, relative: &str, len: usize) -> PathBuf {
            let path = self.path.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, vec![7u8; len]).unwrap();
            path
        }

        /// A folder to analyze, outside Deskit's own.
        fn work(&self) -> PathBuf {
            self.file("work/big/a.bin", 40_000);
            self.file("work/big/deep/b.bin", 20_000);
            self.file("work/small/c.bin", 5_000);
            self.file("work/loose.txt", 10);
            self.path.join("work")
        }

        fn ask(&self, root: &Path, top_files: usize, fresh: bool, now: SystemTime) -> Scanned {
            scan_or_saved(&self.env(), root, &Options { top_files }, fresh, now).unwrap()
        }

        fn saved(&self) -> PathBuf {
            saved_file(&self.env())
        }
    }

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    const T: u64 = 1_800_000_000;

    fn names(scanned: &Scanned) -> Vec<(String, u64)> {
        let report = &scanned.report;
        report
            .entries
            .iter()
            .map(|entry| (entry.name.clone(), entry.bytes))
            .collect()
    }

    #[test]
    fn a_second_ask_soon_after_is_answered_from_the_saved_result() {
        let home = Home::new();
        let work = home.work();
        assert!(!home.saved().exists());

        let first = home.ask(&work, 10, false, at(T));
        assert!(!first.from_saved);
        assert_eq!(first.scanned_unix, T);
        assert!(home.saved().is_file());

        let second = home.ask(&work, 10, false, at(T + 60));
        assert!(second.from_saved);
        assert_eq!(second.scanned_unix, T);
        assert_eq!(names(&second), names(&first));
        assert_eq!(second.report.total_bytes, first.report.total_bytes);
        assert_eq!(second.report.file_count, first.report.file_count);
        assert_eq!(second.report.dir_count, first.report.dir_count);
        assert_eq!(second.report.largest_files.len(), 4);

        // The same folder named another way is the same folder.
        let again = home.ask(&work.join("big/.."), 10, false, at(T + 61));
        assert!(again.from_saved);
    }

    #[test]
    fn a_result_ten_minutes_old_or_from_a_clock_that_went_back_is_not_used() {
        let home = Home::new();
        let work = home.work();
        home.ask(&work, 10, false, at(T));

        let limit = KEPT_FOR.as_secs();
        assert!(home.ask(&work, 10, false, at(T + limit - 1)).from_saved);
        let late = home.ask(&work, 10, false, at(T + limit));
        assert!(!late.from_saved);
        assert_eq!(late.scanned_unix, T + limit);
        // That scan took the old one's place.
        assert!(home.ask(&work, 10, false, at(T + limit + 1)).from_saved);

        assert!(!home.ask(&work, 10, false, at(T)).from_saved);
    }

    #[test]
    fn a_change_at_the_top_means_a_new_scan() {
        let home = Home::new();
        let work = home.work();
        let mut now = T;
        let mut ask = |home: &Home| {
            now += 1;
            home.ask(&work, 10, false, at(now))
        };
        ask(&home);
        assert!(ask(&home).from_saved);

        // Added.
        home.file("work/new.txt", 10);
        let added = ask(&home);
        assert!(!added.from_saved);
        assert!(names(&added).iter().any(|(name, _)| name == "new.txt"));
        assert!(ask(&home).from_saved);

        // Gone.
        fs::remove_file(home.path.join("work/new.txt")).unwrap();
        assert!(!ask(&home).from_saved);
        assert!(ask(&home).from_saved);

        // A file at the top changed in place: the listing is the same, the
        // file's time is not.
        let loose = home.path.join("work/loose.txt");
        fs::write(&loose, vec![1u8; 90_000]).unwrap();
        set_modified(&loose, at(T - 3_600));
        let changed = ask(&home);
        assert!(!changed.from_saved);
        assert!(ask(&home).from_saved);

        // A folder at the top that something was added to.
        home.file("work/small/d.bin", 10);
        assert!(!ask(&home).from_saved);
        assert!(ask(&home).from_saved);

        // A file put in place of a folder of the same name, and its time
        // set back to what the folder's was.
        let small = home.path.join("work/small");
        let was = small.metadata().unwrap().modified().unwrap();
        let root_was = work.metadata().unwrap().modified().unwrap();
        fs::remove_dir_all(&small).unwrap();
        fs::write(&small, "now a file").unwrap();
        set_modified(&small, was);
        set_modified(&work, root_was);
        assert!(!ask(&home).from_saved);
    }

    #[test]
    fn a_change_below_the_top_is_not_seen_within_the_time_limit() {
        // The cost of answering at once, and why the time limit is short.
        let home = Home::new();
        let work = home.work();
        let deep = home.path.join("work/big/deep");
        let first = home.ask(&work, 10, false, at(T));
        let (big_was, deep_was) = (
            home.path
                .join("work/big")
                .metadata()
                .unwrap()
                .modified()
                .unwrap(),
            deep.metadata().unwrap().modified().unwrap(),
        );
        home.file("work/big/deep/more.bin", 50_000);
        set_modified(&deep, deep_was);
        set_modified(&home.path.join("work/big"), big_was);

        let second = home.ask(&work, 10, false, at(T + 1));
        assert!(second.from_saved);
        assert_eq!(names(&second), names(&first));
        assert!(!home.ask(&work, 10, true, at(T + 2)).from_saved);
    }

    #[test]
    fn another_folder_or_more_largest_files_means_a_new_scan_and_fewer_are_cut() {
        let home = Home::new();
        let work = home.work();
        home.ask(&work, 2, false, at(T));

        let more = home.ask(&work, 3, false, at(T + 1));
        assert!(!more.from_saved);
        assert_eq!(more.report.largest_files.len(), 3);

        let fewer = home.ask(&work, 1, false, at(T + 2));
        assert!(fewer.from_saved);
        let fresh = scan(&work, &Options { top_files: 1 }).unwrap();
        let paths = |files: &[super::super::File]| -> Vec<PathBuf> {
            files.iter().map(|file| file.path.clone()).collect()
        };
        assert_eq!(
            paths(&fewer.report.largest_files),
            paths(&fresh.largest_files)
        );
        assert!(
            home.ask(&work, 0, false, at(T + 3))
                .report
                .largest_files
                .is_empty()
        );

        let big = home.path.join("work/big");
        assert!(!home.ask(&big, 3, false, at(T + 4)).from_saved);
        // Both are kept.
        assert!(home.ask(&work, 3, false, at(T + 5)).from_saved);
        assert!(home.ask(&big, 3, false, at(T + 6)).from_saved);
    }

    #[test]
    fn fresh_scans_again_and_saves_what_it_found() {
        let home = Home::new();
        let work = home.work();
        home.ask(&work, 10, false, at(T));

        let fresh = home.ask(&work, 10, true, at(T + 5));
        assert!(!fresh.from_saved);
        assert_eq!(fresh.scanned_unix, T + 5);
        let next = home.ask(&work, 10, false, at(T + 6));
        assert!(next.from_saved);
        assert_eq!(next.scanned_unix, T + 5);
    }

    #[test]
    fn moving_deleting_or_putting_back_files_forgets_every_saved_result() {
        let home = Home::new();
        let env = home.env();
        let store = Store::for_env(&env);
        let work = home.work();
        let elsewhere = home.path.join("work/big");
        let cache = home.file("Library/Caches/app/blob", 10);
        let target = Target {
            rule_id: "test".into(),
            path: cache.clone(),
            bytes: 10,
            is_dir: false,
            recovery: Recovery::Download,
        };

        // A carrying out.
        home.ask(&work, 10, false, at(T));
        home.ask(&elsewhere, 10, false, at(T));
        let outcome = clean::execute(&[target], &env, &store, Hold::Costly, at(T)).unwrap();
        assert_eq!(outcome.held_count, 1);
        assert!(!home.saved().exists());
        assert!(!home.ask(&work, 10, false, at(T + 1)).from_saved);
        assert!(!home.ask(&elsewhere, 10, false, at(T + 1)).from_saved);

        // An undo.
        assert!(home.ask(&work, 10, false, at(T + 2)).from_saved);
        let run = outcome.run_id.unwrap();
        held::restore(Some(&run), &env, &store).unwrap();
        assert!(cache.exists() && !home.saved().exists());

        // A release.
        let target = Target {
            rule_id: "test".into(),
            path: cache.clone(),
            bytes: 10,
            is_dir: false,
            recovery: Recovery::Download,
        };
        let run = clean::execute(&[target], &env, &store, Hold::Costly, at(T + 3))
            .unwrap()
            .run_id
            .unwrap();
        home.ask(&work, 10, false, at(T + 4));
        assert!(home.saved().exists());
        store.release(&run).unwrap();
        assert!(!home.saved().exists());

        // Nothing to move forgets nothing.
        home.ask(&work, 10, false, at(T + 5));
        clean::execute(&[], &env, &store, Hold::Costly, at(T + 5)).unwrap();
        assert!(home.ask(&work, 10, false, at(T + 6)).from_saved);
    }

    #[test]
    fn a_damaged_file_or_one_of_another_version_is_ignored_and_replaced() {
        let home = Home::new();
        let work = home.work();
        fs::create_dir_all(home.env().data_dir()).unwrap();
        let good = {
            home.ask(&work, 10, false, at(T));
            fs::read_to_string(home.saved()).unwrap()
        };
        let other_version = good.replacen("\"version\":1", "\"version\":2", 1);
        assert_ne!(other_version, good);
        let damaged_entry = good.replacen("\"scanned_unix\":", "\"scanned_unix\":\"x\",\"y\":", 1);
        for text in [
            "not json at all".to_string(),
            good[..good.len() / 2].to_string(),
            "{}".to_string(),
            "[]".to_string(),
            other_version,
            damaged_entry,
        ] {
            fs::write(home.saved(), &text).unwrap();
            let scanned = home.ask(&work, 10, false, at(T + 1));
            assert!(!scanned.from_saved, "{text}");
            // Replaced by one that is read.
            assert!(home.ask(&work, 10, false, at(T + 2)).from_saved, "{text}");
        }

        // A result that names paths outside its own folder is not shown.
        home.ask(&work, 10, true, at(T));
        let text = fs::read_to_string(home.saved()).unwrap();
        let elsewhere = home.path.join("elsewhere");
        let moved = text.replacen(
            &serde_json::to_string(&work.join("big")).unwrap(),
            &serde_json::to_string(&elsewhere).unwrap(),
            1,
        );
        assert_ne!(moved, text);
        fs::write(home.saved(), moved).unwrap();
        assert!(!home.ask(&work, 10, false, at(T + 1)).from_saved);
    }

    #[test]
    fn at_most_eight_folders_are_kept_and_the_oldest_goes() {
        let home = Home::new();
        let roots: Vec<PathBuf> = (0..9)
            .map(|n| {
                home.file(&format!("folders/{n}/f.bin"), 10);
                home.path.join(format!("folders/{n}"))
            })
            .collect();
        for (n, root) in roots.iter().enumerate() {
            home.ask(root, 10, false, at(T + n as u64));
        }
        let value: Value = serde_json::from_slice(&fs::read(home.saved()).unwrap()).unwrap();
        assert_eq!(value["scans"].as_array().unwrap().len(), MOST);
        for root in &roots[1..] {
            assert!(home.ask(root, 10, false, at(T + 20)).from_saved);
        }
        assert!(!home.ask(&roots[0], 10, false, at(T + 20)).from_saved);
    }

    #[test]
    fn the_marks_are_made_each_time_and_never_saved() {
        let home = Home::new();
        home.file("project/.cache/browser/data", 10);
        home.file("project/src/main.rs", 10);
        let env = home.env();
        let cache = home.path.join("project/.cache");
        let rules = |paths: &str| {
            clean::rules::parse(&format!(
                r#"
                [[rule]]
                id = "app-caches"
                name = "App caches"
                description = "Rebuilt when needed."
                category = "caches"
                recovery = "automatic"
                paths = [{paths}]
                "#
            ))
            .unwrap()
        };
        let covering = Marker::with_rules(&rules(r#""~/project/.cache/*""#), &env).unwrap();
        let none = Marker::with_rules(&rules(r#""~/elsewhere/*""#), &env).unwrap();
        let mark = |marker: &Marker, scanned: &Scanned| {
            let mut report = scanned.report.clone();
            marker.mark(&mut report);
            report
                .entries
                .iter()
                .map(|entry| {
                    (
                        entry.name.clone(),
                        entry.covered_by.as_ref().map(|c| c.id.clone()),
                    )
                })
                .collect::<Vec<_>>()
        };

        let first = home.ask(&cache, 10, false, at(T));
        let marked = mark(&covering, &first);
        assert_eq!(
            marked,
            [("browser".to_string(), Some("app-caches".to_string()))]
        );
        assert!(
            !fs::read_to_string(home.saved())
                .unwrap()
                .contains("covered_by")
        );

        let saved = home.ask(&cache, 10, false, at(T + 1));
        assert!(saved.from_saved);
        assert!(saved.report.entries.iter().all(|e| e.covered_by.is_none()));
        assert_eq!(mark(&covering, &saved), marked);
        // The rules changed in between: the saved report follows them.
        assert_eq!(mark(&none, &saved), [("browser".to_string(), None)]);
    }

    #[cfg(unix)]
    #[test]
    fn nothing_saved_is_read_or_written_through_a_link() {
        use std::os::unix::fs::symlink;

        let home = Home::new();
        let work = home.work();
        home.ask(&work, 10, false, at(T));
        let good = fs::read(home.saved()).unwrap();

        // The file is a link to a copy of a good one elsewhere.
        let outside = home.path.join("Documents/analyze.json");
        fs::create_dir_all(outside.parent().unwrap()).unwrap();
        fs::write(&outside, &good).unwrap();
        fs::remove_file(home.saved()).unwrap();
        symlink(&outside, home.saved()).unwrap();
        assert!(!home.ask(&work, 10, false, at(T + 1)).from_saved);
        assert!(!home.ask(&work, 10, false, at(T + 2)).from_saved);
        assert!(
            home.saved()
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(&outside).unwrap(), good);
        // Forgetting leaves the link, and what it leads to, alone.
        crate::analyze::forget_saved(&home.env());
        assert!(home.saved().symlink_metadata().is_ok() && outside.exists());
        fs::remove_file(home.saved()).unwrap();

        // The file it is first written to is a link: what that leads to is
        // not written, and the save is made all the same.
        let decoy = home.path.join("Documents/decoy.txt");
        fs::write(&decoy, "mine").unwrap();
        symlink(&decoy, temp_beside(&home.saved())).unwrap();
        home.ask(&work, 10, false, at(T + 3));
        assert_eq!(fs::read_to_string(&decoy).unwrap(), "mine");
        assert!(home.saved().symlink_metadata().unwrap().is_file());
        assert!(home.ask(&work, 10, false, at(T + 4)).from_saved);

        // Deskit's whole folder is a link to one elsewhere.
        let home = Home::new();
        let work = home.work();
        let data = home.env().data_dir();
        let away = home.path.join("Documents/away");
        fs::create_dir_all(&away).unwrap();
        fs::create_dir_all(data.parent().unwrap()).unwrap();
        symlink(&away, &data).unwrap();
        home.ask(&work, 10, false, at(T));
        assert!(!home.ask(&work, 10, false, at(T + 1)).from_saved);
        assert!(fs::read_dir(&away).unwrap().next().is_none());
    }
}
