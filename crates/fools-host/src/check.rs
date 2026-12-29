//! An offline recount: `fools-host check LOG` reads a copy of a volume's log
//! through the store alone, without the committer or the wire, and says whether
//! it holds what the store promises and one promise of the service.
//!
//! That the copy opens shows that it replays. At open the store does every record
//! again, checks that it has the outcome the log says it had, and refuses a log in
//! which one has not. So on a log the store wrote, the first part of the recount
//! finds nothing the store has not refused already: it counts again what the store
//! promises. For every branch:
//!
//! * the store knows it and its parent, reads them, and has the parent in its list;
//! * its tip is the same in the list of branches and when the store is asked for it;
//! * its versions are 1, 2, 3, … up to its tip, with no gap and none beyond;
//! * no operation id stands in its history twice;
//! * up to its cut, its history is its parent's, record for record;
//! * it was cut at a version its parent has, and is the only branch of its key.
//!
//! One branch is nobody's: the service keeps the volume's name in its key, see
//! `volume.rs`. It is cut from the main branch at its beginning and must be empty.
//!
//! The tests show that it finds each of these in a store that tells its records,
//! or its branches, other than they are. What the store will not read is a fault of
//! the branch it was asked about, and the recount goes on with the others. It counts
//! the records it read, not the tips it was told.
//!
//! How far it reads is what the store itself tells. A history is read up to the
//! least of its tips, the one the store tells when asked and each the list tells of
//! it, and one page beyond at most. A branch whose tip the store will not tell is
//! not read past its first page: nothing says where it ends. A parent's side is read
//! up to that same least tip of the parent, and one page beyond at most; a page of
//! it whose records are not the next versions, each in its place, is told and ends
//! the reading, and a record above that tip is not taken, nor told. A parent the
//! list does not have is told, held to its fork up to the cut, and its side is not
//! read. A store that tells the largest number as every tip of a branch, and gives
//! records in order without end, is read as far as it gives: by its own word that is
//! its history.
//!
//! Beyond the store it checks one promise of the service: in the whole volume, one
//! operation id is one operation. The host hands out a session for one run of one
//! memory, after a start from a point the daemon asks for a new one before it
//! begins anything new, and an operation that was sent keeps the session it was
//! sent in. So in a log the service wrote, an id that stands in the own part of
//! more than one branch is an operation that was under way at a capture and was
//! sent again: one question, asked twice. The own part of the main branch is all of
//! it; that of a fork is what it has above its cut. Two operations under one id mean
//! that two memories used one number. The store cannot see that, because it looks
//! for an id only in one branch's history.
//!
//! The host fills two things into a question as it commits it: a write that appends
//! lands where its file ends just before its record, on its own branch, and a time
//! that is "now" is its record's own time. All else is as the machine sent it, an
//! offset or a time it named too. So the recount takes the records under one id for
//! one operation exactly if one question could have given them all: the same kind,
//! file, bytes, names and mode; the writes all at one offset, or each at the end of
//! its file; each time absent in all, or set in all and the same, or in each its
//! record's own. Two by two is not enough. Of three forks of one point the first may
//! share its offset with the second and be at its end as the third is, where no
//! question gives the second and the third.
//!
//! That is all it compares, and it leaves this open. A write at an offset the
//! machine named that is its file's end cannot be told from an append, nor a time
//! the machine named that is its record's own from "now": one question could have
//! given both, so they pass, though two questions could have too. A record's own
//! time and its result are the host's and the store's, not the question's, and are
//! not compared. Nor is what a fault already stands for: a branch is not read past a
//! gap or past its tip, an id twice in one history is not compared again, and a
//! record that no question gives with those of its id before it is told and then
//! left out of what the later ones are held to.
//!
//! For each id the recount keeps where it was first seen, a print of all but what
//! the host fills in, and what a question could still have named or left to the
//! host to give every record of the id taken so far: not the operation, whose bytes
//! may be many. Two operations that differ in that rest have one print only by a
//! chance too small to count. It asks the store where a file ended only for a write
//! whose id it has read before: in a log the service wrote those are the operations
//! sent again, and few. What is on the branch that holds the volume's name is a
//! fault already and no machine's, so it is left out.
//!
//! It also counts, for each fork, its own records in sessions from before the cut,
//! and how many of those are on its parent's side too. For the same reasons, in a
//! log the service wrote these are the operations that were under way at the
//! capture: sent before it, not yet answered, and sent again by the fork. There are
//! few. The log alone cannot tell that they were under way, so the recount only
//! counts them.

use crate::volume::named;
use anyhow::Context;
use fools_store::{BranchId, BranchInfo, Error, LogStore, Op, OpId, Record, Result, Seq, Store, Version};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Read;
use std::path::Path;

/// How many records are read at a time.
const PAGE: usize = 4096;
/// The most faults told of one branch: after the first, the rest are often its echo.
const MOST: usize = 8;
/// How many bytes the header has that every log begins with. `fools-store` keeps
/// the number to itself: it is the length of `FILE_HEADER` in its `log.rs`, whose
/// first lines say "a 16-byte header".
const HEADER: usize = 16;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// One line for each branch, in the order they were made.
    pub branches: Vec<String>,
    /// What is wrong, if anything: at most [`MOST`] of one branch.
    pub faults: Vec<String>,
    /// The faults found beyond those told.
    pub untold: u64,
    /// The records all branches have of their own together, as read: in a sound log, the commits in it.
    pub commits: u64,
    /// What each fork has of its own, in the order they were made.
    pub forks: Vec<Counted>,
    /// The volume's name, if its log has one: a log from before volumes had names has none.
    pub volume: Option<u128>,
}

impl Report {
    pub fn sound(&self) -> bool {
        self.faults.is_empty() && self.untold == 0
    }

    /// How many faults were found, told or not.
    pub fn found(&self) -> u64 {
        self.faults.len() as u64 + self.untold
    }
}

/// What a fork has of its own: its records above the cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counted {
    /// The fork.
    pub branch: BranchId,
    /// Its records above the cut, as read.
    pub own: u64,
    /// Those in sessions from before the cut: the session has a record at or below
    /// the cut in this branch's history, or the record's id is on its parent's
    /// branch above the cut too. In a log the service wrote, they were under way at
    /// the capture.
    pub carried: u64,
    /// Those whose id is on its parent's branch above the cut too.
    pub both: u64,
}

/// What is wrong with one branch: the first [`MOST`] are told, the rest only counted.
struct Faults<'a> {
    of: String,
    told: usize,
    all: &'a mut Vec<String>,
    untold: &'a mut u64,
}

impl Faults<'_> {
    fn add(&mut self, what: String) {
        if self.told < MOST {
            self.told += 1;
            self.all.push(format!("{}: {what}", self.of));
        } else {
            *self.untold += 1;
        }
    }

    /// What the store answers, or nothing if it will not answer: that is a fault, told of what it was asked to read.
    fn read<T>(&mut self, answer: Result<T>, what: impl FnOnce() -> String) -> Option<T> {
        match answer {
            Ok(answer) => Some(answer),
            Err(error) => {
                self.add(format!("the store will not read {}: {error}", what()));
                None
            }
        }
    }
}

/// A record of a fork's own part, kept to count it.
struct Own {
    /// Its session has a record at or below the cut.
    old: bool,
    /// Its id is on the parent's branch above the cut too.
    both: bool,
}

/// Where an operation id was first seen in the own part of a branch, the print of what it did
/// there, and what one question could still be that gave every record of the id taken since.
struct First {
    branch: BranchId,
    seq: Seq,
    print: u128,
    could: Could,
}

impl First {
    /// Whether one question could have given this record too, with all of the id taken before
    /// it: then it is taken with them. `print` is its print, `at` where it is.
    fn takes(&mut self, store: &impl Store, op: &Op, print: u128, at: Version, filled: Filled) -> bool {
        let left = if self.print == print { self.could.with(store, op, at, filled) } else { None };
        left.inspect(|left| self.could = *left).is_some()
    }
}

/// What the host may have filled into a record as it committed it, and the record's own time:
/// kept for every operation id beside the print of the rest. What a kind does not have is 0 or none.
#[derive(Clone, Copy)]
struct Filled {
    offset: u64,
    atime_ns: Option<i64>,
    mtime_ns: Option<i64>,
    time_ns: i64,
}

impl Filled {
    fn of(record: &Record) -> Self {
        let (offset, atime_ns, mtime_ns) = match record.op {
            Op::Write { offset, .. } => (offset, None, None),
            Op::SetAttr { atime_ns, mtime_ns, .. } => (0, atime_ns, mtime_ns),
            _ => (0, None, None),
        };
        Filled { offset, atime_ns, mtime_ns, time_ns: record.time_ns }
    }
}

/// What a question could still say of one time of a setattr, to have given every record so far.
#[derive(Clone, Copy)]
struct When {
    /// Nothing: no record has the time.
    absent: bool,
    /// A time the machine named: every record has it.
    named: Option<i64>,
    /// "Now", which the host fills in: every record has its own time.
    now: bool,
}

impl When {
    fn of(time: Option<i64>, own: i64) -> Self {
        When { absent: time.is_none(), named: time, now: time == Some(own) }
    }

    /// What is left with one record more that has `time` and is of the time `own`; nothing, if no
    /// question gives that too.
    fn with(self, time: Option<i64>, own: i64) -> Option<Self> {
        let left = When {
            absent: self.absent && time.is_none(),
            named: self.named.filter(|&named| time == Some(named)),
            now: self.now && time == Some(own),
        };
        (left.absent || left.named.is_some() || left.now).then_some(left)
    }
}

/// What one question could still be that gave every record of an operation id taken so far, their
/// rest being the same. The host fills in the offset of a write and each time of a setattr only
/// where the machine left it to the host. So of each of the three the records either all have what
/// the machine named, or each has what the host filled in for it: one of the two for them all, and
/// not one for some and the other for the rest.
#[derive(Clone, Copy)]
struct Could {
    /// Where the first record is, and the offset it has.
    first: Version,
    offset: u64,
    /// The machine named the offset: every record has the first one's.
    named: bool,
    /// It left the offset to the host: every record is where its file ended just before it. The
    /// store is not asked while there is one record alone, so that a log costs a read only for a
    /// write sent again.
    end: Option<bool>,
    atime: When,
    mtime: When,
}

impl Could {
    fn of(at: Version, filled: Filled) -> Self {
        let (atime, mtime) = (When::of(filled.atime_ns, filled.time_ns), When::of(filled.mtime_ns, filled.time_ns));
        Could { first: at, offset: filled.offset, named: true, end: None, atime, mtime }
    }

    /// What is left with one record more, `op` being its operation or any other's of the id, `at`
    /// where it is; nothing, if no one question gives it with the others.
    fn with(self, store: &impl Store, op: &Op, at: Version, filled: Filled) -> Option<Self> {
        // An append lands where its file ends just before its record, on its own branch; where there is
        // no such file it is at no end. A write at an offset the machine named that is the end cannot be
        // told from an append: one question could have given both, so that is one operation.
        let at_end = |at: Version, offset| match op {
            Op::Write { ino, .. } => {
                at.seq.checked_sub(1).is_some_and(|seq| store.getattr(Version { seq, ..at }, *ino).is_ok_and(|attr| attr.size == offset))
            }
            _ => false,
        };
        let named = self.named && filled.offset == self.offset;
        let end = self.end.unwrap_or_else(|| at_end(self.first, self.offset)) && at_end(at, filled.offset);
        // A time the host filled in is its record's own; one the machine named is the same in all.
        let (atime, mtime) = (self.atime.with(filled.atime_ns, filled.time_ns)?, self.mtime.with(filled.mtime_ns, filled.time_ns)?);
        (named || end).then_some(Could { named, end: Some(end), atime, mtime, ..self })
    }
}

fn called(info: &BranchInfo) -> String {
    match &info.key {
        Some(key) => format!("branch {} {key:?}", info.id.0),
        None => format!("branch {}", info.id.0),
    }
}

/// The rest of an operation: all but what the host may fill in as it commits it, the offset of a
/// write and the times of a setattr. Those are compared apart, see [`Could`].
fn plain(op: &Op) -> Op {
    match op {
        Op::Write { ino, data, .. } => Op::Write { ino: *ino, offset: 0, data: data.clone() },
        Op::SetAttr { ino, mode, .. } => Op::SetAttr { ino: *ino, mode: *mode, atime_ns: None, mtime_ns: None },
        other => other.clone(),
    }
}

/// Whether one question could have given two records of a volume, each with the branch it is on,
/// as the host would have filled it in on each side: then they are taken for one operation, sent
/// twice. The recount holds all the records of an operation id to this together, not two by two,
/// with a print in place of the rest of the record where the id was first seen.
pub fn alike(store: &impl Store, (on, one): (BranchId, &Record), (other_on, other): (BranchId, &Record)) -> bool {
    let at = |branch, record: &Record| Version { branch, seq: record.seq };
    let both = || Could::of(at(on, one), Filled::of(one)).with(store, &one.op, at(other_on, other), Filled::of(other));
    plain(&one.op) == plain(&other.op) && both().is_some()
}

/// The rest of an operation, see [`plain`], in sixteen bytes: kept for every operation id of a
/// volume in place of the operation, whose bytes may be many. Two operations whose rest differs
/// have one print only by a chance too small to count.
fn print(op: &Op) -> u128 {
    let op = plain(op);
    let half = |seed: u8| {
        let mut hasher = DefaultHasher::new();
        seed.hash(&mut hasher);
        match &op {
            Op::Create { parent, name, mode } => (0u8, parent, name, mode).hash(&mut hasher),
            Op::Mkdir { parent, name, mode } => (1u8, parent, name, mode).hash(&mut hasher),
            Op::Write { ino, offset, data } => (2u8, ino, offset, data).hash(&mut hasher),
            Op::Truncate { ino, size } => (3u8, ino, size).hash(&mut hasher),
            Op::Unlink { parent, name } => (4u8, parent, name).hash(&mut hasher),
            Op::Rmdir { parent, name } => (5u8, parent, name).hash(&mut hasher),
            Op::Rename { parent, name, new_parent, new_name } => (6u8, parent, name, new_parent, new_name).hash(&mut hasher),
            Op::SetAttr { ino, mode, atime_ns, mtime_ns } => (7u8, ino, mode, atime_ns, mtime_ns).hash(&mut hasher),
            Op::Noop => 8u8.hash(&mut hasher),
        }
        hasher.finish()
    };
    (u128::from(half(0)) << 64) | u128::from(half(1))
}

/// Reads every record of every branch. It is never an error: what the store will not read is a
/// fault of the branch it was asked about, and the recount goes on with the others.
pub fn check(store: &impl Store) -> Result<Report> {
    let mut report = Report::default();
    let branches = store.branches();
    let mut keys: HashMap<&str, BranchId> = HashMap::new();
    // Every operation id in the own part of a branch read so far, where it was first seen.
    let mut ids: HashMap<OpId, First> = HashMap::new();
    // The tip the list tells of each branch: the least, where it tells one more than once.
    let mut listed: HashMap<BranchId, Seq> = HashMap::new();
    for info in &branches {
        listed.entry(info.id).and_modify(|tip| *tip = (*tip).min(info.tip)).or_insert(info.tip);
    }
    for (at, info) in branches.iter().enumerate() {
        let mut faults = Faults { of: called(info), told: 0, all: &mut report.faults, untold: &mut report.untold };
        if info.id.0 != at as u64 {
            faults.add(format!("it is number {at} of the branches"));
        }
        match (&info.key, info.parent) {
            (None, None) if info.id == BranchId::MAIN => {}
            (Some(key), Some(_)) if info.id != BranchId::MAIN => {
                if let Some(first) = keys.insert(key, info.id) {
                    faults.add(format!("branch {} has this key too", first.0));
                }
            }
            (key, parent) => faults.add(format!("it has the key {key:?} and the parent {parent:?}: only the main branch has neither")),
        }
        let name = named(info.key.as_deref());
        let (line, counted) = branch(store, info, &listed, name.is_none().then_some(&mut ids), &mut faults);
        report.commits += counted.own;
        // The branch that holds the volume's name is no machine's, and no fork.
        if let Some(name) = name {
            if info.parent != Some(Version { branch: BranchId::MAIN, seq: 0 }) || info.tip != 0 {
                faults.add("it holds the volume's name, and is not an empty branch cut from the main one at its beginning".into());
            }
            if report.volume.replace(name).is_some() {
                faults.add("the volume has a name already".into());
            }
            report.branches.push(format!("{}: holds the volume's name, and nothing else", faults.of));
            continue;
        }
        report.branches.push(line);
        if info.parent.is_some() {
            report.forks.push(counted);
        }
    }
    if branches.is_empty() {
        report.faults.push("the store tells no branch at all, and every volume has its main one".into());
    }
    // What the list of branches says of fleets: see `tree::faults`.
    for (branch, fault) in crate::tree::faults(&branches) {
        report.faults.push(format!("branch {}: {fault}", branch.0));
    }
    Ok(report)
}

/// `fools-host check LOG`: says what the log at `path` holds, and whether it is
/// sound. For a copy of a log: one that is being served is locked, and opening a
/// log cuts a torn end off it.
pub fn run(path: &Path) -> anyhow::Result<bool> {
    recount(path, |line| println!("{line}"))
}

/// What [`run`] does, with each line it says given to `say`.
fn recount(path: &Path, mut say: impl FnMut(String)) -> anyhow::Result<bool> {
    anyhow::ensure!(path.is_file(), "there is no log at {}", path.display());
    // The store takes a file without a whole header for a log whose making was cut
    // short: it writes the header into it, and then finds an empty log. A copy like
    // that is not whole, so it is refused here, and left as it is.
    let mut head = Vec::with_capacity(HEADER);
    File::open(path).and_then(|file| file.take(HEADER as u64).read_to_end(&mut head)).with_context(|| format!("cannot read {}", path.display()))?;
    anyhow::ensure!(
        head.len() == HEADER,
        "{} is not a whole log: it has {} bytes, and a log's header alone has {HEADER}",
        path.display(),
        head.len()
    );
    anyhow::ensure!(
        head.iter().any(|&byte| byte != 0),
        "{} is not a whole log: it begins with {HEADER} zeros where a log has its header",
        path.display()
    );
    let store = match LogStore::open(path) {
        Err(Error::Locked) => anyhow::bail!("{} is being served: check a copy of it", path.display()),
        opened => opened.map_err(|error| anyhow::anyhow!("cannot open {}: {error}", path.display()))?,
    };
    let found = store.recovery();
    say(format!(
        "{} replays: {} commits, {} branches made, {} bytes of a torn end cut off",
        path.display(),
        found.commits,
        found.branches,
        found.truncated_bytes
    ));
    let mut report = check(&store).map_err(|error| anyhow::anyhow!("cannot read {}: {error}", path.display()))?;
    // Two counts that were made apart: by the replay of the file, and by this reading.
    if report.commits != found.commits {
        report.faults.push(format!("the branches own {} records, and the log holds {} commits", report.commits, found.commits));
    }
    if report.branches.len() as u64 != found.branches + 1 {
        report.faults.push(format!("there are {} branches, and the log made {}", report.branches.len(), found.branches));
    }
    match report.volume {
        Some(name) => say(format!("volume {name:032x}")),
        None => say("the volume has no name: its log is from before volumes had one".into()),
    }
    for line in &report.branches {
        say(line.clone());
    }
    for fault in &report.faults {
        say(format!("FAULT {fault}"));
    }
    if report.untold > 0 {
        say(format!("and {} faults more, not told: at most {MOST} are told of one branch", report.untold));
    }
    match report.found() {
        0 => say(format!(
            "sound: {} branches, {} commits: the copy replays, the recount agrees with the store, \
             and one question could have given all the records of each operation id in the volume",
            report.branches.len(),
            report.commits
        )),
        faults => say(format!("NOT SOUND: {faults} faults")),
    }
    Ok(report.sound())
}

/// One branch: its line, and what it has of its own. `ids` holds where each operation id was
/// first seen in the own part of a branch read before; this one's own part is compared with
/// it and added to it, unless it is `None`. `listed` has the tip the list tells of each branch.
fn branch(
    store: &impl Store,
    info: &BranchInfo,
    listed: &HashMap<BranchId, Seq>,
    mut ids: Option<&mut HashMap<OpId, First>>,
    faults: &mut Faults,
) -> (String, Counted) {
    // The cut, and the parent's tip if the parent is a branch made before this one. The tip is
    // the lesser of the two the store tells, as the parent's own history is read up to that:
    // which two differ is told of the parent itself. A parent the list does not have has no
    // lesser tip. Its fork is held to it up to the cut all the same, which reads no further than
    // the fork's own pages, and its side is not read: for that its tip is taken to be the cut.
    let (cut, parent) = match info.parent {
        None => (0, None),
        Some(from) if from.branch >= info.id => {
            faults.add(format!("its parent is branch {}, which was not made before it", from.branch.0));
            (from.seq, None)
        }
        Some(from) => match (faults.read(store.tip(from.branch), || format!("its parent, branch {}", from.branch.0)), listed.get(&from.branch)) {
            (None, _) => (from.seq, None),
            (Some(asked), told) => {
                if told.is_none() {
                    faults.add(format!("its parent, branch {}, is not in the list of branches", from.branch.0));
                }
                let tip = told.map_or(asked.min(from.seq), |&told| asked.min(told));
                if from.seq > tip {
                    faults.add(format!("it was cut at version {}, and its parent's tip is {tip}", from.seq));
                }
                (from.seq, Some((from.branch, tip)))
            }
        },
    };
    if cut > info.tip {
        faults.add(format!("it was cut at version {cut}, above its own tip {}", info.tip));
    }

    // The tip in the list of branches is the one the store tells when asked for it. Where the two
    // differ the history is read up to the lesser: a store whose list tells a tip of the largest
    // number, and whose history never ends, is not read for ever. A tip the store will not tell
    // leaves nothing to read up to: see where the first page is read.
    let (most, untold) = match store.tip(info.id) {
        Ok(tip) if tip != info.tip => {
            faults.add(format!("the list of branches tells its tip as {}, and the store, asked for it, as {tip}", info.tip));
            (tip.min(info.tip), None)
        }
        Ok(_) => (info.tip, None),
        Err(error) => (info.tip, Some(error)),
    };
    // Nor past the least tip the list tells of it, which its side is held to where it is a
    // parent: a list that tells a branch twice tells one history, and it ends where either says.
    let most = listed.get(&info.id).map_or(most, |&least| most.min(least));
    let mut versions: HashMap<OpId, Seq> = HashMap::new();
    // The sessions with a record at or below the cut, and those of the branch's own part.
    let (mut before, mut sessions): (HashSet<u128>, HashSet<u128>) = Default::default();
    // A fork's own part, to count.
    let mut own: HashMap<OpId, Own> = HashMap::new();
    // The records read above the cut.
    let mut owned = 0;
    let mut after = 0;
    // Until the store gives no more: what it gives beyond the tip is a fault too.
    'pages: loop {
        let Some(page) = faults.read(store.tail(info.id, after, PAGE), || "it".into()) else { break };
        // A store that does not know the branch has said so just now. One that reads it and will
        // not tell its tip is told of here, and none of the branch is counted.
        if let Some(error) = &untold {
            faults.add(format!("the store reads it, and will not tell its tip: {error}"));
            break;
        }
        if page.is_empty() {
            if after < most {
                faults.add(format!("its history ends at version {after}, and its tip is {most}"));
            }
            break;
        }
        // Only as far as the parent has: a parent asked for what is above its tip refuses.
        if let Some((from, tip)) = parent.filter(|&(_, tip)| after < cut.min(tip)) {
            let shared = (cut.min(tip).saturating_sub(after) as usize).min(page.len());
            let theirs = faults.read(store.tail(from, after, shared), || format!("its parent, branch {}", from.0));
            if let Some(at) = theirs.and_then(|theirs| (0..shared).find(|&at| theirs.get(at) != Some(&page[at]))) {
                faults.add(format!("version {} is not its parent's, though it was cut at {cut}", after + 1 + at as u64));
            }
        }
        for record in page {
            if record.seq != after + 1 {
                faults.add(format!("after version {after} comes version {}", record.seq));
                break 'pages;
            }
            // What is beyond the tip it was told is not counted.
            if record.seq > most {
                faults.add(format!("its history goes on beyond its tip {most}: it has version {}", record.seq));
                break 'pages;
            }
            after = record.seq;
            // An id that is twice in this history is told of as that, and not again below.
            let mut once = true;
            if let Some(first) = versions.insert(record.id, record.seq) {
                let OpId { session, counter } = record.id;
                faults.add(format!("operation {counter} of session {session:032x} is at version {first} and again at {}", record.seq));
                once = false;
            }
            // Every record at or below the cut comes before the first one above it.
            if record.seq <= cut {
                before.insert(record.id.session);
            } else {
                owned += 1;
                sessions.insert(record.id.session);
                // One id, one operation, in the own parts of all the branches.
                if let Some(ids) = ids.as_deref_mut().filter(|_| once) {
                    let (mine, filled) = (print(&record.op), Filled::of(&record));
                    let here = Version { branch: info.id, seq: record.seq };
                    let first = match ids.entry(record.id) {
                        Entry::Vacant(new) => {
                            new.insert(First { branch: info.id, seq: record.seq, print: mine, could: Could::of(here, filled) });
                            None
                        }
                        Entry::Occupied(first) => Some(first.into_mut()),
                    };
                    if let Some(first) = first {
                        let one_operation = first.takes(store, &record.op, mine, here, filled);
                        if !one_operation {
                            let OpId { session, counter } = record.id;
                            faults.add(format!(
                                "operation {counter} of session {session:032x} is at version {} here and first at version {} on branch {}, \
                                 and no one question could have given all its records up to this one: two memories used one number",
                                record.seq, first.seq, first.branch.0
                            ));
                        }
                    }
                }
                if info.parent.is_some() {
                    let old = before.contains(&record.id.session);
                    own.insert(record.id, Own { old, both: false });
                }
            }
        }
    }

    if let Some((from, tip)) = parent {
        // What the parent did after the cut, under ids this branch used too.
        let mut after = cut;
        while after < tip {
            let Some(page) = faults.read(store.tail(from, after, PAGE), || format!("its parent, branch {}", from.0)) else { break };
            let Some(last) = page.last() else { break };
            // Every record of a page is the next version. A page that is not what was asked for is
            // not taken, and no other is asked for: it might come again and again, or go on by one
            // record at a time.
            if let Some((record, nth)) = page.iter().zip(1u64..).find(|(record, nth)| record.seq.checked_sub(after) != Some(*nth)) {
                let (parent, version) = (from.0, record.seq);
                faults
                    .add(format!("its parent, branch {parent}, asked for what comes after version {after}, gives version {version} as record {nth}"));
                break;
            }
            after = last.seq;
            // What a page has above the parent's tip is not the parent's.
            for record in page.iter().take_while(|record| record.seq <= tip) {
                if let Some(mine) = own.get_mut(&record.id) {
                    mine.both = true;
                }
            }
        }
    }

    let counted = Counted {
        branch: info.id,
        own: owned,
        carried: own.values().filter(|mine| mine.old || mine.both).count() as u64,
        both: own.values().filter(|mine| mine.both).count() as u64,
    };
    let mut line = match info.parent {
        Some(from) => format!("{} from branch {} at version {cut}", faults.of, from.branch.0),
        None => format!("{} (main)", faults.of),
    };
    line += &format!(": tip {}, {} of its own, {} sessions", info.tip, counted.own, sessions.len());
    if info.parent.is_some() {
        line += &format!("; {} of its own in sessions from before the cut, {} of them also on its parent's side", counted.carried, counted.both);
    }
    (line, counted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fools_store::{Attr, DirEntry, Ino, MemStore, OpResult, Record, Request, Version, ROOT_INO};

    /// A store that tells its records, or its branches, other than they are.
    struct Lying<F, G>(MemStore, F, G);

    impl<F: Fn(BranchId, Vec<Record>) -> Vec<Record> + Send + Sync, G: Fn(&mut Vec<BranchInfo>) + Send + Sync> Store for Lying<F, G> {
        fn commit_batch(&mut self, requests: Vec<Request>) -> Result<Vec<Result<fools_store::Committed>>> {
            self.0.commit_batch(requests)
        }
        fn branch(&mut self, parent: BranchId, at: Seq, key: &str) -> Result<BranchId> {
            self.0.branch(parent, at, key)
        }
        fn branches(&self) -> Vec<BranchInfo> {
            let mut branches = self.0.branches();
            (self.2)(&mut branches);
            branches
        }
        fn tip(&self, branch: BranchId) -> Result<Seq> {
            self.0.tip(branch)
        }
        fn lookup(&self, at: Version, parent: Ino, name: &[u8]) -> Result<Attr> {
            self.0.lookup(at, parent, name)
        }
        fn getattr(&self, at: Version, ino: Ino) -> Result<Attr> {
            self.0.getattr(at, ino)
        }
        fn readdir(&self, at: Version, ino: Ino) -> Result<Vec<DirEntry>> {
            self.0.readdir(at, ino)
        }
        fn read(&self, at: Version, ino: Ino, offset: u64, len: usize) -> Result<Vec<u8>> {
            self.0.read(at, ino, offset, len)
        }
        fn tail(&self, branch: BranchId, after: Seq, limit: usize) -> Result<Vec<Record>> {
            self.0.tail(branch, after, limit).map(|records| (self.1)(branch, records))
        }
    }

    const FORK: BranchId = BranchId(1);

    /// Commits `op` under operation `counter` of `session`.
    fn send_in(store: &mut MemStore, branch: BranchId, session: u128, counter: u64, op: Op) -> Seq {
        store.commit(Request { branch, id: OpId { session, counter }, time_ns: 0, op }).unwrap().seq
    }

    fn send(store: &mut MemStore, branch: BranchId, counter: u64, op: Op) -> Seq {
        send_in(store, branch, 7, counter, op)
    }

    fn create(name: &str) -> Op {
        Op::Create { parent: ROOT_INO, name: name.to_owned().into(), mode: 0o644 }
    }

    fn append(text: &str, offset: u64) -> Op {
        Op::Write { ino: 2, offset, data: text.to_owned().into() }
    }

    /// A parent that made a file and wrote to it, a fork cut after the first write
    /// with the second in flight, and each going its own way after.
    fn forked() -> MemStore {
        let mut store = MemStore::new();
        send(&mut store, BranchId::MAIN, 1, create("lines"));
        let cut = send(&mut store, BranchId::MAIN, 2, append("1\n", 0));
        send(&mut store, BranchId::MAIN, 3, append("2\n", 2));
        assert_eq!(store.branch(BranchId::MAIN, cut, "mch_fork").unwrap(), FORK);
        // The fork sends the write that was in flight again, then begins one of its own
        // in a session of its own.
        send(&mut store, FORK, 3, append("2\n", 2));
        send_in(&mut store, FORK, 9, 1, create("of-the-fork"));
        send(&mut store, BranchId::MAIN, 4, create("of-the-parent"));
        store
    }

    #[test]
    fn a_forked_volume_is_sound_and_its_fork_is_told() {
        let report = check(&forked()).unwrap();
        assert!(report.sound(), "{:?}", report.faults);
        assert_eq!(report.commits, 6);
        assert_eq!(report.branches[0], "branch 0 (main): tip 4, 4 of its own, 1 sessions");
        let fork = "branch 1 \"mch_fork\" from branch 0 at version 2: tip 4, 2 of its own, 2 sessions; \
                    1 of its own in sessions from before the cut, 1 of them also on its parent's side";
        assert_eq!(report.branches[1], fork);
        assert_eq!(report.forks, [Counted { branch: FORK, own: 2, carried: 1, both: 1 }]);
    }

    /// As the service leaves a volume: its name first, then the machines' branches.
    #[test]
    fn the_branch_that_holds_the_volumes_name_is_no_fork() {
        let name = 0xfeed_u128 << 64 | 7;
        let mut store = MemStore::new();
        let held = store.branch(BranchId::MAIN, 0, &format!("volume:{name:032x}")).unwrap();
        send(&mut store, BranchId::MAIN, 1, create("x"));
        let fork = store.branch(BranchId::MAIN, 1, "mch_fork").unwrap();
        send_in(&mut store, fork, 9, 1, create("of-the-fork"));
        let report = check(&store).unwrap();
        assert!(report.sound(), "{:?}", report.faults);
        assert_eq!((report.volume, report.commits, report.branches.len()), (Some(name), 2, 3));
        assert_eq!(report.branches[1], format!("branch 1 \"volume:{name:032x}\": holds the volume's name, and nothing else"));
        assert_eq!(report.forks, [Counted { branch: fork, own: 1, carried: 0, both: 0 }]);
        // A volume from before names had none, and is sound without.
        assert_eq!(check(&forked()).unwrap().volume, None);

        // Nobody is on that branch. Something committed there, or a second name, is a fault. It is
        // no machine's, so its number, which the fork used for another operation, is no fault more.
        send_in(&mut store, held, 9, 1, create("on the name's branch"));
        store.branch(BranchId::MAIN, 1, &format!("volume:{:032x}", name + 1)).unwrap();
        let said = check(&store).unwrap().faults;
        assert_eq!(said.len(), 3, "{said:?}");
        assert!(said[0].ends_with("is not an empty branch cut from the main one at its beginning"), "{said:?}");
        assert!(
            said[1].ends_with("is not an empty branch cut from the main one at its beginning") && said[2].ends_with("the volume has a name already"),
            "{said:?}"
        );
    }

    #[test]
    fn many_pages_are_read_whole() {
        let mut store = MemStore::new();
        for counter in 1..=(2 * PAGE as u64 + 10) {
            send(&mut store, BranchId::MAIN, counter, create(&counter.to_string()));
        }
        store.branch(BranchId::MAIN, PAGE as u64 + 5, "mch_fork").unwrap();
        let report = check(&store).unwrap();
        assert!(report.sound(), "{:?}", report.faults);
        assert_eq!(report.commits, 2 * PAGE as u64 + 10);
    }

    /// Faults far from the start: on the third page of the main branch, and in what a fork
    /// has from its parent beyond the first page.
    #[test]
    fn a_fault_on_a_later_page_is_found() {
        let (late, shared) = (2 * PAGE as u64 + 7, PAGE as u64 + 3);
        let mut store = MemStore::new();
        for counter in 1..=(2 * PAGE as u64 + 10) {
            send(&mut store, BranchId::MAIN, counter, create(&counter.to_string()));
        }
        store.branch(BranchId::MAIN, PAGE as u64 + 5, "mch_fork").unwrap();
        let lie = move |branch, mut records: Vec<Record>| {
            for record in &mut records {
                if branch == BranchId::MAIN && record.seq == late {
                    record.id.counter = 1;
                }
                if branch == FORK && record.seq == shared {
                    record.op = create("another");
                }
            }
            records
        };
        let said = check(&Lying(store, lie, |_: &mut Vec<BranchInfo>| {})).unwrap().faults;
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(
            said[0].starts_with("branch 0: operation 1 of session") && said[0].ends_with(&format!("is at version 1 and again at {late}")),
            "{said:?}"
        );
        assert_eq!(said[1], format!("branch 1 \"mch_fork\": version {shared} is not its parent's, though it was cut at {}", PAGE + 5));
    }

    fn faults(lie: impl Fn(BranchId, Vec<Record>) -> Vec<Record> + Send + Sync) -> Vec<String> {
        check(&Lying(forked(), lie, |_: &mut Vec<BranchInfo>| {})).unwrap().faults
    }

    /// The faults of a volume with a second fork, whose branches are told as `lie` leaves them.
    fn faults_of_branches(lie: impl Fn(&mut Vec<BranchInfo>) + Send + Sync) -> Vec<String> {
        let mut store = forked();
        store.branch(BranchId::MAIN, 3, "mch_other").unwrap();
        check(&Lying(store, |_, records| records, lie)).unwrap().faults
    }

    #[test]
    fn a_cut_that_its_parent_never_reached_is_found() {
        let said = faults_of_branches(|branches| branches[2].parent = Some(Version { branch: BranchId::MAIN, seq: 9 }));
        assert!(said.contains(&"branch 2 \"mch_other\": it was cut at version 9, and its parent's tip is 4".to_owned()), "{said:?}");
    }

    #[test]
    fn two_branches_of_one_machine_are_found() {
        let said = faults_of_branches(|branches| branches[2].key = branches[1].key.clone());
        assert_eq!(said, ["branch 2 \"mch_fork\": branch 1 has this key too"]);
    }

    #[test]
    fn a_branch_without_a_key_or_a_parent_is_found() {
        let said = faults_of_branches(|branches| branches[2].key = None);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].ends_with("only the main branch has neither"), "{said:?}");
        let said = faults_of_branches(|branches| branches[1].parent = Some(Version { branch: BranchId(2), seq: 1 }));
        assert!(said.contains(&"branch 1 \"mch_fork\": its parent is branch 2, which was not made before it".to_owned()), "{said:?}");
    }

    #[test]
    fn a_missing_version_is_found() {
        let said = faults(|branch, mut records| {
            if branch == BranchId::MAIN {
                records.retain(|record| record.seq != 3);
            }
            records
        });
        assert!(said.contains(&"branch 0: after version 2 comes version 4".to_owned()), "{said:?}");
    }

    #[test]
    fn an_operation_done_twice_is_found() {
        let said = faults(|branch, mut records| {
            for record in records.iter_mut().filter(|record| branch == FORK && record.seq == 4) {
                record.id = OpId { session: 7, counter: 2 };
            }
            records
        });
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].starts_with("branch 1 \"mch_fork\": operation 2 of session") && said[0].ends_with("is at version 2 and again at 4"),
            "{said:?}"
        );
    }

    #[test]
    fn a_fork_that_does_not_share_its_parents_past_is_found() {
        let said = faults(|branch, mut records| {
            for record in records.iter_mut().filter(|record| branch == FORK && record.seq == 2) {
                record.op = append("another\n", 0);
            }
            records
        });
        assert_eq!(said, ["branch 1 \"mch_fork\": version 2 is not its parent's, though it was cut at 2"]);
    }

    #[test]
    fn a_history_shorter_than_its_tip_is_found() {
        let said = faults(|branch, mut records| {
            if branch == FORK {
                records.retain(|record| record.seq < 4);
            }
            records
        });
        assert_eq!(said, ["branch 1 \"mch_fork\": its history ends at version 3, and its tip is 4"]);
    }

    /// A parent that made a file and wrote "tick" to it, cut there, then wrote "tick" three
    /// times more as operations 3, 4 and 5; and a fork that did those three again, the
    /// one at `odd` with `other` bytes.
    fn ticked(odd: u64, other: &str) -> MemStore {
        let mut store = MemStore::new();
        send(&mut store, BranchId::MAIN, 1, create("clock"));
        let cut = send(&mut store, BranchId::MAIN, 2, append("tick", 0));
        assert_eq!(store.branch(BranchId::MAIN, cut, "mch_fork").unwrap(), FORK);
        for counter in 3..=5 {
            let at = 4 * (counter - 2);
            send(&mut store, BranchId::MAIN, counter, append("tick", at));
            send(&mut store, FORK, counter, append(if counter == odd { other } else { "tick" }, at));
        }
        store
    }

    /// Would catch: a fork that does again what was under way, taken for a fault, or not counted.
    #[test]
    fn what_was_under_way_and_is_done_again_is_counted_and_sound() {
        let report = check(&ticked(4, "tick")).unwrap();
        assert!(report.sound(), "{:?}", report.faults);
        assert_eq!(report.forks, [Counted { branch: FORK, own: 3, carried: 3, both: 3 }]);
        let fork = "branch 1 \"mch_fork\" from branch 0 at version 2: tip 5, 3 of its own, 1 sessions; \
                    3 of its own in sessions from before the cut, 3 of them also on its parent's side";
        assert_eq!(report.branches[1], fork);
        assert_eq!(report.branches[0], "branch 0 (main): tip 5, 5 of its own, 1 sessions");
    }

    /// What is told of operation `counter` of `session` on branch `of`, at version `here`, when it was
    /// first seen at version `there` on branch `on` as another operation.
    fn two_operations(of: &str, counter: u64, session: u128, here: Seq, there: Seq, on: u64) -> String {
        format!(
            "{of}: operation {counter} of session {session:032x} is at version {here} here and first at version {there} on branch {on}, \
             and no one question could have given all its records up to this one: two memories used one number"
        )
    }

    /// Would catch: the two sides of a cut not compared, so that one number for two operations passes.
    #[test]
    fn two_operations_under_one_number_are_found() {
        let report = check(&ticked(4, "tock")).unwrap();
        assert!(!report.sound());
        assert_eq!(report.faults, [two_operations("branch 1 \"mch_fork\"", 4, 7, 4, 4, 0)]);
        assert_eq!(report.forks, [Counted { branch: FORK, own: 3, carried: 3, both: 3 }]);
    }

    /// Would catch: an id compared only with the parent's side of the cut, so that two forks of
    /// one point that used one number for two operations pass; or the two versions told swapped.
    #[test]
    fn two_forks_of_one_point_that_used_one_number_for_two_operations_are_found() {
        let mut store = MemStore::new();
        let cut = send(&mut store, BranchId::MAIN, 1, create("before"));
        let one = store.branch(BranchId::MAIN, cut, "mch_one").unwrap();
        let two = store.branch(BranchId::MAIN, cut, "mch_two").unwrap();
        send_in(&mut store, one, 8, 1, create("the first one's"));
        send_in(&mut store, two, 9, 1, create("the second one's own"));
        send_in(&mut store, two, 8, 1, create("the second one's"));
        let report = check(&store).unwrap();
        assert_eq!(report.faults, [two_operations("branch 2 \"mch_two\"", 1, 8, 3, 2, 1)]);
    }

    /// Would catch: an id compared only with the parent's side of the cut. The grandchild is cut
    /// in what its parent has from the main branch, and uses a number that the main branch used
    /// above its parent's cut, where its parent has nothing of the main branch.
    #[test]
    fn a_fork_of_a_fork_that_used_a_number_of_the_main_branch_for_another_operation_is_found() {
        let mut store = MemStore::new();
        let cut = send(&mut store, BranchId::MAIN, 1, create("before"));
        let middle = store.branch(BranchId::MAIN, cut, "mch_middle").unwrap();
        send(&mut store, BranchId::MAIN, 2, create("the main branch's"));
        send_in(&mut store, middle, 8, 1, create("the middle's"));
        let grandchild = store.branch(middle, cut, "mch_grandchild").unwrap();
        send_in(&mut store, grandchild, 9, 1, create("the grandchild's own"));
        send(&mut store, grandchild, 2, create("the grandchild's"));
        let report = check(&store).unwrap();
        assert_eq!(report.faults, [two_operations("branch 2 \"mch_grandchild\"", 2, 7, 3, 2, 0)]);
        // The counts are of the parent's side alone: the number is in an old session, and its parent never used it.
        assert_eq!(report.forks[1], Counted { branch: grandchild, own: 2, carried: 1, both: 0 });
    }

    /// Would catch: the print taken of an operation as it stands, so that an append that lands
    /// elsewhere when it is sent again is taken for another operation. The parent stopped at the
    /// capture with two appends under way, and each of its forks sent them again in another order.
    #[test]
    fn an_append_that_lands_elsewhere_on_two_branches_is_one_operation() {
        let mut store = MemStore::new();
        send(&mut store, BranchId::MAIN, 1, create("lines"));
        let cut = send(&mut store, BranchId::MAIN, 2, append("1\n", 0));
        let one = store.branch(BranchId::MAIN, cut, "mch_one").unwrap();
        let two = store.branch(BranchId::MAIN, cut, "mch_two").unwrap();
        send(&mut store, one, 3, append("a\n", 2));
        send(&mut store, one, 4, append("b\n", 4));
        send(&mut store, two, 4, append("b\n", 2));
        send(&mut store, two, 3, append("a\n", 4));
        let report = check(&store).unwrap();
        assert!(report.sound(), "{:?}", report.faults);
        let counted = |branch| Counted { branch, own: 2, carried: 2, both: 0 };
        assert_eq!(report.forks, [counted(one), counted(two)]);
    }

    /// Would catch: the parent's side of the cut read for one page only, so that what a fork does
    /// again of what its parent did far above the cut is not counted as on both sides; or the first
    /// record of each later page of the parent's side skipped.
    #[test]
    fn the_parents_side_is_read_beyond_its_first_page() {
        let mut store = MemStore::new();
        let cut = send(&mut store, BranchId::MAIN, 1, create("before"));
        store.branch(BranchId::MAIN, cut, "mch_fork").unwrap();
        // In a session that has nothing at or below the cut: on both sides, or not carried at all.
        for counter in 1..=PAGE as u64 + 5 {
            send_in(&mut store, BranchId::MAIN, 8, counter, create(&counter.to_string()));
        }
        // The first of the parent's second page above the cut, and one further on.
        for late in [PAGE as u64 + 1, PAGE as u64 + 3] {
            send_in(&mut store, FORK, 8, late, create(&late.to_string()));
        }
        let report = check(&store).unwrap();
        assert!(report.sound(), "{:?}", report.faults);
        assert_eq!(report.forks, [Counted { branch: FORK, own: 2, carried: 2, both: 2 }]);
    }

    /// Would catch: a fork told as cut more than a page above its parent's tip, whose second page
    /// asks the parent for versions above its tip: the store refuses, and the recount ends in an
    /// error instead of telling the fault it found.
    #[test]
    fn a_cut_more_than_a_page_above_its_parents_tip_is_told_and_the_recount_goes_on() {
        let mut store = MemStore::new();
        let cut = send(&mut store, BranchId::MAIN, 1, create("before"));
        store.branch(BranchId::MAIN, cut, "mch_fork").unwrap();
        for counter in 1..=2 * PAGE as u64 {
            send_in(&mut store, FORK, 9, counter, create(&counter.to_string()));
        }
        let told = PAGE as u64 + 10;
        let lie = move |branches: &mut Vec<BranchInfo>| branches[1].parent = Some(Version { branch: BranchId::MAIN, seq: told });
        let report = check(&Lying(store, |_, records| records, lie)).unwrap();
        assert_eq!(report.faults, [format!("branch 1 \"mch_fork\": it was cut at version {told}, and its parent's tip is 1")]);
        assert_eq!(report.forks, [Counted { branch: FORK, own: 2 * PAGE as u64 + 1 - told, carried: PAGE as u64 - 9, both: 0 }]);
    }

    /// Would catch: a session counted as old because it is anywhere in the history, not at or below the cut.
    #[test]
    fn a_fork_in_a_new_session_only_carries_nothing() {
        let mut store = MemStore::new();
        let cut = send(&mut store, BranchId::MAIN, 1, create("before"));
        store.branch(BranchId::MAIN, cut, "mch_fork").unwrap();
        send(&mut store, BranchId::MAIN, 2, create("the parent's"));
        send_in(&mut store, FORK, 9, 1, create("the fork's"));
        send_in(&mut store, FORK, 9, 2, create("the fork's too"));
        let report = check(&store).unwrap();
        assert!(report.sound(), "{:?}", report.faults);
        assert_eq!(report.forks, [Counted { branch: FORK, own: 2, carried: 0, both: 0 }]);
    }

    /// Would catch: a record carried only when its id is on the parent's side too.
    #[test]
    fn an_own_record_in_an_old_session_is_carried_though_the_parent_never_did_it() {
        let mut store = MemStore::new();
        let cut = send(&mut store, BranchId::MAIN, 1, create("before"));
        store.branch(BranchId::MAIN, cut, "mch_fork").unwrap();
        send_in(&mut store, BranchId::MAIN, 8, 1, create("the parent's"));
        send(&mut store, FORK, 2, create("under way"));
        let report = check(&store).unwrap();
        assert!(report.sound(), "{:?}", report.faults);
        assert_eq!(report.forks, [Counted { branch: FORK, own: 1, carried: 1, both: 0 }]);
    }

    /// Would catch: a record on both sides not carried because its session has nothing at or
    /// below the cut, as when a session's first operation was the one under way.
    #[test]
    fn a_record_on_both_sides_is_carried_though_its_session_is_new_at_the_cut() {
        let mut store = MemStore::new();
        let cut = send(&mut store, BranchId::MAIN, 1, create("before"));
        store.branch(BranchId::MAIN, cut, "mch_fork").unwrap();
        send_in(&mut store, BranchId::MAIN, 8, 1, create("under way"));
        send_in(&mut store, FORK, 8, 1, create("under way"));
        let report = check(&store).unwrap();
        assert!(report.sound(), "{:?}", report.faults);
        assert_eq!(report.forks, [Counted { branch: FORK, own: 1, carried: 1, both: 1 }]);
    }

    /// Would catch: the sessions of what a fork has from its parent counted as its own.
    #[test]
    fn sessions_are_counted_in_the_own_part_only() {
        let mut store = MemStore::new();
        send(&mut store, BranchId::MAIN, 1, create("one"));
        let cut = send_in(&mut store, BranchId::MAIN, 8, 1, create("two"));
        store.branch(BranchId::MAIN, cut, "mch_fork").unwrap();
        send_in(&mut store, FORK, 9, 1, create("three"));
        let report = check(&store).unwrap();
        assert!(report.sound(), "{:?}", report.faults);
        assert_eq!(report.branches[0], "branch 0 (main): tip 2, 2 of its own, 2 sessions");
        let fork = "branch 1 \"mch_fork\" from branch 0 at version 2: tip 3, 1 of its own, 1 sessions; \
                    0 of its own in sessions from before the cut, 0 of them also on its parent's side";
        assert_eq!(report.branches[1], fork);
    }

    /// Would catch: old sessions taken from the main branch alone, not from all a branch has
    /// at or below its cut, which here holds the middle's own record too.
    #[test]
    fn for_a_fork_of_a_fork_the_middles_session_is_old() {
        let mut store = MemStore::new();
        let cut = send(&mut store, BranchId::MAIN, 1, create("of the main branch"));
        store.branch(BranchId::MAIN, cut, "mch_middle").unwrap();
        let middle = send_in(&mut store, FORK, 8, 1, create("of the middle"));
        let grandchild = store.branch(FORK, middle, "mch_grandchild").unwrap();
        send_in(&mut store, grandchild, 8, 2, create("under way in the middle"));
        let report = check(&store).unwrap();
        assert!(report.sound(), "{:?}", report.faults);
        let counted = [Counted { branch: FORK, own: 1, carried: 0, both: 0 }, Counted { branch: grandchild, own: 1, carried: 1, both: 0 }];
        assert_eq!(report.forks, counted);
    }

    /// Would catch: the count of faults that are not told left out, or a line that is no fault counted.
    #[test]
    fn faults_beyond_those_told_are_counted() {
        let mut store = MemStore::new();
        let cut = send(&mut store, BranchId::MAIN, 1, create("before"));
        store.branch(BranchId::MAIN, cut, "mch_fork").unwrap();
        let many = MOST as u64 + 2;
        for counter in 2..2 + many {
            send(&mut store, BranchId::MAIN, counter, create(&format!("parent {counter}")));
            send(&mut store, FORK, counter, create(&format!("fork {counter}")));
        }
        let report = check(&store).unwrap();
        assert_eq!((report.faults.len(), report.untold, report.found()), (MOST, 2, many));
        assert!(!report.sound());
    }

    /// A log on disk, in a directory of its own that the test removes.
    fn on_disk(name: &str, fill: impl FnOnce(&mut LogStore)) -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!("fools-check-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("volume.log");
        fill(&mut LogStore::open(&path).unwrap());
        path
    }

    #[test]
    fn a_log_on_disk_is_read_and_found_sound() {
        let path = on_disk("sound", |store| {
            let request = |branch, counter, op| Request { branch, id: OpId { session: 7, counter }, time_ns: 0, op };
            store.commit(request(BranchId::MAIN, 1, create("lines"))).unwrap();
            let cut = store.commit(request(BranchId::MAIN, 2, append("1\n", 0))).unwrap().seq;
            store.commit(request(BranchId::MAIN, 3, append("2\n", 2))).unwrap();
            let fork = store.branch(BranchId::MAIN, cut, "mch_fork").unwrap();
            store.commit(request(fork, 3, append("2\n", 2))).unwrap();
            // Sent twice: the second is answered from the first, and the log holds one.
            assert!(store.commit(request(fork, 3, append("2\n", 2))).unwrap().duplicate);
        });
        assert!(run(&path).unwrap());
        let mut said = Vec::new();
        assert!(recount(&path, |line| said.push(line)).unwrap());
        let sound = "sound: 2 branches, 4 commits: the copy replays, the recount agrees with the store, \
                     and one question could have given all the records of each operation id in the volume";
        assert_eq!(said.last().map(String::as_str), Some(sound), "{said:#?}");
        // A torn end is no fault: it is what a copy taken in the middle of a write has.
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, &whole[..whole.len() - 3]).unwrap();
        assert!(run(&path).unwrap());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Would catch: a log that is not sound said to be, or the faults that are not told left out
    /// of what is said, from the count or from the lines.
    #[test]
    fn a_log_with_two_operations_under_one_id_is_not_sound() {
        let many = MOST as u64 + 2;
        let path = on_disk("collided", |store| {
            let request = |branch, counter, op| Request { branch, id: OpId { session: 7, counter }, time_ns: 0, op };
            let cut = store.commit(request(BranchId::MAIN, 1, create("before"))).unwrap().seq;
            let fork = store.branch(BranchId::MAIN, cut, "mch_fork").unwrap();
            // Two memories that used the same numbers, each for operations of its own.
            for counter in 2..2 + many {
                store.commit(request(BranchId::MAIN, counter, create(&format!("parent {counter}")))).unwrap();
                store.commit(request(fork, counter, create(&format!("fork {counter}")))).unwrap();
            }
        });
        assert!(!run(&path).unwrap());
        let mut said = Vec::new();
        assert!(!recount(&path, |line| said.push(line)).unwrap());
        let fault = format!("FAULT {}", two_operations("branch 1 \"mch_fork\"", 2, 7, 2, 2, 0));
        assert!(said.contains(&fault), "{said:#?}");
        assert_eq!(said.iter().filter(|line| line.starts_with("FAULT ")).count(), MOST, "{said:#?}");
        assert!(said.contains(&format!("and 2 faults more, not told: at most {MOST} are told of one branch")), "{said:#?}");
        assert_eq!(said.last(), Some(&format!("NOT SOUND: {many} faults")), "{said:#?}");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_log_that_is_served_or_is_not_there_is_not_read() {
        let path = on_disk("served", |_| {});
        let served = LogStore::open(&path).unwrap();
        assert!(run(&path).unwrap_err().to_string().contains("is being served"));
        drop(served);
        let missing = path.with_file_name("another.log");
        assert!(run(&missing).unwrap_err().to_string().contains("there is no log"));
        assert!(!missing.exists(), "asking of a log that is not there made one");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Would catch: the store writing its header into a file it was only asked about, which
    /// it then calls an empty log, and sound.
    #[test]
    fn a_file_without_a_whole_header_is_refused_and_left_as_it_is() {
        let directory = on_disk("short", |_| {}).parent().unwrap().to_owned();
        // Empty; the start of a header, as a copy of a log whose making was cut short has; zeros.
        for (name, bytes) in [("empty", &b""[..]), ("five", &b"FOOLS"[..]), ("zeros", &[0; HEADER][..])] {
            let path = directory.join(name);
            std::fs::write(&path, bytes).unwrap();
            let refused = run(&path).unwrap_err().to_string();
            assert!(refused.contains("is not a whole log"), "{name}: {refused}");
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "{name}");
        }
        std::fs::remove_dir_all(&directory).unwrap();
    }

    /// Two forks of one point after a file of ten bytes. The second makes it fifteen bytes long in
    /// a session of its own; then each does operation 1 of session 8 at its time: `one` on the
    /// first, `other` on the second. Also the versions they are at.
    fn two_forks(one: (Op, i64), other: (Op, i64)) -> (MemStore, [Version; 2]) {
        let mut store = MemStore::new();
        send(&mut store, BranchId::MAIN, 1, create("lines"));
        let cut = send(&mut store, BranchId::MAIN, 2, append("0123456789", 0));
        let first = store.branch(BranchId::MAIN, cut, "mch_one").unwrap();
        let second = store.branch(BranchId::MAIN, cut, "mch_two").unwrap();
        send_in(&mut store, second, 9, 1, append("abcde", 10));
        let at = [(first, one), (second, other)].map(|(branch, (op, time_ns))| {
            let seq = store.commit(Request { branch, id: OpId { session: 8, counter: 1 }, time_ns, op }).unwrap().seq;
            Version { branch, seq }
        });
        (store, at)
    }

    /// What is told of [`two_forks`] when its two records under one number are two operations.
    fn twice() -> Vec<String> {
        vec![two_operations("branch 2 \"mch_two\"", 1, 8, 4, 3, 1)]
    }

    /// Would catch: the offset of a write left out of what is compared, so that two writes at two
    /// offsets, neither its file's end, pass as one operation; or an append on one side taken for
    /// one operation with a write at any offset on the other.
    #[test]
    fn a_write_under_one_number_is_one_operation_only_at_one_offset_or_at_the_end_on_both_sides() {
        // The file ends at 10 on the first fork and at 15 on the second.
        for (one, other) in [(3, 7), (10, 7)] {
            let (store, _) = two_forks((append("x", one), 0), (append("x", other), 0));
            assert_eq!(check(&store).unwrap().faults, twice(), "{one} {other}");
        }
        // One offset named on both sides, the end of one side's file or of neither; an append on both.
        for (one, other) in [(3, 3), (10, 10), (10, 15)] {
            let (store, _) = two_forks((append("x", one), 0), (append("x", other), 0));
            let report = check(&store).unwrap();
            assert!(report.sound(), "{one} {other}: {:?}", report.faults);
        }
    }

    /// Would catch: the times of a setattr left out of what is compared, so that two times the
    /// machine named, or times on one side and none on the other, pass as one operation.
    #[test]
    fn a_setattr_under_one_number_with_other_times_named_or_none_is_two_operations() {
        let set = |mode, atime_ns, mtime_ns| Op::SetAttr { ino: 2, mode, atime_ns, mtime_ns };
        let two = [(set(None, Some(1000), None), set(None, Some(2000), None)), (set(Some(0o600), None, None), set(Some(0o600), Some(50), Some(50)))];
        for (one, other) in two {
            let (store, _) = two_forks((one.clone(), 50), (other.clone(), 50));
            assert_eq!(check(&store).unwrap().faults, twice(), "{one:?} {other:?}");
        }
        // One time named on both sides, in records of other times.
        let (store, _) = two_forks((set(None, Some(1000), None), 50), (set(None, Some(1000), None), 60));
        assert!(check(&store).unwrap().sound());
    }

    /// Would catch: a time taken for "now" when it is its record's own on one side only, so that
    /// "now" on one side and another time the machine named on the other pass as one operation.
    #[test]
    fn now_on_one_side_and_another_time_named_on_the_other_are_two_operations() {
        let set = |atime_ns| Op::SetAttr { ino: 2, mode: None, atime_ns: Some(atime_ns), mtime_ns: None };
        let (store, _) = two_forks((set(50), 50), (set(2000), 60));
        assert_eq!(check(&store).unwrap().faults, twice());
        // "Now" on both sides, at two times, is one operation.
        let (store, _) = two_forks((set(50), 50), (set(60), 60));
        assert!(check(&store).unwrap().sound());
    }

    /// What the recount and [`alike`] say of operation 1 of session 8 on [`two_forks`], told as
    /// `one` on the first and as `other` on the second, where the store holds a `Noop` at the times 1 and 2.
    fn told(one: Op, other: Op) -> (bool, bool) {
        let (store, at) = two_forks((Op::Noop, 1), (Op::Noop, 2));
        let tell = [(at[0], one), (at[1], other)];
        let lie = move |branch, mut records: Vec<Record>| {
            for record in &mut records {
                if let Some((_, op)) = tell.iter().find(|(at, _)| *at == Version { branch, seq: record.seq }) {
                    record.op = op.clone();
                }
            }
            records
        };
        let store = Lying(store, lie, |_: &mut Vec<BranchInfo>| {});
        let [one, other] = at.map(|at| (at.branch, store.tail(at.branch, at.seq - 1, 1).unwrap().remove(0)));
        (check(&store).unwrap().sound(), alike(&store, (one.0, &one.1), (other.0, &other.1)))
    }

    /// Would catch: the print of an operation that keeps what the host fills in, or that leaves out
    /// something else: a truncate's size, the kind of an rmdir, the new name of a rename; or a rule
    /// for what the host fills in that takes two questions for one. Each pair goes through the print,
    /// the recount and [`alike`], so that a print built otherwise is caught too.
    #[test]
    fn what_the_host_fills_in_does_not_make_two_operations_of_one() {
        let set = |mode, atime_ns, mtime_ns| Op::SetAttr { ino: 2, mode, atime_ns, mtime_ns };
        let truncate = |size| Op::Truncate { ino: 2, size };
        let rename = |new_name: &str| Op::Rename { parent: ROOT_INO, name: "a".into(), new_parent: ROOT_INO, new_name: new_name.to_owned().into() };
        let (rmdir, unlink) = (Op::Rmdir { parent: ROOT_INO, name: "a".into() }, Op::Unlink { parent: ROOT_INO, name: "a".into() });
        let mkdir = Op::Mkdir { parent: ROOT_INO, name: "a".into(), mode: 0o644 };
        // The file ends at 10 on the first fork and at 15 on the second, whose records are at the times 1 and 2.
        let one = [
            (append("x", 10), append("x", 15)),
            (append("x", 7), append("x", 7)),
            (set(None, Some(1), Some(1)), set(None, Some(2), Some(2))),
            (set(Some(0o600), Some(5), Some(1)), set(Some(0o600), Some(5), Some(2))),
            (truncate(1), truncate(1)),
            (rmdir.clone(), rmdir.clone()),
            (rename("b"), rename("b")),
        ];
        for (op, other) in one {
            assert_eq!(print(&op), print(&other), "{op:?} {other:?}");
            assert_eq!(told(op.clone(), other.clone()), (true, true), "{op:?} {other:?}");
        }
        // The rest differs.
        let two = [
            (append("x", 7), append("y", 7)),
            (append("x", 7), Op::Write { ino: 3, offset: 7, data: "x".into() }),
            (set(Some(0o600), None, None), set(Some(0o644), None, None)),
            (truncate(1), truncate(2)),
            (rmdir, unlink),
            (rename("b"), rename("c")),
            (create("a"), create("b")),
            (create("a"), mkdir),
        ];
        for (op, other) in two {
            assert_ne!(print(&op), print(&other), "{op:?} {other:?}");
            assert_eq!(told(op.clone(), other.clone()), (false, false), "{op:?} {other:?}");
        }
        // Only what the host may fill in differs, and one question could not have given both.
        let filled = [
            (append("x", 3), append("x", 7)),
            (append("x", 10), append("x", 7)),
            (set(None, Some(1000), None), set(None, Some(2000), None)),
            (set(None, Some(1), None), set(None, Some(1000), None)),
            (set(None, None, Some(1)), set(None, None, None)),
            (set(None, None, None), set(None, None, Some(2))),
            // Each beyond its own end, which is no end; each of the other's time, which is not its own.
            (append("x", 12), append("x", 20)),
            (set(None, Some(2), None), set(None, Some(1), None)),
        ];
        for (op, other) in filled {
            assert_eq!(print(&op), print(&other), "{op:?} {other:?}");
            assert_eq!(told(op.clone(), other.clone()), (false, false), "{op:?} {other:?}");
        }
    }

    /// Would catch: a history that goes on beyond the tip it was told passed, or what is beyond counted.
    #[test]
    fn a_history_that_goes_on_beyond_its_tip_is_found() {
        // The store gives a record after the main branch's tip.
        let said = faults(|branch, mut records| {
            if branch == BranchId::MAIN && records.last().is_some_and(|record| record.seq == 4) {
                let more = Record { seq: 5, id: OpId { session: 7, counter: 5 }, time_ns: 0, op: create("more"), result: OpResult::Created(9) };
                records.push(more);
            }
            records
        });
        assert_eq!(said, ["branch 0: its history goes on beyond its tip 4: it has version 5"]);
        // Its list of branches tells a tip below the last record.
        let report = check(&Lying(forked(), |_, records| records, |branches: &mut Vec<BranchInfo>| branches[0].tip = 3)).unwrap();
        let two = "branch 0: the list of branches tells its tip as 3, and the store, asked for it, as 4";
        assert_eq!(report.faults, [two, "branch 0: its history goes on beyond its tip 3: it has version 4"]);
        assert_eq!((report.commits, report.branches[0].as_str()), (3 + 2, "branch 0 (main): tip 3, 3 of its own, 1 sessions"));
    }

    /// Would catch: a branch, or a parent, that the store does not know ending the recount in the
    /// store's error, so that the faults it found are lost; or the store's refusal not told.
    #[test]
    fn a_branch_or_a_parent_the_store_does_not_know_is_told_and_the_recount_goes_on() {
        let checked = |lie: fn(&mut Vec<BranchInfo>)| check(&Lying(forked(), |_, records| records, lie)).unwrap();
        let of = "branch 9 \"mch_fork\"";
        let report = checked(|branches| branches[1].id = BranchId(9));
        assert_eq!(report.faults, [format!("{of}: it is number 1 of the branches"), format!("{of}: the store will not read it: no such branch: 9")]);
        // The main branch is read whole, and nothing of the other.
        assert_eq!(report.commits, 4);
        let report = checked(|branches| {
            branches[1].id = BranchId(9);
            branches[1].parent = Some(Version { branch: BranchId(8), seq: 2 });
        });
        let unknown = [
            format!("{of}: it is number 1 of the branches"),
            format!("{of}: the store will not read its parent, branch 8: no such branch: 8"),
            format!("{of}: the store will not read it: no such branch: 9"),
        ];
        assert_eq!(report.faults, unknown);
        // A branch after the one the store does not know is read and checked.
        let said = faults_of_branches(|branches| {
            branches[1].id = BranchId(9);
            branches[2].key = branches[1].key.clone();
        });
        assert_eq!(said.len(), 3, "{said:?}");
        assert_eq!(said[2], "branch 2 \"mch_fork\": branch 9 has this key too", "{said:?}");
    }

    /// Would catch: the records counted from the tip told, which overflows when a store tells a tip
    /// of the largest number there is.
    #[test]
    fn a_tip_of_the_largest_number_overflows_nothing() {
        let lie = |branches: &mut Vec<BranchInfo>| branches.iter_mut().for_each(|branch| branch.tip = u64::MAX);
        let report = check(&Lying(forked(), |_, records| records, lie)).unwrap();
        let two = |of: &str| format!("{of}: the list of branches tells its tip as {}, and the store, asked for it, as 4", u64::MAX);
        assert_eq!(report.faults, [two("branch 0"), two("branch 1 \"mch_fork\"")]);
        assert_eq!(report.commits, 6);
    }

    /// Would catch: what a fork has from its parent compared by operation only, so that a record
    /// at or below the cut told with another time, or with another id, passes.
    #[test]
    fn a_record_below_the_cut_with_another_time_or_id_is_not_its_parents() {
        let lies: [fn(&mut Record); 2] = [|record| record.time_ns = 1, |record| record.id = OpId { session: 9, counter: 99 }];
        for lie in lies {
            let said = faults(move |branch, mut records| {
                for record in records.iter_mut().filter(|record| branch == FORK && record.seq == 2) {
                    lie(record);
                }
                records
            });
            assert_eq!(said, ["branch 1 \"mch_fork\": version 2 is not its parent's, though it was cut at 2"]);
        }
    }

    /// Would catch: a branch told as its own parent taken for one made before it.
    #[test]
    fn a_branch_told_as_its_own_parent_is_found() {
        let said = faults_of_branches(|branches| branches[1].parent = Some(Version { branch: BranchId(1), seq: 1 }));
        assert!(said.contains(&"branch 1 \"mch_fork\": its parent is branch 1, which was not made before it".to_owned()), "{said:?}");
    }

    /// Would catch: the last record of each page not compared with the parent's.
    #[test]
    fn the_last_record_of_a_page_is_compared_with_the_parents() {
        let mut store = MemStore::new();
        for counter in 1..=PAGE as u64 + 2 {
            send(&mut store, BranchId::MAIN, counter, create(&counter.to_string()));
        }
        store.branch(BranchId::MAIN, PAGE as u64 + 2, "mch_fork").unwrap();
        let lie = |branch, mut records: Vec<Record>| {
            for record in records.iter_mut().filter(|record| branch == FORK && record.seq == PAGE as u64) {
                record.op = create("another");
            }
            records
        };
        let said = check(&Lying(store, lie, |_: &mut Vec<BranchInfo>| {})).unwrap().faults;
        assert_eq!(said, [format!("branch 1 \"mch_fork\": version {PAGE} is not its parent's, though it was cut at {}", PAGE + 2)]);
    }
}
