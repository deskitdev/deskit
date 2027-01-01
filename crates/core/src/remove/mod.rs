//! Removing Deskit itself: the files it keeps, and the program when it is
//! Deskit's own to delete.
//!
//! Every other command that takes files away moves them into holding first.
//! This one cannot: holding is among the things it deletes. So it has limits
//! of its own, and they are narrow. It deletes only entries it can name,
//! directly inside Deskit's own data folder, and the one program file that
//! is running. Each is checked again at the moment it is deleted, nothing is
//! reached through a symbolic link, and anything else found in the data
//! folder is left where it is and reported.
//!
//! The entries are named by the code that writes them ([`Store`],
//! [`KeepList`], [`SavedFolders`], [`Env::debug_log`], [`analyze::saved_file`],
//! [`analyze::tree_files`]), so this cannot drift from where they really are.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::Result;
use crate::analyze;
use crate::env::{Env, real_path};
use crate::fsutil::{measure, temp_beside};
use crate::held::{Failure, KeepList, RunState, Store, delete_tree};
use crate::install::{Install, Origin};
use crate::purge::SavedFolders;

/// What one of Deskit's own entries is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    /// The holding store: every run's held files and its record.
    Runs,
    KeepList,
    /// The folders saved for `dkit purge`.
    PurgeFolders,
    DebugLog,
    /// The results `dkit analyze` keeps for a few minutes, and the folder
    /// trees it keeps to count again quickly.
    AnalyzeResults,
    /// A file left half-written by a save that was interrupted.
    Unfinished,
    /// The `.DS_Store` the Finder writes into a folder someone opened.
    FinderFile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    pub what: What,
    pub path: PathBuf,
    pub bytes: u64,
    pub is_dir: bool,
}

/// A run that is still holding something.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeldRun {
    pub id: String,
    pub bytes: u64,
    pub count: usize,
}

/// What would be deleted. Nothing has been.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Plan {
    /// Deskit's own folder. Deleted last, and only if it is empty by then.
    pub data_dir: PathBuf,
    /// Deskit's entries that exist, in the order they would be deleted.
    pub items: Vec<Item>,
    /// Everything in `items`, plus the program when it would be deleted.
    pub total_bytes: u64,
    /// Runs on record, whatever became of them.
    pub run_count: usize,
    /// Runs still holding something that `undo` could put back.
    pub held_run_count: usize,
    /// What those runs hold. Deleting it ends undo for good.
    pub held_bytes: u64,
    pub held_count: usize,
    /// Those runs one by one, newest first, so each can be named to `undo`.
    pub held_runs: Vec<HeldRun>,
    /// Things in the data folder that are not Deskit's, or that it will not
    /// delete, and why. They stay.
    pub left_alone: Vec<Failure>,
    pub program: Program,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Program {
    #[serde(flatten)]
    pub install: Install,
    pub bytes: u64,
    /// True when this command deletes the program file itself.
    pub delete: bool,
    /// Why it is left in place, when it is.
    pub left_because: Option<String>,
    /// The command that removes it instead, when one exists.
    pub command: Option<String>,
}

/// What was deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outcome {
    pub removed: Vec<Item>,
    pub removed_bytes: u64,
    /// True when the data folder itself is gone.
    pub data_dir_removed: bool,
    /// True when the program file is gone.
    pub program_removed: bool,
    /// What stayed, and why.
    pub failed: Vec<Failure>,
    pub program: Program,
}

/// Works out what removing Deskit would delete. Nothing is modified.
///
/// `exe` is the running program as the system reports it, which may be a
/// link to `install.path`.
pub fn plan(env: &Env, install: &Install, exe: &Path) -> Result<Plan> {
    let data_dir = env.data_dir();
    let store = Store::for_env(env);
    let mut plan = Plan {
        data_dir: data_dir.clone(),
        items: Vec::new(),
        total_bytes: 0,
        run_count: 0,
        held_run_count: 0,
        held_bytes: 0,
        held_count: 0,
        held_runs: Vec::new(),
        left_alone: Vec::new(),
        program: program(install, exe),
    };

    if data_dir.symlink_metadata().is_ok() {
        match own_folder(&data_dir) {
            Ok(()) => {
                for run in store.history()? {
                    plan.run_count += 1;
                    if run.state == RunState::Held && run.held_count() > 0 {
                        plan.held_run_count += 1;
                        plan.held_bytes += run.held_bytes();
                        plan.held_count += run.held_count();
                        plan.held_runs.push(HeldRun {
                            id: run.id.clone(),
                            bytes: run.held_bytes(),
                            count: run.held_count(),
                        });
                    }
                }
                let owned = owned(env, &store);
                for (what, path) in &owned {
                    match check(&data_dir, path) {
                        Ok(Some(is_dir)) => plan.items.push(Item {
                            what: *what,
                            bytes: measure(path).bytes,
                            path: path.clone(),
                            is_dir,
                        }),
                        Ok(None) => {}
                        Err(reason) => plan.left_alone.push(Failure {
                            path: path.clone(),
                            reason,
                        }),
                    }
                }
                plan.left_alone.extend(strangers(&data_dir, &owned));
            }
            Err(reason) => plan.left_alone.push(Failure {
                path: data_dir,
                reason,
            }),
        }
    }

    plan.total_bytes = plan.items.iter().map(|item| item.bytes).sum::<u64>()
        + if plan.program.delete {
            plan.program.bytes
        } else {
            0
        };
    log::debug!(
        "remove: {} of Deskit's entries found, {} left alone, program {}",
        plan.items.len(),
        plan.left_alone.len(),
        if plan.program.delete {
            "deleted"
        } else {
            "left"
        }
    );
    Ok(plan)
}

/// Deletes what [`plan`] lists. The plan is made again here, so what is
/// deleted is what is there now, checked now.
///
/// The program goes last, and only if everything else went: a copy that
/// could not finish removing its data is still there to try again.
pub fn execute(env: &Env, install: &Install, exe: &Path) -> Result<Outcome> {
    let plan = plan(env, install, exe)?;
    let mut outcome = Outcome {
        removed: Vec::new(),
        removed_bytes: 0,
        data_dir_removed: false,
        program_removed: false,
        failed: plan.left_alone,
        program: plan.program,
    };

    let mut stuck = false;
    for item in plan.items {
        let refused: Vec<Failure> = match check(&plan.data_dir, &item.path) {
            // Everything in the folder that can go goes; each entry that
            // refuses is named with its own reason.
            Ok(Some(true)) => delete_tree(&item.path)
                .into_iter()
                .map(|refused| Failure {
                    path: refused.path,
                    reason: refused.reason.to_string(),
                })
                .collect(),
            Ok(Some(false)) => match fs::remove_file(&item.path) {
                Ok(()) => Vec::new(),
                Err(e) => vec![Failure {
                    path: item.path.clone(),
                    reason: describe(&e),
                }],
            },
            // Gone since the plan was made a moment ago; nothing to do.
            Ok(None) => Vec::new(),
            Err(reason) => vec![Failure {
                path: item.path.clone(),
                reason,
            }],
        };
        log::debug!(
            "remove: {} -> {}",
            item.path.display(),
            if refused.is_empty() {
                "deleted".to_string()
            } else {
                format!("{} entries stayed", refused.len())
            }
        );
        if refused.is_empty() {
            outcome.removed_bytes += item.bytes;
            outcome.removed.push(item);
        } else {
            stuck = true;
            outcome.failed.extend(refused);
        }
    }
    // Refuses a folder with anything in it, so what is not Deskit's stays.
    outcome.data_dir_removed =
        own_folder(&plan.data_dir).is_ok() && fs::remove_dir(&plan.data_dir).is_ok();

    if outcome.program.delete {
        let path = outcome.program.install.path.clone();
        let deleted = if stuck {
            Err("left in place because some of Deskit's files could not be deleted".to_string())
        } else {
            ordinary_program(&path).and_then(|()| fs::remove_file(&path).map_err(|e| describe(&e)))
        };
        log::debug!("remove: program {} -> {deleted:?}", path.display());
        match deleted {
            Ok(()) => {
                outcome.program_removed = true;
                outcome.removed_bytes += outcome.program.bytes;
            }
            Err(reason) => outcome.failed.push(Failure { path, reason }),
        }
    }
    Ok(outcome)
}

/// Deskit's own entries, each named by the code that writes it.
fn owned(env: &Env, store: &Store) -> Vec<(What, PathBuf)> {
    let [tree_1, tree_2] = analyze::tree_files(env);
    let files = [
        (What::KeepList, KeepList::file_for(env)),
        (What::PurgeFolders, SavedFolders::file_for(env)),
        (What::DebugLog, env.debug_log()),
        (What::AnalyzeResults, analyze::saved_file(env)),
        (What::AnalyzeResults, tree_1),
        (What::AnalyzeResults, tree_2),
    ];
    let mut owned = vec![(What::Runs, store.runs_dir())];
    for (what, file) in files {
        let unfinished = temp_beside(&file);
        owned.push((what, file));
        owned.push((What::Unfinished, unfinished));
    }
    // Not Deskit's, but nobody's to keep either, and left there it would
    // hold the folder open after everything else is gone. Only a plain
    // file by that name counts: a folder or a link called that is a
    // stranger like any other.
    let finder = env.data_dir().join(".DS_Store");
    if finder.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
        owned.push((What::FinderFile, finder));
    }
    owned
}

/// The data folder must be a real folder at its own address. If it is a
/// link, what looks like Deskit's files are somewhere else, and stay.
fn own_folder(data_dir: &Path) -> std::result::Result<(), String> {
    let meta = data_dir
        .symlink_metadata()
        .map_err(|_| "is no longer there".to_string())?;
    if meta.file_type().is_symlink() {
        return Err("is a symbolic link, so nothing in it was touched".into());
    }
    if !meta.is_dir() {
        return Err("is not a folder".into());
    }
    match real_path(data_dir) {
        Ok(real) if real == data_dir => Ok(()),
        _ => Err("is reached through a symbolic link, so nothing in it was touched".into()),
    }
}

/// Whether `path` may be deleted: `Some(is_dir)` when it is there, directly
/// inside the data folder and not a link; `None` when it is not there.
fn check(data_dir: &Path, path: &Path) -> std::result::Result<Option<bool>, String> {
    own_folder(data_dir)?;
    if path.parent() != Some(data_dir) {
        return Err("is not directly inside Deskit's folder".into());
    }
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(describe(&e)),
    };
    if meta.file_type().is_symlink() {
        return Err("is a symbolic link".into());
    }
    Ok(Some(meta.is_dir()))
}

/// Whatever else is in the data folder. Deskit did not put it there, so it
/// is reported and left.
fn strangers(data_dir: &Path, owned: &[(What, PathBuf)]) -> Vec<Failure> {
    let Ok(entries) = fs::read_dir(data_dir) else {
        return Vec::new();
    };
    let mut found: Vec<Failure> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| !owned.iter().any(|(_, own)| own == path))
        .map(|path| Failure {
            path,
            reason: "is not one of Deskit's files".into(),
        })
        .collect();
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

fn program(install: &Install, exe: &Path) -> Program {
    let linked = exe
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink());
    let left_because = match install.origin {
        Origin::Standalone if cfg!(windows) => Some(
            "Windows does not let a program delete itself while it runs; delete this file \
             yourself"
                .to_string(),
        ),
        Origin::Standalone if linked => Some(format!(
            "it was started through a link at {}; delete the link and this file yourself",
            exe.display()
        )),
        Origin::Standalone => ordinary_program(&install.path).err(),
        _ => install.managed_by().map(|how| format!("it {how}")),
    };
    Program {
        bytes: install.path.metadata().map_or(0, |meta| meta.len()),
        delete: left_because.is_none(),
        left_because,
        command: install.uninstall_command(),
        install: install.clone(),
    }
}

/// The program is deleted only as an ordinary file with its own name.
fn ordinary_program(path: &Path) -> std::result::Result<(), String> {
    let meta = path
        .symlink_metadata()
        .map_err(|_| "is no longer there".to_string())?;
    if !meta.file_type().is_file() {
        return Err("it is not an ordinary file".into());
    }
    if path.file_name().is_none_or(|name| name != "dkit") {
        return Err("it is not named dkit; delete this file yourself".into());
    }
    Ok(())
}

fn describe(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => "permission denied".into(),
        _ => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::clean;
    use crate::held::{Hold, Recovery, Target};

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

        fn env(&self) -> Env {
            Env::new(&self.path)
        }

        fn file(&self, relative: &str, content: &str) -> PathBuf {
            let path = self.path.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }

        /// A program file of the given origin, as `Install::locate` sees it.
        fn install(&self, relative: &str) -> (Install, PathBuf) {
            let exe = self.file(relative, "program");
            let install = Install::locate(&exe, &self.path, None).unwrap();
            (install, exe)
        }

        /// Cleans one cache file so that a run is holding it.
        fn hold_something(&self) -> PathBuf {
            let cache = self.file("Library/Caches/app/blob", "0123456789");
            let target = Target {
                rule_id: "test".into(),
                path: cache.clone(),
                bytes: 10,
                is_dir: false,
                recovery: Recovery::Download,
            };
            let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
            let env = self.env();
            let outcome =
                clean::execute(&[target], &env, &Store::for_env(&env), Hold::Costly, now).unwrap();
            assert_eq!(outcome.held_count, 1);
            cache
        }
    }

    fn whats(items: &[Item]) -> Vec<What> {
        items.iter().map(|item| item.what).collect()
    }

    #[test]
    fn a_machine_deskit_never_wrote_to_has_only_the_program_to_remove() {
        let home = Home::new();
        let (install, exe) = home.install("bin/dkit");
        let plan = plan(&home.env(), &install, &exe).unwrap();
        assert!(plan.items.is_empty() && plan.left_alone.is_empty());
        assert_eq!((plan.run_count, plan.held_run_count), (0, 0));
        if cfg!(unix) {
            assert!(plan.program.delete);
            assert_eq!(plan.total_bytes, 7);
        }
        // Planning made nothing.
        assert!(!home.env().data_dir().exists());
    }

    #[test]
    fn everything_deskit_keeps_is_listed_then_deleted_with_the_program_last() {
        let home = Home::new();
        let env = home.env();
        let (install, exe) = home.install("bin/dkit");
        let cache = home.hold_something();
        let mut keep = KeepList::load(&env).unwrap();
        keep.add(&home.path.join("code"), &home.path).unwrap();
        keep.save().unwrap();
        fs::write(env.debug_log(), "log").unwrap();
        fs::write(temp_beside(&KeepList::file_for(&env)), "half").unwrap();
        let mut saved = SavedFolders::load(&env).unwrap();
        fs::create_dir_all(home.path.join("code")).unwrap();
        saved
            .add(&home.path.join("code"), &home.path, &env)
            .unwrap();
        saved.save().unwrap();
        let other = home.file("Documents/thesis.txt", "mine");

        let planned = plan(&env, &install, &exe).unwrap();
        assert_eq!(
            whats(&planned.items),
            [
                What::Runs,
                What::KeepList,
                What::Unfinished,
                What::PurgeFolders,
                What::DebugLog
            ]
        );
        assert_eq!(
            (
                planned.run_count,
                planned.held_run_count,
                planned.held_count
            ),
            (1, 1, 1)
        );
        assert_eq!(planned.held_bytes, 10);
        assert!(planned.left_alone.is_empty());
        for item in &planned.items {
            assert_eq!(item.path.parent(), Some(planned.data_dir.as_path()));
        }
        // A plan is only a plan.
        assert!(env.data_dir().join("runs").is_dir() && exe.exists());

        let done = execute(&env, &install, &exe).unwrap();
        assert_eq!(whats(&done.removed), whats(&planned.items));
        assert!(done.failed.is_empty(), "{:?}", done.failed);
        assert!(done.data_dir_removed && !env.data_dir().exists());
        if cfg!(unix) {
            assert!(done.program_removed && !exe.exists());
            assert_eq!(done.removed_bytes, planned.total_bytes);
        } else {
            assert!(!done.program_removed && exe.exists());
        }
        // The held file went with holding; what was never Deskit's stayed.
        assert!(!cache.exists());
        assert_eq!(fs::read_to_string(other).unwrap(), "mine");
        assert!(home.path.join("Library/Caches/app").is_dir());

        // A second time there is nothing left to do.
        let again = plan(&env, &install, &exe).unwrap();
        assert!(again.items.is_empty());
    }

    #[test]
    fn the_saved_analyze_results_are_listed_and_deleted() {
        let home = Home::new();
        let env = home.env();
        let (install, exe) = home.install("bin/dkit");
        home.file("work/a.bin", "0123456789");
        let options = analyze::Options::default();
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        analyze::scan_or_saved(&env, &home.path.join("work"), &options, false, now).unwrap();
        let saved = analyze::saved_file(&env);
        assert!(saved.is_file());
        fs::write(temp_beside(&saved), "half").unwrap();

        let planned = plan(&env, &install, &exe).unwrap();
        assert_eq!(
            whats(&planned.items),
            [What::AnalyzeResults, What::Unfinished]
        );
        assert!(planned.left_alone.is_empty(), "{:?}", planned.left_alone);
        let done = execute(&env, &install, &exe).unwrap();
        assert_eq!(whats(&done.removed), whats(&planned.items));
        assert!(done.data_dir_removed && !saved.exists());
    }

    #[test]
    fn the_saved_folder_trees_are_listed_and_deleted() {
        let home = Home::new();
        let env = home.env();
        let (install, exe) = home.install("bin/dkit");
        let [tree_1, tree_2] = analyze::tree_files(&env);
        fs::create_dir_all(env.data_dir()).unwrap();
        fs::write(&tree_1, "a tree").unwrap();
        fs::write(&tree_2, "another").unwrap();
        fs::write(temp_beside(&tree_2), "half").unwrap();

        let planned = plan(&env, &install, &exe).unwrap();
        assert_eq!(
            whats(&planned.items),
            [What::AnalyzeResults, What::AnalyzeResults, What::Unfinished]
        );
        assert_eq!(planned.items[0].path, tree_1);
        assert!(planned.left_alone.is_empty(), "{:?}", planned.left_alone);
        let done = execute(&env, &install, &exe).unwrap();
        assert_eq!(whats(&done.removed), whats(&planned.items));
        assert!(done.data_dir_removed && !tree_1.exists() && !tree_2.exists());
    }

    #[test]
    fn what_deskit_did_not_put_in_its_folder_stays_and_keeps_the_folder() {
        let home = Home::new();
        let env = home.env();
        let (install, exe) = home.install("bin/dkit");
        home.hold_something();
        let data = env.data_dir();
        fs::write(data.join("notes.txt"), "mine").unwrap();
        fs::create_dir_all(data.join("runs-backup/20260101-000000")).unwrap();
        fs::write(data.join("keep.txt.bak"), "mine").unwrap();

        let planned = plan(&env, &install, &exe).unwrap();
        assert_eq!(whats(&planned.items), [What::Runs]);
        let left: Vec<_> = planned
            .left_alone
            .iter()
            .map(|left| {
                left.path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(left, ["keep.txt.bak", "notes.txt", "runs-backup"]);

        let done = execute(&env, &install, &exe).unwrap();
        assert_eq!(whats(&done.removed), [What::Runs]);
        assert_eq!(done.failed.len(), 3);
        assert!(!done.data_dir_removed);
        assert!(!data.join("runs").exists());
        for kept in ["notes.txt", "runs-backup/20260101-000000", "keep.txt.bak"] {
            assert!(data.join(kept).exists(), "{kept}");
        }
        // Strangers are not Deskit's failure to delete its own files, so
        // the program still goes.
        assert_eq!(done.program_removed, cfg!(unix));
    }

    #[test]
    fn the_finders_file_goes_with_the_folder_but_only_a_plain_file() {
        let home = Home::new();
        let env = home.env();
        let (install, exe) = home.install("bin/dkit");
        home.hold_something();
        let data = env.data_dir();
        fs::write(data.join(".DS_Store"), "finder").unwrap();

        let planned = plan(&env, &install, &exe).unwrap();
        assert_eq!(whats(&planned.items), [What::Runs, What::FinderFile]);
        assert!(planned.left_alone.is_empty());
        let done = execute(&env, &install, &exe).unwrap();
        assert!(done.data_dir_removed && !data.exists());

        // A folder by that name is somebody's, whatever it is called.
        home.hold_something();
        fs::create_dir_all(data.join(".DS_Store/inside")).unwrap();
        let planned = plan(&env, &install, &exe).unwrap();
        assert_eq!(whats(&planned.items), [What::Runs]);
        assert_eq!(planned.left_alone.len(), 1);
        let done = execute(&env, &install, &exe).unwrap();
        assert!(!done.data_dir_removed && data.join(".DS_Store/inside").exists());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed_or_deleted() {
        use std::os::unix::fs::symlink;

        // The keep list is a link to a file elsewhere, and `runs` a link to
        // a folder elsewhere.
        let home = Home::new();
        let env = home.env();
        let (install, exe) = home.install("bin/dkit");
        let data = env.data_dir();
        fs::create_dir_all(&data).unwrap();
        let precious = home.file("Documents/list.txt", "mine");
        let photos = home.file("Pictures/a.jpg", "photo");
        symlink(&precious, KeepList::file_for(&env)).unwrap();
        symlink(photos.parent().unwrap(), data.join("runs")).unwrap();

        let planned = plan(&env, &install, &exe).unwrap();
        assert!(planned.items.is_empty());
        let reasons: Vec<&str> = planned
            .left_alone
            .iter()
            .map(|left| left.reason.as_str())
            .collect();
        assert_eq!(reasons, ["is a symbolic link", "is a symbolic link"]);
        let done = execute(&env, &install, &exe).unwrap();
        assert!(done.removed.is_empty() && !done.data_dir_removed);
        assert!(precious.exists() && photos.exists());
        assert!(data.join("runs").symlink_metadata().is_ok());

        // The whole data folder is a link to a folder elsewhere that holds
        // entries with Deskit's names.
        let home = Home::new();
        let env = home.env();
        let (install, exe) = home.install("bin/dkit");
        let elsewhere = home.file("Documents/elsewhere/keep.txt", "mine");
        home.file("Documents/elsewhere/runs/x/items/0", "mine");
        let data = env.data_dir();
        fs::create_dir_all(data.parent().unwrap()).unwrap();
        symlink(elsewhere.parent().unwrap(), &data).unwrap();

        let planned = plan(&env, &install, &exe).unwrap();
        assert!(planned.items.is_empty());
        assert_eq!(planned.left_alone.len(), 1);
        assert!(planned.left_alone[0].reason.contains("symbolic link"));
        let done = execute(&env, &install, &exe).unwrap();
        assert!(done.removed.is_empty() && !done.data_dir_removed);
        assert!(elsewhere.exists());
        assert!(
            home.path
                .join("Documents/elsewhere/runs/x/items/0")
                .exists()
        );
        assert!(data.symlink_metadata().is_ok());

        // The program was started through a link: neither it nor the link
        // is deleted.
        let home = Home::new();
        let (install, real) = home.install("tools/dkit");
        let link = home.path.join("bin-link");
        symlink(&real, &link).unwrap();
        let done = execute(&home.env(), &install, &link).unwrap();
        assert!(!done.program_removed && !done.program.delete);
        assert!(
            done.program
                .left_because
                .as_deref()
                .unwrap()
                .contains("through a link")
        );
        assert!(real.exists() && link.symlink_metadata().is_ok());
    }

    #[test]
    fn a_copy_something_else_manages_keeps_its_program() {
        let home = Home::new();
        let env = home.env();
        home.hold_something();
        for (place, command) in [
            (
                "brew/Cellar/deskit/0.1.0/bin/dkit",
                Some("brew uninstall deskitdev/tap/deskit"),
            ),
            (".cargo/bin/dkit", Some("cargo uninstall deskit")),
        ] {
            let (install, exe) = home.install(place);
            let planned = plan(&env, &install, &exe).unwrap();
            assert!(!planned.program.delete, "{place}");
            assert_eq!(planned.program.command.as_deref(), command);
            assert!(planned.program.left_because.is_some());
            // The program's size is not counted as something to delete.
            let items: u64 = planned.items.iter().map(|item| item.bytes).sum();
            assert_eq!(planned.total_bytes, items);
        }
        let (install, exe) = home.install(".cargo/bin/dkit");
        let done = execute(&env, &install, &exe).unwrap();
        assert_eq!(whats(&done.removed), [What::Runs]);
        assert!(done.data_dir_removed && !done.program_removed && exe.exists());

        // A program under another name is not deleted either.
        let (install, exe) = home.install("bin/dkit-old");
        let planned = plan(&env, &install, &exe).unwrap();
        assert!(!planned.program.delete);
    }

    #[cfg(windows)]
    #[test]
    fn junctions_are_never_followed_or_deleted() {
        // `runs` is a junction to a folder elsewhere.
        let home = Home::new();
        let env = home.env();
        let (install, exe) = home.install("bin/dkit.exe");
        let data = env.data_dir();
        fs::create_dir_all(&data).unwrap();
        let photos = home.file("Pictures/a.jpg", "photo");
        crate::env::link_folder(photos.parent().unwrap(), data.join("runs")).unwrap();

        let planned = plan(&env, &install, &exe).unwrap();
        assert!(planned.items.is_empty());
        assert_eq!(planned.left_alone.len(), 1);
        assert_eq!(planned.left_alone[0].reason, "is a symbolic link");
        let done = execute(&env, &install, &exe).unwrap();
        assert!(done.removed.is_empty() && !done.data_dir_removed);
        assert!(photos.exists() && data.join("runs").symlink_metadata().is_ok());

        // The whole data folder is one.
        let home = Home::new();
        let env = home.env();
        let (install, exe) = home.install("bin/dkit.exe");
        let held = home.file("Documents/elsewhere/runs/x/items/0", "mine");
        let data = env.data_dir();
        fs::create_dir_all(data.parent().unwrap()).unwrap();
        crate::env::link_folder(home.path.join("Documents/elsewhere"), &data).unwrap();

        let planned = plan(&env, &install, &exe).unwrap();
        assert!(planned.items.is_empty());
        assert!(planned.left_alone[0].reason.contains("symbolic link"));
        let done = execute(&env, &install, &exe).unwrap();
        assert!(done.removed.is_empty() && !done.data_dir_removed);
        assert!(held.exists() && data.symlink_metadata().is_ok());
    }
}
