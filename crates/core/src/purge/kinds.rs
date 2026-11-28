//! The kinds of folder purge can recognise.

use std::path::Path;

use serde::Serialize;

use crate::held::Recovery;

/// One kind of folder purge knows how to recognise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Kind {
    pub id: &'static str,
    /// The folder's exact name.
    pub folder: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub recovery: Recovery,
    /// Files that must sit next to the folder, in the project.
    pub beside: &'static [&'static str],
    /// Entries that must exist inside the folder.
    pub inside: &'static [&'static str],
}

/// Every kind purge looks for. A name alone is never enough: each needs
/// evidence, beside it or inside it, that a tool made the folder and can
/// make it again.
pub const KINDS: &[Kind] = &[
    Kind {
        id: "node-modules",
        folder: "node_modules",
        name: "Node packages",
        description: "Installed by npm, pnpm, Yarn or Bun. `install` brings them back.",
        recovery: Recovery::Download,
        beside: &["package.json"],
        inside: &[],
    },
    Kind {
        id: "rust-target",
        folder: "target",
        name: "Rust build output",
        description: "Compiled by Cargo. The next build recreates it from scratch.",
        recovery: Recovery::Slow,
        beside: &["Cargo.toml"],
        inside: &["CACHEDIR.TAG"],
    },
    Kind {
        id: "python-venv",
        folder: ".venv",
        name: "Python environments",
        description: "A virtual environment. Recreate it and install the packages again.",
        recovery: Recovery::Download,
        beside: &[],
        inside: &["pyvenv.cfg"],
    },
    Kind {
        id: "composer-vendor",
        folder: "vendor",
        name: "PHP packages",
        description: "Installed by Composer. `composer install` brings them back.",
        recovery: Recovery::Download,
        beside: &["composer.json"],
        inside: &["autoload.php", "composer"],
    },
    Kind {
        id: "next-build",
        folder: ".next",
        name: "Next.js build output",
        description: "Built by Next.js. The next build or dev run recreates it.",
        recovery: Recovery::Slow,
        beside: &["package.json"],
        inside: &[],
    },
    Kind {
        id: "turbo-cache",
        folder: ".turbo",
        name: "Turborepo cache",
        description: "Task results cached by Turborepo. Tasks run in full once, then cache again.",
        recovery: Recovery::Slow,
        beside: &["package.json"],
        inside: &[],
    },
    Kind {
        id: "pytest-cache",
        folder: ".pytest_cache",
        name: "pytest cache",
        description: "Bookkeeping from earlier test runs. pytest recreates it.",
        recovery: Recovery::Automatic,
        beside: &[],
        inside: &["CACHEDIR.TAG"],
    },
    Kind {
        id: "ruff-cache",
        folder: ".ruff_cache",
        name: "Ruff cache",
        description: "Lint results cached by Ruff. It recreates them on the next run.",
        recovery: Recovery::Automatic,
        beside: &[],
        inside: &["CACHEDIR.TAG"],
    },
];

impl Kind {
    pub(crate) fn named(folder: &str) -> Option<&'static Kind> {
        KINDS.iter().find(|kind| kind.folder == folder)
    }

    /// Whether `path` still has the evidence this kind needs.
    pub(crate) fn matches(&self, path: &Path) -> bool {
        let Some(project) = path.parent() else {
            return false;
        };
        self.beside.iter().all(|file| project.join(file).is_file())
            && self
                .inside
                .iter()
                .all(|entry| path.join(entry).symlink_metadata().is_ok())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn kinds_are_well_formed() {
        let mut ids = HashSet::new();
        let mut folders = HashSet::new();
        for kind in KINDS {
            assert!(
                ids.insert(kind.id) && folders.insert(kind.folder),
                "{}",
                kind.id
            );
            // A name alone must never be enough.
            assert!(
                !kind.beside.is_empty() || !kind.inside.is_empty(),
                "{}",
                kind.id
            );
            assert!(!kind.name.is_empty() && !kind.description.is_empty());
        }
    }
}
