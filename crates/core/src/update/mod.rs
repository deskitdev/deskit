//! Bringing a copy of `dkit` that stands on its own up to date.
//!
//! This is the only part of Deskit that reaches the network, and it only
//! runs when the person asks for it. It does what the install script does,
//! with the same files from the same place: download the release for this
//! machine with the system's `curl`, check it against its published
//! checksum, unpack it with the system's `tar`, and make sure the new
//! program runs. Only then is the old one replaced, by a rename, so an
//! update that is interrupted leaves the old program working.
//!
//! [`fetch`] changes nothing outside a temporary folder. [`replace`] is the
//! one step that touches the installed program.

mod version;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};

pub use self::version::compare;
use crate::install::Install;
use crate::program;
use crate::{Error, Result};

const REPO: &str = "deskitdev/deskit";

/// A release is a few megabytes; this allows for a slow connection without
/// letting a stalled one hang for good.
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(300);
const CHECKSUM_LIMIT: Duration = Duration::from_secs(60);
const UNPACK_LIMIT: Duration = Duration::from_secs(60);
const TRY_LIMIT: Duration = Duration::from_secs(10);

/// Where to download from. The two settings are the install script's own,
/// read by the caller from `DESKIT_DOWNLOAD_BASE` and `DESKIT_VERSION`.
#[derive(Debug, Clone, Default)]
pub struct Source {
    /// A folder or address holding the release files, for trying an update
    /// against local files. `None` means the project's releases.
    pub base: Option<String>,
    /// A release tag such as `v0.1.0`. `None` means the latest release.
    pub version: Option<String>,
}

impl Source {
    /// The address the release files are under, and whether it is the
    /// project's own.
    fn base(&self) -> (String, bool) {
        let set = |value: &Option<String>| value.clone().filter(|text| !text.is_empty());
        if let Some(base) = set(&self.base) {
            let base = base.trim_end_matches('/').to_string();
            // A plain folder is given to curl as a file address.
            let address = if base.contains("://") {
                base
            } else if base.starts_with('/') {
                format!("file://{base}")
            } else {
                format!("file:///{}", base.replace('\\', "/"))
            };
            return (address, false);
        }
        let address = match set(&self.version).filter(|version| version != "latest") {
            None => format!("https://github.com/{REPO}/releases/latest/download"),
            Some(tag) => format!("https://github.com/{REPO}/releases/download/{tag}"),
        };
        (address, true)
    }
}

/// The release file for the system this program was built for, named as
/// the release workflow names it. `None` where no build is published.
pub fn asset() -> Option<&'static str> {
    let name = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "dkit-aarch64-apple-darwin.tar.gz"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "dkit-x86_64-apple-darwin.tar.gz"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "dkit-aarch64-unknown-linux-musl.tar.gz"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "dkit-x86_64-unknown-linux-musl.tar.gz"
    } else if cfg!(all(windows, target_arch = "x86_64")) {
        "dkit-x86_64-pc-windows-msvc.zip"
    } else {
        return None;
    };
    Some(name)
}

/// What the program file is called inside a release.
const fn program_name() -> &'static str {
    if cfg!(windows) { "dkit.exe" } else { "dkit" }
}

/// A downloaded release that passed every check and is ready to install.
/// Its files are deleted when this is dropped.
#[derive(Debug)]
pub struct Fetched {
    /// The version the new program reports, such as `0.2.0`.
    pub version: String,
    program: PathBuf,
    _work: WorkDir,
}

/// What an update found or did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    /// The version of the program that is running.
    pub current: String,
    /// The version of the release that was found. `None` when none was
    /// looked for, because this copy is not Deskit's to update.
    pub latest: Option<String>,
    pub state: State,
    #[serde(flatten)]
    pub install: Install,
    /// The command to run instead, for a copy something else manages.
    pub command: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The running program is the release that was found.
    UpToDate,
    /// A newer release exists and nothing was changed.
    Available,
    /// The program was replaced with the release.
    Updated,
    /// The running program is newer than the release that was found.
    Ahead,
    /// A package manager or a build put this copy here; it was left alone.
    Managed,
}

/// The small file each release publishes that holds its version and
/// nothing else, such as `0.2.0`.
pub const VERSION_FILE: &str = "version.txt";

/// Asks which version the release is, without downloading the release.
///
/// A named tag is its own answer. Otherwise the release's version file is
/// read: a few bytes, and nothing that was downloaded is run.
pub fn latest(source: &Source) -> Result<String> {
    let named = source
        .version
        .as_deref()
        .filter(|tag| !tag.is_empty() && *tag != "latest");
    if let Some(tag) = named {
        return version_text(tag.strip_prefix('v').unwrap_or(tag))
            .ok_or_else(|| refuse(format!("{tag} is not a release tag such as v0.2.0")));
    }
    let curl = tool("curl")?;
    let (base, official) = source.base();
    let work = WorkDir::create()?;
    let file = work.path.join(VERSION_FILE);
    download(
        &curl,
        &format!("{base}/{VERSION_FILE}"),
        &file,
        official,
        CHECKSUM_LIMIT,
    )
    .map_err(|reason| {
        refuse(format!(
            "could not find out which version is the latest ({reason})"
        ))
    })?;
    let said = fs::read_to_string(&file).unwrap_or_default();
    let version = version_text(said.trim())
        .ok_or_else(|| refuse("the release does not say which version it is".into()))?;
    log::debug!("update: the release says it is {version}");
    Ok(version)
}

/// `text` when it could be a version: not empty, and only the characters
/// a version is written with. It is shown to the user and compared, so
/// nothing else is let through.
fn version_text(text: &str) -> Option<String> {
    (!text.is_empty()
        && text.len() <= 64
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+')))
    .then(|| text.to_string())
}

/// Downloads the release for this machine into a temporary folder, checks
/// it against its published checksum, unpacks it and asks the new program
/// for its version. Nothing outside that folder is touched.
///
/// `on_step` is told what is happening, for a caller that shows progress.
pub fn fetch(source: &Source, on_step: &mut dyn FnMut(&str)) -> Result<Fetched> {
    let file = asset().ok_or_else(|| {
        refuse(format!(
            "there is no published build for this system yet. Build from source instead: \
             https://github.com/{REPO}#quick-start"
        ))
    })?;
    let curl = tool("curl")?;
    let tar = tool("tar")?;
    let (base, official) = source.base();
    let work = WorkDir::create()?;
    let archive = work.path.join(file);
    let expected_file = work.path.join("expected");

    on_step(&format!("Downloading {file}"));
    download(
        &curl,
        &format!("{base}/{file}"),
        &archive,
        official,
        DOWNLOAD_LIMIT,
    )
    .map_err(|reason| refuse(format!("could not download {base}/{file}: {reason}")))?;
    download(
        &curl,
        &format!("{base}/{file}.sha256"),
        &expected_file,
        official,
        CHECKSUM_LIMIT,
    )
    .map_err(|reason| {
        refuse(format!(
            "could not download the checksum for {file} ({reason}), so the download cannot be \
             checked"
        ))
    })?;

    on_step("Checking the download");
    let published = fs::read_to_string(&expected_file).unwrap_or_default();
    let expected = published_checksum(&published).ok_or_else(|| {
        refuse(format!(
            "the published checksum for {file} is not a SHA-256 checksum, so the download cannot \
             be checked"
        ))
    })?;
    let actual = checksum(&archive)
        .map_err(|e| Error::io(format!("cannot read {}", archive.display()), e))?;
    log::debug!("update: checksum expected {expected}, download has {actual}");
    if actual != expected {
        return Err(refuse(
            "the download does not match its published checksum".into(),
        ));
    }

    let out = work.path.join("out");
    fs::create_dir(&out).map_err(|e| Error::io("cannot unpack the download", e))?;
    let program = unpack(&tar, &archive, &out)?;
    let version = version_of(&program)?;
    log::debug!("update: the release is dkit {version}");
    Ok(Fetched {
        version,
        program,
        _work: work,
    })
}

/// Checks that the folder holding the program can be written to, so an
/// update that cannot finish is refused before anything is downloaded.
/// Deskit never asks for administrator rights to get past this.
pub fn writable(target: &Path) -> Result<()> {
    let probe = staging_path(target)?;
    let made = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe);
    match made {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(not_writable(target, &e)),
    }
}

/// Puts the fetched program where `target` is. The new file is written
/// beside the old one and renamed over it, so `target` is at every moment
/// either the old program or the new one, whole.
pub fn replace(fetched: &Fetched, target: &Path) -> Result<()> {
    let staged = staging_path(target)?;
    let fail = |e: std::io::Error| {
        let _ = fs::remove_file(&staged);
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            not_writable(target, &e)
        } else {
            Error::io(
                format!("cannot replace {}; it was left as it was", target.display()),
                e,
            )
        }
    };
    let old = target.metadata().map_err(fail)?;
    fs::copy(&fetched.program, &staged).map_err(fail)?;
    // The program keeps the permissions it had.
    #[cfg(unix)]
    fs::set_permissions(&staged, old.permissions()).map_err(fail)?;
    #[cfg(not(unix))]
    let _ = old;
    // On disk before it takes the old one's place. Windows syncs only a file
    // opened for writing. Elsewhere reading is enough, and all that the
    // permissions just copied may allow.
    fs::OpenOptions::new()
        .read(true)
        .write(cfg!(windows))
        .open(&staged)
        .and_then(|file| file.sync_all())
        .map_err(fail)?;
    swap(&staged, target).map_err(fail)?;
    log::debug!("update: replaced {}", target.display());
    Ok(())
}

#[cfg(not(windows))]
fn swap(staged: &Path, target: &Path) -> std::io::Result<()> {
    fs::rename(staged, target)
}

/// Windows will not overwrite a program that is running, but it will rename
/// one. The old program is moved aside first and put back if the new one
/// cannot take its place. It stays beside the new one until the next update,
/// since it cannot be deleted while it runs.
#[cfg(windows)]
fn swap(staged: &Path, target: &Path) -> std::io::Result<()> {
    let aside = set_aside_path(target);
    let _ = fs::remove_file(&aside);
    if aside.symlink_metadata().is_ok() {
        // Not a missing right, which is what the system's error says: the
        // program the last update replaced is most likely still running.
        return Err(std::io::Error::new(
            std::io::ErrorKind::ResourceBusy,
            format!(
                "{} cannot be deleted. Close every dkit that is still running and try again",
                aside.display()
            ),
        ));
    }
    fs::rename(target, &aside)?;
    if let Err(e) = fs::rename(staged, target) {
        let _ = fs::rename(&aside, target);
        return Err(e);
    }
    Ok(())
}

/// Where Windows keeps the program an update replaced: `dkit.exe.old`.
#[cfg(any(windows, test))]
fn set_aside_path(target: &Path) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    target.with_file_name(name)
}

/// The new program's place beside the old one before the rename. In the
/// same folder, so the rename never crosses to another disk.
fn staging_path(target: &Path) -> Result<PathBuf> {
    let folder = target
        .parent()
        .ok_or_else(|| refuse(format!("{} has no folder", target.display())))?;
    Ok(folder.join(format!(".dkit-update-{}", std::process::id())))
}

fn not_writable(target: &Path, error: &std::io::Error) -> Error {
    let folder = target.parent().unwrap_or(target);
    refuse(format!(
        "cannot write to {} ({error}). Deskit does not ask for administrator rights: update \
         this copy the way it was installed, or move dkit to a folder you own",
        folder.display()
    ))
}

/// Every refusal ends the same way, so no one is left wondering.
fn refuse(reason: String) -> Error {
    Error::Update(format!("{reason}. Nothing was changed."))
}

/// A system tool by its full path, so the answer cannot come from another
/// program of the same name earlier on `PATH`.
fn tool(name: &str) -> Result<PathBuf> {
    let candidates: Vec<PathBuf> = if cfg!(windows) {
        let root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .filter(|root| root.is_absolute())
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        vec![root.join("System32").join(format!("{name}.exe"))]
    } else {
        vec![
            Path::new("/usr/bin").join(name),
            Path::new("/bin").join(name),
        ]
    };
    let places = candidates
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(" or ");
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .ok_or_else(|| {
            refuse(format!(
                "{name} is needed to update and was not found at {places}"
            ))
        })
}

fn download(
    curl: &Path,
    address: &str,
    to: &Path,
    official: bool,
    limit: Duration,
) -> std::result::Result<(), String> {
    // The project's releases are only ever fetched over https, redirects
    // included. A base someone set by hand may be a local folder.
    let allowed = if official {
        "=https"
    } else {
        "=https,http,file"
    };
    let args: [&std::ffi::OsStr; 12] = [
        "-fsSL".as_ref(),
        "--proto".as_ref(),
        allowed.as_ref(),
        "--proto-redir".as_ref(),
        "=https".as_ref(),
        "--connect-timeout".as_ref(),
        "20".as_ref(),
        "--retry".as_ref(),
        "0".as_ref(),
        address.as_ref(),
        "-o".as_ref(),
        to.as_os_str(),
    ];
    let ran = program::run(&curl.to_string_lossy(), &args, None, limit)?;
    if ran.success && to.is_file() {
        return Ok(());
    }
    let said = ran.stderr.trim().trim_start_matches("curl: ");
    Err(if said.is_empty() {
        "the download failed".to_string()
    } else {
        said.to_string()
    })
}

/// The checksum in a published `.sha256` file: its first word, when that
/// is 64 hexadecimal digits. Lower case, as [`checksum`] gives it.
fn published_checksum(text: &str) -> Option<String> {
    let word = text.split_whitespace().next()?;
    (word.len() == 64 && word.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| word.to_ascii_lowercase())
}

/// The SHA-256 of a file's content, as lower-case hexadecimal.
pub fn checksum(path: &Path) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Takes the program, and nothing else, out of the archive.
fn unpack(tar: &Path, archive: &Path, out: &Path) -> Result<PathBuf> {
    let name = program_name();
    let tar = tar.to_string_lossy();
    // The release workflow stores it as `./dkit`; a hand-made archive may
    // say `dkit`. Windows' tar reads the zip by its content.
    let members: &[String] = &[format!("./{name}"), name.to_string()];
    let flags = if cfg!(windows) { "-xf" } else { "-xzf" };
    let extracted = members.iter().any(|member| {
        let args: [&std::ffi::OsStr; 5] = [
            flags.as_ref(),
            archive.as_os_str(),
            "-C".as_ref(),
            out.as_os_str(),
            member.as_ref(),
        ];
        program::run(&tar, &args, None, UNPACK_LIMIT).is_ok_and(|ran| ran.success)
    });
    let program = out.join(name);
    // An ordinary file and nothing else: an archive could hold a link.
    let ordinary = program
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_file());
    if !extracted || !ordinary {
        return Err(refuse(format!("the download does not contain {name}")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755))
            .map_err(|e| Error::io("cannot prepare the downloaded dkit", e))?;
    }
    Ok(program)
}

/// Runs the new program once. That proves it works on this machine before
/// it replaces one that does, and lets the caller check it is the version
/// the release said it was.
fn version_of(program: &Path) -> Result<String> {
    let does_not_run = || refuse("the downloaded dkit does not run on this machine".into());
    let ran = program::run(&program.to_string_lossy(), &["--version"], None, TRY_LIMIT)
        .map_err(|_| does_not_run())?;
    let version = ran
        .stdout
        .trim()
        .strip_prefix("dkit ")
        .and_then(version_text);
    match version {
        Some(version) if ran.success => Ok(version),
        _ => Err(does_not_run()),
    }
}

/// A folder of this program's own in the system's temporary folder, deleted
/// when dropped.
#[derive(Debug)]
struct WorkDir {
    path: PathBuf,
}

impl WorkDir {
    fn create() -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.subsec_nanos());
        let base = std::env::temp_dir();
        for attempt in 0..100u32 {
            let path = base.join(format!(
                "dkit-update-{}-{nanos}-{attempt}",
                std::process::id()
            ));
            #[cfg(unix)]
            let builder = {
                // Only this user may put files where a program will be run from.
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                builder
            };
            #[cfg(not(unix))]
            let builder = fs::DirBuilder::new();
            // Creating fails if anything is already there, a link included,
            // so the folder is always a new one of our own.
            match builder.create(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    return Err(Error::io(
                        format!("cannot make a temporary folder in {}", base.display()),
                        e,
                    ));
                }
            }
        }
        Err(refuse(format!(
            "cannot make a temporary folder in {}",
            base.display()
        )))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_files_come_from_where_the_install_script_looks() {
        let source = |base: Option<&str>, version: Option<&str>| Source {
            base: base.map(str::to_string),
            version: version.map(str::to_string),
        };
        let latest = "https://github.com/deskitdev/deskit/releases/latest/download";
        assert_eq!(source(None, None).base(), (latest.to_string(), true));
        assert_eq!(source(Some(""), Some("")).base().0, latest);
        assert_eq!(source(None, Some("latest")).base().0, latest);
        assert_eq!(
            source(None, Some("v0.2.0")).base().0,
            "https://github.com/deskitdev/deskit/releases/download/v0.2.0"
        );
        // A base that was set wins, as it does in the script.
        assert_eq!(
            source(Some("file:///tmp/rel/"), Some("v0.2.0")).base(),
            ("file:///tmp/rel".to_string(), false)
        );
        assert_eq!(source(Some("/tmp/rel"), None).base().0, "file:///tmp/rel");
        assert_eq!(source(Some(r"C:\rel"), None).base().0, "file:///C:/rel");
    }

    #[test]
    fn this_build_has_a_release_file_with_a_published_name() {
        // The names the release workflow gives its files.
        let published = [
            "dkit-aarch64-apple-darwin.tar.gz",
            "dkit-x86_64-apple-darwin.tar.gz",
            "dkit-x86_64-unknown-linux-musl.tar.gz",
            "dkit-aarch64-unknown-linux-musl.tar.gz",
            "dkit-x86_64-pc-windows-msvc.zip",
        ];
        if let Some(file) = asset() {
            assert!(published.contains(&file), "{file}");
        }
        let workflow = include_str!("../../../../.github/workflows/release.yml");
        for file in published {
            let target = file
                .trim_start_matches("dkit-")
                .trim_end_matches(".tar.gz")
                .trim_end_matches(".zip");
            assert!(workflow.contains(&format!("target: {target},")), "{target}");
        }
        assert!(workflow.contains(r#"name="dkit-${{ matrix.target }}""#));
        // The file `latest` reads has to be published too.
        assert!(workflow.contains(&format!("dist/{VERSION_FILE}")));
    }

    #[test]
    fn a_named_tag_is_its_own_version_and_needs_no_download() {
        let named = |tag: &str| {
            latest(&Source {
                base: Some("/nowhere/at/all".into()),
                version: Some(tag.into()),
            })
        };
        assert_eq!(named("v0.2.0").unwrap(), "0.2.0");
        assert_eq!(named("v0.1.0-alpha.2").unwrap(), "0.1.0-alpha.2");
        assert!(named("v0.2.0; rm").is_err());
    }

    #[test]
    fn only_something_written_like_a_version_is_taken_as_one() {
        assert_eq!(
            version_text("0.2.0-beta.1+b7").as_deref(),
            Some("0.2.0-beta.1+b7")
        );
        for bad in ["", "0.2.0 extra", "<html>", "0.2.0\n0.3.0", &"1".repeat(65)] {
            assert_eq!(version_text(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_published_checksum_is_one_sha256_and_nothing_less() {
        let sum = "A7507d819769d01a365ab707794a4084392c824f54a7a6a7862f8c3d0892b283";
        let lower = sum.to_ascii_lowercase();
        assert_eq!(published_checksum(sum), Some(lower.clone()));
        assert_eq!(
            published_checksum(&format!("{sum}  dkit.tar.gz\n")),
            Some(lower.clone())
        );
        assert_eq!(published_checksum(&format!("\n {sum}\r\n")), Some(lower));
        for bad in [
            "",
            "\n",
            "not found",
            &sum[1..],
            &format!("{sum}0"),
            &sum.replace('7', "g"),
        ] {
            assert_eq!(published_checksum(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn checksum_is_the_sha256_of_the_content() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        fs::write(&file, "abc").unwrap();
        assert_eq!(
            checksum(&file).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        fs::write(&file, "").unwrap();
        assert_eq!(
            checksum(&file).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn the_new_program_waits_beside_the_old_one() {
        let target = crate::env::abs("/home/sam/.local/bin/dkit.exe");
        let staged = staging_path(&target).unwrap();
        assert_eq!(staged.parent(), target.parent());
        assert!(
            staged
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".dkit-update-")
        );
        assert_eq!(
            set_aside_path(&target),
            crate::env::abs("/home/sam/.local/bin/dkit.exe.old")
        );
    }

    #[test]
    fn a_folder_that_cannot_be_written_to_is_refused_before_anything_else() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("bin").join("dkit");
        // The folder is not there at all, which no one can write to.
        let error = writable(&target).unwrap_err().to_string();
        assert!(
            error.contains("cannot write to")
                && error.contains("administrator rights")
                && error.ends_with("Nothing was changed."),
            "{error}"
        );
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        writable(&target).unwrap();
        // The check leaves nothing behind.
        assert_eq!(fs::read_dir(target.parent().unwrap()).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn the_new_program_takes_the_old_ones_place_which_stays_beside_it() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("dkit.exe");
        let aside = dir.path().join("dkit.exe.old");
        let work = WorkDir::create().unwrap();
        let fetched = Fetched {
            version: "9.9.9".into(),
            program: work.path.join("new.exe"),
            _work: work,
        };
        fs::write(&fetched.program, "new").unwrap();
        fs::write(&target, "first").unwrap();
        let read = |path: &Path| fs::read_to_string(path).unwrap();

        replace(&fetched, &target).unwrap();
        assert_eq!(
            (read(&target), read(&aside)),
            ("new".into(), "first".into())
        );

        // The next update puts the one before it in place of that.
        fs::write(&target, "second").unwrap();
        replace(&fetched, &target).unwrap();
        assert_eq!(read(&aside), "second");

        // Unless it cannot be deleted, as while it still runs: then nothing
        // changes, and the reason is not put down to missing rights.
        fs::write(&target, "third").unwrap();
        let open = fs::File::options()
            .read(true)
            .share_mode(1)
            .open(&aside)
            .unwrap();
        let error = replace(&fetched, &target).unwrap_err().to_string();
        assert!(
            error.contains("dkit.exe.old cannot be deleted") && !error.contains("administrator"),
            "{error}"
        );
        drop(open);
        assert_eq!(
            (read(&target), read(&aside)),
            ("third".into(), "second".into())
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
