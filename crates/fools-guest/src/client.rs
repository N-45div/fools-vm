//! The volume as the mount uses it: each call is one question to the host
//! service, asked again on a new connection until it is answered or the
//! daemon's patience is over. Knows nothing of FUSE.
//!
//! Six things make this safe, and all happen under the one lock on the
//! connection:
//!
//! * A connection begins with a knock and a hello, and nothing new is asked on it
//!   once the daemon has seen that its memory was carried on from a point: a fork
//!   must introduce itself anew. What was being sent at the capture, a hello among
//!   it, a copy may still send on it, up to its next look at the page. The hello
//!   gives back the word the host answered the knock with, which shows the host
//!   that its caller is still there: see `fools_proto::wire`. A copy closes the
//!   connection it holds: at its next look, if a call waits on it at the capture;
//!   else in the hook after its start, before it says hello, or at its next
//!   question, once that has tried a new connection. While it
//!   still has its parent's address the host may take that for the parent's
//!   close; the parent then opens another, with one more knock and hello, and
//!   loses nothing.
//! * An operation keeps its number however often it is sent, so the host does it
//!   once.
//! * The session that an operation's number counts in is given by the host and
//!   never made here. A machine is copied with all it knows and with its random
//!   numbers, and a point can be started many times, even twice as one machine:
//!   whatever a memory made for itself, its copies would make too. So a session
//!   is good for the sequence it was given under and no other, and a memory that
//!   finds itself carried on asks the host for a new one before it begins
//!   anything.
//! * An operation that was sent keeps its session as well, whatever the daemon
//!   has taken since. It may have been done, and only under its own session and
//!   number does the host know it again. That is also how the one operation that
//!   was under way at a capture is done once in the parent and once in each fork.
//! * `seen` is raised to an answer's version before anyone gets the answer. At
//!   any hello, nothing this daemon ever gave out is of a later version.
//! * A hello says what the last answered one told this memory: the volume, its
//!   machine and branch, and the sequence that was said under. The host makes a
//!   fork's branch from that and `seen`, so at every instant `seen` must be a
//!   version of that branch which this memory was told; see [`Client::hello`]
//!   for why it is.
//!
//! And one thing more, for a fleet. While the branch is held still for the
//! captures of several machines the host does no operation on it, and says so:
//! the daemon keeps its connection and asks again shortly, with the lock on the
//! connection let go in between, so that the hello of the hook before a capture
//! gets through. That hello is answered with the cut, which this memory keeps
//! beside what it was and says back in its next hello: a copy made now is put
//! with the copies of the fleet's other machines if it has seen exactly the
//! cut's version. The hook before a capture forgets the cut before it asks, so a
//! memory says only a cut that the hello of the last such hook before its capture
//! was told, or a later hello; never one of an earlier capture.

use crate::events::Events;
use crate::link::Link;
use fools_proto::wire::{Attached, Cut, Fill, Question, Refusal, Reply, Was, MAX_DATA};
use fools_store::{Attr, Bytes, DirEntry, Ino, Op, OpResult, Seq, MAX_NAME};
use std::io;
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
/// Before an operation is sent again that was not done because its branch is held still.
const HELD_REST: Duration = Duration::from_millis(25);
/// How long in all an operation waits for holds to end, on top of the daemon's patience.
/// Holds can follow one another; a program is not kept waiting for ever by them.
const HELD_MOST: Duration = Duration::from_secs(60);

pub struct Options {
    pub host: SocketAddr,
    /// The address to speak from; the kernel's choice if absent.
    pub local: Option<IpAddr>,
    /// How long a call may take in all.
    pub patience: Duration,
}

/// What a hello says of this memory.
#[derive(Clone, Default)]
struct Own {
    /// The session the host gave this memory to begin operations in, and the sequence it was
    /// given under. Under another sequence it is not this memory's to begin anything in: a
    /// copy has it too.
    session: Option<(u128, u64)>,
    /// What the last answered hello said; `None` before the first.
    was: Option<Was>,
    /// The cut that hello named, if no hook has begun since.
    held: Option<Cut>,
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
    /// What the last hello was answered, and the sequence it was said under.
    greeted: Mutex<Option<(u64, Result<Attached, Refusal>)>>,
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
    /// The branch is held still. The host is there and the connection is kept.
    Held,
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

/// Who and where the host says this daemon is, for the events.
pub fn told(Attached { who, branch, origin, held, .. }: &Attached) -> String {
    let cut = origin.map_or_else(String::new, |origin| format!(" cut from branch {} at {}", origin.branch.0, origin.seq));
    let held = held.map_or_else(String::new, |held| format!(" held={:032x} at {}", held.token, held.at));
    format!("{} {:?} from={:?} branch={}{cut}{held}", who.id, who.name, who.from, branch.0)
}

impl Client {
    /// A client that knows nothing yet. It connects, and is given its session, when first asked something.
    pub fn new(options: Options, sequence: impl Fn() -> u64 + Send + Sync + 'static, events: Arc<Events>) -> Self {
        Self {
            options,
            own: Mutex::default(),
            sequence: Box::new(sequence),
            events,
            link: Mutex::default(),
            seen: AtomicU64::new(0),
            counter: AtomicU64::new(0),
            greeted: Mutex::default(),
            collisions: AtomicU64::new(0),
            lost: AtomicBool::new(false),
        }
    }

    /// What a capture of this machine and a start from that point make: a daemon with a
    /// copy of this one's memory. For tests, which have no machine to capture. The
    /// connection is not copied: a fork asks nothing new on it. What a real copy may still end on
    /// it, a hello that was being said at the capture, the tests make happen in one daemon whose
    /// page changes.
    #[doc(hidden)]
    pub fn carried_on(&self, options: Options, sequence: impl Fn() -> u64 + Send + Sync + 'static, events: Arc<Events>) -> Self {
        // Before `own`: `hello` sets `was` first and raises `seen` after, so a copy made while a
        // hello is answered has a pair that is true, as a capture's has.
        let seen = self.seen();
        Self {
            options,
            own: Mutex::new(locked(&self.own).clone()),
            sequence: Box::new(sequence),
            events,
            link: Mutex::default(),
            seen: AtomicU64::new(seen),
            counter: AtomicU64::new(self.counter()),
            greeted: Mutex::new(locked(&self.greeted).clone()),
            collisions: AtomicU64::new(self.collisions()),
            lost: AtomicBool::new(self.lost.load(Ordering::Relaxed)),
        }
    }

    /// The session this memory begins operations in. `None` until the host has given it one,
    /// and again from when it is carried on from a point until the host has given it another.
    pub fn session(&self) -> Option<u128> {
        self.own_in((self.sequence)())
    }

    /// The session that is this memory's own under `sequence`.
    fn own_in(&self, sequence: u64) -> Option<u128> {
        locked(&self.own).session.filter(|(_, given_in)| *given_in == sequence).map(|(session, _)| session)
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

    /// What the next hello says this memory was; `None` if no hello was ever answered in it.
    #[doc(hidden)]
    pub fn was(&self) -> Option<Was> {
        locked(&self.own).was.clone()
    }

    /// The cut this memory would say in a hello now, see the top of this file.
    pub fn held(&self) -> Option<Cut> {
        locked(&self.own).held
    }

    /// Forgets the cut. For the beginning of the hook before a capture: what the hello of an
    /// earlier capture's hook was told is not said by a copy made at a later one, should the
    /// later hook's own hello fail.
    pub fn forget_held(&self) {
        locked(&self.own).held = None;
    }

    /// What this memory's last hello was answered. `None` before the first, and in a memory
    /// that was carried on from a point since: what was answered then was said of the other.
    pub fn greeted(&self) -> Option<Result<Attached, Refusal>> {
        let sequence = (self.sequence)();
        locked(&self.greeted).clone().filter(|(said_in, _)| *said_in == sequence).map(|(_, said)| said)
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
        self.commit_in(None, counter, op, fill)
    }

    /// Sends the operation `counter`, which was sent in the session `sent_in` before, until it is
    /// answered. For tests: what a thread that waited for the answer as the machine was captured
    /// goes on to do in the copy. It has the session on its stack.
    #[doc(hidden)]
    pub fn commit_as(&self, sent_in: u128, counter: u64, op: Op, fill: Fill) -> Result<Done> {
        self.commit_in(Some(sent_in), counter, op, fill)
    }

    fn commit_in(&self, sent_in: Option<u128>, counter: u64, op: Op, fill: Fill) -> Result<Done> {
        match self.ask_in(Question::Commit { counter, op, fill }, sent_in)? {
            (seq, Reply::Committed { result, duplicate, attr }) => Ok(Done { seq, result, duplicate, attr }),
            _ => Err(mismatch()),
        }
    }

    /// Asks until there is an answer, and gives it with its version.
    fn ask(&self, question: Question) -> Result<(Seq, Reply)> {
        self.ask_in(question, None)
    }

    fn ask_in(&self, question: Question, mut sent_in: Option<u128>) -> Result<(Seq, Reply)> {
        let mut until = Instant::now() + self.options.patience;
        let mut held = Duration::ZERO;
        loop {
            let begun = Instant::now();
            let tried = self.once(&mut locked(&self.link), &question, &mut sent_in);
            match tried {
                Ok((seq, Ok(reply))) => return Ok((seq, reply)),
                Ok((_, Err(Refusal::Volume { errno, why }))) => return Err(Fault::Volume { errno, why }),
                Ok((_, Err(refusal))) | Err(Miss::Never(refusal)) => return Err(Fault::Refused(refusal)),
                Err(Miss::Again(why)) => self.missed(why, until)?,
                // Not done, and nothing of it is kept by the host: the next try is the first again.
                // The time it waits here is not taken from its patience with a host that is silent.
                Err(Miss::Held) => {
                    if held.is_zero() {
                        self.events.add("held", "the branch is held still for a fleet's captures; an operation waits");
                    }
                    if held >= HELD_MOST {
                        let why = format!("the branch was held still for {} s of this operation", held.as_secs());
                        self.events.add("gave-up", why.clone());
                        return Err(Fault::GaveUp(why));
                    }
                    std::thread::sleep(HELD_REST);
                    // The whole try, not the rest alone: so it is the time by the clock that is bounded.
                    let spent = begun.elapsed();
                    held += spent;
                    until += spent;
                }
            }
        }
    }

    /// One try, on the connection there is or on a new one. The connection is kept only if it answered.
    /// `sent_in` is the session an operation was first sent in. An earlier try may have done it, so
    /// it is sent in that one again: in another, the host would not know it for a repetition.
    /// Whatever was not sent yet goes in this memory's own session, and if it has none under this
    /// sequence, the hello asks for one.
    fn once(&self, kept: &mut Option<Open>, question: &Question, sent_in: &mut Option<u128>) -> Result<(Seq, Result<Reply, Refusal>), Miss> {
        let sequence = (self.sequence)();
        let session = sent_in.or_else(|| self.own_in(sequence));
        let mut open = match kept.take() {
            Some(open) if open.sequence == sequence && Some(open.session) == session => open,
            _ => self.hello(sequence, session, None)?,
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
                if own.session.is_some_and(|(session, _)| session == open.session) {
                    own.session = None;
                }
                self.events.add("COLLISION", format!("another memory uses session {:032x}; this one asks the host for another", open.session));
                // The host is not lost, and the next try says hello.
                self.lost.store(true, Ordering::Relaxed);
                Err(Miss::Again("the operation's number was used by another memory".into()))
            }
            // The answer's version is the one the branch is held at: it is told, so it is seen.
            Err(Refusal::Held) => {
                self.seen.fetch_max(answer.seq, Ordering::Relaxed);
                *kept = Some(open);
                Err(Miss::Held)
            }
            body => {
                self.seen.fetch_max(answer.seq, Ordering::Relaxed);
                *kept = Some(open);
                Ok((answer.seq, body))
            }
        }
    }

    /// Opens a connection and introduces this daemon, for `session` or, with none, for one the
    /// host gives. Not after `until`, if that is given. Call with `link` locked.
    ///
    /// `was` is set first and `seen` raised after, so that at every instant `seen` is a version
    /// of the branch `was` names, and one this memory was told. In between, `was` names the
    /// branch of the answer and `seen` is still what the hello said. Where the answer put this
    /// memory on another branch, that is true: a fork's branch was cut at the `seen` its first
    /// hello said, and a memory that was told nothing, or nothing of this volume, said 0, the
    /// beginning of every branch. The other way round it would not be. The answer's version is
    /// the new branch's tip, and another start from the same point may have made that branch
    /// longer than its cut: no version of the old branch that this memory was told. Where the
    /// old branch is shorter the host refuses a hello that says it, for good; where it is not,
    /// a copy in another machine gets a branch cut there, with what its parent wrote after the
    /// copy was made. A capture between the two copies a thread that stands
    /// between them, and the copy raises `seen` as well before it lets `link` go, so no hello
    /// is said from there; but it does not rest on that.
    ///
    /// What is kept of the answer is kept with the sequence the hello was said under, not the
    /// one of the moment it is stored. A copy made in between stores the same, and the
    /// sequence it then finds itself under is another: the session is not its own, what it
    /// was told is not shown as said of it, and its next hello is known for a fork's.
    fn hello(&self, sequence: u64, session: Option<u128>, until: Option<Instant>) -> Result<Open, Miss> {
        let left = |most: Duration| until.map_or(most, |until| most.min(until.saturating_duration_since(Instant::now())));
        if left(CONNECT).is_zero() {
            return Err(Miss::Again("no time left to say hello in".into()));
        }
        let mut link = Link::open(self.options.host, self.options.local, left(CONNECT))?;
        let go_on = || (self.sequence)() == sequence;
        let word = match link.ask(sequence, Question::Knock, left(ANSWER), go_on)?.body {
            Ok(Reply::Word(word)) => word,
            Ok(_) => return Err(Miss::Again("a knock was answered with something else".into())),
            Err(refusal) => return Err(self.refused(sequence, refusal)),
        };
        // The hello is worded here without another look at the page, and nothing it is made of changes
        // meanwhile: `own` and `seen` are written only by whoever has this connection, which is this
        // call. While it is sent the page is looked at only if a write does not go through, and a copy
        // then stops with a part of this very hello sent, which is no hello. So a memory copied after the
        // look that took the word says this hello, under this mark, or none, and the host takes it for
        // this machine's, which it is. The look before an answer is taken then sends the copy away with
        // nothing of it. The host's knock rests on both.
        let (was, held) = {
            let own = locked(&self.own);
            (own.was.clone(), own.held)
        };
        let hello = Question::Hello { word, session, seen: self.seen(), was, held };
        let answer = link.ask(sequence, hello, left(ANSWER), go_on)?;
        match answer.body {
            Ok(Reply::Hello(attached)) => {
                self.lost.store(false, Ordering::Relaxed);
                let mut own = locked(&self.own);
                own.was = Some(Was { volume: attached.volume, machine: attached.who.id.clone(), branch: attached.branch, mark: sequence });
                // With `was` and before `seen`, like it: the cut is of the branch `was` names,
                // and a memory that has the cut and not yet its version is not put with the fleet.
                own.held = attached.held;
                if session.is_none() {
                    own.session = Some((attached.session, sequence));
                }
                drop(own);
                // After `was`: see above.
                self.seen.fetch_max(answer.seq, Ordering::Relaxed);
                let given = if session.is_none() { " (new)" } else { "" };
                self.events
                    .add("attached", format!("{} session={:032x}{given} tip={} mark={sequence}", told(&attached), attached.session, answer.seq));
                let session = attached.session;
                *locked(&self.greeted) = Some((sequence, Ok(attached)));
                Ok(Open { sequence, session, link })
            }
            Ok(_) => Err(Miss::Again("a hello was answered with something else".into())),
            Err(refusal) => Err(self.refused(sequence, refusal)),
        }
    }

    /// What a refusal of a knock or a hello, said under `sequence`, means for the try. One that
    /// asking again cannot change is kept as what this memory was told.
    fn refused(&self, sequence: u64, refusal: Refusal) -> Miss {
        match refusal {
            Refusal::Stranded(_) | Refusal::Protocol(_) => {
                if !self.lost.swap(true, Ordering::Relaxed) {
                    self.events.add("host-refuses", format!("{refusal:?}"));
                }
                *locked(&self.greeted) = Some((sequence, Err(refusal.clone())));
                Miss::Never(refusal)
            }
            refusal => Miss::Again(format!("{refusal:?}")),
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
    /// answered and after how many tries. It takes no longer than `within`, give or
    /// take one look at the connection: not behind other calls, and not for an answer.
    pub fn greet(&self, within: Duration) -> (Result<Attached>, u32) {
        let until = Instant::now() + within;
        let mut tries = 0;
        loop {
            let tried = match self.link.try_lock() {
                Err(TryLockError::WouldBlock) => Err(Miss::Again("another call has the connection".into())),
                Err(TryLockError::Poisoned(poisoned)) => self.greet_on(&mut poisoned.into_inner(), &mut tries, until),
                Ok(mut kept) => self.greet_on(&mut kept, &mut tries, until),
            };
            match tried {
                Ok(attached) => return (Ok(attached), tries),
                Err(Miss::Never(refusal)) => return (Err(Fault::Refused(refusal)), tries),
                Err(Miss::Again(why)) if Instant::now() >= until => return (Err(Fault::GaveUp(why)), tries),
                Err(Miss::Again(_)) => std::thread::sleep(Duration::from_millis(1)),
                // No hello is answered so.
                Err(Miss::Held) => return (Err(Fault::Refused(Refusal::Held)), tries),
            }
        }
    }

    fn greet_on(&self, kept: &mut Option<Open>, tries: &mut u32, until: Instant) -> Result<Attached, Miss> {
        *tries += 1;
        let sequence = (self.sequence)();
        *kept = None;
        *kept = Some(self.hello(sequence, self.own_in(sequence), Some(until))?);
        match self.greeted() {
            Some(Ok(attached)) => Ok(attached),
            _ => Err(Miss::Again("no hello was answered".into())),
        }
    }
}
