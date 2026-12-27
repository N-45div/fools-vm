//! One version of the volume, and the function that turns it into the next.
//!
//! A `State` is a few pointers into persistent (path-copying) maps: cloning it
//! is O(1), and changing a clone copies only the tree paths and pages touched.
//! `State::apply` is a pure, deterministic function of the state and the
//! record, which is what makes replaying a log give back the same volume.

use crate::error::{Error, Result};
use crate::types::*;
use bytes::Bytes;
use rpds::RedBlackTreeMapSync as Map;

const PAGE: u64 = PAGE_SIZE as u64;

#[derive(Clone)]
pub(crate) struct State {
    inodes: Map<Ino, Inode>,
    /// Every operation id in this version's history, with where it committed.
    /// Being part of the version is what scopes ids to a branch: a child starts
    /// from the set as it was at the branch point.
    applied: Map<OpId, Seq>,
    next_ino: Ino,
}

#[derive(Clone)]
struct Inode {
    mode: u32,
    nlink: u32,
    atime_ns: i64,
    mtime_ns: i64,
    ctime_ns: i64,
    body: Body,
}

#[derive(Clone)]
enum Body {
    /// A page may be missing or short; what is not stored reads as zeros.
    /// Invariant: no byte is stored at or beyond `size`.
    File {
        size: u64,
        pages: Map<u64, Bytes>,
    },
    Dir {
        parent: Ino,
        entries: Map<Bytes, Ino>,
    },
}

impl Inode {
    fn new(mode: u32, time_ns: i64, body: Body) -> Self {
        let nlink = if matches!(body, Body::Dir { .. }) { 2 } else { 1 };
        Inode { mode: mode & 0o7777, nlink, atime_ns: time_ns, mtime_ns: time_ns, ctime_ns: time_ns, body }
    }

    fn kind(&self) -> FileKind {
        match self.body {
            Body::File { .. } => FileKind::File,
            Body::Dir { .. } => FileKind::Dir,
        }
    }

    fn entries(&self) -> Result<&Map<Bytes, Ino>> {
        match &self.body {
            Body::Dir { entries, .. } => Ok(entries),
            Body::File { .. } => Err(Error::NotADirectory),
        }
    }

    fn touch(&mut self, time_ns: i64) {
        self.mtime_ns = time_ns;
        self.ctime_ns = time_ns;
    }
}

fn empty_dir(parent: Ino) -> Body {
    Body::Dir { parent, entries: Map::new_sync() }
}

fn check_name(name: &[u8]) -> Result<()> {
    let bad = name.is_empty() || name.len() > MAX_NAME || name == b"." || name == b".." || name.iter().any(|b| *b == b'/' || *b == 0);
    if bad {
        Err(Error::InvalidName)
    } else {
        Ok(())
    }
}

impl State {
    /// Version 0: a root directory and nothing else.
    pub(crate) fn empty() -> Self {
        let mut inodes = Map::new_sync();
        inodes.insert_mut(ROOT_INO, Inode::new(0o755, 0, empty_dir(ROOT_INO)));
        State { inodes, applied: Map::new_sync(), next_ino: ROOT_INO + 1 }
    }

    /// Where `id` committed in this version's history, if it did.
    pub(crate) fn applied(&self, id: OpId) -> Option<Seq> {
        self.applied.get(&id).copied()
    }

    /// The version after this one, with `op` applied as version `seq`.
    /// On error there is no next version and `self` is as it was.
    pub(crate) fn apply(&self, seq: Seq, id: OpId, time_ns: i64, op: &Op) -> Result<(State, OpResult)> {
        let mut next = self.clone();
        let result = next.run(time_ns, op)?;
        next.applied.insert_mut(id, seq);
        Ok((next, result))
    }

    // ---- reads ----

    fn inode(&self, ino: Ino) -> Result<&Inode> {
        self.inodes.get(&ino).ok_or(Error::NoSuchInode(ino))
    }

    pub(crate) fn getattr(&self, ino: Ino) -> Result<Attr> {
        let i = self.inode(ino)?;
        let size = match i.body {
            Body::File { size, .. } => size,
            Body::Dir { .. } => 0,
        };
        Ok(Attr { ino, kind: i.kind(), mode: i.mode, size, nlink: i.nlink, atime_ns: i.atime_ns, mtime_ns: i.mtime_ns, ctime_ns: i.ctime_ns })
    }

    pub(crate) fn lookup(&self, parent: Ino, name: &[u8]) -> Result<Attr> {
        self.getattr(self.child(parent, name)?)
    }

    pub(crate) fn readdir(&self, ino: Ino) -> Result<Vec<DirEntry>> {
        self.inode(ino)?.entries()?.iter().map(|(name, ino)| Ok(DirEntry { name: name.clone(), ino: *ino, kind: self.inode(*ino)?.kind() })).collect()
    }

    pub(crate) fn read(&self, ino: Ino, offset: u64, len: usize) -> Result<Vec<u8>> {
        if len > MAX_IO {
            return Err(Error::TooLarge);
        }
        let Body::File { size, pages } = &self.inode(ino)?.body else {
            return Err(Error::IsADirectory);
        };
        if len == 0 || offset >= *size {
            return Ok(Vec::new());
        }
        let end = offset.saturating_add(len as u64).min(*size);
        let mut out = vec![0u8; (end - offset) as usize];
        for (index, page) in pages.range(offset / PAGE..=(end - 1) / PAGE) {
            let start = index * PAGE;
            let from = start.max(offset);
            let to = (start + page.len() as u64).min(end);
            if from < to {
                out[(from - offset) as usize..(to - offset) as usize].copy_from_slice(&page[(from - start) as usize..(to - start) as usize]);
            }
        }
        Ok(out)
    }

    fn child(&self, parent: Ino, name: &[u8]) -> Result<Ino> {
        let entries = self.inode(parent)?.entries()?;
        check_name(name)?;
        entries.get(name).copied().ok_or(Error::NotFound)
    }

    // ---- mutations; `self` is a private clone, dropped if one fails ----

    fn run(&mut self, time: i64, op: &Op) -> Result<OpResult> {
        match op {
            Op::Create { parent, name, mode } => {
                let body = Body::File { size: 0, pages: Map::new_sync() };
                self.make(time, *parent, name, Inode::new(*mode, time, body))
            }
            Op::Mkdir { parent, name, mode } => self.make(time, *parent, name, Inode::new(*mode, time, empty_dir(*parent))),
            Op::Write { ino, offset, data } => self.write(time, *ino, *offset, data),
            Op::Truncate { ino, size } => self.truncate(time, *ino, *size),
            Op::Unlink { parent, name } => {
                let ino = self.child(*parent, name)?;
                if self.inode(ino)?.kind() == FileKind::Dir {
                    return Err(Error::IsADirectory);
                }
                self.detach(time, *parent, name)?;
                self.retire(time, ino)
            }
            Op::Rmdir { parent, name } => {
                let ino = self.child(*parent, name)?;
                if !self.inode(ino)?.entries()?.is_empty() {
                    return Err(Error::NotEmpty);
                }
                self.detach(time, *parent, name)?;
                self.retire(time, ino)
            }
            Op::Rename { parent, name, new_parent, new_name } => self.rename(time, *parent, name, *new_parent, new_name),
            Op::SetAttr { ino, mode, atime_ns, mtime_ns } => self.update(*ino, |i| {
                if let Some(m) = mode {
                    i.mode = m & 0o7777;
                }
                if let Some(t) = atime_ns {
                    i.atime_ns = *t;
                }
                if let Some(t) = mtime_ns {
                    i.mtime_ns = *t;
                }
                i.ctime_ns = time;
                Ok(OpResult::Done)
            }),
            Op::Noop => Ok(OpResult::Done),
        }
    }

    /// Replace an inode by a changed copy.
    fn update<T>(&mut self, ino: Ino, change: impl FnOnce(&mut Inode) -> Result<T>) -> Result<T> {
        let mut inode = self.inode(ino)?.clone();
        let out = change(&mut inode)?;
        self.inodes.insert_mut(ino, inode);
        Ok(out)
    }

    /// Check that `name` could be added to `parent`, whether or not it exists.
    fn check_target(&self, parent: Ino, name: &[u8]) -> Result<()> {
        let dir = self.inode(parent)?;
        dir.entries()?;
        check_name(name)?;
        if dir.nlink == 0 {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    fn make(&mut self, time: i64, parent: Ino, name: &Bytes, inode: Inode) -> Result<OpResult> {
        self.check_target(parent, name)?;
        if self.inode(parent)?.entries()?.contains_key(name) {
            return Err(Error::Exists);
        }
        let ino = self.next_ino;
        self.next_ino += 1;
        self.inodes.insert_mut(ino, inode);
        self.attach(time, parent, name, ino)?;
        Ok(OpResult::Created(ino))
    }

    /// Add an entry, keeping link counts and the child's parent pointer right.
    fn attach(&mut self, time: i64, parent: Ino, name: &Bytes, ino: Ino) -> Result<()> {
        let is_dir = self.inode(ino)?.kind() == FileKind::Dir;
        self.update(parent, |dir| {
            if let Body::Dir { entries, .. } = &mut dir.body {
                entries.insert_mut(name.clone(), ino);
            }
            dir.nlink += u32::from(is_dir);
            dir.touch(time);
            Ok(())
        })?;
        if is_dir {
            self.update(ino, |i| {
                if let Body::Dir { parent: up, .. } = &mut i.body {
                    *up = parent;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Remove an entry; the inode it named is not touched.
    fn detach(&mut self, time: i64, parent: Ino, name: &[u8]) -> Result<()> {
        let ino = self.child(parent, name)?;
        let is_dir = self.inode(ino)?.kind() == FileKind::Dir;
        self.update(parent, |dir| {
            if let Body::Dir { entries, .. } = &mut dir.body {
                entries.remove_mut(name);
            }
            dir.nlink -= u32::from(is_dir);
            dir.touch(time);
            Ok(())
        })
    }

    /// Mark an inode as having no name left. It stays in the table for good.
    fn retire(&mut self, time: i64, ino: Ino) -> Result<OpResult> {
        self.update(ino, |i| {
            i.nlink = 0;
            i.ctime_ns = time;
            Ok(OpResult::Done)
        })
    }

    fn rename(&mut self, time: i64, parent: Ino, name: &Bytes, new_parent: Ino, new_name: &Bytes) -> Result<OpResult> {
        let ino = self.child(parent, name)?;
        self.check_target(new_parent, new_name)?;
        let moving = self.inode(ino)?.kind();
        if moving == FileKind::Dir && self.is_within(new_parent, ino)? {
            return Err(Error::InvalidArgument("cannot move a directory into itself"));
        }
        let replaced = self.inode(new_parent)?.entries()?.get(new_name).copied();
        if let Some(old) = replaced {
            if old == ino {
                return Ok(OpResult::Done);
            }
            let target = self.inode(old)?;
            match (moving, target.kind()) {
                (FileKind::Dir, FileKind::File) => return Err(Error::NotADirectory),
                (FileKind::File, FileKind::Dir) => return Err(Error::IsADirectory),
                (FileKind::Dir, FileKind::Dir) if !target.entries()?.is_empty() => return Err(Error::NotEmpty),
                _ => {}
            }
            self.detach(time, new_parent, new_name)?;
            self.retire(time, old)?;
        }
        self.detach(time, parent, name)?;
        self.attach(time, new_parent, new_name, ino)?;
        self.update(ino, |i| {
            i.ctime_ns = time;
            Ok(OpResult::Done)
        })
    }

    /// Whether directory `dir` is `ancestor` or below it.
    fn is_within(&self, mut dir: Ino, ancestor: Ino) -> Result<bool> {
        loop {
            if dir == ancestor {
                return Ok(true);
            }
            match self.inode(dir)?.body {
                Body::Dir { parent, .. } if dir != ROOT_INO => dir = parent,
                _ => return Ok(false),
            }
        }
    }

    fn write(&mut self, time: i64, ino: Ino, offset: u64, data: &Bytes) -> Result<OpResult> {
        let written = OpResult::Written(data.len() as u64);
        self.update(ino, |i| {
            let Body::File { size, pages } = &mut i.body else {
                return Err(Error::IsADirectory);
            };
            let end = offset.checked_add(data.len() as u64).filter(|end| *end <= MAX_FILE_SIZE && data.len() <= MAX_IO).ok_or(Error::TooLarge)?;
            if data.is_empty() {
                return Ok(written);
            }
            let mut at = offset;
            while at < end {
                let index = at / PAGE;
                let start = (at % PAGE) as usize;
                let stop = (end - index * PAGE).min(PAGE) as usize;
                let from = (at - offset) as usize;
                let piece = data.slice(from..from + (stop - start));
                let page = match pages.get(&index) {
                    // Something of the old page survives: build a new one.
                    Some(old) if start > 0 || old.len() > stop => merge(old, start, stop, &piece),
                    None if start > 0 => merge(&[], start, stop, &piece),
                    // Otherwise share the buffer that the log record holds.
                    _ => piece,
                };
                pages.insert_mut(index, page);
                at = index * PAGE + stop as u64;
            }
            *size = (*size).max(end);
            i.touch(time);
            Ok(written)
        })
    }

    fn truncate(&mut self, time: i64, ino: Ino, new_size: u64) -> Result<OpResult> {
        self.update(ino, |i| {
            let Body::File { size, pages } = &mut i.body else {
                return Err(Error::IsADirectory);
            };
            if new_size > MAX_FILE_SIZE {
                return Err(Error::TooLarge);
            }
            if new_size == 0 {
                *pages = Map::new_sync();
            } else if new_size < *size {
                let last = (new_size - 1) / PAGE;
                let gone: Vec<u64> = pages.range(last + 1..).map(|(index, _)| *index).collect();
                for index in gone {
                    pages.remove_mut(&index);
                }
                // Cut the last page too, or growing again would show old bytes.
                let keep = (new_size - last * PAGE) as usize;
                let cut = pages.get(&last).filter(|p| p.len() > keep).map(|p| p.slice(..keep));
                if let Some(page) = cut {
                    pages.insert_mut(last, page);
                }
            }
            *size = new_size;
            i.touch(time);
            Ok(OpResult::Done)
        })
    }
}

/// The old page with `piece` over `start..stop`, zero-filled where neither has
/// a byte.
fn merge(old: &[u8], start: usize, stop: usize, piece: &[u8]) -> Bytes {
    let len = old.len().max(stop);
    let mut page = Vec::with_capacity(len);
    page.extend_from_slice(old);
    page.resize(len, 0);
    page[start..stop].copy_from_slice(piece);
    Bytes::from(page)
}
