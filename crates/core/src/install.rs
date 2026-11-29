//! How this copy of `dkit` got onto the machine, worked out from where the
//! program file is.
//!
//! [`update`](crate::update) and [`remove`](crate::remove) both need to
//! know: a copy that a package manager put in place is that manager's to
//! replace or delete, and Deskit only says which command does it.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::env::real_path;
use crate::{Error, Result};

/// The name Homebrew knows Deskit by, as the README gives it.
const BREW_NAME: &str = "deskitdev/tap/deskit";
const CARGO_INSTALL: &str = "cargo install --git https://github.com/deskitdev/deskit deskit";

/// Where Homebrew lives when it is not under `/usr/local`, whose `Cellar`
/// folder gives it away there.
const BREW_PREFIXES: &[&str] = &["/opt/homebrew", "/home/linuxbrew/.linuxbrew"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    /// A file on its own, as the install script leaves it. Deskit may
    /// replace or delete it.
    Standalone,
    Homebrew,
    /// In cargo's folder for installed programs.
    Cargo,
    /// In a folder cargo builds into: someone is working on Deskit itself.
    Build,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Install {
    /// The program file itself, with links resolved.
    pub path: PathBuf,
    pub origin: Origin,
}

impl Install {
    /// Works out where the running program came from. `exe` is the program
    /// as the system reports it; `cargo_home` is `CARGO_HOME` when set.
    pub fn locate(exe: &Path, home: &Path, cargo_home: Option<&Path>) -> Result<Self> {
        let path = real_path(exe).map_err(|e| {
            Error::io(
                format!("cannot find the dkit program at {}", exe.display()),
                e,
            )
        })?;
        let origin = origin_of(&path, home, cargo_home);
        log::debug!("install: {} is a {origin:?} copy", path.display());
        Ok(Self { path, origin })
    }

    /// One line saying where this copy came from, for a copy Deskit leaves
    /// to something else. `None` for a copy of its own.
    pub fn managed_by(&self) -> Option<&'static str> {
        match self.origin {
            Origin::Standalone => None,
            Origin::Homebrew => Some("was installed with Homebrew"),
            Origin::Cargo => Some("was installed with cargo"),
            Origin::Build => Some("is a development build in a cargo build folder"),
        }
    }

    /// The command that brings this copy up to date, when it is not Deskit's
    /// to replace.
    pub fn update_command(&self) -> Option<String> {
        match self.origin {
            Origin::Standalone => None,
            Origin::Homebrew => Some(format!("brew upgrade {BREW_NAME}")),
            Origin::Cargo => Some(CARGO_INSTALL.to_string()),
            Origin::Build => Some("cargo build".to_string()),
        }
    }

    /// The command that removes this copy, when it is not Deskit's to delete.
    pub fn uninstall_command(&self) -> Option<String> {
        match self.origin {
            Origin::Standalone | Origin::Build => None,
            Origin::Homebrew => Some(format!("brew uninstall {BREW_NAME}")),
            Origin::Cargo => Some("cargo uninstall deskit".to_string()),
        }
    }
}

fn origin_of(path: &Path, home: &Path, cargo_home: Option<&Path>) -> Origin {
    let in_cellar = path.components().any(|part| part.as_os_str() == "Cellar");
    if in_cellar || BREW_PREFIXES.iter().any(|prefix| path.starts_with(prefix)) {
        return Origin::Homebrew;
    }
    let Some(folder) = path.parent() else {
        return Origin::Standalone;
    };
    let cargo_bins = [
        cargo_home.map(|cargo| cargo.join("bin")),
        Some(home.join(".cargo").join("bin")),
    ];
    for bin in cargo_bins.into_iter().flatten() {
        // The program's path is link-free, so the folder is compared in
        // the same form when it exists.
        if real_path(&bin).unwrap_or(bin) == folder {
            return Origin::Cargo;
        }
    }
    // Cargo leaves this file in every folder it builds into.
    if folder.join(".cargo-lock").is_file() {
        return Origin::Build;
    }
    Origin::Standalone
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn program(root: &Path, relative: &str) -> PathBuf {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "x").unwrap();
        path
    }

    #[test]
    fn the_folder_a_copy_is_in_says_where_it_came_from() {
        let dir = tempfile::tempdir().unwrap();
        let root = real_path(dir.path()).unwrap();
        let home = root.join("home");
        let elsewhere = root.join("rust");
        let locate = |relative: &str| {
            Install::locate(&program(&root, relative), &home, Some(&elsewhere)).unwrap()
        };

        let own = locate("home/.local/bin/dkit");
        assert_eq!(own.origin, Origin::Standalone);
        assert_eq!(own.path, home.join(".local/bin/dkit"));
        assert!(own.update_command().is_none() && own.uninstall_command().is_none());
        assert!(own.managed_by().is_none());

        let brewed = locate("brew/Cellar/deskit/0.1.0/bin/dkit");
        assert_eq!(brewed.origin, Origin::Homebrew);
        assert_eq!(
            brewed.update_command().unwrap(),
            "brew upgrade deskitdev/tap/deskit"
        );
        assert_eq!(
            brewed.uninstall_command().unwrap(),
            "brew uninstall deskitdev/tap/deskit"
        );

        for relative in ["home/.cargo/bin/dkit", "rust/bin/dkit"] {
            let cargo = locate(relative);
            assert_eq!(cargo.origin, Origin::Cargo, "{relative}");
            assert!(
                cargo
                    .update_command()
                    .unwrap()
                    .starts_with("cargo install ")
            );
            assert_eq!(cargo.uninstall_command().unwrap(), "cargo uninstall deskit");
        }

        fs::create_dir_all(root.join("src/target/debug")).unwrap();
        fs::write(root.join("src/target/debug/.cargo-lock"), "").unwrap();
        let built = locate("src/target/debug/dkit");
        assert_eq!(built.origin, Origin::Build);
        assert!(built.uninstall_command().is_none());

        // Near misses: a name that only resembles one of the above.
        for relative in [
            "home/.cargo/dkit",
            "home/.cargo/bin/nested/dkit",
            "home/cellar/bin/dkit",
            "home/Cellar-old/bin/dkit",
            "rust/dkit",
        ] {
            assert_eq!(locate(relative).origin, Origin::Standalone, "{relative}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_homebrew_is_a_homebrew_copy() {
        let dir = tempfile::tempdir().unwrap();
        let root = real_path(dir.path()).unwrap();
        let real = program(&root, "brew/Cellar/deskit/0.1.0/bin/dkit");
        fs::create_dir_all(root.join("brew/bin")).unwrap();
        let link = root.join("brew/bin/dkit");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let found = Install::locate(&link, &root.join("home"), None).unwrap();
        assert_eq!((found.origin, found.path), (Origin::Homebrew, real));

        assert!(Install::locate(&root.join("missing/dkit"), &root, None).is_err());
    }
}
