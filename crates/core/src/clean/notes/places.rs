//! The closed list of places a note can be about, each with where it was
//! seen. A place is added only once it has been seen on a real machine,
//! with its owner's own way of removing it found in that owner's `--help`
//! or documentation; never from memory, never from another cleanup tool.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::{Handler, Note};
use crate::env::{Env, below, real_path};
use crate::fsutil::{disk_size, measure_alone};

pub(super) struct Place {
    pub id: &'static str,
    /// Below the home folder, `/`-separated.
    pub rel: &'static str,
    pub title: &'static str,
    pub kind: Kind,
    pub handled_by: Handler,
    pub command: Option<&'static str>,
    pub place: Option<&'static str>,
    pub cost: &'static str,
}

pub(super) enum Kind {
    /// One file, counted by the blocks it holds on the disk. A virtual
    /// machine's disk is a sparse file whose length can be ten times that.
    DiskImage,
    /// Folders directly inside, each one thing (a version, a device): a
    /// note from `from` of them on. One toolchain is the one in use, so it
    /// is nothing to act on.
    Entries { from: u64 },
    /// Folders named for a product and a version, `PhpStorm2026.2`: a note
    /// for the products that have two versions or more, since only then can
    /// one of them be left over.
    ProductVersions,
}

/// Every place, on every system, for the tests.
pub(super) const ALL: &[Place] = &[
    // Seen on macOS 26 with OrbStack: `data.img.raw` beside `swap.img`,
    // 995 GB long and 63.9 GB on disk. `docker` may point at another tool
    // (its current context), so the command names OrbStack's context, which
    // OrbStack sets up (`docker context ls`). Deskit never runs it.
    Place {
        id: "orbstack_disk",
        rel: "Library/Group Containers/HUAQ24HBR6.dev.orbstack/data/data.img.raw",
        title: "OrbStack's disk",
        kind: Kind::DiskImage,
        handled_by: Handler::Tool,
        command: Some("docker --context orbstack system df"),
        place: None,
        cost: "What its containers, images, volumes and machines hold, some of it yours.",
    },
    // Seen on macOS 26. `rustup toolchain --help`: "uninstall  Uninstall the
    // given toolchains"; `rustup toolchain list` names them.
    Place {
        id: "rustup_toolchains",
        rel: ".rustup/toolchains",
        title: "Rust toolchains (rustup)",
        kind: Kind::Entries { from: 2 },
        handled_by: Handler::Tool,
        command: Some("rustup toolchain uninstall <name>"),
        place: None,
        cost: "Downloaded again when needed; a project pinned to one waits for it.",
    },
    // Seen on macOS 26. `pyenv help uninstall`: "Usage: pyenv uninstall
    // <version>"; `pyenv versions` names them.
    Place {
        id: "pyenv_versions",
        rel: ".pyenv/versions",
        title: "Python versions (pyenv)",
        kind: Kind::Entries { from: 2 },
        handled_by: Handler::Tool,
        command: Some("pyenv uninstall <version>"),
        place: None,
        cost: "Built again when needed; a project pinned to one waits for it.",
    },
    // Seen on macOS 26, the folder `uv python dir` names: one folder per
    // version, with links named for the minor version (not counted) and
    // hidden entries of uv's own. `uv python --help`: "uninstall
    // Uninstall Python versions".
    Place {
        id: "uv_python_versions",
        rel: ".local/share/uv/python",
        title: "Python versions (uv)",
        kind: Kind::Entries { from: 2 },
        handled_by: Handler::Tool,
        command: Some("uv python uninstall <version>"),
        place: None,
        cost: "Downloaded again when needed; a project pinned to one waits for it.",
    },
    // Seen on macOS 26: a folder per product and version beside folders of
    // JetBrains' own (`Toolbox`, `consentOptions`). JetBrains' documentation
    // ("Directories used by the IDE") says these stay until removed by hand,
    // with Help › Delete Leftover IDE Directories in each IDE.
    Place {
        id: "jetbrains_settings",
        rel: "Library/Application Support/JetBrains",
        title: "JetBrains settings",
        kind: Kind::ProductVersions,
        handled_by: Handler::Tool,
        command: None,
        place: Some("Help › Delete Leftover IDE Directories"),
        cost: "That version's settings and plugins.",
    },
    // Seen on macOS 26 (holding no device there, only `device_set.plist`).
    // `xcrun simctl help delete`: "Specifying unavailable will delete
    // devices that are not supported by the current Xcode SDK". Deskit never
    // runs `xcrun`, which opens an install dialog on a Mac without Xcode.
    Place {
        id: "simulator_devices",
        rel: "Library/Developer/CoreSimulator/Devices",
        title: "Simulator devices",
        kind: Kind::Entries { from: 1 },
        handled_by: Handler::Tool,
        command: Some("xcrun simctl delete unavailable"),
        place: None,
        cost: "A device is made again in Xcode; what apps stored in it is gone.",
    },
];

/// The places this system has. All of them are macOS's so far: none has
/// been seen on another system yet.
pub(super) fn for_this_system() -> &'static [Place] {
    if cfg!(target_os = "macos") { ALL } else { &[] }
}

const UNREADABLE: &str =
    "could not be read; on macOS, Full Disk Access for the terminal may let it";

impl Place {
    /// The note for this place, or `None` when there is nothing to say:
    /// absent, reached through a link, or too few to act on.
    pub fn look(&self, env: &Env) -> Option<Note> {
        let started = Instant::now();
        let path = below(env.home(), self.rel);
        let found = self.found(env, &path);
        let said = match &found {
            Some(note) => match (note.bytes, note.count) {
                (Some(bytes), Some(count)) => format!("{count} found, {bytes} bytes"),
                (Some(bytes), None) => format!("found, {bytes} bytes"),
                (None, _) => "found, no size: it could not be read".to_string(),
            },
            None => "nothing to say".to_string(),
        };
        log::debug!(
            "clean: note {}: {said} ({} ms)",
            self.id,
            started.elapsed().as_millis()
        );
        found
    }

    fn found(&self, env: &Env, path: &Path) -> Option<Note> {
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return None,
            Err(_) => return Some(self.note(None, None, vec![path.to_path_buf()])),
        };
        if meta.file_type().is_symlink() || !self.reached_directly(env, path) {
            log::debug!("clean: note {}: a link on the way, not measured", self.id);
            return None;
        }
        match self.kind {
            Kind::DiskImage => {
                let bytes = disk_size(&meta);
                (meta.is_file() && bytes > 0)
                    .then(|| self.note(Some(bytes), None, vec![path.to_path_buf()]))
            }
            Kind::Entries { from } => {
                if !meta.is_dir() {
                    return None;
                }
                let Some(entries) = folders_in(path) else {
                    return Some(self.note(None, None, vec![path.to_path_buf()]));
                };
                (entries.len() as u64 >= from).then(|| self.measured(entries))
            }
            Kind::ProductVersions => {
                if !meta.is_dir() {
                    return None;
                }
                let Some(entries) = folders_in(path) else {
                    return Some(self.note(None, None, vec![path.to_path_buf()]));
                };
                let products: Vec<(&str, &PathBuf)> = entries
                    .iter()
                    .filter_map(|path| {
                        let name = path.file_name()?.to_str()?;
                        Some((product_of(name)?, path))
                    })
                    .collect();
                let several: Vec<PathBuf> = products
                    .iter()
                    .filter(|(product, _)| {
                        products
                            .iter()
                            .filter(|(other, _)| other == product)
                            .count()
                            > 1
                    })
                    .map(|(_, path)| (*path).clone())
                    .collect();
                (!several.is_empty()).then(|| self.measured(several))
            }
        }
    }

    /// Whether the place is where it is named, with no link in a folder
    /// above it that would make it somewhere else.
    fn reached_directly(&self, env: &Env, path: &Path) -> bool {
        let (Ok(home), Some(parent), Some(name)) =
            (real_path(env.home()), path.parent(), path.file_name())
        else {
            return false;
        };
        let Ok(real_parent) = real_path(parent) else {
            return false;
        };
        let expected = below(&home, self.rel);
        real_parent
            .join(name)
            .to_string_lossy()
            .eq_ignore_ascii_case(&expected.to_string_lossy())
    }

    fn measured(&self, paths: Vec<PathBuf>) -> Note {
        let bytes = paths.iter().map(|path| measure_alone(path).bytes).sum();
        self.note(Some(bytes), Some(paths.len() as u64), paths)
    }

    fn note(&self, bytes: Option<u64>, count: Option<u64>, paths: Vec<PathBuf>) -> Note {
        Note {
            id: self.id,
            title: self.title,
            bytes,
            count,
            paths,
            handled_by: self.handled_by,
            command: self.command,
            place: self.place,
            cost: self.cost,
            why_no_size: bytes.is_none().then_some(UNREADABLE),
        }
    }
}

/// The folders directly in `dir`, each a real folder and not hidden, by
/// name. `None` when `dir` cannot be listed.
fn folders_in(dir: &Path) -> Option<Vec<PathBuf>> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path())
        .collect();
    found.sort();
    Some(found)
}

/// `PhpStorm` for `PhpStorm2026.2`: letters, then a four-digit year, a dot
/// and a number. Anything else is not a product's version folder.
pub(super) fn product_of(name: &str) -> Option<&str> {
    let at = name.find(|c: char| c.is_ascii_digit())?;
    let (product, version) = name.split_at(at);
    let (year, minor) = version.split_once('.')?;
    let product_ok = !product.is_empty() && product.chars().all(|c| c.is_ascii_alphabetic());
    let version_ok = year.len() == 4
        && year.chars().all(|c| c.is_ascii_digit())
        && !minor.is_empty()
        && minor.chars().all(|c| c.is_ascii_digit());
    (product_ok && version_ok).then_some(product)
}
