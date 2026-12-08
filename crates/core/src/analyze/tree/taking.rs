//! One thread's part of a tree being written: the folder it is reading,
//! counted as the scan counts it, and the records it has encoded and not yet
//! handed to the [`Sink`].

use std::fs::Metadata;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use super::format::{Big, CHUNK, MAX_NAME, RecordOut, put_links_entry, put_record};
use super::load::{Link, Saved};
use super::sink::{BUFFER, Sink};
use super::{IN_PLACE, MARGIN, OTHER_DEV, SETTLED, UNREAD};
use crate::fsutil::{Facts, Name, stamp_of, time_ns};

/// One thread's part of the tree: the records it has encoded and not yet
/// handed over, and the folder it is reading.
pub(crate) struct Taking<'a> {
    sink: &'a Sink,
    pub(super) bytes: Vec<u8>,
    /// The largest file this thread let pass without offering it.
    pub(super) dropped: Option<u64>,
    id: u32,
    parent: u32,
    name: Vec<u8>,
    stamp: u64,
    flags: u8,
    modified_ns: Option<i128>,
    files: u64,
    bytes_single: u64,
    unreadable: u64,
    links: Vec<(u64, u64)>,
}

impl<'a> Taking<'a> {
    pub(crate) fn new(sink: &'a Sink) -> Self {
        Taking {
            sink,
            bytes: Vec::with_capacity(BUFFER + 4096),
            dropped: None,
            id: 0,
            parent: 0,
            name: Vec::new(),
            stamp: 0,
            flags: 0,
            modified_ns: None,
            files: 0,
            bytes_single: 0,
            unreadable: 0,
            links: Vec::new(),
        }
    }

    /// Starts the record of the folder at `path`, from its own details,
    /// looked at before it is read so a change while it is read shows next
    /// time. A folder whose details cannot be read is never settled.
    pub(crate) fn begin(&mut self, path: &Path, id: u32, parent: u32) {
        let meta = path.symlink_metadata().ok();
        self.begin_with(path, meta.as_ref(), id, parent);
    }

    /// [`begin`](Taking::begin) with the folder's own details already looked
    /// at, by a quick rescan that looked to decide whether to read it.
    pub(crate) fn begin_with(
        &mut self,
        path: &Path,
        meta: Option<&Metadata>,
        id: u32,
        parent: u32,
    ) {
        self.id = id;
        self.parent = parent;
        self.name.clear();
        if id != 0
            && let Some(name) = path.file_name()
        {
            self.name.extend_from_slice(name.as_encoded_bytes());
        }
        self.files = 0;
        self.bytes_single = 0;
        self.unreadable = 0;
        self.links.clear();
        self.flags = 0;
        self.stamp = 0;
        self.modified_ns = None;
        if let Some(stamp) = meta.and_then(stamp_of) {
            self.stamp = stamp.digest;
            self.modified_ns = Some(stamp.modified_ns);
            let settled_by = self.sink.now_ns - MARGIN.as_nanos() as i128;
            if stamp.modified_ns < settled_by && stamp.changed_ns < settled_by {
                self.flags |= SETTLED;
            }
            if stamp.dev != self.sink.root_dev {
                self.flags |= OTHER_DEV;
            }
        }
    }

    /// An id for a subfolder of this one, which the walk will read later.
    pub(crate) fn child(&mut self) -> u32 {
        self.sink.next_id()
    }

    /// A file directly in this folder, counted as the scan counts it.
    pub(crate) fn file(&mut self, name: &Name<'_>, facts: &Facts) {
        self.files += 1;
        let bytes = facts.disk_size;
        let linked = facts.links() > 1;
        if linked {
            self.links.push((facts.ino(), bytes));
            if self.links.len() >= CHUNK {
                self.spill();
            }
        } else {
            self.bytes_single += bytes;
        }
        if let (Some(modified), Some(folder)) = (facts.modified, self.modified_ns)
            && time_ns(modified) > folder + MARGIN.as_nanos() as i128
        {
            self.flags |= IN_PLACE;
        }
        if bytes < self.sink.bar.load(Ordering::Relaxed) {
            self.dropped = self.dropped.max(Some(bytes));
            return;
        }
        let modified_ns = facts.modified.map(ns_of);
        self.sink.offer(Big {
            bytes,
            folder: self.id,
            name: name.to_os_string().as_encoded_bytes().into(),
            modified_ns,
            ino: linked.then(|| facts.ino()),
        });
    }

    /// One of the base's largest files, in a folder a quick rescan did not
    /// read again, now in the folder with id `folder` of this tree.
    pub(crate) fn offer_saved(&mut self, big: &Big, folder: u32) {
        if big.bytes < self.sink.bar.load(Ordering::Relaxed) {
            self.dropped = self.dropped.max(Some(big.bytes));
            return;
        }
        self.sink.offer(Big {
            folder,
            ..big.clone()
        });
    }

    /// The record of a folder a quick rescan did not read again, as the base
    /// saved it, under its id and its parent's in this tree. Its stamp and
    /// flags are the base's: it was judged settled against the base's own
    /// read, and nothing about it has changed since, so it is not judged
    /// again against this scan's start.
    pub(crate) fn copy(
        &mut self,
        id: u32,
        parent: u32,
        name: &[u8],
        saved: &Saved,
        links: &[Link],
    ) {
        let (first, more) = links.split_at(links.len().min(CHUNK));
        for chunk in more.chunks(CHUNK) {
            put_links_entry(&mut self.bytes, id, chunk);
            self.hand_over();
        }
        put_record(
            &mut self.bytes,
            &RecordOut {
                id,
                parent,
                stamp: saved.stamp,
                flags: saved.flags,
                name,
                files: saved.files.into(),
                bytes_single: saved.bytes_single,
                unreadable: saved.unreadable.into(),
                links: first,
            },
        );
        self.hand_over();
    }

    /// Writes out the hard links held so far as an entry of their own, so a
    /// folder with very many costs no more memory than one with a few.
    fn spill(&mut self) {
        self.links.sort_unstable();
        put_links_entry(&mut self.bytes, self.id, &self.links);
        self.links.clear();
        self.hand_over();
    }

    /// Hands the records encoded so far to the sink once there are enough.
    fn hand_over(&mut self) {
        if self.bytes.len() >= BUFFER {
            self.sink.write(&self.bytes);
            self.bytes.clear();
        }
    }

    /// An entry of this folder that could not be read: the folder is read
    /// again next time rather than trusted.
    pub(crate) fn unreadable(&mut self) {
        self.unreadable += 1;
        self.flags |= UNREAD;
    }

    /// Ends the folder's record; `read` is false when the folder itself
    /// could not be read.
    pub(crate) fn end(&mut self, read: bool) {
        if !read {
            self.unreadable();
        }
        if self.name.len() > MAX_NAME {
            self.sink
                .give_up("a folder's name is longer than a tree holds");
            return;
        }
        self.links.sort_unstable();
        put_record(
            &mut self.bytes,
            &RecordOut {
                id: self.id,
                parent: self.parent,
                stamp: self.stamp,
                flags: self.flags,
                name: &self.name,
                files: self.files,
                bytes_single: self.bytes_single,
                unreadable: self.unreadable,
                links: &self.links,
            },
        );
        self.hand_over();
    }
}

/// A time as a largest file keeps it: nanoseconds since 1970, held to what
/// an `i64` holds.
pub(super) fn ns_of(time: SystemTime) -> i64 {
    let ns = time_ns(time);
    i64::try_from(ns).unwrap_or(if ns < 0 { i64::MIN } else { i64::MAX })
}
