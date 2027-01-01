//! Folders a cloud service keeps in sync with the person's other devices.
//!
//! Such a folder is different from the rest of the disk in two ways that
//! matter to anything that takes files away. Moving something out of it is
//! copied to every other device as a deletion, which holding it here for undo
//! does nothing about. And a file in it may be a placeholder whose content is
//! not on this disk, so even measuring it can start a download.
//!
//! So [`purge`](crate::purge) and [`installers`](crate::installers) ask here
//! first and leave such a folder alone: not entered, not measured, nothing
//! taken. Where the answer cannot be worked out, it leans towards "synced".
//!
//! What each rule rests on is said next to it. None of them reads what is in
//! the folder: they go by where it is, and by one marker the system keeps.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::env::{Env, below, depth_below, real_path};

/// A location a cloud service keeps in sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Synced {
    /// The top of the synced folder.
    pub root: PathBuf,
    /// The service, as it is known: `iCloud Drive`, `Dropbox`. For a file
    /// provider this is the name the system files it under.
    pub service: String,
}

impl Synced {
    /// `kept in sync by Dropbox`, to finish a sentence about a folder.
    pub fn reason(&self) -> String {
        format!("kept in sync by {}", self.service)
    }
}

/// Where iCloud Drive keeps its files on macOS. Seen on a Mac running macOS
/// 26 with iCloud Drive on, and the place Apple's own tools name.
const ICLOUD: &str = "Library/Mobile Documents";

/// The entries that appear in iCloud Drive's own folder when "Desktop &
/// Documents Folders" is on, at which point `~/Desktop` and `~/Documents`
/// are synced although they stay where they are. With the setting off, as on
/// the Mac this was checked on, neither entry exists. The "on" state is from
/// Apple's description of the feature, not from a machine observed with it.
const ICLOUD_FOLDERS: &[(&str, &str)] = &[
    (
        "Desktop",
        "Library/Mobile Documents/com~apple~CloudDocs/Desktop",
    ),
    (
        "Documents",
        "Library/Mobile Documents/com~apple~CloudDocs/Documents",
    ),
];

/// Where macOS puts the folder of every sync client built on its File
/// Provider system, one folder each, named `<Service>-<account>`. Seen on a
/// Mac running macOS 26 (`GoogleDrive-…`).
const PROVIDERS: &str = "Library/CloudStorage";

/// Folders directly under home that a sync client makes with a fixed name,
/// from each client's own documentation of its default folder. A client told
/// to put its folder elsewhere is not found by these.
const CLIENT_FOLDERS: &[(&str, &str)] = &[
    ("Dropbox", "Dropbox"),
    ("OneDrive", "OneDrive"),
    ("Google Drive", "Google Drive"),
    // iCloud for Windows.
    ("iCloudDrive", "iCloud Drive"),
    ("Nextcloud", "Nextcloud"),
    ("ownCloud", "ownCloud"),
];

/// The same clients with more than one account name each folder after the
/// account: `Dropbox (Personal)`, `OneDrive - Contoso`.
const CLIENT_PREFIXES: &[(&str, &str)] = &[("Dropbox (", "Dropbox"), ("OneDrive - ", "OneDrive")];

/// The variables OneDrive sets on Windows to say where its folder is, for
/// the personal and the work account. With Desktop and Documents backed up
/// by it, those folders are inside one of these.
pub(crate) const ONEDRIVE_VARS: &[&str] = &["ONEDRIVE", "ONEDRIVECONSUMER", "ONEDRIVECOMMERCIAL"];

/// What is synced on this machine, worked out once so that a walk over many
/// folders asks without touching the disk again.
#[derive(Debug, Clone)]
pub struct Cloud {
    home: PathBuf,
    /// Folders known by their full path, each with its service.
    roots: Vec<(PathBuf, &'static str)>,
}

impl Cloud {
    /// Looks at where `env` says home is. Reads no folder: it only asks
    /// whether iCloud's two markers exist.
    pub fn detect(env: &Env) -> Self {
        let home = env.home().to_path_buf();
        let mut roots = vec![(below(&home, ICLOUD), "iCloud Drive")];
        for (folder, marker) in ICLOUD_FOLDERS {
            // Any kind of entry counts. One that cannot be examined is taken
            // as present: leaving a folder alone is the safe mistake.
            let marked = match below(&home, marker).symlink_metadata() {
                Ok(_) => true,
                Err(error) => error.kind() != std::io::ErrorKind::NotFound,
            };
            if marked {
                roots.push((home.join(folder), "iCloud Drive"));
            }
        }
        for name in ONEDRIVE_VARS {
            if let Some(path) = env.vars.get(*name) {
                roots.push((path.clone(), "OneDrive"));
            }
        }
        Self { home, roots }
    }

    /// The synced folder `real` is or is inside, if any. `real` must have
    /// its links resolved already, as every path a walk produces has.
    pub fn covering(&self, real: &Path) -> Option<Synced> {
        for (root, service) in &self.roots {
            if depth_below(root, real).is_some() {
                return Some(Synced {
                    root: root.clone(),
                    service: (*service).to_string(),
                });
            }
        }
        let names = names_below(&self.home, real)?;
        let first = names.first()?;
        if let Some(service) = client_folder(first) {
            return Some(Synced {
                root: self.home.join(first),
                service: service.to_string(),
            });
        }
        let providers = below(&self.home, PROVIDERS);
        let depth = depth_below(&providers, real)?;
        if depth == 0 {
            return Some(Synced {
                root: providers,
                service: "a cloud service".to_string(),
            });
        }
        // Library, CloudStorage, then the provider's own folder.
        let folder = names.get(2)?;
        Some(Synced {
            root: providers.join(folder),
            service: provider_name(folder),
        })
    }

    /// Like [`covering`](Self::covering) for a path that may lead through
    /// links: it is judged both as written and by where it really is, and
    /// either one being synced is enough.
    pub fn covering_resolved(&self, path: &Path) -> Option<Synced> {
        self.covering(path)
            .or_else(|| self.covering(&resolve(path)))
    }
}

/// The synced folder `path` is or is inside, if any, with links resolved
/// first. For a single question; a walk should keep a [`Cloud`].
pub fn synced(env: &Env, path: &Path) -> Option<Synced> {
    Cloud::detect(env).covering_resolved(path)
}

/// Where `path` really is. What does not exist yet is kept as written below
/// the deepest folder that does.
fn resolve(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(real) = real_path(existing) {
            return missing
                .iter()
                .rev()
                .fold(real, |path, name| path.join(name));
        }
        let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
            return path.to_path_buf();
        };
        missing.push(name);
        existing = parent;
    }
}

/// The names of the folders from `ancestor` down to `path`, or `None` when
/// `path` is not inside it. Ignores letter case, as [`depth_below`] does.
fn names_below(ancestor: &Path, path: &Path) -> Option<Vec<String>> {
    let depth = depth_below(ancestor, path)?;
    let all: Vec<String> = path
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(all[all.len() - depth..].to_vec())
}

/// The service whose client makes a folder called `name` directly under
/// home. The whole name has to match, or the part a client puts before an
/// account: a folder that merely starts the same way is the person's own.
fn client_folder(name: &str) -> Option<&'static str> {
    let exact = CLIENT_FOLDERS
        .iter()
        .find(|(folder, _)| name.eq_ignore_ascii_case(folder));
    let account = || {
        CLIENT_PREFIXES.iter().find(|(prefix, _)| {
            name.get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        })
    };
    exact.or_else(account).map(|(_, service)| *service)
}

/// `GoogleDrive-sam@example.com` is filed under `GoogleDrive`. The account
/// is left out: a report has no need to repeat it.
fn provider_name(folder: &str) -> String {
    match folder.split_once('-') {
        Some((service, _)) if !service.is_empty() => service.to_string(),
        _ => folder.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::env::abs;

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

        fn folder(&self, relative: &str) -> PathBuf {
            let path = below(&self.path, relative);
            fs::create_dir_all(&path).unwrap();
            path
        }

        fn env(&self) -> Env {
            Env::new(&self.path)
        }
    }

    fn service(env: &Env, path: &str) -> Option<String> {
        synced(env, &abs(path)).map(|synced| synced.service)
    }

    #[test]
    fn each_kind_of_synced_folder_is_recognised_by_where_it_is() {
        let env = Env::new(abs("/home/sam"));
        for (path, expected) in [
            (
                "/home/sam/Library/Mobile Documents/com~apple~CloudDocs/code/web",
                "iCloud Drive",
            ),
            (
                "/home/sam/Library/Mobile Documents/iCloud~com~example~app/Documents",
                "iCloud Drive",
            ),
            ("/home/sam/Library/Mobile Documents", "iCloud Drive"),
            (
                "/home/sam/Library/CloudStorage/GoogleDrive-sam@example.com/My Drive/code",
                "GoogleDrive",
            ),
            ("/home/sam/Library/CloudStorage/Dropbox/work", "Dropbox"),
            (
                "/home/sam/Library/CloudStorage/OneDrive-Personal",
                "OneDrive",
            ),
            ("/home/sam/Library/CloudStorage", "a cloud service"),
            ("/home/sam/Dropbox", "Dropbox"),
            ("/home/sam/Dropbox/code/web/node_modules", "Dropbox"),
            ("/home/sam/dropbox/code", "Dropbox"),
            ("/home/sam/Dropbox (Personal)/code", "Dropbox"),
            ("/home/sam/OneDrive/Documents/code", "OneDrive"),
            ("/home/sam/OneDrive - Contoso/Desktop", "OneDrive"),
            ("/home/sam/Google Drive/code", "Google Drive"),
            ("/home/sam/iCloudDrive/code", "iCloud Drive"),
            ("/home/sam/Nextcloud/code", "Nextcloud"),
            ("/home/sam/ownCloud/code", "ownCloud"),
        ] {
            assert_eq!(service(&env, path).as_deref(), Some(expected), "{path}");
        }
        let root = synced(&env, &abs("/home/sam/Dropbox (Personal)/code/web")).unwrap();
        assert_eq!(root.root, abs("/home/sam/Dropbox (Personal)"));
        assert_eq!(root.reason(), "kept in sync by Dropbox");
        let provider = synced(
            &env,
            &abs("/home/sam/Library/CloudStorage/GoogleDrive-sam@example.com/My Drive"),
        )
        .unwrap();
        assert_eq!(
            provider.root,
            abs("/home/sam/Library/CloudStorage/GoogleDrive-sam@example.com")
        );
    }

    #[test]
    fn folders_that_only_look_alike_are_not_synced() {
        let env = Env::new(abs("/home/sam"));
        for path in [
            "/home/sam",
            "/home/sam/code/web",
            "/home/sam/Documents/code",
            "/home/sam/Desktop/tool",
            "/home/sam/Downloads",
            // A longer name, a shorter one, and the name deeper down.
            "/home/sam/Dropbox-notes/code",
            "/home/sam/Dropbox2",
            "/home/sam/Dropbox(old)",
            "/home/sam/Dropboxes (mine)",
            "/home/sam/OneDrive-backup",
            "/home/sam/OneDriveOld",
            "/home/sam/Google Drive Export",
            "/home/sam/My Nextcloud",
            "/home/sam/code/Dropbox/web",
            "/home/sam/Documents/OneDrive",
            // Beside a synced folder, not inside it.
            "/home/sam/Library/Mobile Documents.bak/x",
            "/home/sam/Library/CloudStorageOld/GoogleDrive-x",
            "/home/sam/Library/Caches/CloudStorage/x",
            // Somebody else's.
            "/home/other/Dropbox/code",
            "/home/sammy/Dropbox",
            "/Dropbox/code",
        ] {
            assert_eq!(service(&env, path), None, "{path}");
        }
    }

    #[test]
    fn desktop_and_documents_are_synced_only_while_icloud_holds_them() {
        let home = Home::new();
        let (desktop, documents) = (home.folder("Desktop/tool"), home.folder("Documents/code"));
        let downloads = home.folder("Downloads");
        // iCloud Drive on, the Desktop and Documents setting off.
        home.folder("Library/Mobile Documents/com~apple~CloudDocs/Notes");
        let env = home.env();
        assert_eq!(synced(&env, &desktop), None);
        assert_eq!(synced(&env, &documents), None);

        home.folder("Library/Mobile Documents/com~apple~CloudDocs/Documents");
        assert_eq!(synced(&env, &desktop), None);
        let found = synced(&env, &documents).unwrap();
        assert_eq!(
            (found.root, found.service.as_str()),
            (home.path.join("Documents"), "iCloud Drive")
        );

        home.folder("Library/Mobile Documents/com~apple~CloudDocs/Desktop");
        assert!(synced(&env, &desktop).is_some());
        assert!(synced(&env, &home.path.join("Desktop")).is_some());
        // Downloads is not part of that setting.
        assert_eq!(synced(&env, &downloads), None);
        // A folder that only shares the name does not count as the marker.
        let other = Home::new();
        other.folder("Library/Mobile Documents/com~apple~Pages/Documents");
        other.folder("Library/Mobile Documents/com~apple~CloudDocs/Documents old");
        assert_eq!(synced(&other.env(), &other.folder("Documents/code")), None);
    }

    #[test]
    fn the_marker_may_be_a_link_as_the_system_makes_it() {
        let home = Home::new();
        let documents = home.folder("Documents/code");
        let drive = home.folder("Library/Mobile Documents/com~apple~CloudDocs");
        crate::env::link_folder(home.path.join("Documents"), drive.join("Documents")).unwrap();
        assert!(synced(&home.env(), &documents).is_some());
    }

    #[test]
    fn onedrive_is_found_where_its_variables_say_it_is() {
        let env = Env::new(abs("/home/sam"))
            .with_var("ONEDRIVE", abs("/home/sam/Cloud/Personal"))
            .with_var("ONEDRIVECOMMERCIAL", abs("/data/work-drive"));
        for (path, expected) in [
            ("/home/sam/Cloud/Personal/Documents/code", Some("OneDrive")),
            ("/home/sam/Cloud/Personal", Some("OneDrive")),
            ("/data/work-drive/Desktop/tool", Some("OneDrive")),
            ("/home/sam/Cloud/Personal-old/code", None),
            ("/home/sam/Cloud", None),
            ("/data/work", None),
        ] {
            assert_eq!(service(&env, path).as_deref(), expected, "{path}");
        }
        // Another variable that happens to hold a path decides nothing.
        let env = Env::new(abs("/home/sam")).with_var("TMPDIR", abs("/home/sam/tmp"));
        assert_eq!(service(&env, "/home/sam/tmp/x"), None);
    }

    #[test]
    fn a_link_into_a_synced_folder_is_judged_by_where_it_leads() {
        let home = Home::new();
        let project = home.folder("Library/CloudStorage/GoogleDrive-sam@example.com/code/web");
        home.folder("code");
        home.folder("Dropbox/site");
        home.folder("plain/site");
        // The link a sync client leaves in home, and one the person made.
        crate::env::link_folder(
            home.path
                .join("Library/CloudStorage/GoogleDrive-sam@example.com"),
            home.path.join("Drive"),
        )
        .unwrap();
        crate::env::link_folder(&project, home.path.join("code/web")).unwrap();
        crate::env::link_folder(home.path.join("Dropbox/site"), home.path.join("code/site"))
            .unwrap();
        // A link out of a synced folder, and one between ordinary folders.
        crate::env::link_folder(home.path.join("plain"), home.path.join("Dropbox/plain")).unwrap();
        crate::env::link_folder(home.path.join("plain"), home.path.join("code/plain")).unwrap();
        let env = home.env();
        let service =
            |relative: &str| synced(&env, &home.path.join(relative)).map(|synced| synced.service);

        assert_eq!(service("Drive/code/web").as_deref(), Some("GoogleDrive"));
        assert_eq!(service("code/web").as_deref(), Some("GoogleDrive"));
        assert_eq!(
            service("code/web/node_modules").as_deref(),
            Some("GoogleDrive")
        );
        assert_eq!(service("code/site/vendor").as_deref(), Some("Dropbox"));
        // Not there yet, below a link that is.
        assert_eq!(service("code/site/a/b/c").as_deref(), Some("Dropbox"));
        // Written as inside the synced folder: that is enough.
        assert_eq!(service("Dropbox/plain/site").as_deref(), Some("Dropbox"));
        assert_eq!(service("code/plain/site"), None);
        assert_eq!(service("code"), None);
        assert_eq!(service("plain/site"), None);

        // A walk hands over real paths, and the link itself is not one.
        let cloud = Cloud::detect(&env);
        assert_eq!(cloud.covering(&home.path.join("code/web")), None);
        assert!(cloud.covering(&project).is_some());
    }
}
