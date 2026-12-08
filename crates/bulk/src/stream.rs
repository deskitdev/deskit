//! A folder's records handed over a buffer at a time, from any source of
//! filled buffers: the system call in use, hand-built buffers in tests.

use std::io;

use crate::layout::{self, Raw};
use crate::{Entry, Error, Failed};

/// Fills `buf` from `fill` until it says there is no more (0), and after
/// each fill checks the whole buffer, then hands its entries to `each`.
/// `raw` is scratch for one buffer's entries, cleared before each and left
/// empty. Says how many entries were handed over, or on a failure how many
/// had been by then: a failed call (`EINTR` is tried again) or a buffer that
/// does not hold together, none of whose entries is handed over.
pub(crate) fn stream(
    buf: &mut [u8],
    raw: &mut Vec<Raw>,
    mut fill: impl FnMut(&mut [u8]) -> io::Result<usize>,
    mut each: impl FnMut(Entry<'_>),
) -> Result<usize, Failed> {
    let mut handed_over = 0;
    loop {
        raw.clear();
        let count = match fill(buf) {
            Ok(0) => return Ok(handed_over),
            Ok(count) => count,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(Failed {
                    error: Error::Unsupported(e),
                    handed_over,
                });
            }
        };
        if let Err(malformed) = layout::parse(buf, count, raw) {
            raw.clear();
            return Err(Failed {
                error: Error::Malformed(malformed),
                handed_over,
            });
        }
        for entry in raw.iter() {
            each(Entry {
                name: &buf[entry.name.clone()],
                found: entry.found,
            });
        }
        handed_over += raw.len();
    }
}
