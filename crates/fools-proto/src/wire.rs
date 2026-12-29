//! What a guest daemon and its host service say to each other over TCP: the
//! messages. Their bytes are in [`crate::codec`].
//!
//! The daemon asks, the host answers, one question at a time on a connection.
//! The first question is [`Question::Knock`], the second [`Question::Hello`],
//! and neither comes again. A connection that is to hold a branch still for a
//! fleet's captures says [`Question::Hold`] in the hello's place, and after it
//! nothing but [`Question::Release`]. Every question carries the `mark` of the memory it
//! was asked in, and every answer the version of the volume it speaks of.
//!
//! Why two questions to begin with. The host knows a caller by its address: it
//! asks the worker which machine has it. But a question can lie in a queue while
//! its machine is removed and its address given to another, and the worker,
//! asked then, names the other. So the host asks the worker at the knock,
//! answers with a word made for this connection, and takes a hello only if it
//! gives that word back. The word goes to the address after the worker has
//! answered, and an address is not given out again while its machine is there,
//! so only the memory of the machine the worker named hears it. A hello with
//! the word is that memory's: said by the machine, or by a copy of its memory
//! made between the word and the hello, which says the same hello and keeps
//! nothing of the answer. What a machine that is gone left behind gets no
//! further than its knock.

use fools_store::{Attr, BranchId, Bytes, DirEntry, Ino, Op, OpResult, Seq, Version};

/// The port `fools-host` listens on unless its config says otherwise.
pub const PORT: u16 = 7070;

/// The version of this protocol; a host refuses any other.
pub const VERSION: u16 = 5;

/// The most file bytes, or bytes of directory entries, in one message.
pub const MAX_DATA: usize = 1 << 20;

/// The longest message, without its length: the most data and room for the rest.
pub const MAX_FRAME: usize = MAX_DATA + 4096;

/// The longest text (an id, a reason) in a message.
pub const MAX_TEXT: usize = 1024;

/// The most machines one hold names.
pub const MAX_FLEET: usize = 64;

/// The longest a branch is held still, in milliseconds: well within the 30 s a
/// daemon waits for the host before a program is told of an error.
pub const MAX_HOLD_MS: u32 = 20_000;

/// A question of the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// The caller's own count, given back in the answer.
    pub n: u64,
    /// The comeback page's `sequence`: how often the memory this was asked in was
    /// carried on from a point. It tells a fork that speaks on its parent's connection.
    pub mark: u64,
    pub body: Question,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    /// Begins a connection. Says nothing of the caller but its protocol; the host
    /// answers with a [`Reply::Word`] once the worker has said whose address calls.
    Knock,
    /// Opens the connection for a session; it replaces the machine's earlier one.
    Hello {
        /// The word this connection's knock was answered with: the memory that words this heard it.
        word: u128,
        /// A session the host gave this memory before: to go on in it, or to send again an
        /// operation that was sent in it. Absent to be given a new one. A machine can be
        /// copied with all it knows and all its random numbers, so it makes no session itself.
        session: Option<u128>,
        /// The highest version any answer has told this daemon, on the branch it was on.
        seen: Seq,
        /// What the last answered hello told this memory; absent before the first. If
        /// that was another machine than the one that calls now, this is a fork.
        was: Option<Was>,
        /// The cut that hello's answer named, if it named one: this memory's machine was
        /// one of a fleet being captured. A fork that says it, and has seen exactly that
        /// version, is put with the fleet's other copies.
        held: Option<Cut>,
    },
    /// In the hello's place, by any program of a machine whose daemon has said hello:
    /// holds that machine's branch still, so that the machines named can be captured one
    /// by one with nothing committed in between. Until [`Question::Release`], the end of
    /// this connection, or `for_ms`, whichever is first. Answered with [`Reply::Held`].
    Hold {
        /// The word this connection's knock was answered with.
        word: u128,
        /// The ids of the machines to be captured, at most [`MAX_FLEET`].
        machines: Vec<String>,
        /// At most [`MAX_HOLD_MS`]; more is taken for that.
        for_ms: u32,
    },
    /// Ends the hold this connection asked for. Answered with [`Reply::Released`].
    Release,
    Lookup {
        parent: Ino,
        name: Bytes,
    },
    Getattr {
        ino: Ino,
    },
    /// One page of a directory, in byte order of name.
    Readdir {
        ino: Ino,
        /// Absent for the first page, which is of the newest version. Then that
        /// page's version and its last name, so that all pages are of one version.
        after: Option<(Seq, Bytes)>,
    },
    /// At most [`MAX_DATA`] bytes.
    Read {
        ino: Ino,
        offset: u64,
        size: u32,
    },
    /// An operation of the connection's session, sent again under the same counter
    /// until it is answered.
    Commit {
        counter: u64,
        op: Op,
        fill: Fill,
    },
}

/// The machine a memory was in as it last heard from the host, and its branch. The
/// host's own words given back: what init says of the machine is late in a fork.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Was {
    /// The volume that said so. `seen` means nothing in another.
    pub volume: u128,
    pub machine: String,
    pub branch: BranchId,
    /// The `mark` of the hello that was answered so. A memory that is in another machine
    /// now was carried on from a point since, and its mark is another.
    pub mark: u64,
}

/// One cut for many machines: the version a branch was held still at, and a number
/// made for that hold. Memories of different machines that have all seen exactly
/// `at` of one branch can go on together on one new branch cut there: `at` was in
/// the log before any of them was captured, so nothing up to it was begun after a
/// capture, and none of them knows anything later. The token adds nothing to that;
/// it says which captures were meant to be one fleet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cut {
    pub token: u128,
    pub at: Seq,
}

/// What the host fills into an operation as it commits it, because the machine
/// cannot know it: its clock jumps in a fork, and what it last heard of a file's
/// size may be old.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Fill {
    /// The access time of a `SetAttr`: the present.
    pub atime: bool,
    /// The modification time of a `SetAttr`: the present.
    pub mtime: bool,
    /// The offset of a `Write`: the file's end.
    pub end: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The question's.
    pub n: u64,
    /// The version this was answered from; for a commit, the one it made. 0 in a
    /// refusal that says nothing of the volume.
    pub seq: Seq,
    pub body: Result<Reply, Refusal>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// To a knock: a number made for this connection, which its hello must give back.
    Word(u128),
    Hello(Attached),
    Attr(Attr),
    Entries {
        entries: Vec<DirEntry>,
        /// Whether names after the last of these are left.
        more: bool,
    },
    Data(Bytes),
    Committed {
        result: OpResult,
        /// The host had it already; this is what it returned the first time.
        duplicate: bool,
        /// Of the inode made or changed, as of this version, where the kernel wants it.
        attr: Option<Attr>,
    },
    /// To a hold: the branch is held at the answer's version, under this token.
    Held {
        token: u128,
        branch: BranchId,
    },
    /// To a release.
    Released {
        /// The hold was in force until now: nothing was committed on the branch since it began.
        intact: bool,
        /// The machines named whose daemons were told of the cut by a hello during the
        /// hold. A copy of one that is not here will not be with the fleet.
        told: Vec<String>,
    },
}

/// What a hello tells the daemon of itself. The answer's `seq` is the branch's tip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attached {
    pub who: Who,
    /// The volume's own name, made with its log.
    pub volume: u128,
    /// The session of this connection: the one asked for, or a new one that no other
    /// memory was given.
    pub session: u128,
    pub branch: BranchId,
    /// Where the branch was cut from its parent; absent for the main branch.
    pub origin: Option<Version>,
    /// The branch is held still at the answer's version for a fleet's captures, and
    /// this machine is one of the fleet.
    pub held: Option<Cut>,
}

/// The machine the worker says has the caller's address.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Who {
    pub id: String,
    pub name: String,
    /// The point the machine was started from; the cluster forgets it once the machine runs.
    pub from: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The volume says no: an answer like any other, final.
    Volume { errno: i32, why: String },
    /// The machine has a newer connection that said hello: this one's hello came
    /// too late, or it may commit no more. Nothing was done.
    Fenced,
    /// The question was asked in other memory than the connection's hello. Nothing was done.
    MarkChanged,
    /// The volume cannot place this memory: what it says it was does not fit the
    /// volume's own record. Why, in short. Final, for a guess would show it other files.
    Stranded(String),
    /// The session has done another operation under this number on this branch. This one
    /// was not done; it can be under another session.
    Collision,
    /// The worker does not say which machine calls, or names a machine this memory
    /// cannot be in. Nothing was done; asking again may do better.
    Unplaced(String),
    /// Not this protocol, or not in its order.
    Protocol(String),
    /// The branch is held still for a fleet's captures; the answer's version is the one
    /// it is held at. Nothing was done, and the connection stays: ask again shortly.
    Held,
}
