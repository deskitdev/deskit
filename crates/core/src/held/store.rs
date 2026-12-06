//! Where cleaned files wait before they are gone for good, and the record of
//! every clean.
//!
//! A clean does not delete in place. It moves each item into a run folder
//! here, which is instant on the same disk and can be reversed exactly. What
//! costs nothing to get back is then deleted from the run folder at once; the
//! rest waits, and its space is released on request or once it is old enough.
//!
//! ```text
//! <data dir>/runs/<run id>/manifest.json   what was moved and from where
//! <data dir>/runs/<run id>/items/<n>       the moved items themselves
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::delete::{Refused, delete_tree};
use crate::env::Env;
use crate::fsutil::measure;
use crate::{Error, Result};

/// How long a clean stays undoable before its space is released.
pub const HOLD_PERIOD: Duration = Duration::from_secs(7 * 86_400);

#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub id: String,
    /// Seconds since the Unix epoch.
    pub created_unix: u64,
    pub state: RunState,
    pub items: Vec<HeldItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunState {
    /// Items are still here and can be put back.
    Held,
    /// Everything was put back.
    Restored,
    /// Items were deleted and their space freed.
    Released,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldItem {
    /// Name of the item inside the run's `items` folder.
    pub index: u32,
    pub rule_id: String,
    /// Where the item was, and where undo returns it.
    pub original: PathBuf,
    pub bytes: u64,
    pub is_dir: bool,
    pub status: ItemStatus,
    /// For an item that is [`ItemStatus::Leftover`]: the size of what is
    /// still in holding, when it could be measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", tag = "state", content = "reason")]
pub enum ItemStatus {
    /// About to be moved. Only seen if a clean was interrupted.
    Pending,
    Held,
    Restored,
    Released,
    /// Could not be moved; it was left where it was.
    Failed(String),
    /// Deleting it was started and part of it, or all, refused. What is
    /// left stays in holding and cannot be put back; release tries again.
    Leftover,
}

impl Manifest {
    pub fn created(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.created_unix)
    }

    /// Space taken by items still waiting here.
    pub fn held_bytes(&self) -> u64 {
        self.with_status(&ItemStatus::Held).map(|i| i.bytes).sum()
    }

    pub fn held_count(&self) -> usize {
        self.with_status(&ItemStatus::Held).count()
    }

    /// Everything that was moved by this run, whatever happened to it since.
    pub fn moved_bytes(&self) -> u64 {
        self.moved().map(|i| i.bytes).sum()
    }

    pub fn moved_count(&self) -> usize {
        self.moved().count()
    }

    /// Space still taken in holding by items that could not be deleted in
    /// full. They cannot be put back; `release` tries them again.
    pub fn left_bytes(&self) -> u64 {
        self.with_status(&ItemStatus::Leftover)
            .map(|i| i.left_bytes.unwrap_or(i.bytes))
            .sum()
    }

    pub fn left_count(&self) -> usize {
        self.with_status(&ItemStatus::Leftover).count()
    }

    fn moved(&self) -> impl Iterator<Item = &HeldItem> {
        self.items.iter().filter(|i| {
            matches!(
                i.status,
                ItemStatus::Held
                    | ItemStatus::Restored
                    | ItemStatus::Released
                    | ItemStatus::Leftover
            )
        })
    }

    fn with_status<'a>(&'a self, status: &'a ItemStatus) -> impl Iterator<Item = &'a HeldItem> {
        self.items.iter().filter(move |i| &i.status == status)
    }
}

/// What releasing one run freed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Released {
    pub run_id: String,
    /// Space freed: the items deleted in full, and the part of the others
    /// that went.
    pub bytes: u64,
    /// Items deleted in full.
    pub items: usize,
    /// Items that could not be deleted in full, and what stopped them.
    pub left: Vec<Leftover>,
}

/// What is left of one item that could not be deleted in full. It stays in
/// holding, cannot be put back, and `release` tries it again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Leftover {
    /// Where the item was before it was taken.
    pub original: PathBuf,
    /// Where what is left of it is, in Deskit's holding.
    pub held_at: PathBuf,
    /// Size of what is left, when it could be measured.
    pub bytes: Option<u64>,
    /// The entries that would not be deleted, and why.
    pub refused: Vec<Refused>,
}

impl Store {
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn for_env(env: &Env) -> Self {
        Self::at(env.data_dir())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder every run is under: held items and the record of each.
    pub fn runs_dir(&self) -> PathBuf {
        self.root.join("runs")
    }

    fn run_dir(&self, id: &str) -> PathBuf {
        self.runs_dir().join(id)
    }

    pub(crate) fn items_dir(&self, id: &str) -> PathBuf {
        self.run_dir(id).join("items")
    }

    pub(crate) fn item_path(&self, id: &str, index: u32) -> PathBuf {
        self.items_dir(id).join(index.to_string())
    }

    /// Makes the folder for a new run and returns its id, a UTC timestamp
    /// such as `20261128-153045`.
    pub(crate) fn create_run(&self, now: SystemTime) -> Result<String> {
        let base = run_id(now);
        // Two runs in the same second get a numeric suffix.
        for attempt in 0..1000u32 {
            let id = if attempt == 0 {
                base.clone()
            } else {
                format!("{base}-{attempt}")
            };
            let dir = self.run_dir(&id);
            if dir.exists() {
                continue;
            }
            fs::create_dir_all(self.items_dir(&id))
                .map_err(|e| Error::io(format!("cannot create {}", dir.display()), e))?;
            return Ok(id);
        }
        Err(Error::io(
            "cannot pick a run id",
            std::io::Error::other("too many runs in one second"),
        ))
    }

    /// Writes the manifest so that a crash never leaves half a file behind.
    pub(crate) fn save(&self, manifest: &Manifest) -> Result<()> {
        let dir = self.run_dir(&manifest.id);
        let (path, temp) = (dir.join("manifest.json"), dir.join("manifest.json.tmp"));
        let json = serde_json::to_vec_pretty(manifest)
            .map_err(|e| Error::DamagedRecord(manifest.id.clone(), e.to_string()))?;
        fs::write(&temp, json)
            .and_then(|()| fs::rename(&temp, &path))
            .map_err(|e| Error::io(format!("cannot write {}", path.display()), e))
    }

    /// Forgets the saved results of `dkit analyze`, whose sizes stop being
    /// true once anything is moved, deleted or put back. Every command that
    /// does any of those comes through here first: a carrying out
    /// ([`execute_checked`](super::execute_checked)), an undo and a release.
    pub(crate) fn forget_scans(&self) {
        crate::analyze::forget_in(&self.root);
    }

    pub(crate) fn discard_run(&self, id: &str) {
        // Only ever called for a run that moved nothing; best effort.
        let _ = fs::remove_dir_all(self.run_dir(id));
    }

    pub fn load(&self, id: &str) -> Result<Manifest> {
        // The id becomes part of a path, so it must not be able to leave `runs`.
        let safe = !id.is_empty() && id.chars().all(|c| c.is_ascii_digit() || c == '-');
        if !safe {
            return Err(Error::UnknownRun(id.to_string()));
        }
        let text = fs::read(self.run_dir(id).join("manifest.json"))
            .map_err(|_| Error::UnknownRun(id.to_string()))?;
        let manifest: Manifest = serde_json::from_slice(&text)
            .map_err(|e| Error::DamagedRecord(id.to_string(), e.to_string()))?;
        if manifest.id != id {
            return Err(Error::DamagedRecord(
                id.to_string(),
                "id does not match".into(),
            ));
        }
        Ok(manifest)
    }

    /// Every recorded run, newest first. Unreadable records are skipped.
    pub fn history(&self) -> Result<Vec<Manifest>> {
        let entries = match fs::read_dir(self.runs_dir()) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::io("cannot read clean history", e)),
        };
        let mut runs: Vec<Manifest> = entries
            .flatten()
            .filter_map(|entry| self.load(&entry.file_name().to_string_lossy()).ok())
            .collect();
        runs.sort_by(|a, b| {
            b.created_unix
                .cmp(&a.created_unix)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(runs)
    }

    /// The most recent run that still has something to put back.
    pub fn latest_held(&self) -> Result<Option<Manifest>> {
        Ok(self
            .history()?
            .into_iter()
            .find(|run| run.state == RunState::Held && run.held_count() > 0))
    }

    /// Deletes what a run is holding, which frees the space and ends undo.
    ///
    /// An entry that refuses keeps only itself: everything else in the run
    /// is deleted, and the items it was in are reported in
    /// [`Released::left`]. The run is released all the same, so undo ends
    /// for it, and a later release of the same run tries what is left
    /// again, whatever became of the run since.
    pub fn release(&self, id: &str) -> Result<Released> {
        let mut manifest = self.load(id)?;
        let leftovers_only = match manifest.state {
            RunState::Held => false,
            _ if manifest.left_count() > 0 => true,
            RunState::Restored => return Err(Error::RunFinished(id.to_string(), "undone")),
            RunState::Released => return Err(Error::RunFinished(id.to_string(), "released")),
        };
        self.forget_scans();
        log::debug!(
            "release {id}: deleting {} held items, {} bytes, and {} left by an earlier release",
            manifest.held_count(),
            manifest.held_bytes(),
            manifest.left_count()
        );
        let mut released = Released {
            run_id: manifest.id.clone(),
            bytes: 0,
            items: 0,
            left: Vec::new(),
        };
        for item in &mut manifest.items {
            let take = match item.status {
                ItemStatus::Held | ItemStatus::Leftover => true,
                // Moved by a clean that was interrupted before it said so.
                ItemStatus::Pending => {
                    !leftovers_only
                        && self
                            .item_path(&manifest.id, item.index)
                            .symlink_metadata()
                            .is_ok()
                }
                _ => false,
            };
            if take {
                self.free(&manifest.id, item, &mut released);
            }
        }
        if manifest.state == RunState::Held {
            manifest.state = RunState::Released;
        }
        let _ = fs::remove_dir(self.items_dir(id)); // only when empty
        self.save(&manifest)?;
        Ok(released)
    }

    /// Deletes the held items of a run that `pick` chooses and leaves the
    /// others held. What is reported as freed really is: an item that does
    /// not go in full is reported in [`Released::left`].
    pub(crate) fn release_items(
        &self,
        manifest: &mut Manifest,
        pick: impl Fn(&HeldItem) -> bool,
    ) -> Result<Released> {
        let mut released = Released {
            run_id: manifest.id.clone(),
            bytes: 0,
            items: 0,
            left: Vec::new(),
        };
        let id = manifest.id.clone();
        for item in &mut manifest.items {
            if item.status == ItemStatus::Held && pick(item) {
                self.free(&id, item, &mut released);
            }
        }
        if manifest.held_count() == 0 {
            manifest.state = RunState::Released;
            let _ = fs::remove_dir(self.items_dir(&manifest.id)); // only when empty
        }
        self.save(manifest)?;
        Ok(released)
    }

    /// Deletes one item from holding and records what became of it.
    fn free(&self, id: &str, item: &mut HeldItem, released: &mut Released) {
        let path = self.item_path(id, item.index);
        let before = match item.status {
            ItemStatus::Leftover => item.left_bytes.unwrap_or(item.bytes),
            _ => item.bytes,
        };
        let refused = delete_tree(&path);
        log::debug!(
            "run {id}: freeing item {} ({}): {}",
            item.index,
            item.original.display(),
            if refused.is_empty() {
                "deleted".to_string()
            } else {
                format!("{} entries refused", refused.len())
            }
        );
        if refused.is_empty() {
            item.status = ItemStatus::Released;
            item.left_bytes = None;
            released.bytes += before;
            released.items += 1;
            return;
        }
        let measured = measure(&path);
        let left = (measured.unreadable == 0).then_some(measured.bytes);
        // What went is what was there less what is left; when what is left
        // cannot be measured, nothing is claimed.
        released.bytes += left.map_or(0, |left| before.saturating_sub(left));
        item.status = ItemStatus::Leftover;
        item.left_bytes = left;
        released.left.push(Leftover {
            original: item.original.clone(),
            held_at: path,
            bytes: left,
            refused,
        });
    }

    /// Releases every held run created more than `max_age` before `now`.
    /// What a run could not delete is in its [`Released::left`]; a run whose
    /// record cannot be read or written is skipped, so one run never keeps
    /// the others held.
    pub fn release_older_than(&self, max_age: Duration, now: SystemTime) -> Result<Vec<Released>> {
        let mut released = Vec::new();
        for run in self.history()? {
            let old = now
                .duration_since(run.created())
                .is_ok_and(|age| age > max_age);
            if run.state == RunState::Held && old {
                match self.release(&run.id) {
                    Ok(done) => released.push(done),
                    Err(e) => log::debug!("expiry: run {} skipped: {e}", run.id),
                }
            }
        }
        Ok(released)
    }
}

/// `20261128-153045` for the given moment, in UTC.
fn run_id(now: SystemTime) -> String {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (year, month, day) = civil_from_days(days as i64);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Calendar date for a count of days since 1970-01-01 (proleptic Gregorian).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn run_ids_are_utc_timestamps() {
        assert_eq!(run_id(at(0)), "19700101-000000");
        assert_eq!(run_id(at(951_782_400)), "20000229-000000"); // leap day
        assert_eq!(run_id(at(1_709_251_199)), "20240229-235959");
        assert_eq!(run_id(at(1_795_879_845)), "20261128-153045");
    }

    #[test]
    fn runs_in_the_same_second_get_distinct_ids() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path());
        let ids: Vec<String> = (0..3).map(|_| store.create_run(at(0)).unwrap()).collect();
        assert_eq!(
            ids,
            ["19700101-000000", "19700101-000000-1", "19700101-000000-2"]
        );
        assert!(ids.iter().all(|id| store.items_dir(id).is_dir()));
    }

    #[test]
    fn run_ids_cannot_escape_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("data"));
        fs::write(dir.path().join("manifest.json"), "{}").unwrap();
        for bad in [
            "",
            "..",
            "../..",
            "a/b",
            "20260101-000000/../..",
            "/etc",
            "x",
        ] {
            assert!(
                matches!(store.load(bad), Err(Error::UnknownRun(_))),
                "{bad:?}"
            );
            assert!(
                matches!(store.release(bad), Err(Error::UnknownRun(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn empty_store_has_no_history() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path().join("never-created"));
        assert!(store.history().unwrap().is_empty());
        assert!(store.latest_held().unwrap().is_none());
    }

    #[test]
    fn damaged_records_are_reported_and_skipped_in_history() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::at(dir.path());
        let id = store.create_run(at(0)).unwrap();
        fs::write(store.run_dir(&id).join("manifest.json"), "not json").unwrap();
        assert!(matches!(store.load(&id), Err(Error::DamagedRecord(..))));
        assert!(store.history().unwrap().is_empty());
    }
}
