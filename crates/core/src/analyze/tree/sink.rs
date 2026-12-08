//! Writing a tree while a full scan runs. Each thread of the walk encodes
//! the records of the folders it reads into a buffer of its own and hands
//! the buffer over whole when it is full, so nothing per folder is held for
//! the length of the scan. The largest files are kept in one heap all the
//! threads share, entered only by a file larger than the smallest kept.
//!
//! The file is written beside its slot and takes the slot's place only when
//! the scan finished and everything went into it. Until then a guard owns
//! it: a stop, a panic or any failure removes it. Nothing here can make a
//! scan fail; what goes wrong is one line in the debug log and no tree.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use super::format::{Big, Totals, Trailer, header, put_big, put_trailer, seal};
use super::taking::Taking;
use super::{Limits, file, tree_slots};
use crate::fsutil::{Fnv, device_of, temp_beside, time_ns};

/// A thread's records are handed over once they come to this much.
pub(super) const BUFFER: usize = 64 * 1024;

/// Where a full scan's tree goes, and what it is gathering.
pub(crate) struct Sink {
    data_dir: PathBuf,
    slot: PathBuf,
    root: PathBuf,
    pub(super) root_dev: u64,
    pub(super) now_ns: i128,
    full_scan_unix: u64,
    /// How many of the largest files are kept.
    kept: usize,
    min_folders: u64,
    cap: u64,
    /// The next folder's id; the root's is 0.
    next_id: AtomicU64,
    out: Mutex<Out>,
    largest: Mutex<Kept>,
    /// A file smaller than this cannot enter the largest: the smallest kept,
    /// plus one, once the heap is full.
    pub(super) bar: AtomicU64,
}

struct Out {
    temp: Option<Temp>,
    hash: Fnv,
    written: u64,
    /// Why no tree will be saved, once something went wrong.
    broken: Option<String>,
}

#[derive(Default)]
struct Kept {
    heap: BinaryHeap<Reverse<Big>>,
    /// The largest file that left the heap or never entered it.
    dropped: Option<u64>,
}

/// The file being written, removed unless it took its slot's place.
struct Temp {
    file: File,
    path: PathBuf,
    kept: bool,
}

impl Drop for Temp {
    fn drop(&mut self) {
        if !self.kept {
            // Made by `create_new`, so it is ours; if something has since
            // been put at its path, removing the path never follows a link.
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Sink {
    /// A sink for a full scan of `root`, or `None` when no tree is to be
    /// written: not on Unix, the root on another device than the home
    /// folder, or no slot that can be written. `root` is a real path.
    pub(crate) fn start(
        env: &crate::Env,
        root: &Path,
        top_files: usize,
        now: SystemTime,
        limits: &Limits,
    ) -> Option<Sink> {
        if !cfg!(unix) {
            return None;
        }
        let dev = |path: &Path| path.symlink_metadata().ok().as_ref().and_then(device_of);
        let root_dev = dev(root)?;
        if dev(env.home()) != Some(root_dev) {
            log::debug!("analyze: no folder tree is kept: the folder is on another disk than home");
            return None;
        }
        let data_dir = env.data_dir();
        let slot = choose(&data_dir, root)?;
        Some(Sink {
            data_dir,
            slot,
            root: root.to_path_buf(),
            root_dev,
            now_ns: time_ns(now),
            full_scan_unix: now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
            kept: top_files.max(super::LARGEST),
            min_folders: limits.min_folders,
            cap: limits.cap,
            next_id: AtomicU64::new(1),
            out: Mutex::new(Out {
                temp: None,
                hash: Fnv::new(),
                written: 0,
                broken: None,
            }),
            largest: Mutex::default(),
            bar: AtomicU64::new(0),
        })
    }

    /// Makes this the sink of a quick rescan from `base`: the tree it writes
    /// keeps the base's last full count, so a chain of quick rescans never
    /// moves it, and its largest files keep the base's floor. A file of a
    /// folder that is not read again and is not among the base's largest is
    /// no larger than that floor, and is never offered; so nothing below it
    /// is listed, and every file not listed stays at or under the floor.
    pub(crate) fn following(mut self, base: &Trailer) -> Sink {
        self.full_scan_unix = base.full_scan_unix;
        let kept = self
            .largest
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        kept.dropped = base.floor;
        self.bar = AtomicU64::new(base.floor.unwrap_or(0));
        self
    }

    /// An id for a folder just found.
    pub(super) fn next_id(&self) -> u32 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        u32::try_from(id).unwrap_or_else(|_| {
            self.give_up("there are more folders than a tree can hold");
            0
        })
    }

    pub(super) fn give_up(&self, why: &str) {
        let mut out = lock(&self.out);
        if out.broken.is_none() {
            out.broken = Some(why.to_string());
        }
        // The file is of no use now; it goes at once rather than at the end.
        out.temp = None;
    }

    /// Adds `bytes` to the file, opening it on first use, so a scan too small
    /// to keep a tree of seldom makes one at all.
    pub(super) fn write(&self, bytes: &[u8]) {
        let mut out = lock(&self.out);
        if let Err(why) = self.write_locked(&mut out, bytes, true) {
            out.broken = Some(why);
            out.temp = None;
        }
    }

    fn write_locked(&self, out: &mut Out, bytes: &[u8], hashed: bool) -> Result<(), String> {
        if let Some(why) = &out.broken {
            return Err(why.clone());
        }
        if out.temp.is_none() {
            out.temp = Some(self.open()?);
            let head = header();
            out.hash.write(&head);
            out.written = head.len() as u64;
            self.write_file(out, &head)?;
        }
        if out.written + bytes.len() as u64 > self.cap {
            return Err(format!("it would be larger than {} bytes", self.cap));
        }
        if hashed {
            out.hash.write(bytes);
        }
        out.written += bytes.len() as u64;
        self.write_file(out, bytes)
    }

    fn write_file(&self, out: &mut Out, bytes: &[u8]) -> Result<(), String> {
        let temp = out.temp.as_mut().ok_or("the file is gone")?;
        temp.file.write_all(bytes).map_err(|e| e.to_string())
    }

    /// The file beside the slot, made where nothing is, so nothing is
    /// written through a link.
    fn open(&self) -> Result<Temp, String> {
        fs::create_dir_all(&self.data_dir).map_err(|e| e.to_string())?;
        if !super::super::saved::own_folder(&self.data_dir) {
            return Err("Deskit's folder is reached through a link".into());
        }
        let path = temp_beside(&self.slot);
        // What an interrupted save left, or a link put in its place, goes.
        if path.symlink_metadata().is_ok_and(|meta| !meta.is_dir()) {
            let _ = fs::remove_file(&path);
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| e.to_string())?;
        Ok(Temp {
            file,
            path,
            kept: false,
        })
    }

    /// Offers one file to the largest list.
    pub(super) fn offer(&self, big: Big) {
        let mut kept = lock(&self.largest);
        kept.heap.push(Reverse(big));
        if kept.heap.len() > self.kept
            && let Some(Reverse(out)) = kept.heap.pop()
        {
            kept.dropped = kept.dropped.max(Some(out.bytes));
        }
        // Never lowered: a quick rescan's starts at the base's floor.
        if kept.heap.len() == self.kept
            && let Some(Reverse(smallest)) = kept.heap.peek()
        {
            self.bar
                .fetch_max(smallest.bytes.saturating_add(1), Ordering::Relaxed);
        }
    }

    /// Takes what a thread still holds once the walk is over: its last
    /// records and the largest file it let pass.
    pub(crate) fn close(&self, taking: Taking<'_>) {
        {
            let mut kept = lock(&self.largest);
            kept.dropped = kept.dropped.max(taking.dropped);
        }
        let folders = self.next_id.load(Ordering::Relaxed);
        if folders < self.min_folders {
            // Nothing is to be kept: whatever was opened goes now.
            self.give_up(&format!(
                "{folders} folders, fewer than the {} worth keeping",
                self.min_folders
            ));
            return;
        }
        if !taking.bytes.is_empty() {
            self.write(&taking.bytes);
        }
    }

    /// Finishes the file and puts it in its slot, after a walk that was not
    /// stopped and every thread's [`close`](Sink::close). Gives the slot, or
    /// why there is no tree.
    pub(crate) fn finish(self, totals: Totals) -> Result<PathBuf, String> {
        let records = self.next_id.load(Ordering::Relaxed);
        let (heap, dropped) = {
            let mut kept = lock(&self.largest);
            (std::mem::take(&mut kept.heap), kept.dropped)
        };
        let mut out = lock(&self.out);
        let ended = self.end(&mut out, records, totals, heap, dropped);
        if ended.is_err() {
            out.temp = None;
        }
        ended.map(|()| self.slot.clone())
    }

    fn end(
        &self,
        out: &mut Out,
        records: u64,
        totals: Totals,
        heap: BinaryHeap<Reverse<Big>>,
        floor: Option<u64>,
    ) -> Result<(), String> {
        if let Some(why) = out.broken.take() {
            return Err(why);
        }
        if records != totals.dirs + 1 {
            return Err(format!(
                "{records} folders recorded, {} counted",
                totals.dirs + 1
            ));
        }
        // Largest first. Nothing below the floor is listed, so the floor
        // bounds every file that is not (only a quick rescan's floor can be
        // above what it kept).
        let largest: Vec<Big> = heap
            .into_sorted_vec()
            .into_iter()
            .map(|Reverse(big)| big)
            .filter(|big| floor.is_none_or(|floor| big.bytes >= floor))
            .collect();
        let mut bytes = Vec::new();
        for big in &largest {
            put_big(&mut bytes, big);
        }
        // Writing nothing still opens the file and writes its start.
        self.write_locked(out, &[], true)?;
        let records_end = out.written;
        self.write_locked(out, &bytes, true)?;
        let too_many = |e: std::num::TryFromIntError| e.to_string();
        let trailer = Trailer {
            root: self.root.clone(),
            dev: self.root_dev,
            scanned_ns: i64::try_from(self.now_ns).unwrap_or(i64::MAX),
            full_scan_unix: self.full_scan_unix,
            kept: u32::try_from(self.kept).map_err(too_many)?,
            records: u32::try_from(records).map_err(too_many)?,
            totals,
            records_end,
            largest: u32::try_from(largest.len()).map_err(too_many)?,
            floor,
        };
        let mut end = Vec::new();
        put_trailer(&mut end, &trailer);
        let trailer_len = u32::try_from(end.len()).map_err(too_many)?;
        self.write_locked(out, &end, true)?;
        self.write_locked(out, &trailer_len.to_le_bytes(), true)?;
        let checksum = out.hash.finish();
        self.write_locked(out, &seal(checksum), false)?;
        self.place(out)
    }

    /// The finished file takes the slot's place, unless the slot is now
    /// something this did not write, such as a link or a folder.
    fn place(&self, out: &mut Out) -> Result<(), String> {
        let temp = out.temp.as_mut().ok_or("the file is gone")?;
        temp.file.flush().map_err(|e| e.to_string())?;
        if !super::super::saved::own_folder(&self.data_dir) {
            return Err("Deskit's folder is reached through a link".into());
        }
        if self
            .slot
            .symlink_metadata()
            .is_ok_and(|meta| !meta.is_file())
        {
            return Err(format!(
                "{} is not a plain file, so it is left alone",
                self.slot.display()
            ));
        }
        fs::rename(&temp.path, &self.slot).map_err(|e| e.to_string())?;
        temp.kept = true;
        Ok(())
    }
}

/// Which slot a new tree for `root` goes in: the one already holding
/// `root`'s, else an empty one, else the older. A slot that is a link or a
/// folder is never one; with neither left there is no tree.
fn choose(data_dir: &Path, root: &Path) -> Option<PathBuf> {
    let slots: Vec<(PathBuf, Option<Trailer>)> = tree_slots(data_dir)
        .into_iter()
        .filter(|slot| match slot.symlink_metadata() {
            Ok(meta) => meta.is_file(),
            Err(_) => true,
        })
        .map(|slot| {
            let head = file::head(&slot, data_dir);
            (slot, head)
        })
        .collect();
    if slots.is_empty() {
        log::debug!("analyze: no folder tree is kept: neither of its places is a plain file");
    }
    let same = slots
        .iter()
        .position(|(_, head)| head.as_ref().is_some_and(|head| head.root == root));
    let empty = slots.iter().position(|(_, head)| head.is_none());
    let older = slots
        .iter()
        .enumerate()
        .min_by_key(|(_, (_, head))| head.as_ref().map(|head| head.scanned_ns))
        .map(|(at, _)| at);
    let at = same.or(empty).or(older)?;
    slots.into_iter().nth(at).map(|(slot, _)| slot)
}

// Only the slot tests use these, and they run on Unix alone.
#[cfg(all(test, unix))]
impl Sink {
    /// The file being written, while there is one.
    pub(super) fn temp_path(&self) -> Option<PathBuf> {
        lock(&self.out).temp.as_ref().map(|temp| temp.path.clone())
    }

    pub(super) fn slot(&self) -> &Path {
        &self.slot
    }
}
