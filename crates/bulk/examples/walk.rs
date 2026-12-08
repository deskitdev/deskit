//! Walks one folder on one thread twice, with `std` (`read_dir`, then
//! `lstat` per entry) and with `deskit_bulk`, and prints files, bytes and
//! seconds for each. Read-only. For measuring, on a build folder or the
//! like: never a home folder.
//!
//! cargo run --release -p deskit-bulk --example walk -- <folder> [rounds]

fn main() {
    if !deskit_bulk::SUPPORTED {
        eprintln!("getattrlistbulk is only on macOS");
        return;
    }
    #[cfg(target_os = "macos")]
    macos::main();
}

#[cfg(target_os = "macos")]
mod macos {
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    use deskit_bulk::{Found, Reader};

    #[derive(Default, Debug)]
    struct Count {
        files: u64,
        bytes: u64,
        folders: u64,
        unreadable: u64,
        /// Entries looked up with `lstat` by the bulk way.
        asked: u64,
        /// Folders the bulk way read with `std`.
        by_std: u64,
    }

    pub fn main() {
        let mut args = std::env::args_os().skip(1);
        let root = PathBuf::from(args.next().expect("a folder to walk"));
        let rounds: u32 = args
            .next()
            .and_then(|r| r.to_str()?.parse().ok())
            .unwrap_or(2);
        // Once each first, so both start warm.
        walk(&root, false);
        walk(&root, true);
        for round in 1..=rounds {
            for bulk in [false, true] {
                let start = Instant::now();
                let count = walk(&root, bulk);
                let way = if bulk { "bulk" } else { "std " };
                println!(
                    "round {round} {way}: {:.3} s  files {}  bytes {}  folders {}  unreadable {}  asked {}  by std {}",
                    start.elapsed().as_secs_f64(),
                    count.files,
                    count.bytes,
                    count.folders,
                    count.unreadable,
                    count.asked,
                    count.by_std,
                );
            }
        }
    }

    fn walk(root: &Path, bulk: bool) -> Count {
        let mut count = Count::default();
        let mut reader = Reader::new();
        let mut folders = vec![root.to_path_buf()];
        while let Some(folder) = folders.pop() {
            count.folders += 1;
            if !bulk {
                read_std(&folder, &mut count, &mut folders);
                continue;
            }
            let read = reader.read(&folder, |entry| match entry.found {
                Found::Folder => folders.push(folder.join(entry.name())),
                Found::File(facts) => {
                    count.files += 1;
                    count.bytes += facts.disk_size;
                }
                Found::AskTheOldWay(_) => {
                    count.asked += 1;
                    let path = folder.join(entry.name());
                    match fs::symlink_metadata(&path) {
                        Ok(meta) if meta.is_dir() => folders.push(path),
                        Ok(meta) => {
                            count.files += 1;
                            count.bytes += meta.blocks() * 512;
                        }
                        Err(_) => count.unreadable += 1,
                    }
                }
            });
            match read {
                Ok(_) => {}
                Err(e) if e.read_with_std() => {
                    count.by_std += 1;
                    read_std(&folder, &mut count, &mut folders);
                }
                // Unreadable, or stopped after handing entries over: those
                // are counted, so the folder is not read again.
                Err(_) => count.unreadable += 1,
            }
        }
        count
    }

    /// As the engine reads a folder today.
    fn read_std(folder: &Path, count: &mut Count, folders: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(folder) else {
            count.unreadable += 1;
            return;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                count.unreadable += 1;
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                count.unreadable += 1;
                continue;
            };
            if kind.is_dir() {
                folders.push(entry.path());
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                count.unreadable += 1;
                continue;
            };
            count.files += 1;
            count.bytes += meta.blocks() * 512;
        }
    }
}
