//! The last line of defence: decides whether a path may ever be cleaned.
//!
//! Every candidate goes through [`Guard::check`] no matter which rule produced
//! it, so a mistaken or malicious rule cannot reach user data.

use std::path::{Component, Path, PathBuf};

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
];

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

/// How far below home a path must be. `~/x` is refused; `~/.cache/x` is fine.
const MIN_DEPTH_IN_HOME: usize = 2;

#[derive(Debug, Clone)]
pub(crate) struct Guard {
    home: PathBuf,
    temp_roots: Vec<PathBuf>,
    protected: Vec<PathBuf>,
    app_data_roots: Vec<PathBuf>,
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
                if self.app_data_roots.contains(protected) && is_app_cache(protected, path) {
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
    fn refuses_parent_segments() {
        let g = guard();
        assert_eq!(
            g.check(&abs("/home/sam/.cache/../Documents/x")),
            Err("not a plain absolute path")
        );
    }
}
