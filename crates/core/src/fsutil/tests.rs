//! `measure_many` gives each path exactly what `measure` gives it.

use std::fs;

use super::*;

/// A temporary folder by its real path, so links in the temp folder's own
/// path (`/var` on a Mac) play no part.
fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = crate::env::real_path(dir.path()).unwrap();
    (dir, path)
}

fn file(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![7u8; bytes]).unwrap();
}

/// What `measure` says of each path, one call each.
fn one_by_one(paths: &[PathBuf]) -> Vec<Measured> {
    paths.iter().map(|path| measure(path)).collect()
}

fn same_as_one_by_one(paths: &[PathBuf]) {
    let expected = one_by_one(paths);
    for threads in [1, 2, 4, 6] {
        assert_eq!(
            measure_many_in(paths, threads),
            expected,
            "{threads} threads"
        );
    }
    assert_eq!(measure_many(paths), expected);
}

#[test]
fn nothing_asked_is_nothing_answered() {
    assert!(measure_many(&[]).is_empty());
}

#[test]
fn files_folders_and_missing_paths_are_each_measured_as_alone() {
    let (_dir, base) = temp();
    file(&base.join("one.bin"), 5000);
    file(&base.join("tree/a/b/c.bin"), 9000);
    file(&base.join("tree/a/d.bin"), 300);
    file(&base.join("tree/e.bin"), 70_000);
    for i in 0..6 {
        file(&base.join(format!("wide/{i}/{i}/x.bin")), 1000 * (i + 1));
    }
    fs::create_dir_all(base.join("empty")).unwrap();
    fs::create_dir_all(base.join("only-folders/a/b")).unwrap();
    let paths = vec![
        base.join("tree"),
        base.join("one.bin"),
        base.join("never"),
        base.join("empty"),
        base.join("wide"),
        base.join("only-folders"),
        base.join("tree"),
    ];
    same_as_one_by_one(&paths);

    let measured = measure_many(&paths);
    assert_eq!(measured[0].file_count, 3);
    assert_eq!((measured[1].file_count, measured[1].unreadable), (1, 0));
    assert_eq!(
        measured[2],
        Measured {
            unreadable: 1,
            ..Measured::default()
        }
    );
    // A folder with no files falls back to its own time.
    assert_eq!(measured[3].file_count, 0);
    assert!(measured[3].newest.is_some());
    assert!(measured[5].newest.is_some());
}

#[test]
fn a_folder_inside_another_counts_in_both() {
    let (_dir, base) = temp();
    file(&base.join("outer/x.bin"), 4000);
    file(&base.join("outer/inner/y.bin"), 8000);
    file(&base.join("outer/inner/deeper/z.bin"), 100);
    let paths = vec![base.join("outer"), base.join("outer/inner")];
    same_as_one_by_one(&paths);
    let measured = measure_many(&paths);
    assert_eq!((measured[0].file_count, measured[1].file_count), (3, 2));
}

#[cfg(unix)]
#[test]
fn a_file_linked_into_two_folders_counts_in_each_and_once_in_either() {
    let (_dir, base) = temp();
    file(&base.join("a/shared.bin"), 20_000);
    fs::create_dir_all(base.join("b")).unwrap();
    fs::hard_link(base.join("a/shared.bin"), base.join("b/shared.bin")).unwrap();
    fs::hard_link(base.join("a/shared.bin"), base.join("b/again.bin")).unwrap();
    file(&base.join("b/own.bin"), 3000);
    let paths = vec![base.join("a"), base.join("b"), base.join("a")];
    same_as_one_by_one(&paths);

    let measured = measure_many(&paths);
    let shared = measure(&base.join("a/shared.bin")).bytes;
    let own = measure(&base.join("b/own.bin")).bytes;
    assert!(shared > 0);
    assert_eq!(measured[0].bytes, shared);
    assert_eq!(measured[1].bytes, shared + own);
    assert_eq!(measured[1].file_count, 3);
}

#[cfg(unix)]
#[test]
fn an_unreadable_folder_is_counted_as_measure_counts_it() {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, base) = temp();
    file(&base.join("open/x.bin"), 4000);
    file(&base.join("open/shut/y.bin"), 4000);
    file(&base.join("closed/z.bin"), 4000);
    let shut = |path: &Path, mode: u32| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    shut(&base.join("open/shut"), 0o000);
    shut(&base.join("closed"), 0o000);
    let paths = vec![
        base.join("open"),
        base.join("closed"),
        base.join("open/shut"),
    ];
    let expected = one_by_one(&paths);
    let measured: Vec<Vec<Measured>> = [1, 4]
        .into_iter()
        .map(|threads| measure_many_in(&paths, threads))
        .collect();
    shut(&base.join("open/shut"), 0o755);
    shut(&base.join("closed"), 0o755);

    for answer in measured {
        assert_eq!(answer, expected);
    }
    // Not so when the tests run with every right, which reads it anyway.
    if expected[1].unreadable == 1 {
        assert_eq!((expected[0].file_count, expected[0].unreadable), (1, 1));
        assert_eq!(expected[1].file_count, 0);
    }
}

#[test]
fn a_file_known_by_its_id_alone_is_counted_once_with_its_other_links() {
    let seen = Mutex::new(LinkSet::new());
    assert!(first_sighting_of(1, 42, &seen));
    assert!(!first_sighting_of(1, 42, &seen));
    // The same id on another device is another file.
    assert!(first_sighting_of(2, 42, &seen));
    let facts = Facts {
        disk_size: 4096,
        modified: None,
        links: 2,
        dev: 1,
        ino: 42,
    };
    assert_eq!((facts.links(), facts.ino()), (2, 42));
    assert!(!first_sighting(&facts, &seen));
    let single = Facts { links: 1, ..facts };
    assert!(first_sighting(&single, &seen));
}

#[cfg(windows)]
#[test]
fn a_junction_is_not_measured_through() {
    let (_dir, base) = temp();
    file(&base.join("outside/huge.bin"), 900_000);
    file(&base.join("tree/own.bin"), 3000);
    crate::env::link_folder(base.join("outside"), base.join("tree/link")).unwrap();
    let paths = vec![base.join("tree"), base.join("tree/link")];
    same_as_one_by_one(&paths);
    let measured = measure_many(&paths);
    assert!(measured[0].bytes < 10_000 && measured[1].bytes < 10_000);
}
