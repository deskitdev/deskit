//! Opening a folder and the one system call. The only `unsafe` of the crate
//! is in `bulk` below, on macOS.

pub(crate) use imp::{bulk, open};

#[cfg(target_os = "macos")]
mod imp {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;

    use crate::Error;
    use crate::layout::{COMMON, FILE};

    /// Opens `folder` for reading its entries. `std::fs::read_dir` calls
    /// `opendir`, which opens without `O_NOFOLLOW` and so follows a link at
    /// the last part of the path (a test holds that). Here `O_NOFOLLOW` is
    /// added: a folder that became a link since it was listed is not
    /// followed, and the open fails (with `ENOTDIR` on macOS, which checks
    /// `O_DIRECTORY` first, not `ELOOP`). `O_NONBLOCK` so a FIFO in its
    /// place never holds the open up (a test holds that too).
    pub(crate) fn open(folder: &Path) -> Result<File, Error> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(folder)
            .map_err(Error::Unreadable)
    }

    /// One call: fills `buf` with as many of the folder's next entries as
    /// fit and says how many, 0 once there are no more.
    ///
    /// No options. In particular not `FSOPT_RETURN_REALDEV`: with it, a
    /// file on the sealed system volume (`/usr/bin`) came back with that
    /// volume's own device (0x1000013 on the owner's Mac) where `lstat`
    /// gives the volume group's (0x1000012), and the hard-link set keys on
    /// what `lstat` gives.
    #[allow(unsafe_code)]
    pub(crate) fn bulk(dir: &File, buf: &mut [u8]) -> io::Result<usize> {
        let mut asked = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: COMMON,
            volattr: 0,
            dirattr: 0,
            fileattr: FILE,
            forkattr: 0,
        };
        let options = 0;
        // SAFETY: the descriptor is that of a folder `dir` holds open, and
        // `dir` is borrowed for the whole call, so it cannot be closed or
        // reused meanwhile. `asked` is a plain, fully initialised `attrlist`
        // on this stack frame; the kernel only reads it. The buffer's
        // pointer and length are those of `buf`, a live slice we borrow
        // mutably for the call, so the kernel writes at most `buf.len()`
        // bytes into memory nothing else reads or writes meanwhile, and any
        // byte pattern is a valid `u8`. No pointer outlives the call.
        let got = unsafe {
            libc::getattrlistbulk(
                dir.as_raw_fd(),
                (&raw mut asked).cast(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                options,
            )
        };
        if got < 0 {
            return Err(io::Error::last_os_error());
        }
        usize::try_from(got).map_err(io::Error::other)
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::fs::File;
    use std::io;
    use std::path::Path;

    use crate::Error;

    pub(crate) fn open(_folder: &Path) -> Result<File, Error> {
        Err(Error::Unsupported(unsupported()))
    }

    pub(crate) fn bulk(_dir: &File, _buf: &mut [u8]) -> io::Result<usize> {
        Err(unsupported())
    }

    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "getattrlistbulk is only on macOS",
        )
    }
}
