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
    go_on(threads, first, next, stopped, &state, &visit)
}

/// Like [`walk`], from several folders in one walk: the same threads share
/// every start, so many small trees cost one set of threads rather than one
/// set each. Each start is read once, as a folder `visit` was handed with
/// that start's tag; a folder inside two starts is read once for each.
/// With no start nothing is read; with one this is [`walk`].
pub(crate) fn walk_many<T, S>(
    threads: usize,
    mut starts: Vec<Folder<T>>,
    stopped: &(dyn Fn() -> bool + Sync),
    state: impl Fn() -> S + Sync,
    visit: impl Fn(&mut S, Folder<T>, &mut Vec<Folder<T>>) + Sync,
) -> Vec<S>
where
    T: Send,
    S: Send,
{
    if starts.len() <= 1 {
        return match starts.pop() {
            Some(start) => walk(threads, start, stopped, state, visit),
            None => vec![state()],
        };
    }
    // Folders are taken from the end, so the first start is read first.
    starts.reverse();
    go_on(threads, state(), starts, stopped, &state, &visit)
}

/// Reads `next` and everything it leads to, on the calling thread with
/// `first` as its state and on up to `threads - 1` more.
fn go_on<T, S, F, V>(
    threads: usize,
    mut first: S,
    mut next: Vec<Folder<T>>,
    stopped: &(dyn Fn() -> bool + Sync),
    state: &F,
    visit: &V,
) -> Vec<S>
where
    T: Send,
    S: Send,
    F: Fn() -> S + Sync,
    V: Fn(&mut S, Folder<T>, &mut Vec<Folder<T>>) + Sync,
{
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
#[path = "walk_tests.rs"]
mod tests;
