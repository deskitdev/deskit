//! A saved folder tree read back: every folder's record in one arena, an
//! index of each folder's children by name, the largest files, and the
//! trailer. The hard links each folder lists are left in the file and read
//! when they are asked for.
//!
//! Everything is checked before a tree is given out, and a tree that fails
//! any check is not used at all: never a panic, never part of one. Damage is
//! found by the checksum and the marks at both ends; a file made to look
//! right is held to the shape a scan writes: ids dense, each parent older
//! than its child (so every folder leads to the root), names that are one
//! part of a path each and unique among their siblings, and totals that
//! agree with the records.

use std::path::{Path, PathBuf};

use super::file::{Source, Stream, head, open, trailer_of};
use super::format::{
    Big, Cursor, HEADER_LEN, LINKS_ENTRY, MAX_NAME, MIN_BIG, MIN_RECORD, SEAL_LEN, Trailer,
    get_big, header, path_of, sound_name,
};
use super::{FLAGS, tree_slots};

/// A saved folder tree, checked.
pub(crate) struct Tree {
    source: Source,
    trailer: Trailer,
    folders: Vec<Saved>,
    names: Vec<u8>,
    spans: Vec<Span>,
    /// Folder ids sorted by parent, then by name.
    children: Vec<u32>,
    /// Where each folder's children start in `children`; one more than
    /// there are folders, so each folder's end is the next one's start.
    starts: Vec<u32>,
    largest: Vec<Big>,
}

/// One folder as it was saved: its own figures only, so a change below it
/// never makes its record untrue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Saved {
    pub stamp: u64,
    /// Space on disk of the files directly inside that have one link.
    pub bytes_single: u64,
    /// The root's is itself.
    pub parent: u32,
    name_at: u32,
    /// Files directly inside, hard-linked ones included.
    pub files: u32,
    pub unreadable: u32,
    /// Index into `spans` of the first of this folder's, or `NO_LINKS`.
    links: u32,
    name_len: u16,
    pub flags: u8,
}

const NO_LINKS: u32 = u32::MAX;

impl Saved {
    /// A place for a record not yet read.
    const EMPTY: Saved = Saved {
        stamp: 0,
        bytes_single: 0,
        parent: 0,
        name_at: 0,
        files: 0,
        unreadable: 0,
        links: NO_LINKS,
        name_len: 0,
        flags: 0,
    };
}

/// Where part of a folder's list of hard-linked files is in the file. A
/// folder's parts follow one another in `spans`, which is sorted by folder.
#[derive(Debug, Clone, Copy)]
struct Span {
    folder: u32,
    at: u64,
    len: u32,
    count: u32,
}

/// A hard-linked file directly in a folder: its id and its size on disk.
pub(crate) type Link = (u64, u64);

impl Tree {
    /// The tree saved at `path`, or `None` with the reason in the debug log
    /// when there is none, or it is damaged, of another version, larger than
    /// a tree may be, reached through a link, or not what a scan writes.
    pub(crate) fn load(path: &Path, data_dir: &Path) -> Option<Tree> {
        match open(path, data_dir).and_then(Tree::read) {
            Ok(tree) => Some(tree),
            Err(why) => {
                if path.symlink_metadata().is_ok() {
                    log::debug!(
                        "analyze: the folder tree in {} is not used: {why}",
                        path.display()
                    );
                }
                None
            }
        }
    }

    /// The tree saved for `root`, if a slot holds a sound one.
    pub(crate) fn find(data_dir: &Path, root: &Path) -> Option<Tree> {
        tree_slots(data_dir)
            .into_iter()
            .find(|slot| head(slot, data_dir).is_some_and(|trailer| trailer.root == root))
            .and_then(|slot| Tree::load(&slot, data_dir))
    }

    pub(super) fn read(source: Source) -> Result<Tree, &'static str> {
        let (trailer, trailer_start, checksum) = trailer_of(&source)?;
        let records_end = trailer.records_end;
        if records_end < HEADER_LEN || records_end > trailer_start {
            return Err("its records run past their place");
        }
        let count = trailer.records;
        // A count the records' bytes could not hold is refused before
        // anything is set aside for it.
        if count == 0 || u64::from(count) > (records_end - HEADER_LEN) / MIN_RECORD {
            return Err("it holds another number of folders than it says");
        }
        if u64::from(trailer.largest) > (trailer_start - records_end) / MIN_BIG
            || trailer.largest > trailer.kept
        {
            return Err("its largest files are not what it says");
        }

        let mut stream = Stream::new(&source, source.len() - SEAL_LEN);
        let mut head = Vec::new();
        stream
            .fill(&mut head, HEADER_LEN)
            .ok_or("its start could not be read")?;
        if head[..] != header()[..] {
            return Err("it is not a tree of this version");
        }

        // Held for the whole of a quick rescan, so made at its exact size,
        // with which ids were found kept beside it, a byte each.
        let mut folders: Vec<Saved> = vec![Saved::EMPTY; count as usize];
        let mut found = vec![false; count as usize];
        let mut names = Vec::new();
        let mut spans = Vec::new();
        let mut body = Vec::new();
        while stream.at() < records_end {
            let head = stream.varint().ok_or("a record is damaged")?;
            let (len, kind) = (head >> 1, head & 1);
            let body_at = stream.at();
            if len > records_end - body_at {
                return Err("a record runs past the records' end");
            }
            stream.fill(&mut body, len).ok_or("a record is damaged")?;
            if kind == LINKS_ENTRY {
                let (folder, offset, links) = more_links(&body).ok_or("a link list is damaged")?;
                if folder >= count {
                    return Err("a link list names no folder");
                }
                spans.push(Span {
                    folder,
                    at: body_at + offset as u64,
                    len: (len - offset as u64) as u32,
                    count: links,
                });
                continue;
            }
            let Read { id, saved, links } =
                record(&body, &mut names).ok_or("a record is damaged")?;
            let slot = found
                .get_mut(id as usize)
                .ok_or("a folder's id is out of range")?;
            if *slot {
                return Err("two folders have one id");
            }
            *slot = true;
            if let Some((offset, count)) = links {
                spans.push(Span {
                    folder: id,
                    at: body_at + offset as u64,
                    len: (len - offset as u64) as u32,
                    count,
                });
            }
            folders[id as usize] = saved;
        }
        if stream.at() != records_end {
            return Err("the records end out of place");
        }
        if found.contains(&false) {
            return Err("a folder's record is missing");
        }
        drop(found);
        names.shrink_to_fit();
        // Each folder's parts together, so a folder points at its first.
        spans.sort_by_key(|span| span.folder);
        for (at, span) in spans.iter().enumerate().rev() {
            folders[span.folder as usize].links = at as u32;
        }

        // The list is small (a few hundred kilobytes) and bounded by the
        // file's own length, so it is read whole.
        let mut region = Vec::new();
        stream
            .fill(&mut region, trailer_start - records_end)
            .ok_or("its largest files could not be read")?;
        let mut cursor = Cursor::new(&region);
        let largest = (0..trailer.largest)
            .map(|_| get_big(&mut cursor))
            .collect::<Option<Vec<Big>>>()
            .ok_or("a largest file is damaged")?;
        if !cursor.is_empty() {
            return Err("the largest files end out of place");
        }
        if stream.finish() != Some(checksum) {
            return Err("it is damaged");
        }

        let tree = Tree::index(source, trailer, folders, names, spans, largest)?;
        tree.check()?;
        Ok(tree)
    }

    fn index(
        source: Source,
        trailer: Trailer,
        folders: Vec<Saved>,
        names: Vec<u8>,
        spans: Vec<Span>,
        largest: Vec<Big>,
    ) -> Result<Tree, &'static str> {
        let count = folders.len();
        let mut starts = vec![0u32; count + 1];
        for saved in &folders[1..] {
            starts[saved.parent as usize + 1] += 1;
        }
        for i in 1..=count {
            starts[i] += starts[i - 1];
        }
        let mut children = vec![0u32; count - 1];
        let mut next = starts.clone();
        for (id, saved) in folders.iter().enumerate().skip(1) {
            let at = &mut next[saved.parent as usize];
            children[*at as usize] = id as u32;
            *at += 1;
        }
        let mut tree = Tree {
            source,
            trailer,
            folders,
            names,
            spans,
            children: Vec::new(),
            starts,
            largest,
        };
        for id in 0..count {
            let range = tree.starts[id] as usize..tree.starts[id + 1] as usize;
            let siblings = &mut children[range];
            siblings.sort_unstable_by(|a, b| tree.name(*a).cmp(tree.name(*b)));
            if siblings
                .windows(2)
                .any(|pair| tree.name(pair[0]) == tree.name(pair[1]))
            {
                return Err("two folders in one have one name");
            }
        }
        tree.children = children;
        Ok(tree)
    }

    /// What a scan's own figures must agree with.
    fn check(&self) -> Result<(), &'static str> {
        let totals = &self.trailer.totals;
        let files: u64 = self.folders.iter().map(|f| u64::from(f.files)).sum();
        let unreadable: u64 = self.folders.iter().map(|f| u64::from(f.unreadable)).sum();
        let single = self
            .folders
            .iter()
            .try_fold(0u64, |sum, f| sum.checked_add(f.bytes_single));
        if files != totals.files
            || unreadable != totals.unreadable
            || totals.dirs != self.folders.len() as u64 - 1
            || single.is_none_or(|single| single > totals.bytes)
        {
            return Err("its folders do not add up to its totals");
        }
        let n = self.folders.len() as u32;
        let mut last = u64::MAX;
        for big in &self.largest {
            if big.folder >= n
                || big.bytes > last
                || self.trailer.floor.is_some_and(|f| big.bytes < f)
            {
                return Err("its largest files are not in order");
            }
            last = big.bytes;
        }
        Ok(())
    }

    pub(crate) fn trailer(&self) -> &Trailer {
        &self.trailer
    }

    #[cfg(all(test, unix))]
    pub(crate) fn root(&self) -> &Path {
        &self.trailer.root
    }

    /// How many folders, the root included. Ids are `0..len()`; the root's is 0.
    #[cfg(all(test, unix))]
    pub(crate) fn len(&self) -> usize {
        self.folders.len()
    }

    pub(crate) fn folder(&self, id: u32) -> &Saved {
        &self.folders[id as usize]
    }

    /// A folder's name in its parent, as the bytes the system gave; the
    /// root's is empty.
    pub(crate) fn name(&self, id: u32) -> &[u8] {
        let saved = &self.folders[id as usize];
        let at = saved.name_at as usize;
        &self.names[at..at + saved.name_len as usize]
    }

    /// A folder's subfolders, sorted by name.
    pub(crate) fn children(&self, id: u32) -> &[u32] {
        let id = id as usize;
        &self.children[self.starts[id] as usize..self.starts[id + 1] as usize]
    }

    /// The subfolder of `id` called `name`, if one was saved.
    pub(crate) fn child(&self, id: u32, name: &[u8]) -> Option<u32> {
        let children = self.children(id);
        children
            .binary_search_by(|child| self.name(*child).cmp(name))
            .ok()
            .map(|at| children[at])
    }

    /// Where a folder is: the root joined with each name on the way down.
    pub(crate) fn path(&self, id: u32) -> Option<PathBuf> {
        let mut names = Vec::new();
        let mut at = id;
        while at != 0 {
            names.push(self.name(at));
            at = self.folders[at as usize].parent;
        }
        let mut path = self.trailer.root.clone();
        for name in names.iter().rev() {
            path.push(path_of(name)?);
        }
        Some(path)
    }

    /// The hard-linked files directly in a folder, read from the file now:
    /// `None` when they cannot be read as they were written, which a caller
    /// takes as the tree no longer being one to trust.
    /// Sorted by file id.
    pub(crate) fn links(&self, id: u32) -> Option<Vec<Link>> {
        let saved = &self.folders[id as usize];
        let mut links = Vec::new();
        if saved.links == NO_LINKS {
            return Some(links);
        }
        let spans = self.spans.get(saved.links as usize..)?;
        let mut bytes = Vec::new();
        for span in spans.iter().take_while(|span| span.folder == id) {
            bytes.resize(span.len as usize, 0);
            self.source.read_at(&mut bytes, span.at).ok()?;
            links.extend(links_of(&bytes, span.count)?);
        }
        links.sort_unstable();
        Some(links)
    }

    /// The largest files, largest first, at most [`Trailer::kept`].
    pub(crate) fn largest(&self) -> &[Big] {
        &self.largest
    }

    /// Every file id any folder lists as hard-linked, sorted, each once:
    /// `None` when a list cannot be read as it was written.
    pub(crate) fn link_ids(&self) -> Option<Vec<u64>> {
        let mut ids = Vec::new();
        let mut bytes = Vec::new();
        let mut tidy_at = 1 << 16;
        for span in &self.spans {
            bytes.resize(span.len as usize, 0);
            self.source.read_at(&mut bytes, span.at).ok()?;
            ids.extend(
                links_of(&bytes, span.count)?
                    .into_iter()
                    .map(|(ino, _)| ino),
            );
            // Kept small as it goes: a package store lists the same few
            // files from thousands of folders.
            if ids.len() > tidy_at {
                ids.sort_unstable();
                ids.dedup();
                tidy_at = tidy_at.max(2 * ids.len());
            }
        }
        ids.sort_unstable();
        ids.dedup();
        ids.shrink_to_fit();
        Some(ids)
    }
}

/// One record's body as read: its id, what is kept of it, and where its
/// links start in the body with how many there are.
struct Read {
    id: u32,
    saved: Saved,
    links: Option<(usize, u32)>,
}

fn record(body: &[u8], names: &mut Vec<u8>) -> Option<Read> {
    let mut cursor = Cursor::new(body);
    let id = u32::try_from(cursor.varint()?).ok()?;
    let parent = u32::try_from(cursor.varint()?).ok()?;
    let stamp = cursor.u64()?;
    let flags = cursor.byte()?;
    let name_len = usize::try_from(cursor.varint()?).ok()?;
    if name_len > MAX_NAME {
        return None;
    }
    let name = cursor.take(name_len)?;
    // The root is its own parent and has no name; every other folder is
    // younger than its parent, so following parents always ends at the root.
    let placed = if id == 0 {
        parent == 0 && name.is_empty()
    } else {
        parent < id && sound_name(name)
    };
    if !placed || flags & !FLAGS != 0 {
        return None;
    }
    let files = u32::try_from(cursor.varint()?).ok()?;
    let bytes_single = cursor.varint()?;
    let unreadable = u32::try_from(cursor.varint()?).ok()?;
    let count = u32::try_from(cursor.varint()?).ok()?;
    let links_at = cursor.at();
    links_of(&body[links_at..], count)?;
    let name_at = u32::try_from(names.len()).ok()?;
    names.extend_from_slice(name);
    let saved = Saved {
        stamp,
        bytes_single,
        parent,
        name_at,
        files,
        unreadable,
        links: NO_LINKS,
        name_len: name_len as u16,
        flags,
    };
    Some(Read {
        id,
        saved,
        links: (count > 0).then_some((links_at, count)),
    })
}

/// A kind-1 entry: the folder it is for, where its links start in the body
/// and how many there are (at least one).
fn more_links(body: &[u8]) -> Option<(u32, usize, u32)> {
    let mut cursor = Cursor::new(body);
    let folder = u32::try_from(cursor.varint()?).ok()?;
    let count = u32::try_from(cursor.varint()?).ok()?;
    let at = cursor.at();
    if count == 0 {
        return None;
    }
    links_of(&body[at..], count)?;
    Some((folder, at, count))
}

/// A list of hard-linked files as written: each id less the one before.
/// All of `bytes` must be the list.
fn links_of(bytes: &[u8], count: u32) -> Option<Vec<Link>> {
    // Each takes two bytes at least.
    if count as usize > bytes.len() / 2 {
        return None;
    }
    let mut cursor = Cursor::new(bytes);
    let mut links = Vec::with_capacity(count as usize);
    let mut ino = 0u64;
    for _ in 0..count {
        ino = ino.checked_add(cursor.varint()?)?;
        links.push((ino, cursor.varint()?));
    }
    cursor.is_empty().then_some(links)
}
