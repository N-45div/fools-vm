//! `fools-store`: a versioned, branchable, crash-safe file store.
//!
//! One store holds one **volume**. A volume has **branches**; each branch is a
//! totally ordered log of filesystem operations, and a version number ([`Seq`])
//! is a position in that log. Forking a machine whose memory had seen version
//! `V` means calling [`Store::branch`] at `V`: the child shares the log up to
//! and including `V` and continues with `V + 1` on its own.
//!
//! Two stores implement the one [`Store`] trait:
//! - [`MemStore`]: everything in memory; also the reference model.
//! - [`LogStore`]: the same state plus an append-only log on disk, synced
//!   before a commit is acknowledged and replayed at open.
//!
//! Every operation carries an [`OpId`] chosen by the client. Sending the same id
//! again on a branch whose history contains it returns the first outcome and
//! changes nothing. A child never inherits ids its parent committed after the
//! branch point, so a forked client that resends an operation gets it executed.
//!
//! Nothing is ever collected: every version, unlinked inode and log record
//! stays readable, and stays in memory. `DESIGN.md` lists the guarantees and
//! what is not guaranteed.
//!
//! ```
//! use fools_store::{BranchId, MemStore, Op, OpId, OpResult, Request, Store, Version, ROOT_INO};
//!
//! # fn main() -> fools_store::Result<()> {
//! let mut store = MemStore::new();
//! let send = |branch, counter, op| Request { branch, id: OpId { session: 7, counter }, time_ns: 0, op };
//!
//! let made = store.commit(send(BranchId::MAIN, 1, Op::Create {
//!     parent: ROOT_INO, name: "notes".into(), mode: 0o644,
//! }))?;
//! let OpResult::Created(ino) = made.result else { unreachable!() };
//!
//! // Fork here, then write on the parent only.
//! let fork = store.branch(BranchId::MAIN, made.seq, "machine-2")?;
//! let write = Op::Write { ino, offset: 0, data: "hello".into() };
//! let done = store.commit(send(BranchId::MAIN, 2, write.clone()))?;
//! assert_eq!(store.read(Version { branch: BranchId::MAIN, seq: done.seq }, ino, 0, 5)?, b"hello");
//! assert_eq!(store.read(Version { branch: fork, seq: made.seq }, ino, 0, 5)?, b"");
//!
//! // The forked client resends operation 2: on its branch it is new.
//! assert!(!store.commit(send(fork, 2, write))?.duplicate);
//! # Ok(())
//! # }
//! ```
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod codec;
mod error;
mod log;
mod mem;
mod state;
mod types;

pub use bytes::Bytes;
pub use error::{Error, Result};
pub use log::{LogStore, Options, Recovery};
pub use mem::MemStore;
pub use types::{
    Attr, BranchId, BranchInfo, Committed, DirEntry, FileKind, Ino, Op, OpId, OpResult, Record, Request, Seq, Version, MAX_BATCH_BYTES,
    MAX_FILE_SIZE, MAX_IO, MAX_KEY, MAX_NAME, PAGE_SIZE, ROOT_INO,
};

/// A versioned, branchable file store holding one volume.
///
/// Reads name an explicit [`Version`] and are answered from exactly that
/// version or refused. Writers take `&mut self`: a server shares a store behind
/// a lock and gets concurrency of commits through [`Store::commit_batch`].
pub trait Store: Send + Sync {
    /// Commit several independent operations with one durability barrier.
    ///
    /// The effect is that of committing them one by one in order; an inner
    /// error is a rejection of that operation alone, which leaves no trace in
    /// the log. An outer error means nothing in the batch was acknowledged; if
    /// it is [`Error::Io`], operations may still turn out to be in the log
    /// after a reopen, and resending them with the same ids is safe.
    fn commit_batch(&mut self, requests: Vec<Request>) -> Result<Vec<Result<Committed>>>;

    /// Create the branch named by `key` from `parent` at version `at`.
    ///
    /// Idempotent on `key`: the same call again returns the same branch, and
    /// the same key with another `(parent, at)` is [`Error::KeyConflict`].
    fn branch(&mut self, parent: BranchId, at: Seq, key: &str) -> Result<BranchId>;

    /// Every branch, in creation order. The first is [`BranchId::MAIN`].
    fn branches(&self) -> Vec<BranchInfo>;

    /// The newest version of a branch.
    fn tip(&self, branch: BranchId) -> Result<Seq>;

    /// Attributes of the entry `name` in directory `parent`.
    fn lookup(&self, at: Version, parent: Ino, name: &[u8]) -> Result<Attr>;

    /// Attributes of an inode, linked or not.
    fn getattr(&self, at: Version, ino: Ino) -> Result<Attr>;

    /// All entries of a directory in byte order of name, without `.` and `..`.
    fn readdir(&self, at: Version, ino: Ino) -> Result<Vec<DirEntry>>;

    /// Up to `len` bytes from `offset`; shorter only at end of file.
    /// `len` above [`MAX_IO`] is refused rather than cut short.
    fn read(&self, at: Version, ino: Ino, offset: u64, len: usize) -> Result<Vec<u8>>;

    /// At most `limit` records with version greater than `after`, in order,
    /// including those inherited from ancestors.
    fn tail(&self, branch: BranchId, after: Seq, limit: usize) -> Result<Vec<Record>>;

    /// Commit one operation. See [`Store::commit_batch`].
    fn commit(&mut self, request: Request) -> Result<Committed> {
        let mut out = self.commit_batch(vec![request])?;
        out.pop().unwrap_or(Err(Error::InvalidArgument("store returned no outcome for the operation")))
    }
}
