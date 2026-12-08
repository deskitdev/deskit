//! What is asked of `getattrlistbulk`, and the reading of what it returns.
//!
//! Plain bytes only: every field is taken through a bounds-checked slice
//! and `from_ne_bytes`, so a record that does not match what it says of
//! itself is an error, never a read outside it. This part compiles and is
//! tested on every system.
//!
//! A record, as `getattrlist(2)` and `getattrlistbulk(2)` lay it out for
//! what is asked here (each attribute 4-byte aligned; every size below is a
//! multiple of 4, so no padding falls between them):
//!
//! ```text
//! u32              length of the whole record, its name included
//! attribute_set_t  the attributes returned: five u32, in the order
//!                  common, volume, folder, file, fork
//! u32              ATTR_CMN_ERROR, only when returned
//! attrreference_t  ATTR_CMN_NAME: i32 offset from this field, u32 length
//!                  with the closing NUL
//! i32              ATTR_CMN_DEVID (dev_t)
//! u32              ATTR_CMN_OBJTYPE (enum vtype)
//! i64, i64         ATTR_CMN_MODTIME (timespec: seconds, nanoseconds)
//! u64              ATTR_CMN_FILEID
//! u32              ATTR_FILE_LINKCOUNT
//! i64              ATTR_FILE_ALLOCSIZE (off_t)
//! ...              the name's bytes, after the fixed part
//! ```
//!
//! Each attribute after the set is there only when the set says it was
//! returned (no `FSOPT_PACK_INVAL_ATTRS`), so the layout is read from the
//! set, record by record.

use std::fmt;
use std::ops::Range;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{Facts, Found, Kind};

// From <sys/attr.h>. `libc` lacks ATTR_CMN_ERROR, and these are needed on
// every system for the parser; a test checks them against `libc` on macOS.
pub(crate) const CMN_NAME: u32 = 0x0000_0001;
pub(crate) const CMN_DEVID: u32 = 0x0000_0002;
pub(crate) const CMN_OBJTYPE: u32 = 0x0000_0008;
pub(crate) const CMN_MODTIME: u32 = 0x0000_0400;
pub(crate) const CMN_FILEID: u32 = 0x0200_0000;
pub(crate) const CMN_ERROR: u32 = 0x2000_0000;
pub(crate) const CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
pub(crate) const FILE_LINKCOUNT: u32 = 0x0000_0001;
pub(crate) const FILE_ALLOCSIZE: u32 = 0x0000_0004;

/// The common attributes asked for.
pub(crate) const COMMON: u32 =
    CMN_RETURNED_ATTRS | CMN_ERROR | CMN_NAME | CMN_DEVID | CMN_OBJTYPE | CMN_MODTIME | CMN_FILEID;
/// The file attributes asked for. None of a folder's are: a folder's own
/// size is not part of any count.
pub(crate) const FILE: u32 = FILE_LINKCOUNT | FILE_ALLOCSIZE;

// From enum vtype in <sys/vnode.h>.
const VREG: u32 = 1;
const VDIR: u32 = 2;
const VLNK: u32 = 5;

/// The record's length and the returned set.
pub(crate) const HEAD: usize = 4 + 5 * 4;

/// One entry of a buffer once the whole buffer has been checked: its name
/// as a range of that buffer, without the closing NUL.
#[derive(Debug, Clone)]
pub(crate) struct Raw {
    pub name: Range<usize>,
    pub found: Found,
}

/// How a buffer failed to be what the call promises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Malformed {
    /// A record would end past the buffer, or its length field does.
    PastBuffer,
    /// A record's length is too short for even its returned set, 0 included.
    BadLength,
    /// The attributes the set says were returned do not fit in the record.
    Truncated,
    /// The set says an attribute was returned that was not asked for, so
    /// the layout of what follows is unknown.
    Unasked,
    /// No name was returned.
    NoName,
    /// The name's offset or length points outside the record or into its
    /// fixed part.
    NameOutside,
    /// The name is empty, has no closing NUL or holds one inside.
    BadName,
}

impl fmt::Display for Malformed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Malformed::PastBuffer => "a record runs past the buffer",
            Malformed::BadLength => "a record's length is too short",
            Malformed::Truncated => "a record is shorter than its attributes",
            Malformed::Unasked => "a record holds an attribute that was not asked for",
            Malformed::NoName => "a record has no name",
            Malformed::NameOutside => "a name lies outside its record",
            Malformed::BadName => "a name is empty or not terminated",
        })
    }
}

impl std::error::Error for Malformed {}

/// Reads `count` records from the start of `buf`, adding each entry but
/// `.` and `..` to `out`. On an error what was added is to be dropped: no
/// entry of a buffer that does not hold together is handed over. Each entry
/// added took at least [`HEAD`] bytes of `buf`, so `out` never holds more
/// than `buf.len() / HEAD` of them.
pub(crate) fn parse(buf: &[u8], count: usize, out: &mut Vec<Raw>) -> Result<(), Malformed> {
    let mut at = 0usize;
    for _ in 0..count {
        let length = at
            .checked_add(4)
            .and_then(|end| buf.get(at..end))
            .ok_or(Malformed::PastBuffer)?;
        let length = u32::from_ne_bytes(word(length)?) as usize;
        if length < HEAD {
            return Err(Malformed::BadLength);
        }
        let end = at.checked_add(length).ok_or(Malformed::PastBuffer)?;
        let record = buf.get(at..end).ok_or(Malformed::PastBuffer)?;
        if let Some(raw) = record_of(record, at)? {
            out.push(raw);
        }
        at = end;
    }
    Ok(())
}

fn word(bytes: &[u8]) -> Result<[u8; 4], Malformed> {
    bytes.try_into().map_err(|_| Malformed::Truncated)
}

/// Reads fields from the front of one record, never past its end.
struct Fields<'a> {
    record: &'a [u8],
    at: usize,
}

impl Fields<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], Malformed> {
        let end = self.at.checked_add(N).ok_or(Malformed::Truncated)?;
        let bytes = self.record.get(self.at..end).ok_or(Malformed::Truncated)?;
        self.at = end;
        bytes.try_into().map_err(|_| Malformed::Truncated)
    }

    fn u32(&mut self) -> Result<u32, Malformed> {
        self.take().map(u32::from_ne_bytes)
    }

    fn i32(&mut self) -> Result<i32, Malformed> {
        self.take().map(i32::from_ne_bytes)
    }

    fn u64(&mut self) -> Result<u64, Malformed> {
        self.take().map(u64::from_ne_bytes)
    }

    fn i64(&mut self) -> Result<i64, Malformed> {
        self.take().map(i64::from_ne_bytes)
    }

    /// The field, when the returned set says it is there.
    fn when<T>(
        &mut self,
        returned: bool,
        read: impl FnOnce(&mut Self) -> Result<T, Malformed>,
    ) -> Result<Option<T>, Malformed> {
        if returned {
            read(self).map(Some)
        } else {
            Ok(None)
        }
    }
}

/// One record, which starts at `at` in the buffer; `None` for `.` and `..`.
fn record_of(record: &[u8], at: usize) -> Result<Option<Raw>, Malformed> {
    let mut fields = Fields { record, at: 4 };
    let common = fields.u32()?;
    let volume = fields.u32()?;
    let folder = fields.u32()?;
    let file = fields.u32()?;
    let fork = fields.u32()?;
    if common & !COMMON != 0 || volume != 0 || folder != 0 || file & !FILE != 0 || fork != 0 {
        return Err(Malformed::Unasked);
    }
    let has = |bit: u32| common & bit != 0;
    if !has(CMN_NAME) {
        return Err(Malformed::NoName);
    }

    // The error comes right after the returned set, out of bit order
    // (getattrlistbulk(2)).
    let error = fields.when(has(CMN_ERROR), Fields::u32)?;
    let name_field = fields.at;
    let name_offset = fields.i32()?;
    let name_length = fields.u32()?;
    let dev = fields.when(has(CMN_DEVID), Fields::i32)?;
    let kind = fields.when(has(CMN_OBJTYPE), Fields::u32)?;
    let modified = fields.when(has(CMN_MODTIME), |f| Ok((f.i64()?, f.i64()?)))?;
    let ino = fields.when(has(CMN_FILEID), Fields::u64)?;
    let links = fields.when(file & FILE_LINKCOUNT != 0, Fields::u32)?;
    let allocated = fields.when(file & FILE_ALLOCSIZE != 0, Fields::i64)?;

    let start = i64::try_from(name_field)
        .ok()
        .and_then(|field| field.checked_add(i64::from(name_offset)))
        .and_then(|start| usize::try_from(start).ok())
        .ok_or(Malformed::NameOutside)?;
    if start < fields.at {
        return Err(Malformed::NameOutside);
    }
    let end = start
        .checked_add(name_length as usize)
        .ok_or(Malformed::NameOutside)?;
    let name = record.get(start..end).ok_or(Malformed::NameOutside)?;
    let Some((&0, name)) = name.split_last() else {
        return Err(Malformed::BadName);
    };
    if name.is_empty() || name.contains(&0) {
        return Err(Malformed::BadName);
    }
    if name == b"." || name == b".." {
        return Ok(None);
    }

    let found = match (error, kind) {
        (Some(error), _) if error != 0 => Found::AskTheOldWay(None),
        (_, None) => Found::AskTheOldWay(None),
        (_, Some(VDIR)) => Found::Folder,
        (_, Some(VREG)) => match facts(dev, modified, ino, links, allocated) {
            Some(facts) => Found::File(facts),
            None => Found::AskTheOldWay(Some(Kind::File)),
        },
        (_, Some(VLNK)) => Found::AskTheOldWay(Some(Kind::Link)),
        (_, Some(_)) => Found::AskTheOldWay(Some(Kind::Other)),
    };
    // Inside the record, so inside the buffer: `at + end` cannot overflow.
    Ok(Some(Raw {
        name: at + start..at + end - 1,
        found,
    }))
}

/// A file's facts when every one was given and makes sense.
fn facts(
    dev: Option<i32>,
    modified: Option<(i64, i64)>,
    ino: Option<u64>,
    links: Option<u32>,
    allocated: Option<i64>,
) -> Option<Facts> {
    let (seconds, nanos) = modified?;
    Some(Facts {
        disk_size: u64::try_from(allocated?).ok()?,
        modified: time(seconds, nanos)?,
        links: u64::from(links?),
        // As std's `MetadataExt::dev` widens `st_dev`, an i32: with its sign.
        dev: i64::from(dev?) as u64,
        ino: ino?,
    })
}

/// A `timespec` as std makes it a `SystemTime`, before 1970 included.
fn time(seconds: i64, nanos: i64) -> Option<SystemTime> {
    let nanos = u32::try_from(nanos).ok().filter(|n| *n < 1_000_000_000)?;
    let whole = Duration::from_secs(seconds.unsigned_abs());
    let at = if seconds >= 0 {
        UNIX_EPOCH.checked_add(whole)?
    } else {
        UNIX_EPOCH.checked_sub(whole)?
    };
    at.checked_add(Duration::from_nanos(u64::from(nanos)))
}
