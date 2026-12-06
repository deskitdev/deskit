use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use super::places::{ALL, Kind, Place, product_of};
use super::*;
use crate::clean::{Coverage, Options, plan, rules};
use crate::env::{below, real_path};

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

    fn file(&self, relative: &str, len: usize) -> PathBuf {
        let path = below(&self.path, relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, vec![1u8; len]).unwrap();
        path
    }

    fn env(&self) -> Env {
        Env::new(&self.path)
    }

    /// Every note, waiting as long as it takes.
    fn notes(&self) -> Notes {
        start_with(looks(&self.env())).wait(Duration::from_secs(3600))
    }

    fn note(&self, id: &str) -> Option<Note> {
        place(id).look(&self.env())
    }
}

fn place(id: &str) -> &'static Place {
    ALL.iter().find(|place| place.id == id).unwrap()
}

/// Every place, whatever system the test runs on.
fn looks(env: &Env) -> Vec<Look> {
    ALL.iter()
        .map(|place| {
            let env = env.clone();
            let look: Box<dyn FnOnce() -> Option<Note> + Send> = Box::new(move || place.look(&env));
            (place.id, look)
        })
        .collect()
}

#[test]
fn a_place_that_is_absent_gives_no_note() {
    let home = Home::new();
    let notes = home.notes();
    assert!(notes.notes.is_empty(), "{notes:?}");
    assert!(notes.unfinished.is_empty());
    // An empty folder is nothing to act on either.
    fs::create_dir_all(home.path.join(".pyenv/versions")).unwrap();
    fs::create_dir_all(home.path.join("Library/Developer/CoreSimulator/Devices")).unwrap();
    home.file(
        "Library/Developer/CoreSimulator/Devices/device_set.plist",
        300,
    );
    assert!(home.notes().notes.is_empty());
}

// NTFS makes a file sparse only when asked, so a 50 GB length is 50 GB
// written there: the image's places are macOS's in any case.
#[cfg(unix)]
#[test]
fn a_sparse_disk_image_is_counted_by_what_it_holds_on_disk_not_its_length() {
    let home = Home::new();
    let image = below(&home.path, place("orbstack_disk").rel);
    fs::create_dir_all(image.parent().unwrap()).unwrap();
    let file = fs::File::create(&image).unwrap();
    file.set_len(50 * 1024 * 1024 * 1024).unwrap();
    use std::io::Write;
    (&file).write_all(&[1u8; 64 * 1024]).unwrap();
    drop(file);
    let length = fs::metadata(&image).unwrap().len();

    let note = home.note("orbstack_disk").unwrap();
    let bytes = note.bytes.unwrap();
    assert!(bytes > 0);
    // On a filesystem without sparse files the two are equal; on APFS, ext4
    // and NTFS the image holds a sliver of its length.
    assert!(bytes <= length, "{bytes} > {length}");
    if cfg!(unix) {
        assert!(bytes < length / 100, "{bytes} of {length}");
    }
    assert_eq!(note.paths, [image]);
    assert_eq!(note.count, None);
    assert_eq!(note.handled_by, Handler::Tool);
    assert_eq!(note.command, Some("docker --context orbstack system df"));
}

#[test]
fn one_toolchain_is_not_a_note_and_two_are() {
    let home = Home::new();
    home.file(".pyenv/versions/3.12.2/bin/python", 10_000);
    assert_eq!(home.note("pyenv_versions"), None);

    home.file(".pyenv/versions/3.14.2/bin/python", 20_000);
    let note = home.note("pyenv_versions").unwrap();
    assert_eq!(note.count, Some(2));
    assert!(note.bytes.unwrap() >= 30_000);
    assert_eq!(note.command, Some("pyenv uninstall <version>"));
    let names: Vec<_> = note
        .paths
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["3.12.2", "3.14.2"]);

    // uv's own hidden entries and its links named for a minor version are
    // not versions.
    home.file(".local/share/uv/python/.lock", 0);
    home.file(".local/share/uv/python/.temp/x", 10);
    home.file(
        ".local/share/uv/python/cpython-3.12.13-macos-aarch64-none/bin/python3",
        1_000,
    );
    assert_eq!(home.note("uv_python_versions"), None);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            home.path
                .join(".local/share/uv/python/cpython-3.12.13-macos-aarch64-none"),
            home.path
                .join(".local/share/uv/python/cpython-3.12-macos-aarch64-none"),
        )
        .unwrap();
        assert_eq!(home.note("uv_python_versions"), None);
    }
    home.file(
        ".local/share/uv/python/cpython-3.13.18-macos-aarch64-none/bin/python3",
        1_000,
    );
    assert_eq!(home.note("uv_python_versions").unwrap().count, Some(2));

    // A simulator device is a note from the first one on.
    home.file(
        "Library/Developer/CoreSimulator/Devices/device_set.plist",
        300,
    );
    home.file("Library/Developer/CoreSimulator/Devices/1F2E/data/x", 5_000);
    assert_eq!(home.note("simulator_devices").unwrap().count, Some(1));
}

#[test]
fn jetbrains_settings_are_a_note_for_products_with_more_than_one_version() {
    let home = Home::new();
    let root = "Library/Application Support/JetBrains";
    home.file(&format!("{root}/PhpStorm2026.3/options/a.xml"), 1_000);
    home.file(&format!("{root}/Toolbox/state.json"), 1_000);
    home.file(&format!("{root}/consentOptions/accepted"), 100);
    home.file(&format!("{root}/bl"), 100);
    assert_eq!(home.note("jetbrains_settings"), None);

    home.file(&format!("{root}/PhpStorm2025.2/options/a.xml"), 2_000);
    home.file(&format!("{root}/GoLand2026.3/options/a.xml"), 4_000);
    let note = home.note("jetbrains_settings").unwrap();
    // GoLand has one version, so it is left out.
    assert_eq!(note.count, Some(2));
    assert!(note.bytes.unwrap() >= 3_000);
    assert_eq!(note.place, Some("Help › Delete Leftover IDE Directories"));
    assert_eq!(note.command, None);

    assert_eq!(product_of("PhpStorm2026.2"), Some("PhpStorm"));
    assert_eq!(product_of("IntelliJIdea2026.3"), Some("IntelliJIdea"));
    for not_one in [
        "Toolbox",
        "2026.2",
        "Php Storm2026.2",
        "PhpStorm26.2",
        "PhpStorm2026",
        "PhpStorm2026.",
        "PhpStorm2026.2-backup",
        "consentOptions",
    ] {
        assert_eq!(product_of(not_one), None, "{not_one}");
    }
}

#[cfg(unix)]
#[test]
fn a_place_that_is_a_link_is_not_measured() {
    use std::os::unix::fs::symlink;
    let home = Home::new();
    let elsewhere = Home::new();
    elsewhere.file("versions/3.12.2/bin/python", 1_000);
    elsewhere.file("versions/3.14.2/bin/python", 1_000);

    // The folder itself a link.
    fs::create_dir_all(home.path.join(".pyenv")).unwrap();
    symlink(
        elsewhere.path.join("versions"),
        home.path.join(".pyenv/versions"),
    )
    .unwrap();
    assert_eq!(home.note("pyenv_versions"), None);

    // A folder above it a link.
    let other = Home::new();
    symlink(&elsewhere.path, other.path.join(".pyenv")).unwrap();
    assert_eq!(other.note("pyenv_versions"), None);

    // A disk image that is a link.
    let image = below(&home.path, place("orbstack_disk").rel);
    fs::create_dir_all(image.parent().unwrap()).unwrap();
    symlink(elsewhere.path.join("versions/3.12.2/bin/python"), &image).unwrap();
    assert_eq!(home.note("orbstack_disk"), None);
}

#[cfg(unix)]
#[test]
fn a_place_that_cannot_be_read_has_no_size_and_says_why() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    home.file(".rustup/toolchains/stable/bin/rustc", 1_000);
    home.file(".rustup/toolchains/nightly/bin/rustc", 1_000);
    let folder = home.path.join(".rustup/toolchains");
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&folder).is_ok() {
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        return; // running as root: permissions do not apply
    }
    let note = home.note("rustup_toolchains");
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();

    let note = note.unwrap();
    assert_eq!((note.bytes, note.count), (None, None));
    assert!(note.why_no_size.unwrap().contains("could not be read"));
    assert_eq!(note.paths, [folder]);
}

#[test]
fn notes_come_largest_first_and_those_without_a_size_last() {
    let note = |id, bytes| Note {
        id,
        title: "t",
        bytes,
        count: None,
        paths: Vec::new(),
        handled_by: Handler::Tool,
        command: None,
        place: None,
        cost: "c",
        why_no_size: None,
    };
    let looks: Vec<Look> = [("a", None), ("b", Some(5)), ("c", Some(0)), ("d", Some(9))]
        .into_iter()
        .map(|(id, bytes)| {
            let look: Box<dyn FnOnce() -> Option<Note> + Send> =
                Box::new(move || Some(note(id, bytes)));
            (id, look)
        })
        .collect();
    let notes = start_with(looks).wait(Duration::from_secs(3600));
    let ids: Vec<_> = notes.notes.iter().map(|n| n.id).collect();
    assert_eq!(ids, ["d", "b", "c", "a"]);
}

#[test]
fn a_note_still_being_measured_is_left_out_and_said_so() {
    let (started, started_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let fast: Box<dyn FnOnce() -> Option<Note> + Send> = Box::new(|| {
        let home = Home::new();
        home.file(".pyenv/versions/3.12.2/x", 10);
        home.file(".pyenv/versions/3.14.2/x", 10);
        home.note("pyenv_versions")
    });
    // A stand-in for a slow place: it waits for the test, not for a clock.
    let slow: Box<dyn FnOnce() -> Option<Note> + Send> = Box::new(move || {
        started.send(()).unwrap();
        let _ = release_rx.recv();
        None
    });
    let pending = start_with(vec![("pyenv_versions", fast), ("jetbrains_settings", slow)]);
    // The thread runs the places in order, so once the slow one has begun the
    // fast one's note has been sent.
    started_rx.recv().unwrap();

    let notes = pending.wait(Duration::ZERO);
    assert_eq!(notes.unfinished, ["jetbrains_settings"]);
    assert_eq!(notes.notes.len(), 1);
    assert_eq!(notes.notes[0].id, "pyenv_versions");
    drop(release);
}

#[test]
fn no_place_is_in_a_personal_or_synced_folder() {
    // The person's own folders and the cloud ones (guard.rs and cloud.rs).
    const PERSONAL: &[&str] = &[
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
        "Library/Mobile Documents",
        "Library/CloudStorage",
        "Library/Mail",
        "Library/Messages",
        "Library/Photos",
    ];
    let home = Home::new();
    let env = home.env();
    for place in ALL {
        let path = below(&home.path, place.rel);
        for personal in PERSONAL {
            assert!(
                !path.starts_with(below(&home.path, personal)),
                "{} is in {personal}",
                place.id
            );
        }
        assert!(
            crate::cloud::synced(&env, &path).is_none(),
            "{} is in a synced folder",
            place.id
        );
        assert!(!place.rel.contains(".."), "{}", place.id);
        assert!(!place.rel.starts_with('/'), "{}", place.id);
    }
}

#[test]
fn notes_cannot_remove_anything() {
    // Spelled in halves so this file does not match itself.
    let forbidden = [
        ["hel", "d::"].concat(),
        ["exec", "ute"].concat(),
        ["remove", "_file"].concat(),
        ["remove", "_dir"].concat(),
        ["ren", "ame("].concat(),
        ["Comm", "and::new"].concat(),
        ["prog", "ram::"].concat(),
        ["File::", "create"].concat(),
        ["fs::", "write"].concat(),
    ];
    for (name, text) in [
        ("mod.rs", include_str!("mod.rs")),
        ("places.rs", include_str!("places.rs")),
    ] {
        for word in &forbidden {
            assert!(!text.contains(word.as_str()), "{name} names {word}");
        }
    }
}

#[test]
fn notes_are_never_part_of_the_plan_s_total() {
    let home = Home::new();
    let env = home.env().with_var("TMPDIR", home.path.join("tmp"));
    // Something at every place, deep enough for each kind.
    for place in ALL {
        match place.kind {
            Kind::DiskImage => {
                home.file(place.rel, 5_000);
            }
            Kind::Entries { .. } => {
                home.file(&format!("{}/one/x", place.rel), 5_000);
                home.file(&format!("{}/two/x", place.rel), 5_000);
            }
            Kind::ProductVersions => {
                home.file(&format!("{}/PhpStorm2026.2/x", place.rel), 5_000);
                home.file(&format!("{}/PhpStorm2026.3/x", place.rel), 5_000);
            }
        }
    }
    let notes = home.notes();
    assert_eq!(notes.notes.len(), ALL.len());

    for text in [rules::MACOS, rules::LINUX, rules::WINDOWS] {
        let rules = rules::parse(text).unwrap();
        let every = Options {
            include: rules.iter().map(|r| r.id.clone()).collect(),
            ..Default::default()
        };
        let later = SystemTime::now() + Duration::from_secs(400 * 86_400);
        let plan = plan(&rules, &env, &every, later).unwrap();
        let coverage = Coverage::new(&rules, &env).unwrap();
        for note in &notes.notes {
            for path in &note.paths {
                assert!(coverage.rule_for(path).is_none(), "{}", path.display());
                for target in plan.selected_targets() {
                    let (a, b): (&Path, &Path) = (&target.path, path);
                    assert!(
                        !a.starts_with(b) && !b.starts_with(a),
                        "rule {} takes {} of note {}",
                        target.rule_id,
                        target.path.display(),
                        note.id
                    );
                }
            }
        }
    }
}
