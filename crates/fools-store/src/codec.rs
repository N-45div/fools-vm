//! Bytes of log entries. Little-endian, hand-written, no schema evolution: the
//! file header carries the format version.
//!
//! A frame's payload is one or more entries back to back. Decoding never
//! panics; anything unexpected is `None`, which the caller reports as
//! corruption, since the frame's checksum had already matched.

use crate::types::*;
use bytes::Bytes;

/// One thing the log remembers.
pub(crate) enum Entry {
    Commit { branch: BranchId, record: Record },
    Branch { id: BranchId, origin: Version, key: String },
}

const COMMIT: u8 = 1;
const BRANCH: u8 = 2;

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    // Lengths are bounded by MAX_IO, MAX_NAME and MAX_KEY before this point.
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_opt<const N: usize>(out: &mut Vec<u8>, v: Option<[u8; N]>) {
    out.push(u8::from(v.is_some()));
    if let Some(b) = v {
        out.extend_from_slice(&b);
    }
}

pub(crate) fn put_branch(out: &mut Vec<u8>, id: BranchId, origin: Version, key: &str) {
    out.push(BRANCH);
    put_u64(out, id.0);
    put_u64(out, origin.branch.0);
    put_u64(out, origin.seq);
    put_bytes(out, key.as_bytes());
}

pub(crate) fn put_commit(out: &mut Vec<u8>, branch: BranchId, r: &Record) {
    out.push(COMMIT);
    put_u64(out, branch.0);
    put_u64(out, r.seq);
    out.extend_from_slice(&r.id.session.to_le_bytes());
    put_u64(out, r.id.counter);
    out.extend_from_slice(&r.time_ns.to_le_bytes());
    let (tag, value) = match r.result {
        OpResult::Done => (0, 0),
        OpResult::Created(ino) => (1, ino),
        OpResult::Written(n) => (2, n),
    };
    out.push(tag);
    put_u64(out, value);
    match &r.op {
        Op::Noop => out.push(0),
        Op::Create { parent, name, mode } => put_make(out, 1, *parent, name, *mode),
        Op::Mkdir { parent, name, mode } => put_make(out, 2, *parent, name, *mode),
        Op::Write { ino, offset, data } => {
            out.push(3);
            put_u64(out, *ino);
            put_u64(out, *offset);
            put_bytes(out, data);
        }
        Op::Truncate { ino, size } => {
            out.push(4);
            put_u64(out, *ino);
            put_u64(out, *size);
        }
        Op::Unlink { parent, name } => {
            out.push(5);
            put_u64(out, *parent);
            put_bytes(out, name);
        }
        Op::Rmdir { parent, name } => {
            out.push(6);
            put_u64(out, *parent);
            put_bytes(out, name);
        }
        Op::Rename { parent, name, new_parent, new_name } => {
            out.push(7);
            put_u64(out, *parent);
            put_bytes(out, name);
            put_u64(out, *new_parent);
            put_bytes(out, new_name);
        }
        Op::SetAttr { ino, mode, atime_ns, mtime_ns } => {
            out.push(8);
            put_u64(out, *ino);
            put_opt(out, mode.map(u32::to_le_bytes));
            put_opt(out, atime_ns.map(i64::to_le_bytes));
            put_opt(out, mtime_ns.map(i64::to_le_bytes));
        }
    }
}

fn put_make(out: &mut Vec<u8>, tag: u8, parent: Ino, name: &[u8], mode: u32) {
    out.push(tag);
    put_u64(out, parent);
    put_bytes(out, name);
    out.extend_from_slice(&mode.to_le_bytes());
}

/// Every entry of a payload, or `None` if any of it does not parse. Write data
/// and names are slices of `payload`, not copies.
pub(crate) fn entries(payload: Bytes) -> Option<Vec<Entry>> {
    let mut r = Reader(payload);
    let mut out = Vec::new();
    while !r.0.is_empty() {
        out.push(r.entry()?);
    }
    Some(out)
}

struct Reader(Bytes);

impl Reader {
    fn take(&mut self, n: usize) -> Option<Bytes> {
        (n <= self.0.len()).then(|| self.0.split_to(n))
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.as_ref().try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        self.array::<1>().map(|b| b[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }

    fn i64(&mut self) -> Option<i64> {
        self.array().map(i64::from_le_bytes)
    }

    fn bytes(&mut self) -> Option<Bytes> {
        let n = self.u32()?;
        self.take(usize::try_from(n).ok()?)
    }

    /// Outer `None`: malformed. Inner `None`: absent.
    fn opt<T>(&mut self, get: impl FnOnce(&mut Self) -> Option<T>) -> Option<Option<T>> {
        match self.u8()? {
            0 => Some(None),
            1 => get(self).map(Some),
            _ => None,
        }
    }

    fn entry(&mut self) -> Option<Entry> {
        match self.u8()? {
            COMMIT => {
                let branch = BranchId(self.u64()?);
                let seq = self.u64()?;
                let id = OpId { session: self.array().map(u128::from_le_bytes)?, counter: self.u64()? };
                let time_ns = self.i64()?;
                let result = match (self.u8()?, self.u64()?) {
                    (0, _) => OpResult::Done,
                    (1, ino) => OpResult::Created(ino),
                    (2, n) => OpResult::Written(n),
                    _ => return None,
                };
                let op = self.op()?;
                Some(Entry::Commit { branch, record: Record { seq, id, time_ns, op, result } })
            }
            BRANCH => Some(Entry::Branch {
                id: BranchId(self.u64()?),
                origin: Version { branch: BranchId(self.u64()?), seq: self.u64()? },
                key: String::from_utf8(self.bytes()?.to_vec()).ok()?,
            }),
            _ => None,
        }
    }

    fn op(&mut self) -> Option<Op> {
        Some(match self.u8()? {
            0 => Op::Noop,
            1 => Op::Create { parent: self.u64()?, name: self.bytes()?, mode: self.u32()? },
            2 => Op::Mkdir { parent: self.u64()?, name: self.bytes()?, mode: self.u32()? },
            3 => Op::Write { ino: self.u64()?, offset: self.u64()?, data: self.bytes()? },
            4 => Op::Truncate { ino: self.u64()?, size: self.u64()? },
            5 => Op::Unlink { parent: self.u64()?, name: self.bytes()? },
            6 => Op::Rmdir { parent: self.u64()?, name: self.bytes()? },
            7 => Op::Rename { parent: self.u64()?, name: self.bytes()?, new_parent: self.u64()?, new_name: self.bytes()? },
            8 => Op::SetAttr { ino: self.u64()?, mode: self.opt(Self::u32)?, atime_ns: self.opt(Self::i64)?, mtime_ns: self.opt(Self::i64)? },
            _ => return None,
        })
    }
}
