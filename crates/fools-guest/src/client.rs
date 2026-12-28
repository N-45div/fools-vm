//! The volume as the mount uses it: each call is one question to the host
//! service, asked again on a new connection until it is answered or the
//! daemon's patience is over. Knows nothing of FUSE.
//!
//! Five things make this safe, and all happen under the one lock on the
//! connection:
//!
//! * A connection begins with a hello that names this daemon's session, and is
//!   never used again once the memory it was opened in was carried on from a
//!   point: a fork must introduce itself anew.
//! * An operation keeps its number however often it is sent, so the host does it
//!   once.
//! * `seen` is raised to an answer's version before anyone gets the answer. At
//!   any hello, nothing this daemon ever gave out is of a later version.
//! * An operation that was sent keeps its session as well, also if the daemon takes
//!   another meanwhile: see [`Refusal::Collision`].
//! * A hello says what the last answered one told this memory: its machine and
//!   branch. The host makes a fork's branch from that and `seen`, so at every
//!   instant `seen` must be a version of that branch which this memory was told;
//!   see [`Client::hello`] for why it is.

use crate::events::Events;
use crate::link::Link;
use fools_proto::wire::{Attached, Fill, Question, Refusal, Reply, Was, MAX_DATA};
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

/// What a hello says of this memory.
#[derive(Clone)]
struct Own {
    /// Names this daemon to the host for as long as it lives, and in every fork of it.
    session: u128,
    /// The sequence of the memory that the session was made in.
    made_in: u64,
    /// What the last answered hello said; `None` before the first.
    was: Option<Was>,
}

/// A connection and what it was opened for.
struct Open {
    /// The sequence of the memory it was opened in.
    sequence: u64,
    /// The session it said hello for.
    session: u128,
    link: Link,
}

pub struct Client {
    options: Options,
    /// Written only with `link` locked.
    own: Mutex<Own>,
    /// How often this memory was carried on from a point.
    sequence: Box<dyn Fn() -> u64 + Send + Sync>,
    events: Arc<Events>,
    link: Mutex<Option<Open>>,
    /// The highest version any answer has told. Written only with `link` locked.
    seen: AtomicU64,
    /// The number of the last operation.
    counter: AtomicU64,
    /// What the last hello was answered.
    greeted: Mutex<Option<Result<Attached, Refusal>>>,
    /// How often another memory was found to use this one's session: 0 unless something is wrong.
    collisions: AtomicU64,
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

/// A new session.
fn draw() -> io::Result<u128> {
    let mut session = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut session)?;
    Ok(u128::from_le_bytes(session))
}

/// The session of a copy that was made before any hello was answered: another in each machine.
/// It is mixed (FNV-1a) and not drawn: two forks of one point may draw the same random bytes.
fn session_in(machine: &str, session: u128) -> u128 {
    machine.bytes().fold(session, |mixed, byte| (mixed ^ u128::from(byte)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013B))
}

/// The host answered a question with an answer to another kind of question.
fn mismatch() -> Fault {
    Fault::GaveUp("the host's answer does not fit the question".into())
}

/// Who and where the host says this daemon is, for the events.
pub fn told(Attached { who, branch, origin }: &Attached) -> String {
    let cut = origin.map_or_else(String::new, |origin| format!(" cut from branch {} at {}", origin.branch.0, origin.seq));
    format!("{} {:?} from={:?} branch={}{cut}", who.id, who.name, who.from, branch.0)
}

impl Client {
    /// A client with a new session. Connects when first asked something.
    pub fn new(options: Options, sequence: impl Fn() -> u64 + Send + Sync + 'static, events: Arc<Events>) -> io::Result<Self> {
        let own = Own { session: draw()?, made_in: sequence(), was: None };
        Ok(Self {
            options,
            own: Mutex::new(own),
            sequence: Box::new(sequence),
            events,
            link: Mutex::default(),
            seen: AtomicU64::new(0),
            counter: AtomicU64::new(0),
            greeted: Mutex::default(),
            collisions: AtomicU64::new(0),
            lost: AtomicBool::new(false),
        })
    }

    /// What a capture of this machine and a start from that point make: a daemon with a
    /// copy of this one's memory. For tests, which have no machine to capture. The
    /// connection is not copied: in a fork it is of no use, and never used again.
    #[doc(hidden)]
    pub fn carried_on(&self, options: Options, sequence: impl Fn() -> u64 + Send + Sync + 'static, events: Arc<Events>) -> Self {
        Self {
            options,
            own: Mutex::new(locked(&self.own).clone()),
            sequence: Box::new(sequence),
            events,
            link: Mutex::default(),
            seen: AtomicU64::new(self.seen()),
            counter: AtomicU64::new(self.counter()),
            greeted: Mutex::new(self.greeted()),
            collisions: AtomicU64::new(self.collisions()),
            lost: AtomicBool::new(self.lost.load(Ordering::Relaxed)),
        }
    }

    pub fn session(&self) -> u128 {
        locked(&self.own).session
    }

    /// How often an operation's number had been used by another memory with this session.
    pub fn collisions(&self) -> u64 {
        self.collisions.load(Ordering::Relaxed)
    }

    /// The number of the last operation begun.
    pub fn counter(&self) -> u64 {
        self.counter.load(Ordering::Relaxed)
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
        self.commit_as(counter, op, fill)
    }

    /// Sends the operation `counter` until it is answered. For itself only for tests: what a
    /// thread that waited for the answer as the machine was captured goes on to do in the copy.
    #[doc(hidden)]
    pub fn commit_as(&self, counter: u64, op: Op, fill: Fill) -> Result<Done> {
        match self.ask(Question::Commit { counter, op, fill })? {
            (seq, Reply::Committed { result, duplicate, attr }) => Ok(Done { seq, result, duplicate, attr }),
            _ => Err(mismatch()),
        }
    }

    /// Asks until there is an answer, and gives it with its version.
    fn ask(&self, question: Question) -> Result<(Seq, Reply)> {
        let until = Instant::now() + self.options.patience;
        let mut sent_in = None;
        loop {
            let tried = self.once(&mut locked(&self.link), &question, &mut sent_in);
            match tried {
                Ok((seq, Ok(reply))) => return Ok((seq, reply)),
                Ok((_, Err(Refusal::Volume { errno, why }))) => return Err(Fault::Volume { errno, why }),
                Ok((_, Err(refusal))) | Err(Miss::Never(refusal)) => return Err(Fault::Refused(refusal)),
                Err(Miss::Again(why)) => self.missed(why, until)?,
            }
        }
    }

    /// One try, on the connection there is or on a new one. The connection is kept only if it answered.
    /// `sent_in` is the session an operation was first sent in. An earlier try may have done it, so
    /// it is sent in that one again: in another, the host would not know it for a repetition.
    fn once(&self, kept: &mut Option<Open>, question: &Question, sent_in: &mut Option<u128>) -> Result<(Seq, Result<Reply, Refusal>), Miss> {
        let sequence = (self.sequence)();
        let session = sent_in.unwrap_or_else(|| self.session());
        let mut open = match kept.take() {
            Some(open) if open.sequence == sequence && open.session == session => open,
            _ => self.hello(sequence, session)?,
        };
        if matches!(question, Question::Commit { .. }) {
            *sent_in = Some(open.session);
        }
        let answer = open.link.ask(sequence, question.clone(), ANSWER, || (self.sequence)() == sequence)?;
        match answer.body {
            Err(refusal @ (Refusal::Fenced | Refusal::MarkChanged | Refusal::Unplaced(_))) => Err(Miss::Again(format!("{refusal:?}"))),
            Err(refusal @ (Refusal::Stranded(_) | Refusal::Protocol(_))) => Err(Miss::Never(refusal)),
            Err(Refusal::Collision) => {
                // Not done, neither now nor by an earlier try, so another session may do it.
                // Operations of other threads that were sent already stay with theirs.
                *sent_in = None;
                self.collisions.fetch_add(1, Ordering::Relaxed);
                let mut own = locked(&self.own);
                if own.session == open.session {
                    own.session = draw()?;
                }
                self.events.add("COLLISION", format!("another memory uses session {:032x}; from now on this is {:032x}", open.session, own.session));
                // The host is not lost, and the next try says hello.
                self.lost.store(true, Ordering::Relaxed);
                Err(Miss::Again("the operation's number was used by another memory".into()))
            }
            body => {
                self.seen.fetch_max(answer.seq, Ordering::Relaxed);
                *kept = Some(open);
                Ok((answer.seq, body))
            }
        }
    }

    /// Opens a connection and introduces this daemon. Call with `link` locked.
    ///
    /// `seen` is raised first and `was` set after. A capture between the two copies a
    /// thread that stands between them, and the copy sets `was` as well before it lets
    /// `link` go, so no hello is ever said from there. And if one were, it would be true:
    /// `was` changes its branch only at a fork's first hello. The new branch then ends where
    /// it was cut, at the `seen` that was sent, so that `seen` is a version of both branches.
    /// (Only this daemon could have made the new branch longer, and it has not been let on.)
    fn hello(&self, sequence: u64, session: u128) -> Result<Open, Miss> {
        let mut link = Link::open(self.options.host, self.options.local, CONNECT)?;
        let Own { made_in, was, .. } = locked(&self.own).clone();
        let new = was.is_none();
        let hello = Question::Hello { session, seen: self.seen(), was };
        let answer = link.ask(sequence, hello, ANSWER, || (self.sequence)() == sequence)?;
        match answer.body {
            Ok(Reply::Hello(attached)) if new && made_in != sequence => {
                // This memory was copied before it was ever told anything. The host takes it for
                // a new daemon, as it takes its other copies, and may put them all on one branch.
                // With one session, one's operations would pass there for repetitions of another's.
                // Nothing was ever sent in the old one: that takes an answered hello.
                let session = session_in(&attached.who.id, session);
                *locked(&self.own) = Own { session, made_in: sequence, was: None };
                self.hello(sequence, session)
            }
            Ok(Reply::Hello(attached)) => {
                self.seen.fetch_max(answer.seq, Ordering::Relaxed);
                self.lost.store(false, Ordering::Relaxed);
                locked(&self.own).was = Some(Was { machine: attached.who.id.clone(), branch: attached.branch });
                self.events.add("attached", format!("{} tip={} mark={sequence}", told(&attached), answer.seq));
                *locked(&self.greeted) = Some(Ok(attached));
                Ok(Open { sequence, session, link })
            }
            Ok(_) => Err(Miss::Again("a hello was answered with something else".into())),
            Err(refusal @ (Refusal::Stranded(_) | Refusal::Protocol(_))) => {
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

    fn greet_on(&self, kept: &mut Option<Open>, tries: &mut u32) -> Result<Attached, Miss> {
        *tries += 1;
        let sequence = (self.sequence)();
        *kept = None;
        *kept = Some(self.hello(sequence, self.session())?);
        match self.greeted() {
            Some(Ok(attached)) => Ok(attached),
            _ => Err(Miss::Again("no hello was answered".into())),
        }
    }
}
