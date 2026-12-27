//! The volume as the mount uses it: each call is one question to the host
//! service, asked again on a new connection until it is answered or the
//! daemon's patience is over. Knows nothing of FUSE.
//!
//! Three things make this safe, and all happen under the one lock on the
//! connection:
//!
//! * A connection begins with a hello that names this daemon's session, and is
//!   never used again once the memory it was opened in was carried on from a
//!   point: a fork must introduce itself anew.
//! * An operation keeps its number however often it is sent, so the host does it
//!   once.
//! * `seen` is raised to an answer's version before anyone gets the answer. At
//!   any hello, nothing this daemon ever gave out is of a later version.

use crate::events::Events;
use crate::link::Link;
use fools_proto::wire::{Attached, Fill, Question, Refusal, Reply, MAX_DATA};
use fools_store::{Attr, Bytes, DirEntry, Ino, Op, OpResult, Seq, MAX_NAME};
use std::fs::File;
use std::io::{self, Read};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

/// How long one try to connect may take. Short: while a fork still has its
/// parent's address a try gets no answer, and the next one may.
const CONNECT: Duration = Duration::from_millis(250);
/// How long one try waits for its answer before the connection is taken for dead.
const ANSWER: Duration = Duration::from_secs(5);
/// Between two tries, with the lock let go.
const REST: Duration = Duration::from_millis(10);

pub struct Options {
    pub host: SocketAddr,
    /// The address to speak from; the kernel's choice if absent.
    pub local: Option<IpAddr>,
    /// How long a call may take in all.
    pub patience: Duration,
}

pub struct Client {
    options: Options,
    /// Names this daemon to the host for as long as it lives, and in every fork of it.
    session: u128,
    /// How often this memory was carried on from a point.
    sequence: Box<dyn Fn() -> u64 + Send + Sync>,
    events: Arc<Events>,
    /// The connection, and the sequence it was opened in.
    link: Mutex<Option<(u64, Link)>>,
    /// The highest version any answer has told. Written only with `link` locked.
    seen: AtomicU64,
    /// The number of the last operation.
    counter: AtomicU64,
    /// What the last hello was answered.
    greeted: Mutex<Option<Result<Attached, Refusal>>>,
    /// Whether the last try failed: only the first failure of a row is logged.
    lost: AtomicBool,
}

/// Why a call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// The volume says no.
    Volume { errno: i32, why: String },
    /// The host will not serve this daemon, however often it asks.
    Refused(Refusal),
    /// No answer within the daemon's patience. An operation may have been done all the same.
    GaveUp(String),
}

impl Fault {
    pub fn errno(&self) -> i32 {
        match self {
            Self::Volume { errno, .. } => *errno,
            Self::Refused(_) | Self::GaveUp(_) => libc::EIO,
        }
    }
}

type Result<T, E = Fault> = std::result::Result<T, E>;

/// An operation that was done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Done {
    pub seq: Seq,
    pub result: OpResult,
    /// An earlier try had done it already.
    pub duplicate: bool,
    /// Of the inode made or resized or changed, as of `seq`.
    pub attr: Option<Attr>,
}

/// A time to set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Time {
    /// The host's present.
    Now,
    /// Nanoseconds since 1970.
    At(i64),
}

/// What `setattr` changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Changes {
    pub size: Option<u64>,
    pub mode: Option<u32>,
    pub atime: Option<Time>,
    pub mtime: Option<Time>,
}

/// Why a try failed.
enum Miss {
    /// The connection or the host; the next try may do better.
    Again(String),
    Never(Refusal),
}

impl From<io::Error> for Miss {
    fn from(error: io::Error) -> Self {
        Self::Again(error.to_string())
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A name the protocol can carry; the host judges it.
fn name(name: &[u8]) -> Result<Bytes> {
    if name.len() > MAX_NAME {
        return Err(Fault::Volume { errno: libc::ENAMETOOLONG, why: "a name of more than 255 bytes".into() });
    }
    Ok(Bytes::copy_from_slice(name))
}

/// The host answered a question with an answer to another kind of question.
fn mismatch() -> Fault {
    Fault::GaveUp("the host's answer does not fit the question".into())
}

impl Client {
    /// A client with a new session. Connects when first asked something.
    pub fn new(options: Options, sequence: impl Fn() -> u64 + Send + Sync + 'static, events: Arc<Events>) -> io::Result<Self> {
        let mut session = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut session)?;
        Ok(Self {
            options,
            session: u128::from_le_bytes(session),
            sequence: Box::new(sequence),
            events,
            link: Mutex::default(),
            seen: AtomicU64::new(0),
            counter: AtomicU64::new(0),
            greeted: Mutex::default(),
            lost: AtomicBool::new(false),
        })
    }

    pub fn session(&self) -> u128 {
        self.session
    }

    pub fn seen(&self) -> Seq {
        self.seen.load(Ordering::Relaxed)
    }

    /// What the last hello was answered; `None` before the first.
    pub fn greeted(&self) -> Option<Result<Attached, Refusal>> {
        locked(&self.greeted).clone()
    }

    pub fn lookup(&self, parent: Ino, called: &[u8]) -> Result<Attr> {
        self.attr(Question::Lookup { parent, name: name(called)? })
    }

    pub fn getattr(&self, ino: Ino) -> Result<Attr> {
        self.attr(Question::Getattr { ino })
    }

    fn attr(&self, question: Question) -> Result<Attr> {
        match self.ask(question)?.1 {
            Reply::Attr(attr) => Ok(attr),
            _ => Err(mismatch()),
        }
    }

    /// Up to `size` bytes, at most [`MAX_DATA`]; fewer only at the file's end.
    pub fn read(&self, ino: Ino, offset: u64, size: usize) -> Result<Bytes> {
        match self.ask(Question::Read { ino, offset, size: size.min(MAX_DATA) as u32 })?.1 {
            Reply::Data(data) => Ok(data),
            _ => Err(mismatch()),
        }
    }

    /// All entries of a directory, as of one version.
    pub fn readdir(&self, ino: Ino) -> Result<Vec<DirEntry>> {
        let mut all: Vec<DirEntry> = Vec::new();
        let mut after = None;
        loop {
            let (seq, Reply::Entries { entries, more }) = self.ask(Question::Readdir { ino, after })? else { return Err(mismatch()) };
            all.extend(entries);
            match all.last() {
                Some(last) if more => after = Some((seq, last.name.clone())),
                _ => return Ok(all),
            }
        }
    }

    pub fn create(&self, parent: Ino, called: &[u8], mode: u32) -> Result<Attr> {
        self.make(Op::Create { parent, name: name(called)?, mode })
    }

    pub fn mkdir(&self, parent: Ino, called: &[u8], mode: u32) -> Result<Attr> {
        self.make(Op::Mkdir { parent, name: name(called)?, mode })
    }

    fn make(&self, op: Op) -> Result<Attr> {
        self.commit(op)?.attr.ok_or_else(mismatch)
    }

    /// Writes all of `data`, at most [`MAX_DATA`] bytes, as one operation.
    pub fn write(&self, ino: Ino, offset: u64, data: &[u8]) -> Result<Done> {
        self.write_with(ino, offset, data, Fill::default())
    }

    /// Writes `data` as [`Client::write`] does, wherever the file ends by then.
    pub fn append(&self, ino: Ino, data: &[u8]) -> Result<Done> {
        self.write_with(ino, 0, data, Fill { end: true, ..Fill::default() })
    }

    fn write_with(&self, ino: Ino, offset: u64, data: &[u8], fill: Fill) -> Result<Done> {
        if data.len() > MAX_DATA {
            return Err(Fault::Volume { errno: libc::EINVAL, why: "a write of more than one message holds".into() });
        }
        self.commit_with(Op::Write { ino, offset, data: Bytes::copy_from_slice(data) }, fill)
    }

    pub fn unlink(&self, parent: Ino, called: &[u8]) -> Result<Done> {
        self.commit(Op::Unlink { parent, name: name(called)? })
    }

    pub fn rmdir(&self, parent: Ino, called: &[u8]) -> Result<Done> {
        self.commit(Op::Rmdir { parent, name: name(called)? })
    }

    pub fn rename(&self, parent: Ino, called: &[u8], new_parent: Ino, new_name: &[u8]) -> Result<Done> {
        self.commit(Op::Rename { parent, name: name(called)?, new_parent, new_name: name(new_name)? })
    }

    /// Changes size first, then the rest: two operations if both are asked for.
    pub fn setattr(&self, ino: Ino, changes: Changes) -> Result<Attr> {
        let Changes { size, mode, atime, mtime } = changes;
        let mut attr = None;
        if let Some(size) = size {
            attr = Some(self.make(Op::Truncate { ino, size })?);
        }
        if mode.is_some() || atime.is_some() || mtime.is_some() {
            let at = |time| match time {
                Some(Time::At(ns)) => Some(ns),
                _ => None,
            };
            let fill = Fill { atime: atime == Some(Time::Now), mtime: mtime == Some(Time::Now), end: false };
            let op = Op::SetAttr { ino, mode, atime_ns: at(atime), mtime_ns: at(mtime) };
            attr = Some(self.commit_with(op, fill)?.attr.ok_or_else(mismatch)?);
        }
        attr.map_or_else(|| self.getattr(ino), Ok)
    }

    /// Does `op` once, however often it has to be sent.
    pub fn commit(&self, op: Op) -> Result<Done> {
        self.commit_with(op, Fill::default())
    }

    fn commit_with(&self, op: Op, fill: Fill) -> Result<Done> {
        let counter = self.counter.fetch_add(1, Ordering::Relaxed) + 1;
        match self.ask(Question::Commit { counter, op, fill })? {
            (seq, Reply::Committed { result, duplicate, attr }) => Ok(Done { seq, result, duplicate, attr }),
            _ => Err(mismatch()),
        }
    }

    /// Asks until there is an answer, and gives it with its version.
    fn ask(&self, question: Question) -> Result<(Seq, Reply)> {
        let until = Instant::now() + self.options.patience;
        loop {
            let tried = self.once(&mut locked(&self.link), &question);
            match tried {
                Ok((seq, Ok(reply))) => return Ok((seq, reply)),
                Ok((_, Err(Refusal::Volume { errno, why }))) => return Err(Fault::Volume { errno, why }),
                Ok((_, Err(refusal))) | Err(Miss::Never(refusal)) => return Err(Fault::Refused(refusal)),
                Err(Miss::Again(why)) => self.missed(why, until)?,
            }
        }
    }

    /// One try, on the connection there is or on a new one. The connection is kept only if it answered.
    fn once(&self, kept: &mut Option<(u64, Link)>, question: &Question) -> Result<(Seq, Result<Reply, Refusal>), Miss> {
        let sequence = (self.sequence)();
        let mut link = match kept.take() {
            Some((opened_in, link)) if opened_in == sequence => link,
            _ => self.hello(sequence)?,
        };
        let answer = link.ask(sequence, question.clone(), ANSWER, || (self.sequence)() == sequence)?;
        match answer.body {
            Err(refusal @ (Refusal::Fenced | Refusal::MarkChanged | Refusal::Unplaced(_))) => Err(Miss::Again(format!("{refusal:?}"))),
            Err(refusal @ (Refusal::OtherMachine(_) | Refusal::Protocol(_))) => Err(Miss::Never(refusal)),
            body => {
                self.seen.fetch_max(answer.seq, Ordering::Relaxed);
                *kept = Some((sequence, link));
                Ok((answer.seq, body))
            }
        }
    }

    /// Opens a connection and introduces this daemon. Call with `link` locked.
    fn hello(&self, sequence: u64) -> Result<Link, Miss> {
        let mut link = Link::open(self.options.host, self.options.local, CONNECT)?;
        let hello = Question::Hello { session: self.session, seen: self.seen() };
        let answer = link.ask(sequence, hello, ANSWER, || (self.sequence)() == sequence)?;
        match answer.body {
            Ok(Reply::Hello(attached)) => {
                self.seen.fetch_max(answer.seq, Ordering::Relaxed);
                self.lost.store(false, Ordering::Relaxed);
                let Attached { who, branch } = &attached;
                let detail = format!("{} {:?} from={:?} branch={} tip={} mark={sequence}", who.id, who.name, who.from, branch.0, answer.seq);
                self.events.add("attached", detail);
                *locked(&self.greeted) = Some(Ok(attached));
                Ok(link)
            }
            Ok(_) => Err(Miss::Again("a hello was answered with something else".into())),
            Err(refusal @ (Refusal::OtherMachine(_) | Refusal::Protocol(_))) => {
                if !self.lost.swap(true, Ordering::Relaxed) {
                    self.events.add("host-refuses", format!("{refusal:?}"));
                }
                *locked(&self.greeted) = Some(Err(refusal.clone()));
                Err(Miss::Never(refusal))
            }
            Err(refusal) => Err(Miss::Again(format!("{refusal:?}"))),
        }
    }

    /// Rests before the next try, or gives up if there is no time for one.
    fn missed(&self, why: String, until: Instant) -> Result<()> {
        if !self.lost.swap(true, Ordering::Relaxed) {
            self.events.add("host-lost", why.clone());
        }
        if Instant::now() >= until {
            self.events.add("gave-up", why.clone());
            return Err(Fault::GaveUp(why));
        }
        std::thread::sleep(REST);
        Ok(())
    }

    /// Says hello on a new connection whatever there was, and gives what it was
    /// answered and after how many tries. Unlike other calls it does not wait
    /// behind them for longer than `within`.
    pub fn greet(&self, within: Duration) -> (Result<Attached>, u32) {
        let until = Instant::now() + within;
        let mut tries = 0;
        loop {
            let tried = match self.link.try_lock() {
                Err(TryLockError::WouldBlock) => Err(Miss::Again("another call has the connection".into())),
                Err(TryLockError::Poisoned(poisoned)) => self.greet_on(&mut poisoned.into_inner(), &mut tries),
                Ok(mut kept) => self.greet_on(&mut kept, &mut tries),
            };
            match tried {
                Ok(attached) => return (Ok(attached), tries),
                Err(Miss::Never(refusal)) => return (Err(Fault::Refused(refusal)), tries),
                Err(Miss::Again(why)) if Instant::now() >= until => return (Err(Fault::GaveUp(why)), tries),
                Err(Miss::Again(_)) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    fn greet_on(&self, kept: &mut Option<(u64, Link)>, tries: &mut u32) -> Result<Attached, Miss> {
        *tries += 1;
        let sequence = (self.sequence)();
        *kept = None;
        *kept = Some((sequence, self.hello(sequence)?));
        match self.greeted() {
            Some(Ok(attached)) => Ok(attached),
            _ => Err(Miss::Again("no hello was answered".into())),
        }
    }
}
