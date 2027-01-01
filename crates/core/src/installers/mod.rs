//! Installer files that have done their job: disk images and packages left
//! in Downloads or on the Desktop after the program in them was installed.
//!
//! [`clean`](crate::clean) may never touch those two folders, because nearly
//! everything in them is the user's own. So this has limits of its own, and
//! they are narrow: only a file directly in one of the two folders, never a
//! link or a folder, whose name ends like a known kind of installer and
//! whose content proves it is one. A name alone is never enough.
//!
//! A Desktop or Downloads folder that a cloud service keeps in sync is not
//! looked in at all: see [`cloud`](crate::cloud).
//!
//! [`plan`] only reads. [`execute`] checks every file again at the moment it
//! is moved, then hands it to the same holding store a clean uses, so undo,
//! history and release work the same way. An installer has to be downloaded
//! again once it is gone, so nothing here is ever freed at once.

mod kinds;
mod location;

use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;

pub use self::kinds::{KINDS, Kind};
use self::location::folders;
pub(crate) use self::location::location;
use crate::Result;
use crate::cloud::{self, Cloud};
use crate::env::Env;
use crate::fsutil::disk_size;
use crate::held::{Hold, Outcome, Recovery, Store, Target, execute_checked, unmoved};

#[derive(Debug, Clone)]
pub struct Options {
    /// Only installers that arrived at least this many days ago are
    /// selected. 0 selects everything found.
    pub min_age_days: u32,
}

impl Default for Options {
    fn default() -> Self {
        // An installer is used within hours or days of arriving, so a week
        // without a change is a fair sign it has been run. It is then held
        // for as long again before its space is freed.
        Self { min_age_days: 7 }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    /// The folders that were looked in. Only their top level is.
    pub folders: Vec<PathBuf>,
    pub min_age_days: u32,
    /// Space taken by the selected installers.
    pub total_bytes: u64,
    /// Number of selected installers.
    pub item_count: u64,
    /// Largest first, including recent installers, which are listed but not
    /// selected.
    pub found: Vec<Found>,
    /// Entries named like an installer that were left alone, and why.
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
    pub recovery: Recovery,
    pub bytes: u64,
    /// Whole days since the file arrived or was last changed. `None` when
    /// that could not be worked out.
    pub age_days: Option<u64>,
    /// False when the file arrived too recently.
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
            is_dir: false,
            recovery: self.recovery,
        }
    }
}

impl Plan {
    /// The selected installers, ready to hand to [`execute`].
    pub fn selected_targets(&self) -> Vec<Target> {
        self.found
            .iter()
            .filter(|found| found.selected)
            .map(Found::target)
            .collect()
    }
}

/// Finds installer files at the top of the user's Downloads and Desktop
/// folders. Nothing is modified.
///
/// `now` is passed in so the age limit can be tested.
pub fn plan(env: &Env, options: &Options, now: SystemTime) -> Plan {
    let mut plan = Plan {
        folders: Vec::new(),
        min_age_days: options.min_age_days,
        total_bytes: 0,
        item_count: 0,
        found: Vec::new(),
        skipped: Vec::new(),
        unreadable: Vec::new(),
    };

    let cloud = Cloud::detect(env);
    for folder in folders(env) {
        // A missing folder is nothing to report. One that is a link leads
        // somewhere this command has no business, so it is not followed.
        let Ok(meta) = folder.symlink_metadata() else {
            continue;
        };
        if !meta.is_dir() {
            log::debug!("installers: {} is not a real folder", folder.display());
            plan.skipped.push(Skipped {
                path: folder,
                reason: "is not a real folder, so it was not looked in".into(),
                synced_by: None,
            });
            continue;
        }
        // Not even listed: a file taken from a synced folder is removed
        // from the person's other devices too, and listing can make the
        // service fetch what is not on this disk.
        if let Some(synced) = cloud.covering(&folder) {
            log::debug!("installers: {} is {}", folder.display(), synced.reason());
            plan.skipped.push(Skipped {
                path: folder,
                reason: format!("is {}, so it was not looked in", synced.reason()),
                synced_by: Some(synced.service),
            });
            continue;
        }
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(e) => {
                log::debug!("installers: cannot read {}: {e}", folder.display());
                plan.unreadable.push(folder);
                continue;
            }
        };
        log::debug!("installers: looking at the top of {}", folder.display());
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            // Everything else in these folders is none of our business and
            // is not even mentioned.
            if let Some(kind) = Kind::named(&name) {
                consider(&mut plan, kind, entry.path(), env, options, now);
            }
        }
        plan.folders.push(folder);
    }

    plan.found
        .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    plan.skipped.sort_by(|a, b| a.path.cmp(&b.path));
    for found in plan.found.iter().filter(|found| found.selected) {
        plan.total_bytes += found.bytes;
        plan.item_count += 1;
    }
    plan
}

/// Adds an entry named like an installer to the plan, as found or as
/// skipped.
fn consider(
    plan: &mut Plan,
    kind: &'static Kind,
    path: PathBuf,
    env: &Env,
    options: &Options,
    now: SystemTime,
) {
    let refused = location(env, &path)
        .err()
        .or_else(|| refusal(kind, &path))
        .or_else(|| env.kept(&path));
    if let Some(reason) = refused {
        log::debug!("installers: {} skipped: {reason}", path.display());
        plan.skipped.push(Skipped {
            path,
            reason: reason.to_string(),
            synced_by: None,
        });
        return;
    }
    let Ok(meta) = path.symlink_metadata() else {
        return;
    };
    let age_days = arrived(&meta)
        // A file still being written is newer than `now`, which was read
        // before the scan. That is a new file, not an unknown.
        .map(|arrived| now.duration_since(arrived).unwrap_or_default())
        .map(|age| age.as_secs() / 86_400);
    let selected = options.min_age_days == 0
        || age_days.is_some_and(|days| days >= u64::from(options.min_age_days));
    log::debug!(
        "installers: {} is {}, arrived {} days ago, {}",
        path.display(),
        kind.id,
        age_days.map_or("an unknown number of".to_string(), |days| days.to_string()),
        if selected {
            "selected"
        } else {
            "listed only: too recent"
        }
    );
    plan.found.push(Found {
        kind: kind.id,
        name: kind.name,
        path,
        recovery: kind.recovery,
        bytes: disk_size(&meta),
        age_days,
        selected,
    });
}

/// When the file arrived or was last changed, whichever is later. Some
/// downloads keep the time the file was made elsewhere as their modified
/// time, so where the system records when the file was created here, that
/// counts too.
fn arrived(meta: &Metadata) -> Option<SystemTime> {
    meta.modified().ok().max(meta.created().ok())
}

/// Why the entry at `path` cannot be taken as an installer of `kind`, if it
/// cannot: it has to be an ordinary file whose content proves its kind.
fn refusal(kind: &Kind, path: &Path) -> Option<&'static str> {
    let Ok(meta) = path.symlink_metadata() else {
        return Some("is no longer there");
    };
    if meta.file_type().is_symlink() {
        return Some("is a symbolic link");
    }
    if meta.is_dir() {
        return Some("is a folder, not a file");
    }
    match kind.proves(path) {
        Ok(true) => None,
        Ok(false) => Some("its content is not what its name says"),
        Err(_) => Some("could not be read"),
    }
}

/// Moves `targets` into a new run in `store` and holds all of them for
/// undo. Every file is checked again first: it must still be where an
/// installer can be, not be in a folder a cloud service keeps in sync, still
/// prove its kind, and not be on the keep list.
///
/// There is no hold policy to choose. What a target says about its own
/// recovery cost is not trusted to free anything at once.
pub fn execute(targets: &[Target], env: &Env, store: &Store, now: SystemTime) -> Result<Outcome> {
    execute_checked(targets, store, Hold::Everything, now, &|path| {
        unmoved(path)?;
        location(env, path)?;
        // Before the file is opened to prove its kind: in a synced folder
        // that read could start a download.
        if let Some(synced) = cloud::synced(env, path) {
            return Err(format!("in a folder {}", synced.reason()));
        }
        let kind = path
            .file_name()
            .and_then(|name| Kind::named(&name.to_string_lossy()))
            .ok_or("not a known kind of installer")?;
        if let Some(reason) = refusal(kind, path) {
            return Err(reason.into());
        }
        env.kept(path).map_or(Ok(()), |reason| Err(reason.into()))
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::kinds::sample;
    use super::*;
    use crate::env::real_path;
    use crate::held::{RunState, restore, restore_only};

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

        fn file(&self, relative: &str, content: &[u8]) -> PathBuf {
            let path = self.path.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }

        /// A real installer of `kind` at `relative`.
        fn installer(&self, relative: &str, kind: &str) -> PathBuf {
            self.file(relative, &sample(kind))
        }

        fn env(&self) -> Env {
            Env::new(&self.path)
        }

        fn store(&self) -> Store {
            Store::for_env(&self.env())
        }

        /// Everything found, however new.
        fn everything(&self) -> Plan {
            plan(&self.env(), &Options { min_age_days: 0 }, SystemTime::now())
        }
    }

    fn relative(home: &Home, path: &Path) -> String {
        path.strip_prefix(&home.path)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/")
    }

    fn found(home: &Home, plan: &Plan) -> Vec<String> {
        let mut paths: Vec<String> = plan.found.iter().map(|f| relative(home, &f.path)).collect();
        paths.sort();
        paths
    }

    fn skipped(home: &Home, plan: &Plan) -> Vec<(String, String)> {
        plan.skipped
            .iter()
            .map(|s| (relative(home, &s.path), s.reason.clone()))
            .collect()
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
    fn finds_each_kind_in_both_folders_and_changes_nothing() {
        let home = Home::new();
        home.installer("Downloads/Editor 2.1.dmg", "disk-image");
        home.installer("Downloads/tool.pkg", "mac-package");
        home.installer("Downloads/suite.MPKG", "mac-package");
        home.installer("Downloads/hello_2.10-3_amd64.deb", "debian-package");
        home.installer("Desktop/hello-2.12.el9.x86_64.rpm", "rpm-package");
        home.installer("Desktop/setup.msi", "windows-installer");
        // The user's own files, which are not even mentioned.
        home.file("Downloads/thesis.pdf", b"years of work");
        home.file("Desktop/notes.txt", b"mine");
        let before = listing(&home);

        let plan = home.everything();

        assert_eq!(
            found(&home, &plan),
            [
                "Desktop/hello-2.12.el9.x86_64.rpm",
                "Desktop/setup.msi",
                "Downloads/Editor 2.1.dmg",
                "Downloads/hello_2.10-3_amd64.deb",
                "Downloads/suite.MPKG",
                "Downloads/tool.pkg",
            ]
        );
        assert!(plan.skipped.is_empty() && plan.unreadable.is_empty());
        assert_eq!(
            plan.folders,
            [home.path.join("Downloads"), home.path.join("Desktop")]
        );
        let image = plan.found.iter().find(|f| f.kind == "disk-image").unwrap();
        assert_eq!(image.name, "Disk images");
        assert_eq!(image.recovery, Recovery::Download);
        assert!(image.bytes > 0);
        assert_eq!(plan.item_count, 6);
        assert_eq!(
            plan.total_bytes,
            plan.found.iter().map(|f| f.bytes).sum::<u64>()
        );
        assert!(plan.selected_targets().iter().all(|t| !t.is_dir));
        assert_eq!(listing(&home), before);
    }

    #[test]
    fn a_name_alone_is_never_enough_and_neither_is_content_alone() {
        let home = Home::new();
        let real = home.installer("Downloads/real.dmg", "disk-image");
        // The right name with the wrong content.
        home.file("Downloads/renamed.dmg", b"a letter I renamed by mistake");
        home.file("Downloads/empty.dmg", b"");
        home.file("Downloads/short.pkg", b"xar!");
        home.file("Downloads/half.dmg", &sample("disk-image")[..1_200]);
        home.file("Downloads/other.msi", &sample("debian-package"));
        home.file("Desktop/photo.deb", &[0xFF; 4_000]);
        // The right content with the wrong name.
        home.installer("Downloads/image.bin", "disk-image");
        home.installer("Downloads/image", "disk-image");
        home.installer("Downloads/setup.exe", "windows-installer");
        home.installer("Downloads/image.dmg.download", "disk-image");
        home.installer("Downloads/.hidden.dmg", "disk-image");
        // A folder with an installer's name, as old packages were.
        home.installer("Downloads/bundle.mpkg/Contents/inner.pkg", "mac-package");
        home.file("Downloads/folder.dmg/readme.txt", b"x");
        // Real installers where this command does not look.
        home.installer("Downloads/old/deep.dmg", "disk-image");
        home.installer("Documents/kept.dmg", "disk-image");
        home.installer("Desktop/work/tool.pkg", "mac-package");
        home.installer("Editor.dmg", "disk-image");
        home.installer("Library/Caches/x/cached.pkg", "mac-package");

        let plan = home.everything();

        assert_eq!(found(&home, &plan), ["Downloads/real.dmg"]);
        let wrong = "its content is not what its name says".to_string();
        let folder = "is a folder, not a file".to_string();
        assert_eq!(
            skipped(&home, &plan),
            [
                ("Desktop/photo.deb".to_string(), wrong.clone()),
                ("Downloads/bundle.mpkg".to_string(), folder.clone()),
                ("Downloads/empty.dmg".to_string(), wrong.clone()),
                ("Downloads/folder.dmg".to_string(), folder),
                ("Downloads/half.dmg".to_string(), wrong.clone()),
                ("Downloads/other.msi".to_string(), wrong.clone()),
                ("Downloads/renamed.dmg".to_string(), wrong.clone()),
                ("Downloads/short.pkg".to_string(), wrong),
            ]
        );

        // Handed to `execute` directly, every one of them is still refused.
        let forged = |relative: &str| Target {
            rule_id: "disk-image".into(),
            path: home.path.join(relative),
            bytes: 1,
            is_dir: false,
            recovery: Recovery::Automatic,
        };
        let near_misses = [
            "Downloads/renamed.dmg",
            "Downloads/empty.dmg",
            "Downloads/short.pkg",
            "Downloads/half.dmg",
            "Downloads/other.msi",
            "Desktop/photo.deb",
            "Downloads/image.bin",
            "Downloads/image",
            "Downloads/setup.exe",
            "Downloads/image.dmg.download",
            "Downloads/.hidden.dmg",
            "Downloads/bundle.mpkg",
            "Downloads/folder.dmg",
            "Downloads/old/deep.dmg",
            "Downloads/old",
            "Documents/kept.dmg",
            "Documents",
            "Desktop/work/tool.pkg",
            "Editor.dmg",
            "Library/Caches/x/cached.pkg",
            "Downloads",
            "Desktop",
        ];
        let targets: Vec<Target> = near_misses.iter().map(|path| forged(path)).collect();
        let outcome = execute(&targets, &home.env(), &home.store(), SystemTime::now()).unwrap();

        assert_eq!(outcome.moved_count, 0, "{:#?}", outcome.failed);
        assert_eq!(outcome.failed.len(), near_misses.len());
        assert_eq!(outcome.run_id, None);
        for path in near_misses {
            assert!(home.path.join(path).symlink_metadata().is_ok(), "{path}");
        }
        assert!(real.exists());
        let reason = |relative: &str| {
            let path = home.path.join(relative);
            let failure = outcome.failed.iter().find(|f| f.path == path).unwrap();
            failure.reason.as_str()
        };
        let elsewhere = "not directly in your Downloads or Desktop folder";
        assert_eq!(
            reason("Downloads/renamed.dmg"),
            "its content is not what its name says"
        );
        assert_eq!(
            reason("Downloads/image.bin"),
            "not a known kind of installer"
        );
        assert_eq!(
            reason("Downloads/setup.exe"),
            "not a known kind of installer"
        );
        assert_eq!(reason("Downloads/.hidden.dmg"), "a hidden file");
        assert_eq!(reason("Downloads/bundle.mpkg"), "is a folder, not a file");
        assert_eq!(reason("Downloads/old/deep.dmg"), elsewhere);
        assert_eq!(reason("Documents/kept.dmg"), elsewhere);
        assert_eq!(reason("Editor.dmg"), elsewhere);
        assert_eq!(reason("Downloads"), elsewhere);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_neither_taken_nor_followed() {
        use std::os::unix::fs::symlink;

        let home = Home::new();
        let real = home.installer("Documents/archive/Editor.dmg", "disk-image");
        home.file("Downloads/notes.txt", b"x");
        // A link to an installer, and a link to a folder of them.
        symlink(&real, home.path.join("Downloads/Editor.dmg")).unwrap();
        symlink(
            home.path.join("Documents/archive"),
            home.path.join("Downloads/archive.pkg"),
        )
        .unwrap();
        // Desktop itself is a link into Documents.
        symlink(
            home.path.join("Documents/archive"),
            home.path.join("Desktop"),
        )
        .unwrap();

        let plan = home.everything();

        assert!(plan.found.is_empty(), "{:#?}", plan.found);
        assert_eq!(plan.folders, [home.path.join("Downloads")]);
        assert_eq!(
            skipped(&home, &plan),
            [
                (
                    "Desktop".to_string(),
                    "is not a real folder, so it was not looked in".to_string()
                ),
                (
                    "Downloads/Editor.dmg".to_string(),
                    "is a symbolic link".to_string()
                ),
                (
                    "Downloads/archive.pkg".to_string(),
                    "is a symbolic link".to_string()
                ),
            ]
        );

        let forged = |relative: &str| Target {
            rule_id: "disk-image".into(),
            path: home.path.join(relative),
            bytes: 1,
            is_dir: false,
            recovery: Recovery::Download,
        };
        let targets = [
            forged("Downloads/Editor.dmg"),
            forged("Downloads/archive.pkg"),
            forged("Desktop/Editor.dmg"),
        ];
        let outcome = execute(&targets, &home.env(), &home.store(), SystemTime::now()).unwrap();
        let reasons: Vec<&str> = outcome.failed.iter().map(|f| f.reason.as_str()).collect();
        assert_eq!(
            reasons,
            [
                "is a symbolic link",
                "is a symbolic link",
                "its location changed since the preview",
            ]
        );
        assert!(real.exists());
        assert!(
            home.path
                .join("Downloads/Editor.dmg")
                .symlink_metadata()
                .is_ok()
        );
    }

    #[test]
    fn only_installers_that_arrived_a_while_ago_are_selected() {
        let home = Home::new();
        let now = SystemTime::now();
        let mut big = sample("disk-image");
        big.extend_from_slice(&[0u8; 40_000]);
        // The trailer has to stay at the end.
        big.rotate_right(40_000);
        home.file("Downloads/big.dmg", &big);
        home.installer("Downloads/tool.pkg", "mac-package");
        let touched = home.installer("Desktop/touched.deb", "debian-package");
        // Every file was made just now, so the clock is moved instead of
        // the files: not every system lets a creation time be set.
        let at =
            |days: u32, options: &Options| plan(&home.env(), options, now + DAY * days + DAY / 2);

        let fresh = at(3, &Options::default());
        assert_eq!(fresh.min_age_days, 7);
        assert_eq!(fresh.found.len(), 3);
        assert!(
            fresh
                .found
                .iter()
                .all(|f| f.age_days == Some(3) && !f.selected)
        );
        assert_eq!((fresh.item_count, fresh.total_bytes), (0, 0));
        assert!(fresh.selected_targets().is_empty());
        // Largest first, selected or not.
        assert_eq!(fresh.found[0].path, home.path.join("Downloads/big.dmg"));

        let week = at(7, &Options::default());
        assert_eq!(week.item_count, 3);
        assert_eq!(
            week.total_bytes,
            week.found.iter().map(|f| f.bytes).sum::<u64>()
        );
        assert_eq!(at(6, &Options::default()).item_count, 0);
        assert_eq!(at(3, &Options { min_age_days: 3 }).item_count, 3);

        // A file changed since it arrived counts from the change.
        crate::env::set_modified(&touched, now + DAY * 5);
        let mixed = at(8, &Options::default());
        let state: Vec<(String, Option<u64>, bool)> = mixed
            .found
            .iter()
            .map(|f| (relative(&home, &f.path), f.age_days, f.selected))
            .collect();
        assert!(state.contains(&("Desktop/touched.deb".to_string(), Some(3), false)));
        assert!(state.contains(&("Downloads/tool.pkg".to_string(), Some(8), true)));
        assert_eq!(mixed.item_count, 2);
        assert_eq!(mixed.selected_targets().len(), 2);

        // With no age limit everything is selected, and a time before the
        // files existed reads as new, not as unknown.
        assert_eq!(home.everything().item_count, 3);
        let earlier = plan(&home.env(), &Options::default(), now - DAY * 400);
        assert!(earlier.found.iter().all(|f| f.age_days == Some(0)));
        assert_eq!(earlier.item_count, 0);
    }

    #[test]
    fn the_newer_of_changed_and_created_decides_the_age() {
        let home = Home::new();
        let path = home.installer("Downloads/a.dmg", "disk-image");
        let now = SystemTime::now();
        crate::env::set_modified(&path, now - DAY * 30);
        let meta = path.symlink_metadata().unwrap();
        let arrived = arrived(&meta).unwrap();
        match meta.created() {
            // Where creation time is recorded, a file made today is new
            // whatever its modified time says.
            Ok(created) if created > now - DAY => assert_eq!(arrived, created),
            _ => assert!(arrived <= now - DAY * 29),
        }
        assert!(arrived >= meta.modified().unwrap());
    }

    #[test]
    fn the_keep_list_is_respected_when_planning_and_when_moving() {
        let home = Home::new();
        let kept = home.installer("Downloads/kept.dmg", "disk-image");
        let other = home.installer("Downloads/other.dmg", "disk-image");
        let env = home.env().with_keep([kept.clone()]);

        let plan = plan(&env, &Options { min_age_days: 0 }, SystemTime::now());
        assert_eq!(found(&home, &plan), ["Downloads/other.dmg"]);
        assert_eq!(
            skipped(&home, &plan),
            [(
                "Downloads/kept.dmg".to_string(),
                "on your keep list".to_string()
            )]
        );

        // Keeping the whole folder keeps everything in it.
        let whole = home.env().with_keep([home.path.join("Downloads")]);
        let nothing = super::plan(&whole, &Options { min_age_days: 0 }, SystemTime::now());
        assert!(nothing.found.is_empty());
        assert_eq!(nothing.skipped.len(), 2);

        // A plan made before the file went on the list is checked again.
        let targets = home.everything().selected_targets();
        assert_eq!(targets.len(), 2);
        let outcome = execute(&targets, &env, &home.store(), SystemTime::now()).unwrap();
        assert_eq!(outcome.moved_count, 1);
        assert_eq!(outcome.failed.len(), 1);
        assert_eq!(outcome.failed[0].reason, "on your keep list");
        assert!(kept.exists() && !other.exists());
    }

    #[test]
    fn installers_are_always_held_and_undo_puts_them_back() {
        let home = Home::new();
        let image = home.installer("Downloads/Editor.dmg", "disk-image");
        let package = home.installer("Desktop/tool.pkg", "mac-package");
        let thesis = home.file("Downloads/thesis.pdf", b"years of work");
        let content = fs::read(&image).unwrap();
        // A target that claims to rebuild itself is held all the same.
        let mut targets = home.everything().selected_targets();
        for target in &mut targets {
            target.recovery = Recovery::Automatic;
        }

        let outcome = execute(&targets, &home.env(), &home.store(), SystemTime::now()).unwrap();

        assert_eq!((outcome.moved_count, outcome.held_count), (2, 2));
        assert_eq!((outcome.freed_count, outcome.freed_bytes), (0, 0));
        assert!(outcome.failed.is_empty());
        assert!(!image.exists() && !package.exists() && thesis.exists());
        let id = outcome.run_id.unwrap();
        let run = home.store().load(&id).unwrap();
        assert_eq!(run.state, RunState::Held);
        // Each is recorded under its kind, which history shows.
        let mut kinds: Vec<&str> = run.items.iter().map(|i| i.rule_id.as_str()).collect();
        kinds.sort_unstable();
        assert_eq!(kinds, ["disk-image", "mac-package"]);

        // One file by its own path, then the rest.
        let only = std::slice::from_ref(&package);
        let restored = restore_only(Some(&id), only, &home.env(), &home.store()).unwrap();
        assert_eq!((restored.restored_count, restored.held_count), (1, 1));
        assert!(package.exists() && !image.exists());
        let restored = restore(Some(&id), &home.env(), &home.store()).unwrap();
        assert_eq!(restored.restored_count, 1);
        assert!(restored.kept.is_empty());
        assert_eq!(fs::read(&image).unwrap(), content);
        assert_eq!(home.store().load(&id).unwrap().state, RunState::Restored);
    }

    #[test]
    fn execute_checks_again_and_refuses_what_changed_since_the_preview() {
        let home = Home::new();
        let replaced = home.installer("Downloads/replaced.dmg", "disk-image");
        let gone = home.installer("Downloads/gone.pkg", "mac-package");
        let fine = home.installer("Downloads/fine.rpm", "rpm-package");
        let mut targets = home.everything().selected_targets();
        targets.sort_by(|a, b| a.path.cmp(&b.path));
        // Since the preview: one file was replaced by something else under
        // the same name, and one was moved away by its owner.
        fs::write(&replaced, b"my own notes, saved over the old file").unwrap();
        fs::remove_file(&gone).unwrap();

        let outcome = execute(&targets, &home.env(), &home.store(), SystemTime::now()).unwrap();

        let failed: Vec<(String, &str)> = outcome
            .failed
            .iter()
            .map(|f| (relative(&home, &f.path), f.reason.as_str()))
            .collect();
        assert_eq!(
            failed,
            [
                ("Downloads/gone.pkg".to_string(), "is no longer there"),
                (
                    "Downloads/replaced.dmg".to_string(),
                    "its content is not what its name says"
                ),
            ]
        );
        assert_eq!(outcome.moved_count, 1);
        assert!(!fine.exists());
        assert_eq!(
            fs::read(&replaced).unwrap(),
            b"my own notes, saved over the old file"
        );
    }

    /// Marks `folder` as held by iCloud Drive, the way the system does.
    fn icloud_holds(home: &Home, folder: &str) {
        let marker = format!("Library/Mobile Documents/com~apple~CloudDocs/{folder}");
        fs::create_dir_all(crate::env::below(&home.path, &marker)).unwrap();
    }

    #[test]
    fn a_synced_desktop_is_not_looked_in_and_nothing_is_taken_from_it() {
        let home = Home::new();
        let on_desktop = home.installer("Desktop/tool.pkg", "mac-package");
        let downloaded = home.installer("Downloads/Editor.dmg", "disk-image");
        // Planned while the Desktop was an ordinary folder.
        let before = home.everything();
        assert_eq!(before.item_count, 2);
        assert!(before.skipped.is_empty());

        // Documents alone being synced changes nothing here.
        icloud_holds(&home, "Documents");
        assert_eq!(home.everything().item_count, 2);

        icloud_holds(&home, "Desktop");
        let plan = home.everything();
        assert_eq!(found(&home, &plan), ["Downloads/Editor.dmg"]);
        assert_eq!(plan.folders, [home.path.join("Downloads")]);
        assert_eq!(
            skipped(&home, &plan),
            [(
                "Desktop".to_string(),
                "is kept in sync by iCloud Drive, so it was not looked in".to_string()
            )]
        );
        assert_eq!(plan.skipped[0].synced_by.as_deref(), Some("iCloud Drive"));
        assert!(plan.unreadable.is_empty());

        // The earlier plan, carried out now, leaves the Desktop file alone.
        let mut targets = before.selected_targets();
        targets.sort_by(|a, b| a.path.cmp(&b.path));
        let outcome = execute(&targets, &home.env(), &home.store(), SystemTime::now()).unwrap();
        assert_eq!(outcome.moved_count, 1);
        assert_eq!(outcome.failed.len(), 1);
        assert_eq!(outcome.failed[0].path, on_desktop);
        assert_eq!(
            outcome.failed[0].reason,
            "in a folder kept in sync by iCloud Drive"
        );
        assert!(on_desktop.exists() && !downloaded.exists());
    }

    #[test]
    fn onedrive_holding_a_folder_is_respected_too() {
        let home = Home::new();
        let file = home.installer("Downloads/Editor.dmg", "disk-image");
        // As when OneDrive has been pointed at an existing folder.
        let env = home.env().with_var("ONEDRIVE", home.path.join("Downloads"));
        let plan = plan(&env, &Options { min_age_days: 0 }, SystemTime::now());
        assert!(plan.found.is_empty() && plan.folders.is_empty());
        assert_eq!(plan.skipped[0].synced_by.as_deref(), Some("OneDrive"));

        let targets = home.everything().selected_targets();
        let outcome = execute(&targets, &env, &home.store(), SystemTime::now()).unwrap();
        assert_eq!(outcome.moved_count, 0);
        assert_eq!(
            outcome.failed[0].reason,
            "in a folder kept in sync by OneDrive"
        );
        assert!(file.exists());
    }

    #[test]
    fn missing_folders_are_no_trouble() {
        let home = Home::new();
        let plan = home.everything();
        assert!(plan.found.is_empty() && plan.skipped.is_empty());
        assert!(plan.folders.is_empty() && plan.unreadable.is_empty());
        // Nothing was created to hold anything either.
        assert!(listing(&home).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn junctions_are_neither_taken_nor_followed() {
        let home = Home::new();
        let real = home.installer("Documents/archive/Editor.dmg", "disk-image");
        home.file("Downloads/notes.txt", b"x");
        let archive = home.path.join("Documents/archive");
        crate::env::link_folder(&archive, home.path.join("Downloads/archive.pkg")).unwrap();
        crate::env::link_folder(&archive, home.path.join("Desktop")).unwrap();

        let plan = home.everything();

        assert!(plan.found.is_empty(), "{:#?}", plan.found);
        assert_eq!(plan.folders, [home.path.join("Downloads")]);
        assert_eq!(
            skipped(&home, &plan),
            [
                (
                    "Desktop".to_string(),
                    "is not a real folder, so it was not looked in".to_string()
                ),
                (
                    "Downloads/archive.pkg".to_string(),
                    "is a symbolic link".to_string()
                ),
            ]
        );
        let targets = ["Downloads/archive.pkg", "Desktop/Editor.dmg"].map(|relative| Target {
            rule_id: "disk-image".into(),
            path: home.path.join(relative),
            bytes: 1,
            is_dir: false,
            recovery: Recovery::Download,
        });
        let outcome = execute(&targets, &home.env(), &home.store(), SystemTime::now()).unwrap();
        let reasons: Vec<&str> = outcome.failed.iter().map(|f| f.reason.as_str()).collect();
        assert_eq!(
            reasons,
            [
                "is a symbolic link",
                "its location changed since the preview",
            ]
        );
        assert!(real.exists());
    }
}
