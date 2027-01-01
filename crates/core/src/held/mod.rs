//! What every command that takes files away has in common.
//!
//! Nothing is deleted where it stands. An item is first moved into a run
//! folder in Deskit's own data folder ([`Store`]), after passing whatever
//! check the command brings. From there it is either deleted at once or held
//! so that [`restore`] can put it back, as the [`Hold`] policy says.
//!
//! Nothing here trusts the targets it is given. Every item is checked again
//! at the moment it is moved, because the filesystem may have changed since
//! the plan was made and because a plan can arrive from outside this program.
//!
//! The user's [`KeepList`] lives here too: it applies to every such command.

mod delete;
mod keep;
mod store;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use self::delete::in_use;
#[cfg(all(test, target_os = "macos"))]
pub(crate) use self::delete::pretend;
pub use self::delete::{Refusal, Refused};
pub(crate) use self::delete::{delete_tree, owner_of};
pub use self::keep::{KeepList, full_path};
pub use self::store::{
    HOLD_PERIOD, HeldItem, ItemStatus, Leftover, Manifest, Released, RunState, Store,
};
use crate::clean::guard::Guard;
use crate::env::{Env, real_path};
use crate::{Error, Result};

/// What removing something costs the person it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Recovery {
    /// Rebuilt without the user noticing.
    Automatic,
    /// Fetched again when next needed, which costs time and bandwidth.
    Download,
    /// Rebuilt automatically, but slowly (indexes, compiled output).
    Slow,
    /// Gone for good.
    Never,
}

/// One thing to move out of the way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub rule_id: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub is_dir: bool,
    /// What losing the item costs, taken from its rule. Decides whether it is
    /// held for undo or freed at once.
    pub recovery: Recovery,
}

/// Which cleaned items wait in holding, undoable, before their space is freed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Hold {
    /// Only what costs something to get back. Items that rebuild themselves
    /// are freed at once: undo would return nothing the user could miss, and
    /// holding them keeps the disk full for a week.
    #[default]
    Costly,
    /// Everything, so the whole clean can be undone.
    Everything,
    /// Nothing: all space is freed at once and nothing can be undone.
    Nothing,
}

impl Hold {
    pub fn holds(self, recovery: Recovery) -> bool {
        match self {
            Hold::Costly => recovery != Recovery::Automatic,
            Hold::Everything => true,
            Hold::Nothing => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outcome {
    /// `None` when nothing could be moved, in which case no run is recorded.
    pub run_id: Option<String>,
    /// Everything taken from where it was: freed and held together.
    pub moved_bytes: u64,
    pub moved_count: u64,
    /// Deleted already. This space is free and these items cannot be put back.
    pub freed_bytes: u64,
    pub freed_count: u64,
    /// Waiting in holding, where `restore` can still put them back.
    pub held_bytes: u64,
    pub held_count: u64,
    /// Items left where they were, and why.
    pub failed: Vec<Failure>,
    /// Items that were to be freed at once but could not be deleted in
    /// full. What is left of them stays in holding until `release`.
    pub left: Vec<Leftover>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failure {
    pub path: PathBuf,
    pub reason: String,
}

/// The engine behind every command that takes files away. `check` decides,
/// at the moment of moving, whether an item may still be taken: each command
/// brings its own limits, and nothing moves without passing them.
pub(crate) fn execute_checked(
    targets: &[Target],
    store: &Store,
    hold: Hold,
    now: SystemTime,
    check: &dyn Fn(&Path) -> std::result::Result<(), String>,
) -> Result<Outcome> {
    let mut outcome = Outcome {
        run_id: None,
        moved_bytes: 0,
        moved_count: 0,
        freed_bytes: 0,
        freed_count: 0,
        held_bytes: 0,
        held_count: 0,
        failed: Vec::new(),
        left: Vec::new(),
    };
    if targets.is_empty() {
        return Ok(outcome);
    }

    store.forget_scans();
    let id = store.create_run(now)?;
    let mut manifest = Manifest {
        id: id.clone(),
        created_unix: now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
        state: RunState::Held,
        items: targets
            .iter()
            .enumerate()
            .map(|(index, target)| HeldItem {
                index: index as u32,
                rule_id: target.rule_id.clone(),
                original: target.path.clone(),
                bytes: target.bytes,
                is_dir: target.is_dir,
                status: ItemStatus::Pending,
                left_bytes: None,
            })
            .collect(),
    };
    // Recorded before anything moves, so an interrupted clean can be undone:
    // undo goes by what is actually in the run folder.
    store.save(&manifest)?;

    for item in &mut manifest.items {
        let moved = check(&item.original).and_then(|()| {
            fs::rename(&item.original, store.item_path(&id, item.index)).map_err(|e| describe(&e))
        });
        match moved {
            Ok(()) => {
                log::debug!(
                    "run {id}: moved {} into holding as item {}",
                    item.original.display(),
                    item.index
                );
                item.status = ItemStatus::Held;
                outcome.moved_bytes += item.bytes;
                outcome.moved_count += 1;
            }
            Err(reason) => {
                log::debug!(
                    "run {id}: left {} where it was: {reason}",
                    item.original.display()
                );
                outcome.failed.push(Failure {
                    path: item.original.clone(),
                    reason: reason.clone(),
                });
                item.status = ItemStatus::Failed(reason);
            }
        }
    }

    if outcome.moved_count == 0 {
        store.discard_run(&id);
    } else {
        // Saved with everything held before any deleting starts, so a crash
        // in between leaves a run that can still be undone or released.
        store.save(&manifest)?;
        let free_now: Vec<bool> = targets.iter().map(|t| !hold.holds(t.recovery)).collect();
        let freed = store.release_items(&mut manifest, |item| free_now[item.index as usize])?;
        outcome.freed_bytes = freed.bytes;
        outcome.freed_count = freed.items as u64;
        outcome.left = freed.left;
        outcome.held_bytes = manifest.held_bytes();
        outcome.held_count = manifest.held_count() as u64;
        log::debug!(
            "run {id}: {} moved, {} of them freed at once, {} held ({hold:?})",
            outcome.moved_count,
            outcome.freed_count,
            outcome.held_count
        );
        outcome.run_id = Some(id);
    }
    Ok(outcome)
}

/// Checks that `path` is still there and still the thing that was planned,
/// not a link and not reached through one.
pub(crate) fn unmoved(path: &Path) -> std::result::Result<(), String> {
    let meta = path
        .symlink_metadata()
        .map_err(|_| "is no longer there".to_string())?;
    if meta.file_type().is_symlink() {
        return Err("is a symbolic link".into());
    }
    // The folders above must be exactly what they were when planned. If one
    // has been swapped for a link, the path now points somewhere else.
    let parent = path.parent().ok_or("has no parent folder")?;
    let real_parent =
        real_path(parent).map_err(|_| "its location could not be verified".to_string())?;
    if real_parent != parent {
        return Err("its location changed since the preview".into());
    }
    Ok(())
}

fn describe(error: &std::io::Error) -> String {
    use std::io::ErrorKind;
    if in_use(error) {
        return "is in use".into();
    }
    match error.kind() {
        // Windows refuses to move a folder while a program has a file in it
        // open, and gives the same error as for missing rights.
        ErrorKind::PermissionDenied if cfg!(windows) => "in use, or permission denied".into(),
        ErrorKind::PermissionDenied => "permission denied".into(),
        ErrorKind::CrossesDevices => "is on a different disk, which is not supported yet".into(),
        ErrorKind::NotFound => "is no longer there".into(),
        ErrorKind::ResourceBusy => "is in use".into(),
        _ => error.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Restored {
    pub run_id: String,
    pub restored_bytes: u64,
    pub restored_count: u64,
    /// Items that stay held because they could not be put back, and why.
    pub kept: Vec<Failure>,
    /// Everything the run is still holding afterwards: items that were not
    /// asked for, and those in `kept`.
    pub held_bytes: u64,
    pub held_count: u64,
}

/// Puts back everything a run is holding. `run` is a run id, or `None` for
/// the most recent run that still holds something.
pub fn restore(run: Option<&str>, env: &Env, store: &Store) -> Result<Restored> {
    restore_only(run, &[], env, store)
}

/// Puts back part of what a run is holding: the items at `only`, and the
/// items inside any folder named there. An empty `only` means everything.
///
/// Every path must match something the run still holds, or nothing at all is
/// put back: a mistyped path should not quietly restore half of what was
/// meant.
pub fn restore_only(
    run: Option<&str>,
    only: &[PathBuf],
    env: &Env,
    store: &Store,
) -> Result<Restored> {
    let mut manifest = match run {
        Some(id) => store.load(id)?,
        None => store.latest_held()?.ok_or(Error::NothingToUndo)?,
    };
    match manifest.state {
        RunState::Held => {}
        RunState::Restored => return Err(Error::RunFinished(manifest.id, "undone")),
        RunState::Released => return Err(Error::RunFinished(manifest.id, "released")),
    }

    store.forget_scans();
    let guard = Guard::new(env);
    let id = manifest.id.clone();
    // What is in the run folder is the truth, whatever the record says: a
    // clean that was interrupted leaves items marked pending. What is left
    // of an item that could not be deleted in full is not the item, so it
    // is never put back.
    let present = |item: &HeldItem| {
        item.status != ItemStatus::Leftover
            && store.item_path(&id, item.index).symlink_metadata().is_ok()
    };
    let wanted =
        |item: &HeldItem| only.is_empty() || only.iter().any(|p| item.original.starts_with(p));
    for path in only {
        let matched = manifest
            .items
            .iter()
            .any(|item| present(item) && item.original.starts_with(path));
        if !matched {
            return Err(Error::NotHeld {
                run: id,
                path: path.clone(),
            });
        }
    }

    let mut restored = Restored {
        run_id: id.clone(),
        restored_bytes: 0,
        restored_count: 0,
        kept: Vec::new(),
        held_bytes: 0,
        held_count: 0,
    };

    for item in &mut manifest.items {
        if !present(item) {
            continue;
        }
        if wanted(item) {
            let held = store.item_path(&id, item.index);
            let put = put_back(&guard, env, &held, &item.original);
            log::debug!(
                "undo {id}: item {} to {}: {}",
                item.index,
                item.original.display(),
                put.as_ref()
                    .map_or_else(|reason| reason.as_str(), |()| "put back")
            );
            match put {
                Ok(()) => {
                    item.status = ItemStatus::Restored;
                    restored.restored_bytes += item.bytes;
                    restored.restored_count += 1;
                    continue;
                }
                Err(reason) => restored.kept.push(Failure {
                    path: item.original.clone(),
                    reason,
                }),
            }
        }
        item.status = ItemStatus::Held;
        restored.held_bytes += item.bytes;
        restored.held_count += 1;
    }

    if restored.held_count == 0 {
        manifest.state = RunState::Restored;
        let _ = fs::remove_dir(store.items_dir(&id)); // empty now
    }
    store.save(&manifest)?;
    Ok(restored)
}

fn put_back(
    guard: &Guard,
    env: &Env,
    held: &Path,
    original: &Path,
) -> std::result::Result<(), String> {
    // The record could have been edited, so an item only goes back to a
    // place one of the commands could have taken it from: somewhere a clean
    // may reach, a build folder's place inside a project, where an app or
    // its files were, or an installer's place in Downloads or on the Desktop.
    if let Err(reason) = guard.check(original) {
        crate::purge::location(env, original)
            .or_else(|_| crate::uninstall::location(env, original))
            .or_else(|_| crate::installers::location(env, original))
            .map_err(|_| reason.to_string())?;
    }
    if let Some(parent) = original.parent() {
        fs::create_dir_all(parent).map_err(|e| describe(&e))?;
    }
    if let Ok(existing) = original.symlink_metadata() {
        // An app often recreates its cache folder straight away. An empty one
        // can make way; `remove_dir` refuses anything that has content.
        let made_way = existing.is_dir() && fs::remove_dir(original).is_ok();
        if !made_way {
            return Err("something new is already there".into());
        }
    }
    fs::rename(held, original).map_err(|e| describe(&e))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::clean::execute;
    use crate::held::Released;

    struct Home {
        _dir: tempfile::TempDir,
        path: PathBuf,
    }

    impl Home {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = real_path(dir.path()).unwrap();
            Self { _dir: dir, path }
        }

        fn file(&self, relative: &str, content: &str) -> PathBuf {
            let path = self.path.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }

        fn env(&self) -> Env {
            Env::new(&self.path)
        }

        fn store(&self) -> Store {
            Store::for_env(&self.env())
        }

        fn target(&self, relative: &str) -> Target {
            let path = self.path.join(relative);
            Target {
                rule_id: "test".into(),
                is_dir: path.is_dir(),
                path,
                bytes: 1_000,
                recovery: Recovery::Download,
            }
        }

        fn clean(&self, relative: &[&str]) -> Outcome {
            let targets: Vec<Target> = relative.iter().map(|r| self.target(r)).collect();
            execute(&targets, &self.env(), &self.store(), Hold::Costly, now()).unwrap()
        }
    }

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }

    fn reasons(failures: &[Failure]) -> Vec<&str> {
        failures.iter().map(|f| f.reason.as_str()).collect()
    }

    #[test]
    fn clean_moves_items_and_undo_returns_them_exactly() {
        let home = Home::new();
        let a = home.file("Library/Caches/app/data/a.bin", "alpha");
        let b = home.file("Library/Caches/loose.db", "beta");
        let keep = home.file("Library/Caches/other/keep.bin", "keep");

        let outcome = home.clean(&["Library/Caches/app", "Library/Caches/loose.db"]);

        assert_eq!((outcome.moved_count, outcome.moved_bytes), (2, 2_000));
        assert!(outcome.failed.is_empty());
        assert!(!a.exists() && !b.exists() && keep.exists());
        let id = outcome.run_id.unwrap();
        let run = home.store().load(&id).unwrap();
        assert_eq!(run.state, RunState::Held);
        assert_eq!((run.held_count(), run.held_bytes()), (2, 2_000));
        assert_eq!(home.store().history().unwrap(), [run]);

        let restored = restore(None, &home.env(), &home.store()).unwrap();

        assert_eq!(
            (restored.restored_count, restored.restored_bytes),
            (2, 2_000)
        );
        assert!(restored.kept.is_empty());
        assert_eq!(fs::read_to_string(&a).unwrap(), "alpha");
        assert_eq!(fs::read_to_string(&b).unwrap(), "beta");
        let run = home.store().load(&id).unwrap();
        assert_eq!(run.state, RunState::Restored);
        assert!(!home.store().items_dir(&id).exists());
        // A finished run cannot be undone or released again.
        assert!(matches!(
            restore(Some(&id), &home.env(), &home.store()),
            Err(Error::RunFinished(_, "undone"))
        ));
        assert!(matches!(
            home.store().release(&id),
            Err(Error::RunFinished(_, "undone"))
        ));
        assert!(matches!(
            restore(None, &home.env(), &home.store()),
            Err(Error::NothingToUndo)
        ));
    }

    #[test]
    fn refuses_protected_targets_even_when_handed_them_directly() {
        let home = Home::new();
        let thesis = home.file("Documents/thesis.txt", "years of work");
        let key = home.file(".ssh/id_ed25519", "secret");
        home.file("Library/Caches/app/x", "x");
        let outside = Home::new();
        let foreign = outside.file("Library/Caches/app/x", "theirs");
        let mut targets = vec![
            home.target("Documents/thesis.txt"),
            home.target(".ssh"),
            home.target("Library"),
            home.target("Library/Caches/app"),
        ];
        targets.push(Target {
            rule_id: "test".into(),
            path: foreign.parent().unwrap().to_path_buf(),
            bytes: 1,
            is_dir: true,
            recovery: Recovery::Automatic,
        });

        let outcome = execute(&targets, &home.env(), &home.store(), Hold::Nothing, now()).unwrap();

        assert_eq!(outcome.moved_count, 1);
        assert_eq!(
            reasons(&outcome.failed),
            [
                "inside a protected folder",
                "too close to the top of your home folder",
                "too close to the top of your home folder",
                "outside your home and temp folders",
            ]
        );
        assert_eq!(fs::read_to_string(thesis).unwrap(), "years of work");
        assert_eq!(fs::read_to_string(key).unwrap(), "secret");
        assert_eq!(fs::read_to_string(foreign).unwrap(), "theirs");
    }

    #[test]
    fn refuses_links_and_paths_that_were_swapped_after_the_preview() {
        let home = Home::new();
        let novel = home.file("Documents/novel/chapter1.txt", "once upon a time");
        home.file("Library/Caches/app/x", "x");
        crate::env::link_folder(
            home.path.join("Documents/novel"),
            home.path.join("Library/Caches/link"),
        )
        .unwrap();
        // The plan named ~/Stuff/Caches/novel. Before the clean runs, the
        // Caches folder is replaced by a link into Documents.
        fs::create_dir_all(home.path.join("Stuff")).unwrap();
        crate::env::link_folder(home.path.join("Documents"), home.path.join("Stuff/Caches"))
            .unwrap();

        let outcome = home.clean(&[
            "Library/Caches/link",
            "Stuff/Caches/novel",
            "Library/Caches/gone",
        ]);

        assert_eq!(outcome.moved_count, 0);
        assert_eq!(
            reasons(&outcome.failed),
            [
                "is a symbolic link",
                "its location changed since the preview",
                "is no longer there",
            ]
        );
        assert_eq!(fs::read_to_string(novel).unwrap(), "once upon a time");
        // Nothing moved, so nothing is recorded.
        assert_eq!(outcome.run_id, None);
        assert!(home.store().history().unwrap().is_empty());
    }

    #[test]
    fn the_keep_list_holds_at_the_moment_of_moving_but_not_against_undo() {
        let home = Home::new();
        let kept = home.file("Library/Caches/kept/x", "mine");
        let other = home.file("Library/Caches/other/x", "x");
        let targets = [
            home.target("Library/Caches/kept"),
            home.target("Library/Caches/other"),
        ];
        // The plan was made before the folder went on the list.
        let env = home
            .env()
            .with_keep([home.path.join("Library/Caches/kept")]);

        let outcome = execute(&targets, &env, &home.store(), Hold::Nothing, now()).unwrap();

        assert_eq!(outcome.moved_count, 1);
        assert_eq!(reasons(&outcome.failed), ["on your keep list"]);
        assert_eq!(fs::read_to_string(kept).unwrap(), "mine");
        assert!(!other.exists());

        // A path added to the list after a clean can still be put back.
        home.file("Library/Caches/later/x", "x");
        let id = home.clean(&["Library/Caches/later"]).run_id.unwrap();
        let env = home
            .env()
            .with_keep([home.path.join("Library/Caches/later")]);
        let restored = restore(Some(&id), &env, &home.store()).unwrap();
        assert_eq!(restored.restored_count, 1);
        assert!(restored.kept.is_empty());
    }

    #[test]
    fn a_rule_cannot_clean_deskits_own_records() {
        let home = Home::new();
        home.file("Library/Caches/app/x", "x");
        let first = home.clean(&["Library/Caches/app"]).run_id.unwrap();
        let record = home.store().root().join("runs").join(&first);

        let targets = [Target {
            rule_id: "test".into(),
            path: record.clone(),
            bytes: 1,
            is_dir: true,
            recovery: Recovery::Automatic,
        }];
        let outcome = execute(&targets, &home.env(), &home.store(), Hold::Costly, now()).unwrap();

        assert_eq!(outcome.moved_count, 0);
        assert_eq!(reasons(&outcome.failed), ["inside a protected folder"]);
        assert!(record.join("manifest.json").exists());
    }

    #[test]
    fn undo_keeps_items_whose_place_has_been_taken() {
        let home = Home::new();
        home.file("Library/Caches/one/x", "old one");
        home.file("Library/Caches/two/x", "old two");
        home.file("Library/Caches/three/x", "old three");
        let id = home
            .clean(&[
                "Library/Caches/one",
                "Library/Caches/two",
                "Library/Caches/three",
            ])
            .run_id
            .unwrap();
        // Apps recreate their folders: one with new content, one empty.
        home.file("Library/Caches/one/x", "new one");
        fs::create_dir_all(home.path.join("Library/Caches/two")).unwrap();

        let restored = restore(Some(&id), &home.env(), &home.store()).unwrap();

        assert_eq!(restored.restored_count, 2);
        assert_eq!(reasons(&restored.kept), ["something new is already there"]);
        let read = |r: &str| fs::read_to_string(home.path.join(r)).unwrap();
        assert_eq!(read("Library/Caches/one/x"), "new one");
        assert_eq!(read("Library/Caches/two/x"), "old two");
        assert_eq!(read("Library/Caches/three/x"), "old three");
        // The run stays held for the one item, which can still be released.
        let run = home.store().load(&id).unwrap();
        assert_eq!((run.state, run.held_count()), (RunState::Held, 1));
        assert_eq!(
            home.store().release(&id).unwrap(),
            Released {
                run_id: id,
                bytes: 1_000,
                items: 1,
                left: Vec::new(),
            }
        );
    }

    #[test]
    fn undo_can_put_back_chosen_items_and_leave_the_rest_held() {
        let home = Home::new();
        for name in ["one", "two", "deep/three", "deep/four"] {
            home.file(&format!("Library/Caches/{name}/x"), name);
        }
        let id = home
            .clean(&[
                "Library/Caches/one",
                "Library/Caches/two",
                "Library/Caches/deep/three",
                "Library/Caches/deep/four",
            ])
            .run_id
            .unwrap();
        let (env, store) = (home.env(), home.store());
        let at = |r: &str| home.path.join(r);

        // A path the run does not hold stops the whole undo, even next to
        // one that it does. A longer name is not a match.
        for missing in [
            "Library/Caches/nope",
            "Library/Caches/on",
            "Library/Caches/one/x",
        ] {
            let only = [at("Library/Caches/one"), at(missing)];
            assert!(
                matches!(
                    restore_only(Some(&id), &only, &env, &store),
                    Err(Error::NotHeld { .. })
                ),
                "{missing}"
            );
        }
        assert!(!at("Library/Caches/one").exists());

        // One item by its own path.
        let restored = restore_only(Some(&id), &[at("Library/Caches/one")], &env, &store).unwrap();
        assert_eq!(
            (restored.restored_count, restored.restored_bytes),
            (1, 1_000)
        );
        assert_eq!((restored.held_count, restored.held_bytes), (3, 3_000));
        assert!(restored.kept.is_empty());
        assert_eq!(
            fs::read_to_string(at("Library/Caches/one/x")).unwrap(),
            "one"
        );
        assert!(!at("Library/Caches/two").exists());
        let run = store.load(&id).unwrap();
        assert_eq!((run.state, run.held_count()), (RunState::Held, 3));
        assert_eq!(run.items[0].status, ItemStatus::Restored);

        // It is no longer held, so asking again is an error, not a no-op.
        assert!(matches!(
            restore_only(Some(&id), &[at("Library/Caches/one")], &env, &store),
            Err(Error::NotHeld { .. })
        ));

        // A folder puts back every held item inside it.
        let restored = restore_only(None, &[at("Library/Caches/deep")], &env, &store).unwrap();
        assert_eq!((restored.restored_count, restored.held_count), (2, 1));
        assert!(at("Library/Caches/deep/three/x").exists());
        assert!(at("Library/Caches/deep/four/x").exists());

        // The rest follows with a plain undo, which finishes the run.
        let restored = restore(Some(&id), &env, &store).unwrap();
        assert_eq!((restored.restored_count, restored.held_count), (1, 0));
        assert_eq!(store.load(&id).unwrap().state, RunState::Restored);
        assert!(!store.items_dir(&id).exists());
    }

    #[test]
    fn release_frees_the_space_and_ends_undo() {
        let home = Home::new();
        home.file("Library/Caches/app/x", "x");
        let id = home.clean(&["Library/Caches/app"]).run_id.unwrap();
        let store = home.store();
        assert!(store.items_dir(&id).join("0").exists());

        let released = store.release(&id).unwrap();

        assert_eq!(
            released,
            Released {
                run_id: id.clone(),
                bytes: 1_000,
                items: 1,
                left: Vec::new(),
            }
        );
        assert!(!store.items_dir(&id).exists());
        let run = store.load(&id).unwrap();
        assert_eq!(
            (run.state, run.held_bytes(), run.moved_bytes()),
            (RunState::Released, 0, 1_000)
        );
        assert!(matches!(
            store.release(&id),
            Err(Error::RunFinished(_, "released"))
        ));
        assert!(matches!(
            restore(Some(&id), &home.env(), &store),
            Err(Error::RunFinished(_, "released"))
        ));
        assert!(matches!(
            restore(None, &home.env(), &store),
            Err(Error::NothingToUndo)
        ));
        assert!(!home.path.join("Library/Caches/app").exists());
    }

    #[cfg(unix)]
    #[test]
    fn folders_made_read_only_by_their_tool_are_still_freed() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path, mode: u32| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        let home = Home::new();
        // Laid out as Go leaves its module cache: files in folders nobody
        // may write to, and a link out that must not be followed.
        let outside = home.file("elsewhere/kept.txt", "kept");
        let elsewhere = outside.parent().unwrap().to_path_buf();
        let lay_out = |top: &str| {
            let module = format!("{top}/example.com/m@v1");
            home.file(&format!("{module}/go.mod"), "module m");
            home.file(&format!("{module}/sub/a.go"), "package a");
            std::os::unix::fs::symlink(&elsewhere, home.path.join(&module).join("link")).unwrap();
            for folder in [
                format!("{module}/sub"),
                module,
                format!("{top}/example.com"),
            ] {
                mode(&home.path.join(folder), 0o555);
            }
        };
        mode(&elsewhere, 0o555);

        // Held, then released.
        lay_out("go/pkg/mod");
        let id = home.clean(&["go/pkg/mod"]).run_id.unwrap();
        let store = home.store();
        assert_eq!(store.release(&id).unwrap().items, 1);
        assert!(!store.items_dir(&id).exists());

        // Freed at once.
        lay_out("cache/tool");
        let targets = [home.target("cache/tool")];
        let outcome = execute(&targets, &home.env(), &store, Hold::Nothing, now()).unwrap();
        assert_eq!((outcome.freed_count, outcome.held_count), (1, 0));
        assert!(!home.path.join("cache/tool").exists());

        // What the links led to is as it was.
        assert!(outside.exists());
        let kept = fs::metadata(&elsewhere).unwrap().permissions().mode();
        assert_eq!(kept & 0o777, 0o555);
        mode(&elsewhere, 0o755);
    }

    /// Lays out, at `relative`, an app's cache with a folder in it that a
    /// program running as root wrote, as found on a tester's Mac. Tests
    /// cannot make root's files, so the folder is put down to root by name
    /// and made read-only: the refusal is real.
    #[cfg(unix)]
    fn with_roots_folder(home: &Home, relative: &str) {
        home.file(&format!("{relative}/mine.db"), "mine");
        let theirs = home.path.join(relative).join("com.example.recovery");
        home.file(
            &format!("{relative}/com.example.recovery/queued_reports/r.json"),
            "r",
        );
        delete::pretend::roots_own(&["com.example.recovery", "queued_reports"]);
        read_only(&theirs.join("queued_reports"), true);
        read_only(&theirs, true);
    }

    #[cfg(unix)]
    fn read_only(path: &Path, on: bool) {
        use std::os::unix::fs::PermissionsExt;
        let mode = if on { 0o555 } else { 0o755 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// What the person does with the `sudo rm -rf` line the report gives.
    #[cfg(unix)]
    fn root_deletes(folder: &Path) {
        read_only(&folder.join("queued_reports"), false);
        read_only(folder, false);
        fs::remove_dir_all(folder).unwrap();
        delete::pretend::roots_own(&[]);
    }

    #[cfg(unix)]
    #[test]
    fn release_frees_all_but_another_users_folder_and_tries_it_again() {
        let home = Home::new();
        home.file("Library/Caches/one/x", "x");
        with_roots_folder(&home, "Library/Caches/two");
        home.file("Library/Caches/three/x", "x");
        let id = home
            .clean(&[
                "Library/Caches/one",
                "Library/Caches/two",
                "Library/Caches/three",
            ])
            .run_id
            .unwrap();
        let store = home.store();
        let theirs = store.item_path(&id, 1).join("com.example.recovery");

        let released = store.release(&id).unwrap();

        assert_eq!(released.items, 2);
        assert!(released.bytes >= 2_000);
        let [left] = released.left.as_slice() else {
            panic!("{released:?}");
        };
        assert_eq!(left.original, home.path.join("Library/Caches/two"));
        assert_eq!(left.held_at, store.item_path(&id, 1));
        assert!(left.bytes.is_some());
        assert_eq!(
            left.refused,
            [Refused {
                path: theirs.clone(),
                reason: Refusal::NotOwner { owner: 0 },
            }]
        );
        // Everything else went, the rest of that item too.
        assert!(!store.item_path(&id, 0).exists() && !store.item_path(&id, 2).exists());
        assert!(!store.item_path(&id, 1).join("mine.db").exists());
        // The record says what is left, and undo does not pretend.
        let run = store.load(&id).unwrap();
        assert_eq!(run.state, RunState::Released);
        assert_eq!(run.items[1].status, ItemStatus::Leftover);
        assert_eq!((run.left_count(), run.held_count()), (1, 0));
        assert_eq!(Some(run.left_bytes()), left.bytes);
        assert_eq!(run.moved_count(), 3);
        assert_eq!(store.history().unwrap(), [run]);
        assert!(matches!(
            restore(Some(&id), &home.env(), &store),
            Err(Error::RunFinished(_, "released"))
        ));
        assert!(matches!(
            restore(None, &home.env(), &store),
            Err(Error::NothingToUndo)
        ));

        // Asked again while it still refuses: the same, and nothing breaks.
        let again = store.release(&id).unwrap();
        assert_eq!((again.items, again.bytes, again.left.len()), (0, 0, 1));

        // Once the person has deleted it, the next release finishes.
        root_deletes(&theirs);
        let last = store.release(&id).unwrap();
        assert_eq!((last.items, last.left.len()), (1, 0));
        assert!(!store.items_dir(&id).exists());
        let run = store.load(&id).unwrap();
        assert_eq!(run.items[1].status, ItemStatus::Released);
        assert_eq!(run.left_count(), 0);
        assert!(matches!(
            store.release(&id),
            Err(Error::RunFinished(_, "released"))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn an_item_freed_at_once_that_does_not_go_in_full_is_never_put_back() {
        let home = Home::new();
        with_roots_folder(&home, "Library/Caches/rebuilt");
        home.file("Library/Caches/fetched/x", "y");
        let mut targets = [
            home.target("Library/Caches/rebuilt"),
            home.target("Library/Caches/fetched"),
        ];
        targets[0].recovery = Recovery::Automatic;
        let store = home.store();

        let outcome = execute(&targets, &home.env(), &store, Hold::Costly, now()).unwrap();

        assert_eq!((outcome.freed_count, outcome.held_count), (0, 1));
        assert_eq!(outcome.left.len(), 1);
        assert_eq!(
            outcome.left[0].original,
            home.path.join("Library/Caches/rebuilt")
        );
        let id = outcome.run_id.unwrap();
        let run = store.load(&id).unwrap();
        assert_eq!(run.state, RunState::Held);
        assert_eq!(run.items[0].status, ItemStatus::Leftover);

        // Undo puts back what is held, and not half of a cache.
        let restored = restore(None, &home.env(), &store).unwrap();
        assert_eq!((restored.restored_count, restored.held_count), (1, 0));
        assert!(restored.kept.is_empty());
        assert!(!home.path.join("Library/Caches/rebuilt").exists());
        assert!(home.path.join("Library/Caches/fetched/x").exists());
        assert!(matches!(
            restore_only(
                Some(&id),
                &[home.path.join("Library/Caches/rebuilt")],
                &home.env(),
                &store
            ),
            Err(Error::RunFinished(_, "undone"))
        ));
        let run = store.load(&id).unwrap();
        assert_eq!((run.state, run.left_count()), (RunState::Restored, 1));

        // An undone run with something left can still be released.
        root_deletes(&store.item_path(&id, 0).join("com.example.recovery"));
        let released = store.release(&id).unwrap();
        assert_eq!((released.items, released.left.len()), (1, 0));
        assert_eq!(store.load(&id).unwrap().state, RunState::Restored);
        assert!(!store.items_dir(&id).exists());
    }

    #[cfg(unix)]
    #[test]
    fn expiry_frees_what_it_can_and_goes_on_to_the_next_run() {
        let home = Home::new();
        let store = home.store();
        let day = Duration::from_secs(86_400);
        let mut ids = Vec::new();
        for name in ["stuck", "fine"] {
            let relative = format!("Library/Caches/{name}");
            if name == "stuck" {
                with_roots_folder(&home, &relative);
            } else {
                home.file(&format!("{relative}/x"), "x");
            }
            let targets = [home.target(&relative)];
            let then = now() - day * 10;
            let outcome = execute(&targets, &home.env(), &store, Hold::Costly, then).unwrap();
            ids.push(outcome.run_id.unwrap());
        }
        // A run whose record is damaged is skipped, not fatal.
        home.file("Library/Caches/damaged/x", "x");
        let targets = [home.target("Library/Caches/damaged")];
        let damaged = execute(&targets, &home.env(), &store, Hold::Costly, now() - day * 9)
            .unwrap()
            .run_id
            .unwrap();
        fs::write(
            store
                .root()
                .join("runs")
                .join(&damaged)
                .join("manifest.json"),
            "not json",
        )
        .unwrap();

        let released = store.release_older_than(HOLD_PERIOD, now()).unwrap();

        let by_id = |id: &str| released.iter().find(|r| r.run_id == id).unwrap();
        assert_eq!(released.len(), 2, "{released:?}");
        assert_eq!(by_id(&ids[0]).left.len(), 1);
        assert_eq!((by_id(&ids[1]).items, by_id(&ids[1]).left.len()), (1, 0));
        for id in &ids {
            assert_eq!(store.load(id).unwrap().state, RunState::Released);
        }
        root_deletes(&store.item_path(&ids[0], 0).join("com.example.recovery"));
    }

    /// A clean of one item that rebuilds itself and one that has to be
    /// downloaded again, under the given policy.
    fn mixed_clean(home: &Home, hold: Hold) -> Outcome {
        home.file("Library/Caches/rebuilt/x", "x");
        home.file("Library/Caches/fetched/x", "y");
        let mut targets = [
            home.target("Library/Caches/rebuilt"),
            home.target("Library/Caches/fetched"),
        ];
        targets[0].recovery = Recovery::Automatic;
        execute(&targets, &home.env(), &home.store(), hold, now()).unwrap()
    }

    #[test]
    fn what_rebuilds_itself_is_freed_at_once_and_the_rest_is_held() {
        let home = Home::new();
        let outcome = mixed_clean(&home, Hold::Costly);

        assert_eq!((outcome.moved_count, outcome.moved_bytes), (2, 2_000));
        assert_eq!((outcome.freed_count, outcome.freed_bytes), (1, 1_000));
        assert_eq!((outcome.held_count, outcome.held_bytes), (1, 1_000));
        let store = home.store();
        let id = outcome.run_id.unwrap();
        assert!(!store.item_path(&id, 0).exists());
        assert!(store.item_path(&id, 1).exists());
        let run = store.load(&id).unwrap();
        assert_eq!(run.state, RunState::Held);
        assert_eq!(run.items[0].status, ItemStatus::Released);
        assert_eq!(run.items[1].status, ItemStatus::Held);

        // Undo returns the held item only; the freed one is gone.
        let restored = restore(None, &home.env(), &store).unwrap();
        assert_eq!(restored.restored_count, 1);
        assert!(restored.kept.is_empty());
        assert!(home.path.join("Library/Caches/fetched/x").exists());
        assert!(!home.path.join("Library/Caches/rebuilt").exists());
    }

    #[test]
    fn hold_policy_can_keep_everything_or_nothing() {
        let home = Home::new();
        let outcome = mixed_clean(&home, Hold::Everything);
        assert_eq!((outcome.freed_count, outcome.held_count), (0, 2));
        let restored = restore(None, &home.env(), &home.store()).unwrap();
        assert_eq!(restored.restored_count, 2);
        assert!(home.path.join("Library/Caches/rebuilt/x").exists());

        let home = Home::new();
        let outcome = mixed_clean(&home, Hold::Nothing);
        assert_eq!((outcome.freed_count, outcome.held_count), (2, 0));
        let store = home.store();
        let id = outcome.run_id.unwrap();
        assert_eq!(store.load(&id).unwrap().state, RunState::Released);
        assert!(!store.items_dir(&id).exists());
        assert!(matches!(
            restore(None, &home.env(), &store),
            Err(Error::NothingToUndo)
        ));
        assert!(matches!(
            restore(Some(&id), &home.env(), &store),
            Err(Error::RunFinished(_, "released"))
        ));
    }

    #[test]
    fn hold_policies_match_recovery_costs() {
        use Recovery::{Automatic, Download, Never, Slow};
        for recovery in [Automatic, Download, Slow, Never] {
            assert_eq!(Hold::Costly.holds(recovery), recovery != Automatic);
            assert!(Hold::Everything.holds(recovery));
            assert!(!Hold::Nothing.holds(recovery));
        }
    }

    #[test]
    fn only_old_runs_are_released_automatically() {
        let home = Home::new();
        let store = home.store();
        let day = Duration::from_secs(86_400);
        let mut ids = Vec::new();
        for (name, age_days) in [("old", 10), ("recent", 2)] {
            home.file(&format!("Library/Caches/{name}/x"), "x");
            let targets = [home.target(&format!("Library/Caches/{name}"))];
            let then = now() - day * age_days;
            let outcome = execute(&targets, &home.env(), &store, Hold::Costly, then).unwrap();
            ids.push(outcome.run_id.unwrap());
        }

        let released = store.release_older_than(day * 7, now()).unwrap();

        assert_eq!(released.len(), 1);
        assert_eq!(released[0].run_id, ids[0]);
        assert_eq!(store.load(&ids[1]).unwrap().state, RunState::Held);
        // Newest first, and undo picks the run that is still held.
        let history: Vec<String> = store.history().unwrap().into_iter().map(|r| r.id).collect();
        assert_eq!(history, [ids[1].clone(), ids[0].clone()]);
        assert_eq!(restore(None, &home.env(), &store).unwrap().run_id, ids[1]);
    }

    #[test]
    fn an_interrupted_clean_can_still_be_undone() {
        let home = Home::new();
        let file = home.file("Library/Caches/app/x", "x");
        let id = home.clean(&["Library/Caches/app"]).run_id.unwrap();
        // Simulate a crash after the move but before the record was updated.
        let store = home.store();
        let mut run = store.load(&id).unwrap();
        run.items[0].status = ItemStatus::Pending;
        store.save(&run).unwrap();

        let restored = restore(Some(&id), &home.env(), &store).unwrap();

        assert_eq!(restored.restored_count, 1);
        assert_eq!(fs::read_to_string(file).unwrap(), "x");
    }

    #[test]
    fn nothing_to_do_records_nothing() {
        let home = Home::new();
        let outcome = execute(&[], &home.env(), &home.store(), Hold::Costly, now()).unwrap();
        assert_eq!(outcome.run_id, None);
        assert!(!home.store().root().exists());
    }

    #[cfg(windows)]
    #[test]
    fn junctions_inside_what_was_held_go_or_come_back_as_links() {
        let home = Home::new();
        let kept = home.file("elsewhere/kept.txt", "kept");
        let elsewhere = kept.parent().unwrap().to_path_buf();
        let lay_out = || {
            home.file("Library/Caches/app/x", "x");
            let link = home.path.join("Library/Caches/app/link");
            crate::env::link_folder(&elsewhere, &link).unwrap();
            link
        };
        let store = home.store();

        // Held and put back: still a link to the same folder.
        let link = lay_out();
        home.clean(&["Library/Caches/app"]);
        assert!(link.symlink_metadata().is_err());
        restore(None, &home.env(), &store).unwrap();
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(link.join("kept.txt")).unwrap(), "kept");

        // Held and released.
        let id = home.clean(&["Library/Caches/app"]).run_id.unwrap();
        assert_eq!(store.release(&id).unwrap().items, 1);
        assert!(!store.items_dir(&id).exists());
        assert_eq!(fs::read_to_string(&kept).unwrap(), "kept");

        // Freed at once.
        lay_out();
        let targets = [home.target("Library/Caches/app")];
        let outcome = execute(&targets, &home.env(), &store, Hold::Nothing, now()).unwrap();
        assert_eq!((outcome.freed_count, outcome.held_count), (1, 0));
        assert_eq!(fs::read_to_string(&kept).unwrap(), "kept");
    }

    #[cfg(windows)]
    #[test]
    fn what_a_program_has_open_is_left_where_it_is_and_says_so() {
        use std::os::windows::fs::OpenOptionsExt;
        let home = Home::new();
        let inside = home.file("Library/Caches/app/busy.db", "busy");
        let alone = home.file("Library/Caches/alone.db", "busy");
        home.file("Library/Caches/free/x", "x");
        let open = |path: &Path| {
            let mut options = fs::File::options();
            options.read(true).share_mode(1).open(path).unwrap()
        };
        let held_open = (open(&inside), open(&alone));

        let outcome = home.clean(&[
            "Library/Caches/app",
            "Library/Caches/alone.db",
            "Library/Caches/free",
        ]);

        assert_eq!(outcome.moved_count, 1);
        assert_eq!(
            reasons(&outcome.failed),
            ["in use, or permission denied", "is in use"]
        );
        drop(held_open);
        assert_eq!(fs::read_to_string(&inside).unwrap(), "busy");
        assert_eq!(fs::read_to_string(&alone).unwrap(), "busy");
    }
}
