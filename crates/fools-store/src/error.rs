//! The one error type. Bad input from a caller is always one of these, never a
//! panic, and never an answer from some other version.

use crate::types::{BranchId, Ino, Seq};
use std::fmt;

/// Shorthand for results of this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Why a call was refused or failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The branch does not exist.
    NoSuchBranch(BranchId),
    /// The version is newer than the branch's tip.
    BeyondTip {
        /// Branch asked about.
        branch: BranchId,
        /// Version asked for.
        requested: Seq,
        /// Newest version there is.
        tip: Seq,
    },
    /// The branch key is taken by a branch with another origin.
    KeyConflict {
        /// The branch that holds the key.
        existing: BranchId,
    },
    /// The inode does not exist at this version.
    NoSuchInode(Ino),
    /// No entry of that name, or the directory itself was removed (`ENOENT`).
    NotFound,
    /// The name is taken (`EEXIST`).
    Exists,
    /// A directory was needed (`ENOTDIR`).
    NotADirectory,
    /// A regular file was needed (`EISDIR`).
    IsADirectory,
    /// The directory has entries (`ENOTEMPTY`).
    NotEmpty,
    /// Empty, too long, `.`, `..`, or containing `/` or NUL.
    InvalidName,
    /// The arguments make no sense together (`EINVAL`).
    InvalidArgument(&'static str),
    /// Over one of the `MAX_*` limits (`EFBIG`).
    TooLarge,
    /// The log file is open in another store.
    Locked,
    /// The file is not a log of this format; it was left alone.
    NotALog,
    /// The log is damaged somewhere other than its tail; it was left alone.
    Corrupt {
        /// Where in the file.
        offset: u64,
        /// What is wrong.
        reason: &'static str,
    },
    /// An earlier write or sync failed. Reads still work; reopen to commit.
    Poisoned,
    /// The operating system refused.
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoSuchBranch(b) => write!(f, "no such branch: {}", b.0),
            Error::BeyondTip { branch, requested, tip } => {
                write!(f, "version {requested} is beyond the tip {tip} of branch {}", branch.0)
            }
            Error::KeyConflict { existing } => {
                write!(f, "key belongs to branch {}, which has another origin", existing.0)
            }
            Error::NoSuchInode(i) => write!(f, "no such inode: {i}"),
            Error::NotFound => f.write_str("no such entry"),
            Error::Exists => f.write_str("entry exists"),
            Error::NotADirectory => f.write_str("not a directory"),
            Error::IsADirectory => f.write_str("is a directory"),
            Error::NotEmpty => f.write_str("directory not empty"),
            Error::InvalidName => f.write_str("invalid name"),
            Error::InvalidArgument(why) => write!(f, "invalid argument: {why}"),
            Error::TooLarge => f.write_str("over a size limit"),
            Error::Locked => f.write_str("log is open elsewhere"),
            Error::NotALog => f.write_str("not a fools-store log"),
            Error::Corrupt { offset, reason } => {
                write!(f, "log corrupt at byte {offset}: {reason}")
            }
            Error::Poisoned => f.write_str("store refuses commits after a failed write; reopen it"),
            Error::Io(e) => write!(f, "i/o: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
