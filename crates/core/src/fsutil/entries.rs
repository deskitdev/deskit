//! The one way the engine reads a folder's entries for sizes: `measure`,
//! analyze's scan and its explorer all read through [`Reader`].
//!
//! On macOS a folder is read with `getattrlistbulk` ([`deskit_bulk`]), which
//! gives every file's size on disk, modified time and hard-link identity with
//! the names, in a few calls per folder rather than one `lstat` per file.
//! Everywhere else, and on macOS for a folder the call cannot answer for, the
//! folder is read with `std` ([`read_std`]): `read_dir`, then each entry's
//! own details, never following a link. That one function is the whole of
//! the other systems' path, so it is compiled and tested here too.
//!
//! The bulk way hands a folder's entries over a buffer at a time, as `std`
//! hands them over an entry at a time, so neither holds a folder's entries
//! while it is read. When the bulk way stops after it has handed some over
//! (a later call failing, a later buffer malformed), the folder is not read
//! again with `std`, which would count those entries twice: it ends there,
//! as `read_dir` ends at an entry that comes back as an error, with one
//! [`Item::Unreadable`].
//!
//! One difference between the two, kept on purpose: the bulk way opens a
//! folder without following a link at its last part, so a folder that was
//! replaced by a link between being listed and being read is counted
//! unreadable rather than followed out of the tree. `read_dir` would follow
//! it. A walk's start is checked with `symlink_metadata` by its caller, so
//! this changes nothing for a start.

use std::ffi::{OsStr, OsString};
use std::fs::DirEntry;
use std::io;
use std::path::{Path, PathBuf};

use deskit_bulk::{Failed, Found, Kind};

use super::Facts;

/// How a [`Reader`] reads. Tests read both ways to compare them; the engine
/// always reads the best way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Way {
    /// `getattrlistbulk` where the system has it, `std` elsewhere.
    #[default]
    Best,
    /// `std` alone, as on a system without the bulk call.
    #[cfg_attr(not(test), allow(dead_code))]
    Std,
    /// The best way, failing after this many entries of each folder were
    /// handed over, as a call failing partway would.
    #[cfg(test)]
    Broken(usize),
}

/// One entry of a folder, as the engine counts it.
pub(crate) enum Item<'a> {
    /// A folder, not followed if it is a link (it is then [`Item::Other`]).
    Folder(Name<'a>),
    /// Anything else, as itself: its details, or `None` when they could not
    /// be read.
    Other(Name<'a>, Option<Facts>),
    /// An entry the listing gave but nothing could be learnt of, not even
    /// whether it is a folder.
    Unreadable,
}

/// An entry's name. A path is made only when a caller asks for one, which is
/// for folders to walk and for what is listed, not for every file.
pub(crate) struct Name<'a>(Named<'a>);

enum Named<'a> {
    Bulk { folder: &'a Path, name: &'a OsStr },
    Std(&'a DirEntry),
}

impl Name<'_> {
    pub(crate) fn to_os_string(&self) -> OsString {
        match self.0 {
            Named::Bulk { name, .. } => name.to_os_string(),
            Named::Std(entry) => entry.file_name(),
        }
    }

    /// The name as text, any part that is not valid UTF-8 replaced.
    pub(crate) fn text(&self) -> String {
        match self.0 {
            Named::Bulk { name, .. } => name.to_string_lossy().into_owned(),
            Named::Std(entry) => entry.file_name().to_string_lossy().into_owned(),
        }
    }

    /// The folder read, joined with the name, as `DirEntry::path` makes it.
    pub(crate) fn path(&self) -> PathBuf {
        match self.0 {
            Named::Bulk { folder, name } => folder.join(name),
            Named::Std(entry) => entry.path(),
        }
    }
}

/// Reads folders, one at a time, holding what the bulk call needs between
/// them. One per thread of a walk, kept in the walk's state.
pub(crate) struct Reader {
    /// `None` where the bulk call is not made: another system, or [`Way::Std`].
    bulk: Option<deskit_bulk::Reader>,
    /// Folders the bulk call could not answer for, read with `std` instead,
    /// and why the first one was: said once, when the reader is done, so a
    /// volume that does not support the call costs one line, not one a folder.
    by_std: u64,
    first: Option<(PathBuf, String)>,
    /// [`Way::Broken`]'s count.
    #[cfg(test)]
    broken: Option<usize>,
}

impl Reader {
    pub(crate) fn new(way: Way) -> Self {
        let bulk = deskit_bulk::SUPPORTED && way != Way::Std;
        Reader {
            bulk: bulk.then(deskit_bulk::Reader::new),
            by_std: 0,
            first: None,
            #[cfg(test)]
            broken: match way {
                Way::Broken(after) => Some(after),
                _ => None,
            },
        }
    }

    /// Hands every entry of `folder` but `.` and `..` to `each`, in no
    /// particular order. An error means the folder could not be read at all
    /// (missing, not a folder, a link, no permission); no entry was handed
    /// over then. A folder whose reading stopped partway hands over what was
    /// read and then one [`Item::Unreadable`], as `std` does.
    pub(crate) fn read(&mut self, folder: &Path, mut each: impl FnMut(Item<'_>)) -> io::Result<()> {
        if let Some(bulk) = &mut self.bulk {
            #[cfg(test)]
            let read = match self.broken {
                Some(after) => tests::broken(bulk, after, folder, &mut each),
                None => read_bulk(bulk, folder, &mut each),
            };
            #[cfg(not(test))]
            let read = read_bulk(bulk, folder, &mut each);
            match read {
                Ok(_) => return Ok(()),
                // Nothing was handed over, so `std` counts nothing twice.
                Err(why) if why.read_with_std() => {
                    self.by_std += 1;
                    if self.first.is_none() {
                        self.first = Some((folder.to_path_buf(), why.to_string()));
                    }
                }
                // `read_dir` opens the folder as the bulk reader does, so it
                // would fail too; but it follows a link where this does not
                // (see the module's note), which is why it is not tried.
                Err(Failed {
                    error: deskit_bulk::Error::Unreadable(error),
                    ..
                }) => return Err(error),
                // Entries were handed over and counted: reading again with
                // `std` would count them twice. The rest of the folder is
                // one entry that could not be read, as when `read_dir`'s
                // listing yields an error partway and then ends.
                Err(why) => {
                    log::debug!(
                        "fsutil: {}: {why}; the rest counted as one unreadable entry",
                        folder.display()
                    );
                    each(Item::Unreadable);
                    return Ok(());
                }
            }
        }
        read_std(folder, &mut each)
    }

    /// Bytes the bulk reader holds between folders.
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.bulk.as_ref().map_or(0, deskit_bulk::Reader::held)
    }
}

fn read_bulk(
    bulk: &mut deskit_bulk::Reader,
    folder: &Path,
    each: &mut impl FnMut(Item<'_>),
) -> Result<usize, Failed> {
    bulk.read(folder, |entry| each(item_of(folder, entry)))
}

impl Drop for Reader {
    fn drop(&mut self) {
        if let Some((folder, why)) = &self.first {
            log::debug!(
                "fsutil: {} folder(s) read with std, the bulk call could not answer; first {}: {why}",
                self.by_std,
                folder.display()
            );
        }
    }
}

/// One entry of the bulk call as an [`Item`]. Where the call did not say
/// everything, the entry is looked up by its path without following it, as
/// `DirEntry::metadata` does; what the call said of its kind decides whether
/// it is a folder, as `DirEntry::file_type` decides it for `std`.
fn item_of<'a>(folder: &'a Path, entry: deskit_bulk::Entry<'a>) -> Item<'a> {
    let name = Name(Named::Bulk {
        folder,
        name: entry.name(),
    });
    match entry.found {
        Found::Folder | Found::AskTheOldWay(Some(Kind::Folder)) => Item::Folder(name),
        Found::File(facts) => Item::Other(name, Some(facts.into())),
        Found::AskTheOldWay(kind) => {
            let meta = folder.join(entry.name()).symlink_metadata();
            match (kind, meta) {
                (Some(_), meta) => Item::Other(name, meta.ok().map(|meta| Facts::of(&meta))),
                (None, Ok(meta)) if meta.is_dir() => Item::Folder(name),
                (None, Ok(meta)) => Item::Other(name, Some(Facts::of(&meta))),
                // The call carried an error for it and it cannot be looked
                // up. `std` would have its name and kind from the listing
                // and fail at its details; a folder's kind is the one thing
                // lost, and a folder that cannot be looked up could not be
                // read either. Every caller counts it unreadable.
                (None, Err(_)) => Item::Other(name, None),
            }
        }
    }
}

/// Reads `folder` with `std`: the other systems' whole path, and macOS's for
/// a folder the bulk call cannot answer for.
fn read_std(folder: &Path, each: &mut impl FnMut(Item<'_>)) -> io::Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let Ok(entry) = entry else {
            each(Item::Unreadable);
            continue;
        };
        let Ok(kind) = entry.file_type() else {
            each(Item::Unreadable);
            continue;
        };
        if kind.is_dir() {
            each(Item::Folder(Name(Named::Std(&entry))));
            continue;
        }
        let facts = entry.metadata().ok().map(|meta| Facts::of(&meta));
        each(Item::Other(Name(Named::Std(&entry)), facts));
    }
    Ok(())
}

#[cfg(test)]
#[path = "entries_tests.rs"]
mod tests;
