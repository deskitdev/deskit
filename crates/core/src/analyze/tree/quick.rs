//! A quick rescan: a scan of a folder that reads again only the folders that
//! may have changed since a saved tree, and takes the rest from the tree.
//!
//! Every folder but the root is looked at first (one `symlink_metadata`, on
//! the walk's threads). One whose stamp is the one saved, that was settled
//! when it was saved and carries no other flag, and none of whose largest
//! files has changed, is taken from the tree: its own figures are added, its
//! hard-linked files are offered to the walk's shared count, its subfolders
//! are queued by their saved names, and its record goes into the new tree as
//! it was. Every other folder is read as a full scan reads it, and its
//! subfolders are matched to the saved ones by name. The root is always
//! read, so the report's entries are today's.
//!
//! The answer is a full scan's or none: whenever the tree cannot answer for
//! something exactly, the caller makes a full scan. That is when a saved
//! folder is gone or is no longer a folder although its parent did not
//! change, when a saved list of hard links cannot be read, when a file that
//! a folder not read again may count as a plain file has since gained a hard
//! link in a folder that was read, and when the largest files cannot be told
//! exactly from the tree.
//!
//! What it cannot see, and says so where it is shown: a file that only grew
//! or shrank in place, in a folder where nothing was seen written in place,
//! and that is not among the largest saved; and a change in what Deskit may
//! read. Both are bounded by the time a tree is used for.

use std::fs::Metadata;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use super::format::{Big, Totals, path_of};
use super::load::Tree;
use super::sink::Sink;
use super::taking::{Taking, ns_of};
use super::{Limits, SETTLED};
use crate::analyze::{Options, Part, Progress, Report, Tag, Tally, keep_largest, walk_into};
use crate::fsutil::{Facts, Folder as Walked, LinkSet, Name, Way, stamp_of, time_ns};
use crate::{Env, Error, Result};

/// A quick rescan's answer: the report, and how many folders were taken
/// from the base and how many were read.
pub(in crate::analyze) struct Quickly {
    pub report: Report,
    pub reused: u64,
    pub read: u64,
}

/// A quick rescan of `root` (a real path) from `base`, saving the tree it
/// makes; `None` when it cannot answer exactly, and the caller makes a full
/// scan. `load` is how long finding the base took, for the debug log.
#[allow(clippy::too_many_arguments)]
pub(in crate::analyze) fn rescan(
    env: &Env,
    root: &Path,
    options: &Options,
    now: SystemTime,
    limits: &Limits,
    progress: &Progress,
    base: &Tree,
    threads: usize,
    load: Duration,
) -> Result<Option<Quickly>> {
    let started = Instant::now();
    let quick = Quick::new(base, threads);
    let sink = Sink::start(env, root, options.top_files, now, limits)
        .map(|sink| sink.following(base.trailer()));
    let walked = walk_into(
        root,
        options,
        progress,
        Way::Best,
        sink.as_ref(),
        Some(&quick),
        threads,
    );
    let (report, tally) = match walked {
        Ok(walked) => walked,
        Err(Error::Cancelled) => return Err(Error::Cancelled),
        Err(e) => {
            log::debug!("analyze: no quick rescan, a full count instead: {e}");
            return Ok(None);
        }
    };
    if let Err(why) = quick.verdict(&report, &tally, options.top_files) {
        log::debug!("analyze: no quick rescan, a full count instead: {why}");
        return Ok(None);
    }
    let walk = started.elapsed();
    let saving = Instant::now();
    let saved = sink.map(|sink| sink.finish(Totals::of(&report)));
    log::debug!(
        "analyze: quick rescan: {} folders reused, {} read; load {} ms, walk {} ms, save {} ms{}",
        tally.reused,
        tally.read,
        load.as_millis(),
        walk.as_millis(),
        saving.elapsed().as_millis(),
        match saved {
            Some(Ok(_)) => String::new(),
            Some(Err(why)) => format!("; no folder tree saved: {why}"),
            None => "; no folder tree saved".to_string(),
        }
    );
    Ok(Some(Quickly {
        report,
        reused: tally.reused,
        read: tally.read,
    }))
}

/// A hard-linked file met in a folder that was read, which no folder of the
/// base listed as hard-linked and which may have gained its link since: a
/// folder taken from the base may count it as a plain file of its own.
pub(in crate::analyze) struct Sighting {
    dev: u64,
    ino: u64,
    links: u64,
}

/// What a folder taken from the base adds to: the thread's part of the
/// report and of the new tree, the folders still to read, and the walk's
/// shared count of hard-linked files.
pub(in crate::analyze) struct Reused<'a, 'b> {
    pub part: &'a mut Part,
    pub taking: Option<&'a mut Taking<'b>>,
    pub next: &'a mut Vec<Walked<Tag>>,
    pub seen: &'a Mutex<LinkSet>,
    pub top_files: usize,
    pub progress: &'a AtomicU64,
}

/// The base of a quick rescan, with what is worked out once before the walk.
pub(in crate::analyze) struct Quick<'a> {
    base: &'a Tree,
    /// The root's device: a folder on another is never taken from the base.
    dev: u64,
    /// When the base's scan started, in nanoseconds since 1970.
    base_ns: i128,
    /// Folders one of whose largest files changed, by id in the base, sorted.
    dirty: Vec<u32>,
    /// Each of the base's largest files by its folder: (folder, index), sorted.
    bigs: Vec<(u32, u32)>,
    /// Every file id the base lists as hard-linked, read when first needed.
    link_ids: OnceLock<Option<Vec<u64>>>,
    stop: AtomicBool,
    why: Mutex<Option<&'static str>>,
}

impl<'a> Quick<'a> {
    /// Looks again at each of the base's largest files first: a folder one
    /// of them changed in is read, whatever its own stamp says.
    pub(in crate::analyze) fn new(base: &'a Tree, threads: usize) -> Self {
        let trailer = base.trailer();
        let mut dirty = changed(base, threads);
        dirty.sort_unstable();
        dirty.dedup();
        if !dirty.is_empty() {
            log::debug!(
                "analyze: {} folders are read again: one of their largest files changed",
                dirty.len()
            );
        }
        let mut bigs: Vec<(u32, u32)> = base
            .largest()
            .iter()
            .enumerate()
            .map(|(at, big)| (big.folder, at as u32))
            .collect();
        bigs.sort_unstable();
        Quick {
            base,
            dev: trailer.dev,
            base_ns: i128::from(trailer.scanned_ns),
            dirty,
            bigs,
            link_ids: OnceLock::new(),
            stop: AtomicBool::new(false),
            why: Mutex::new(None),
        }
    }

    /// Whether the walk is to stop: the tree cannot answer exactly.
    pub(in crate::analyze) fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Stops the walk; the first reason given is the one told.
    pub(in crate::analyze) fn fail(&self, why: &'static str) {
        let mut first = self.why.lock().unwrap_or_else(PoisonError::into_inner);
        first.get_or_insert(why);
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Whether the folder with id `old` in the base, whose own details are
    /// `meta` now, may be taken from the base rather than read.
    pub(in crate::analyze) fn reusable(&self, old: u32, meta: &Metadata) -> bool {
        let saved = self.base.folder(old);
        saved.flags == SETTLED
            && meta.is_dir()
            && self.dirty.binary_search(&old).is_err()
            && stamp_of(meta).is_some_and(|now| now.digest == saved.stamp && now.dev == self.dev)
    }

    /// The base's id of the subfolder `name` of the folder with id `old`.
    pub(in crate::analyze) fn old_child(&self, old: Option<u32>, name: &Name<'_>) -> Option<u32> {
        let old = old?;
        if self.base.children(old).is_empty() {
            return None;
        }
        self.base.child(old, name.to_os_string().as_encoded_bytes())
    }

    /// A file of a folder that is read: a [`Sighting`] when it is
    /// hard-linked, no folder of the base listed it so, and it was made
    /// before the base's start (or the system does not say when). Only such
    /// a file can be in a folder taken from the base as a file of its own:
    /// one made later would have changed that folder.
    ///
    /// Whether it changed since the base (its changed time) is not asked:
    /// that time is the system's clock at the change, and a clock set back,
    /// or a base made with a time ahead of the clock, would let a new link
    /// pass. Leaving it out costs a full scan for a folder moved in from
    /// outside with old hard links inside, never exactness.
    pub(in crate::analyze) fn sighting(&self, name: &Name<'_>, facts: &Facts) -> Option<Sighting> {
        if facts.links() <= 1 || facts.dev() != self.dev {
            return None;
        }
        let ids = self.link_ids.get_or_init(|| self.base.link_ids());
        let Some(ids) = ids else {
            self.fail("a saved list of hard links could not be read");
            return None;
        };
        if ids.binary_search(&facts.ino()).is_ok() {
            return None;
        }
        let made = name
            .path()
            .symlink_metadata()
            .and_then(|meta| meta.created())
            .ok()
            .map(time_ns);
        made.is_none_or(|ns| ns < self.base_ns).then(|| Sighting {
            dev: facts.dev(),
            ino: facts.ino(),
            links: facts.links(),
        })
    }

    /// Takes the folder at `path`, with id `old` in the base, from the base:
    /// its figures into the report, its saved largest files, its subfolders
    /// queued by their saved names, and its record into the new tree.
    pub(in crate::analyze) fn reuse(
        &self,
        into: &mut Reused<'_, '_>,
        path: &Path,
        tag: &Tag,
        top: u32,
        old: u32,
    ) {
        let saved = *self.base.folder(old);
        let Some(links) = self.base.links(old) else {
            self.fail("a saved list of hard links could not be read");
            return;
        };
        // Offered as the walk offers a file it reads: a file linked into
        // several folders counts once, wherever it is met first.
        let mut bytes = saved.bytes_single;
        let mut counted_here = Vec::new();
        if !links.is_empty() {
            let mut seen = into.seen.lock().unwrap_or_else(PoisonError::into_inner);
            for &(ino, size) in &links {
                if seen.insert((self.dev, ino)) {
                    bytes += size;
                    counted_here.push(ino);
                }
            }
        }
        let files = u64::from(saved.files);
        let part = &mut *into.part;
        part.file_count += files;
        part.unreadable += u64::from(saved.unreadable);
        part.total_bytes += bytes;
        let counted = part.top(top);
        counted.0 += bytes;
        counted.1 += files;
        into.progress.fetch_add(files, Ordering::Relaxed);

        for big in self.bigs_of(old) {
            if let Some(taking) = into.taking.as_deref_mut() {
                taking.offer_saved(big, tag.id);
            }
            // The report lists a hard-linked file once, where it counted.
            if let Some(ino) = big.ino {
                match counted_here.binary_search(&ino) {
                    Ok(at) => {
                        counted_here.remove(at);
                    }
                    Err(_) => continue,
                }
            }
            if part.may_enter(big.bytes, into.top_files) {
                let Some(name) = path_of(&big.name) else {
                    self.fail("a saved name is not a path here");
                    return;
                };
                keep_largest(
                    &mut part.largest,
                    (big.bytes, path.join(name)),
                    into.top_files,
                );
            }
        }

        for &child in self.base.children(old) {
            let Some(name) = path_of(self.base.name(child)) else {
                self.fail("a saved name is not a path here");
                return;
            };
            part.dir_count += 1;
            let id = into.taking.as_deref_mut().map_or(0, Taking::child);
            into.next.push(Walked {
                path: path.join(name),
                tag: Tag {
                    top: Some(top),
                    id,
                    parent: tag.id,
                    old: Some(child),
                    saved: true,
                },
            });
        }
        if let Some(taking) = into.taking.as_deref_mut() {
            taking.copy(tag.id, tag.parent, self.base.name(old), &saved, &links);
        }
        part.reused += 1;
    }

    /// The base's largest files in the folder with id `old`.
    fn bigs_of(&self, old: u32) -> impl Iterator<Item = &'a Big> + '_ {
        let from = self.bigs.partition_point(|(folder, _)| *folder < old);
        let largest = self.base.largest();
        self.bigs[from..]
            .iter()
            .take_while(move |(folder, _)| *folder == old)
            .map(move |(_, at)| &largest[*at as usize])
    }

    /// Whether the walk's answer is exact, or why not.
    pub(in crate::analyze) fn verdict(
        &self,
        report: &Report,
        tally: &Tally,
        top_files: usize,
    ) -> std::result::Result<(), &'static str> {
        if let Some(why) = *self.why.lock().unwrap_or_else(PoisonError::into_inner) {
            return Err(why);
        }
        if gained_a_link(&tally.sightings) {
            return Err(
                "a file a folder not read again may count as its own has since gained a hard link",
            );
        }
        // Every file the base did not list is no larger than its floor, and
        // a folder taken from the base offered only the ones it listed; so
        // the largest are exact only when the last of them is above it.
        if top_files > 0
            && let Some(floor) = self.base.trailer().floor
            && report
                .largest_files
                .get(top_files - 1)
                .is_none_or(|last| last.bytes <= floor)
        {
            return Err("the largest files cannot be told exactly from the tree");
        }
        Ok(())
    }
}

/// Whether any file was met fewer times than it has links: then one of its
/// other names may be in a folder taken from the base, counted there as a
/// file of its own, and the total would count it twice. A link outside the
/// folder scanned is enough to make this so: a full scan is the answer then
/// too, which costs time, never exactness.
fn gained_a_link(sightings: &[Sighting]) -> bool {
    let mut met: Vec<(u64, u64, u64)> = sightings
        .iter()
        .map(|sighting| (sighting.dev, sighting.ino, sighting.links))
        .collect();
    met.sort_unstable();
    met.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1))
        .any(|same| (same.len() as u64) < same.iter().map(|met| met.2).max().unwrap_or(0))
}

/// The folders, by id in the base, of each of the base's largest files that
/// is not as it was saved: gone, a folder now, or of another size,
/// time or hard-link identity. Looked at on a few threads: hours after a
/// scan, the system has forgotten most of them.
fn changed(base: &Tree, threads: usize) -> Vec<u32> {
    let largest = base.largest();
    if largest.is_empty() {
        return Vec::new();
    }
    let each = largest.len().div_ceil(threads.max(1));
    let look = |bigs: &[Big]| -> Vec<u32> {
        bigs.iter()
            .filter(|big| !as_saved(base, big))
            .map(|big| big.folder)
            .collect()
    };
    std::thread::scope(|scope| {
        let others: Vec<_> = largest[each.min(largest.len())..]
            .chunks(each)
            .map(|bigs| scope.spawn(move || look(bigs)))
            .collect();
        let mut dirty = look(&largest[..each.min(largest.len())]);
        for other in others {
            match other.join() {
                Ok(more) => dirty.extend(more),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        dirty
    })
}

/// Whether one of the base's largest files is still as it was saved.
fn as_saved(base: &Tree, big: &Big) -> bool {
    let Some(path) = base.path(big.folder) else {
        return false;
    };
    let Some(name) = path_of(&big.name) else {
        return false;
    };
    // A link or other entry that is listed (a small tree lists every one)
    // is held to its own details like a file; a folder in its place is a
    // change.
    let Ok(meta) = path.join(name).symlink_metadata() else {
        return false;
    };
    if meta.is_dir() {
        return false;
    }
    let facts = Facts::of(&meta);
    facts.disk_size == big.bytes
        && facts.modified.map(ns_of) == big.modified_ns
        && (facts.links() > 1).then(|| facts.ino()) == big.ino
}

impl Totals {
    pub(in crate::analyze) fn of(report: &Report) -> Totals {
        Totals {
            files: report.file_count,
            dirs: report.dir_count,
            unreadable: report.unreadable,
            bytes: report.total_bytes,
        }
    }
}
