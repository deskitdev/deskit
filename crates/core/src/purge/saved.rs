//! The folders a person keeps projects in, saved so that `dkit purge` can
//! be run without naming them each time.
//!
//! Like the keep list it is a plain text file in Deskit's data folder, one
//! full path per line, that can be read and edited by hand.
//!
//! A saved folder is only a place to start looking. It gives purge nothing
//! it would not have if the same path were typed: [`plan`](super::plan)
//! checks it like any other, every limit on what may be taken applies
//! unchanged, and the keep list still wins.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use super::root;
use crate::env::Env;
use crate::fsutil::temp_beside;
use crate::held::full_path;
use crate::{Error, Result};

const FILE_NAME: &str = "purge-folders.txt";
const HEADER: &str = "\
# Deskit purge folders: where `dkit purge` looks when it is run without a
# folder. One full path per line. Manage it with `dkit purge folders`.
";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SavedFolders {
    /// The file the list is stored in.
    pub file: PathBuf,
    /// Sorted, without duplicates.
    pub paths: Vec<PathBuf>,
}

/// A saved folder that cannot be searched right now, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unusable {
    pub path: PathBuf,
    pub reason: String,
}

impl SavedFolders {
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
            // Guessing what a half-understood line means would send purge
            // looking somewhere the person did not ask for.
            let plain = path.is_absolute()
                && !path
                    .components()
                    .any(|part| matches!(part, Component::ParentDir | Component::CurDir));
            if !plain {
                return Err(Error::InvalidSavedFolders {
                    file,
                    line: index + 1,
                });
            }
            paths.push(path);
        }
        paths.sort();
        paths.dedup();
        log::debug!("purge folders: {} saved in {}", paths.len(), file.display());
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

    /// Adds `path`, which may be relative to `base`. It must be a folder
    /// purge could search today: there, and inside the home folder. Returns
    /// the path as stored and whether it was new.
    pub fn add(&mut self, path: &Path, base: &Path, env: &Env) -> Result<(PathBuf, bool)> {
        let path = root(env, &base.join(path))?;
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
        // A saved folder may have been deleted or moved since, so the path
        // exactly as typed is tried as well as where it leads now.
        let typed = base.join(path);
        let resolved = full_path(path, base)?;
        let found = self
            .paths
            .iter()
            .position(|saved| saved == &resolved || saved == &typed);
        Ok(found.map(|index| self.paths.remove(index)))
    }

    /// Sorts the list into folders purge can search now and those it
    /// cannot, each with the reason purge itself would give. A folder that
    /// has been deleted since it was saved should not stop the others from
    /// being searched.
    pub fn usable(&self, env: &Env) -> (Vec<PathBuf>, Vec<Unusable>) {
        let (mut usable, mut unusable) = (Vec::new(), Vec::new());
        for path in &self.paths {
            match root(env, path) {
                Ok(real) => usable.push(real),
                Err(error) => {
                    log::debug!("purge folders: {} not searched: {error}", path.display());
                    unusable.push(Unusable {
                        path: path.clone(),
                        reason: error.to_string(),
                    });
                }
            }
        }
        (usable, unusable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::real_path;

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

        fn folder(&self, relative: &str) -> PathBuf {
            let path = self.path.join(relative);
            fs::create_dir_all(&path).unwrap();
            path
        }
    }

    #[test]
    fn folders_are_saved_sorted_once_each_and_read_back() {
        let home = Home::new();
        let env = home.env();
        let (work, code) = (home.folder("work"), home.folder("code"));
        let mut list = SavedFolders::load(&env).unwrap();
        assert!(list.paths.is_empty() && !list.file.exists());

        assert_eq!(
            list.add(Path::new("work"), &home.path, &env).unwrap(),
            (work.clone(), true)
        );
        assert_eq!(
            list.add(&code, Path::new("/"), &env).unwrap(),
            (code.clone(), true)
        );
        // Again, written another way, changes nothing.
        let again = list.add(Path::new("./code/../code"), &home.path, &env);
        assert_eq!(again.unwrap(), (code.clone(), false));
        assert_eq!(list.paths, [code.clone(), work.clone()]);
        list.save().unwrap();

        let loaded = SavedFolders::load(&env).unwrap();
        assert_eq!(loaded, list);
        assert_eq!(loaded.file, SavedFolders::file_for(&env));
        let text = fs::read_to_string(&list.file).unwrap();
        assert!(text.starts_with("# Deskit purge folders"), "{text}");
        assert!(!temp_beside(&list.file).exists());

        assert_eq!(
            list.remove(Path::new("work"), &home.path).unwrap(),
            Some(work)
        );
        assert_eq!(list.remove(Path::new("never"), &home.path).unwrap(), None);
        assert_eq!(list.paths, [code]);
    }

    #[test]
    fn only_a_folder_purge_could_search_can_be_saved() {
        let home = Home::new();
        let env = home.env();
        let outside = tempfile::tempdir().unwrap();
        fs::write(home.path.join("notes.txt"), "x").unwrap();
        let mut list = SavedFolders::load(&env).unwrap();

        assert!(matches!(
            list.add(Path::new("missing"), &home.path, &env),
            Err(Error::NotFound(_))
        ));
        assert!(matches!(
            list.add(Path::new("notes.txt"), &home.path, &env),
            Err(Error::NotADirectory(_))
        ));
        assert!(matches!(
            list.add(outside.path(), &home.path, &env),
            Err(Error::OutsideHome(_))
        ));
        assert!(list.paths.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_saved_as_the_folder_it_leads_to_and_not_past_home() {
        let home = Home::new();
        let env = home.env();
        let real = home.folder("disk/code");
        std::os::unix::fs::symlink(&real, home.path.join("code")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), home.path.join("elsewhere")).unwrap();

        let mut list = SavedFolders::load(&env).unwrap();
        assert_eq!(
            list.add(Path::new("code"), &home.path, &env).unwrap().0,
            real
        );
        // A link inside home that leads out of it is still outside.
        assert!(matches!(
            list.add(Path::new("elsewhere"), &home.path, &env),
            Err(Error::OutsideHome(_))
        ));
    }

    #[test]
    fn a_folder_that_has_gone_is_set_aside_and_can_still_be_removed() {
        let home = Home::new();
        let env = home.env();
        let (code, old) = (home.folder("code"), home.folder("old"));
        let mut list = SavedFolders::load(&env).unwrap();
        list.add(&code, &home.path, &env).unwrap();
        list.add(&old, &home.path, &env).unwrap();
        fs::remove_dir(&old).unwrap();

        let (usable, unusable) = list.usable(&env);
        assert_eq!(usable, [code]);
        assert_eq!(unusable.len(), 1);
        assert_eq!(unusable[0].path, old);
        assert!(unusable[0].reason.contains("does not exist"));

        assert_eq!(
            list.remove(Path::new("old"), &home.path).unwrap(),
            Some(old)
        );
    }

    #[test]
    fn a_file_that_cannot_be_understood_is_an_error() {
        let home = Home::new();
        let env = home.env();
        let file = SavedFolders::file_for(&env);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let good = crate::env::abs("/home/sam/code");
        let line = good.display();
        fs::write(&file, format!("# note\n\n  {line}  \n{line}\n")).unwrap();
        let loaded = SavedFolders::load(&env).unwrap();
        assert_eq!(loaded.paths.as_slice(), std::slice::from_ref(&good));

        let climbing = format!("{}/../other", crate::env::abs("/home/sam").display());
        for bad in ["code", "~/code", climbing.as_str()] {
            fs::write(&file, format!("{line}\n{bad}\n")).unwrap();
            let error = SavedFolders::load(&env).unwrap_err();
            assert!(
                matches!(error, Error::InvalidSavedFolders { line: 2, .. }),
                "{bad}"
            );
            assert!(error.to_string().contains("dkit purge"), "{error}");
        }
    }
}
