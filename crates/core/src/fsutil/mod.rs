//! Filesystem measurements shared by the analyzer and the cleaner.

use std::collections::HashSet;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

mod entries;
mod stamp;
mod walk;

pub(crate) use entries::{Item, Name, Reader, Way};
pub(crate) use stamp::{Fnv, device_of, same_file, stamp_of, time_ns};
pub(crate) use walk::{Folder, threads, walk, walk_many};

/// Identifies files already counted, so extra hard links add nothing.
pub(crate) type LinkSet = HashSet<(u64, u64)>;

/// What a count needs of something that is not a folder, from its own
/// details (never a link's target): from `Metadata`, or from the bulk call,
/// which gives the same values (`deskit_bulk::Facts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Facts {
    /// Space on disk: see [`disk_size`].
    pub disk_size: u64,
    pub modified: Option<SystemTime>,
    /// Hard links to it, and the device and file id it is known by: what
    /// [`first_sighting`] keys on. One link where the system does not say.
    links: u64,
    dev: u64,
    ino: u64,
}

impl Facts {
    pub(crate) fn of(meta: &Metadata) -> Self {
        let (links, dev, ino) = identity(meta);
        Facts {
            disk_size: disk_size(meta),
            modified: meta.modified().ok(),
            links,
            dev,
            ino,
        }
    }

    /// How many hard links the file has: one where the system does not say.
    pub(crate) fn links(&self) -> u64 {
        self.links
    }

    /// The file's id on its device, which hard links to it share.
    pub(crate) fn ino(&self) -> u64 {
        self.ino
    }

    /// The device the file is on, as [`first_sighting`] keys it.
    pub(crate) fn dev(&self) -> u64 {
        self.dev
    }
}

impl From<deskit_bulk::Facts> for Facts {
    fn from(facts: deskit_bulk::Facts) -> Self {
        Facts {
            disk_size: facts.disk_size,
            modified: Some(facts.modified),
            links: facts.links,
            dev: facts.dev,
            ino: facts.ino,
        }
    }
}

/// Space the file occupies on disk, which differs from its length for sparse
/// and compressed files. The bulk call gives the same figure
/// (`ATTR_FILE_ALLOCSIZE`, which is `st_blocks * 512`).
#[cfg(unix)]
pub(crate) fn disk_size(meta: &Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks() * 512
}

#[cfg(not(unix))]
pub(crate) fn disk_size(meta: &Metadata) -> u64 {
    meta.len()
}

#[cfg(unix)]
fn identity(meta: &Metadata) -> (u64, u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.nlink(), meta.dev(), meta.ino())
}

/// Without a link count every file is its own, as it always was here.
#[cfg(not(unix))]
fn identity(_meta: &Metadata) -> (u64, u64, u64) {
    (1, 0, 0)
}

/// Returns false when this file is another hard link to one already counted.
/// The threads of a walk share one set, locked only for a file with more
/// than one link, which is rare.
pub(crate) fn first_sighting(facts: &Facts, seen: &Mutex<LinkSet>) -> bool {
    facts.links <= 1 || first_sighting_of(facts.dev, facts.ino, seen)
}

/// Like [`first_sighting`], for a file with more than one link known by its
/// device and id alone, as a saved folder tree lists it.
pub(crate) fn first_sighting_of(dev: u64, ino: u64, seen: &Mutex<LinkSet>) -> bool {
    seen.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert((dev, ino))
}

/// Where a file of Deskit's own is written before it takes the place of
/// the one it replaces, so a crash never leaves half a file under the real
/// name. One rule for every such file, so `remove` knows what an
/// interrupted save can leave behind.
pub(crate) fn temp_beside(file: &Path) -> PathBuf {
    let mut name = file.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    file.with_file_name(name)
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Measured {
    pub bytes: u64,
    pub file_count: u64,
    /// When the newest file inside last changed. For a folder with no files,
    /// when the folder itself did. `None` if nothing could be read.
    pub newest: Option<SystemTime>,
    pub unreadable: u64,
}

/// Measures a file, or a folder with everything in it. Symlinks are counted
/// as the link itself and never followed.
pub(crate) fn measure(path: &Path) -> Measured {
    measure_in(path, threads(), Way::Best)
}

/// Like [`measure`], on the calling thread alone. For work that runs beside
/// a plan's own walks, so the two do not compete for the disk.
pub(crate) fn measure_alone(path: &Path) -> Measured {
    measure_in(path, 1, Way::Best)
}

/// Measures each of `paths` as [`measure`] would, in one walk: the threads
/// are shared by every path rather than started again for each, which is
/// what makes many small folders quick. The answers are in the order of
/// `paths`. Each path keeps its own count of hard links, so a file linked
/// into two of them counts in both, as two calls to [`measure`] would have it.
pub(crate) fn measure_many(paths: &[PathBuf]) -> Vec<Measured> {
    measure_many_in(paths, threads())
}

/// Like [`measure_many`], adding the files of each folder to `files` as the
/// folder is read, so a caller on another thread can say how far it is.
/// The count is for showing progress only: it is never part of an answer.
pub(crate) fn measure_many_counted(paths: &[PathBuf], files: &AtomicU64) -> Vec<Measured> {
    counted_in(paths, threads(), files, Way::Best)
}

fn measure_in(path: &Path, threads: usize, way: Way) -> Measured {
    let meta = match start(path) {
        Ok(meta) => meta,
        Err(done) => return done,
    };
    let seen = Mutex::new(LinkSet::new());
    let parts = walk(
        threads,
        Folder {
            path: path.to_path_buf(),
            tag: (),
        },
        &|| false,
        || (Reader::new(way), Measured::default()),
        |(reader, out): &mut (Reader, Measured), folder, next| {
            read_into(out, reader, &folder.path, &seen, |path| {
                next.push(Folder { path, tag: () });
            });
        },
    );
    let mut out = Measured::default();
    for (_, part) in &parts {
        add(&mut out, part);
    }
    finish(&mut out, &meta);
    out
}

fn measure_many_in(paths: &[PathBuf], threads: usize) -> Vec<Measured> {
    counted_in(paths, threads, &AtomicU64::new(0), Way::Best)
}

// With one start or none, `walk_many` is `walk`, so a single path is read as
// `measure_in` reads it, the first folder on the calling thread.
fn counted_in(paths: &[PathBuf], threads: usize, files: &AtomicU64, way: Way) -> Vec<Measured> {
    let mut out = vec![Measured::default(); paths.len()];
    let mut folders = Vec::new();
    let mut starts = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        match start(path) {
            Ok(meta) => {
                folders.push((index, meta));
                starts.push(Folder {
                    path: path.clone(),
                    tag: index,
                });
            }
            Err(done) => out[index] = done,
        }
    }
    // One set per path, never one for all: with a shared set, which of two
    // paths a doubly linked file counted in would depend on which thread
    // reached it first.
    let seen: Vec<Mutex<LinkSet>> = paths.iter().map(|_| Mutex::default()).collect();
    let parts = walk_many(
        threads,
        starts,
        &|| false,
        // Each thread keeps a running answer for every path, added up once
        // the walk is over, so no thread waits on another to count.
        || (Reader::new(way), vec![Measured::default(); paths.len()]),
        |(reader, parts): &mut (Reader, Vec<Measured>), folder, next| {
            let index = folder.tag;
            let before = parts[index].file_count;
            read_into(
                &mut parts[index],
                reader,
                &folder.path,
                &seen[index],
                |path| {
                    next.push(Folder { path, tag: index });
                },
            );
            // Once per folder, not per file, so the threads do not take
            // turns at one counter.
            files.fetch_add(parts[index].file_count - before, Ordering::Relaxed);
        },
    );
    for (_, part) in &parts {
        for (index, _) in &folders {
            add(&mut out[*index], &part[*index]);
        }
    }
    for (index, meta) in &folders {
        finish(&mut out[*index], meta);
    }
    out
}

/// The path's own details when it is a folder to walk; otherwise the whole
/// answer: a file or link as itself, and a path that cannot be read as one
/// thing unreadable.
fn start(path: &Path) -> Result<Metadata, Measured> {
    let Ok(meta) = path.symlink_metadata() else {
        return Err(Measured {
            unreadable: 1,
            ..Measured::default()
        });
    };
    if meta.is_dir() {
        return Ok(meta);
    }
    Err(Measured {
        bytes: disk_size(&meta),
        file_count: 1,
        newest: meta.modified().ok(),
        unreadable: 0,
    })
}

/// Counts the files of one folder into `out` and hands each folder in it to
/// `queue`.
fn read_into(
    out: &mut Measured,
    reader: &mut Reader,
    folder: &Path,
    seen: &Mutex<LinkSet>,
    mut queue: impl FnMut(PathBuf),
) {
    let read = reader.read(folder, |item| match item {
        Item::Folder(name) => queue(name.path()),
        Item::Other(_, Some(facts)) => {
            out.file_count += 1;
            if let Some(modified) = facts.modified {
                out.newest = out.newest.max(Some(modified));
            }
            if first_sighting(&facts, seen) {
                out.bytes += facts.disk_size;
            }
        }
        Item::Other(_, None) | Item::Unreadable => out.unreadable += 1,
    });
    if read.is_err() {
        out.unreadable += 1;
    }
}

fn add(out: &mut Measured, part: &Measured) {
    out.bytes += part.bytes;
    out.file_count += part.file_count;
    out.unreadable += part.unreadable;
    out.newest = out.newest.max(part.newest);
}

/// A folder's own timestamp only says when something was last added or
/// removed, so it is the fallback, not part of the answer.
fn finish(out: &mut Measured, folder: &Metadata) {
    if out.newest.is_none() {
        out.newest = folder.modified().ok();
    }
}

#[cfg(test)]
pub(crate) mod test_tree;
#[cfg(test)]
mod tests;
