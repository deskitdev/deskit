//! A walk of a folder tree on a few threads, in no particular order.
//!
//! Each folder is read once, by whichever thread takes it, and handed to the
//! caller's `visit` together with a tag the caller chose when it queued that
//! folder. `visit` reads the folder's entries itself and queues the folders it
//! wants walked next. Nothing else is held: no entry waits in a queue to be
//! handed over in order, so memory stays at the folders still to read.
//!
//! An entry's details are asked of the folder that is already open
//! ([`std::fs::DirEntry::metadata`] is `fstatat` on Unix), not by its full path,
//! which the system would look up again from the top for every file.

use std::path::PathBuf;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// A folder still to read, and the caller's tag for it.
pub(crate) struct Folder<T> {
    pub path: PathBuf,
    pub tag: T,
}

/// How many threads read folders at once. A walk of a whole home folder with
/// every core busy leaves the machine hard to use, and past a handful of
/// threads the disk and the system's own locks, not the processor, set the
/// pace: on an Apple M-series Mac with 2.1 million files, 6 threads were as
/// fast as 10 and 14 and spent half the system time of 14.
pub(crate) fn threads() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    (cores / 2).clamp(1, 6)
}

struct Queue<T> {
    folders: Vec<Folder<T>>,
    /// Threads reading a folder now, which may queue more.
    busy: usize,
    /// Set once there is nothing left and nothing being read, or the walk
    /// was stopped, or a thread panicked.
    over: bool,
}

struct Shared<T> {
    queue: Mutex<Queue<T>>,
    wake: Condvar,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, Queue<T>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn end(&self) {
        self.lock().over = true;
        self.wake.notify_all();
    }
}

/// Ends the walk for every thread if the one holding it panics, so the
/// others do not wait for folders that will never be queued.
struct EndOnPanic<'a, T>(&'a Shared<T>);

impl<T> Drop for EndOnPanic<'_, T> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.end();
        }
    }
}

/// Walks from `start` on up to `threads` threads and returns each thread's
/// state, made by `state` and filled by `visit`. `stopped` is asked before
/// each folder; once it says yes, no further folder is read.
///
/// `visit` gets the thread's state, a folder and a list to push the folders
/// it wants read next onto. The first folder is read on the calling thread,
/// so measuring a folder with no folders inside starts no thread.
pub(crate) fn walk<T, S>(
    threads: usize,
    start: Folder<T>,
    stopped: &(dyn Fn() -> bool + Sync),
    state: impl Fn() -> S + Sync,
    visit: impl Fn(&mut S, Folder<T>, &mut Vec<Folder<T>>) + Sync,
) -> Vec<S>
where
    T: Send,
    S: Send,
{
    let mut first = state();
    if stopped() {
        return vec![first];
    }
    let mut next = Vec::new();
    visit(&mut first, start, &mut next);
    if next.is_empty() {
        return vec![first];
    }
    if threads <= 1 {
        while let Some(folder) = next.pop() {
            if stopped() {
                break;
            }
            let mut more = Vec::new();
            visit(&mut first, folder, &mut more);
            next.append(&mut more);
        }
        return vec![first];
    }

    let shared = Shared {
        queue: Mutex::new(Queue {
            folders: next,
            busy: 0,
            over: false,
        }),
        wake: Condvar::new(),
    };
    let work = |mut mine: S| -> S {
        let _guard = EndOnPanic(&shared);
        let mut more = Vec::new();
        loop {
            let folder = {
                let mut queue = shared.lock();
                loop {
                    if queue.over {
                        return mine;
                    }
                    if stopped() {
                        queue.over = true;
                        shared.wake.notify_all();
                        return mine;
                    }
                    // Last queued, first read: the walk goes deep before it
                    // goes wide, which keeps the queue short.
                    if let Some(folder) = queue.folders.pop() {
                        queue.busy += 1;
                        break folder;
                    }
                    if queue.busy == 0 {
                        queue.over = true;
                        shared.wake.notify_all();
                        return mine;
                    }
                    queue = shared
                        .wake
                        .wait(queue)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            visit(&mut mine, folder, &mut more);
            let mut queue = shared.lock();
            queue.busy -= 1;
            if !more.is_empty() {
                queue.folders.append(&mut more);
                shared.wake.notify_all();
            } else if queue.busy == 0 && queue.folders.is_empty() {
                shared.wake.notify_all();
            }
        }
    };

    std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads)
            .map(|_| scope.spawn(|| work(state())))
            .collect();
        let mut states = vec![work(first)];
        for other in others {
            match other.join() {
                Ok(state) => states.push(state),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        states
    })
}

#[cfg(test)]
mod tests {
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
}
