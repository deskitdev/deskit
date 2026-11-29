//! The kinds of installer file Deskit can recognise, and the proof each
//! needs.
//!
//! Every signature below was checked against a real file of that type, and
//! against the format's own definition where one was at hand:
//!
//! - disk image: images made with `hdiutil create` in the UDZO, UDRO, UDBZ
//!   and ULFO formats all end with the 512-byte block described here. A
//!   read/write image (UDRW) has no such block and is not recognised.
//! - flat package: files made with `pkgbuild` and `productbuild`, and
//!   `struct xar_header` in the macOS SDK's `xar/xar.h`.
//! - Debian package: a package from the Debian archive, and deb(5).
//! - RPM package: a package from the Fedora EPEL archive.
//! - Windows Installer package: an `.msi` published by the Python project.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use serde::Serialize;

use crate::held::Recovery;

/// One kind of installer file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Kind {
    pub id: &'static str,
    /// The file name endings this kind goes by, in lower case, without the
    /// dot.
    pub extensions: &'static [&'static str],
    pub name: &'static str,
    pub description: &'static str,
    pub recovery: Recovery,
    /// What the file's content has to show, in words.
    pub proof: &'static str,
    #[serde(skip)]
    signature: Signature,
}

/// How a file's content proves its type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signature {
    Koly,
    Xar,
    Deb,
    Rpm,
    Msi,
}

/// Every kind of installer Deskit looks for. A name alone is never enough:
/// the content has to prove the type too.
///
/// Left out on purpose: `.exe`, because an installer cannot be told from a
/// program someone keeps; `.AppImage`, which is the app itself; and `.iso`
/// and `.zip`, which hold anything.
pub const KINDS: &[Kind] = &[
    Kind {
        id: "disk-image",
        extensions: &["dmg"],
        name: "Disk images",
        description: "A macOS disk image, the usual way apps are handed out. Once the app is \
                      installed the image is no longer needed.",
        recovery: Recovery::Download,
        proof: "ends with a disk image trailer",
        signature: Signature::Koly,
    },
    Kind {
        id: "mac-package",
        extensions: &["pkg", "mpkg"],
        name: "macOS packages",
        description: "A macOS installer package. Running it once installs everything in it.",
        recovery: Recovery::Download,
        proof: "starts with a package archive header",
        signature: Signature::Xar,
    },
    Kind {
        id: "debian-package",
        extensions: &["deb"],
        name: "Debian packages",
        description: "A package for Debian, Ubuntu and their relatives. The package manager \
                      keeps what it needs after installing.",
        recovery: Recovery::Download,
        proof: "is an archive whose first entry is debian-binary",
        signature: Signature::Deb,
    },
    Kind {
        id: "rpm-package",
        extensions: &["rpm"],
        name: "RPM packages",
        description: "A package for Fedora, Red Hat, SUSE and their relatives. The package \
                      manager keeps what it needs after installing.",
        recovery: Recovery::Download,
        proof: "starts with an RPM lead and header",
        signature: Signature::Rpm,
    },
    Kind {
        id: "windows-installer",
        extensions: &["msi"],
        name: "Windows Installer packages",
        description: "A Windows Installer package. Windows keeps its own copy of what it needs \
                      to repair or remove the program.",
        recovery: Recovery::Download,
        proof: "is a compound file marked as an installer package",
        signature: Signature::Msi,
    },
];

/// The class identifier Windows Installer gives the root of a package:
/// `{000C1084-0000-0000-C000-000000000046}`, as stored on disk. Patches and
/// transforms carry other identifiers, and so do Office documents, which use
/// the same container.
const MSI_CLASS: [u8; 16] = [
    0x84, 0x10, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

/// The first bytes of every compound file.
const COMPOUND_FILE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

impl Kind {
    /// The kind a file of this name would be, going by its ending alone.
    /// Letter case is ignored, as file managers do.
    pub(crate) fn named(file_name: &str) -> Option<&'static Kind> {
        let (stem, extension) = file_name.rsplit_once('.')?;
        if stem.is_empty() {
            return None;
        }
        let extension = extension.to_ascii_lowercase();
        KINDS
            .iter()
            .find(|kind| kind.extensions.contains(&extension.as_str()))
    }

    /// Whether the file at `path` is an ordinary file whose content proves
    /// it is of this kind. An error means it could not be read, which says
    /// nothing either way.
    pub(crate) fn proves(&self, path: &Path) -> io::Result<bool> {
        // Opening follows links, so the entry itself is looked at first.
        if !path.symlink_metadata()?.file_type().is_file() {
            return Ok(false);
        }
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Ok(false);
        }
        self.signature.found(&mut file, meta.len())
    }
}

/// `N` bytes of `file` starting at `at`, or `None` when the file is too
/// short to have them.
fn bytes<const N: usize>(file: &mut File, len: u64, at: u64) -> io::Result<Option<[u8; N]>> {
    if at.checked_add(N as u64).is_none_or(|end| end > len) {
        return Ok(None);
    }
    let mut buffer = [0u8; N];
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(&mut buffer)?;
    Ok(Some(buffer))
}

impl Signature {
    fn found(self, file: &mut File, len: u64) -> io::Result<bool> {
        Ok(match self {
            // The last 512 bytes: `koly`, format version 4, and the block's
            // own length, 512, all big-endian.
            Signature::Koly => {
                let Some(at) = len.checked_sub(512) else {
                    return Ok(false);
                };
                bytes::<12>(file, len, at)?.is_some_and(|b| {
                    b[..4] == *b"koly" && b[4..8] == [0, 0, 0, 4] && b[8..12] == [0, 0, 2, 0]
                })
            }
            // `xar!`, the header's length (28 or more) and version 1, all
            // big-endian. The whole header must be there.
            Signature::Xar => bytes::<28>(file, len, 0)?.is_some_and(|b| {
                b[..4] == *b"xar!"
                    && u16::from_be_bytes([b[4], b[5]]) >= 28
                    && u16::from_be_bytes([b[6], b[7]]) == 1
            }),
            // An `ar` archive whose first member is `debian-binary`. The
            // name may end with a slash; the member header ends with "`\n".
            Signature::Deb => bytes::<68>(file, len, 0)?.is_some_and(|b| {
                b[..8] == *b"!<arch>\n"
                    && b[8..21] == *b"debian-binary"
                    && matches!(b[21], b' ' | b'/')
                    && b[66..68] == *b"`\n"
            }),
            // The 96-byte lead with its magic number, followed by the
            // signature header with its own.
            Signature::Rpm => bytes::<100>(file, len, 0)?.is_some_and(|b| {
                b[..4] == [0xED, 0xAB, 0xEE, 0xDB] && b[96..99] == [0x8E, 0xAD, 0xE8]
            }),
            // A compound file: the header gives the sector size and the
            // sector where the directory starts. The directory's first
            // entry is the root, which carries the class identifier.
            Signature::Msi => {
                let Some(header) = bytes::<52>(file, len, 0)? else {
                    return Ok(false);
                };
                let shift = u16::from_le_bytes([header[30], header[31]]);
                if header[..8] != COMPOUND_FILE || !matches!(shift, 9 | 12) {
                    return Ok(false);
                }
                let sector = u32::from_le_bytes([header[48], header[49], header[50], header[51]]);
                let root = (u64::from(sector) + 1) << shift;
                // Type 5 marks the root entry.
                bytes::<96>(file, len, root)?
                    .is_some_and(|entry| entry[66] == 5 && entry[80..96] == MSI_CLASS)
            }
        })
    }
}

/// The smallest file that passes for `id`, for tests.
#[cfg(test)]
pub(crate) fn sample(id: &str) -> Vec<u8> {
    match id {
        "disk-image" => {
            let mut bytes = vec![7u8; 1_000];
            let mut trailer = [0u8; 512];
            trailer[..12].copy_from_slice(b"koly\0\0\0\x04\0\0\x02\0");
            bytes.extend(trailer);
            bytes
        }
        "mac-package" => {
            let mut bytes = b"xar!\0\x1c\0\x01".to_vec();
            bytes.extend([0u8; 20]);
            bytes
        }
        "debian-package" => format!(
            "!<arch>\n{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n2.0\n",
            "debian-binary", "1672068600", "0", "0", "100644", "4"
        )
        .into_bytes(),
        "rpm-package" => {
            let mut bytes = vec![0u8; 112];
            bytes[..6].copy_from_slice(&[0xED, 0xAB, 0xEE, 0xDB, 3, 0]);
            bytes[96..100].copy_from_slice(&[0x8E, 0xAD, 0xE8, 1]);
            bytes
        }
        "windows-installer" => {
            // A header saying 512-byte sectors and a directory in sector 0,
            // then that sector with the root entry in it.
            let mut bytes = vec![0u8; 1_024];
            bytes[..8].copy_from_slice(&COMPOUND_FILE);
            bytes[28..32].copy_from_slice(&[0xFE, 0xFF, 9, 0]);
            bytes[512 + 66] = 5;
            bytes[512 + 80..512 + 96].copy_from_slice(&MSI_CLASS);
            bytes
        }
        other => panic!("no sample for {other}"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;

    use super::*;

    fn proves(kind: &Kind, content: &[u8]) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        fs::write(&path, content).unwrap();
        kind.proves(&path).unwrap()
    }

    #[test]
    fn kinds_are_well_formed() {
        let mut ids = HashSet::new();
        let mut extensions = HashSet::new();
        for kind in KINDS {
            assert!(ids.insert(kind.id), "{}", kind.id);
            assert!(!kind.extensions.is_empty(), "{}", kind.id);
            for extension in kind.extensions {
                assert!(extensions.insert(*extension), "{extension}");
                assert_eq!(extension.to_ascii_lowercase(), *extension);
            }
            assert!(!kind.name.is_empty() && !kind.description.is_empty());
            assert!(!kind.proof.is_empty());
            // Nothing here rebuilds itself, so everything is held for undo.
            assert_eq!(kind.recovery, Recovery::Download, "{}", kind.id);
        }
        // Types that cannot be told from something worth keeping.
        for refused in ["exe", "appimage", "iso", "zip", "app", "tar", "gz"] {
            assert!(!extensions.contains(refused), "{refused}");
        }
    }

    #[test]
    fn a_kind_is_named_by_its_ending_whatever_the_letter_case() {
        let id = |name: &str| Kind::named(name).map(|kind| kind.id);
        assert_eq!(id("Editor 2.1.dmg"), Some("disk-image"));
        assert_eq!(id("EDITOR.DMG"), Some("disk-image"));
        assert_eq!(id("tool.pkg"), Some("mac-package"));
        assert_eq!(id("suite.mpkg"), Some("mac-package"));
        assert_eq!(id("hello_2.10-3_amd64.deb"), Some("debian-package"));
        assert_eq!(id("hello-2.12.el9.x86_64.rpm"), Some("rpm-package"));
        assert_eq!(id("setup.Msi"), Some("windows-installer"));
        for other in [
            "setup.exe",
            "Tool.AppImage",
            "system.iso",
            "bundle.zip",
            "editor.dmg.crdownload",
            "editor.dmg.part",
            "dmg",
            ".dmg",
            "editor.dmgx",
            "editor",
            "",
        ] {
            assert_eq!(id(other), None, "{other}");
        }
    }

    #[test]
    fn each_sample_proves_its_own_kind_and_no_other() {
        for kind in KINDS {
            let content = sample(kind.id);
            for other in KINDS {
                assert_eq!(
                    proves(other, &content),
                    other.id == kind.id,
                    "{} read as {}",
                    kind.id,
                    other.id
                );
            }
        }
    }

    #[test]
    fn a_file_cut_short_proves_nothing() {
        for kind in KINDS {
            let content = sample(kind.id);
            assert!(!proves(kind, &[]), "{}: empty", kind.id);
            // Losing its last byte takes a disk image's trailer out of
            // place. The others are judged by their first bytes, so they
            // are cut inside those instead.
            let needed = match kind.id {
                "disk-image" => content.len(),
                "mac-package" => 28,
                "debian-package" => 68,
                "rpm-package" => 100,
                "windows-installer" => 512 + 96,
                other => panic!("{other}"),
            };
            assert!(proves(kind, &content[..needed]), "{}", kind.id);
            for cut in [1, 4, 8, needed / 2, needed - 1] {
                assert!(!proves(kind, &content[..cut]), "{}: {cut} bytes", kind.id);
            }
        }
    }

    #[test]
    fn the_right_first_bytes_are_not_enough() {
        let kind = |id: &str| KINDS.iter().find(|kind| kind.id == id).unwrap();
        let changed = |id: &str, at: usize, to: u8| {
            let mut content = sample(id);
            content[at] = to;
            content
        };

        // A disk image trailer with another version or length, or one that
        // is not at the very end.
        let image = kind("disk-image");
        assert!(!proves(image, &changed("disk-image", 1_000 + 7, 5)));
        assert!(!proves(image, &changed("disk-image", 1_000 + 10, 4)));
        let mut moved = sample("disk-image");
        moved.push(0);
        assert!(!proves(image, &moved));
        assert!(!proves(image, b"koly"));

        // An archive header that is too short to be one, or a later version.
        let package = kind("mac-package");
        assert!(!proves(package, &changed("mac-package", 5, 8)));
        assert!(!proves(package, &changed("mac-package", 7, 2)));

        // An `ar` archive of something else, such as a static library.
        let deb = kind("debian-package");
        let mut library = sample("debian-package");
        library[8..24].copy_from_slice(b"__.SYMDEF       ");
        assert!(!proves(deb, &library));
        assert!(!proves(deb, &changed("debian-package", 21, b'x')));
        assert!(proves(deb, &changed("debian-package", 21, b'/')));

        // An RPM lead with nothing after it.
        let rpm = kind("rpm-package");
        assert!(!proves(rpm, &changed("rpm-package", 96, 0)));

        // The same container holding a document, a patch, or no root entry.
        let msi = kind("windows-installer");
        let mut document = sample("windows-installer");
        document[512 + 80..512 + 84].copy_from_slice(&[0x06, 0x09, 0x02, 0x00]);
        assert!(!proves(msi, &document));
        assert!(!proves(msi, &changed("windows-installer", 512 + 80, 0x86)));
        assert!(!proves(msi, &changed("windows-installer", 512 + 66, 1)));
        assert!(!proves(msi, &changed("windows-installer", 30, 10)));
        // A directory said to start beyond the end of the file.
        assert!(!proves(msi, &changed("windows-installer", 48, 9)));
        assert!(!proves(msi, &changed("windows-installer", 51, 0xFF)));
    }

    #[test]
    fn only_an_ordinary_file_can_prove_anything() {
        let dir = tempfile::tempdir().unwrap();
        let kind = &KINDS[0];
        let folder = dir.path().join("folder.dmg");
        fs::create_dir(&folder).unwrap();
        assert!(!kind.proves(&folder).unwrap());
        assert!(kind.proves(&dir.path().join("missing.dmg")).is_err());

        #[cfg(unix)]
        {
            let real = dir.path().join("real.dmg");
            fs::write(&real, sample(kind.id)).unwrap();
            let link = dir.path().join("link.dmg");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert!(kind.proves(&real).unwrap());
            assert!(!kind.proves(&link).unwrap());
        }
    }
}
