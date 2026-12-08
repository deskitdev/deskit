//! A tree's file read safely and in order: opened only as a plain file in
//! Deskit's own folder and the very file looked at, its end checked first,
//! then streamed from the start with every byte added to the checksum.

use std::fs::File;
use std::io;
use std::path::Path;

use super::CAP;
use super::format::{END, HEADER_LEN, TAIL_LEN, Trailer, get_trailer};
use crate::fsutil::{Fnv, same_file};

/// Where a tree is read from: its file, kept open for the link lists, or
/// bytes in memory for the tests that damage one a byte at a time.
pub(super) enum Source {
    File(File, u64),
    #[cfg(test)]
    Bytes(Vec<u8>),
}

impl Source {
    pub(super) fn len(&self) -> u64 {
        match self {
            Source::File(_, len) => *len,
            #[cfg(test)]
            Source::Bytes(bytes) => bytes.len() as u64,
        }
    }

    pub(super) fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<()> {
        let end = at
            .checked_add(buf.len() as u64)
            .filter(|end| *end <= self.len());
        if end.is_none() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        match self {
            Source::File(file, _) => read_exact_at(file, buf, at),
            #[cfg(test)]
            Source::Bytes(bytes) => {
                let at = at as usize;
                buf.copy_from_slice(&bytes[at..at + buf.len()]);
                Ok(())
            }
        }
    }
}

#[cfg(unix)]
fn read_exact_at(file: &File, buf: &mut [u8], at: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buf, at)
}

/// Trees are written on Unix only, so there is nothing here to read.
#[cfg(not(unix))]
fn read_exact_at(_file: &File, _buf: &mut [u8], _at: u64) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Opens a tree's file for reading: only a plain file, in Deskit's own
/// folder at its own address, and the very file that was looked at.
pub(super) fn open(path: &Path, data_dir: &Path) -> Result<Source, &'static str> {
    if !cfg!(unix) {
        return Err("trees are kept on Unix only");
    }
    let looked = path
        .symlink_metadata()
        .map_err(|_| "there is none to read")?;
    if !looked.is_file() {
        return Err("it is not a plain file");
    }
    if !super::super::saved::own_folder(data_dir) {
        return Err("Deskit's folder is reached through a link");
    }
    let file = File::open(path).map_err(|_| "it could not be opened")?;
    let opened = file.metadata().map_err(|_| "it could not be opened")?;
    if !same_file(&looked, &opened) {
        return Err("it changed as it was opened");
    }
    if opened.len() > CAP {
        return Err("it is larger than a tree may be");
    }
    Ok(Source::File(file, opened.len()))
}

/// The trailer of a tree's file, checked for shape but not against the rest:
/// enough to say which folder a slot holds and when it was made.
pub(super) fn head(path: &Path, data_dir: &Path) -> Option<Trailer> {
    let source = open(path, data_dir).ok()?;
    trailer_of(&source).ok().map(|(trailer, ..)| trailer)
}

/// The trailer, its start, and the checksum the tail gives.
pub(super) fn trailer_of(source: &Source) -> Result<(Trailer, u64, u64), &'static str> {
    let len = source.len();
    if !(HEADER_LEN + TAIL_LEN..=CAP).contains(&len) {
        return Err("its length is not a tree's");
    }
    let mut tail = [0; TAIL_LEN as usize];
    source
        .read_at(&mut tail, len - TAIL_LEN)
        .map_err(|_| "its end could not be read")?;
    if &tail[12..] != END {
        return Err("it does not end as a tree does");
    }
    let trailer_len = u64::from(u32::from_le_bytes(tail[..4].try_into().unwrap_or([0; 4])));
    let checksum = u64::from_le_bytes(tail[4..12].try_into().unwrap_or([0; 8]));
    let start = (len - TAIL_LEN)
        .checked_sub(trailer_len)
        .filter(|start| *start >= HEADER_LEN)
        .ok_or("its trailer runs past its start")?;
    let mut bytes = vec![0; trailer_len as usize];
    source
        .read_at(&mut bytes, start)
        .map_err(|_| "its trailer could not be read")?;
    let trailer = get_trailer(&bytes).ok_or("its trailer is damaged")?;
    Ok((trailer, start, checksum))
}

/// Reads the file from the start in pieces, adding every byte to the
/// checksum as it goes.
pub(super) struct Stream<'a> {
    source: &'a Source,
    at: u64,
    end: u64,
    buf: Vec<u8>,
    used: usize,
    hash: Fnv,
}

const PIECE: usize = 64 * 1024;

impl<'a> Stream<'a> {
    pub(super) fn new(source: &'a Source, end: u64) -> Self {
        Self {
            source,
            at: 0,
            end,
            buf: Vec::new(),
            used: 0,
            hash: Fnv::new(),
        }
    }

    /// Where the next byte is in the file.
    pub(super) fn at(&self) -> u64 {
        self.at - (self.buf.len() - self.used) as u64
    }

    fn refill(&mut self) -> Option<()> {
        let left = self.end.checked_sub(self.at)?;
        let len = (left.min(PIECE as u64)) as usize;
        if len == 0 {
            return None;
        }
        self.buf.resize(len, 0);
        self.source.read_at(&mut self.buf, self.at).ok()?;
        self.hash.write(&self.buf);
        self.at += len as u64;
        self.used = 0;
        Some(())
    }

    pub(super) fn byte(&mut self) -> Option<u8> {
        if self.used == self.buf.len() {
            self.refill()?;
        }
        let byte = self.buf[self.used];
        self.used += 1;
        Some(byte)
    }

    pub(super) fn varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            let bits = u64::from(byte & 0x7f);
            if shift == 63 && bits > 1 {
                return None;
            }
            value |= bits << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    /// The next `len` bytes into `out`, which is emptied first.
    pub(super) fn fill(&mut self, out: &mut Vec<u8>, len: u64) -> Option<()> {
        if len > self.end - self.at() {
            return None;
        }
        out.clear();
        let mut left = len as usize;
        while left > 0 {
            if self.used == self.buf.len() {
                self.refill()?;
            }
            let n = left.min(self.buf.len() - self.used);
            out.extend_from_slice(&self.buf[self.used..self.used + n]);
            self.used += n;
            left -= n;
        }
        Some(())
    }

    /// Reads to the end (the trailer and its length), so every byte is in
    /// the checksum, and gives it.
    pub(super) fn finish(mut self) -> Option<u64> {
        self.used = self.buf.len();
        while self.at < self.end {
            self.refill()?;
        }
        Some(self.hash.finish())
    }
}
