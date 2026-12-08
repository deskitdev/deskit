//! Filesystem measurements shared by the analyzer and the cleaner.

use std::collections::HashSet;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

mod walk;

pub(crate) use walk::{Folder, threads, walk};

/// Identifies files already counted, so extra hard links add nothing.
pub(crate) type LinkSet = HashSet<(u64, u64)>;

/// Space the file occupies on disk, which differs from its length for sparse
/// and compressed files.
#[cfg(unix)]
pub(crate) fn disk_size(meta: &Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks() * 512
}

#[cfg(not(unix))]
pub(crate) fn disk_size(meta: &Metadata) -> u64 {
    meta.len()
}

/// Returns false when this file is another hard link to one already counted.
/// The threads of a walk share one set, locked only for a file with more
/// than one link, which is rare.
#[cfg(unix)]
pub(crate) fn first_sighting(meta: &Metadata, seen: &Mutex<LinkSet>) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() <= 1
        || seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
pub(crate) fn first_sighting(_meta: &Metadata, _seen: &Mutex<LinkSet>) -> bool {
    true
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
    measure_in(path, threads())
}

/// Like [`measure`], on the calling thread alone. For work that runs beside
/// a plan's own walks, so the two do not compete for the disk.
pub(crate) fn measure_alone(path: &Path) -> Measured {
    measure_in(path, 1)
}

fn measure_in(path: &Path, threads: usize) -> Measured {
    let mut out = Measured::default();
    let Ok(meta) = path.symlink_metadata() else {
        out.unreadable = 1;
        return out;
    };
    if !meta.is_dir() {
        out.newest = meta.modified().ok();
        out.bytes = disk_size(&meta);
        out.file_count = 1;
        return out;
    }

    let seen = Mutex::new(LinkSet::new());
    let parts = walk(
        threads,
        Folder {
            path: path.to_path_buf(),
            tag: (),
        },
        &|| false,
        Measured::default,
        |out, folder, next| {
            let Ok(entries) = std::fs::read_dir(&folder.path) else {
                out.unreadable += 1;
                return;
            };
            for entry in entries {
                let Ok(entry) = entry else {
                    out.unreadable += 1;
                    continue;
                };
                let Ok(kind) = entry.file_type() else {
                    out.unreadable += 1;
                    continue;
                };
                if kind.is_dir() {
                    next.push(Folder {
                        path: entry.path(),
                        tag: (),
                    });
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    out.unreadable += 1;
                    continue;
                };
                out.file_count += 1;
                if let Ok(modified) = meta.modified() {
                    out.newest = out.newest.max(Some(modified));
                }
                if first_sighting(&meta, &seen) {
                    out.bytes += disk_size(&meta);
                }
            }
        },
    );
    for part in parts {
        out.bytes += part.bytes;
        out.file_count += part.file_count;
        out.unreadable += part.unreadable;
        out.newest = out.newest.max(part.newest);
    }
    // A folder's own timestamp only says when something was last added or
    // removed, so it is the fallback, not part of the answer.
    if out.newest.is_none() {
        out.newest = meta.modified().ok();
    }
    out
}
