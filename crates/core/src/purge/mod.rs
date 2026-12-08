//! Project cleanup: build and dependency folders inside the user's projects.
//!
//! These live next to source code, often under Documents or Desktop, which
//! [`clean`](crate::clean) may never touch. So purge has limits of its own,
//! built the other way round: instead of trusting a location, it only ever
//! takes a folder with a known name that still has the files proving what it
//! is, such as `node_modules` beside a `package.json`.
//!
//! A folder a cloud service keeps in sync is left out altogether, whatever
//! is in it: see [`cloud`](crate::cloud).
//!
//! [`plan`] only reads. [`execute`] checks every folder again at the moment
//! it is moved, then hands it to the same holding store a clean uses, so
//! undo, history and release work the same way.

mod kinds;
mod location;
mod saved;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, SystemTime};

use serde::Serialize;

pub use self::kinds::{KINDS, Kind};
use self::location::SYSTEM_TOP;
pub(crate) use self::location::location;
pub use self::saved::{SavedFolders, Unusable};
use crate::cloud::{self, Cloud};
use crate::env::{Env, below, real_path};
use crate::fsutil::{Measured, measure_many_counted};
use crate::held::{Hold, Outcome, Recovery, Store, Target, execute_checked, unmoved};
use crate::{Error, Result};

/// Touched by the file manager when a folder is merely looked at.
const NOT_ACTIVITY: &[&str] = &[".DS_Store", "Thumbs.db", "desktop.ini"];

/// Files git rewrites when the project is worked on.
const GIT_ACTIVITY: &[&str] = &[".git/index", ".git/HEAD", ".git/logs/HEAD"];

#[derive(Debug, Clone)]
pub struct Options {
    /// Only folders of projects with no activity for this many days are
    /// selected. 0 selects everything found.
    pub min_idle_days: u32,
    /// How many folder levels below each starting folder to look.
    pub max_depth: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            min_idle_days: 30,
            max_depth: 8,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    /// The folders that were searched.
    pub roots: Vec<PathBuf>,
    pub min_idle_days: u32,
    /// Space freed by the selected folders.
    pub total_bytes: u64,
    /// Number of selected folders.
    pub item_count: u64,
    /// Largest first, including folders of active projects, which are listed
    /// but not selected.
    pub found: Vec<Found>,
    /// Recognised folders that were left alone, and why.
    pub skipped: Vec<Skipped>,
    /// Folders that could not be opened, so anything in them is missing.
    pub unreadable: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Found {
    /// A [`Kind::id`].
    pub kind: &'static str,
    pub name: &'static str,
    pub path: PathBuf,
    /// The folder the build folder belongs to.
    pub project: PathBuf,
    pub recovery: Recovery,
    pub bytes: u64,
    pub file_count: u64,
    /// Whole days since anything in the project last changed. `None` when
    /// that could not be worked out.
    pub idle_days: Option<u64>,
    /// False when the project was active too recently.
    pub selected: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Skipped {
    pub path: PathBuf,
    pub reason: String,
    /// The service, when the reason is that it keeps the folder in sync.
    /// Such a folder was not looked in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub synced_by: Option<String>,
}

impl Found {
    pub fn target(&self) -> Target {
        Target {
            rule_id: self.kind.to_string(),
            path: self.path.clone(),
            bytes: self.bytes,
            is_dir: true,
            recovery: self.recovery,
        }
    }
}

impl Plan {
    /// The selected folders, ready to hand to [`execute`].
    pub fn selected_targets(&self) -> Vec<Target> {
        self.found
            .iter()
            .filter(|found| found.selected)
            .map(Found::target)
            .collect()
    }

    /// Bytes of the selected folders that `hold` would free at once, and
    /// bytes it would keep for undo.
    pub fn split(&self, hold: Hold) -> (u64, u64) {
        let (mut freed, mut held) = (0, 0);
        for found in self.found.iter().filter(|found| found.selected) {
            if hold.holds(found.recovery) {
                held += found.bytes;
            } else {
                freed += found.bytes;
            }
        }
        (freed, held)
    }
}

/// Finds build folders under `roots`. Nothing is modified.
///
/// `now` is passed in so the idle limit can be tested.
pub fn plan(roots: &[PathBuf], env: &Env, options: &Options, now: SystemTime) -> Result<Plan> {
    plan_with_progress(roots, env, options, now, &mut |_| {})
}

/// Like [`plan`], calling `on_dir` with each folder as it is searched so a UI
/// can say where the scan is. It is not called while what was found is
/// measured; [`plan_with_steps`] says that too.
pub fn plan_with_progress(
    roots: &[PathBuf],
    env: &Env,
    options: &Options,
    now: SystemTime,
    on_dir: &mut dyn FnMut(&Path),
) -> Result<Plan> {
    plan_with_steps(roots, env, options, now, &mut |step| {
        if let Step::Searching(dir) = step {
            on_dir(dir);
        }
    })
}

/// Where a purge's plan is, for a UI to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step<'a> {
    /// A folder is being searched for build folders.
    Searching(&'a Path),
    /// The search is over, and the build folders it found are being
    /// measured together. Said when measuring starts and then about every
    /// tenth of a second until it ends.
    Measuring {
        /// How many build folders are measured.
        folders: usize,
        /// Files read in them so far.
        files: u64,
    },
}

/// How often [`Step::Measuring`] is said while folders are measured.
const MEASURING_TICK: Duration = Duration::from_millis(100);

/// Like [`plan`], calling `on_step` as the search goes from folder to folder
/// and then while what it found is measured, so a UI can always say what is
/// happening.
pub fn plan_with_steps(
    roots: &[PathBuf],
    env: &Env,
    options: &Options,
    now: SystemTime,
    on_step: &mut dyn FnMut(Step<'_>),
) -> Result<Plan> {
    let mut real_roots = Vec::new();
    for path in roots {
        let real = root(env, path)?;
        if !real_roots.contains(&real) {
            real_roots.push(real);
        }
    }

    let mut plan = Plan {
        roots: real_roots.clone(),
        min_idle_days: options.min_idle_days,
        total_bytes: 0,
        item_count: 0,
        found: Vec::new(),
        skipped: Vec::new(),
        unreadable: Vec::new(),
    };
    log::debug!(
        "purge: looking in {:?}, {} levels deep, for projects idle {} days",
        real_roots,
        options.max_depth,
        options.min_idle_days
    );
    // One starting folder may sit inside another.
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let cloud = Cloud::detect(env);
    // Build folders that passed every check a measurement plays no part in,
    // in the order the search met them.
    let mut accepted: Vec<Accepted> = Vec::new();

    for root in &real_roots {
        let mut pending = vec![(root.clone(), 0usize)];
        while let Some((dir, depth)) = pending.pop() {
            on_step(Step::Searching(&dir));
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        plan.unreadable.push(dir);
                    }
                    continue;
                }
            };
            for entry in entries.flatten() {
                // `file_type` does not follow links, so a linked folder is
                // neither taken nor entered.
                if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    continue;
                }
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let path = entry.path();

                // Before anything else: a synced folder is not entered, and
                // nothing in it is examined or measured, since either can
                // make its service fetch files that are not on this disk.
                if let Some(synced) = cloud.covering(&path) {
                    log::debug!("purge: {} is {}; left", path.display(), synced.reason());
                    if seen.insert(path.clone()) {
                        plan.skipped.push(Skipped {
                            path,
                            reason: format!("{}, so it was not looked in", synced.reason()),
                            synced_by: Some(synced.service),
                        });
                    }
                    continue;
                }
                if let Some(kind) = Kind::named(&name) {
                    // Never entered, whether or not it qualifies: what is
                    // inside a build folder belongs to that folder.
                    if !kind.matches(&path) {
                        log::debug!(
                            "purge: {} is named like {} but has no proof a tool made it; left",
                            path.display(),
                            kind.id
                        );
                    } else if seen.insert(path.clone())
                        && let Some(found) = accept(&mut plan, kind, path, env)
                    {
                        accepted.push(found);
                    }
                    continue;
                }
                let system = dir == env.home() && SYSTEM_TOP.contains(&name.as_ref());
                if name.starts_with('.') || system || depth >= options.max_depth {
                    continue;
                }
                pending.push((path, depth + 1));
            }
        }
    }

    // Measured together, on one set of threads, only once the search is
    // over: one walk per folder would start its threads again for each.
    let paths: Vec<PathBuf> = accepted.iter().map(|found| found.path.clone()).collect();
    let measured = measure_found(&paths, on_step);
    for (found, measured) in accepted.into_iter().zip(measured) {
        decide(&mut plan, found, &measured, options, now);
    }

    plan.found
        .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    plan.skipped.sort_by(|a, b| a.path.cmp(&b.path));
    plan.unreadable.sort();
    for found in plan.found.iter().filter(|found| found.selected) {
        plan.total_bytes += found.bytes;
        plan.item_count += 1;
    }
    Ok(plan)
}

/// The kind of build folder `path` is, if a purge could take it: it has a
/// kind's name, sits where a project's build folder may be, is not in a
/// folder a cloud service keeps in sync, and still has that kind's proof.
/// The same checks, by the same code, that [`plan`] and [`execute`] make.
///
/// It leaves out what only a plan can know: whether the project has been
/// idle long enough, and the keep list. `path` must have its links resolved.
pub(crate) fn covering(env: &Env, cloud: &Cloud, path: &Path) -> Option<&'static Kind> {
    let kind = Kind::named(&path.file_name()?.to_string_lossy())?;
    location(env, path).ok()?;
    if cloud.covering(path).is_some() {
        return None;
    }
    kind.matches(path).then_some(kind)
}

/// Where `path` really is, when it is a folder purge may search: one that
/// exists, inside the home folder, and not kept in sync by a cloud service.
/// Every starting folder passes through here, whether it was typed or saved
/// earlier.
pub(crate) fn root(env: &Env, path: &Path) -> Result<PathBuf> {
    let real = real_path(path).map_err(|_| Error::NotFound(path.to_path_buf()))?;
    if !real.is_dir() {
        return Err(Error::NotADirectory(path.to_path_buf()));
    }
    if !real.starts_with(env.home()) {
        return Err(Error::OutsideHome(path.to_path_buf()));
    }
    if let Some(synced) = Cloud::detect(env).covering(&real) {
        return Err(Error::CloudSynced {
            path: path.to_path_buf(),
            reason: synced.reason(),
        });
    }
    Ok(real)
}

/// A recognised build folder that may be listed, still to be measured.
struct Accepted {
    kind: &'static Kind,
    path: PathBuf,
    project: PathBuf,
}

/// Skips a recognised folder that may not be listed, before anything in it
/// is read: one where a build folder may not be, or on the keep list.
/// Otherwise hands it on to be measured.
fn accept(plan: &mut Plan, kind: &'static Kind, path: PathBuf, env: &Env) -> Option<Accepted> {
    let refused = location(env, &path).err().or_else(|| env.kept(&path));
    if let Some(reason) = refused {
        log::debug!("purge: {} skipped: {reason}", path.display());
        plan.skipped.push(Skipped {
            path,
            reason: reason.to_string(),
            synced_by: None,
        });
        return None;
    }
    let project = path.parent()?.to_path_buf();
    Some(Accepted {
        kind,
        path,
        project,
    })
}

#[cfg(test)]
thread_local! {
    /// Every folder handed over to be measured on this thread, so a test
    /// can show that a refused one never is.
    static MEASURED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Measures `paths` in one walk, saying [`Step::Measuring`] on the calling
/// thread while the walk runs on others: `on_step` belongs to the caller and
/// is not sent to another thread.
fn measure_found(paths: &[PathBuf], on_step: &mut dyn FnMut(Step<'_>)) -> Vec<Measured> {
    #[cfg(test)]
    MEASURED.with_borrow_mut(|measured| measured.extend_from_slice(paths));
    if paths.is_empty() {
        return Vec::new();
    }
    log::debug!("purge: measuring {} folders together", paths.len());
    let files = AtomicU64::new(0);
    let read = &files;
    // Said before the walk starts, so the first step is always "none read
    // yet", however quickly the walk gets going.
    on_step(Step::Measuring {
        folders: paths.len(),
        files: 0,
    });
    std::thread::scope(|scope| {
        let (done, finished) = mpsc::channel();
        // `done` moves in, so a walk that panics drops it and the loop below
        // hears so at once.
        let walk = scope.spawn(move || {
            // The caller may have stopped waiting only by panicking itself.
            let _ = done.send(measure_many_counted(paths, read));
        });
        loop {
            match finished.recv_timeout(MEASURING_TICK) {
                Ok(measured) => return measured,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            on_step(Step::Measuring {
                folders: paths.len(),
                files: files.load(Ordering::Relaxed),
            });
        }
        // Nothing was sent, so the walk panicked: that panic is the answer.
        match walk.join() {
            Ok(()) => unreachable!("a walk that ended sends what it measured"),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// Adds a measured build folder to the plan, selected when its project has
/// been idle long enough.
fn decide(
    plan: &mut Plan,
    found: Accepted,
    measured: &Measured,
    options: &Options,
    now: SystemTime,
) {
    let Accepted {
        kind,
        path,
        project,
    } = found;
    let idle_days = last_active(&project, measured.newest)
        // A build that is running writes files newer than `now`, which was
        // read before the scan. That is activity, not an unknown.
        .map(|active| now.duration_since(active).unwrap_or_default())
        .map(|idle| idle.as_secs() / 86_400);
    let selected = options.min_idle_days == 0
        || idle_days.is_some_and(|days| days >= u64::from(options.min_idle_days));
    log::debug!(
        "purge: {} is {}, project idle {} days, {}",
        path.display(),
        kind.id,
        idle_days.map_or("an unknown number of".to_string(), |days| days.to_string()),
        if selected {
            "selected"
        } else {
            "listed only: active too recently"
        }
    );
    plan.found.push(Found {
        kind: kind.id,
        name: kind.name,
        path,
        project,
        recovery: kind.recovery,
        bytes: measured.bytes,
        file_count: measured.file_count,
        idle_days,
        selected,
    });
}

/// When `project` was last worked on, as far as can be told cheaply: the
/// newest of its top-level entries, git's bookkeeping, and the last build or
/// install (`built`, the newest file in the build folder itself).
fn last_active(project: &Path, built: Option<SystemTime>) -> Option<SystemTime> {
    let modified = |path: &Path| {
        path.symlink_metadata()
            .and_then(|meta| meta.modified())
            .ok()
    };
    let mut newest = built;
    if let Ok(entries) = fs::read_dir(project) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if Kind::named(&name).is_some() || NOT_ACTIVITY.contains(&name.as_ref()) {
                continue;
            }
            newest = newest.max(modified(&entry.path()));
        }
    }
    for file in GIT_ACTIVITY {
        newest = newest.max(modified(&below(project, file)));
    }
    newest
}

/// Moves `targets` into a new run in `store`, holding or freeing each as
/// `hold` says. Every folder is checked again first: it must still be where
/// a build folder can be, not be in a folder a cloud service keeps in sync,
/// still be what its name says, and not be on the keep list.
pub fn execute(
    targets: &[Target],
    env: &Env,
    store: &Store,
    hold: Hold,
    now: SystemTime,
) -> Result<Outcome> {
    execute_checked(targets, store, hold, now, &|path| {
        unmoved(path)?;
        location(env, path)?;
        // Asked again here, not carried over from the plan: the targets may
        // come from anywhere, and syncing can be switched on in between.
        if let Some(synced) = cloud::synced(env, path) {
            return Err(format!("inside a folder {}", synced.reason()));
        }
        let kind = path
            .file_name()
            .and_then(|name| Kind::named(&name.to_string_lossy()))
            .ok_or("not a known build folder")?;
        if !kind.matches(path) {
            return Err("no longer looks like a build folder".into());
        }
        env.kept(path).map_or(Ok(()), |reason| Err(reason.into()))
    })
}

#[cfg(test)]
#[path = "measure_tests.rs"]
mod measure_tests;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::held::{RunState, restore};

    const DAY: Duration = Duration::from_secs(86_400);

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

        fn file(&self, relative: &str, len: usize) -> PathBuf {
            let path = self.path.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, vec![1u8; len]).unwrap();
            path
        }

        /// A Node project with installed packages.
        fn node_project(&self, relative: &str, len: usize) -> PathBuf {
            self.file(&format!("{relative}/package.json"), 2);
            self.file(&format!("{relative}/node_modules/pkg/index.js"), len);
            self.path.join(relative).join("node_modules")
        }

        fn env(&self) -> Env {
            Env::new(&self.path)
        }

        fn store(&self) -> Store {
            Store::for_env(&self.env())
        }

        fn plan(&self, options: &Options, now: SystemTime) -> Plan {
            plan(std::slice::from_ref(&self.path), &self.env(), options, now).unwrap()
        }

        /// Everything found, selected or not.
        fn everything(&self) -> Plan {
            let options = Options {
                min_idle_days: 0,
                ..Options::default()
            };
            self.plan(&options, SystemTime::now())
        }
    }

    fn paths(home: &Home, plan: &Plan) -> Vec<String> {
        let mut paths: Vec<String> = plan.found.iter().map(|f| relative(home, &f.path)).collect();
        paths.sort();
        paths
    }

    fn relative(home: &Home, path: &Path) -> String {
        path.strip_prefix(&home.path)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/")
    }

    #[test]
    fn finds_each_kind_only_with_its_evidence() {
        let home = Home::new();
        home.node_project("code/web", 5_000);
        home.file("code/tool/Cargo.toml", 2);
        home.file("code/tool/target/CACHEDIR.TAG", 2);
        home.file("code/tool/target/debug/tool", 9_000);
        home.file("code/api/.venv/pyvenv.cfg", 2);
        home.file("code/api/.pytest_cache/CACHEDIR.TAG", 2);
        home.file("code/api/.ruff_cache/CACHEDIR.TAG", 2);
        home.file("code/shop/composer.json", 2);
        home.file("code/shop/vendor/autoload.php", 2);
        home.file("code/shop/vendor/composer/installed.json", 2);
        home.file("code/web/.next/build-manifest.json", 2);
        home.file("code/web/.turbo/cache/x", 2);
        // Near misses: the right name without the evidence.
        home.file("notes/node_modules/readme.txt", 2);
        home.file("docs/target/report.pdf", 2);
        home.file("code/other/Cargo.toml", 2);
        home.file("code/other/target/notes.txt", 2);
        home.file("go/app/vendor/modules.txt", 2);
        home.file("go/app/composer.json", 2);
        home.file("misc/.venv/readme", 2);
        home.file("misc/.next/x", 2);
        let before = listing(&home);

        let plan = home.everything();

        assert_eq!(
            paths(&home, &plan),
            [
                "code/api/.pytest_cache",
                "code/api/.ruff_cache",
                "code/api/.venv",
                "code/shop/vendor",
                "code/tool/target",
                "code/web/.next",
                "code/web/.turbo",
                "code/web/node_modules",
            ]
        );
        assert!(plan.skipped.is_empty() && plan.unreadable.is_empty());
        let target = &plan.found[0];
        assert_eq!(
            (target.kind, target.name),
            ("rust-target", "Rust build output")
        );
        assert_eq!(target.project, home.path.join("code/tool"));
        assert_eq!((target.file_count, target.recovery), (2, Recovery::Slow));
        assert_eq!(plan.item_count, 8);
        assert_eq!(
            plan.total_bytes,
            plan.found.iter().map(|f| f.bytes).sum::<u64>()
        );
        assert_eq!(listing(&home), before);
    }

    fn listing(home: &Home) -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                out.push(path.clone());
                if path.symlink_metadata().unwrap().is_dir() {
                    walk(&path, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&home.path, &mut out);
        out.sort();
        out
    }

    #[test]
    fn never_looks_inside_build_hidden_or_system_folders() {
        let home = Home::new();
        home.node_project("code/web", 100);
        // A dependency with dependencies of its own, and a project vendored
        // inside a build folder.
        home.file("code/web/node_modules/pkg/package.json", 2);
        home.file("code/web/node_modules/pkg/node_modules/dep/x.js", 2);
        home.node_project("code/tool/target/package", 2);
        home.node_project(".config/app", 2);
        home.node_project("Library/Application Support/Editor/extensions/x", 2);
        home.node_project("AppData/Roaming/Editor/x", 2);
        // A build folder directly in home has no project folder around it.
        home.file("package.json", 2);
        home.file("node_modules/pkg/x.js", 2);

        let plan = home.everything();

        assert_eq!(paths(&home, &plan), ["code/web/node_modules"]);
        let skipped: Vec<(String, &str)> = plan
            .skipped
            .iter()
            .map(|s| (relative(&home, &s.path), s.reason.as_str()))
            .collect();
        assert_eq!(
            skipped,
            [(
                "node_modules".to_string(),
                "too close to the top of your home folder"
            )]
        );
    }

    #[test]
    fn only_idle_projects_are_selected() {
        let home = Home::new();
        let now = SystemTime::now();
        let age = |path: &Path, days: u32| {
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(now - DAY * days)
                .unwrap();
        };
        // Old all the way through.
        let old = home.node_project("code/old", 40_000);
        age(&old.join("pkg/index.js"), 90);
        age(&home.path.join("code/old/package.json"), 100);
        // Installed long ago, but a source file changed last week.
        let edited = home.node_project("code/edited", 30_000);
        age(&edited.join("pkg/index.js"), 90);
        age(&home.path.join("code/edited/package.json"), 90);
        age(&home.file("code/edited/main.js", 2), 7);
        // Source untouched for months, but built yesterday.
        let built = home.node_project("code/built", 20_000);
        age(&built.join("pkg/index.js"), 1);
        age(&home.path.join("code/built/package.json"), 90);
        // Old, with a commit two days ago.
        let committed = home.node_project("code/committed", 10_000);
        age(&committed.join("pkg/index.js"), 90);
        age(&home.path.join("code/committed/package.json"), 90);
        age(&home.file("code/committed/.git/index", 2), 2);
        // Folder timestamps are "now" for all of these, which must not count
        // against the old project: age its folders too.
        for dir in [
            "code/old",
            "code/old/node_modules",
            "code/old/node_modules/pkg",
        ] {
            crate::env::set_modified(&home.path.join(dir), now - DAY * 90);
        }

        // Git's own folder was just created; only its files show the commit.
        crate::env::set_modified(&home.path.join("code/committed/.git"), now - DAY * 90);

        let plan = home.plan(&Options::default(), SystemTime::now());

        let state: Vec<(String, Option<u64>, bool)> = plan
            .found
            .iter()
            .map(|f| (relative(&home, &f.project), f.idle_days, f.selected))
            .collect();
        assert_eq!(
            state,
            [
                ("code/old".to_string(), Some(90), true),
                ("code/edited".to_string(), Some(7), false),
                ("code/built".to_string(), Some(1), false),
                ("code/committed".to_string(), Some(2), false),
            ]
        );
        assert_eq!(
            (plan.item_count, plan.total_bytes),
            (1, plan.found[0].bytes)
        );
        assert_eq!(plan.selected_targets().len(), 1);
        assert_eq!(plan.split(Hold::Costly), (0, plan.found[0].bytes));

        // With no idle limit everything is selected.
        assert_eq!(home.everything().item_count, 4);

        // Files changed after the scan began count as activity today.
        let earlier = now - DAY;
        let plan = home.plan(&Options::default(), earlier);
        assert!(plan.found.iter().any(|f| f.idle_days == Some(0)));
        assert!(plan.found.iter().all(|f| f.idle_days.is_some()));
    }

    #[test]
    fn the_keep_list_and_depth_limit_are_respected() {
        let home = Home::new();
        home.node_project("code/kept", 100);
        home.node_project("code/a/b/c/deep", 100);
        let env = home.env().with_keep([home.path.join("code/kept")]);
        let options = Options {
            min_idle_days: 0,
            max_depth: 4,
        };

        let plan = plan(
            std::slice::from_ref(&home.path),
            &env,
            &options,
            SystemTime::now(),
        )
        .unwrap();

        assert!(plan.found.is_empty());
        assert_eq!(plan.skipped.len(), 1);
        assert_eq!(plan.skipped[0].reason, "on your keep list");
        let deeper = Options {
            max_depth: 5,
            ..options
        };
        let plan = super::plan(
            std::slice::from_ref(&home.path),
            &env,
            &deeper,
            SystemTime::now(),
        )
        .unwrap();
        assert_eq!(paths(&home, &plan), ["code/a/b/c/deep/node_modules"]);
    }

    #[test]
    fn starting_folders_must_exist_inside_home() {
        let home = Home::new();
        let elsewhere = Home::new();
        home.file("code/file.txt", 2);
        home.node_project("code/web", 100);
        let run =
            |root: PathBuf| plan(&[root], &home.env(), &Options::default(), SystemTime::now());
        assert!(matches!(
            run(home.path.join("missing")),
            Err(Error::NotFound(_))
        ));
        assert!(matches!(
            run(home.path.join("code/file.txt")),
            Err(Error::NotADirectory(_))
        ));
        assert!(matches!(
            run(elsewhere.path.clone()),
            Err(Error::OutsideHome(_))
        ));

        // Overlapping starting folders find each folder once.
        let roots = [home.path.join("code"), home.path.clone()];
        let options = Options {
            min_idle_days: 0,
            ..Options::default()
        };
        let plan = plan(&roots, &home.env(), &options, SystemTime::now()).unwrap();
        assert_eq!(plan.found.len(), 1);
    }

    /// Marks `folder` (Desktop or Documents) as held by iCloud Drive, the
    /// way the system does.
    fn icloud_holds(home: &Home, folder: &str) {
        let marker = format!("Library/Mobile Documents/com~apple~CloudDocs/{folder}");
        fs::create_dir_all(below(&home.path, &marker)).unwrap();
    }

    #[test]
    fn synced_folders_are_not_entered_and_nothing_in_them_is_found() {
        let home = Home::new();
        home.node_project("code/web", 100);
        home.node_project("Dropbox/site", 100);
        home.node_project("OneDrive - Contoso/Documents/app", 100);
        home.node_project("Documents/work/api", 100);
        home.node_project("Desktop/tool", 100);
        home.node_project(
            "Library/CloudStorage/GoogleDrive-sam@example.com/My Drive/app",
            100,
        );
        // Near misses: a name that only starts the same way, a folder
        // beside a synced one, and the name deeper down.
        home.node_project("Dropbox-notes/site", 100);
        home.node_project("code/Dropbox/site", 100);
        // iCloud holds Documents here, but not the Desktop.
        icloud_holds(&home, "Documents");
        let before = listing(&home);

        let plan = home.everything();

        assert_eq!(
            paths(&home, &plan),
            [
                "Desktop/tool/node_modules",
                "Dropbox-notes/site/node_modules",
                "code/Dropbox/site/node_modules",
                "code/web/node_modules",
            ]
        );
        let skipped: Vec<(String, &str, Option<&str>)> = plan
            .skipped
            .iter()
            .map(|s| {
                (
                    relative(&home, &s.path),
                    s.reason.as_str(),
                    s.synced_by.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            skipped,
            [
                (
                    "Documents".to_string(),
                    "kept in sync by iCloud Drive, so it was not looked in",
                    Some("iCloud Drive")
                ),
                (
                    "Dropbox".to_string(),
                    "kept in sync by Dropbox, so it was not looked in",
                    Some("Dropbox")
                ),
                (
                    "OneDrive - Contoso".to_string(),
                    "kept in sync by OneDrive, so it was not looked in",
                    Some("OneDrive")
                ),
            ]
        );
        assert_eq!(plan.item_count, 4);
        assert_eq!(listing(&home), before);
        // The same folder reached from two starting folders is said once.
        home.node_project("code/OneDrive/x", 100);
        let env = home
            .env()
            .with_var("ONEDRIVE", home.path.join("code/OneDrive"));
        let roots = [home.path.join("code"), home.path.clone()];
        let options = Options {
            min_idle_days: 0,
            ..Options::default()
        };
        let twice = super::plan(&roots, &env, &options, SystemTime::now()).unwrap();
        assert_eq!(twice.skipped.len(), 4);
    }

    fn plan_from(home: &Home, roots: &[PathBuf]) -> Result<Plan> {
        let options = Options {
            min_idle_days: 0,
            ..Options::default()
        };
        plan(roots, &home.env(), &options, SystemTime::now())
    }

    #[test]
    fn a_starting_folder_inside_a_synced_folder_is_refused_with_the_reason() {
        let home = Home::new();
        home.node_project("Dropbox/site", 100);
        home.node_project("Documents/work/api", 100);
        home.node_project(
            "Library/CloudStorage/GoogleDrive-sam@example.com/My Drive/app",
            100,
        );
        home.node_project("code/web", 100);
        icloud_holds(&home, "Documents");

        for (root, service) in [
            ("Dropbox", "Dropbox"),
            ("Dropbox/site", "Dropbox"),
            ("Documents", "iCloud Drive"),
            ("Documents/work", "iCloud Drive"),
            (
                "Library/CloudStorage/GoogleDrive-sam@example.com/My Drive",
                "GoogleDrive",
            ),
        ] {
            let error = plan_from(&home, &[home.path.join(root)]).unwrap_err();
            assert!(
                matches!(error, Error::CloudSynced { .. }),
                "{root}: {error}"
            );
            let text = error.to_string();
            assert!(
                text.contains(&format!(
                    "is kept in sync by {service}, so purge leaves it alone"
                )) && text.contains("your other devices"),
                "{text}"
            );
        }
        // One such folder among several stops the whole search, so that a
        // mistake is seen and not half carried out.
        let mixed = [home.path.join("code"), home.path.join("Dropbox")];
        assert!(plan_from(&home, &mixed).is_err());
        assert_eq!(
            plan_from(&home, &[home.path.join("code")])
                .unwrap()
                .found
                .len(),
            1
        );

        // It cannot be saved as a place to look either, and one saved
        // before it was synced is set aside with the same reason.
        let env = home.env();
        let mut saved = SavedFolders::load(&env).unwrap();
        assert!(matches!(
            saved.add(Path::new("Dropbox/site"), &home.path, &env),
            Err(Error::CloudSynced { .. })
        ));
        saved
            .add(Path::new("Desktop"), &home.path, &env)
            .unwrap_err();
        fs::create_dir_all(home.path.join("Desktop/tool")).unwrap();
        saved.add(Path::new("Desktop"), &home.path, &env).unwrap();
        icloud_holds(&home, "Desktop");
        let (usable, unusable) = saved.usable(&env);
        assert!(usable.is_empty());
        assert!(unusable[0].reason.contains("kept in sync by iCloud Drive"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_a_synced_folder_gives_no_way_in() {
        use std::os::unix::fs::symlink;

        let home = Home::new();
        let synced = home.node_project("Dropbox/site", 100);
        home.node_project("code/web", 100);
        symlink(home.path.join("Dropbox/site"), home.path.join("code/site")).unwrap();
        symlink(home.path.join("Dropbox"), home.path.join("box")).unwrap();

        // Named as a starting folder, the link is judged by where it leads.
        for root in ["code/site", "box", "box/site"] {
            let error = plan_from(&home, &[home.path.join(root)]).unwrap_err();
            assert!(
                matches!(error, Error::CloudSynced { .. }),
                "{root}: {error}"
            );
        }
        // Met during a search, it is not followed.
        let plan = plan_from(&home, &[home.path.join("code")]).unwrap();
        assert_eq!(paths(&home, &plan), ["code/web/node_modules"]);

        // And a target written through the link is refused when moving.
        let forged = Target {
            rule_id: "node-modules".into(),
            path: home.path.join("code/site/node_modules"),
            bytes: 1,
            is_dir: true,
            recovery: Recovery::Download,
        };
        let outcome = execute(
            &[forged],
            &home.env(),
            &home.store(),
            Hold::Nothing,
            SystemTime::now(),
        )
        .unwrap();
        assert_eq!(outcome.moved_count, 0);
        assert!(synced.join("pkg/index.js").exists());
    }

    #[test]
    fn execute_refuses_a_target_in_a_synced_folder_whoever_hands_it_over() {
        let home = Home::new();
        let dropbox = home.node_project("Dropbox/site", 100);
        let provider = home.node_project(
            "Library/CloudStorage/GoogleDrive-sam@example.com/My Drive/app",
            100,
        );
        let documents = home.node_project("Documents/work/api", 100);
        let beside = home.node_project("Dropbox-notes/site", 100);
        // Planned while Documents was an ordinary folder.
        let mut targets = home.everything().selected_targets();
        targets.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            targets.iter().map(|t| &t.path).collect::<Vec<_>>(),
            [&documents, &beside]
        );
        let forged = |path: &Path| Target {
            rule_id: "node-modules".into(),
            path: path.to_path_buf(),
            bytes: 1,
            is_dir: true,
            recovery: Recovery::Automatic,
        };
        targets.push(forged(&dropbox));
        targets.push(forged(&provider));
        // Since the preview, iCloud was told to hold Documents.
        icloud_holds(&home, "Documents");

        let outcome = execute(
            &targets,
            &home.env(),
            &home.store(),
            Hold::Nothing,
            SystemTime::now(),
        )
        .unwrap();

        let failed: Vec<(String, &str)> = outcome
            .failed
            .iter()
            .map(|f| (relative(&home, &f.path), f.reason.as_str()))
            .collect();
        assert_eq!(
            failed,
            [
                (
                    "Documents/work/api/node_modules".to_string(),
                    "inside a folder kept in sync by iCloud Drive"
                ),
                (
                    "Dropbox/site/node_modules".to_string(),
                    "inside a folder kept in sync by Dropbox"
                ),
                (
                    "Library/CloudStorage/GoogleDrive-sam@example.com/My Drive/app/node_modules"
                        .to_string(),
                    "inside a system folder"
                ),
            ]
        );
        assert_eq!(outcome.moved_count, 1);
        assert!(!beside.exists());
        for kept in [&dropbox, &provider, &documents] {
            assert!(kept.join("pkg/index.js").exists(), "{}", kept.display());
        }
    }

    #[cfg(unix)]
    #[test]
    fn linked_folders_are_neither_taken_nor_entered() {
        use std::os::unix::fs::symlink;

        let home = Home::new();
        let real = home.node_project("code/web", 100);
        home.file("code/linked/package.json", 2);
        symlink(&real, home.path.join("code/linked/node_modules")).unwrap();
        symlink(home.path.join("code"), home.path.join("shortcut")).unwrap();

        assert_eq!(paths(&home, &home.everything()), ["code/web/node_modules"]);
    }

    #[test]
    fn purge_holds_a_folder_and_undo_returns_it_even_under_documents() {
        let home = Home::new();
        let modules = home.node_project("Documents/work/site", 4_000);
        let source = home.file("Documents/work/site/index.js", 10);
        let plan = home.everything();
        let now = SystemTime::now();

        let outcome = execute(
            &plan.selected_targets(),
            &home.env(),
            &home.store(),
            Hold::Costly,
            now,
        )
        .unwrap();

        assert_eq!((outcome.moved_count, outcome.held_count), (1, 1));
        assert!(outcome.failed.is_empty());
        assert!(!modules.exists() && source.exists());
        let id = outcome.run_id.unwrap();
        assert_eq!(home.store().load(&id).unwrap().state, RunState::Held);

        let restored = restore(Some(&id), &home.env(), &home.store()).unwrap();
        assert_eq!(restored.restored_count, 1);
        assert!(restored.kept.is_empty());
        assert!(modules.join("pkg/index.js").exists());
    }

    #[test]
    fn execute_checks_again_and_refuses_what_no_longer_qualifies() {
        let home = Home::new();
        let gone = home.node_project("code/changed", 100);
        home.node_project("code/kept", 100);
        home.node_project("code/fine", 100);
        let thesis = home.file("Documents/thesis/chapter.txt", 100);
        home.file("code/plain/src/main.rs", 100);
        let mut found = home.everything().selected_targets();
        found.sort_by(|a, b| a.path.cmp(&b.path));
        let forged = |relative: &str| Target {
            rule_id: "node-modules".into(),
            path: home.path.join(relative),
            bytes: 1,
            is_dir: true,
            recovery: Recovery::Automatic,
        };
        let mut targets = vec![
            forged("Documents/thesis"),
            forged("code/plain/src"),
            forged("code/fine/node_modules/pkg"),
        ];
        targets.extend(found);
        // Since the preview: one project lost its package.json, and another
        // was put on the keep list.
        fs::remove_file(home.path.join("code/changed/package.json")).unwrap();
        let env = home.env().with_keep([home.path.join("code/kept")]);

        let outcome = execute(
            &targets,
            &env,
            &home.store(),
            Hold::Nothing,
            SystemTime::now(),
        )
        .unwrap();

        let failed: Vec<(String, &str)> = outcome
            .failed
            .iter()
            .map(|f| (relative(&home, &f.path), f.reason.as_str()))
            .collect();
        assert_eq!(
            failed,
            [
                ("Documents/thesis".to_string(), "not a known build folder"),
                ("code/plain/src".to_string(), "not a known build folder"),
                (
                    "code/fine/node_modules/pkg".to_string(),
                    "not a known build folder"
                ),
                (
                    "code/changed/node_modules".to_string(),
                    "no longer looks like a build folder"
                ),
                ("code/kept/node_modules".to_string(), "on your keep list"),
            ]
        );
        assert_eq!(outcome.moved_count, 1);
        assert!(gone.exists() && thesis.exists());
        assert!(home.path.join("code/kept/node_modules").exists());
        assert!(home.path.join("code/plain/src/main.rs").exists());
        assert!(!home.path.join("code/fine/node_modules").exists());
    }
}
