//! Deleting what Deskit holds, and naming exactly what would not go.
//!
//! A tree is deleted entry by entry once a plain deletion has failed, so an
//! entry that refuses keeps only itself and the folders above it: everything
//! else is freed. Each entry that refuses is named, with the reason the
//! system gives for it.
//!
//! Some refusals are the owner's to lift, on files that are Deskit's to
//! delete: a folder without write permission (Go's module cache), a file
//! locked in the Finder (`uchg`), an access-control list. Those are lifted
//! on entries the user owns inside the tree being deleted, and the deletion
//! is tried once more. Nothing outside the tree is changed and no link is
//! followed. What belongs to another user stays: only that user can delete
//! it, and Deskit never asks for more rights than it has.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// Why one entry could not be deleted, as the system states it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Refusal {
    /// It, or the folder it is in, belongs to another user: often root,
    /// after a program ran with `sudo` or as a system service. Only that
    /// user can delete it.
    NotOwner { owner: u32 },
    /// An access-control list forbids deleting it, and it is not one this
    /// user may remove.
    AccessControl,
    /// Flagged as locked (immutable or append-only), with a flag this user
    /// cannot clear.
    Locked,
    /// macOS refused it (`EPERM`) with no lock, owner or access list to
    /// account for it: privacy or system protection.
    Protected,
    /// Anything else, in the system's own words.
    Other { error: String },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::NotOwner { owner: 0 } => f.write_str("owned by root"),
            Refusal::NotOwner { owner } => write!(f, "owned by another user (uid {owner})"),
            Refusal::AccessControl => f.write_str("an access-control list forbids deleting it"),
            Refusal::Locked => f.write_str("locked against changes"),
            Refusal::Protected => f.write_str("refused by macOS privacy protection"),
            Refusal::Other { error } => f.write_str(error),
        }
    }
}

/// One entry that would not be deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refused {
    pub path: PathBuf,
    pub reason: Refusal,
}

/// Locks the owner may clear: `uchg` and `uappnd` (`UF_IMMUTABLE`,
/// `UF_APPEND` in `<sys/stat.h>`).
const USER_LOCKS: u32 = 0x2 | 0x4;
/// Locks only root may clear: `schg`, `sappnd`, `sunlnk`.
const SYSTEM_LOCKS: u32 = 0x2_0000 | 0x4_0000 | 0x10_0000;

/// Deletes `path`, a file or a folder with everything in it, as far as it
/// can. Returns the entries that refused; when it is empty, `path` is gone.
pub(crate) fn delete_tree(path: &Path) -> Vec<Refused> {
    let quick = match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => remove_one(path),
        Err(e) => Err(e),
    };
    match quick {
        Ok(()) => return Vec::new(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => log::debug!("{}: {e}; deleting entry by entry", path.display()),
    }
    // The tree is in a folder Deskit made, so that folder's owner is us.
    let ours = path
        .parent()
        .and_then(|parent| parent.symlink_metadata().ok())
        .and_then(|meta| owner(&meta));
    let mut walk = Walk {
        root: path,
        ours,
        refused: Vec::new(),
        acl: HashMap::new(),
    };
    if !walk.remove(path) && walk.refused.is_empty() {
        walk.record(
            path.to_path_buf(),
            Refusal::Other {
                error: "could not be deleted".into(),
            },
        );
    }
    for refused in &walk.refused {
        log::debug!(
            "{}: not deleted: {}",
            refused.path.display(),
            refused.reason
        );
    }
    walk.refused
}

/// Deletes one entry that is not a folder to go into: a file, or a link as
/// itself. Windows takes a link to a folder, a junction included, for a kind
/// of folder: `remove_file` refuses it, and `remove_dir` removes the link and
/// leaves what it leads to alone.
fn remove_one(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if path.symlink_metadata()?.file_type().is_symlink_dir() {
            return fs::remove_dir(path);
        }
    }
    fs::remove_file(path)
}

/// Whether Windows refused because a program has the file open
/// (`ERROR_SHARING_VIOLATION`). `ErrorKind` has no name for it, and the
/// system's own sentence is long.
pub(crate) fn in_use(error: &io::Error) -> bool {
    cfg!(windows) && error.raw_os_error() == Some(32)
}

struct Walk<'a> {
    root: &'a Path,
    /// The user Deskit runs as; `None` where the system has no such idea.
    ours: Option<u32>,
    refused: Vec<Refused>,
    /// Whether an entry has an access-control list, once asked.
    acl: HashMap<PathBuf, bool>,
}

impl Walk<'_> {
    /// Deletes `path` and what is in it. True when it is gone.
    fn remove(&mut self, path: &Path) -> bool {
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return true,
            Err(e) => {
                self.refuse(path, true, &e);
                return false;
            }
        };
        if !meta.is_dir() {
            return self.unlink(path, remove_one);
        }
        self.open_folder(path, &meta);
        let listed = match fs::read_dir(path) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && self.lift(path) => {
                fs::read_dir(path)
            }
            other => other,
        };
        let children: io::Result<Vec<PathBuf>> =
            listed.and_then(|entries| entries.map(|entry| entry.map(|e| e.path())).collect());
        let children = match children {
            Ok(children) => children,
            Err(e) => {
                self.refuse(path, true, &e);
                return false;
            }
        };
        let mut emptied = true;
        for child in children {
            if !self.remove(&child) {
                emptied = false;
                // When the folder itself is what refuses, nothing else can
                // be taken out of it either.
                if self.is_refused(path) {
                    break;
                }
            }
        }
        emptied && self.unlink(path, |p| fs::remove_dir(p))
    }

    /// Takes `path` out of its folder, lifting what the owner may lift if
    /// the first try is refused.
    fn unlink(&mut self, path: &Path, delete: fn(&Path) -> io::Result<()>) -> bool {
        let mut result = delete(path);
        if matches!(&result, Err(e) if e.kind() == io::ErrorKind::PermissionDenied) {
            let lifted = self.lift(path) | path.parent().is_some_and(|folder| self.lift(folder));
            if lifted {
                result = delete(path);
            }
        }
        match result {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(e) => {
                self.refuse(path, false, &e);
                false
            }
        }
    }

    /// Gives the owner of a folder inside the tree full access to it before
    /// anything is taken from it, as `go clean -modcache` does.
    fn open_folder(&self, path: &Path, meta: &Metadata) {
        if self.foreign(path, meta).is_some() {
            return;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode();
            if mode & 0o700 != 0o700 {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o700));
            }
        }
        let _ = (path, meta);
    }

    /// Lifts what stops the owner deleting `path` or changing what is in
    /// it: missing write permission, a lock flag, an access-control list.
    /// Only on an entry of the user's own inside the tree, never through a
    /// link. True when something was changed.
    fn lift(&mut self, path: &Path) -> bool {
        if !path.starts_with(self.root) || !path.is_absolute() {
            return false;
        }
        let Ok(meta) = path.symlink_metadata() else {
            return false;
        };
        if meta.file_type().is_symlink() || self.foreign(path, &meta).is_some() {
            return false;
        }
        let mut changed = false;
        #[cfg(unix)]
        if meta.is_dir() {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode();
            if mode & 0o700 != 0o700 {
                changed |=
                    fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o700)).is_ok();
            }
        }
        // Windows has one read-only attribute and no world to write to it.
        #[cfg(windows)]
        #[allow(clippy::permissions_set_readonly_false)]
        if meta.permissions().readonly() {
            let mut permissions = meta.permissions();
            permissions.set_readonly(false);
            changed |= fs::set_permissions(path, permissions).is_ok();
        }
        if flags(&meta) & USER_LOCKS != 0 {
            // -h: the entry itself, never what a link points to.
            changed |= tool("/usr/bin/chflags", &["-h", "nouchg,nouappnd"], path);
        }
        if self.has_acl(path) && tool("/bin/chmod", &["-h", "-N"], path) {
            self.acl.insert(path.to_path_buf(), false);
            changed = true;
        }
        if changed {
            log::debug!("{}: lifted what kept it from being deleted", path.display());
        }
        changed
    }

    /// Records why `path` refused. `listing` is true when what failed was
    /// reading the folder `path` rather than taking `path` out of its own.
    fn refuse(&mut self, path: &Path, listing: bool, error: &io::Error) {
        let (at, reason) = self.classify(path, listing, error);
        self.record(at, reason);
    }

    /// Which entry is the cause, and why, decided only from what the system
    /// states: lock flags, owners, access lists and the error itself.
    fn classify(&mut self, path: &Path, listing: bool, error: &io::Error) -> (PathBuf, Refusal) {
        // Taking an entry out of a folder is decided by the folder; reading
        // a folder by the folder itself. A folder above the tree is Deskit's.
        let folder = if listing {
            Some(path)
        } else {
            path.parent().filter(|folder| folder.starts_with(self.root))
        };
        let entry_meta = path.symlink_metadata().ok();
        let folder_meta = folder.and_then(|folder| folder.symlink_metadata().ok());

        if !listing && entry_meta.as_ref().is_some_and(is_locked) {
            return (path.into(), Refusal::Locked);
        }
        if let (Some(folder), Some(meta)) = (folder, &folder_meta) {
            if is_locked(meta) {
                return (folder.into(), Refusal::Locked);
            }
            if let Some(owner) = self.foreign(folder, meta) {
                return (self.topmost_foreign(folder), Refusal::NotOwner { owner });
            }
        }
        // In a folder with the sticky bit, only an entry's owner may take it out.
        if let (false, Some(folder_meta), Some(entry_meta)) = (listing, &folder_meta, &entry_meta)
            && is_sticky(folder_meta)
            && let Some(owner) = self.foreign(path, entry_meta)
        {
            return (path.into(), Refusal::NotOwner { owner });
        }
        if !listing && self.has_acl(path) {
            return (path.into(), Refusal::AccessControl);
        }
        if let Some(folder) = folder
            && self.has_acl(folder)
        {
            return (folder.into(), Refusal::AccessControl);
        }
        // EPERM with none of the above is what macOS gives for privacy and
        // system protection.
        if cfg!(target_os = "macos") && error.raw_os_error() == Some(1) {
            return (path.into(), Refusal::Protected);
        }
        if in_use(error) {
            let error = "in use by another program".into();
            return (path.into(), Refusal::Other { error });
        }
        (
            path.into(),
            Refusal::Other {
                error: error.to_string(),
            },
        )
    }

    /// The highest folder, at or above `folder` and inside the tree, that
    /// is still another user's: the one to name, since all below it goes
    /// with it.
    fn topmost_foreign(&self, folder: &Path) -> PathBuf {
        let mut top = folder;
        while let Some(up) = top.parent() {
            let foreign = up.starts_with(self.root)
                && up
                    .symlink_metadata()
                    .is_ok_and(|meta| self.foreign(up, &meta).is_some());
            if !foreign {
                break;
            }
            top = up;
        }
        top.to_path_buf()
    }

    /// The other user `path` belongs to, if it is not ours.
    fn foreign(&self, path: &Path, meta: &Metadata) -> Option<u32> {
        let owner = owner_of(path, meta);
        match (owner, self.ours) {
            (Some(owner), Some(ours)) if owner != ours => Some(owner),
            _ => None,
        }
    }

    fn is_refused(&self, path: &Path) -> bool {
        self.refused.iter().any(|r| path.starts_with(&r.path))
    }

    /// Keeps one entry per cause: an entry below one already named goes
    /// with it.
    fn record(&mut self, path: PathBuf, reason: Refusal) {
        if self.is_refused(&path) {
            return;
        }
        self.refused.retain(|r| !r.path.starts_with(&path));
        self.refused.push(Refused { path, reason });
    }

    /// Whether `path` has an access-control list, as `ls -le` shows it.
    /// Asked only after a refusal, and once per entry.
    fn has_acl(&mut self, path: &Path) -> bool {
        if !cfg!(target_os = "macos") || !path.is_absolute() {
            return false;
        }
        if let Some(&known) = self.acl.get(path) {
            return known;
        }
        let args = [OsStr::new("-lde"), path.as_os_str()];
        let found = crate::program::run("/bin/ls", &args, None, crate::program::LIMIT)
            .is_ok_and(|ran| ran.success && lists_acl(&ran.stdout));
        self.acl.insert(path.to_path_buf(), found);
        found
    }
}

/// True when `ls -lde` output has an access-control entry: lines after the
/// first such as ` 0: group:everyone deny delete`.
fn lists_acl(stdout: &str) -> bool {
    stdout.lines().skip(1).any(|line| {
        let line = line.trim_start();
        let digits = line.chars().take_while(char::is_ascii_digit).count();
        digits > 0 && line[digits..].starts_with(':')
    })
}

/// Runs one of the system's tools on `path`. True when it succeeded.
fn tool(program: &str, args: &[&str], path: &Path) -> bool {
    let mut all: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    all.push(path.as_os_str());
    crate::program::run(program, &all, None, crate::program::LIMIT).is_ok_and(|ran| ran.success)
}

fn is_locked(meta: &Metadata) -> bool {
    flags(meta) & (USER_LOCKS | SYSTEM_LOCKS) != 0
}

#[cfg(target_os = "macos")]
fn flags(meta: &Metadata) -> u32 {
    use std::os::macos::fs::MetadataExt;
    meta.st_flags()
}

#[cfg(not(target_os = "macos"))]
fn flags(_meta: &Metadata) -> u32 {
    0
}

/// The user `path` belongs to, from its metadata, or the one a test
/// pretends. `None` on a system without owners.
pub(crate) fn owner_of(path: &Path, meta: &Metadata) -> Option<u32> {
    pretend_owner(path).or_else(|| owner(meta))
}

#[cfg(unix)]
fn owner(meta: &Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.uid())
}

#[cfg(not(unix))]
fn owner(_meta: &Metadata) -> Option<u32> {
    None
}

#[cfg(unix)]
fn is_sticky(meta: &Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.is_dir() && meta.permissions().mode() & 0o1000 != 0
}

#[cfg(not(unix))]
fn is_sticky(_meta: &Metadata) -> bool {
    false
}

/// Entries that tests treat as root's, by name. An entry of another user
/// cannot be made without `sudo`, so a test names one here and makes it
/// read-only: the refusal is then real, and only the owner it is put down
/// to is not.
#[cfg(test)]
pub(crate) mod pretend {
    use std::cell::RefCell;
    use std::path::Path;

    thread_local! {
        static NAMES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn roots_own(names: &[&str]) {
        NAMES.with(|all| *all.borrow_mut() = names.iter().map(|n| n.to_string()).collect());
    }

    pub(super) fn owner(path: &Path) -> Option<u32> {
        let name = path.file_name()?.to_str()?;
        NAMES.with(|all| all.borrow().iter().any(|n| n == name).then_some(0))
    }
}

#[cfg(test)]
fn pretend_owner(path: &Path) -> Option<u32> {
    pretend::owner(path)
}

#[cfg(not(test))]
fn pretend_owner(_path: &Path) -> Option<u32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn chmod(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(target_os = "macos")]
    fn sh(program: &str, args: &[&str]) {
        let status = std::process::Command::new(program)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "{program} {args:?}");
    }

    fn file(path: &Path, content: &str) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        path.to_path_buf()
    }

    fn temp() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = crate::env::real_path(dir.path()).unwrap();
        (dir, path)
    }

    #[test]
    fn a_missing_path_or_an_ordinary_tree_leaves_nothing() {
        let (_dir, base) = temp();
        assert!(delete_tree(&base.join("never")).is_empty());
        file(&base.join("tree/a/b/c.txt"), "c");
        file(&base.join("one.txt"), "1");
        assert!(delete_tree(&base.join("tree")).is_empty());
        assert!(delete_tree(&base.join("one.txt")).is_empty());
        assert!(!base.join("tree").exists() && !base.join("one.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn another_users_folder_is_named_and_everything_else_goes() {
        let (_dir, base) = temp();
        let item = base.join("items/104");
        // As found on a tester's Mac: an app's folder, and one inside it,
        // written by a program running as root.
        let theirs = item.join("cache/com.example.recovery");
        file(&theirs.join("queued_reports/report.json"), "r");
        file(&theirs.join("state.plist"), "s");
        file(&item.join("cache/mine.db"), "m");
        file(&item.join("other/deep/x.bin"), "x");
        pretend::roots_own(&["com.example.recovery", "queued_reports"]);
        chmod(&theirs.join("queued_reports"), 0o555);
        chmod(&theirs, 0o555);

        let refused = delete_tree(&item);

        assert_eq!(
            refused,
            [Refused {
                path: theirs.clone(),
                reason: Refusal::NotOwner { owner: 0 },
            }]
        );
        assert_eq!(refused[0].reason.to_string(), "owned by root");
        assert!(!item.join("other").exists() && !item.join("cache/mine.db").exists());
        assert!(theirs.join("queued_reports/report.json").exists());
        // Another user's folder is not opened up.
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&theirs).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o555);

        // Once that user has deleted it, the rest goes.
        chmod(&theirs.join("queued_reports"), 0o755);
        chmod(&theirs, 0o755);
        fs::remove_dir_all(&theirs).unwrap();
        pretend::roots_own(&[]);
        assert!(delete_tree(&item).is_empty());
        assert!(!item.exists());
    }

    #[cfg(unix)]
    #[test]
    fn read_only_folders_of_the_owner_are_opened_and_deleted() {
        let (_dir, base) = temp();
        let item = base.join("item");
        file(&item.join("a/b/c.txt"), "c");
        chmod(&item.join("a/b"), 0o500);
        chmod(&item.join("a"), 0o555);
        assert!(delete_tree(&item).is_empty());
        assert!(!item.exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn locks_and_access_lists_of_the_owner_are_lifted_inside_the_tree_only() {
        let (_dir, base) = temp();
        let item = base.join("item");
        let locked = file(&item.join("locked.txt"), "l");
        let appended = file(&item.join("log/append.log"), "a");
        let denied = file(&item.join("acl/denied.txt"), "d");
        let guarded = file(&item.join("guarded/inside.txt"), "g");
        let frozen = file(&item.join("frozen/inside.txt"), "f");
        sh("/usr/bin/chflags", &["uchg", locked.to_str().unwrap()]);
        sh("/usr/bin/chflags", &["uappnd", appended.to_str().unwrap()]);
        let folder = |p: &Path| p.parent().unwrap().to_str().unwrap().to_string();
        sh(
            "/bin/chmod",
            &["+a", "everyone deny delete", denied.to_str().unwrap()],
        );
        sh(
            "/bin/chmod",
            &["+a", "everyone deny delete_child", &folder(&guarded)],
        );
        sh("/usr/bin/chflags", &["uchg", &folder(&frozen)]);

        // Near misses: the same restrictions outside the tree, reached
        // through links inside it, stay as they are.
        let outside_file = file(&base.join("outside/kept.txt"), "kept");
        let outside_dir = base.join("outside");
        sh(
            "/usr/bin/chflags",
            &["uchg", outside_file.to_str().unwrap()],
        );
        sh(
            "/bin/chmod",
            &["+a", "everyone deny delete", outside_dir.to_str().unwrap()],
        );
        std::os::unix::fs::symlink(&outside_file, item.join("link-to-file")).unwrap();
        std::os::unix::fs::symlink(&outside_dir, item.join("acl/link-to-dir")).unwrap();

        assert!(delete_tree(&item).is_empty());
        assert!(!item.exists());

        use std::os::macos::fs::MetadataExt;
        let flags = fs::symlink_metadata(&outside_file).unwrap().st_flags();
        assert_ne!(flags & USER_LOCKS, 0);
        let mut walk = Walk {
            root: &base,
            ours: None,
            refused: Vec::new(),
            acl: HashMap::new(),
        };
        assert!(walk.has_acl(&outside_dir));
        sh(
            "/usr/bin/chflags",
            &["nouchg", outside_file.to_str().unwrap()],
        );
        sh("/bin/chmod", &["-N", outside_dir.to_str().unwrap()]);
    }

    #[test]
    fn access_lists_are_read_from_ls() {
        assert!(lists_acl(
            "drwx------+ 166 sam  staff  5312 Dec  2 13:19 /Users/sam/Library/Caches\n 0: group:everyone deny delete\n"
        ));
        assert!(!lists_acl(
            "-rw-r--r--@ 1 sam  staff  2 Dec  2 13:20 /tmp/12: name\n"
        ));
        assert!(!lists_acl(""));
    }

    #[test]
    fn refusals_say_what_the_system_said() {
        let json = |r: &Refusal| serde_json::to_string(r).unwrap();
        assert_eq!(
            json(&Refusal::NotOwner { owner: 0 }),
            r#"{"kind":"not_owner","owner":0}"#
        );
        assert_eq!(
            json(&Refusal::AccessControl),
            r#"{"kind":"access_control"}"#
        );
        assert_eq!(json(&Refusal::Locked), r#"{"kind":"locked"}"#);
        assert_eq!(json(&Refusal::Protected), r#"{"kind":"protected"}"#);
        assert_eq!(
            json(&Refusal::Other {
                error: "Device busy".into()
            }),
            r#"{"kind":"other","error":"Device busy"}"#
        );
        assert_eq!(
            Refusal::NotOwner { owner: 502 }.to_string(),
            "owned by another user (uid 502)"
        );
    }

    /// A program with the file open that lets no other delete it.
    #[cfg(windows)]
    fn hold_open(path: &Path) -> fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ alone.
        fs::File::options()
            .read(true)
            .share_mode(1)
            .open(path)
            .unwrap()
    }

    /// The facts the rest relies on: the standard library calls a junction a
    /// link and not a folder, and only `remove_dir` takes one away.
    #[cfg(windows)]
    #[test]
    fn a_junction_is_reported_as_a_link_and_goes_without_its_target() {
        let (_dir, base) = temp();
        let kept = file(&base.join("outside/kept.txt"), "kept");
        let link = base.join("link");
        crate::env::link_folder(base.join("outside"), &link).unwrap();

        let kind = link.symlink_metadata().unwrap().file_type();
        assert!(kind.is_symlink() && !kind.is_dir() && !kind.is_file());
        let listed = fs::read_dir(&base).unwrap().flatten();
        let entry = listed.into_iter().find(|e| e.file_name() == "link");
        assert!(entry.unwrap().file_type().unwrap().is_symlink());
        assert!(fs::remove_file(&link).is_err());

        assert!(delete_tree(&link).is_empty());
        assert!(link.symlink_metadata().is_err());
        assert_eq!(fs::read_to_string(kept).unwrap(), "kept");
    }

    /// One file in use sends the whole tree through the slow way, entry by
    /// entry, which must take junctions as links too.
    #[cfg(windows)]
    #[test]
    fn a_file_in_use_is_named_and_everything_else_goes_junctions_included() {
        let (_dir, base) = temp();
        let kept = file(&base.join("outside/deep/kept.txt"), "kept");
        let item = base.join("item");
        let busy = file(&item.join("a/busy.db"), "b");
        file(&item.join("a/free.db"), "f");
        file(&item.join("z/free.db"), "f");
        for link in ["a/link", "link", "z/link"] {
            crate::env::link_folder(base.join("outside"), item.join(link)).unwrap();
        }
        let open = hold_open(&busy);

        let refused = delete_tree(&item);

        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(refused[0].path, busy);
        assert_eq!(refused[0].reason.to_string(), "in use by another program");
        let left = |folder: &Path| fs::read_dir(folder).unwrap().count();
        assert_eq!((left(&item), left(&item.join("a"))), (1, 1));
        assert_eq!(fs::read_to_string(&kept).unwrap(), "kept");

        drop(open);
        assert!(delete_tree(&item).is_empty());
        assert!(!item.exists());
        assert_eq!(fs::read_to_string(&kept).unwrap(), "kept");
    }

    /// Windows refuses to delete a read-only file to a program that does not
    /// ask for it, and Go's module cache is made of them.
    #[cfg(windows)]
    #[test]
    fn read_only_files_and_folders_are_deleted() {
        let (_dir, base) = temp();
        let item = base.join("item");
        let busy = file(&item.join("busy.db"), "b");
        let set = |path: &Path| {
            let mut permissions = fs::metadata(path).unwrap().permissions();
            permissions.set_readonly(true);
            fs::set_permissions(path, permissions).unwrap();
        };
        let lay_out = || {
            for name in ["m/go.mod", "m/sub/a.go"] {
                set(&file(&item.join(name), "x"));
            }
            set(&item.join("m/sub"));
        };
        // Entry by entry, because of the file in use, and then at once.
        lay_out();
        let open = hold_open(&busy);
        let refused = delete_tree(&item);
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(!item.join("m").exists());
        drop(open);
        lay_out();
        assert!(delete_tree(&item).is_empty());
        assert!(!item.exists());

        let alone = file(&base.join("alone.txt"), "x");
        set(&alone);
        assert!(delete_tree(&alone).is_empty() && !alone.exists());
    }
}
