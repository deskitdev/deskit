//! The machine as the engine sees it: where home is, the named locations
//! rules can refer to, and what the user has said to keep.
//!
//! Everything that touches the filesystem takes an [`Env`] instead of asking
//! the system, so tests can build one over a temp folder and nothing in them
//! ever reaches the real home.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::time::SystemTime;

use crate::{Error, Result};

/// The locations patterns are resolved against. Tests build one by hand so no
/// rule ever runs against the real home folder there.
#[derive(Debug, Clone)]
pub struct Env {
    pub(crate) home: PathBuf,
    pub(crate) vars: HashMap<String, PathBuf>,
    /// Paths the user has said must never be cleaned.
    pub(crate) keep: Vec<PathBuf>,
}

impl Env {
    /// `home` should be canonical (no symlinks), as [`Env::from_system`] ensures.
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self {
            home: home.into(),
            vars: HashMap::new(),
            keep: Vec::new(),
        }
    }

    /// Sets the user's keep list. Paths should be canonical, as
    /// [`KeepList`](crate::held::KeepList) stores them.
    pub fn with_keep(mut self, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        self.keep = paths.into_iter().collect();
        self
    }

    pub fn with_var(mut self, name: &str, path: impl Into<PathBuf>) -> Self {
        self.vars.insert(name.to_string(), path.into());
        self
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Where Deskit keeps its own files, following each platform's convention.
    pub fn data_dir(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            below(&self.home, "Library/Application Support/Deskit")
        } else if cfg!(windows) {
            self.vars
                .get("LOCALAPPDATA")
                .cloned()
                .unwrap_or_else(|| below(&self.home, "AppData/Local"))
                .join("Deskit")
        } else {
            self.vars
                .get("XDG_DATA_HOME")
                .cloned()
                .unwrap_or_else(|| below(&self.home, ".local/share"))
                .join("deskit")
        }
    }

    /// Where the log of a `--debug` run goes when it cannot go to the
    /// terminal, because a full-screen view is using it.
    pub fn debug_log(&self) -> PathBuf {
        self.data_dir().join("debug.log")
    }

    /// The reason `path` must stay because of the user's keep list, if any.
    ///
    /// Only for taking things away: undo must still be able to put an item
    /// back at a path that was added to the list after it was removed.
    pub(crate) fn kept(&self, path: &Path) -> Option<&'static str> {
        for kept in &self.keep {
            if depth_below(kept, path).is_some() {
                return Some("on your keep list");
            }
            // Moving a folder takes everything in it along.
            if depth_below(path, kept).is_some() {
                return Some("contains something on your keep list");
            }
        }
        None
    }

    pub fn from_system() -> Result<Self> {
        let home_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let home = std::env::var_os(home_var)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .and_then(|p| real_path(&p).ok())
            .ok_or(Error::NoHome)?;

        let mut env = Self::new(&home);
        let mut add = |name: &str, path: Option<PathBuf>| {
            // Unusable locations are left out, which disables rules using them.
            if let Some(path) = path.filter(|p| p.is_absolute())
                && let Ok(path) = real_path(&path)
            {
                env.vars.insert(name.to_string(), path);
            }
        };
        let from_env = |name: &str| std::env::var_os(name).map(PathBuf::from);
        if cfg!(windows) {
            add("LOCALAPPDATA", from_env("LOCALAPPDATA"));
            add("APPDATA", from_env("APPDATA"));
            // Where OneDrive says its folders are, so that nothing is taken
            // from them.
            for name in crate::cloud::ONEDRIVE_VARS {
                add(name, from_env(name));
            }
        } else {
            add("TMPDIR", from_env("TMPDIR"));
            if cfg!(target_os = "macos") {
                // Where apps are installed. The override exists so the
                // uninstaller can be tried against a folder of fake apps.
                let apps = from_env("DESKIT_APPLICATIONS_DIR");
                add(
                    "APPLICATIONS",
                    apps.or_else(|| Some(PathBuf::from("/Applications"))),
                );
            }
            add("XDG_DATA_HOME", from_env("XDG_DATA_HOME"));
            add(
                "XDG_CACHE_HOME",
                Some(xdg_or(from_env("XDG_CACHE_HOME"), &home, ".cache")),
            );
        }
        log::debug!(
            "env: home {}, Deskit's folder {}",
            env.home.display(),
            env.data_dir().display()
        );
        Ok(env)
    }
}

/// The folder an XDG variable names, or its default below home. The XDG
/// Base Directory specification says a value that is empty or not absolute
/// is to be ignored and the default used; taking it as "no folder" instead
/// left every rule under it with nothing to look at.
fn xdg_or(value: Option<PathBuf>, home: &Path, default: &str) -> PathBuf {
    value
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| below(home, default))
}

/// How many segments `path` lies below `ancestor` (0 when equal), or `None`
/// when it is not inside it. Ignores letter case, as macOS and Windows do.
pub(crate) fn depth_below(ancestor: &Path, path: &Path) -> Option<usize> {
    let mut rest = path.components();
    for expected in ancestor.components() {
        let actual = rest.next()?;
        if !actual
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&expected.as_os_str().to_string_lossy())
        {
            return None;
        }
    }
    Some(rest.count())
}

/// Where `path` really is, with links resolved, in the form every other
/// path in the engine is compared against.
///
/// On Windows the system answers with an extended form, `\\?\C:\Users\sam`,
/// in which `/` is not a separator and which reads badly when shown. A plain
/// drive path is given back in its ordinary form instead.
pub fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    let real = path.canonicalize()?;
    #[cfg(windows)]
    if let Some(plain) = real.to_str().and_then(strip_extended) {
        return Ok(PathBuf::from(plain));
    }
    Ok(real)
}

/// `\\?\C:\x` without its prefix, or `None` for anything else, such as a
/// network path, which has no shorter form that means the same.
#[cfg(any(windows, test))]
fn strip_extended(text: &str) -> Option<&str> {
    let rest = text.strip_prefix(r"\\?\")?;
    let bytes = rest.as_bytes();
    let drive =
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\';
    drive.then_some(rest)
}

/// `base` joined with a `/`-separated relative path, one name at a time, so
/// the result has only real separators whatever form `base` is in.
pub(crate) fn below(base: &Path, relative: &str) -> PathBuf {
    relative
        .split('/')
        .fold(base.to_path_buf(), |path, name| path.join(name))
}

/// A Unix-style path for a test, made absolute on Windows as well.
#[cfg(test)]
pub(crate) fn abs(text: &str) -> PathBuf {
    if cfg!(windows) && text.starts_with('/') {
        PathBuf::from(format!("C:{text}"))
    } else {
        PathBuf::from(text)
    }
}

#[cfg(test)]
/// Sets when a file or folder was last changed. Windows needs a folder to
/// be opened in a particular way before it lets its times be set.
pub(crate) fn set_modified(path: &Path, time: SystemTime) {
    let mut options = std::fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_WRITE_ATTRIBUTES, and FILE_FLAG_BACKUP_SEMANTICS for folders.
        options.access_mode(0x0100).custom_flags(0x0200_0000);
    }
    #[cfg(not(windows))]
    options.read(true);
    options.open(path).unwrap().set_modified(time).unwrap();
}

/// A link to a folder, for tests: a symbolic link, or on Windows a junction,
/// which needs no special rights and which the system follows the same way.
#[cfg(test)]
pub(crate) fn link_folder(target: impl AsRef<Path>, link: impl AsRef<Path>) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        // `mklink` takes a `/` inside a path for the start of an option, so
        // each path is put together again with the system's separator.
        let plain = |path: &Path| path.components().collect::<PathBuf>();
        let made = std::process::Command::new(r"C:\Windows\System32\cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(plain(link.as_ref()))
            .arg(plain(target.as_ref()))
            .output()?;
        if made.status.success() {
            return Ok(());
        }
        Err(std::io::Error::other(
            String::from_utf8_lossy(&made.stderr).into_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_windows_paths_lose_their_prefix_only_when_plain() {
        assert_eq!(strip_extended(r"\\?\C:\Users\sam"), Some(r"C:\Users\sam"));
        assert_eq!(strip_extended(r"\\?\d:\"), Some(r"d:\"));
        for kept in [
            r"\\?\UNC\server\share",
            r"C:\Users\sam",
            r"\\?\C:",
            "/home/sam",
            "",
        ] {
            assert_eq!(strip_extended(kept), None, "{kept}");
        }
        assert_eq!(
            below(Path::new("/home/sam"), "Library/Application Support"),
            Path::new("/home/sam")
                .join("Library")
                .join("Application Support")
        );
    }

    #[test]
    fn keep_list_covers_the_entry_what_is_inside_it_and_what_contains_it() {
        let env = Env::new(abs("/home/sam")).with_keep([
            abs("/home/sam/.cache/models"),
            abs("/home/sam/Library/Caches/com.example.app/data.db"),
        ]);
        for (path, reason) in [
            ("/home/sam/.cache/models", Some("on your keep list")),
            (
                "/home/sam/.cache/models/big/weights.bin",
                Some("on your keep list"),
            ),
            ("/home/sam/.cache/Models", Some("on your keep list")),
            (
                "/home/sam/.cache",
                Some("contains something on your keep list"),
            ),
            (
                "/home/sam/Library/Caches/com.example.app",
                Some("contains something on your keep list"),
            ),
            // Near misses: a longer name, a sibling, another file in the folder.
            ("/home/sam/.cache/models-old", None),
            ("/home/sam/.cache/thumbnails", None),
            ("/home/sam/Library/Caches/com.example.app/blob", None),
            ("/home/sam/Library/Caches/com.example.app2", None),
        ] {
            assert_eq!(env.kept(&abs(path)), reason, "{path}");
        }
        assert!(
            Env::new(abs("/home/sam"))
                .kept(&abs("/home/sam/.cache/models"))
                .is_none()
        );
    }

    #[test]
    fn an_empty_or_relative_xdg_value_means_the_default() {
        let home = abs("/home/sam");
        let xdg = |value: Option<&str>| xdg_or(value.map(PathBuf::from), &home, ".cache");
        assert_eq!(xdg(None), home.join(".cache"));
        assert_eq!(xdg(Some("")), home.join(".cache"));
        assert_eq!(xdg(Some("cache")), home.join(".cache"));
        assert_eq!(xdg(Some("./x/cache")), home.join(".cache"));
        let set = abs("/data/sam/cache");
        assert_eq!(xdg(Some(&set.to_string_lossy())), set);
    }

    #[test]
    fn depth_counts_segments_and_ignores_letter_case() {
        let depth = |ancestor: &str, path: &str| depth_below(Path::new(ancestor), Path::new(path));
        assert_eq!(depth("/home/sam", "/home/sam"), Some(0));
        assert_eq!(depth("/home/sam", "/home/sam/a/b"), Some(2));
        assert_eq!(depth("/home/sam", "/home/SAM/a"), Some(1));
        assert_eq!(depth("/home/sam", "/home/sammy/a"), None);
        assert_eq!(depth("/home/sam/a", "/home/sam"), None);
    }
}
