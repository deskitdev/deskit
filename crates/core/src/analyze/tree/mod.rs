//! Every folder a full scan read, with its own figures, saved so that a later
//! scan of the same folder can reuse what has not changed (the quick rescan,
//! which builds on this).
//!
//! A full scan of a folder on the home folder's disk, on Unix, with at least
//! [`MIN_FOLDERS`] folders in it, writes one: per folder its id, its parent,
//! its name, a stamp of its own details (`fsutil::stamp_of`), the files
//! directly inside (how many, the space of those with one link, the entries
//! that could not be read), the hard-linked files directly inside by id and
//! size, and flags saying whether it may be trusted later; then the largest
//! files with the size no unlisted file passes, and the scan's totals. The
//! layout is in [`format`].
//!
//! Two trees are kept, in two fixed files of Deskit's own ([`tree_files`]),
//! each at most [`CAP`] bytes. A new tree for a folder replaces that
//! folder's; otherwise it takes an empty slot or the older one. Every
//! command that moves, deletes or puts back files forgets them ([`forget`]),
//! as it forgets the saved reports. They are never read or written through a
//! link, and one that is damaged, of another version or not the shape a
//! scan writes is not used at all.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use super::{Options, Progress, Report, scan_into};
use crate::fsutil::Way;
use crate::{Env, Result};

mod file;
mod format;
mod load;
mod quick;
mod sink;
mod taking;

pub(crate) use format::Totals;
pub(crate) use load::Tree;
pub(super) use quick::{Quick, Reused, Sighting, rescan};
pub(crate) use sink::Sink;
pub(crate) use taking::Taking;

/// The folder's times were more than [`MARGIN`] older than the scan's start,
/// so a change made in the same tick as the scan read it shows as a change.
pub(crate) const SETTLED: u8 = 1;
/// A file directly inside changed more than [`MARGIN`] after the folder did:
/// something writes into files here, which the folder's own times do not
/// show, so it is read again rather than trusted.
pub(crate) const IN_PLACE: u8 = 2;
/// The folder, or something in it, could not be read: always read again.
pub(crate) const UNREAD: u8 = 4;
/// The folder is on another device than the root: never reused.
pub(crate) const OTHER_DEV: u8 = 8;
pub(super) const FLAGS: u8 = SETTLED | IN_PLACE | UNREAD | OTHER_DEV;

/// How close in time two things may be and still be told apart: a file
/// system's times are kept to a second or two on some systems, and a write
/// in the same tick as a read leaves no trace in a time.
pub(crate) const MARGIN: Duration = Duration::from_secs(2);

/// Below this many folders, the root included, a full scan is quick enough
/// that no tree is kept.
pub(crate) const MIN_FOLDERS: u64 = 2_000;

/// No tree file is larger than this; a scan whose tree would be is not
/// saved. About 9 MB is a tree of 180,000 folders and 2 million files.
pub(crate) const CAP: u64 = 64 * 1024 * 1024;

/// How many of the largest files are kept at least, so that a quick rescan
/// can look at each again and answer for any number asked up to it.
pub(crate) const LARGEST: usize = 4_096;

const SLOTS: [&str; 2] = ["analyze-tree-1.bin", "analyze-tree-2.bin"];

/// When a tree is written. Tests lower them; everything else uses the
/// default.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub min_folders: u64,
    pub cap: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            min_folders: MIN_FOLDERS,
            cap: CAP,
        }
    }
}

/// Where the folder trees are kept for `env`, whether or not they exist.
pub fn tree_files(env: &Env) -> [PathBuf; 2] {
    tree_slots(&env.data_dir())
}

pub(super) fn tree_slots(data_dir: &Path) -> [PathBuf; 2] {
    SLOTS.map(|name| data_dir.join(name))
}

/// Forgets both trees. Only what this module could have written: a link or
/// a folder by either name was never read, so there is nothing of it to
/// forget.
pub(crate) fn forget(data_dir: &Path) {
    if !super::saved::own_folder(data_dir) {
        return;
    }
    for slot in tree_slots(data_dir) {
        if !slot.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        match fs::remove_file(&slot) {
            Ok(()) => log::debug!("analyze: saved folder tree forgotten"),
            Err(e) => log::debug!("analyze: a saved folder tree could not be forgotten: {e}"),
        }
    }
}

/// A full scan of `root` (a real path), saving its tree when one is to be
/// kept. The scan's answer is the same either way, and nothing that goes
/// wrong with the tree makes it fail.
#[cfg(all(test, unix))]
pub(super) fn scan_and_save(
    env: &Env,
    root: &Path,
    options: &Options,
    now: SystemTime,
    limits: &Limits,
    progress: &Progress,
) -> Result<Report> {
    scan_and_save_timed(env, root, options, now, limits, progress, Duration::ZERO)
}

/// A full scan of `root` (a real path), saving its tree when one is to be
/// kept, as `scan_and_save` in the tests do; it says in the debug log how
/// long it took, with `load`, the time spent on a tree that was not used.
pub(super) fn scan_and_save_timed(
    env: &Env,
    root: &Path,
    options: &Options,
    now: SystemTime,
    limits: &Limits,
    progress: &Progress,
    load: Duration,
) -> Result<Report> {
    let started = Instant::now();
    let sink = Sink::start(env, root, options.top_files, now, limits);
    let report = scan_into(root, options, progress, Way::Best, sink.as_ref())?;
    let walk = started.elapsed();
    let saving = Instant::now();
    let saved = match sink.map(|sink| sink.finish(Totals::of(&report))) {
        Some(Ok(slot)) => format!("folder tree saved in {}", slot.display()),
        Some(Err(why)) => format!("no folder tree saved: {why}"),
        None => "no folder tree saved".to_string(),
    };
    log::debug!(
        "analyze: full count: 0 folders reused, {} read; load {} ms, walk {} ms, save {} ms; {saved}",
        report.dir_count + 1,
        load.as_millis(),
        walk.as_millis(),
        saving.elapsed().as_millis(),
    );
    Ok(report)
}

#[cfg(test)]
mod tests;

#[cfg(all(test, unix))]
mod quick_tests;
#[cfg(all(test, unix))]
mod scan_tests;
#[cfg(all(test, unix))]
mod slot_tests;
#[cfg(all(test, unix))]
mod tier_tests;
