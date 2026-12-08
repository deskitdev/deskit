//! The reader against the real call, with std as the reference: for every
//! fixture, the entries equal what `read_dir` and `symlink_metadata` give.

#[test]
fn elsewhere_every_read_says_unsupported() {
    if crate::SUPPORTED {
        return;
    }
    let mut reader = crate::Reader::new();
    let mut handed = 0;
    let got = reader.read(std::path::Path::new("."), |_| handed += 1);
    let failed = got.err().unwrap();
    assert!(matches!(failed.error, crate::Error::Unsupported(_)));
    assert_eq!((failed.handed_over, handed), (0, 0));
    assert!(failed.read_with_std());
}

#[cfg(target_os = "macos")]
mod macos {
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::macos::fs::MetadataExt as _;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::SystemTime;

    use crate::layout::*;
    use crate::{Error, Failed, Found, Kind, Reader};

    /// Every entry `reader` hands over for `dir`, name and what was found.
    fn entries(reader: &mut Reader, dir: &Path) -> Result<Vec<(Vec<u8>, Found)>, Failed> {
        let mut out = Vec::new();
        let count = reader.read(dir, |entry| {
            out.push((entry.name_bytes().to_vec(), entry.found));
        })?;
        assert_eq!(count, out.len());
        Ok(out)
    }

    fn failure(reader: &mut Reader, dir: &Path) -> Failed {
        let failed = entries(reader, dir).err().unwrap();
        assert_eq!(failed.handed_over, 0);
        failed
    }

    /// What the comparison looks at, from either side.
    #[derive(Debug, PartialEq, Eq)]
    struct Seen {
        kind: Kind,
        /// Space on disk, modified, links, device, file id; none for a folder.
        facts: Option<(u64, SystemTime, u64, u64, u64)>,
    }

    fn by_std(path: &Path) -> Seen {
        let meta = fs::symlink_metadata(path).unwrap();
        let kind = if meta.is_dir() {
            Kind::Folder
        } else if meta.is_file() {
            Kind::File
        } else if meta.file_type().is_symlink() {
            Kind::Link
        } else {
            Kind::Other
        };
        let facts = (kind != Kind::Folder).then(|| {
            (
                meta.blocks() * 512,
                meta.modified().unwrap(),
                meta.nlink(),
                meta.dev(),
                meta.ino(),
            )
        });
        Seen { kind, facts }
    }

    struct Compared {
        count: usize,
        /// Entries the reader left to the old way.
        asked: usize,
    }

    /// Reads `dir` both ways and asserts they agree, entry by entry.
    fn compare(dir: &Path) -> Compared {
        let mut reader = Reader::new();
        let mut ours = BTreeMap::new();
        let mut asked = 0;
        let mut count = 0;
        for (name, found) in entries(&mut reader, dir).unwrap() {
            count += 1;
            let path = dir.join(std::ffi::OsStr::from_bytes(&name));
            let seen = match found {
                Found::Folder => Seen {
                    kind: Kind::Folder,
                    facts: None,
                },
                Found::File(f) => Seen {
                    kind: Kind::File,
                    facts: Some((f.disk_size, f.modified, f.links, f.dev, f.ino)),
                },
                Found::AskTheOldWay(said) => {
                    asked += 1;
                    let seen = by_std(&path);
                    if let Some(said) = said {
                        assert_eq!(said, seen.kind, "{}", path.display());
                    }
                    seen
                }
            };
            let twice = ours.insert(name, seen);
            assert!(twice.is_none(), "{} read twice", path.display());
        }
        let theirs: BTreeMap<Vec<u8>, Seen> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name().as_bytes().to_vec(), by_std(&entry.path()))
            })
            .collect();
        assert_eq!(ours, theirs);
        Compared { count, asked }
    }

    fn temp() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        (dir, path)
    }

    fn errno(failed: Failed) -> (bool, i32) {
        assert_eq!(failed.handed_over, 0);
        match failed.error {
            Error::Unreadable(e) => (false, e.raw_os_error().unwrap()),
            Error::Unsupported(e) => (true, e.raw_os_error().unwrap()),
            Error::Malformed(m) => panic!("{m}"),
        }
    }

    fn run(program: &str, args: &[&Path]) {
        let status = Command::new(program).args(args).status().unwrap();
        assert!(status.success(), "{program}");
    }

    /// Puts a folder's mode back however the test ends, so the temp folder
    /// can be removed.
    struct Restore(PathBuf);

    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }

    #[test]
    fn the_constants_are_the_systems() {
        assert_eq!(CMN_NAME, libc::ATTR_CMN_NAME);
        assert_eq!(CMN_DEVID, libc::ATTR_CMN_DEVID);
        assert_eq!(CMN_OBJTYPE, libc::ATTR_CMN_OBJTYPE);
        assert_eq!(CMN_MODTIME, libc::ATTR_CMN_MODTIME);
        assert_eq!(CMN_FILEID, libc::ATTR_CMN_FILEID);
        assert_eq!(CMN_RETURNED_ATTRS, libc::ATTR_CMN_RETURNED_ATTRS);
        assert_eq!(FILE_LINKCOUNT, libc::ATTR_FILE_LINKCOUNT);
        assert_eq!(FILE_ALLOCSIZE, libc::ATTR_FILE_ALLOCSIZE);
        // Between ATTR_CMN_ADDEDTIME and ATTR_CMN_DATA_PROTECT_FLAGS.
        assert_eq!(CMN_ERROR, libc::ATTR_CMN_ADDEDTIME << 1);
        assert_eq!(CMN_ERROR, libc::ATTR_CMN_DATA_PROTECT_FLAGS >> 1);
    }

    #[test]
    fn an_empty_folder_has_no_entries() {
        let (_keep, dir) = temp();
        assert_eq!(entries(&mut Reader::new(), &dir).unwrap().len(), 0);
        assert_eq!(compare(&dir).count, 0);
    }

    #[test]
    fn files_of_every_size_match_std() {
        let (_keep, dir) = temp();
        fs::write(dir.join("empty"), b"").unwrap();
        fs::write(dir.join("one"), b"x").unwrap();
        fs::write(dir.join("almost a block"), vec![7; 4095]).unwrap();
        fs::write(dir.join("a block"), vec![7; 4096]).unwrap();
        fs::write(dir.join("a megabyte"), vec![7; 1 << 20]).unwrap();
        let sparse = fs::File::create(dir.join("sparse")).unwrap();
        sparse.set_len(1 << 30).unwrap();
        drop(sparse);
        let seen = compare(&dir);
        assert_eq!((seen.count, seen.asked), (6, 0));
        let sparse = fs::metadata(dir.join("sparse")).unwrap();
        assert!(sparse.blocks() * 512 < sparse.len(), "not sparse here");
    }

    #[test]
    fn a_file_with_a_resource_fork_counts_both_forks_as_std_does() {
        let (_keep, dir) = temp();
        let file = dir.join("forked");
        fs::write(&file, b"data").unwrap();
        let fork = file.join("..namedfork/rsrc");
        fs::write(&fork, vec![1; 100_000]).unwrap();
        // The space given to a fork can settle a moment after it is
        // written (seen once in a full parallel run, never alone): both
        // forks are synced, and std is read before and after the reader,
        // the two compared only once std said the same both times.
        for path in [&file, &fork] {
            fs::File::open(path).unwrap().sync_all().unwrap();
        }
        for _ in 0..400 {
            let before = by_std(&file);
            let ours = entries(&mut Reader::new(), &dir).unwrap();
            let after = by_std(&file);
            if before != after {
                std::thread::sleep(std::time::Duration::from_millis(5));
                continue;
            }
            let [(name, Found::File(f))] = &ours[..] else {
                panic!("not read as one file by the reader: {ours:?}");
            };
            assert_eq!(name, b"forked");
            assert!(f.disk_size >= 100_000);
            let ours = Seen {
                kind: Kind::File,
                facts: Some((f.disk_size, f.modified, f.links, f.dev, f.ino)),
            };
            assert_eq!(ours, before);
            return;
        }
        panic!("std's reading of the file never held still");
    }

    #[test]
    fn a_compressed_file_matches_std() {
        let (_keep, dir) = temp();
        let plain = dir.join("plain");
        fs::write(&plain, "the same line again\n".repeat(50_000)).unwrap();
        let inside = dir.join("inside");
        fs::create_dir(&inside).unwrap();
        let packed = inside.join("packed");
        run(
            "/usr/bin/ditto",
            &[Path::new("--hfsCompression"), &plain, &packed],
        );
        const UF_COMPRESSED: u32 = 0x20;
        let meta = fs::symlink_metadata(&packed).unwrap();
        assert!(
            meta.st_flags() & UF_COMPRESSED != 0,
            "ditto did not compress"
        );
        assert!(meta.blocks() * 512 < meta.len());
        assert_eq!(compare(&inside).asked, 0);
    }

    #[test]
    fn hard_links_have_one_file_id_and_their_count() {
        let (_keep, dir) = temp();
        fs::write(dir.join("first"), vec![1; 10_000]).unwrap();
        fs::hard_link(dir.join("first"), dir.join("second")).unwrap();
        assert_eq!(compare(&dir).asked, 0);
        let mut reader = Reader::new();
        let facts: Vec<_> = entries(&mut reader, &dir)
            .unwrap()
            .into_iter()
            .map(|(_, found)| match found {
                Found::File(facts) => (facts.links, facts.dev, facts.ino),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(facts.len(), 2);
        assert_eq!(facts[0], facts[1]);
        assert_eq!(facts[0].0, 2);
    }

    #[test]
    fn links_are_left_to_the_old_way_and_never_followed() {
        let (_keep, dir) = temp();
        fs::write(dir.join("file"), b"x").unwrap();
        fs::create_dir(dir.join("folder")).unwrap();
        std::os::unix::fs::symlink(dir.join("file"), dir.join("to file")).unwrap();
        std::os::unix::fs::symlink(dir.join("folder"), dir.join("to folder")).unwrap();
        std::os::unix::fs::symlink(dir.join("nowhere"), dir.join("dangling")).unwrap();
        let seen = compare(&dir);
        assert_eq!((seen.count, seen.asked), (5, 3));
        let mut reader = Reader::new();
        for (name, found) in entries(&mut reader, &dir).unwrap() {
            if name.starts_with(b"to ") || name == b"dangling" {
                assert_eq!(found, Found::AskTheOldWay(Some(Kind::Link)));
            }
        }
    }

    #[test]
    fn a_fifo_inside_is_other_and_one_in_place_of_the_folder_does_not_block() {
        let (_keep, dir) = temp();
        let fifo = dir.join("fifo");
        run("/usr/bin/mkfifo", &[&fifo]);
        let seen = compare(&dir);
        assert_eq!((seen.count, seen.asked), (1, 1));
        let mut reader = Reader::new();
        let found: Vec<_> = entries(&mut reader, &dir)
            .unwrap()
            .into_iter()
            .map(|(_, found)| found)
            .collect();
        assert_eq!(found, vec![Found::AskTheOldWay(Some(Kind::Other))]);
        let (std_way, code) = errno(failure(&mut Reader::new(), &fifo));
        assert_eq!((std_way, code), (false, libc::ENOTDIR));
    }

    #[test]
    fn subfolders_are_folders() {
        let (_keep, dir) = temp();
        fs::create_dir(dir.join("sub")).unwrap();
        fs::create_dir_all(dir.join("deeper/still")).unwrap();
        fs::write(dir.join("sub/inside"), b"x").unwrap();
        let seen = compare(&dir);
        assert_eq!((seen.count, seen.asked), (2, 0));
    }

    #[test]
    fn long_non_ascii_and_spaced_names_come_back_as_stored() {
        let (_keep, dir) = temp();
        let names = [
            "a".repeat(255),
            format!("{}x", "é".repeat(127)),
            "with  two spaces and a trailing one ".to_string(),
            " leading".to_string(),
            "日本語のファイル".to_string(),
            "cafe\u{301}".to_string(),
            "emoji 🙂.txt".to_string(),
            "new\nline".to_string(),
        ];
        for name in &names {
            assert!(name.len() <= 255);
            fs::write(dir.join(name), b"x").unwrap();
        }
        fs::create_dir(dir.join("b".repeat(255))).unwrap();
        let seen = compare(&dir);
        assert_eq!((seen.count, seen.asked), (names.len() + 1, 0));
    }

    #[test]
    fn twenty_thousand_entries_are_each_read_once() {
        let (_keep, dir) = temp();
        for i in 0..20_000 {
            fs::write(dir.join(format!("entry number {i:05}")), b"").unwrap();
        }
        let seen = compare(&dir);
        assert_eq!((seen.count, seen.asked), (20_000, 0));
        // Over many buffers, and the reader holds no more for it.
        let mut reader = Reader::new();
        let mut buffers = 0;
        let mut last = None;
        let count = reader
            .read(&dir, |entry| {
                // Entries of one buffer lie in it in order; a name that
                // starts before the last one's is the next buffer's.
                let at = entry.name_bytes().as_ptr() as usize;
                if last.is_none_or(|last| at <= last) {
                    buffers += 1;
                }
                last = Some(at);
            })
            .unwrap();
        assert_eq!(count, 20_000);
        assert!(buffers >= 10, "{buffers} buffers");
        assert!(reader.held() <= held_at_most(), "{}", reader.held());
    }

    /// The buffer, and room for as many entries as one buffer can hold,
    /// twice over for a list that grows by doubling.
    fn held_at_most() -> usize {
        crate::BUFFER + 2 * (crate::BUFFER / HEAD) * std::mem::size_of::<Raw>()
    }

    #[test]
    fn a_reader_read_again_holds_only_the_new_folders_entries() {
        let (_keep, dir) = temp();
        fs::create_dir(dir.join("one")).unwrap();
        fs::create_dir(dir.join("two")).unwrap();
        fs::write(dir.join("one/a"), b"x").unwrap();
        fs::write(dir.join("one/b"), b"x").unwrap();
        fs::write(dir.join("two/c"), b"x").unwrap();
        let mut reader = Reader::new();
        assert_eq!(entries(&mut reader, &dir.join("one")).unwrap().len(), 2);
        let names: Vec<_> = entries(&mut reader, &dir.join("two"))
            .unwrap()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, vec![b"c".to_vec()]);
        assert!(entries(&mut reader, &dir.join("three")).is_err());
        assert_eq!(entries(&mut reader, &dir.join("one")).unwrap().len(), 2);
    }

    #[test]
    fn a_folder_without_permission_is_unreadable() {
        let (_keep, dir) = temp();
        let shut = dir.join("shut");
        fs::create_dir(&shut).unwrap();
        fs::write(shut.join("inside"), b"x").unwrap();
        let _restore = Restore(shut.clone());
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(
            fs::read_dir(&shut).is_err(),
            "std reads it: running as root?"
        );
        let error = failure(&mut Reader::new(), &shut);
        assert!(!error.read_with_std());
        assert_eq!(errno(error), (false, libc::EACCES));
    }

    #[test]
    fn a_folder_that_can_be_listed_but_not_searched_is_left_to_std() {
        let (_keep, dir) = temp();
        let listed = dir.join("listed");
        fs::create_dir(&listed).unwrap();
        fs::write(listed.join("inside"), b"x").unwrap();
        let _restore = Restore(listed.clone());
        fs::set_permissions(&listed, fs::Permissions::from_mode(0o444)).unwrap();
        // std lists the name; only its details are refused.
        assert_eq!(fs::read_dir(&listed).unwrap().count(), 1);
        // The first call fails, so nothing was handed over.
        let error = failure(&mut Reader::new(), &listed);
        assert!(error.read_with_std(), "{error}");
    }

    #[test]
    fn a_file_or_a_missing_path_is_unreadable() {
        let (_keep, dir) = temp();
        fs::write(dir.join("file"), b"x").unwrap();
        let mut reader = Reader::new();
        let file = failure(&mut reader, &dir.join("file"));
        assert_eq!(errno(file), (false, libc::ENOTDIR));
        let missing = failure(&mut reader, &dir.join("missing"));
        assert_eq!(errno(missing), (false, libc::ENOENT));
    }

    #[test]
    fn a_link_given_as_the_folder_is_not_followed_where_std_follows_it() {
        let (_keep, dir) = temp();
        fs::create_dir(dir.join("folder")).unwrap();
        fs::write(dir.join("folder/inside"), b"x").unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(dir.join("folder"), &link).unwrap();
        assert_eq!(fs::read_dir(&link).unwrap().count(), 1);
        let error = failure(&mut Reader::new(), &link);
        // macOS checks O_DIRECTORY before O_NOFOLLOW, so not ELOOP.
        assert_eq!(errno(error), (false, libc::ENOTDIR));
        // A link higher up the path is followed, as by std.
        fs::create_dir(dir.join("folder/sub")).unwrap();
        fs::write(dir.join("folder/sub/deeper"), b"x").unwrap();
        assert_eq!(compare(&link.join("sub")).count, 1);
    }
}
