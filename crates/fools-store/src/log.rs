//! `LogStore`: a `MemStore` plus an append-only log that rebuilds it.
//!
//! File: a 16-byte header, then frames of `magic, length, checksum, payload`.
//! One `commit_batch` or `branch` call writes one frame and syncs it before
//! returning, so at most the last frame of the file was never acknowledged.
//! That gives recovery a rule for damage:
//! - a bad frame with no intact frame after it is a torn tail: cut it off and
//!   report it;
//! - a bad frame followed by an intact one is damage to acknowledged data:
//!   refuse to open and leave the file alone, unless `salvage` is asked for.
//!
//! The checksum also covers the frame's own file offset, so a copy of a log
//! stored as file content inside a frame is not mistaken for an intact frame.

use crate::codec::{self, Entry};
use crate::error::{Error, Result};
use crate::mem::{check_batch, MemStore};
use crate::types::*;
use crate::Store;
use bytes::Bytes;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// Magic, then format version 1.
const FILE_HEADER: [u8; 16] = *b"FOOLSLOG\x01\0\0\0\0\0\0\0";
const FRAME_MAGIC: [u8; 4] = [0xF0, 0x01, 0x5C, 0xA9];
const FRAME_HEADER: usize = 12;
const MAX_FRAME: usize = MAX_BATCH_BYTES;

/// How to open a [`LogStore`].
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Sync before acknowledging. Without it a commit survives the process but
    /// not the machine, and a machine crash can leave a log that `open` refuses.
    pub sync: bool,
    /// Accept damage in the middle of the log by dropping everything from the
    /// first bad frame on, acknowledged records included.
    pub salvage: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { sync: true, salvage: false }
    }
}

/// What opening a log found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Commits replayed.
    pub commits: u64,
    /// Branch creations replayed.
    pub branches: u64,
    /// Bytes of torn or corrupt tail that were cut off; 0 after a clean stop.
    pub truncated_bytes: u64,
}

/// Where frames go. A trait so that tests can fail a write or lose what was
/// not synced.
trait Medium: Send + Sync {
    fn append(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn sync(&mut self) -> io::Result<()>;
}

/// The log file, positioned at its end.
struct LogFile {
    file: File,
    sync: bool,
}

/// Closing the file is not enough: a process being spawned by another thread
/// briefly holds a copy of the descriptor, and with it the lock.
impl Drop for LogFile {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

impl Medium for LogFile {
    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all(bytes)
    }

    fn sync(&mut self) -> io::Result<()> {
        if self.sync {
            self.file.sync_data()
        } else {
            Ok(())
        }
    }
}

/// A store whose acknowledged commits survive a crash.
pub struct LogStore {
    mem: MemStore,
    medium: Box<dyn Medium>,
    /// File offset of the next frame.
    end: u64,
    poisoned: bool,
    recovery: Recovery,
}

impl LogStore {
    /// Open the log at `path`, creating it if missing, with default options.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, Options::default())
    }

    /// Open the log at `path`, creating it if missing.
    ///
    /// Holds a lock on the file until dropped; a second open is
    /// [`Error::Locked`].
    pub fn open_with(path: impl AsRef<Path>, options: Options) -> Result<Self> {
        let path = path.as_ref();
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(Error::Locked),
            Err(TryLockError::Error(e)) => return Err(Error::Io(e)),
        }
        let mut log = LogFile { file, sync: options.sync };
        let file = &mut log.file;
        let len = init_header(file)?;
        let mut mem = MemStore::new();
        let mut recovery = Recovery::default();
        let end = replay(file, len, &mut mem, &mut recovery)?;
        if end < len {
            if !options.salvage && intact_frame_after(file, end)? {
                return Err(Error::Corrupt { offset: end, reason: "damaged record with intact records after it" });
            }
            file.set_len(end)?;
            recovery.truncated_bytes = len - end;
        }
        file.seek(SeekFrom::Start(end))?;
        if options.sync {
            // The last frame may have been written by a process that died
            // before syncing it. It is visible from here on, so make it last.
            file.sync_all()?;
            sync_parent(path)?;
        }
        Ok(LogStore { mem, medium: Box::new(log), end, poisoned: false, recovery })
    }

    /// What opening found, including whether a torn tail was cut off.
    pub fn recovery(&self) -> Recovery {
        self.recovery
    }

    /// Write one frame and make it durable. On failure nobody knows how much
    /// reached the disk, so no further frame may follow it.
    fn persist(&mut self, payload: &[u8]) -> Result<()> {
        let frame = frame(self.end, payload);
        match self.medium.append(&frame).and_then(|()| self.medium.sync()) {
            Ok(()) => {
                self.end += frame.len() as u64;
                Ok(())
            }
            Err(e) => {
                self.poisoned = true;
                Err(Error::Io(e))
            }
        }
    }

    fn check_usable(&self) -> Result<()> {
        if self.poisoned {
            Err(Error::Poisoned)
        } else {
            Ok(())
        }
    }
}

impl Store for LogStore {
    fn commit_batch(&mut self, requests: Vec<Request>) -> Result<Vec<Result<Committed>>> {
        self.check_usable()?;
        check_batch(&requests)?;
        let mut payload = Vec::new();
        let mut added = Vec::new();
        let mut out = Vec::with_capacity(requests.len());
        for r in requests {
            let branch = r.branch;
            let done = self.mem.commit_one(r);
            if matches!(&done, Ok(c) if !c.duplicate) {
                if let Some(record) = self.mem.last_record(branch) {
                    codec::put_commit(&mut payload, branch, record);
                    added.push(branch);
                }
            }
            out.push(done);
        }
        if !added.is_empty() {
            // `&mut self` means nobody read the new versions meanwhile.
            if let Err(e) = self.persist(&payload) {
                for branch in added.into_iter().rev() {
                    self.mem.undo_commit(branch);
                }
                return Err(e);
            }
        }
        Ok(out)
    }

    fn branch(&mut self, parent: BranchId, at: Seq, key: &str) -> Result<BranchId> {
        self.check_usable()?;
        let before = self.mem.branch_count();
        let id = self.mem.branch(parent, at, key)?;
        if self.mem.branch_count() > before {
            let mut payload = Vec::new();
            codec::put_branch(&mut payload, id, Version { branch: parent, seq: at }, key);
            if let Err(e) = self.persist(&payload) {
                self.mem.undo_branch();
                return Err(e);
            }
        }
        Ok(id)
    }

    fn branches(&self) -> Vec<BranchInfo> {
        self.mem.branches()
    }

    fn tip(&self, branch: BranchId) -> Result<Seq> {
        self.mem.tip(branch)
    }

    fn lookup(&self, at: Version, parent: Ino, name: &[u8]) -> Result<Attr> {
        self.mem.lookup(at, parent, name)
    }

    fn getattr(&self, at: Version, ino: Ino) -> Result<Attr> {
        self.mem.getattr(at, ino)
    }

    fn readdir(&self, at: Version, ino: Ino) -> Result<Vec<DirEntry>> {
        self.mem.readdir(at, ino)
    }

    fn read(&self, at: Version, ino: Ino, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.mem.read(at, ino, offset, len)
    }

    fn tail(&self, branch: BranchId, after: Seq, limit: usize) -> Result<Vec<Record>> {
        self.mem.tail(branch, after, limit)
    }
}

fn checksum(offset: u64, payload: &[u8]) -> [u8; 4] {
    let mut h = crc32fast::Hasher::new();
    h.update(&offset.to_le_bytes());
    h.update(&(payload.len() as u32).to_le_bytes());
    h.update(payload);
    h.finalize().to_le_bytes()
}

fn frame(offset: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER + payload.len());
    out.extend_from_slice(&FRAME_MAGIC);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&checksum(offset, payload));
    out.extend_from_slice(payload);
    out
}

/// Payload length and checksum from a frame header, if the frame is plausible
/// and fits in `room` bytes.
fn parse_header(header: &[u8], room: u64) -> Option<(usize, [u8; 4])> {
    if header.get(..4)? != FRAME_MAGIC {
        return None;
    }
    let len = u32::from_le_bytes(header.get(4..8)?.try_into().ok()?) as usize;
    let sum = header.get(8..FRAME_HEADER)?.try_into().ok()?;
    let fits = (1..=MAX_FRAME).contains(&len) && (FRAME_HEADER + len) as u64 <= room;
    fits.then_some((len, sum))
}

/// Check the file header, writing it if the file is new or its creation was cut
/// short. Returns the file length.
fn init_header(file: &mut File) -> Result<u64> {
    let len = file.metadata()?.len();
    let mut head = Vec::new();
    (&*file).take(16).read_to_end(&mut head)?;
    if head == FILE_HEADER {
        return Ok(len);
    }
    let unfinished = len <= 16 && (FILE_HEADER.starts_with(&head) || head.iter().all(|b| *b == 0));
    if !unfinished {
        return Err(Error::NotALog);
    }
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&FILE_HEADER)?;
    Ok(16)
}

/// Rebuild the store from intact frames. Returns where they end.
fn replay(file: &File, len: u64, mem: &mut MemStore, recovery: &mut Recovery) -> Result<u64> {
    let mut reader = BufReader::with_capacity(1 << 20, file);
    let mut at = FILE_HEADER.len() as u64;
    reader.seek(SeekFrom::Start(at))?;
    while at < len {
        let mut header = Vec::with_capacity(FRAME_HEADER);
        reader.by_ref().take(FRAME_HEADER as u64).read_to_end(&mut header)?;
        let Some((size, sum)) = parse_header(&header, len - at) else {
            break;
        };
        let mut payload = vec![0u8; size];
        // A read error is reported, never taken for a torn tail.
        reader.read_exact(&mut payload)?;
        if checksum(at, &payload) != sum {
            break;
        }
        let corrupt = |reason| Error::Corrupt { offset: at, reason };
        let entries = codec::entries(Bytes::from(payload)).ok_or(corrupt("record does not parse"))?;
        for entry in entries {
            if !restore(mem, recovery, entry) {
                return Err(corrupt("record does not replay to the outcome it logged"));
            }
        }
        at += (FRAME_HEADER + size) as u64;
    }
    Ok(at)
}

/// Redo one entry and check that it has the outcome the log says it had.
fn restore(mem: &mut MemStore, recovery: &mut Recovery, entry: Entry) -> bool {
    match entry {
        Entry::Commit { branch, record } => {
            recovery.commits += 1;
            let expect = Committed { seq: record.seq, result: record.result, duplicate: false };
            let request = Request { branch, id: record.id, time_ns: record.time_ns, op: record.op };
            matches!(mem.commit_one(request), Ok(got) if got == expect)
        }
        Entry::Branch { id, origin, key } => {
            recovery.branches += 1;
            id.0 == mem.branch_count() as u64 && matches!(mem.branch(origin.branch, origin.seq, &key), Ok(got) if got == id)
        }
    }
}

/// Whether any intact frame starts after `bad`, which would show that the
/// damage at `bad` is not the unacknowledged end of the log.
fn intact_frame_after(file: &mut File, bad: u64) -> Result<bool> {
    let base = bad + 1;
    file.seek(SeekFrom::Start(base))?;
    let mut rest = Vec::new();
    file.read_to_end(&mut rest)?;
    let found = (0..rest.len()).any(|i| {
        let tail = &rest[i..];
        parse_header(tail, tail.len() as u64).is_some_and(|(size, sum)| checksum(base + i as u64, &tail[FRAME_HEADER..FRAME_HEADER + size]) == sum)
    });
    Ok(found)
}

/// Make a newly created file's name durable.
#[cfg(unix)]
fn sync_parent(path: &Path) -> io::Result<()> {
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_parent(_: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    //! What needs a medium that misbehaves; the rest is in `tests/`.

    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    /// A disk that keeps only synced bytes, and fails on request.
    #[derive(Default)]
    struct Disk {
        cached: Vec<u8>,
        durable: Vec<u8>,
        fail_append: bool,
        fail_sync: bool,
    }

    struct Fake(Arc<Mutex<Disk>>);

    impl Medium for Fake {
        fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
            let mut d = self.0.lock().unwrap();
            if d.fail_append {
                d.cached.extend_from_slice(&bytes[..bytes.len() / 2]);
                return Err(io::Error::other("disk full"));
            }
            d.cached.extend_from_slice(bytes);
            Ok(())
        }
        fn sync(&mut self) -> io::Result<()> {
            let mut d = self.0.lock().unwrap();
            if d.fail_sync {
                return Err(io::Error::other("sync failed"));
            }
            d.durable = d.cached.clone();
            Ok(())
        }
    }

    fn store() -> (LogStore, Arc<Mutex<Disk>>) {
        let disk = Arc::new(Mutex::new(Disk { cached: FILE_HEADER.to_vec(), durable: FILE_HEADER.to_vec(), ..Disk::default() }));
        let log = LogStore { mem: MemStore::new(), medium: Box::new(Fake(disk.clone())), end: 16, poisoned: false, recovery: Recovery::default() };
        (log, disk)
    }

    fn create(counter: u64) -> Request {
        let name = format!("f{counter}").into();
        Request { branch: BranchId::MAIN, id: OpId { session: 1, counter }, time_ns: 5, op: Op::Create { parent: ROOT_INO, name, mode: 0o644 } }
    }

    /// Open a log holding `bytes`, as after a crash that left them.
    fn reopen(bytes: &[u8]) -> LogStore {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("fools-store-unit-{}-{n}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let store = LogStore::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        store
    }

    #[test]
    fn whatever_was_acknowledged_had_been_synced() {
        let (mut log, disk) = store();
        for n in 1..=10 {
            log.commit(create(n)).unwrap();
            if n == 5 {
                log.branch(BranchId::MAIN, 3, "vm").unwrap();
            }
            let back = reopen(&disk.lock().unwrap().durable);
            assert_eq!(back.branches(), log.branches());
            assert_eq!(back.tail(BranchId::MAIN, 0, 99).unwrap(), log.tail(BranchId::MAIN, 0, 99).unwrap());
        }
    }

    #[test]
    fn a_failed_write_or_sync_acknowledges_nothing_and_poisons() {
        for sync_fails in [false, true] {
            let (mut log, disk) = store();
            log.commit(create(1)).unwrap();
            {
                let mut d = disk.lock().unwrap();
                d.fail_sync = sync_fails;
                d.fail_append = !sync_fails;
            }
            let batch = vec![create(2), create(3)];
            assert!(matches!(log.commit_batch(batch.clone()), Err(Error::Io(_))));
            assert_eq!(log.tip(BranchId::MAIN).unwrap(), 1);
            {
                let mut d = disk.lock().unwrap();
                d.fail_sync = false;
                d.fail_append = false;
            }
            assert!(matches!(log.commit(create(4)), Err(Error::Poisoned)));
            assert!(matches!(log.branch(BranchId::MAIN, 1, "vm"), Err(Error::Poisoned)));

            // The outcome was unknown; resending after a reopen settles it.
            let mut back = reopen(&disk.lock().unwrap().cached);
            for (i, done) in back.commit_batch(batch).unwrap().into_iter().enumerate() {
                let done = done.unwrap();
                assert_eq!((done.seq, done.duplicate), (i as u64 + 2, sync_fails));
            }
            assert_eq!(back.tip(BranchId::MAIN).unwrap(), 3);
        }
    }

    #[test]
    fn a_failed_branch_leaves_no_branch() {
        let (mut log, disk) = store();
        disk.lock().unwrap().fail_sync = true;
        assert!(matches!(log.branch(BranchId::MAIN, 0, "vm"), Err(Error::Io(_))));
        assert_eq!(log.branches().len(), 1);
    }

    #[test]
    fn a_log_stored_inside_a_torn_frame_is_still_a_torn_tail() {
        let (mut log, disk) = store();
        for n in 1..=3 {
            log.commit(create(n)).unwrap();
        }
        let inner = disk.lock().unwrap().cached.clone();
        let before = log.end;
        let op = Op::Write { ino: 2, offset: 0, data: inner.into() };
        log.commit(Request { op, ..create(4) }).unwrap();
        let mut bytes = disk.lock().unwrap().cached.clone();
        bytes.pop();
        let back = reopen(&bytes);
        assert_eq!(back.tip(BranchId::MAIN).unwrap(), 3);
        assert_eq!(back.recovery().truncated_bytes, bytes.len() as u64 - before);
    }
}
