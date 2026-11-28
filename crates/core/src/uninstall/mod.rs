//! Removing an app together with what it left behind.
//!
//! macOS only so far. An app is a bundle directly inside an applications
//! folder; what it left behind is found by its bundle identifier, the name
//! macOS itself files an app's data under.
//!
//! Like [`purge`](crate::purge), this works where a clean may never go:
//! preferences, containers and app data. So it has limits of its own, and
//! they are narrow. Outside the bundle itself, it only ever considers an
//! entry directly inside one of a fixed list of `~/Library` folders whose
//! name carries the app's identifier. Anything found by the app's display
//! name alone is shown but never selected, because names collide.
//!
//! [`list`] and [`plan`] only read. [`execute`] checks every item again at
//! the moment it is moved and hands it to the same holding store a clean
//! uses, so one undo brings back the app together with its data.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;

use crate::env::{Env, below, real_path};
use crate::fsutil::measure;
use crate::held::{Hold, Outcome, Recovery, Store, Target, execute_checked, unmoved};
use crate::{Error, Result};

/// Folders in `~/Library` where macOS and apps file things by bundle
/// identifier, with what each holds in plain words.
const LEFT_BEHIND: &[(&str, &str)] = &[
    ("Preferences", "Settings"),
    ("Preferences/ByHost", "Settings"),
    ("Application Support", "App data"),
    ("Containers", "App data (sandbox)"),
    ("Group Containers", "Shared app data"),
    ("Application Scripts", "App scripts"),
    ("Caches", "Caches"),
    ("HTTPStorages", "Web data"),
    ("WebKit", "Web data"),
    ("Cookies", "Cookies"),
    ("Saved Application State", "Window state"),
    ("Logs", "Logs"),
    ("LaunchAgents", "Background helper"),
];

/// Folders searched by display name as well. Only these two are filed that
/// way in practice, and a match here is never selected.
const BY_NAME: &[&str] = &["Application Support", "Logs"];

/// An installed app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct App {
    /// The name shown in Finder: the bundle's file name without `.app`.
    pub name: String,
    pub bundle_id: String,
    pub version: Option<String>,
    pub path: PathBuf,
    /// Why this app cannot be removed by Deskit, if it cannot.
    pub blocked: Option<String>,
}

/// How an entry was tied to the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Match {
    /// The app bundle itself.
    App,
    /// Named exactly by the bundle identifier, or that plus a file extension.
    Id,
    /// Named by the identifier with something after it, such as a helper or
    /// an extension of the app, or with a developer team prefix before it.
    IdRelated,
    /// Named like the app. Not proof: shown, never selected.
    Name,
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub path: PathBuf,
    /// What it is, in plain words: `Settings`, `Caches`, `The app`.
    pub what: &'static str,
    pub matched: Match,
    pub recovery: Recovery,
    pub bytes: u64,
    pub is_dir: bool,
    pub selected: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub app: App,
    /// Space the selected items take.
    pub total_bytes: u64,
    /// Number of selected items.
    pub item_count: u64,
    /// The app first, then what it left behind, largest first.
    pub items: Vec<Item>,
    /// Folders that could not be looked in, so anything there is missing.
    pub unreadable: Vec<PathBuf>,
}

/// The folders apps are installed in, as real paths.
fn app_folders(env: &Env) -> Vec<PathBuf> {
    let system = env
        .vars
        .get("APPLICATIONS")
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/Applications"));
    [system, env.home.join("Applications")]
        .into_iter()
        .filter_map(|folder| real_path(&folder).ok())
        .collect()
}

/// Every bundle in an applications folder: directly inside it, or one
/// folder down, where suites and utilities are grouped.
fn bundles(env: &Env) -> Vec<PathBuf> {
    let is_bundle = |path: &Path| path.extension().is_some_and(|ext| ext == "app");
    let children = |dir: &Path| -> Vec<PathBuf> {
        fs::read_dir(dir)
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default()
    };
    let mut found = Vec::new();
    for folder in app_folders(env) {
        for path in children(&folder) {
            if is_bundle(&path) {
                found.push(path);
                continue;
            }
            let hidden = path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with('.'));
            // A real folder only: a link could lead anywhere.
            if !hidden && path.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
                found.extend(children(&path).into_iter().filter(|p| is_bundle(p)));
            }
        }
    }
    found
}

/// Every app in an applications folder, or one folder down, by name.
///
/// `running` lists the programs running now; an app with one of them inside
/// its bundle is marked as blocked.
pub fn list(env: &Env, running: &[PathBuf]) -> Result<Vec<App>> {
    if !cfg!(target_os = "macos") {
        return Err(Error::NotSupported("uninstall"));
    }
    let mut apps: Vec<App> = bundles(env)
        .iter()
        .filter_map(|path| read_app(path, env, running))
        .collect();
    apps.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(apps)
}

/// Reads one bundle. `None` when `path` is not an app bundle: not a real
/// folder, not named `*.app`, or without an identifier.
fn read_app(path: &Path, env: &Env, running: &[PathBuf]) -> Option<App> {
    let name = path
        .file_name()?
        .to_str()?
        .strip_suffix(".app")?
        .to_string();
    let meta = path.symlink_metadata().ok()?;
    // A link is not the app; the system's own apps appear this way.
    if !meta.is_dir() {
        return None;
    }
    let info = path.join("Contents").join("Info.plist");
    let bundle_id = plist_value(&info, "CFBundleIdentifier")?;
    if !valid_id(&bundle_id) {
        return None;
    }
    let blocked = blocked(path, &bundle_id, &meta, env, running);
    Some(App {
        name,
        version: plist_value(&info, "CFBundleShortVersionString"),
        bundle_id,
        path: path.to_path_buf(),
        blocked,
    })
}

/// An identifier is used to match file names, so it must be one that cannot
/// match too much: several dot-separated parts of plain characters.
fn valid_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    parts.len() >= 2
        && parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
}

/// Why Deskit will not remove this app, if it will not.
fn blocked(
    path: &Path,
    bundle_id: &str,
    meta: &fs::Metadata,
    env: &Env,
    running: &[PathBuf],
) -> Option<String> {
    if bundle_id.starts_with("com.apple.") {
        return Some("is part of macOS".into());
    }
    if running.iter().any(|program| program.starts_with(path)) {
        return Some("is running; quit it first".into());
    }
    if !owned_by_user(meta, env) {
        return Some(
            "was installed for all users and needs an administrator to remove; \
             Deskit does not ask for administrator rights"
                .into(),
        );
    }
    None
}

/// Whether the bundle belongs to the person whose home this is. Moving a
/// folder that belongs to someone else is refused by the system anyway.
#[cfg(unix)]
fn owned_by_user(meta: &fs::Metadata, env: &Env) -> bool {
    use std::os::unix::fs::MetadataExt;
    env.home
        .metadata()
        .is_ok_and(|home| home.uid() == meta.uid())
}

#[cfg(not(unix))]
fn owned_by_user(_meta: &fs::Metadata, _env: &Env) -> bool {
    true
}

/// One value from a property list, read with the system's own tool, which
/// understands both the text and the binary form. `None` if it is not there.
fn plist_value(file: &Path, key: &str) -> Option<String> {
    let output = std::process::Command::new("/usr/bin/plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(file)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!value.is_empty()).then_some(value)
}

/// Finds the one app `query` means: its name, its bundle identifier or its
/// path, ignoring letter case.
pub fn find(query: &str, apps: &[App]) -> Result<App> {
    let wanted = query.trim().trim_end_matches('/').to_lowercase();
    let wanted = wanted.strip_suffix(".app").unwrap_or(&wanted);
    let matches: Vec<&App> = apps
        .iter()
        .filter(|app| {
            app.name.to_lowercase() == wanted
                || app.bundle_id.to_lowercase() == wanted
                || app.path.to_string_lossy().to_lowercase() == format!("{wanted}.app")
        })
        .collect();
    match matches.as_slice() {
        [app] => Ok((*app).clone()),
        [] => Err(Error::NoSuchApp(query.to_string())),
        several => Err(Error::SeveralApps(
            query.to_string(),
            several
                .iter()
                .map(|app| app.path.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
        )),
    }
}

/// Works out what removing `app` would take. Nothing is modified.
///
/// `others` are the other installed apps: an entry that could belong to one
/// of them is not attributed to this one.
pub fn plan(app: &App, others: &[App], env: &Env) -> Plan {
    let mut plan = Plan {
        app: app.clone(),
        total_bytes: 0,
        item_count: 0,
        items: Vec::new(),
        unreadable: Vec::new(),
    };
    let removable = app.blocked.is_none();
    let mut add = |path: PathBuf, what: &'static str, matched: Match, recovery: Recovery| {
        let Ok(meta) = path.symlink_metadata() else {
            return;
        };
        // A link is left alone: what it points to is not ours to judge.
        if meta.file_type().is_symlink() || env.kept(&path).is_some() {
            return;
        }
        plan.items.push(Item {
            bytes: measure(&path).bytes,
            is_dir: meta.is_dir(),
            selected: removable && matched != Match::Name,
            path,
            what,
            matched,
            recovery,
        });
    };

    add(app.path.clone(), "The app", Match::App, Recovery::Download);

    let library = env.home.join("Library");
    for (folder, what) in LEFT_BEHIND {
        let dir = below(&library, folder);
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
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let by_id = match_id(&name, &app.bundle_id, others);
            let by_name = BY_NAME.contains(folder) && *name == app.name;
            let Some(matched) = by_id.or(by_name.then_some(Match::Name)) else {
                continue;
            };
            // Caches and logs come back by themselves; the rest is the
            // person's own data and settings.
            let recovery = match *what {
                "Caches" | "Logs" => Recovery::Automatic,
                _ => Recovery::Never,
            };
            add(entry.path(), what, matched, recovery);
        }
    }

    // The app leads; what it left behind follows, largest first.
    let first_left_behind = plan.items.len().min(1);
    plan.items[first_left_behind..]
        .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    for item in plan.items.iter().filter(|item| item.selected) {
        plan.total_bytes += item.bytes;
        plan.item_count += 1;
    }
    plan
}

impl Plan {
    /// The selected items, the app first, ready to hand to [`execute`].
    pub fn selected_targets(&self) -> Vec<Target> {
        self.items
            .iter()
            .filter(|item| item.selected)
            .map(|item| item.target(&self.app))
            .collect()
    }

    /// Bytes of the selected items that `hold` would free at once, and
    /// bytes it would keep for undo.
    pub fn split(&self, hold: Hold) -> (u64, u64) {
        let (mut freed, mut held) = (0, 0);
        for item in self.items.iter().filter(|item| item.selected) {
            if hold.holds(item.recovery) {
                held += item.bytes;
            } else {
                freed += item.bytes;
            }
        }
        (freed, held)
    }
}

impl Item {
    /// The target for this item. It carries the app's identifier, which
    /// [`execute`] checks the item against before moving it.
    pub fn target(&self, app: &App) -> Target {
        Target {
            rule_id: app.bundle_id.clone(),
            path: self.path.clone(),
            bytes: self.bytes,
            is_dir: self.is_dir,
            recovery: self.recovery,
        }
    }
}

/// Whether `path` is somewhere an uninstall could have taken an item from,
/// judged by the path alone: a bundle in an applications folder or one
/// folder down, or an entry directly inside one of the `~/Library` folders
/// apps file things in. `path` must have links in its parents resolved.
pub(crate) fn location(env: &Env, path: &Path) -> std::result::Result<(), &'static str> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err("not a plain absolute path");
    }
    if path.extension().is_some_and(|ext| ext == "app") {
        let depth = app_folders(env)
            .iter()
            .find_map(|folder| path.strip_prefix(folder).ok())
            .map(|below| below.components().count());
        return match depth {
            Some(1 | 2) => Ok(()),
            _ => Err("not in an applications folder"),
        };
    }
    let library = env.home.join("Library");
    let filed = LEFT_BEHIND
        .iter()
        .any(|(folder, _)| path.parent() == Some(below(&library, folder).as_path()));
    if filed {
        Ok(())
    } else {
        Err("not where apps keep their files")
    }
}

/// Moves `targets` into a new run in `store`. Each target names the app it
/// belongs to by identifier (`rule_id`), and is checked against it again:
///
/// - the bundle must still be that app, removable, and not running;
/// - anything else must be where apps file things, carry that identifier,
///   and its app must already be gone. So if the app could not be moved,
///   its settings and data stay too.
pub fn execute(
    targets: &[Target],
    env: &Env,
    store: &Store,
    hold: Hold,
    now: SystemTime,
) -> Result<Outcome> {
    if !cfg!(target_os = "macos") {
        return Err(Error::NotSupported("uninstall"));
    }
    // Without the process list a running app cannot be told apart, and a
    // running app must not have its bundle taken from under it.
    let running = crate::status::running_programs().ok();
    let installed = list(env, running.as_deref().unwrap_or(&[]))?;
    let ids: HashMap<&Path, &str> = targets
        .iter()
        .map(|target| (target.path.as_path(), target.rule_id.as_str()))
        .collect();

    execute_checked(targets, store, hold, now, &|path| {
        unmoved(path)?;
        location(env, path)?;
        if let Some(reason) = env.kept(path) {
            return Err(reason.into());
        }
        let id = *ids.get(path).ok_or("was not part of the preview")?;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or("has no name")?;

        if name.ends_with(".app") {
            let Some(programs) = &running else {
                return Err("could not check whether it is running".into());
            };
            let app = read_app(path, env, programs).ok_or("is not an app")?;
            if app.bundle_id != id {
                return Err("is not the app that was previewed".into());
            }
            return app.blocked.map_or(Ok(()), Err);
        }

        let still_installed = installed
            .iter()
            .any(|app| app.bundle_id == id && app.path.symlink_metadata().is_ok());
        if still_installed {
            return Err("its app is still installed".into());
        }
        match match_id(&name, id, &installed) {
            Some(_) => Ok(()),
            None => Err("does not carry this app's identifier".into()),
        }
    })
}

/// Whether the entry `name` is filed under `id`, and how surely.
fn match_id(name: &str, id: &str, others: &[App]) -> Option<Match> {
    let (name_lower, id_lower) = (name.to_lowercase(), id.to_lowercase());
    if name_lower == id_lower {
        return Some(Match::Id);
    }
    // `<id>.plist`, `<id>.savedState`, `<id>.binarycookies`: one extension.
    if let Some(rest) = name_lower.strip_prefix(&format!("{id_lower}.")) {
        // Something longer may be another app whose identifier merely
        // starts the same way, so it must not be one that is installed, and
        // the identifier must be specific enough to have a namespace.
        let claimed = others.iter().any(|other| {
            let other_id = other.bundle_id.to_lowercase();
            other_id != id_lower
                && (name_lower == other_id || name_lower.starts_with(&format!("{other_id}.")))
        });
        if claimed {
            return None;
        }
        if !rest.contains('.') && FILE_ENDINGS.contains(&rest) {
            return Some(Match::Id);
        }
        return (id.split('.').count() >= 3).then_some(Match::IdRelated);
    }
    // `<TEAM>.<id>`: a group container, prefixed by the developer's team.
    if let Some(team) = name_lower.strip_suffix(&format!(".{id_lower}")) {
        let is_team = team.len() == 10 && team.chars().all(|c| c.is_ascii_alphanumeric());
        return is_team.then_some(Match::IdRelated);
    }
    None
}

/// Endings macOS adds to an identifier when it names a single file by it.
const FILE_ENDINGS: &[&str] = &["plist", "savedstate", "binarycookies"];

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    struct Home {
        _dir: tempfile::TempDir,
        path: PathBuf,
    }

    impl Home {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = real_path(dir.path()).unwrap();
            fs::create_dir_all(path.join("SystemApps")).unwrap();
            Self { _dir: dir, path }
        }

        fn env(&self) -> Env {
            Env::new(&self.path).with_var("APPLICATIONS", self.path.join("SystemApps"))
        }

        fn file(&self, relative: &str, len: usize) -> PathBuf {
            let path = self.path.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, vec![1u8; len]).unwrap();
            path
        }

        /// An app bundle with a text property list.
        fn app(&self, folder: &str, name: &str, id: &str) -> PathBuf {
            let bundle = self.path.join(folder).join(format!("{name}.app"));
            fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
            fs::write(bundle.join("Contents/MacOS").join(name), vec![1u8; 50_000]).unwrap();
            fs::write(
                bundle.join("Contents/Info.plist"),
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{id}</string>
<key>CFBundleShortVersionString</key><string>2.5</string>
</dict></plist>"#
                ),
            )
            .unwrap();
            bundle
        }

        fn apps(&self) -> Vec<App> {
            list(&self.env(), &[]).unwrap()
        }
    }

    fn relative(home: &Home, path: &Path) -> String {
        path.strip_prefix(&home.path)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn lists_real_bundles_from_both_folders_and_says_what_is_blocked() {
        let home = Home::new();
        let chat = home.app("SystemApps", "Chat", "com.example.chat");
        home.app("Applications", "notes", "org.sample.Notes");
        home.app("SystemApps", "Safari", "com.apple.Safari");
        // Not apps: no identifier, a plain folder, a link. A bundle one
        // folder down is one.
        fs::create_dir_all(home.path.join("SystemApps/Broken.app/Contents")).unwrap();
        fs::create_dir_all(home.path.join("SystemApps/Utilities")).unwrap();
        home.app("SystemApps/Utilities", "Nested", "com.example.nested");
        std::os::unix::fs::symlink(&chat, home.path.join("SystemApps/Linked.app")).unwrap();

        let running = [chat.join("Contents/MacOS/Chat")];
        let apps = list(&home.env(), &running).unwrap();

        let seen: Vec<(&str, &str, Option<&str>)> = apps
            .iter()
            .map(|app| {
                (
                    app.name.as_str(),
                    app.bundle_id.as_str(),
                    app.blocked.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                (
                    "Chat",
                    "com.example.chat",
                    Some("is running; quit it first")
                ),
                ("Nested", "com.example.nested", None),
                ("notes", "org.sample.Notes", None),
                ("Safari", "com.apple.Safari", Some("is part of macOS")),
            ]
        );
        assert_eq!(apps[0].version.as_deref(), Some("2.5"));
        assert_eq!(apps[0].path, chat);
    }

    #[test]
    fn finds_an_app_by_name_identifier_or_path() {
        let home = Home::new();
        let chat = home.app("SystemApps", "Chat", "com.example.chat");
        home.app("Applications", "Chat", "org.other.chat");
        home.app("SystemApps", "Notes", "org.sample.Notes");
        let apps = home.apps();

        for query in ["notes", "Notes.app", "ORG.SAMPLE.NOTES", " Notes "] {
            assert_eq!(find(query, &apps).unwrap().name, "Notes", "{query}");
        }
        assert_eq!(find("com.example.chat", &apps).unwrap().path, chat);
        assert_eq!(find(&chat.to_string_lossy(), &apps).unwrap().path, chat);
        assert!(matches!(find("chat", &apps), Err(Error::SeveralApps(..))));
        for missing in ["", "not", "Note", "com.example"] {
            assert!(
                matches!(find(missing, &apps), Err(Error::NoSuchApp(_))),
                "{missing}"
            );
        }
    }

    #[test]
    fn plan_takes_the_app_and_only_what_carries_its_identifier() {
        let home = Home::new();
        home.app("SystemApps", "Chat", "com.example.chat");
        home.app("SystemApps", "Chat Pro", "com.example.chat.pro");
        home.app("SystemApps", "Mail", "com.example.mail");
        for (path, len) in [
            ("Library/Preferences/com.example.chat.plist", 100),
            ("Library/Caches/com.example.chat/data", 90_000),
            ("Library/Containers/com.example.chat/Data/db", 40_000),
            ("Library/Containers/com.example.chat.ShareExtension/x", 10),
            ("Library/Group Containers/ABCDE12345.com.example.chat/x", 10),
            ("Library/HTTPStorages/com.example.chat.binarycookies", 10),
            (
                "Library/Saved Application State/com.example.chat.savedState/w",
                10,
            ),
            ("Library/LaunchAgents/com.example.chat.helper.plist", 10),
            // Filed by name: shown, never selected.
            ("Library/Application Support/Chat/history.db", 70_000),
            // Another installed app's, a different vendor's, a near miss,
            // a wrong team prefix, and a folder that is not searched.
            ("Library/Preferences/com.example.chat.pro.plist", 10),
            ("Library/Caches/com.example.chat.pro.helper/x", 10),
            ("Library/Preferences/com.example.mail.plist", 10),
            ("Library/Preferences/com.example.chatty.plist", 10),
            ("Library/Preferences/org.com.example.chat.plist", 10),
            ("Library/Group Containers/group.com.example.chat/x", 10),
            ("Library/Caches/Chat/x", 10),
            ("Library/Mail/com.example.chat/x", 10),
            ("Library/Keychains/com.example.chat.keychain", 10),
            ("Documents/com.example.chat/notes.txt", 10),
        ] {
            home.file(path, len);
        }
        let apps = home.apps();
        let chat = find("com.example.chat", &apps).unwrap();
        let before = fs::read_dir(home.path.join("Library/Preferences"))
            .unwrap()
            .count();

        let plan = plan(&chat, &apps, &home.env());

        let found: Vec<(String, &str, Match, bool)> = plan
            .items
            .iter()
            .map(|i| (relative(&home, &i.path), i.what, i.matched, i.selected))
            .collect();
        assert_eq!(
            found[0],
            (
                "SystemApps/Chat.app".to_string(),
                "The app",
                Match::App,
                true
            )
        );
        let mut rest = found[1..].to_vec();
        rest.sort_by(|a, b| a.0.cmp(&b.0));
        let s = |text: &str| text.to_string();
        assert_eq!(
            rest,
            [
                (
                    s("Library/Application Support/Chat"),
                    "App data",
                    Match::Name,
                    false
                ),
                (
                    s("Library/Caches/com.example.chat"),
                    "Caches",
                    Match::Id,
                    true
                ),
                (
                    s("Library/Containers/com.example.chat"),
                    "App data (sandbox)",
                    Match::Id,
                    true
                ),
                (
                    s("Library/Containers/com.example.chat.ShareExtension"),
                    "App data (sandbox)",
                    Match::IdRelated,
                    true
                ),
                (
                    s("Library/Group Containers/ABCDE12345.com.example.chat"),
                    "Shared app data",
                    Match::IdRelated,
                    true
                ),
                (
                    s("Library/HTTPStorages/com.example.chat.binarycookies"),
                    "Web data",
                    Match::Id,
                    true
                ),
                (
                    s("Library/LaunchAgents/com.example.chat.helper.plist"),
                    "Background helper",
                    Match::IdRelated,
                    true
                ),
                (
                    s("Library/Preferences/com.example.chat.plist"),
                    "Settings",
                    Match::Id,
                    true
                ),
                (
                    s("Library/Saved Application State/com.example.chat.savedState"),
                    "Window state",
                    Match::Id,
                    true
                ),
            ]
        );
        // Largest left-behind item comes right after the app.
        assert_eq!(found[1].0, "Library/Caches/com.example.chat");
        assert_eq!(plan.item_count, 9);
        assert_eq!(
            plan.total_bytes,
            plan.items
                .iter()
                .filter(|i| i.selected)
                .map(|i| i.bytes)
                .sum::<u64>()
        );
        let cache = plan.items.iter().find(|i| i.what == "Caches").unwrap();
        assert_eq!(cache.recovery, Recovery::Automatic);
        assert_eq!(plan.items[0].recovery, Recovery::Download);
        // Planning changes nothing.
        assert_eq!(
            fs::read_dir(home.path.join("Library/Preferences"))
                .unwrap()
                .count(),
            before
        );
    }

    fn store(home: &Home) -> Store {
        Store::for_env(&home.env())
    }

    #[test]
    fn apps_one_folder_down_are_listed_but_no_deeper() {
        let home = Home::new();
        home.app("SystemApps/Utilities", "Tool", "com.example.tool");
        home.app("SystemApps/Suite/Extras", "Deep", "com.example.deep");
        home.app("SystemApps/.hidden", "Hidden", "com.example.hidden");
        home.app("Applications/Games", "Play", "org.sample.play");
        fs::create_dir_all(home.path.join("Elsewhere")).unwrap();
        home.app("Elsewhere", "Far", "com.example.far");
        std::os::unix::fs::symlink(
            home.path.join("Elsewhere"),
            home.path.join("SystemApps/Linked"),
        )
        .unwrap();

        let names: Vec<String> = home.apps().into_iter().map(|app| app.name).collect();
        assert_eq!(names, ["Play", "Tool"]);

        let env = home.env();
        for (path, ok) in [
            ("SystemApps/Chat.app", true),
            ("SystemApps/Utilities/Tool.app", true),
            ("Applications/Chat.app", true),
            ("SystemApps/a/b/Deep.app", false),
            ("Elsewhere/Far.app", false),
            ("Documents/Chat.app", false),
            ("Library/Preferences/com.example.chat.plist", true),
            (
                "Library/Preferences/ByHost/com.example.chat.ShipIt.plist",
                true,
            ),
            ("Library/Containers/com.example.chat", true),
            ("Library/Containers/com.example.chat/Data", false),
            ("Library/Mail/com.example.chat", false),
            ("Library/Preferences", false),
            ("Documents/com.example.chat", false),
        ] {
            assert_eq!(location(&env, &home.path.join(path)).is_ok(), ok, "{path}");
        }
        assert!(location(&env, Path::new("relative/Chat.app")).is_err());
    }

    #[test]
    fn uninstall_holds_the_app_with_its_data_and_undo_returns_both() {
        let home = Home::new();
        let bundle = home.app("SystemApps", "Chat", "com.example.chat");
        let settings = home.file("Library/Preferences/com.example.chat.plist", 100);
        let cache = home.file("Library/Caches/com.example.chat/data", 9_000);
        let by_name = home.file("Library/Application Support/Chat/history.db", 100);
        let other = home.file("Library/Preferences/com.example.mail.plist", 100);
        let apps = home.apps();
        let plan = plan(&apps[0], &apps, &home.env());
        let (freed, held) = plan.split(Hold::Costly);
        assert!(freed > 0 && held > 0);
        let targets = plan.selected_targets();
        assert_eq!(targets[0].path, bundle);
        assert!(targets.iter().all(|t| t.rule_id == "com.example.chat"));

        let outcome = execute(
            &targets,
            &home.env(),
            &store(&home),
            Hold::Costly,
            SystemTime::now(),
        )
        .unwrap();

        assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
        // The app and its settings are held; the cache is simply gone.
        assert_eq!(
            (outcome.moved_count, outcome.held_count, outcome.freed_count),
            (3, 2, 1)
        );
        assert!(!bundle.exists() && !settings.exists() && !cache.exists());
        assert!(by_name.exists() && other.exists());

        let restored = crate::held::restore(None, &home.env(), &store(&home)).unwrap();
        assert_eq!(restored.restored_count, 2);
        assert!(restored.kept.is_empty());
        assert!(bundle.join("Contents/Info.plist").exists() && settings.exists());
        assert!(!cache.exists());
    }

    #[test]
    fn execute_refuses_anything_that_is_not_this_apps() {
        let home = Home::new();
        let chat = home.app("SystemApps", "Chat", "com.example.chat");
        let mail = home.app("SystemApps", "Mail", "com.example.mail");
        let apple = home.app("SystemApps", "Safari", "com.apple.Safari");
        let thesis = home.file("Documents/thesis.txt", 100);
        let mail_settings = home.file("Library/Preferences/com.example.mail.plist", 100);
        let chat_settings = home.file("Library/Preferences/com.example.chat.plist", 100);
        let unrelated = home.file("Library/Preferences/org.someone.else.plist", 100);
        let mail_data = home.file("Library/Mail/com.example.chat/x", 100);
        let target = |path: &Path, id: &str| Target {
            rule_id: id.into(),
            path: path.to_path_buf(),
            bytes: 1,
            is_dir: path.is_dir(),
            recovery: Recovery::Automatic,
        };
        let targets = [
            // Left-behind items while the app itself stays installed.
            target(&chat_settings, "com.example.chat"),
            // Another app's bundle and files, passed off under this app's id.
            target(&mail, "com.example.chat"),
            target(&mail_settings, "com.example.chat"),
            target(&unrelated, "com.example.chat"),
            // Outside the places an uninstall may reach at all.
            target(&thesis, "com.example.chat"),
            target(mail_data.parent().unwrap(), "com.example.chat"),
            target(&home.path.join("Library/Preferences"), "com.example.chat"),
            // Part of the system.
            target(&apple, "com.apple.Safari"),
        ];

        let outcome = execute(
            &targets,
            &home.env(),
            &store(&home),
            Hold::Nothing,
            SystemTime::now(),
        )
        .unwrap();

        let reasons: Vec<&str> = outcome.failed.iter().map(|f| f.reason.as_str()).collect();
        assert_eq!(
            reasons,
            [
                "its app is still installed",
                "is not the app that was previewed",
                "its app is still installed",
                "its app is still installed",
                "not where apps keep their files",
                "not where apps keep their files",
                "not where apps keep their files",
                "is part of macOS",
            ]
        );
        assert_eq!(outcome.moved_count, 0);
        for kept in [
            &chat,
            &mail,
            &apple,
            &thesis,
            &mail_settings,
            &chat_settings,
            &unrelated,
        ] {
            assert!(kept.exists(), "{}", kept.display());
        }

        // With the app gone, only names carrying its identifier may follow.
        let targets = [
            target(&chat, "com.example.chat"),
            target(&mail_settings, "com.example.chat"),
            target(&unrelated, "com.example.chat"),
            target(&chat_settings, "com.example.chat"),
        ];
        let outcome = execute(
            &targets,
            &home.env(),
            &store(&home),
            Hold::Everything,
            SystemTime::now(),
        )
        .unwrap();
        let reasons: Vec<&str> = outcome.failed.iter().map(|f| f.reason.as_str()).collect();
        assert_eq!(
            reasons,
            [
                "does not carry this app's identifier",
                "does not carry this app's identifier"
            ]
        );
        assert_eq!(outcome.moved_count, 2);
        assert!(!chat.exists() && !chat_settings.exists());
        assert!(mail_settings.exists() && unrelated.exists());
    }

    #[test]
    fn a_blocked_app_gets_a_plan_with_nothing_selected() {
        let home = Home::new();
        home.app("SystemApps", "Safari", "com.apple.Safari");
        home.file("Library/Preferences/com.apple.Safari.plist", 10);
        let apps = home.apps();
        let plan = plan(&apps[0], &apps, &home.env());
        assert_eq!(plan.app.blocked.as_deref(), Some("is part of macOS"));
        assert_eq!(plan.items.len(), 2);
        assert!(plan.items.iter().all(|item| !item.selected));
        assert_eq!((plan.item_count, plan.total_bytes), (0, 0));
    }

    #[test]
    fn the_keep_list_and_links_are_left_out() {
        let home = Home::new();
        home.app("SystemApps", "Chat", "com.example.chat");
        home.file("Library/Preferences/com.example.chat.plist", 10);
        home.file("Library/Caches/com.example.chat/x", 10);
        home.file("Documents/real/x", 10);
        std::os::unix::fs::symlink(
            home.path.join("Documents/real"),
            home.path
                .join("Library/Containers")
                .join("com.example.chat"),
        )
        .unwrap_or_else(|_| {
            fs::create_dir_all(home.path.join("Library/Containers")).unwrap();
            std::os::unix::fs::symlink(
                home.path.join("Documents/real"),
                home.path.join("Library/Containers/com.example.chat"),
            )
            .unwrap();
        });
        let env = home
            .env()
            .with_keep([home.path.join("Library/Caches/com.example.chat")]);
        let apps = list(&env, &[]).unwrap();

        let plan = plan(&apps[0], &apps, &env);

        let paths: Vec<String> = plan
            .items
            .iter()
            .map(|i| relative(&home, &i.path))
            .collect();
        assert_eq!(
            paths,
            [
                "SystemApps/Chat.app",
                "Library/Preferences/com.example.chat.plist"
            ]
        );
    }

    #[test]
    fn identifiers_only_match_names_that_are_theirs() {
        let other = |id: &str| App {
            name: "Other".into(),
            bundle_id: id.into(),
            version: None,
            path: PathBuf::from("/Applications/Other.app"),
            blocked: None,
        };
        let others = [other("com.example.chat.pro")];
        let id = "com.example.chat";
        for (name, expected) in [
            ("com.example.chat", Some(Match::Id)),
            ("COM.Example.Chat", Some(Match::Id)),
            ("com.example.chat.plist", Some(Match::Id)),
            ("com.example.chat.savedState", Some(Match::Id)),
            ("com.example.chat.helper", Some(Match::IdRelated)),
            ("com.example.chat.helper.plist", Some(Match::IdRelated)),
            ("ABCDE12345.com.example.chat", Some(Match::IdRelated)),
            ("com.example.chat.pro", None),
            ("com.example.chat.pro.plist", None),
            ("com.example.chatty", None),
            ("com.example", None),
            ("xcom.example.chat", None),
            ("group.com.example.chat", None),
            ("ABCDE1234.com.example.chat", None),
            ("ABCDE-2345.com.example.chat", None),
            ("", None),
        ] {
            assert_eq!(match_id(name, id, &others), expected, "{name}");
        }
        // A two-part identifier is a whole vendor: only exact names count.
        assert_eq!(
            match_id("com.vendor.plist", "com.vendor", &[]),
            Some(Match::Id)
        );
        assert_eq!(match_id("com.vendor.otherapp", "com.vendor", &[]), None);

        for (id, ok) in [
            ("com.example.chat", true),
            ("org.sample-app.Notes_2", true),
            ("chat", false),
            ("com..chat", false),
            ("com.example.*", false),
            ("com.example/chat", false),
            ("", false),
        ] {
            assert_eq!(valid_id(id), ok, "{id}");
        }
    }
}
