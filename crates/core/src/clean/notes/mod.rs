//! What clean leaves on the disk, and says so.
//!
//! A note is space that no cleanup rule takes and never will, that a person
//! whose disk is full would want to know of: a virtual machine's disk, old
//! toolchains, settings of IDE versions no longer used. Each is a size, a
//! line of what it is, and who handles it, with that tool's own command or
//! the place in its menus. It is never part of a plan, never in a total, and
//! nothing in Deskit removes it: some of it is the person's data.
//!
//! The places are a closed list of fixed paths below the home folder, in
//! [`places`]. Nothing a rule file says can add one. Looking at a place is
//! reading its metadata, listing the one named folder, and measuring what is
//! in it; no program is started, no link is followed, and no name from inside
//! a place is logged.
//!
//! Measuring takes a few seconds on a developer's Mac, so it runs on a thread
//! of its own, started before the rules are scanned ([`start`]), and the
//! caller waits for it at most a set time once its plan is ready
//! ([`Pending::wait`]). A place still being measured then is left out and
//! named in [`Notes::unfinished`].

mod places;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::env::Env;

/// Who removes what a note is about. Never Deskit's clean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Handler {
    /// Another `dkit` command.
    Dkit,
    /// The program that made it, with a command or a menu of its own.
    Tool,
    /// The operating system, by itself or in its settings.
    System,
    /// Only the person can judge it.
    Person,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Note {
    /// Stable, for scripts: `orbstack_disk`, `pyenv_versions`.
    pub id: &'static str,
    pub title: &'static str,
    /// Space it takes on the disk. `None` when it could not be read, with
    /// the reason in `why_no_size`.
    pub bytes: Option<u64>,
    /// How many there are, for a place that holds versions or devices.
    pub count: Option<u64>,
    /// Where it is, for reading. Nothing resolves or acts on these.
    pub paths: Vec<PathBuf>,
    pub handled_by: Handler,
    /// A command for the person to type. Deskit never runs it.
    pub command: Option<&'static str>,
    /// Where in an app's menus or the system's settings it is handled.
    pub place: Option<&'static str>,
    /// What removing it costs, in a sentence.
    pub cost: &'static str,
    pub why_no_size: Option<&'static str>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Notes {
    /// Largest first; those without a size last.
    pub notes: Vec<Note>,
    /// Ids of the places still being measured when the caller stopped
    /// waiting. They are not in `notes`.
    pub unfinished: Vec<&'static str>,
}

/// Looking at one place, as the thread runs it.
type Look = (&'static str, Box<dyn FnOnce() -> Option<Note> + Send>);

/// Places being looked at, on a thread of their own.
pub struct Pending {
    results: Receiver<(&'static str, Option<Note>)>,
    ids: Vec<&'static str>,
}

/// Starts looking at every place this system has, on a thread of its own.
/// Call it before the plan is made, so the two run side by side.
pub fn start(env: &Env) -> Pending {
    let looks = places::for_this_system()
        .iter()
        .map(|place| {
            let env = env.clone();
            let look: Box<dyn FnOnce() -> Option<Note> + Send> = Box::new(move || place.look(&env));
            (place.id, look)
        })
        .collect();
    start_with(looks)
}

fn start_with(looks: Vec<Look>) -> Pending {
    let ids = looks.iter().map(|(id, _)| *id).collect();
    let (sender, results) = mpsc::channel();
    // Not joined: a place still being measured when the caller stops waiting
    // only reads, and ends with the process. Once nobody listens it stops
    // after the place it is on.
    std::thread::spawn(move || {
        for (id, look) in looks {
            if sender.send((id, look())).is_err() {
                return;
            }
        }
    });
    Pending { results, ids }
}

impl Pending {
    /// What has been found, waiting at most `limit` more for the rest.
    pub fn wait(self, limit: Duration) -> Notes {
        let deadline = Instant::now().checked_add(limit);
        let mut done = Vec::new();
        let mut notes = Vec::new();
        while done.len() < self.ids.len() {
            let left = deadline.map_or(Duration::MAX, |d| {
                d.saturating_duration_since(Instant::now())
            });
            let got = if left.is_zero() {
                self.results.try_recv().ok()
            } else {
                self.results.recv_timeout(left).ok()
            };
            let Some((id, note)) = got else { break };
            done.push(id);
            notes.extend(note);
        }
        let unfinished: Vec<&'static str> = self
            .ids
            .iter()
            .copied()
            .filter(|id| !done.contains(id))
            .collect();
        if !unfinished.is_empty() {
            log::debug!(
                "clean: notes still being measured, left out: {}",
                unfinished.join(", ")
            );
        }
        // `None` sorts below every size, so those without one come last.
        notes.sort_by_key(|note| std::cmp::Reverse(note.bytes));
        Notes { notes, unfinished }
    }
}
