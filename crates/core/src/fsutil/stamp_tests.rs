use std::time::{Duration, UNIX_EPOCH};

use super::*;

#[test]
fn the_digest_is_fnv_1a() {
    // The published test values for 64-bit FNV-1a.
    let of = |text: &str| {
        let mut fnv = Fnv::new();
        fnv.write(text.as_bytes());
        fnv.finish()
    };
    assert_eq!(of(""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(of("a"), 0xaf63_dc4c_8601_ec8c);
    assert_eq!(of("foobar"), 0x8594_4171_f739_67e8);
}

#[test]
fn times_count_from_1970_either_way() {
    assert_eq!(time_ns(UNIX_EPOCH), 0);
    // In hundreds of nanoseconds, the finest step Windows' clock keeps.
    assert_eq!(time_ns(UNIX_EPOCH + Duration::new(2, 500)), 2_000_000_500);
    assert_eq!(time_ns(UNIX_EPOCH - Duration::from_secs(3)), -3_000_000_000);
}

#[cfg(unix)]
#[test]
fn a_stamp_moves_with_the_folder_s_id_times_and_mode_and_nothing_else() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use crate::env::set_modified;

    let dir = tempfile::tempdir().unwrap();
    let root = crate::env::real_path(dir.path()).unwrap();
    let folder = root.join("a");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("f"), "x").unwrap();
    let old = UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    set_modified(&folder, old);
    let stamp = |path: &std::path::Path| stamp_of(&path.symlink_metadata().unwrap()).unwrap();

    let first = stamp(&folder);
    assert_eq!(stamp(&folder), first);
    assert_eq!(first.modified_ns, time_ns(old));
    assert_eq!(
        Some(first.dev),
        device_of(&folder.symlink_metadata().unwrap())
    );

    // Writing into a file inside moves neither of the folder's times.
    fs::write(folder.join("f"), "longer now").unwrap();
    assert_eq!(stamp(&folder), first);

    // A change of rights moves the mode and the changed time.
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    let chmodded = stamp(&folder);
    assert_ne!(chmodded.digest, first.digest);
    assert_eq!(chmodded.modified_ns, first.modified_ns);

    // Another folder put in its place with the same modified time is
    // another file id.
    let other = root.join("b");
    fs::create_dir(&other).unwrap();
    fs::set_permissions(&other, fs::Permissions::from_mode(0o700)).unwrap();
    set_modified(&other, old);
    fs::rename(&folder, root.join("gone")).unwrap();
    fs::rename(&other, &folder).unwrap();
    let swapped = stamp(&folder);
    assert_eq!(swapped.modified_ns, first.modified_ns);
    assert_ne!(swapped.digest, chmodded.digest);

    // What was looked at and what was opened.
    let file = folder.join("g");
    fs::write(&file, "y").unwrap();
    let opened = fs::File::open(&file).unwrap().metadata().unwrap();
    assert!(same_file(&file.symlink_metadata().unwrap(), &opened));
    assert!(!same_file(&folder.symlink_metadata().unwrap(), &opened));
}
