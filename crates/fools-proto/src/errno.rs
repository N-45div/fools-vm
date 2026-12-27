//! The one table from what the store refuses to what a program in a machine sees.

use fools_store::Error;

pub fn errno(error: &Error) -> i32 {
    match error {
        Error::NotFound => libc::ENOENT,
        Error::Exists => libc::EEXIST,
        Error::NotADirectory => libc::ENOTDIR,
        Error::IsADirectory => libc::EISDIR,
        Error::NotEmpty => libc::ENOTEMPTY,
        Error::InvalidName | Error::InvalidArgument(_) => libc::EINVAL,
        Error::TooLarge => libc::EFBIG,
        // The kernel holds a number this branch never had.
        Error::NoSuchInode(_) => libc::ESTALE,
        // None of these is about what was asked for: the store or the service failed.
        Error::NoSuchBranch(_)
        | Error::BeyondTip { .. }
        | Error::KeyConflict { .. }
        | Error::Locked
        | Error::NotALog
        | Error::Corrupt { .. }
        | Error::Poisoned
        | Error::Io(_) => libc::EIO,
        // `Error` may grow; until it has a line here a new one is a failure.
        _ => libc::EIO,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fools_store::BranchId;

    #[test]
    fn every_error_has_its_errno() {
        let table = [
            (Error::NotFound, libc::ENOENT),
            (Error::Exists, libc::EEXIST),
            (Error::NotADirectory, libc::ENOTDIR),
            (Error::IsADirectory, libc::EISDIR),
            (Error::NotEmpty, libc::ENOTEMPTY),
            (Error::InvalidName, libc::EINVAL),
            (Error::InvalidArgument("x"), libc::EINVAL),
            (Error::TooLarge, libc::EFBIG),
            (Error::NoSuchInode(9), libc::ESTALE),
            (Error::NoSuchBranch(BranchId(9)), libc::EIO),
            (Error::BeyondTip { branch: BranchId(0), requested: 2, tip: 1 }, libc::EIO),
            (Error::KeyConflict { existing: BranchId(1) }, libc::EIO),
            (Error::Locked, libc::EIO),
            (Error::NotALog, libc::EIO),
            (Error::Corrupt { offset: 0, reason: "x" }, libc::EIO),
            (Error::Poisoned, libc::EIO),
            // Not the host's own errno: its full disk is no fault of the caller's file.
            (Error::Io(std::io::Error::from_raw_os_error(libc::ENOSPC)), libc::EIO),
        ];
        for (error, expected) in table {
            assert_eq!(errno(&error), expected, "{error}");
        }
    }
}
