//! The last line of defence: decides whether a path may ever be cleaned.
//!
//! Every candidate goes through [`Guard::check`] no matter which rule produced
//! it, so a mistaken or malicious rule cannot reach user data.

use std::path::{Component, Path, PathBuf};

use super::pattern::wildcard_match;
use crate::env::{Env, below, depth_below};

/// Folders, relative to home, that are never cleaned and never contained in
/// something that is cleaned. The list covers every platform at once: being
/// over-protective on the wrong OS costs nothing.
const PROTECTED: &[&str] = &[
    // The user's own files.
    "Documents",
    "Desktop",
    "Downloads",
    "Pictures",
    "Music",
    "Movies",
    "Videos",
    "Public",
    "OneDrive",
    "Dropbox",
    "Saved Games",
    "Favorites",
    "Contacts",
    // Keys, credentials and settings.
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".password-store",
    ".config",
    ".local/share/keyrings",
    ".mozilla",
    ".thunderbird",
    // macOS app data.
    "Library/Keychains",
    "Library/Mail",
    "Library/Messages",
    "Library/Mobile Documents",
    "Library/CloudStorage",
    "Library/Calendars",
    "Library/Safari",
    "Library/Cookies",
    "Library/Photos",
    "Library/Preferences",
    "Library/Application Support",
    "Library/Containers",
    "Library/Group Containers",
    // Windows app data.
    "AppData/Roaming",
    "AppData/Local/Packages",
    "AppData/Local/Microsoft/Credentials",
    "AppData/Local/Microsoft/Vault",
    // Programs installed for one user: a folder in it is a program, so not
    // even one called `Cache` or `logs` is an app's cache.
    "AppData/Local/Programs",
    // Where apps with few rights keep their data. No rule looks there, so
    // nothing in it is excepted.
    "AppData/LocalLow",
    // After the folders inside it, which stay refused whatever is excepted.
    LOCAL_APP_DATA,
];

/// Where Windows apps keep data that stays on this computer: caches, but also
/// whole browser profiles and installed programs. Inside it only
/// [`CACHE_FOLDERS`] directly in an app's folder and [`LOCAL_PLACES`] pass.
const LOCAL_APP_DATA: &str = "AppData/Local";

/// Protected folders in which each app keeps its own subfolder. Apps built on
/// Chromium put disposable caches there, next to data that must be kept.
const APP_DATA_ROOTS: &[&str] = &["Library/Application Support", ".config", "AppData/Roaming"];

/// The only folder names that may be cleaned inside an app's data folder, and
/// only directly inside it: `<app data root>/<app>/<one of these>`. All are
/// names Chromium, Electron or VS Code use for content they rebuild. The match
/// is exact, so `Cache` qualifies and `Cache Backup` or `cache` does not.
const CACHE_FOLDERS: &[&str] = &[
    "Cache",
    "Code Cache",
    "GPUCache",
    "GPUPersistentCache",
    "DawnWebGPUCache",
    "DawnGraphiteCache",
    "GraphiteDawnCache",
    "component_crx_cache",
    "extensions_crx_cache",
    "CachedData",
    "CachedExtensionVSIXs",
    "CachedProfilesData",
    "logs",
];

/// The other places that may be cleaned in [`LOCAL_APP_DATA`], relative to
/// it and exactly as deep as written. `*` stands for part of one name. Each
/// is a path a rule in `windows.toml` names, written the same way; a test
/// fails when one is here that no rule needs.
const LOCAL_PLACES: &[&str] = &[
    // The user's temp folder: each entry, by the rule's age limit, and never
    // the folder itself, which programs expect to find.
    "Temp/*",
    // Dumps Windows writes when an app crashes, one file each.
    "CrashDumps/*",
    // Shaders compiled by Direct3D, one folder per program.
    "D3DSCache/*",
    // Web content cached by Windows components.
    "Microsoft/Windows/INetCache/*",
    // Only the databases of previews and icons: File Explorer keeps other
    // things beside them.
    "Microsoft/Windows/Explorer/thumbcache_*.db",
    "Microsoft/Windows/Explorer/iconcache_*.db",
    // npm's package downloads. Its logs and npx's installs are beside them,
    // so only this folder passes.
    "npm-cache/_cacache",
    // Browsers keep these one level deeper than other apps, inside a
    // profile, beside its passwords, cookies and history.
    "Google/Chrome/User Data/*/Cache",
    "Google/Chrome/User Data/*/Code Cache",
    "Google/Chrome/User Data/*/GPUCache",
    "Microsoft/Edge/User Data/*/Cache",
    "Microsoft/Edge/User Data/*/Code Cache",
    "Microsoft/Edge/User Data/*/GPUCache",
    "BraveSoftware/Brave-Browser/User Data/*/Cache",
    "BraveSoftware/Brave-Browser/User Data/*/Code Cache",
    "BraveSoftware/Brave-Browser/User Data/*/GPUCache",
    "Mozilla/Firefox/Profiles/*/cache2",
];

/// How far below home a path must be. `~/x` is refused; `~/.cache/x` is fine.
const MIN_DEPTH_IN_HOME: usize = 2;

#[derive(Debug, Clone)]
pub(crate) struct Guard {
    home: PathBuf,
    temp_roots: Vec<PathBuf>,
    protected: Vec<PathBuf>,
    app_data_roots: Vec<PathBuf>,
    local_app_data: PathBuf,
}

impl Guard {
    pub(crate) fn new(env: &Env) -> Self {
        Self {
            home: env.home.clone(),
            temp_roots: env.vars.get("TMPDIR").cloned().into_iter().collect(),
            protected: PROTECTED
                .iter()
                .map(|p| below(&env.home, p))
                // Deskit's own records and held files are never a cleaning target.
                .chain([env.data_dir()])
                .collect(),
            app_data_roots: APP_DATA_ROOTS.iter().map(|p| below(&env.home, p)).collect(),
            local_app_data: below(&env.home, LOCAL_APP_DATA),
        }
    }

    /// `Ok` when `path` may be cleaned, otherwise the reason it may not.
    /// `path` must already have symlinks in its parent folders resolved.
    pub(crate) fn check(&self, path: &Path) -> Result<(), &'static str> {
        if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        {
            return Err("not a plain absolute path");
        }

        if let Some(depth) = depth_below(&self.home, path) {
            if depth < MIN_DEPTH_IN_HOME {
                return Err("too close to the top of your home folder");
            }
        } else if !self
            .temp_roots
            .iter()
            .any(|root| depth_below(root, path).is_some_and(|depth| depth >= 1))
        {
            return Err("outside your home and temp folders");
        }

        for protected in &self.protected {
            if depth_below(protected, path).is_some() {
                // Deskit's own folder is a separate entry in `protected`, so
                // it stays refused even though it sits in an app data root.
                let excepted = if *protected == self.local_app_data {
                    is_local_cache(protected, path)
                } else {
                    self.app_data_roots.contains(protected) && is_app_cache(protected, path)
                };
                if excepted {
                    continue;
                }
                return Err("inside a protected folder");
            }
            if depth_below(path, protected).is_some() {
                return Err("contains a protected folder");
            }
        }
        Ok(())
    }
}

/// Whether `path` is `<root>/<app>/<known cache folder>`, exactly that deep.
fn is_app_cache(root: &Path, path: &Path) -> bool {
    depth_below(root, path) == Some(2)
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| CACHE_FOLDERS.contains(&name))
}

/// Whether `path` is one of the places in `root`, the local app data folder,
/// that may be cleaned: `<app>/<known cache folder>` or one of
/// [`LOCAL_PLACES`], exactly that deep.
///
/// Letter case is ignored: uv's folder is `cache`, and pip's `Cache` is
/// `cache` on some machines. To Windows these are the same name.
fn is_local_cache(root: &Path, path: &Path) -> bool {
    let inside: Vec<_> = path
        .components()
        .skip(root.components().count())
        .map(|name| name.as_os_str().to_string_lossy())
        .collect();
    if let [_app, name] = inside.as_slice()
        && CACHE_FOLDERS.iter().any(|f| f.eq_ignore_ascii_case(name))
    {
        return true;
    }
    LOCAL_PLACES.iter().any(|place| {
        let names: Vec<&str> = place.split('/').collect();
        names.len() == inside.len()
            && names
                .iter()
                .zip(&inside)
                .all(|(expected, name)| wildcard_match(expected, name))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::abs;

    fn guard() -> Guard {
        Guard::new(&Env::new(abs("/home/sam")).with_var("TMPDIR", abs("/tmp/sam")))
    }

    #[test]
    fn allows_ordinary_cache_locations() {
        let g = guard();
        for ok in [
            "/home/sam/.cache/thumbnails",
            "/home/sam/Library/Caches/com.example.app",
            "/home/sam/.npm/_cacache",
            "/home/sam/AppData/Local/Temp/x.tmp",
            "/tmp/sam/scratch",
        ] {
            assert_eq!(g.check(&abs(ok)), Ok(()), "{ok}");
        }
    }

    #[test]
    fn refuses_anything_outside_home_and_temp() {
        let g = guard();
        for bad in [
            "/",
            "/etc/passwd",
            "/usr/lib/x",
            "/home/other/.cache/x",
            "/home/sammy/.cache/x",
            "/tmp/other/x",
            "/tmp/sam",
            "relative/path",
        ] {
            assert_eq!(
                g.check(&abs(bad)),
                Err(if bad == "relative/path" {
                    "not a plain absolute path"
                } else {
                    "outside your home and temp folders"
                }),
                "{bad}"
            );
        }
    }

    #[test]
    fn refuses_home_itself_and_its_top_level() {
        let g = guard();
        for bad in [
            "/home/sam",
            "/home/sam/Library",
            "/home/sam/.cache",
            "/home/sam/x",
        ] {
            assert_eq!(
                g.check(&abs(bad)),
                Err("too close to the top of your home folder"),
                "{bad}"
            );
        }
    }

    #[test]
    fn refuses_protected_folders_and_what_is_inside_them() {
        let g = guard();
        for bad in [
            "/home/sam/Documents/taxes.pdf",
            "/home/sam/Documents/deep/er/file",
            "/home/sam/.ssh/id_ed25519",
            "/home/sam/Library/Keychains",
            "/home/sam/Library/Keychains/login.keychain-db",
            "/home/sam/Library/Application Support/App/Database",
            "/home/sam/AppData/Roaming/App",
            "/home/sam/.config/app/settings.json",
            // Letter case must not be a way around the list.
            "/home/sam/documents/taxes.pdf",
            "/HOME/SAM/LIBRARY/KEYCHAINS/x",
        ] {
            assert_eq!(
                g.check(&abs(bad)),
                Err("inside a protected folder"),
                "{bad}"
            );
        }
    }

    #[test]
    fn allows_only_known_cache_folders_inside_app_data() {
        let g = guard();
        for ok in [
            "/home/sam/Library/Application Support/Slack/Cache",
            "/home/sam/Library/Application Support/Code/CachedData",
            "/home/sam/Library/Application Support/Some App/Code Cache",
            "/home/sam/.config/discord/GPUCache",
            "/home/sam/AppData/Roaming/Code/logs",
        ] {
            assert_eq!(g.check(&abs(ok)), Ok(()), "{ok}");
        }
        for bad in [
            // The app's real data, and anything not on the list.
            "/home/sam/Library/Application Support/Slack",
            "/home/sam/Library/Application Support/Slack/Local Storage",
            "/home/sam/Library/Application Support/Slack/Cookies",
            "/home/sam/Library/Application Support/Slack/Cache Backup",
            "/home/sam/Library/Application Support/Slack/cache",
            // Right name, wrong depth.
            "/home/sam/Library/Application Support/Cache",
            "/home/sam/Library/Application Support/Slack/Cache/data_0",
            "/home/sam/Library/Application Support/Slack/Profile/Cache",
            // Other protected folders get no such exception.
            "/home/sam/Documents/Project/Cache",
            "/home/sam/Library/Preferences/App/Cache",
            "/home/sam/Library/Containers/App/Cache",
        ] {
            assert_eq!(
                g.check(&abs(bad)),
                Err("inside a protected folder"),
                "{bad}"
            );
        }
        // Deskit's own records, wherever this system keeps them and whatever
        // the folder inside is called.
        let own = Env::new(abs("/home/sam")).data_dir();
        for name in ["Cache", "logs"] {
            assert_eq!(
                g.check(&own.join(name)),
                Err("inside a protected folder"),
                "{name}"
            );
        }
    }

    #[test]
    fn refuses_folders_that_contain_something_protected() {
        let g = guard();
        for bad in [
            "/home/sam/.local/share",
            "/home/sam/AppData/Local/Microsoft",
            "/home/sam/appdata/local",
        ] {
            assert_eq!(
                g.check(&abs(bad)),
                Err("contains a protected folder"),
                "{bad}"
            );
        }
    }

    #[test]
    fn allows_only_caches_and_named_places_in_local_app_data() {
        let g = guard();
        for ok in [
            "SomeApp/Cache",
            "SomeApp/Code Cache",
            "SomeApp/logs",
            "pip/Cache",
            // The same folder to Windows, however it is written.
            "pip/cache",
            "npm-cache/_cacache",
            "uv/cache",
            "Temp/x.tmp",
            "Temp/a folder",
            "CrashDumps/app.exe.123.dmp",
            "D3DSCache/10cd9677ce36c7b1",
            "Microsoft/Windows/INetCache/IE",
            "Microsoft/Windows/Explorer/thumbcache_256.db",
            "Microsoft/Windows/Explorer/iconcache_idx.db",
            "Google/Chrome/User Data/Default/Cache",
            "Google/Chrome/User Data/Profile 1/Code Cache",
            "Microsoft/Edge/User Data/Default/GPUCache",
            "BraveSoftware/Brave-Browser/User Data/Default/Cache",
            "Mozilla/Firefox/Profiles/ab12.default-release/cache2",
        ] {
            let path = format!("/home/sam/AppData/Local/{ok}");
            assert_eq!(g.check(&abs(&path)), Ok(()), "{path}");
            let other_case = path.replace("AppData/Local", "appdata/LOCAL");
            assert_eq!(g.check(&abs(&other_case)), Ok(()), "{other_case}");
        }
    }

    #[test]
    fn refuses_everything_else_in_local_app_data() {
        let g = guard();
        for bad in [
            // An app's own folder, and its data.
            "Local/SomeApp",
            "Local/SomeApp/data",
            "Local/SomeApp/User Data",
            "Local/SomeApp/Cache Backup",
            "Local/SomeApp/cache2",
            "Local/SomeApp/_cacache",
            "Local/IconCache.db",
            // A known name one level too shallow, or too deep.
            "Local/Cache",
            "Local/logs",
            "Local/SomeApp/Cache/data_0",
            "Local/SomeApp/Profile/Cache",
            "Local/Google/Chrome/User Data/Cache",
            "Local/Google/Chrome/User Data/Default/Cache/Cache_Data",
            "Local/Google/Chrome/User Data/Default/Network/Cache",
            "Local/Mozilla/Firefox/Profiles/cache2",
            // A browser that no rule names.
            "Local/OtherBrowser/Browser/User Data/Default/Cache",
            // Browser profiles and what is kept in them.
            "Local/Google/Chrome",
            "Local/Google/Chrome/User Data",
            "Local/Google/Chrome/User Data/Default",
            "Local/Google/Chrome/User Data/Default/Login Data",
            "Local/Google/Chrome/User Data/Default/Cookies",
            "Local/Google/Chrome/User Data/Default/History",
            "Local/Google/Chrome/User Data/Default/Local Storage",
            "Local/Google/Chrome/User Data/Default/IndexedDB",
            "Local/google/chrome/user data/default/login data",
            "Local/Microsoft/Edge/User Data/Default/History",
            "Local/BraveSoftware/Brave-Browser/User Data/Default",
            "Local/Mozilla/Firefox/Profiles/ab12.default-release",
            "Local/Mozilla/Firefox/Profiles/ab12.default-release/storage",
            // Windows' own places: the folder itself, and what is beside
            // the files that pass.
            "Local/Temp",
            "Local/Temp/folder/file",
            "Local/CrashDumps",
            "Local/D3DSCache",
            "Local/Microsoft/Windows/INetCache",
            "Local/Microsoft/Windows/INetCookies",
            "Local/Microsoft/Windows/Explorer",
            "Local/Microsoft/Windows/Explorer/settings.db",
            "Local/Microsoft/Windows/Explorer/thumbcache_256.db.bak",
            "Local/Microsoft/Windows/Explorer/NotifyIcon",
            "Local/Microsoft/WindowsApps",
            "Local/Microsoft/WindowsApps/python.exe",
            // Package managers: the folder, and what is beside the cache.
            "Local/npm-cache",
            "Local/npm-cache/_npx",
            "Local/uv",
            "Local/uv/python",
            "Local/pip",
            // Installed programs.
            "Local/Programs",
            "Local/Programs/Editor",
            "Local/Programs/Editor/logs",
            "Local/Programs/Cache",
            // Store apps and credentials, whatever the folder is called.
            "Local/Packages/Some.App_1abc",
            "Local/Packages/Some.App_1abc/LocalCache",
            "Local/Packages/Cache",
            "Local/Microsoft/Credentials/x",
            "Local/Microsoft/Vault/logs",
            // No exception at all here.
            "LocalLow",
            "LocalLow/SomeApp",
            "LocalLow/SomeApp/Cache",
            "LocalLow/Temp/x.tmp",
        ] {
            assert_eq!(
                g.check(&abs(&format!("/home/sam/AppData/{bad}"))),
                Err("inside a protected folder"),
                "{bad}"
            );
        }
    }

    /// The exceptions are no wider than the Windows rules: every path a rule
    /// names passes, and each place listed here is one a rule names and
    /// that the known cache names would not let through.
    #[test]
    fn local_places_are_exactly_what_the_windows_rules_need() {
        let g = guard();
        let rules = crate::clean::rules::parse(crate::clean::rules::WINDOWS).unwrap();
        let mut needed = Vec::new();
        for path in rules.iter().flat_map(|rule| &rule.paths) {
            let on_disk = path
                .replace("{LOCALAPPDATA}", "/home/sam/AppData/Local")
                .replace("{APPDATA}", "/home/sam/AppData/Roaming")
                .replace('~', "/home/sam")
                .replace('*', "x");
            assert_eq!(g.check(&abs(&on_disk)), Ok(()), "{path}");
            if let Some(local) = path.strip_prefix("{LOCALAPPDATA}/") {
                let by_name = local.split_once('/').is_some_and(|(_, name)| {
                    CACHE_FOLDERS.iter().any(|f| f.eq_ignore_ascii_case(name))
                });
                if !by_name {
                    needed.push(local);
                }
            }
        }
        needed.sort_unstable();
        let mut places = LOCAL_PLACES.to_vec();
        places.sort_unstable();
        assert_eq!(places, needed);
    }

    #[test]
    fn refuses_parent_segments() {
        let g = guard();
        assert_eq!(
            g.check(&abs("/home/sam/.cache/../Documents/x")),
            Err("not a plain absolute path")
        );
    }
}
