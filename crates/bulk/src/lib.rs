//! Reads one folder's entries, with what a size count needs of each file,
//! in a few calls to macOS's `getattrlistbulk` rather than one `lstat` per
//! file.
//!
//! Entries are handed over a buffer at a time: one call fills the buffer,
//! every record in it is read and checked, and only then are its entries
//! handed to the caller, before the next call. Nothing is kept across calls
//! but the open folder, the buffer and a scratch list of one buffer's
//! entries, so a reader holds about the same whatever the size of the
//! folder. A buffer that does not hold together hands over none of its
//! entries, and an error says how many entries earlier buffers had handed
//! over ([`Failed::handed_over`]): with none, a caller may read the folder
//! with `std::fs::read_dir` instead and count nothing twice; with some, it
//! must not. Where the call does not say everything about an entry, the
//! entry is [`Found::AskTheOldWay`] and the caller looks it up as it does
//! today, so the answer cannot differ from `std`'s.
//!
//! On other systems the same types exist and [`Reader::read`] always fails
//! with [`Error::Unsupported`] before handing anything over, so a caller can
//! write one code path.

use std::fmt;
use std::io;
use std::path::Path;
use std::time::SystemTime;

mod layout;
mod stream;
mod sys;

pub use layout::Malformed;

/// Whether [`Reader::read`] can answer on this system at all.
pub const SUPPORTED: bool = cfg!(target_os = "macos");

/// The buffer each call fills: about 700 entries of ordinary names, so most
/// folders take one call and the one that says there are no more. Measured
/// with `examples/walk.rs` over a build folder of 190,000 files and a tree
/// of 12,000 small folders: 16 KiB to 1 MiB were within noise of each other,
/// so the smallest of the fastest, as each thread holds one.
const BUFFER: usize = 64 * 1024;

/// What an entry is, as the system says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Folder,
    /// A regular file.
    File,
    /// A symbolic link, never followed.
    Link,
    /// Anything else: a FIFO, a socket, a device.
    Other,
}

/// What the engine needs of a regular file, each equal to what `lstat`
/// gives for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    /// Space on disk, in bytes, of every fork: `st_blocks * 512`.
    pub disk_size: u64,
    /// `Metadata::modified()`.
    pub modified: SystemTime,
    /// `MetadataExt::nlink()`.
    pub links: u64,
    /// `MetadataExt::dev()`.
    pub dev: u64,
    /// `MetadataExt::ino()`.
    pub ino: u64,
}

/// What the call said of one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// A folder. Nothing more is asked of it: a walk reads it in its turn.
    Folder,
    /// A regular file with every fact given.
    File(Facts),
    /// Look this entry up as before (`symlink_metadata` of its path): the
    /// call did not say all of it. The kind is what the call said, when it
    /// said: a link, something other than a file or folder, or a file
    /// whose facts were not all given. `None` when the entry carried an
    /// error or no type.
    AskTheOldWay(Option<Kind>),
}

/// One entry of a folder, never `.` or `..`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry<'a> {
    name: &'a [u8],
    /// What the call said of it.
    pub found: Found,
}

impl<'a> Entry<'a> {
    /// The entry's name as the file system stores it.
    pub fn name_bytes(&self) -> &'a [u8] {
        self.name
    }

    /// The entry's name, to join to the folder's path.
    #[cfg(unix)]
    pub fn name(&self) -> &'a std::ffi::OsStr {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(self.name)
    }

    /// The entry's name. Here so that a caller's one code path compiles on
    /// every system: off Unix no entry is ever read ([`Reader::read`] says
    /// [`Error::Unsupported`]), so this is never reached with a real name.
    #[cfg(not(unix))]
    pub fn name(&self) -> &'a std::ffi::OsStr {
        std::ffi::OsStr::new(std::str::from_utf8(self.name).unwrap_or_default())
    }

    /// What the entry is, when the call said.
    pub fn kind(&self) -> Option<Kind> {
        match self.found {
            Found::Folder => Some(Kind::Folder),
            Found::File(_) => Some(Kind::File),
            Found::AskTheOldWay(kind) => kind,
        }
    }
}

/// Why a folder was not read, or not read to its end. Only
/// [`Error::Unreadable`] means the folder cannot be read; the other two mean
/// "read it with `std` instead", but only while no entry was handed over
/// (see [`Failed`]).
#[derive(Debug)]
pub enum Error {
    /// The folder could not be opened: missing, not a folder, no
    /// permission. `std::fs::read_dir` opens it the same way and fails
    /// alike, so count it unreadable as before. One difference: a path whose
    /// last part is a symbolic link fails here (with `ENOTDIR`, as for a
    /// file), where `read_dir` would follow the link.
    Unreadable(io::Error),
    /// The call cannot answer for this folder: another system than macOS, a
    /// file system that does not support it (`ENOTSUP`, `EINVAL` on some
    /// network and FUSE volumes), or any failure of the call once the
    /// folder was open, such as `EACCES` on a folder that may be listed but
    /// not searched.
    Unsupported(io::Error),
    /// The call answered with records that do not hold together. None of
    /// that buffer's entries was handed over.
    Malformed(Malformed),
}

impl Error {
    /// Whether this kind of failure, before any entry was handed over,
    /// means "read the folder with `std` instead" rather than "count it
    /// unreadable". [`Failed::read_with_std`] also weighs what was handed
    /// over.
    pub fn read_with_std(&self) -> bool {
        !matches!(self, Error::Unreadable(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unreadable(e) => write!(f, "cannot open the folder: {e}"),
            Error::Unsupported(e) => write!(f, "cannot read the folder in bulk: {e}"),
            Error::Malformed(m) => write!(f, "the folder's entries came back malformed: {m}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Unreadable(e) | Error::Unsupported(e) => Some(e),
            Error::Malformed(m) => Some(m),
        }
    }
}

/// A read that stopped: why, and how many entries it had handed over by
/// then.
#[derive(Debug)]
pub struct Failed {
    pub error: Error,
    /// Entries handed over before the failure, from buffers that held
    /// together. 0 for a folder that could not be opened, a first call that
    /// failed and a first buffer that was malformed. More than 0 when a
    /// later call failed or a later buffer was malformed: the caller has
    /// those entries already, so the folder must not be read again with
    /// `std`.
    pub handed_over: usize,
}

impl Failed {
    /// Whether the caller should read this folder with `std` instead: the
    /// call could not answer for it, and nothing was handed over, so
    /// nothing would be counted twice.
    pub fn read_with_std(&self) -> bool {
        self.handed_over == 0 && self.error.read_with_std()
    }
}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.handed_over {
            0 => self.error.fmt(f),
            n => write!(f, "{}, after {n} entries were read", self.error),
        }
    }
}

impl std::error::Error for Failed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Reads folders one at a time into memory it keeps, so a thread that reads
/// many folders allocates once, not once per folder. One per thread.
pub struct Reader {
    buf: Vec<u8>,
    /// One buffer's entries, between checking the buffer and handing them
    /// over: at most `BUFFER / layout::HEAD` of them, whatever the folder.
    raw: Vec<layout::Raw>,
}

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader {
    pub fn new() -> Self {
        // Where the call cannot be made, nothing is worth holding.
        let size = if SUPPORTED { BUFFER } else { 0 };
        Reader {
            buf: vec![0; size],
            raw: Vec::new(),
        }
    }

    /// Hands every entry of `folder` to `each`, a buffer at a time, in no
    /// particular order, and says how many it handed over. `folder` is not
    /// followed if it is a symbolic link. An entry borrows from the reader's
    /// buffer, so it lasts only for its call of `each`.
    pub fn read(&mut self, folder: &Path, each: impl FnMut(Entry<'_>)) -> Result<usize, Failed> {
        let dir = sys::open(folder).map_err(|error| Failed {
            error,
            handed_over: 0,
        })?;
        stream::stream(
            &mut self.buf,
            &mut self.raw,
            |buf| sys::bulk(&dir, buf),
            each,
        )
    }

    /// Bytes this reader holds between reads: its buffer and the room its
    /// scratch list keeps. About 64 KiB, and never more than a few times
    /// that, however large the folders read.
    pub fn held(&self) -> usize {
        self.buf.capacity() + self.raw.capacity() * std::mem::size_of::<layout::Raw>()
    }
}

#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod stream_tests;
#[cfg(test)]
mod tests;
