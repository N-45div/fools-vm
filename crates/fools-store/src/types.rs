//! Plain data shared by every store: identifiers, operations, log records and
//! the limits on them. No behaviour.

use bytes::Bytes;

/// A position in a branch's log. Version 0 is the empty volume; the first
/// operation commits as version 1.
pub type Seq = u64;

/// An inode number. Never reused within a branch. An inode made before a branch
/// point has the same number on both sides; afterwards each side numbers its
/// own new inodes, so equal numbers there may be different files.
pub type Ino = u64;

/// The root directory, present in every version.
pub const ROOT_INO: Ino = 1;
/// File content is shared between versions in pages of this many bytes.
pub const PAGE_SIZE: usize = 4096;
/// Longest single write or read, in bytes.
pub const MAX_IO: usize = 16 << 20;
/// Largest file size.
pub const MAX_FILE_SIZE: u64 = i64::MAX as u64;
/// Longest entry name, in bytes.
pub const MAX_NAME: usize = 255;
/// Longest branch key, in bytes.
pub const MAX_KEY: usize = 1024;
/// Largest batch, counting each request as its write data plus 1 KiB.
pub const MAX_BATCH_BYTES: usize = 64 << 20;

/// Names a branch within a store. Assigned in creation order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BranchId(pub u64);

impl BranchId {
    /// The branch every volume starts with.
    pub const MAIN: BranchId = BranchId(0);
}

/// What a read is served from: a branch at a version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Version {
    /// The branch.
    pub branch: BranchId,
    /// The position in its log.
    pub seq: Seq,
}

/// Identity of an operation, chosen by the client and kept when it resends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OpId {
    /// The client session.
    pub session: u128,
    /// The operation within the session.
    pub counter: u64,
}

/// One filesystem mutation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Make an empty regular file. Refused if the name exists.
    Create {
        /// Directory to create in.
        parent: Ino,
        /// Entry name.
        name: Bytes,
        /// Permission bits (`0o7777` kept).
        mode: u32,
    },
    /// Make an empty directory. Refused if the name exists.
    Mkdir {
        /// Directory to create in.
        parent: Ino,
        /// Entry name.
        name: Bytes,
        /// Permission bits (`0o7777` kept).
        mode: u32,
    },
    /// Write bytes, extending the file if needed; a gap reads as zeros.
    Write {
        /// File to write.
        ino: Ino,
        /// First byte written.
        offset: u64,
        /// The bytes. The store keeps this buffer, so do not pass a small
        /// slice of a large one.
        data: Bytes,
    },
    /// Set the file size, cutting content or extending with zeros.
    Truncate {
        /// File to resize.
        ino: Ino,
        /// New size.
        size: u64,
    },
    /// Remove a file's name. The inode stays readable by number.
    Unlink {
        /// Directory holding the entry.
        parent: Ino,
        /// Entry name.
        name: Bytes,
    },
    /// Remove an empty directory.
    Rmdir {
        /// Directory holding the entry.
        parent: Ino,
        /// Entry name.
        name: Bytes,
    },
    /// Move an entry, atomically replacing a file or empty directory there.
    Rename {
        /// Directory holding the entry.
        parent: Ino,
        /// Entry name.
        name: Bytes,
        /// Directory to move it to.
        new_parent: Ino,
        /// Name to give it there.
        new_name: Bytes,
    },
    /// Change the given attributes and leave the others.
    SetAttr {
        /// Inode to change.
        ino: Ino,
        /// New permission bits (`0o7777` kept).
        mode: Option<u32>,
        /// New access time.
        atime_ns: Option<i64>,
        /// New modification time.
        mtime_ns: Option<i64>,
    },
    /// Changes no file; occupies a version. A marker in the log.
    Noop,
}

/// An operation to commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// Branch to commit on.
    pub branch: BranchId,
    /// Client-chosen identity.
    pub id: OpId,
    /// Wall-clock time in nanoseconds since the epoch, used for file times.
    /// It is part of the record so that replay gives the same file times.
    pub time_ns: i64,
    /// The mutation.
    pub op: Op,
}

/// What an operation returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpResult {
    /// The inode made by a create or mkdir.
    Created(Ino),
    /// Bytes written; always the whole buffer.
    Written(u64),
    /// Any other operation.
    Done,
}

/// The outcome of a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Committed {
    /// Version at which the operation is in the log.
    pub seq: Seq,
    /// What it returned when it was first executed.
    pub result: OpResult,
    /// True if the id was already in the branch's history, so that this call
    /// changed nothing.
    pub duplicate: bool,
}

/// One committed operation, as it stands in the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Version this record produced.
    pub seq: Seq,
    /// Identity given by the client.
    pub id: OpId,
    /// Time given by the client.
    pub time_ns: i64,
    /// The mutation.
    pub op: Op,
    /// What it returned.
    pub result: OpResult,
}

/// A branch and where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchInfo {
    /// The branch.
    pub id: BranchId,
    /// Parent and the version branched at; `None` for the main branch.
    pub parent: Option<Version>,
    /// Key it was created with; `None` for the main branch.
    pub key: Option<String>,
    /// Newest version.
    pub tip: Seq,
}

/// Regular file or directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    /// Regular file.
    File,
    /// Directory.
    Dir,
}

/// Attributes of an inode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attr {
    /// Inode number.
    pub ino: Ino,
    /// File or directory.
    pub kind: FileKind,
    /// Permission bits.
    pub mode: u32,
    /// Size in bytes; 0 for directories.
    pub size: u64,
    /// Links: 1 for a file, 2 plus subdirectories for a directory, 0 once
    /// removed.
    pub nlink: u32,
    /// Access time. Changed only by `SetAttr`; reads do not touch it.
    pub atime_ns: i64,
    /// Modification time.
    pub mtime_ns: i64,
    /// Status change time.
    pub ctime_ns: i64,
}

/// One entry of a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    /// Entry name.
    pub name: Bytes,
    /// Inode it names.
    pub ino: Ino,
    /// File or directory.
    pub kind: FileKind,
}
