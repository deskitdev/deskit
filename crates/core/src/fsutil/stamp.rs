//! What a folder's own details say, kept so that a later look can tell
//! whether the folder may have changed without reading it again.
//!
//! A folder's modified time alone is not enough: a folder moved in by a
//! rename keeps its own time, archive tools put old times back, and a change
//! of rights moves only the changed time. So a folder is known by its file
//! id, both times and its mode together. Only Unix gives all four; elsewhere
//! there is no stamp, and nothing that needs one is saved.

use std::fs::Metadata;
use std::time::{SystemTime, UNIX_EPOCH};

/// A folder as its own details describe it, read without following a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    /// A digest of the file id, the modified and changed times to the
    /// nanosecond, and the mode. Only equality means anything: equal
    /// digests say none of the four moved.
    pub digest: u64,
    /// The device the folder is on.
    pub dev: u64,
    /// Nanoseconds since 1970, negative before it.
    pub modified_ns: i128,
    pub changed_ns: i128,
}

/// The stamp of a folder from its own details, or `None` where the system
/// does not give them all.
#[cfg(unix)]
pub(crate) fn stamp_of(meta: &Metadata) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let mut digest = Fnv::new();
    digest.write(&meta.ino().to_le_bytes());
    digest.write(&meta.mtime().to_le_bytes());
    digest.write(&meta.mtime_nsec().to_le_bytes());
    digest.write(&meta.ctime().to_le_bytes());
    digest.write(&meta.ctime_nsec().to_le_bytes());
    digest.write(&meta.mode().to_le_bytes());
    let ns = |secs: i64, nanos: i64| i128::from(secs) * 1_000_000_000 + i128::from(nanos);
    Some(Stamp {
        digest: digest.finish(),
        dev: meta.dev(),
        modified_ns: ns(meta.mtime(), meta.mtime_nsec()),
        changed_ns: ns(meta.ctime(), meta.ctime_nsec()),
    })
}

#[cfg(not(unix))]
pub(crate) fn stamp_of(_meta: &Metadata) -> Option<Stamp> {
    None
}

/// The device something is on, where the system says.
#[cfg(unix)]
pub(crate) fn device_of(meta: &Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.dev())
}

#[cfg(not(unix))]
pub(crate) fn device_of(_meta: &Metadata) -> Option<u64> {
    None
}

/// Whether two sets of details are of the same file: the one a path named
/// when it was looked at without following a link, and the one opened. Where
/// the system cannot say, they never are.
#[cfg(unix)]
pub(crate) fn same_file(looked: &Metadata, opened: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    looked.dev() == opened.dev() && looked.ino() == opened.ino()
}

#[cfg(not(unix))]
pub(crate) fn same_file(_looked: &Metadata, _opened: &Metadata) -> bool {
    false
}

/// Nanoseconds since 1970, negative before it.
pub(crate) fn time_ns(time: SystemTime) -> i128 {
    let nanos = |d: std::time::Duration| i128::try_from(d.as_nanos()).unwrap_or(i128::MAX);
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => nanos(after),
        Err(before) => -nanos(before.duration()),
    }
}

/// FNV-1a, 64 bits: small, written here rather than taken from a crate, and
/// enough to tell a changed folder or a damaged file from the real thing. It
/// is not meant to stand up to someone forging a match.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Fnv(u64);

impl Fnv {
    pub(crate) const fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }

    pub(crate) fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
#[path = "stamp_tests.rs"]
mod tests;
