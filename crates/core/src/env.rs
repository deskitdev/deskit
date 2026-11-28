//! The machine as the engine sees it: where home is, the named locations
//! rules can refer to, and what the user has said to keep.
//!
//! Everything that touches the filesystem takes an [`Env`] instead of asking
//! the system, so tests can build one over a temp folder and nothing in them
//! ever reaches the real home.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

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
            self.home.join("Library/Application Support/Deskit")
        } else if cfg!(windows) {
            self.vars
                .get("LOCALAPPDATA")
                .cloned()
                .unwrap_or_else(|| self.home.join("AppData/Local"))
                .join("Deskit")
        } else {
            self.vars
                .get("XDG_DATA_HOME")
                .cloned()
                .unwrap_or_else(|| self.home.join(".local/share"))
                .join("deskit")
        }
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
            .and_then(|p| p.canonicalize().ok())
            .ok_or(Error::NoHome)?;

        let mut env = Self::new(&home);
        let mut add = |name: &str, path: Option<PathBuf>| {
            // Unusable locations are left out, which disables rules using them.
            if let Some(path) = path.filter(|p| p.is_absolute()) {
                if let Ok(path) = path.canonicalize() {
                    env.vars.insert(name.to_string(), path);
                }
            }
        };
        let from_env = |name: &str| std::env::var_os(name).map(PathBuf::from);
        if cfg!(windows) {
            add("LOCALAPPDATA", from_env("LOCALAPPDATA"));
            add("APPDATA", from_env("APPDATA"));
        } else {
            add("TMPDIR", from_env("TMPDIR"));
            add("XDG_DATA_HOME", from_env("XDG_DATA_HOME"));
            add(
                "XDG_CACHE_HOME",
                from_env("XDG_CACHE_HOME").or_else(|| Some(home.join(".cache"))),
            );
        }
        Ok(env)
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_list_covers_the_entry_what_is_inside_it_and_what_contains_it() {
        let env = Env::new("/home/sam").with_keep([
            PathBuf::from("/home/sam/.cache/models"),
            PathBuf::from("/home/sam/Library/Caches/com.example.app/data.db"),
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
            assert_eq!(env.kept(Path::new(path)), reason, "{path}");
        }
        assert!(
            Env::new("/home/sam")
                .kept(Path::new("/home/sam/.cache/models"))
                .is_none()
        );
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
