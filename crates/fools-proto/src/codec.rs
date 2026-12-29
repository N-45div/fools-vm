//! Messages to bytes and back. A frame is the payload's length (`u32`) and the
//! payload; numbers are little-endian, names and texts have a `u16` length, data
//! a `u32` one, and each choice is one byte.
//!
//! What arrives is not trusted: every length is checked against its limit and
//! against the bytes that are there before anything is taken, a payload must be
//! used up to its last byte, and whatever is wrong is a [`WireError`].

use crate::wire::{Answer, Ask, Attached, Cut, Fill, Question, Refusal, Reply, Was, Who, MAX_DATA, MAX_FLEET, MAX_FRAME, MAX_TEXT, VERSION};
use fools_store::{Attr, BranchId, Bytes, DirEntry, FileKind, Op, OpResult, Version, MAX_NAME};
use std::fmt;

/// First in every hello, so that a stranger on the port is told apart.
const MAGIC: [u8; 8] = *b"FOOLSVOL";

/// The bytes a frame has before its payload.
pub const PREFIX: usize = 4;

/// What an entry of a directory takes in a message besides its name.
pub const ENTRY: usize = 2 + 8 + 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// It ends too soon.
    Short,
    /// Bytes are left after its end.
    Trailing,
    /// Something in it is over its limit.
    TooLong,
    /// A choice, a flag or a text that does not exist.
    Unknown,
    /// A hello without this protocol's magic.
    Stranger,
    /// A hello of another version of the protocol.
    Version(u16),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Short => f.write_str("the message ends too soon"),
            Self::Trailing => f.write_str("the message goes on after its end"),
            Self::TooLong => f.write_str("the message is over a size limit"),
            Self::Unknown => f.write_str("the message has a value that does not exist"),
            Self::Stranger => f.write_str("the caller does not speak Foolscap"),
            Self::Version(theirs) => write!(f, "the caller speaks version {theirs}, this is version {VERSION}"),
        }
    }
}

impl std::error::Error for WireError {}

impl From<WireError> for std::io::Error {
    fn from(error: WireError) -> Self {
        Self::new(std::io::ErrorKind::InvalidData, error)
    }
}

type Result<T> = std::result::Result<T, WireError>;

/// The payload's length, if it may be that long.
pub fn length(prefix: [u8; PREFIX]) -> Result<usize> {
    let length = u32::from_le_bytes(prefix) as usize;
    if length > MAX_FRAME {
        return Err(WireError::TooLong);
    }
    Ok(length)
}

impl Ask {
    /// The whole frame.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Writer::new();
        out.u64(self.n);
        out.u64(self.mark);
        match &self.body {
            Question::Knock => {
                out.u8(0);
                out.0.extend_from_slice(&MAGIC);
                out.0.extend_from_slice(&VERSION.to_le_bytes());
            }
            Question::Hello { word, session, seen, was, held } => {
                out.u8(6);
                out.u128(*word);
                out.option(*session, |out, session| {
                    out.u128(session);
                    Ok(())
                })?;
                out.u64(*seen);
                out.option(was.as_ref(), |out, was| {
                    out.u128(was.volume);
                    out.text(&was.machine)?;
                    out.u64(was.branch.0);
                    out.u64(was.mark);
                    Ok(())
                })?;
                out.cut(*held)?;
            }
            Question::Hold { word, machines, for_ms } => {
                out.u8(7);
                out.u128(*word);
                out.u32(*for_ms);
                out.texts(machines)?;
            }
            Question::Release => out.u8(8),
            Question::Lookup { parent, name } => {
                out.u8(1);
                out.u64(*parent);
                out.name(name)?;
            }
            Question::Getattr { ino } => {
                out.u8(2);
                out.u64(*ino);
            }
            Question::Readdir { ino, after } => {
                out.u8(3);
                out.u64(*ino);
                out.option(after.as_ref(), |out, (seq, name)| {
                    out.u64(*seq);
                    out.name(name)
                })?;
            }
            Question::Read { ino, offset, size } => {
                out.u8(4);
                out.u64(*ino);
                out.u64(*offset);
                out.u32(*size);
            }
            Question::Commit { counter, op, fill } => {
                out.u8(5);
                out.u64(*counter);
                out.bool(fill.atime);
                out.bool(fill.mtime);
                out.bool(fill.end);
                out.op(op)?;
            }
        }
        out.frame()
    }

    /// From a payload. Names and data stay in its buffer.
    pub fn decode(payload: Bytes) -> Result<Self> {
        let mut from = Reader(payload);
        let (n, mark) = (from.u64()?, from.u64()?);
        let body = match from.u8()? {
            0 => {
                if from.take(MAGIC.len())? != MAGIC[..] {
                    return Err(WireError::Stranger);
                }
                let version = u16::from_le_bytes(from.array()?);
                if version != VERSION {
                    return Err(WireError::Version(version));
                }
                Question::Knock
            }
            6 => {
                let word = from.u128()?;
                Question::Hello {
                    word,
                    session: from.option(Reader::u128)?,
                    seen: from.u64()?,
                    was: from
                        .option(|from| Ok(Was { volume: from.u128()?, machine: from.text()?, branch: BranchId(from.u64()?), mark: from.u64()? }))?,
                    held: from.cut()?,
                }
            }
            7 => Question::Hold { word: from.u128()?, for_ms: from.u32()?, machines: from.texts()? },
            8 => Question::Release,
            1 => Question::Lookup { parent: from.u64()?, name: from.name()? },
            2 => Question::Getattr { ino: from.u64()? },
            3 => Question::Readdir { ino: from.u64()?, after: from.option(|from| Ok((from.u64()?, from.name()?)))? },
            4 => Question::Read { ino: from.u64()?, offset: from.u64()?, size: from.u32()? },
            5 => {
                let counter = from.u64()?;
                let fill = Fill { atime: from.bool()?, mtime: from.bool()?, end: from.bool()? };
                Question::Commit { counter, fill, op: from.op()? }
            }
            _ => return Err(WireError::Unknown),
        };
        from.end()?;
        Ok(Self { n, mark, body })
    }
}

impl Answer {
    /// The whole frame.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Writer::new();
        out.u64(self.n);
        out.u64(self.seq);
        match &self.body {
            Ok(Reply::Hello(Attached { who, volume, session, branch, origin, held })) => {
                out.u8(0);
                out.who(who)?;
                out.u128(*volume);
                out.u128(*session);
                out.u64(branch.0);
                out.option(origin.as_ref(), |out, origin| {
                    out.u64(origin.branch.0);
                    out.u64(origin.seq);
                    Ok(())
                })?;
                out.cut(*held)?;
            }
            Ok(Reply::Attr(attr)) => {
                out.u8(1);
                out.attr(attr);
            }
            Ok(Reply::Entries { entries, more }) => {
                out.u8(2);
                out.bool(*more);
                out.u32(u32::try_from(entries.len()).map_err(|_| WireError::TooLong)?);
                for DirEntry { name, ino, kind } in entries {
                    out.name(name)?;
                    out.u64(*ino);
                    out.kind(*kind);
                }
            }
            Ok(Reply::Data(data)) => {
                out.u8(3);
                out.data(data)?;
            }
            Ok(Reply::Committed { result, duplicate, attr }) => {
                out.u8(4);
                match result {
                    OpResult::Created(ino) => {
                        out.u8(0);
                        out.u64(*ino);
                    }
                    OpResult::Written(count) => {
                        out.u8(1);
                        out.u64(*count);
                    }
                    OpResult::Done => out.u8(2),
                }
                out.bool(*duplicate);
                out.option(attr.as_ref(), |out, attr| {
                    out.attr(attr);
                    Ok(())
                })?;
            }
            Err(Refusal::Volume { errno, why }) => {
                out.u8(5);
                out.0.extend_from_slice(&errno.to_le_bytes());
                out.text(why)?;
            }
            Err(Refusal::Fenced) => out.u8(6),
            Err(Refusal::MarkChanged) => out.u8(7),
            Err(Refusal::Stranded(why)) => {
                out.u8(8);
                out.text(why)?;
            }
            Err(Refusal::Unplaced(why)) => {
                out.u8(9);
                out.text(why)?;
            }
            Err(Refusal::Protocol(why)) => {
                out.u8(10);
                out.text(why)?;
            }
            Err(Refusal::Collision) => out.u8(11),
            Ok(Reply::Word(word)) => {
                out.u8(12);
                out.u128(*word);
            }
            Ok(Reply::Held { token, branch }) => {
                out.u8(13);
                out.u128(*token);
                out.u64(branch.0);
            }
            Ok(Reply::Released { intact, told }) => {
                out.u8(14);
                out.bool(*intact);
                out.texts(told)?;
            }
            Err(Refusal::Held) => out.u8(15),
        }
        out.frame()
    }

    /// From a payload. Names and data stay in its buffer.
    pub fn decode(payload: Bytes) -> Result<Self> {
        let mut from = Reader(payload);
        let (n, seq) = (from.u64()?, from.u64()?);
        let body = match from.u8()? {
            0 => Ok(Reply::Hello(Attached {
                who: from.who()?,
                volume: from.u128()?,
                session: from.u128()?,
                branch: BranchId(from.u64()?),
                origin: from.option(|from| Ok(Version { branch: BranchId(from.u64()?), seq: from.u64()? }))?,
                held: from.cut()?,
            })),
            1 => Ok(Reply::Attr(from.attr()?)),
            2 => {
                let more = from.bool()?;
                let count = from.u32()?;
                // Grown as entries are found, not by what the count claims.
                let mut entries = Vec::new();
                for _ in 0..count {
                    entries.push(DirEntry { name: from.name()?, ino: from.u64()?, kind: from.kind()? });
                }
                Ok(Reply::Entries { entries, more })
            }
            3 => Ok(Reply::Data(from.data()?)),
            4 => {
                let result = match from.u8()? {
                    0 => OpResult::Created(from.u64()?),
                    1 => OpResult::Written(from.u64()?),
                    2 => OpResult::Done,
                    _ => return Err(WireError::Unknown),
                };
                Ok(Reply::Committed { result, duplicate: from.bool()?, attr: from.option(Reader::attr)? })
            }
            5 => Err(Refusal::Volume { errno: i32::from_le_bytes(from.array()?), why: from.text()? }),
            6 => Err(Refusal::Fenced),
            7 => Err(Refusal::MarkChanged),
            8 => Err(Refusal::Stranded(from.text()?)),
            9 => Err(Refusal::Unplaced(from.text()?)),
            10 => Err(Refusal::Protocol(from.text()?)),
            11 => Err(Refusal::Collision),
            12 => Ok(Reply::Word(from.u128()?)),
            13 => Ok(Reply::Held { token: from.u128()?, branch: BranchId(from.u64()?) }),
            14 => Ok(Reply::Released { intact: from.bool()?, told: from.texts()? }),
            15 => Err(Refusal::Held),
            _ => return Err(WireError::Unknown),
        };
        from.end()?;
        Ok(Self { n, seq, body })
    }
}

/// A frame being written; its length comes last, into the room left for it.
struct Writer(Vec<u8>);

impl Writer {
    fn new() -> Self {
        Self(vec![0; PREFIX])
    }

    fn frame(mut self) -> Result<Vec<u8>> {
        let length = self.0.len() - PREFIX;
        if length > MAX_FRAME {
            return Err(WireError::TooLong);
        }
        self.0[..PREFIX].copy_from_slice(&(length as u32).to_le_bytes());
        Ok(self.0)
    }

    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn i64(&mut self, value: i64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn u128(&mut self, value: u128) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn bool(&mut self, value: bool) {
        self.u8(value.into());
    }

    fn option<T>(&mut self, value: Option<T>, put: impl FnOnce(&mut Self, T) -> Result<()>) -> Result<()> {
        self.bool(value.is_some());
        value.map_or(Ok(()), |value| put(self, value))
    }

    fn short(&mut self, bytes: &[u8], most: usize) -> Result<()> {
        let length = u16::try_from(bytes.len()).ok().filter(|length| usize::from(*length) <= most).ok_or(WireError::TooLong)?;
        self.0.extend_from_slice(&length.to_le_bytes());
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    fn name(&mut self, name: &[u8]) -> Result<()> {
        self.short(name, MAX_NAME)
    }

    fn text(&mut self, text: &str) -> Result<()> {
        self.short(text.as_bytes(), MAX_TEXT)
    }

    fn cut(&mut self, cut: Option<Cut>) -> Result<()> {
        self.option(cut, |out, cut| {
            out.u128(cut.token);
            out.u64(cut.at);
            Ok(())
        })
    }

    /// The ids of a fleet's machines.
    fn texts(&mut self, texts: &[String]) -> Result<()> {
        if texts.len() > MAX_FLEET {
            return Err(WireError::TooLong);
        }
        self.u8(texts.len() as u8);
        texts.iter().try_for_each(|text| self.text(text))
    }

    fn data(&mut self, data: &[u8]) -> Result<()> {
        if data.len() > MAX_DATA {
            return Err(WireError::TooLong);
        }
        self.u32(data.len() as u32);
        self.0.extend_from_slice(data);
        Ok(())
    }

    fn who(&mut self, who: &Who) -> Result<()> {
        self.text(&who.id)?;
        self.text(&who.name)?;
        self.option(who.from.as_ref(), |out, from| out.text(from))
    }

    fn kind(&mut self, kind: FileKind) {
        self.u8(match kind {
            FileKind::File => 0,
            FileKind::Dir => 1,
        });
    }

    fn attr(&mut self, attr: &Attr) {
        self.u64(attr.ino);
        self.kind(attr.kind);
        self.u32(attr.mode);
        self.u64(attr.size);
        self.u32(attr.nlink);
        self.i64(attr.atime_ns);
        self.i64(attr.mtime_ns);
        self.i64(attr.ctime_ns);
    }

    fn entry(&mut self, choice: u8, parent: u64, name: &[u8]) -> Result<()> {
        self.u8(choice);
        self.u64(parent);
        self.name(name)
    }

    fn op(&mut self, op: &Op) -> Result<()> {
        match op {
            Op::Create { parent, name, mode } => {
                self.entry(0, *parent, name)?;
                self.u32(*mode);
            }
            Op::Mkdir { parent, name, mode } => {
                self.entry(1, *parent, name)?;
                self.u32(*mode);
            }
            Op::Write { ino, offset, data } => {
                self.u8(2);
                self.u64(*ino);
                self.u64(*offset);
                self.data(data)?;
            }
            Op::Truncate { ino, size } => {
                self.u8(3);
                self.u64(*ino);
                self.u64(*size);
            }
            Op::Unlink { parent, name } => self.entry(4, *parent, name)?,
            Op::Rmdir { parent, name } => self.entry(5, *parent, name)?,
            Op::Rename { parent, name, new_parent, new_name } => {
                self.entry(6, *parent, name)?;
                self.u64(*new_parent);
                self.name(new_name)?;
            }
            Op::SetAttr { ino, mode, atime_ns, mtime_ns } => {
                self.u8(7);
                self.u64(*ino);
                self.option(*mode, |out, mode| {
                    out.u32(mode);
                    Ok(())
                })?;
                for time in [atime_ns, mtime_ns] {
                    self.option(*time, |out, time| {
                        out.i64(time);
                        Ok(())
                    })?;
                }
            }
            Op::Noop => self.u8(8),
        }
        Ok(())
    }
}

/// What is left of a payload.
struct Reader(Bytes);

impl Reader {
    fn take(&mut self, length: usize) -> Result<Bytes> {
        if length > self.0.len() {
            return Err(WireError::Short);
        }
        Ok(self.0.split_to(length))
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut array = [0; N];
        array.copy_from_slice(&self.take(N)?);
        Ok(array)
    }

    fn end(&self) -> Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(WireError::Trailing)
        }
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(u8::from_le_bytes(self.array()?))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    fn u128(&mut self) -> Result<u128> {
        Ok(u128::from_le_bytes(self.array()?))
    }

    fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(WireError::Unknown),
        }
    }

    fn option<T>(&mut self, get: impl FnOnce(&mut Self) -> Result<T>) -> Result<Option<T>> {
        self.bool()?.then(|| get(self)).transpose()
    }

    fn short(&mut self, most: usize) -> Result<Bytes> {
        let length = usize::from(u16::from_le_bytes(self.array()?));
        if length > most {
            return Err(WireError::TooLong);
        }
        self.take(length)
    }

    fn name(&mut self) -> Result<Bytes> {
        self.short(MAX_NAME)
    }

    fn text(&mut self) -> Result<String> {
        String::from_utf8(self.short(MAX_TEXT)?.to_vec()).map_err(|_| WireError::Unknown)
    }

    fn data(&mut self) -> Result<Bytes> {
        let length = self.u32()? as usize;
        if length > MAX_DATA {
            return Err(WireError::TooLong);
        }
        self.take(length)
    }

    fn cut(&mut self) -> Result<Option<Cut>> {
        self.option(|from| Ok(Cut { token: from.u128()?, at: from.u64()? }))
    }

    fn texts(&mut self) -> Result<Vec<String>> {
        let count = usize::from(self.u8()?);
        if count > MAX_FLEET {
            return Err(WireError::TooLong);
        }
        (0..count).map(|_| self.text()).collect()
    }

    fn who(&mut self) -> Result<Who> {
        Ok(Who { id: self.text()?, name: self.text()?, from: self.option(Self::text)? })
    }

    fn kind(&mut self) -> Result<FileKind> {
        match self.u8()? {
            0 => Ok(FileKind::File),
            1 => Ok(FileKind::Dir),
            _ => Err(WireError::Unknown),
        }
    }

    fn attr(&mut self) -> Result<Attr> {
        Ok(Attr {
            ino: self.u64()?,
            kind: self.kind()?,
            mode: self.u32()?,
            size: self.u64()?,
            nlink: self.u32()?,
            atime_ns: self.i64()?,
            mtime_ns: self.i64()?,
            ctime_ns: self.i64()?,
        })
    }

    fn op(&mut self) -> Result<Op> {
        Ok(match self.u8()? {
            0 => Op::Create { parent: self.u64()?, name: self.name()?, mode: self.u32()? },
            1 => Op::Mkdir { parent: self.u64()?, name: self.name()?, mode: self.u32()? },
            2 => Op::Write { ino: self.u64()?, offset: self.u64()?, data: self.data()? },
            3 => Op::Truncate { ino: self.u64()?, size: self.u64()? },
            4 => Op::Unlink { parent: self.u64()?, name: self.name()? },
            5 => Op::Rmdir { parent: self.u64()?, name: self.name()? },
            6 => Op::Rename { parent: self.u64()?, name: self.name()?, new_parent: self.u64()?, new_name: self.name()? },
            7 => {
                Op::SetAttr { ino: self.u64()?, mode: self.option(Self::u32)?, atime_ns: self.option(Self::i64)?, mtime_ns: self.option(Self::i64)? }
            }
            8 => Op::Noop,
            _ => return Err(WireError::Unknown),
        })
    }
}
