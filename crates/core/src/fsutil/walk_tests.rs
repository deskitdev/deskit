//! The walker's tests: every folder once, on one thread or several, from one
//! start or many, and a stop or a panic ends it.

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// Every folder of the tree, reached once, on one thread or several.
fn folders(threads: usize, root: &std::path::Path) -> Vec<PathBuf> {
    let states = walk(
        threads,
        Folder {
            path: root.to_path_buf(),
            tag: (),
        },
        &|| false,
        Vec::new,
        |seen: &mut Vec<PathBuf>, folder, next| {
            for entry in fs::read_dir(&folder.path).unwrap().flatten() {
                if entry.file_type().unwrap().is_dir() {
                    next.push(Folder {
                        path: entry.path(),
                        tag: (),
                    });
                }
            }
            seen.push(folder.path);
        },
    );
    let mut all: Vec<PathBuf> = states.into_iter().flatten().collect();
    all.sort();
    all
}

fn tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..8 {
        for j in 0..5 {
            fs::create_dir_all(dir.path().join(format!("{i}/{j}/deep"))).unwrap();
        }
    }
    dir
}

#[test]
fn every_folder_is_read_once_on_one_thread_or_several() {
    let dir = tree();
    let one = folders(1, dir.path());
    assert_eq!(one.len(), 1 + 8 + 8 * 5 + 8 * 5);
    for threads in [2, 4, 6] {
        assert_eq!(folders(threads, dir.path()), one, "{threads} threads");
    }
}

#[test]
fn a_folder_with_nothing_below_is_read_on_the_calling_thread() {
    let dir = tempfile::tempdir().unwrap();
    let caller = std::thread::current().id();
    walk(
        6,
        Folder {
            path: dir.path().to_path_buf(),
            tag: (),
        },
        &|| false,
        || (),
        |_, _, _| assert_eq!(std::thread::current().id(), caller),
    );
}

#[test]
fn a_stop_ends_the_walk_before_the_next_folder() {
    let dir = tree();
    let read = AtomicUsize::new(0);
    walk(
        4,
        Folder {
            path: dir.path().to_path_buf(),
            tag: (),
        },
        &|| read.load(Ordering::Relaxed) >= 3,
        || (),
        |_, folder, next| {
            read.fetch_add(1, Ordering::Relaxed);
            for entry in fs::read_dir(&folder.path).unwrap().flatten() {
                next.push(Folder {
                    path: entry.path(),
                    tag: (),
                });
            }
        },
    );
    // Each thread may be part-way through one folder when it is told.
    assert!(read.load(Ordering::Relaxed) < 3 + 4);
}

#[test]
fn a_panic_in_one_thread_ends_the_walk_and_reaches_the_caller() {
    let dir = tree();
    let result = std::panic::catch_unwind(|| {
        walk(
            4,
            Folder {
                path: dir.path().to_path_buf(),
                tag: 0u32,
            },
            &|| false,
            || (),
            |_, folder, next| {
                assert!(folder.tag < 2, "too deep");
                for entry in fs::read_dir(&folder.path).unwrap().flatten() {
                    next.push(Folder {
                        path: entry.path(),
                        tag: folder.tag + 1,
                    });
                }
            },
        )
    });
    assert!(result.is_err());
}

/// Every folder each start leads to, with the tag it was read under.
fn folders_from(threads: usize, roots: &[&std::path::Path]) -> Vec<(usize, PathBuf)> {
    let starts = roots
        .iter()
        .enumerate()
        .map(|(index, root)| Folder {
            path: root.to_path_buf(),
            tag: index,
        })
        .collect();
    let states = walk_many(
        threads,
        starts,
        &|| false,
        Vec::new,
        |seen: &mut Vec<(usize, PathBuf)>, folder, next| {
            for entry in fs::read_dir(&folder.path).unwrap().flatten() {
                if entry.file_type().unwrap().is_dir() {
                    next.push(Folder {
                        path: entry.path(),
                        tag: folder.tag,
                    });
                }
            }
            seen.push((folder.tag, folder.path));
        },
    );
    let mut all: Vec<(usize, PathBuf)> = states.into_iter().flatten().collect();
    all.sort();
    all
}

#[test]
fn several_starts_are_each_read_once_under_their_own_tag() {
    let trees = [tree(), tree(), tree()];
    let roots: Vec<&std::path::Path> = trees.iter().map(|dir| dir.path()).collect();
    let mut expected: Vec<(usize, PathBuf)> = roots
        .iter()
        .enumerate()
        .flat_map(|(index, root)| folders(1, root).into_iter().map(move |path| (index, path)))
        .collect();
    expected.sort();
    assert_eq!(expected.len(), 3 * (1 + 8 + 8 * 5 + 8 * 5));
    for threads in [1, 2, 4, 6] {
        assert_eq!(folders_from(threads, &roots), expected, "{threads} threads");
    }
}

#[test]
fn a_folder_inside_two_starts_is_read_once_for_each() {
    let dir = tree();
    let inner = dir.path().join("3");
    let all = folders_from(4, &[dir.path(), &inner]);
    let under_inner = folders(1, &inner);
    for path in &under_inner {
        assert!(all.contains(&(0, path.clone())), "{}", path.display());
        assert!(all.contains(&(1, path.clone())), "{}", path.display());
    }
    assert_eq!(all.len(), folders(1, dir.path()).len() + under_inner.len());
}

#[test]
fn no_start_reads_nothing_and_one_start_is_read_on_the_calling_thread() {
    let read = AtomicUsize::new(0);
    let states = walk_many(
        6,
        Vec::<Folder<()>>::new(),
        &|| false,
        || (),
        |_, _, _| {
            read.fetch_add(1, Ordering::Relaxed);
        },
    );
    assert_eq!((states.len(), read.load(Ordering::Relaxed)), (1, 0));

    let dir = tempfile::tempdir().unwrap();
    let caller = std::thread::current().id();
    walk_many(
        6,
        vec![Folder {
            path: dir.path().to_path_buf(),
            tag: (),
        }],
        &|| false,
        || (),
        |_, _, _| assert_eq!(std::thread::current().id(), caller),
    );
}

#[test]
fn a_stop_ends_a_walk_from_several_starts() {
    let trees = [tree(), tree(), tree()];
    for threads in [1, 4] {
        let read = AtomicUsize::new(0);
        walk_many(
            threads,
            trees
                .iter()
                .map(|dir| Folder {
                    path: dir.path().to_path_buf(),
                    tag: (),
                })
                .collect(),
            &|| read.load(Ordering::Relaxed) >= 3,
            || (),
            |_, folder, next| {
                read.fetch_add(1, Ordering::Relaxed);
                for entry in fs::read_dir(&folder.path).unwrap().flatten() {
                    next.push(Folder {
                        path: entry.path(),
                        tag: (),
                    });
                }
            },
        );
        assert!(
            read.load(Ordering::Relaxed) < 3 + threads,
            "{threads} threads"
        );
    }
}

#[test]
fn a_panic_in_a_walk_from_several_starts_reaches_the_caller() {
    let trees = [tree(), tree()];
    for threads in [1, 4] {
        let result = std::panic::catch_unwind(|| {
            walk_many(
                threads,
                trees
                    .iter()
                    .map(|dir| Folder {
                        path: dir.path().to_path_buf(),
                        tag: 0u32,
                    })
                    .collect(),
                &|| false,
                || (),
                |_, folder, next| {
                    assert!(folder.tag < 2, "too deep");
                    for entry in fs::read_dir(&folder.path).unwrap().flatten() {
                        next.push(Folder {
                            path: entry.path(),
                            tag: folder.tag + 1,
                        });
                    }
                },
            )
        });
        assert!(result.is_err(), "{threads} threads");
    }
}
