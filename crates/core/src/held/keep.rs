//! The keep list: folders and files the user has said must never be cleaned.
//!
//! It is a plain text file in Deskit's data folder, one full path per line,
//! so it can be read and edited by hand. A file that cannot be understood is
//! an error rather than an empty list: cleaning something the user asked to
//! keep is worse than not cleaning at all.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use crate::env::{Env, real_path};
use crate::fsutil::temp_beside;
use crate::{Error, Result};

const FILE_NAME: &str = "keep.txt";
const HEADER: &str = "\
# Deskit keep list: nothing listed here, or inside a folder listed here, is
# ever cleaned. One full path per line. Manage it with `dkit keep`.
";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeepList {
    /// The file the list is stored in.
    pub file: PathBuf,
    /// Sorted, without duplicates.
    pub paths: Vec<PathBuf>,
}

impl KeepList {
    /// Where the list for `env` is stored, whether or not it exists yet.
    pub fn file_for(env: &Env) -> PathBuf {
        env.data_dir().join(FILE_NAME)
    }

    /// Reads the list for `env`. A missing file is an empty list.
    pub fn load(env: &Env) -> Result<Self> {
        let file = Self::file_for(env);
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(Error::io(format!("cannot read {}", file.display()), e)),
        };
        let mut paths = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let path = PathBuf::from(line);
            if !is_plain_absolute(&path) {
                return Err(Error::InvalidKeepList {
                    file,
                    line: index + 1,
                });
            }
            paths.push(path);
        }
        paths.sort();
        paths.dedup();
        log::debug!("keep list: {} entries from {}", paths.len(), file.display());
        Ok(Self { file, paths })
    }

    /// Writes the list back so that a crash never leaves half a file behind.
    pub fn save(&self) -> Result<()> {
        let fail = |e| Error::io(format!("cannot write {}", self.file.display()), e);
        if let Some(parent) = self.file.parent() {
            fs::create_dir_all(parent).map_err(fail)?;
        }
        let mut text = String::from(HEADER);
        for path in &self.paths {
            text.push_str(&path.to_string_lossy());
            text.push('\n');
        }
        let temp = temp_beside(&self.file);
        fs::write(&temp, text)
            .and_then(|()| fs::rename(&temp, &self.file))
            .map_err(fail)
    }

    /// Adds `path`, which may be relative to `base`. Returns the path as
    /// stored and whether it was new.
    pub fn add(&mut self, path: &Path, base: &Path) -> Result<(PathBuf, bool)> {
        let path = resolve(path, base)?;
        let new = !self.paths.contains(&path);
        if new {
            self.paths.push(path.clone());
            self.paths.sort();
        }
        Ok((path, new))
    }

    /// Removes `path`, which may be relative to `base`. Returns the path as
    /// it was stored, or `None` when it was not on the list.
    pub fn remove(&mut self, path: &Path, base: &Path) -> Result<Option<PathBuf>> {
        // An entry is stored resolved, but what it pointed at may have moved
        // since, so the path exactly as typed is tried as well.
        let typed = base.join(path);
        let resolved = resolve(path, base)?;
        let found = self
            .paths
            .iter()
            .position(|kept| kept == &resolved || kept == &typed);
        Ok(found.map(|index| self.paths.remove(index)))
    }
}

/// The full, link-free form of `path`, which may be relative to `base`, so
/// it compares equal to the paths a clean works with. The path itself does
/// not have to exist: it may be something not created yet, or something a
/// clean has moved away.
pub fn full_path(path: &Path, base: &Path) -> Result<PathBuf> {
    resolve(path, base)
}

fn resolve(path: &Path, base: &Path) -> Result<PathBuf> {
    let full = base.join(path);
    if let Ok(real) = real_path(&full) {
        return Ok(real);
    }
    let through_parent = full
        .parent()
        .and_then(|parent| real_path(parent).ok())
        .zip(full.file_name())
        .map(|(parent, name)| parent.join(name));
    match through_parent {
        Some(real) => Ok(real),
        None if is_plain_absolute(&full) => Ok(full),
        None => Err(Error::InvalidKeepPath(path.to_path_buf())),
    }
}

fn is_plain_absolute(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
}

#[cfg(test)]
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
            Self { _dir: dir, path }
        }

        fn env(&self) -> Env {
            Env::new(&self.path)
        }
    }

    #[test]
    fn a_missing_file_is_an_empty_list_and_saving_creates_it() {
        let home = Home::new();
        let mut list = KeepList::load(&home.env()).unwrap();
        assert!(list.paths.is_empty());
        assert!(!list.file.exists());

        fs::create_dir_all(home.path.join(".cache/models")).unwrap();
        let (stored, new) = list.add(Path::new(".cache/models"), &home.path).unwrap();
        assert_eq!((stored, new), (home.path.join(".cache/models"), true));
        // Adding it again, by its full path this time, changes nothing.
        let again = list.add(&home.path.join(".cache/models"), Path::new("/"));
        assert!(!again.unwrap().1);
        list.save().unwrap();

        let loaded = KeepList::load(&home.env()).unwrap();
        assert_eq!(loaded, list);
        assert!(
            fs::read_to_string(&list.file)
                .unwrap()
                .starts_with("# Deskit")
        );
    }

    #[test]
    fn paths_that_do_not_exist_yet_can_be_kept_and_removed() {
        let home = Home::new();
        let mut list = KeepList::load(&home.env()).unwrap();
        let future = home.path.join("not/there/yet");
        assert_eq!(
            list.add(&future, &home.path).unwrap(),
            (future.clone(), true)
        );
        assert_eq!(list.remove(&future, &home.path).unwrap(), Some(future));
        assert_eq!(
            list.remove(Path::new("never-added"), &home.path).unwrap(),
            None
        );
        // Unix cannot follow `..` out of a folder that is not there. Windows
        // works such a path out without looking, so there it is simply a path.
        if cfg!(unix) {
            assert!(matches!(
                list.add(Path::new("missing/../../x"), &home.path),
                Err(Error::InvalidKeepPath(_))
            ));
        }
        assert!(list.paths.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_path_through_a_link_is_stored_where_it_really_is() {
        let home = Home::new();
        fs::create_dir_all(home.path.join("real/cache")).unwrap();
        std::os::unix::fs::symlink(home.path.join("real"), home.path.join("link")).unwrap();
        let mut list = KeepList::load(&home.env()).unwrap();
        let (stored, _) = list.add(Path::new("link/cache"), &home.path).unwrap();
        assert_eq!(stored, home.path.join("real/cache"));
    }

    #[test]
    fn a_file_that_cannot_be_understood_is_an_error() {
        let home = Home::new();
        let env = home.env();
        let file = env.data_dir().join(FILE_NAME);
        fs::create_dir_all(file.parent().unwrap()).unwrap();

        let kept = crate::env::abs("/home/sam/.cache/a");
        let line = kept.display();
        fs::write(&file, format!("# note\n\n{line}\n  {line}  \n")).unwrap();
        let list = KeepList::load(&env).unwrap();
        assert_eq!(list.paths.as_slice(), std::slice::from_ref(&kept));

        let climbing = format!("{}/../other", crate::env::abs("/home/sam").display());
        for bad in ["relative/path", "~/.cache/a", climbing.as_str()] {
            fs::write(&file, format!("{line}\n{bad}\n")).unwrap();
            assert!(
                matches!(
                    KeepList::load(&env),
                    Err(Error::InvalidKeepList { line: 2, .. })
                ),
                "{bad}"
            );
        }
    }
}
