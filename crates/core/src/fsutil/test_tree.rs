//! A made-up tree holding every kind of entry a walk can meet, for tests
//! that read it each way and compare: files, an empty folder, hard links,
//! links to a file, to a folder and to nothing, a FIFO, a folder that cannot
//! be read and one that can be listed but not searched, long and non-ASCII
//! names, and a folder of 5,000 entries. The Unix kinds are left out
//! elsewhere. Built in a temporary folder by its real path; never the home.

use std::fs;
use std::path::{Path, PathBuf};

/// Folders of the tree, inside its root, that the tests list one by one.
pub(crate) const FOLDERS: &[&str] = &[
    "",
    "big",
    "files",
    "empty",
    "links",
    "links/sub",
    "odd",
    "names",
    "many",
    "deep",
    "deep/a",
    "deep/a/b",
    "shut",
    "blind",
    "blind/sub",
];

pub(crate) struct Tree {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
    /// Folders whose rights were taken away, given back on drop so the
    /// temporary folder can be removed.
    #[cfg(unix)]
    taken: Vec<PathBuf>,
}

fn file(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![7u8; bytes]).unwrap();
}

impl Tree {
    /// With `across`, a file is also hard-linked from a second folder,
    /// `links/sub`. Leave it out where a figure per folder is compared: which
    /// of two folders a doubly linked file counts in depends on which thread
    /// read its folder first.
    pub(crate) fn new(across: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::env::real_path(dir.path()).unwrap();
        // Larger than anything else, so the largest files are these whatever
        // order the rest is read in.
        for i in 0..12 {
            file(&root.join(format!("big/{i}.bin")), 100_000 + i * 10_000);
        }
        file(&root.join("files/a.bin"), 5000);
        file(&root.join("files/b.txt"), 10);
        file(&root.join("files/zero"), 0);
        fs::create_dir_all(root.join("empty")).unwrap();
        file(&root.join("links/orig.bin"), 30_000);
        fs::create_dir_all(root.join("links/sub")).unwrap();
        file(&root.join("links/sub/own.bin"), 300);
        file(&root.join("odd/plain.bin"), 1);
        file(&root.join("deep/a/b/c.bin"), 7000);
        file(&root.join("deep/a/d.bin"), 70);
        for name in ["élan.txt", "日本語.bin", "emoji-🙂", "Ünïcödé name.txt"] {
            file(&root.join("names").join(name), 64);
        }
        // The longest name a file system takes, in bytes: 85 three-byte
        // characters.
        file(&root.join("names").join("語".repeat(85)), 3);
        file(&root.join("names").join("x".repeat(255)), 2);
        fs::create_dir_all(root.join("many")).unwrap();
        for i in 0..5000 {
            fs::write(root.join(format!("many/{i:04}")), [1u8]).unwrap();
        }
        file(&root.join("shut/inside.bin"), 500);
        file(&root.join("blind/seen.bin"), 500);
        file(&root.join("blind/sub/below.bin"), 500);

        #[cfg(unix)]
        let taken = {
            use std::os::unix::fs::{PermissionsExt, symlink};

            fs::hard_link(root.join("links/orig.bin"), root.join("links/same.bin")).unwrap();
            if across {
                fs::hard_link(root.join("links/orig.bin"), root.join("links/sub/far.bin")).unwrap();
            }
            symlink(root.join("files/a.bin"), root.join("links/to-file")).unwrap();
            symlink(root.join("files"), root.join("links/to-folder")).unwrap();
            symlink(root.join("nowhere"), root.join("links/dangling")).unwrap();
            let made = std::process::Command::new("mkfifo")
                .arg(root.join("odd/fifo"))
                .status()
                .unwrap();
            assert!(made.success());

            let shut = root.join("shut");
            let blind = root.join("blind");
            fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
            // Listed, but nothing inside can be looked up.
            fs::set_permissions(&blind, fs::Permissions::from_mode(0o444)).unwrap();
            vec![shut, blind]
        };
        #[cfg(not(unix))]
        let _ = across;

        Tree {
            _dir: dir,
            root,
            #[cfg(unix)]
            taken,
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in &self.taken {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
            }
        }
    }
}
