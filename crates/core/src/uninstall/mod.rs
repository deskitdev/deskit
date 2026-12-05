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
//! An app that belongs to another account, root included, cannot be moved by
//! the person running this, so it is listed as blocked. When that is its one
//! obstacle it is marked [`App::needs_admin`], and a caller that makes the
//! bundle the person's first may plan it with [`Owner::Any`]. [`execute`]
//! does not take that on trust: it refuses any bundle that is not the
//! person's at the moment it would move it.
//!
//! Several apps can be removed in one go ([`plan_several`]). Each is planned
//! exactly as it would be alone, with every other installed app counted as
//! installed, the ones leaving with it included. So nothing is attributed to
//! one app more loosely because another is going too.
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
use crate::held::{Hold, Outcome, Recovery, Store, Target, execute_checked, owner_of, unmoved};
use crate::plist;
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
    /// The app's one obstacle is that its bundle belongs to another account,
    /// such as root for an app installed for all users. `blocked` is set as
    /// well. False for an app of macOS or a running app, whoever owns it.
    pub needs_admin: bool,
}

/// Whose bundles a plan may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// Only bundles that belong to the person: [`plan`] and [`plan_several`].
    Mine,
    /// Also a bundle whose one obstacle is its owner ([`App::needs_admin`]),
    /// planned as if it were the person's. It is for a caller that makes the
    /// bundle the person's before [`execute`], which refuses it otherwise.
    Any,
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
    let bundle_id = plist::value(&info, "CFBundleIdentifier")?;
    if !valid_id(&bundle_id) {
        return None;
    }
    let (blocked, needs_admin) = match obstacle(path, &bundle_id, &meta, env, running) {
        Some(Obstacle::Owner) => (Some(OWNER_REASON.to_string()), true),
        Some(Obstacle::Other(reason)) => (Some(reason.to_string()), false),
        None => (None, false),
    };
    Some(App {
        name,
        version: plist::value(&info, "CFBundleShortVersionString"),
        bundle_id,
        path: path.to_path_buf(),
        blocked,
        needs_admin,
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

/// The reason given for an app whose owner is its one obstacle. What to do
/// about that is the caller's to say, so the reason does not.
const OWNER_REASON: &str = "was installed for all users and needs an administrator to remove";

/// What stands in the way of removing an app.
enum Obstacle {
    /// The bundle belongs to another account, and nothing else is in the way.
    Owner,
    /// Anything else, which no one may lift here.
    Other(&'static str),
}

/// Why Deskit will not remove this app, if it will not. The checks run in
/// this order so that [`Obstacle::Owner`] is only ever the one obstacle.
fn obstacle(
    path: &Path,
    bundle_id: &str,
    meta: &fs::Metadata,
    env: &Env,
    running: &[PathBuf],
) -> Option<Obstacle> {
    if bundle_id.starts_with("com.apple.") {
        return Some(Obstacle::Other("is part of macOS"));
    }
    if running.iter().any(|program| program.starts_with(path)) {
        return Some(Obstacle::Other("is running; quit it first"));
    }
    if !owned_by_user(path, meta, env) {
        return Some(Obstacle::Owner);
    }
    None
}

/// Whether the bundle belongs to the person whose home this is. Moving a
/// folder that belongs to someone else is refused by the system anyway.
/// A system without owners has nothing to refuse.
fn owned_by_user(path: &Path, meta: &fs::Metadata, env: &Env) -> bool {
    let Some(owner) = owner_of(path, meta) else {
        return true;
    };
    let home = env.home.metadata().ok();
    home.and_then(|home| owner_of(&env.home, &home)) == Some(owner)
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

/// Finds the app each of `queries` means, as [`find`] does, in the order
/// given. An app named twice, by its name and its path say, is taken once.
///
/// Every query has to lead to exactly one app. If any does not, nothing is
/// returned and the error says which, all of them at once.
pub fn find_all(queries: &[String], apps: &[App]) -> Result<Vec<App>> {
    let mut found: Vec<App> = Vec::new();
    let mut problems: Vec<Error> = Vec::new();
    for query in queries {
        match find(query, apps) {
            Ok(app) if found.iter().any(|known| known.path == app.path) => {}
            Ok(app) => found.push(app),
            Err(error) => problems.push(error),
        }
    }
    if problems.len() > 1 {
        let all: Vec<String> = problems.iter().map(Error::to_string).collect();
        return Err(Error::Apps(all.join("; ")));
    }
    match problems.pop() {
        Some(error) => Err(error),
        None => Ok(found),
    }
}

/// What removing several apps in one go would take.
#[derive(Debug, Clone, Serialize)]
pub struct Several {
    /// Space the selected items of every app take together.
    pub total_bytes: u64,
    /// Number of selected items across every app.
    pub item_count: u64,
    /// One plan per app, in the order the apps were named.
    pub apps: Vec<Plan>,
}

/// Plans the removal of each of `chosen`, each exactly as [`plan`] would on
/// its own. `all` is every installed app, the chosen ones among them: an
/// entry that could belong to another app is not attributed to this one
/// just because that other app is being removed as well.
pub fn plan_several(chosen: &[App], all: &[App], env: &Env) -> Several {
    plan_several_for(chosen, all, env, Owner::Mine)
}

/// [`plan_several`], with `owner` saying whose bundles may be taken. With
/// [`Owner::Mine`] it is [`plan_several`]; with [`Owner::Any`] an app that
/// [needs an administrator](App::needs_admin) is planned like any other.
pub fn plan_several_for(chosen: &[App], all: &[App], env: &Env, owner: Owner) -> Several {
    let mut plans: Vec<Plan> = chosen
        .iter()
        .map(|app| plan_for(app, all, env, owner))
        .collect();

    // An entry two different apps both lay claim to belongs to neither for
    // certain, so it stays. The rules above should never produce one; this
    // holds even if they are loosened by mistake.
    let mut owners: HashMap<PathBuf, Vec<String>> = HashMap::new();
    for plan in &plans {
        for item in plan.items.iter().filter(|item| item.selected) {
            let ids = owners.entry(item.path.clone()).or_default();
            if !ids.contains(&plan.app.bundle_id) {
                ids.push(plan.app.bundle_id.clone());
            }
        }
    }
    // Two copies of one app share their data, which is listed under both.
    // It is counted, and taken, once: under the copy named last, since it
    // can only go when no copy is left.
    let last_of: HashMap<&str, usize> = plans
        .iter()
        .enumerate()
        .map(|(index, plan)| (plan.app.bundle_id.as_str(), index))
        .collect();
    let last_of: Vec<bool> = plans
        .iter()
        .enumerate()
        .map(|(index, plan)| last_of[plan.app.bundle_id.as_str()] == index)
        .collect();
    for (plan, last) in plans.iter_mut().zip(last_of) {
        let (mut bytes, mut count) = (0, 0);
        for item in &mut plan.items {
            let contested = owners.get(&item.path).is_some_and(|ids| ids.len() > 1);
            let repeated = item.matched != Match::App && !last;
            if item.selected && (contested || repeated) {
                log::debug!(
                    "uninstall: {} left out of {}: {}",
                    item.path.display(),
                    plan.app.name,
                    if contested {
                        "two apps being removed both match it"
                    } else {
                        "listed under another copy of the same app"
                    }
                );
                item.selected = false;
            }
            if item.selected {
                bytes += item.bytes;
                count += 1;
            }
        }
        (plan.total_bytes, plan.item_count) = (bytes, count);
    }

    Several {
        total_bytes: plans.iter().map(|plan| plan.total_bytes).sum(),
        item_count: plans.iter().map(|plan| plan.item_count).sum(),
        apps: plans,
    }
}

impl Several {
    /// The selected items of every app, ready to hand to [`execute`]: every
    /// app bundle first, then what the apps left behind. An app's data only
    /// goes once the app has, and with two copies of one app that means
    /// once both have.
    pub fn selected_targets(&self) -> Vec<Target> {
        let of = |bundles: bool| {
            self.apps.iter().flat_map(move |plan| {
                plan.items
                    .iter()
                    .filter(move |item| item.selected && (item.matched == Match::App) == bundles)
                    .map(|item| item.target(&plan.app))
            })
        };
        of(true).chain(of(false)).collect()
    }

    /// Bytes of the selected items that `hold` would free at once, and
    /// bytes it would keep for undo.
    pub fn split(&self, hold: Hold) -> (u64, u64) {
        self.apps
            .iter()
            .map(|plan| plan.split(hold))
            .fold((0, 0), |sum, part| (sum.0 + part.0, sum.1 + part.1))
    }

    /// The apps among these that cannot be removed, each with the reason.
    /// An app planned with [`Owner::Any`] despite its owner is not one.
    pub fn blocked(&self) -> Vec<(&App, &str)> {
        self.apps
            .iter()
            .filter(|plan| !plan.takes_the_app())
            .filter_map(|plan| Some((&plan.app, plan.app.blocked.as_deref()?)))
            .collect()
    }
}

/// Works out what removing `app` would take. Nothing is modified.
///
/// `others` are the other installed apps: an entry that could belong to one
/// of them is not attributed to this one.
pub fn plan(app: &App, others: &[App], env: &Env) -> Plan {
    plan_for(app, others, env, Owner::Mine)
}

/// [`plan`], with `owner` saying whose bundles may be taken. With
/// [`Owner::Any`] an app that [needs an administrator](App::needs_admin) is
/// planned as removable, its files selected as for any app; an app blocked
/// for any other reason still has nothing selected.
pub fn plan_for(app: &App, others: &[App], env: &Env, owner: Owner) -> Plan {
    let mut plan = Plan {
        app: app.clone(),
        total_bytes: 0,
        item_count: 0,
        items: Vec::new(),
        unreadable: Vec::new(),
    };
    let removable = app.blocked.is_none() || (owner == Owner::Any && app.needs_admin);
    log::debug!(
        "uninstall: planning {} ({}) at {}; blocked: {:?}; needs an administrator: {}; \
         planned as removable: {removable}",
        app.name,
        app.bundle_id,
        app.path.display(),
        app.blocked,
        app.needs_admin
    );
    let mut add = |path: PathBuf, what: &'static str, matched: Match, recovery: Recovery| {
        let Ok(meta) = path.symlink_metadata() else {
            return;
        };
        // A link is left alone: what it points to is not ours to judge.
        if meta.file_type().is_symlink() || env.kept(&path).is_some() {
            log::debug!(
                "uninstall: {} left: {}",
                path.display(),
                env.kept(&path).unwrap_or("is a symbolic link")
            );
            return;
        }
        log::debug!(
            "uninstall: {} found under {what}, matched by {matched:?}",
            path.display()
        );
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
    /// Whether the app's bundle is among what is selected.
    fn takes_the_app(&self) -> bool {
        self.items
            .iter()
            .any(|item| item.matched == Match::App && item.selected)
    }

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
    fn several_apps_are_each_found_or_none_are() {
        let home = Home::new();
        let chat = home.app("SystemApps", "Chat", "com.example.chat");
        home.app("Applications", "Chat", "org.other.chat");
        home.app("SystemApps", "Notes", "org.sample.Notes");
        home.app("SystemApps", "Mail", "com.example.mail");
        let apps = home.apps();
        let queries =
            |list: &[&str]| -> Vec<String> { list.iter().map(|q| q.to_string()).collect() };

        let found = find_all(&queries(&["notes", "com.example.chat", "Mail.app"]), &apps).unwrap();
        let names: Vec<&str> = found.iter().map(|app| app.name.as_str()).collect();
        assert_eq!(names, ["Notes", "Chat", "Mail"]);
        assert_eq!(found[1].path, chat);
        // The same app named three ways is one app.
        let chat_path = chat.to_string_lossy().into_owned();
        let once = find_all(
            &queries(&["com.example.chat", &chat_path, "Notes", "notes"]),
            &apps,
        );
        assert_eq!(once.unwrap().len(), 2);
        assert!(find_all(&[], &apps).unwrap().is_empty());

        // One that cannot be found or told apart stops all of them.
        assert!(matches!(
            find_all(&queries(&["notes", "nothing"]), &apps),
            Err(Error::NoSuchApp(name)) if name == "nothing"
        ));
        assert!(matches!(
            find_all(&queries(&["chat", "notes"]), &apps),
            Err(Error::SeveralApps(..))
        ));
        let both = find_all(&queries(&["nothing", "notes", "chat"]), &apps).unwrap_err();
        let text = both.to_string();
        assert!(matches!(both, Error::Apps(_)));
        assert!(
            text.contains("no app named `nothing`")
                && text.contains("`chat` matches more than one"),
            "{text}"
        );
    }

    #[test]
    fn several_apps_are_planned_each_as_it_would_be_alone() {
        let home = Home::new();
        // One identifier is the start of the other.
        let suite = home.app("SystemApps", "Suite", "com.example.suite");
        let editor = home.app("SystemApps", "Editor", "com.example.suite.editor");
        let notes = home.app("SystemApps", "Notes", "org.sample.notes");
        home.app("SystemApps", "Mail", "com.example.mail");
        for (path, len) in [
            ("Library/Preferences/com.example.suite.plist", 100),
            ("Library/Caches/com.example.suite/data", 9_000),
            ("Library/Containers/com.example.suite.helper/x", 10),
            ("Library/Preferences/com.example.suite.editor.plist", 200),
            (
                "Library/Application Support/com.example.suite.editor.agent/x",
                10,
            ),
            ("Library/Application Support/Suite/projects.db", 500),
            ("Library/Preferences/org.sample.notes.plist", 300),
            ("Library/Preferences/com.example.mail.plist", 10),
            ("Library/Preferences/com.example.suiteplus.plist", 10),
        ] {
            home.file(path, len);
        }
        let apps = home.apps();
        let env = home.env();
        let named = ["Suite".to_string(), "Editor".into(), "Notes".into()];
        let chosen = find_all(&named, &apps).unwrap();

        let several = plan_several(&chosen, &apps, &env);

        // The same items, selected the same way, as three separate plans.
        for (together, app) in several.apps.iter().zip(&chosen) {
            let alone = plan(app, &apps, &env);
            let seen = |plan: &Plan| -> Vec<(PathBuf, Match, bool)> {
                plan.items
                    .iter()
                    .map(|item| (item.path.clone(), item.matched, item.selected))
                    .collect()
            };
            assert_eq!(seen(together), seen(&alone), "{}", app.name);
            assert_eq!(together.total_bytes, alone.total_bytes);
        }
        let selected = |plan: &Plan| -> Vec<String> {
            let mut paths: Vec<String> = plan
                .items
                .iter()
                .filter(|item| item.selected)
                .map(|item| relative(&home, &item.path))
                .collect();
            paths.sort();
            paths
        };
        assert_eq!(
            selected(&several.apps[0]),
            [
                "Library/Caches/com.example.suite",
                "Library/Containers/com.example.suite.helper",
                "Library/Preferences/com.example.suite.plist",
                "SystemApps/Suite.app",
            ]
        );
        // What is named `com.example.suite.editor…` could be either app's,
        // so alone neither takes it. Going together does not change that.
        assert_eq!(selected(&several.apps[1]), ["SystemApps/Editor.app"]);
        assert_eq!(
            selected(&several.apps[2]),
            [
                "Library/Preferences/org.sample.notes.plist",
                "SystemApps/Notes.app"
            ]
        );
        assert_eq!(several.item_count, 7);
        assert_eq!(
            several.total_bytes,
            several
                .apps
                .iter()
                .map(|plan| plan.total_bytes)
                .sum::<u64>()
        );
        let (freed, held) = several.split(Hold::Costly);
        assert_eq!(freed + held, several.total_bytes);
        assert!(several.blocked().is_empty());

        // Every bundle leads, each item under its own app's identifier.
        let targets = several.selected_targets();
        assert_eq!(targets.len(), 7);
        let bundles: Vec<&PathBuf> = targets[..3].iter().map(|t| &t.path).collect();
        assert_eq!(bundles, [&suite, &editor, &notes]);
        assert_eq!(targets[1].rule_id, "com.example.suite.editor");
        assert_eq!(targets[2].rule_id, "org.sample.notes");
        let ids: Vec<&str> = targets[3..].iter().map(|t| t.rule_id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "com.example.suite",
                "com.example.suite",
                "com.example.suite",
                "org.sample.notes"
            ]
        );

        // One run holds all three, and one undo brings all three back.
        let now = SystemTime::now();
        let outcome = execute(&targets, &env, &store(&home), Hold::Costly, now).unwrap();
        assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
        assert_eq!((outcome.moved_count, outcome.freed_count), (7, 1));
        assert!(!suite.exists() && !editor.exists() && !notes.exists());
        for left in [
            "Library/Application Support/Suite/projects.db",
            "Library/Preferences/com.example.suite.editor.plist",
            "Library/Application Support/com.example.suite.editor.agent/x",
            "Library/Preferences/com.example.mail.plist",
            "Library/Preferences/com.example.suiteplus.plist",
        ] {
            assert!(home.path.join(left).exists(), "{left}");
        }
        assert_eq!(store(&home).history().unwrap().len(), 1);

        let restored = crate::held::restore(None, &env, &store(&home)).unwrap();
        assert_eq!(restored.restored_count, 6);
        assert!(restored.kept.is_empty());
        for back in [&suite, &editor, &notes] {
            assert!(back.join("Contents/Info.plist").exists());
        }
        assert!(
            home.path
                .join("Library/Preferences/org.sample.notes.plist")
                .exists()
        );
    }

    #[test]
    fn removing_two_apps_together_lets_neither_take_what_is_the_others() {
        let home = Home::new();
        let suite = home.app("SystemApps", "Suite", "com.example.suite");
        let editor = home.app("SystemApps", "Editor", "com.example.suite.editor");
        let notes = home.app("SystemApps", "Notes", "org.sample.notes");
        let editor_settings = home.file("Library/Preferences/com.example.suite.editor.plist", 10);
        let editor_agent = home.file(
            "Library/Application Support/com.example.suite.editor.agent/x",
            10,
        );
        let suite_settings = home.file("Library/Preferences/com.example.suite.plist", 10);
        let notes_settings = home.file("Library/Preferences/org.sample.notes.plist", 10);
        let agent = editor_agent.parent().unwrap().to_path_buf();
        let target = |path: &Path, id: &str| Target {
            rule_id: id.into(),
            path: path.to_path_buf(),
            bytes: 1,
            is_dir: path.is_dir(),
            recovery: Recovery::Never,
        };
        // All three go, and a caller files entries under an app that is
        // going too but that they do not belong to.
        let targets = [
            target(&suite, "com.example.suite"),
            target(&editor, "com.example.suite.editor"),
            target(&notes, "org.sample.notes"),
            target(&editor_settings, "com.example.suite"),
            target(&agent, "com.example.suite"),
            target(&suite_settings, "com.example.suite.editor"),
            target(&notes_settings, "com.example.suite"),
        ];
        let env = home.env();
        let now = SystemTime::now();

        let outcome = execute(&targets, &env, &store(&home), Hold::Everything, now).unwrap();

        let reasons: Vec<&str> = outcome.failed.iter().map(|f| f.reason.as_str()).collect();
        assert_eq!(reasons, ["does not carry this app's identifier"; 4]);
        assert_eq!(outcome.moved_count, 3);
        for kept in [&editor_settings, &agent, &suite_settings, &notes_settings] {
            assert!(kept.exists(), "{}", kept.display());
        }

        // If one of them cannot be moved, its files stay with it and the
        // others still go with theirs.
        crate::held::restore(None, &env, &store(&home)).unwrap();
        let apps = home.apps();
        let targets = plan_several(&apps, &apps, &env).selected_targets();
        assert_eq!(targets.len(), 5);
        let kept = home.env().with_keep([suite.clone()]);
        let outcome = execute(&targets, &kept, &store(&home), Hold::Everything, now).unwrap();
        let failed: Vec<(String, &str)> = outcome
            .failed
            .iter()
            .map(|f| (relative(&home, &f.path), f.reason.as_str()))
            .collect();
        assert_eq!(
            failed,
            [
                ("SystemApps/Suite.app".to_string(), "on your keep list"),
                (
                    "Library/Preferences/com.example.suite.plist".to_string(),
                    "its app is still installed"
                ),
            ]
        );
        assert!(!editor.exists() && !notes.exists() && !notes_settings.exists());
        assert!(suite.exists() && suite_settings.exists());
    }

    #[test]
    fn a_blocked_app_among_several_is_named_and_two_copies_share_their_data_once() {
        let home = Home::new();
        home.app("SystemApps", "Safari", "com.apple.Safari");
        let first = home.app("SystemApps", "Chat", "com.example.chat");
        let second = home.app("Applications", "Chat", "com.example.chat");
        let settings = home.file("Library/Preferences/com.example.chat.plist", 100);
        let apps = home.apps();
        let env = home.env();

        let all = plan_several(&apps, &apps, &env);
        let blocked: Vec<(&str, &str)> = all
            .blocked()
            .iter()
            .map(|(app, reason)| (app.name.as_str(), *reason))
            .collect();
        assert_eq!(blocked, [("Safari", "is part of macOS")]);

        let copies: Vec<App> = apps
            .iter()
            .filter(|app| app.name == "Chat")
            .cloned()
            .collect();
        let several = plan_several(&copies, &apps, &env);
        // Listed under both, counted and taken once.
        assert!(several.apps.iter().all(|plan| plan.items.len() == 2));
        assert_eq!(several.item_count, 3);
        let targets = several.selected_targets();
        let paths: Vec<&Path> = targets.iter().map(|t| t.path.as_path()).collect();
        assert_eq!(paths.len(), 3);
        assert!(paths[..2].contains(&first.as_path()) && paths[..2].contains(&second.as_path()));
        assert_eq!(paths[2], settings);
        let outcome = execute(
            &targets,
            &env,
            &store(&home),
            Hold::Costly,
            SystemTime::now(),
        )
        .unwrap();
        assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
        assert!(!first.exists() && !second.exists() && !settings.exists());

        // One copy alone leaves the settings with the copy that stays.
        crate::held::restore(None, &env, &store(&home)).unwrap();
        let one = plan_several(&copies[..1], &apps, &env);
        let outcome = execute(
            &one.selected_targets(),
            &env,
            &store(&home),
            Hold::Costly,
            SystemTime::now(),
        )
        .unwrap();
        assert_eq!(outcome.moved_count, 1);
        assert_eq!(outcome.failed[0].reason, "its app is still installed");
        assert!(settings.exists());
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

    /// Pretends the bundles named are root's, for as long as the value
    /// lives. A bundle of another user cannot be made without `sudo`, so the
    /// owner is the one thing these tests do not make for real.
    struct Roots;

    impl Roots {
        fn own(names: &[&str]) -> Self {
            crate::held::pretend::roots_own(names);
            Self
        }
    }

    impl Drop for Roots {
        fn drop(&mut self) {
            crate::held::pretend::roots_own(&[]);
        }
    }

    #[test]
    fn needs_admin_is_set_only_when_the_owner_is_the_one_obstacle() {
        let home = Home::new();
        home.app("SystemApps", "Zoom", "us.example.zoom");
        let busy = home.app("SystemApps", "Busy", "com.example.busy");
        home.app("SystemApps", "Clock", "com.apple.clock");
        home.app("Applications", "Notes", "org.sample.notes");
        let _roots = Roots::own(&["Zoom.app", "Busy.app", "Clock.app"]);

        let running = [busy.join("Contents/MacOS/Busy")];
        let apps = list(&home.env(), &running).unwrap();

        let seen: Vec<(&str, Option<&str>, bool)> = apps
            .iter()
            .map(|app| (app.name.as_str(), app.blocked.as_deref(), app.needs_admin))
            .collect();
        assert_eq!(
            seen,
            [
                // Root's and running: quitting it is the person's to do first.
                ("Busy", Some("is running; quit it first"), false),
                // Root's and part of macOS: no one removes it here.
                ("Clock", Some("is part of macOS"), false),
                ("Notes", None, false),
                (
                    "Zoom",
                    Some("was installed for all users and needs an administrator to remove"),
                    true
                ),
            ]
        );
        // As `--json` gives it: still blocked, with the mark beside it.
        let json = serde_json::to_value(&apps[3]).unwrap();
        assert_eq!(
            (&json["blocked"], &json["needs_admin"]),
            (
                &"was installed for all users and needs an administrator to remove".into(),
                &true.into()
            )
        );
    }

    #[test]
    fn owner_mine_plans_as_before_and_owner_any_selects_an_app_only_its_owner_blocks() {
        let home = Home::new();
        home.app("SystemApps", "Zoom", "us.example.zoom");
        home.app("SystemApps", "Clock", "com.apple.clock");
        home.app("SystemApps", "Chat", "com.example.chat");
        for (path, len) in [
            ("Library/Preferences/us.example.zoom.plist", 100),
            ("Library/Caches/us.example.zoom/data", 9_000),
            ("Library/Application Support/Zoom/x", 10),
            ("Library/Preferences/com.apple.clock.plist", 10),
            ("Library/Preferences/com.example.chat.plist", 10),
        ] {
            home.file(path, len);
        }
        let env = home.env();
        let _roots = Roots::own(&["Zoom.app"]);
        let apps = home.apps();
        let named = ["Zoom".to_string(), "Clock".into(), "Chat".into()];
        let chosen = find_all(&named, &apps).unwrap();
        let zoom = &chosen[0];
        assert!(zoom.needs_admin);

        // Mine is what plan and plan_several have always done.
        for app in &chosen {
            assert_eq!(
                format!("{:?}", plan(app, &apps, &env)),
                format!("{:?}", plan_for(app, &apps, &env, Owner::Mine)),
                "{}",
                app.name
            );
        }
        let mine = plan_several_for(&chosen, &apps, &env, Owner::Mine);
        assert_eq!(
            format!("{mine:?}"),
            format!("{:?}", plan_several(&chosen, &apps, &env))
        );
        assert!(mine.apps[0].items.iter().all(|item| !item.selected));
        let blocked: Vec<&str> = mine
            .blocked()
            .iter()
            .map(|(app, _)| app.name.as_str())
            .collect();
        assert_eq!(blocked, ["Zoom", "Clock"]);

        // Any plans Zoom as it would plan an app of the person's own.
        let any = plan_several_for(&chosen, &apps, &env, Owner::Any);
        let selected = |plan: &Plan| -> Vec<(String, Match)> {
            plan.items
                .iter()
                .filter(|item| item.selected)
                .map(|item| (relative(&home, &item.path), item.matched))
                .collect()
        };
        let mut taken = selected(&any.apps[0]);
        taken.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            taken,
            [
                ("Library/Caches/us.example.zoom".to_string(), Match::Id),
                (
                    "Library/Preferences/us.example.zoom.plist".to_string(),
                    Match::Id
                ),
                ("SystemApps/Zoom.app".to_string(), Match::App),
            ]
        );
        // Found by name is still never selected, and Zoom is still marked.
        assert!(
            any.apps[0]
                .items
                .iter()
                .any(|item| item.matched == Match::Name)
        );
        assert!(any.apps[0].app.blocked.is_some() && any.apps[0].app.needs_admin);
        // An app of macOS stays blocked whatever the owner policy.
        assert!(selected(&any.apps[1]).is_empty());
        assert_eq!(selected(&any.apps[2]), selected(&mine.apps[2]));
        let blocked: Vec<&str> = any
            .blocked()
            .iter()
            .map(|(app, _)| app.name.as_str())
            .collect();
        assert_eq!(blocked, ["Clock"]);
        assert_eq!(
            any.item_count,
            any.apps.iter().map(|plan| plan.item_count).sum::<u64>()
        );
        assert_eq!(any.apps[0].item_count, 3);

        // Once the bundle is the person's, Mine plans exactly what Any did.
        drop(_roots);
        let apps = home.apps();
        let zoom_now = find("Zoom", &apps).unwrap();
        assert!(zoom_now.blocked.is_none() && !zoom_now.needs_admin);
        assert_eq!(
            selected(&plan(&zoom_now, &apps, &env)),
            selected(&plan_for(zoom, &apps, &env, Owner::Any))
        );
    }

    #[test]
    fn a_bundle_that_is_still_roots_is_never_moved_whatever_the_plan_said() {
        let home = Home::new();
        let bundle = home.app("SystemApps", "Zoom", "us.example.zoom");
        let settings = home.file("Library/Preferences/us.example.zoom.plist", 100);
        let env = home.env();
        let roots = Roots::own(&["Zoom.app"]);
        let apps = home.apps();
        let targets = plan_several_for(&apps, &apps, &env, Owner::Any).selected_targets();
        assert_eq!(targets.len(), 2);

        let outcome = execute(
            &targets,
            &env,
            &store(&home),
            Hold::Everything,
            SystemTime::now(),
        )
        .unwrap();

        let reasons: Vec<&str> = outcome.failed.iter().map(|f| f.reason.as_str()).collect();
        assert_eq!(
            reasons,
            [
                "was installed for all users and needs an administrator to remove",
                "its app is still installed",
            ]
        );
        assert_eq!(outcome.moved_count, 0);
        assert!(bundle.join("Contents/Info.plist").exists() && settings.exists());

        // Made the person's, the same plan goes through, as one run.
        drop(roots);
        let outcome = execute(
            &targets,
            &env,
            &store(&home),
            Hold::Everything,
            SystemTime::now(),
        )
        .unwrap();
        assert!(outcome.failed.is_empty(), "{:?}", outcome.failed);
        assert_eq!(outcome.moved_count, 2);
        assert!(!bundle.exists() && !settings.exists());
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
            needs_admin: false,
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
