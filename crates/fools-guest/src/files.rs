//! The filesystem as the kernel asks for it, thin over [`Client`]: FUSE's types
//! in, a call, FUSE's types out.
//!
//! The kernel may keep nothing: names and attributes are good for no time and
//! every file is opened for direct I/O, so each access asks the daemon and sees
//! what other machines did.
//!
//! The volume has no owners. Every file shows as the daemon's user's; a `chown`
//! to that user is done by doing nothing and any other is refused.

use crate::client::{Changes, Client, Fault, Time};
use fools_proto::wire::MAX_DATA;
use fools_store::{Attr, DirEntry, FileKind, PAGE_SIZE};
use fuser::{
    Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo, InitFlags, KernelConfig, LockOwner, LockType, Mode,
    OpenFlags, Owner, RenameFlags, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyLock, ReplyOpen, ReplyStatfs,
    ReplyWrite, Request, SecurityContext, SetAttr, TimeOrNow, WriteFlags,
};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long names and attributes are good for in the kernel.
const TTL: Duration = Duration::ZERO;
/// The volume has no size of its own; `statfs` says 1 TiB, all free, in blocks of a page.
const BLOCKS: u64 = 1 << 28;
/// Inode numbers are never used twice, so there is one generation.
const GENERATION: Generation = Generation(0);
/// The handle of every open file: nothing is kept for one.
const FILE: FileHandle = FileHandle(0);

type Listing = Arc<Vec<DirEntry>>;

pub struct Files {
    client: Arc<Client>,
    uid: u32,
    gid: u32,
    /// What each open directory held when it was last read from its start.
    listings: Mutex<HashMap<u64, Listing>>,
    handles: AtomicU64,
}

fn errno(fault: &Fault) -> Errno {
    Errno::from_i32(fault.errno())
}

fn system_time(ns: i64) -> SystemTime {
    let far = Duration::from_nanos(ns.unsigned_abs());
    if ns < 0 {
        UNIX_EPOCH - far
    } else {
        UNIX_EPOCH + far
    }
}

/// `None` for a time more than 292 years from 1970.
fn nanoseconds(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_nanos()).ok(),
        Err(before) => i64::try_from(before.duration().as_nanos()).ok().map(|ns| -ns),
    }
}

fn time(time: Option<TimeOrNow>) -> Result<Option<Time>, Errno> {
    time.map(|time| match time {
        TimeOrNow::Now => Ok(Time::Now),
        TimeOrNow::SpecificTime(at) => nanoseconds(at).map(Time::At).ok_or(Errno::EINVAL),
    })
    .transpose()
}

fn file_type(kind: FileKind) -> FileType {
    match kind {
        FileKind::File => FileType::RegularFile,
        FileKind::Dir => FileType::Directory,
    }
}

impl Files {
    pub fn new(client: Arc<Client>) -> io::Result<Self> {
        let own = std::fs::metadata("/proc/self")?;
        Ok(Self { client, uid: own.uid(), gid: own.gid(), listings: Mutex::default(), handles: AtomicU64::new(1) })
    }

    fn listings(&self) -> MutexGuard<'_, HashMap<u64, Listing>> {
        self.listings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn attr(&self, attr: &Attr) -> FileAttr {
        FileAttr {
            ino: INodeNo(attr.ino),
            size: attr.size,
            blocks: attr.size.div_ceil(512),
            atime: system_time(attr.atime_ns),
            mtime: system_time(attr.mtime_ns),
            ctime: system_time(attr.ctime_ns),
            crtime: UNIX_EPOCH,
            kind: file_type(attr.kind),
            perm: attr.mode as u16,
            nlink: attr.nlink,
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: PAGE_SIZE as u32,
            flags: 0,
        }
    }

    fn entry(&self, found: Result<Attr, Fault>, reply: ReplyEntry) {
        match found {
            Ok(attr) => reply.entry(&TTL, &self.attr(&attr), GENERATION),
            Err(fault) => reply.error(errno(&fault)),
        }
    }

    fn changes(&self, set: &SetAttr) -> Result<Changes, Errno> {
        if set.uid.is_some_and(|uid| uid != self.uid) || set.gid.is_some_and(|gid| gid != self.gid) {
            return Err(Errno::EPERM);
        }
        Ok(Changes { size: set.size, mode: set.mode.map(|mode| mode.bits().into()), atime: time(set.atime)?, mtime: time(set.mtime)? })
    }

    /// The listing of an open directory: taken anew when it is read from the start.
    fn listing(&self, ino: INodeNo, handle: FileHandle, offset: u64) -> Result<Listing, Fault> {
        let kept = self.listings().get(&handle.0).cloned();
        match kept {
            Some(kept) if offset > 0 => Ok(kept),
            _ => {
                let listing = Arc::new(self.client.readdir(ino.0)?);
                self.listings().insert(handle.0, Arc::clone(&listing));
                Ok(listing)
            }
        }
    }
}

fn done<T>(result: Result<T, Fault>, reply: ReplyEmpty) {
    match result {
        Ok(_) => reply.ok(),
        Err(fault) => reply.error(errno(&fault)),
    }
}

impl Filesystem for Files {
    fn init(&mut self, _: &Request, config: &mut KernelConfig) -> io::Result<()> {
        // One write of the kernel is one operation and must fit in one message.
        config.set_max_write(MAX_DATA as u32).map_err(|nearest| io::Error::other(format!("the largest write possible is {nearest}")))?;
        // Asked for so as to be refused: the kernel would otherwise grant locks that no other machine sees.
        let locks = InitFlags::FUSE_POSIX_LOCKS | InitFlags::FUSE_FLOCK_LOCKS;
        config.add_capabilities(locks).map_err(|missing| io::Error::other(format!("the kernel does not offer {missing:?}")))
    }

    fn lookup(&self, _: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        self.entry(self.client.lookup(parent.0, name.as_bytes()), reply);
    }

    fn getattr(&self, _: &Request, ino: INodeNo, _: Option<FileHandle>, reply: ReplyAttr) {
        match self.client.getattr(ino.0) {
            Ok(attr) => reply.attr(&TTL, &self.attr(&attr)),
            Err(fault) => reply.error(errno(&fault)),
        }
    }

    fn setattr(&self, _: &Request, ino: INodeNo, set: SetAttr, _: Option<FileHandle>, _: bool, reply: ReplyAttr) {
        let changed = self.changes(&set).and_then(|changes| self.client.setattr(ino.0, changes).map_err(|fault| errno(&fault)));
        match changed {
            Ok(attr) => reply.attr(&TTL, &self.attr(&attr)),
            Err(error) => reply.error(error),
        }
    }

    fn mknod(
        &self,
        _: &Request,
        parent: INodeNo,
        name: &OsStr,
        kind: FileType,
        mode: Mode,
        _: Mode,
        _: u32,
        _: Owner,
        _: &[SecurityContext<'_>],
        reply: ReplyEntry,
    ) {
        if kind != FileType::RegularFile {
            return reply.error(Errno::EPERM);
        }
        self.entry(self.client.create(parent.0, name.as_bytes(), mode.bits().into()), reply);
    }

    fn mkdir(&self, _: &Request, parent: INodeNo, name: &OsStr, mode: Mode, _: Mode, _: Owner, _: &[SecurityContext<'_>], reply: ReplyEntry) {
        self.entry(self.client.mkdir(parent.0, name.as_bytes(), mode.bits().into()), reply);
    }

    fn unlink(&self, _: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        done(self.client.unlink(parent.0, name.as_bytes()), reply);
    }

    fn rmdir(&self, _: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        done(self.client.rmdir(parent.0, name.as_bytes()), reply);
    }

    fn rename(
        &self,
        _: &Request,
        parent: INodeNo,
        name: &OsStr,
        new_parent: INodeNo,
        new_name: &OsStr,
        flags: RenameFlags,
        _: Option<Owner>,
        reply: ReplyEmpty,
    ) {
        if !flags.is_empty() {
            return reply.error(Errno::EINVAL);
        }
        done(self.client.rename(parent.0, name.as_bytes(), new_parent.0, new_name.as_bytes()), reply);
    }

    /// The kernel has just looked the file up and checked its mode; there is nothing to add.
    fn open(&self, _: &Request, _: INodeNo, _: OpenFlags, _: bool, reply: ReplyOpen) {
        reply.opened(FILE, FopenFlags::FOPEN_DIRECT_IO);
    }

    fn create(
        &self,
        _: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: Mode,
        _: Mode,
        flags: OpenFlags,
        _: bool,
        _: Owner,
        _: &[SecurityContext<'_>],
        reply: ReplyCreate,
    ) {
        match self.client.create(parent.0, name.as_bytes(), mode.bits().into()) {
            Ok(attr) => reply.created(&TTL, &self.attr(&attr), GENERATION, FILE, FopenFlags::FOPEN_DIRECT_IO),
            // Another machine made it since the kernel looked. The caller did not ask to be the
            // first, and at ESTALE the kernel looks again and opens the file as it opens any.
            Err(fault) if fault.errno() == libc::EEXIST && flags.0 & libc::O_EXCL == 0 => reply.error(Errno::ESTALE),
            Err(fault) => reply.error(errno(&fault)),
        }
    }

    fn read(&self, _: &Request, ino: INodeNo, _: FileHandle, offset: u64, size: u32, _: OpenFlags, _: Option<LockOwner>, reply: ReplyData) {
        match self.client.read(ino.0, offset, size as usize) {
            Ok(data) => reply.data(&data),
            Err(fault) => reply.error(errno(&fault)),
        }
    }

    fn write(
        &self,
        _: &Request,
        ino: INodeNo,
        _: FileHandle,
        offset: u64,
        data: &[u8],
        _: WriteFlags,
        flags: OpenFlags,
        _: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        // The kernel put an append where it believes the file ends, which may be long out of date.
        let written = match flags.0 & libc::O_APPEND {
            0 => self.client.write(ino.0, offset, data),
            _ => self.client.append(ino.0, data),
        };
        match written {
            Ok(_) => reply.written(data.len() as u32),
            Err(fault) => reply.error(errno(&fault)),
        }
    }

    /// Nothing to do: a write was durable on the host before it was answered.
    fn flush(&self, _: &Request, _: INodeNo, _: FileHandle, _: LockOwner, reply: ReplyEmpty) {
        reply.ok();
    }

    fn fsync(&self, _: &Request, _: INodeNo, _: FileHandle, _: bool, reply: ReplyEmpty) {
        reply.ok();
    }

    fn fsyncdir(&self, _: &Request, _: INodeNo, _: FileHandle, _: bool, reply: ReplyEmpty) {
        reply.ok();
    }

    fn opendir(&self, _: &Request, _: INodeNo, _: OpenFlags, reply: ReplyOpen) {
        reply.opened(FileHandle(self.handles.fetch_add(1, Ordering::Relaxed)), FopenFlags::empty());
    }

    fn readdir(&self, _: &Request, ino: INodeNo, handle: FileHandle, offset: u64, mut reply: ReplyDirectory) {
        let listing = match self.listing(ino, handle, offset) {
            Ok(listing) => listing,
            Err(fault) => return reply.error(errno(&fault)),
        };
        // The volume does not tell a directory's parent, and nobody asks for its number here.
        let own = [".", ".."].map(|name| (ino, FileType::Directory, OsStr::new(name)));
        let entries = listing.iter().map(|entry| (INodeNo(entry.ino), file_type(entry.kind), OsStr::from_bytes(&entry.name)));
        for (next, (ino, kind, name)) in (1..).zip(own.into_iter().chain(entries)).skip(offset as usize) {
            if reply.add(ino, next, kind, name) {
                break;
            }
        }
        reply.ok();
    }

    fn releasedir(&self, _: &Request, _: INodeNo, handle: FileHandle, _: OpenFlags, reply: ReplyEmpty) {
        self.listings().remove(&handle.0);
        reply.ok();
    }

    fn statfs(&self, _: &Request, _: INodeNo, reply: ReplyStatfs) {
        let page = PAGE_SIZE as u32;
        reply.statfs(BLOCKS, BLOCKS, BLOCKS, BLOCKS, BLOCKS, page, fools_store::MAX_NAME as u32, page);
    }

    fn getlk(&self, _: &Request, _: INodeNo, _: FileHandle, _: LockOwner, _: u64, _: u64, _: LockType, reply: ReplyLock) {
        reply.error(Errno::ENOLCK);
    }

    /// `flock` comes here too.
    fn setlk(&self, _: &Request, _: INodeNo, _: FileHandle, _: LockOwner, _: u64, _: u64, _: LockType, _: u32, _: bool, reply: ReplyEmpty) {
        reply.error(Errno::ENOLCK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_go_both_ways_also_before_1970() {
        for ns in [0, 1, -1, 1_700_000_000_123_456_789, i64::MAX, -i64::MAX] {
            assert_eq!(nanoseconds(system_time(ns)), Some(ns));
        }
        assert_eq!(nanoseconds(UNIX_EPOCH + Duration::from_secs(1 << 40)), None);
        let _ = system_time(i64::MIN);
    }
}
