//! The tree's file, byte by byte. Hand-written, little-endian, and read back
//! only through [`Cursor`], which checks every length against what is there.
//!
//! ```text
//! header   "DKITTREE"  u32 version
//! records  any order, as the walk's threads hand them over, each one
//!            varint (body length << 1 | kind), then the body. Kind 0, a
//!            folder:
//!            varint id, varint parent, u64 stamp, u8 flags,
//!            varint name length, name bytes,
//!            varint files, varint bytes_single, varint unreadable,
//!            varint link count, then each link sorted by file id:
//!              varint id less the one before, varint size on disk
//!            Kind 1, more of a folder's hard links, written as a folder
//!            with very many is read so no thread holds them all:
//!            varint folder id, varint link count (at least one), then the
//!            links as in a folder's record. A folder's links are its own
//!            record's and those of every kind-1 entry naming it.
//! largest  largest first: varint folder, varint name length, name bytes,
//!            varint bytes, u8 which (1: has a time, 2: hard-linked),
//!            [i64 modified ns], [varint file id]
//! trailer  varint root length, root bytes, u64 device, i64 scanned ns,
//!            u64 full scan unix, varint kept, varint records,
//!            varint files, varint dirs, varint unreadable, varint bytes,
//!            u64 where the records end, varint largest count,
//!            u8 has floor, [varint floor]
//! tail     u32 trailer length,
//!            u64 checksum of everything before it, "TREE-END"
//! ```

use std::path::PathBuf;

/// What a whole scan counted, kept in the trailer to check the records by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Totals {
    pub files: u64,
    pub dirs: u64,
    pub unreadable: u64,
    /// Hard-linked files counted once.
    pub bytes: u64,
}

pub(super) const MAGIC: &[u8; 8] = b"DKITTREE";
pub(super) const END: &[u8; 8] = b"TREE-END";
/// Raised when the layout changes; a tree of another version is ignored.
pub(super) const VERSION: u32 = 1;
pub(super) const HEADER_LEN: u64 = 12;
/// The trailer's length, the checksum and the end mark.
pub(super) const TAIL_LEN: u64 = 20;
/// The checksum and the end mark: what the checksum does not cover.
pub(super) const SEAL_LEN: u64 = 16;
/// Longer than any name a file system in use gives (255 UTF-16 units on
/// HFS+, at most 765 bytes); a longer one means the file is not a tree.
pub(super) const MAX_NAME: usize = 1024;
pub(super) const MAX_ROOT: usize = 64 * 1024;
/// Every record takes at least this many bytes, which bounds how many a
/// file of a given length can claim to hold before any is read.
pub(super) const MIN_RECORD: u64 = 1 + 1 + 1 + 8 + 1 + 1 + 1 + 1 + 1 + 1;
/// A largest-list entry likewise.
pub(super) const MIN_BIG: u64 = 1 + 1 + 1 + 1 + 1;

pub(super) fn header() -> [u8; HEADER_LEN as usize] {
    let mut out = [0; HEADER_LEN as usize];
    out[..8].copy_from_slice(MAGIC);
    out[8..].copy_from_slice(&VERSION.to_le_bytes());
    out
}

pub(super) fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub(super) fn varint_len(value: u64) -> usize {
    (64 - (value | 1).leading_zeros() as usize).div_ceil(7)
}

fn put_name(out: &mut Vec<u8>, name: &[u8]) {
    put_varint(out, name.len() as u64);
    out.extend_from_slice(name);
}

/// How many of a folder's hard links a thread holds before it writes them
/// out as an entry of their own: one folder can hold hundreds of thousands
/// (a package store's), and holding them all to sort them would cost
/// megabytes on every thread that meets one.
pub(super) const CHUNK: usize = 4096;

/// Which kind of entry the records hold: the low bit of the varint before
/// each body.
pub(super) const FOLDER_ENTRY: u64 = 0;
pub(super) const LINKS_ENTRY: u64 = 1;

/// The length of `links` as written: each id less the one before, and size.
fn links_len(links: &[(u64, u64)]) -> usize {
    let mut len = 0;
    let mut last = 0;
    for &(ino, size) in links {
        len += varint_len(ino - last) + varint_len(size);
        last = ino;
    }
    len
}

fn put_links(out: &mut Vec<u8>, links: &[(u64, u64)]) {
    put_varint(out, links.len() as u64);
    let mut last = 0;
    for &(ino, size) in links {
        put_varint(out, ino - last);
        put_varint(out, size);
        last = ino;
    }
}

/// Some of a folder's hard links, sorted, as an entry of their own.
pub(super) fn put_links_entry(out: &mut Vec<u8>, folder: u32, links: &[(u64, u64)]) {
    let body = varint_len(folder.into()) + varint_len(links.len() as u64) + links_len(links);
    put_varint(out, (body as u64) << 1 | LINKS_ENTRY);
    let body_at = out.len();
    put_varint(out, folder.into());
    put_links(out, links);
    debug_assert_eq!(out.len() - body_at, body);
}

/// One folder's record as written.
pub(super) struct RecordOut<'a> {
    pub id: u32,
    pub parent: u32,
    pub stamp: u64,
    pub flags: u8,
    pub name: &'a [u8],
    pub files: u64,
    pub bytes_single: u64,
    pub unreadable: u64,
    /// (file id, size on disk), sorted.
    pub links: &'a [(u64, u64)],
}

pub(super) fn put_record(out: &mut Vec<u8>, record: &RecordOut<'_>) {
    let body = varint_len(record.id.into())
        + varint_len(record.parent.into())
        + 8
        + 1
        + varint_len(record.name.len() as u64)
        + record.name.len()
        + varint_len(record.files)
        + varint_len(record.bytes_single)
        + varint_len(record.unreadable)
        + varint_len(record.links.len() as u64)
        + links_len(record.links);
    let start = out.len();
    put_varint(out, (body as u64) << 1 | FOLDER_ENTRY);
    let body_at = out.len();
    put_varint(out, record.id.into());
    put_varint(out, record.parent.into());
    out.extend_from_slice(&record.stamp.to_le_bytes());
    out.push(record.flags);
    put_name(out, record.name);
    put_varint(out, record.files);
    put_varint(out, record.bytes_single);
    put_varint(out, record.unreadable);
    put_links(out, record.links);
    debug_assert_eq!(out.len() - body_at, body, "record at {start}");
}

/// One of the largest files, by the folder it is in and its name there.
/// Ordered by size first, so a heap of them keeps the largest.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Big {
    pub bytes: u64,
    pub folder: u32,
    pub name: Box<[u8]>,
    /// Nanoseconds since 1970, when the system gave a time.
    pub modified_ns: Option<i64>,
    /// The file id, for a file with more than one hard link.
    pub ino: Option<u64>,
}

const HAS_TIME: u8 = 1;
const LINKED: u8 = 2;

pub(super) fn put_big(out: &mut Vec<u8>, big: &Big) {
    put_varint(out, big.folder.into());
    put_name(out, &big.name);
    put_varint(out, big.bytes);
    let which = big.modified_ns.map_or(0, |_| HAS_TIME) | big.ino.map_or(0, |_| LINKED);
    out.push(which);
    if let Some(ns) = big.modified_ns {
        out.extend_from_slice(&ns.to_le_bytes());
    }
    if let Some(ino) = big.ino {
        put_varint(out, ino);
    }
}

pub(super) fn get_big(cursor: &mut Cursor<'_>) -> Option<Big> {
    let folder = u32::try_from(cursor.varint()?).ok()?;
    let name = cursor.name()?.into();
    let bytes = cursor.varint()?;
    let which = cursor.byte()?;
    if which & !(HAS_TIME | LINKED) != 0 {
        return None;
    }
    let modified_ns = if which & HAS_TIME != 0 {
        Some(cursor.i64()?)
    } else {
        None
    };
    let ino = if which & LINKED != 0 {
        Some(cursor.varint()?)
    } else {
        None
    };
    Some(Big {
        bytes,
        folder,
        name,
        modified_ns,
        ino,
    })
}

/// What closes the file: the scan as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Trailer {
    pub root: PathBuf,
    pub dev: u64,
    /// When the scan that wrote it started, in nanoseconds since 1970.
    pub scanned_ns: i64,
    /// When the last full count of every folder was made, in seconds since
    /// 1970. For a full scan, its own start.
    pub full_scan_unix: u64,
    /// How many largest files were kept at most.
    pub kept: u32,
    pub records: u32,
    pub totals: Totals,
    pub records_end: u64,
    pub largest: u32,
    /// Every file not in the largest list is no larger than this; `None`
    /// when every file is in it.
    pub floor: Option<u64>,
}

pub(super) fn put_trailer(out: &mut Vec<u8>, trailer: &Trailer) {
    put_name(out, trailer.root.as_os_str().as_encoded_bytes());
    out.extend_from_slice(&trailer.dev.to_le_bytes());
    out.extend_from_slice(&trailer.scanned_ns.to_le_bytes());
    out.extend_from_slice(&trailer.full_scan_unix.to_le_bytes());
    put_varint(out, trailer.kept.into());
    put_varint(out, trailer.records.into());
    let totals = &trailer.totals;
    for figure in [totals.files, totals.dirs, totals.unreadable, totals.bytes] {
        put_varint(out, figure);
    }
    out.extend_from_slice(&trailer.records_end.to_le_bytes());
    put_varint(out, trailer.largest.into());
    match trailer.floor {
        Some(floor) => {
            out.push(1);
            put_varint(out, floor);
        }
        None => out.push(0),
    }
}

pub(super) fn get_trailer(bytes: &[u8]) -> Option<Trailer> {
    let mut cursor = Cursor::new(bytes);
    let root_len = usize::try_from(cursor.varint()?).ok()?;
    if root_len > MAX_ROOT {
        return None;
    }
    let root = path_of(cursor.take(root_len)?)?;
    let dev = cursor.u64()?;
    let scanned_ns = cursor.i64()?;
    let full_scan_unix = cursor.u64()?;
    let kept = u32::try_from(cursor.varint()?).ok()?;
    let records = u32::try_from(cursor.varint()?).ok()?;
    let totals = Totals {
        files: cursor.varint()?,
        dirs: cursor.varint()?,
        unreadable: cursor.varint()?,
        bytes: cursor.varint()?,
    };
    let records_end = cursor.u64()?;
    let largest = u32::try_from(cursor.varint()?).ok()?;
    let floor = match cursor.byte()? {
        0 => None,
        1 => Some(cursor.varint()?),
        _ => return None,
    };
    if !cursor.is_empty() || !root.is_absolute() {
        return None;
    }
    Some(Trailer {
        root,
        dev,
        scanned_ns,
        full_scan_unix,
        kept,
        records,
        totals,
        records_end,
        largest,
        floor,
    })
}

/// The end of the file: the checksum of everything before it, the
/// trailer's length included, and the end mark.
pub(super) fn seal(checksum: u64) -> [u8; SEAL_LEN as usize] {
    let mut out = [0; SEAL_LEN as usize];
    out[..8].copy_from_slice(&checksum.to_le_bytes());
    out[8..].copy_from_slice(END);
    out
}

/// A name is one part of a path below the root: never empty, `.` or `..`,
/// and without a separator or a NUL, so that a file made by someone else
/// cannot name anything outside the root.
pub(super) fn sound_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name != b"."
        && name != b".."
        && !name.contains(&b'/')
        && !name.contains(&0)
        && (!cfg!(windows) || !name.contains(&b'\\'))
}

/// A path from the bytes it was written as.
#[cfg(unix)]
pub(super) fn path_of(bytes: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
pub(super) fn path_of(bytes: &[u8]) -> Option<PathBuf> {
    std::str::from_utf8(bytes).ok().map(PathBuf::from)
}

/// Reads what [`put_record`] and the rest wrote, refusing anything that runs
/// past the end. Every read gives `None` rather than panicking.
pub(super) struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    pub(super) fn at(&self) -> usize {
        self.at
    }

    pub(super) fn is_empty(&self) -> bool {
        self.at == self.bytes.len()
    }

    pub(super) fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(len)?;
        let taken = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(taken)
    }

    pub(super) fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    pub(super) fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    pub(super) fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    pub(super) fn varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            let bits = u64::from(byte & 0x7f);
            // The tenth byte may carry one bit only.
            if shift == 63 && bits > 1 {
                return None;
            }
            value |= bits << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    /// A name with its length before it, checked as [`sound_name`] checks.
    pub(super) fn name(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.varint()?).ok()?;
        if len > MAX_NAME {
            return None;
        }
        let name = self.take(len)?;
        sound_name(name).then_some(name)
    }
}
