//! The one thread that writes to the store. It takes whatever waits, commits it
//! as one batch with one sync, and answers; while it syncs the next batch
//! gathers, so many machines share a sync.
//!
//! It also keeps which connection speaks for each machine: the newest that said
//! hello. A machine has one daemon, and a daemon one connection at a time. Hellos
//! and operations come through one queue and are looked at in its order, so a
//! hello takes effect exactly between the operations around it: once it is
//! answered, nothing that an older connection of the machine sent can commit any
//! more. The store cannot do this: it keeps no trace of an operation it refused,
//! so a late copy of one would be executed after its caller was told it failed.
//!
//! It gives out the sessions. A session is one run of one memory: a daemon asks
//! for one when it has none, and again whenever its memory was carried on from a
//! point, because the copy has everything the original has, its random numbers
//! included, and only someone outside can tell the two apart.
//!
//! And it decides at each hello which branch a machine is on. That rests on what
//! the worker says of who calls, on what the memory says it was, and on the
//! volume's record of branches, whose keys are machine ids. So a fork is known as
//! one also by a host that has never met its parent. Which connections there
//! were is not in the log and need not be: a hello that an older connection left
//! behind cannot outlive the service, since its connection cannot.
//!
//! Last, it holds a branch still while a fleet is captured, and puts the copies of
//! a fleet's machines on one branch. virtax captures one machine at a time. So
//! that the captures of several are one cut all the same, nothing is committed on
//! their branch from the first capture's hello to the last, and each daemon's
//! hello in that time is answered with the cut: the version the branch stands at,
//! and a token. The copies say it back.
//!
//! Three things do three jobs there. That every copy has seen exactly the cut's
//! version makes the cut a consistent one: that version was in the log before any
//! of them was captured, so nothing up to it was begun after a capture, and none
//! knows anything later. Only that is checked when a copy is placed, and only that
//! is needed. The token says which captures were meant to be one fleet. And the
//! hold makes it likely that all of them see the same version; where it fails,
//! because it ran out, the service was started again or a capture came late, that
//! copy gets a branch of its own as any fork does. A fleet may come out split. It
//! does not come out with a copy that knows what its universe does not have.
//! The hold is in no log: a service started again holds nothing.

use crate::fleet::{Member, Universe, FLEET, MEMBER};
use crate::log::{log, wall};
use crate::volume::{refused, tip, NAMED};
use fools_proto::wire::{Attached, Cut, Fill, Refusal, Reply, Was, Who, MAX_HOLD_MS};
use fools_store::{BranchId, BranchInfo, Committed, Ino, LogStore, Op, OpId, OpResult, Request, Seq, Store, Version, MAX_BATCH_BYTES, MAX_KEY};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, RwLock};

/// The most jobs in one batch.
const MOST: usize = 512;

/// An answer and the version it speaks of.
pub type Said = (Seq, Result<Reply, Refusal>);

/// A hello, and what the server knows of who said it.
#[derive(Debug, Clone)]
pub struct Greeting {
    /// The connection. Counted up as connections are accepted, so of two of one
    /// daemon the higher is the newer.
    pub conn: u64,
    /// The mark the hello was asked under.
    pub mark: u64,
    /// The machine the worker says has the caller's address.
    pub who: Who,
    pub session: Option<u128>,
    pub seen: Seq,
    pub was: Option<Was>,
    /// The cut its memory was told of, see [`Cut`].
    pub held: Option<Cut>,
}

pub enum Job {
    Hello {
        greeting: Greeting,
        answer: oneshot::Sender<Said>,
    },
    Commit {
        conn: u64,
        counter: u64,
        op: Op,
        fill: Fill,
        answer: oneshot::Sender<Said>,
    },
    /// The connection has ended, and commits no more. A hold it asked for is over.
    Gone {
        conn: u64,
    },
    /// Holds still the branch of the machine `who`, for the captures of `machines`.
    Hold {
        conn: u64,
        who: Who,
        machines: Vec<String>,
        for_ms: u32,
        answer: oneshot::Sender<Said>,
    },
    /// Ends the hold the connection asked for.
    Release {
        conn: u64,
        answer: oneshot::Sender<Said>,
    },
}

impl Job {
    /// The file whose size it may change.
    fn resizes(&self) -> Option<Ino> {
        match self {
            Self::Commit { op: Op::Write { ino, .. } | Op::Truncate { ino, .. }, .. } => Some(*ino),
            _ => None,
        }
    }

    /// Whether it is an append to a file whose end depends on the jobs of `round`.
    fn must_follow(&self, round: &[Job]) -> bool {
        matches!(self, Self::Commit { fill: Fill { end: true, .. }, .. }) && round.iter().any(|job| job.resizes() == self.resizes())
    }

    /// Whether it must be the first of its round. A hold is: the version it holds the branch at
    /// is the branch's tip as the round begins, and every operation let in before the hold is
    /// done by then. Inside a round those are only gathered, and committed after it: they would
    /// land above the cut, every member would be told a later version than the cut's, and no
    /// copy would be put with its fleet.
    fn begins_a_round(&self) -> bool {
        matches!(self, Self::Hold { .. })
    }

    /// What the store counts it as, see `MAX_BATCH_BYTES`.
    fn size(&self) -> usize {
        match self {
            Self::Commit { op: Op::Write { data, .. }, .. } => data.len() + 1024,
            _ => 1024,
        }
    }
}

/// What a connection's hello was answered: its session, and its machine's branch.
#[derive(Clone, Copy)]
struct Speaker {
    session: u128,
    branch: BranchId,
}

/// A branch and where it was cut; the main branch was cut nowhere.
type Place = (BranchId, Option<Version>);

/// A branch held still.
struct Hold {
    /// The connection that asked for it, and whose end ends it.
    conn: u64,
    cut: Cut,
    /// From when on it is in force no more. It is kept until it is released, to say what became of it.
    until: Instant,
    /// The machines to be captured.
    invited: Vec<String>,
    /// Those of them whose daemon was told of the cut, each with the connection that was told.
    /// A daemon keeps a connection only once it has kept what the hello on it was answered: so
    /// one whose connection has ended since is told of no more, as its memory may not have the cut.
    told: Vec<(String, u64)>,
}

impl Hold {
    fn told(self) -> Vec<String> {
        self.told.into_iter().map(|(machine, _)| machine).collect()
    }
}

/// For so long after a hold of a branch has ended, no other hold of it begins: the operations
/// that waited are done first. A daemon asks again every 25 ms, see `fools-guest`.
const REST: Duration = Duration::from_secs(1);

pub struct Committer {
    store: Arc<RwLock<LogStore>>,
    batches: Arc<AtomicU64>,
    /// The volume's own name, see `Volume::open`.
    volume: u128,
    /// The next session to give out. They are counted on from a number drawn as the
    /// service started, so none is given twice, by this run or by another.
    next: u128,
    /// The branches made for forks, by the machine each was made for: the volume's record.
    branches: HashMap<String, (BranchId, Version)>,
    /// The newest connection that said hello in each machine. Kept when it ends: a hello of
    /// an older one may still be on its way.
    newest: HashMap<String, u64>,
    /// The connections that may commit: each machine's newest, until it ends.
    speaking: HashMap<u64, Speaker>,
    /// The branch that holds the volume's name: members' marks are cut from it.
    named: Option<BranchId>,
    /// The universes the volume's record has, and where each was cut.
    universes: HashMap<Universe, (BranchId, Version)>,
    /// The machines whose memory has a copy in each universe: one copy of each at most.
    taken: HashSet<(Universe, String)>,
    /// The branches held still, or that were until their time ran out. In no log.
    holds: HashMap<BranchId, Hold>,
    /// Until when a branch whose hold was ended is not held again, see [`REST`].
    rests: HashMap<BranchId, Instant>,
    /// Branching switched off, for the baseline: see `flags::Config`.
    plain: bool,
    /// The time of the round at hand: a hold is in force for all of a round or for none of it.
    now: Instant,
}

/// An operation in the batch, waiting to be told what became of it.
struct Waiting {
    branch: BranchId,
    /// The inode whose attributes the answer holds, if it is not the one made.
    changes: Option<Ino>,
    /// As the machine sent it, to know a repetition from another operation under its number.
    id: OpId,
    asked: Op,
    fill: Fill,
    answer: oneshot::Sender<Said>,
}

impl Committer {
    /// `branches` are all that the store has, `volume` is its name, and `first` the first session to give out.
    pub fn new(store: Arc<RwLock<LogStore>>, batches: Arc<AtomicU64>, branches: Vec<BranchInfo>, volume: u128, first: u128) -> Self {
        let (mut machines, mut universes, mut members, mut named) = (HashMap::new(), HashMap::new(), Vec::new(), None);
        for branch in branches {
            let (Some(key), Some(parent)) = (branch.key, branch.parent) else { continue };
            if key.starts_with(NAMED) {
                // The branch that holds the volume's name is no machine's.
                named = Some(branch.id);
            } else if let Some(universe) = Universe::of(&key) {
                universes.insert(universe, (branch.id, parent));
            } else if let Some(member) = Member::of(&key) {
                members.push(member);
            } else if key.starts_with(FLEET) || key.starts_with(MEMBER) {
                log!("branch {} has the key {key:?}, which names no universe and no member: it is nobody's", branch.id.0);
            } else {
                machines.insert(key, (branch.id, parent));
            }
        }
        // A member is on its universe's branch, which was cut where the universe was.
        let mut taken = HashSet::new();
        for Member { universe, parent, machine } in members {
            match universes.get(&universe) {
                Some(place) => {
                    machines.insert(machine, *place);
                    taken.insert((universe, parent));
                }
                None => log!("machine {machine} is marked a member of {}, and the volume has no such universe", universe.key()),
            }
        }
        let (newest, speaking, holds) = Default::default();
        Self {
            store,
            batches,
            volume,
            next: first,
            branches: machines,
            newest,
            speaking,
            named,
            universes,
            taken,
            holds,
            rests: HashMap::new(),
            plain: false,
            now: Instant::now(),
        }
    }

    /// With `plain`, every machine is given the main branch. See `flags::Config`.
    pub fn plain(mut self, plain: bool) -> Self {
        self.plain = plain;
        self
    }

    /// Until every sender of jobs is gone.
    pub fn run(mut self, mut jobs: mpsc::Receiver<Job>) {
        let mut left_over = None;
        while let Some(first) = left_over.take().or_else(|| jobs.blocking_recv()) {
            let mut size = first.size();
            let mut round = vec![first];
            while round.len() < MOST {
                let Ok(next) = jobs.try_recv() else { break };
                size += next.size();
                if size > MAX_BATCH_BYTES || next.must_follow(&round) || next.begins_a_round() {
                    left_over = Some(next);
                    break;
                }
                round.push(next);
            }
            self.round(round);
        }
    }

    fn round(&mut self, jobs: Vec<Job>) {
        let (mut requests, mut waiting, mut hellos) = (Vec::new(), Vec::new(), Vec::new());
        // Not the async runtime's thread: it may wait here, and sync below.
        let shared = Arc::clone(&self.store);
        let mut store = shared.blocking_write();
        self.now = Instant::now();
        for job in jobs {
            match job {
                Job::Hello { greeting, answer } => {
                    // A branch it makes is cut at a version some answer has told, so from before this batch.
                    hellos.push((self.attach(&mut store, greeting), answer));
                }
                Job::Commit { conn, counter, op, fill, answer } => {
                    // Only the connection its machine's newest hello came on may commit.
                    let Some(&Speaker { session, branch }) = self.speaking.get(&conn) else {
                        let _ = answer.send((0, Err(Refusal::Fenced)));
                        continue;
                    };
                    // Nothing is done on a branch that is held still, and the caller asks again.
                    if let Some(hold) = self.in_force(branch) {
                        let _ = answer.send((hold.cut.at, Err(Refusal::Held)));
                        continue;
                    }
                    let changes = match op {
                        Op::Truncate { ino, .. } | Op::SetAttr { ino, .. } => Some(ino),
                        _ => None,
                    };
                    let time_ns = wall() as i64;
                    let id = OpId { session, counter };
                    waiting.push(Waiting { branch, changes, id, asked: op.clone(), fill, answer });
                    let at = Version { branch, seq: tip(&store, branch) };
                    requests.push(Request { branch, id, time_ns, op: filled(op, fill, time_ns, &store, at) });
                }
                Job::Gone { conn } => {
                    self.speaking.remove(&conn);
                    for hold in self.holds.values_mut() {
                        hold.told.retain(|(_, told)| *told != conn);
                    }
                    if let Some(hold) = self.release(conn) {
                        log!("the hold {:032x} ended with its connection {conn}", hold.cut.token);
                    }
                }
                Job::Hold { conn, who, machines, for_ms, answer } => {
                    // The first of its round, see `Job::begins_a_round`: nothing waits to be committed.
                    let _ = answer.send(self.hold(&store, conn, &who, machines, for_ms));
                }
                Job::Release { conn, answer } => {
                    let said = match self.release(conn) {
                        Some(hold) => {
                            let intact = self.now < hold.until;
                            let (token, at) = (hold.cut.token, hold.cut.at);
                            let invited = hold.invited.clone();
                            let told = hold.told();
                            log!("the hold {token:032x} at {at} is released, intact={intact}: told of it were {told:?} of {invited:?}");
                            (at, Ok(Reply::Released { intact, told }))
                        }
                        // Only a connection that was given a hold asks so: its time ran out, and
                        // another has held the branch since.
                        None => (0, Ok(Reply::Released { intact: false, told: Vec::new() })),
                    };
                    let _ = answer.send(said);
                }
            }
        }
        let mut answers = Vec::with_capacity(waiting.len() + hellos.len());
        if !requests.is_empty() {
            answers.extend(self.commit(&mut store, requests, waiting));
        }
        // After the batch: an operation let in before the hello must be done when it is answered.
        for (attached, answer) in hellos {
            let seq = attached.as_ref().map_or(0, |attached| tip(&store, attached.branch));
            answers.push((answer, (seq, attached.map(Reply::Hello))));
        }
        drop(store);
        for (answer, said) in answers {
            // A caller that left meanwhile asks again on its next connection.
            let _ = answer.send(said);
        }
    }

    fn commit(&self, store: &mut LogStore, requests: Vec<Request>, waiting: Vec<Waiting>) -> Vec<(oneshot::Sender<Said>, Said)> {
        // The newest version as each operation was tried: a refusal is an answer from there.
        let mut tips: HashMap<BranchId, Seq> = waiting.iter().map(|one| (one.branch, tip(store, one.branch))).collect();
        self.batches.fetch_add(1, Ordering::Relaxed);
        let results = match store.commit_batch(requests) {
            Ok(results) => results,
            Err(error) => {
                log!("a batch of {} operations FAILED: {error}", waiting.len());
                return waiting.into_iter().map(|one| (one.answer, (tips[&one.branch], Err(refused(&error))))).collect();
            }
        };
        let answered = waiting.into_iter().zip(results).map(|(one, result)| {
            let said = match result {
                Ok(Committed { seq, duplicate: true, .. }) if !repeats(store, seq, &one) => {
                    log!("{:?} on branch {} at {seq} was ANOTHER operation: two memories share a session", one.id, one.branch.0);
                    (0, Err(Refusal::Collision))
                }
                Ok(Committed { seq, result, duplicate }) => {
                    let newest = tips.entry(one.branch).or_default();
                    *newest = seq.max(*newest);
                    let ino = match result {
                        OpResult::Created(ino) => Some(ino),
                        _ => one.changes,
                    };
                    let attr = ino.and_then(|ino| store.getattr(Version { branch: one.branch, seq }, ino).ok());
                    (seq, Ok(Reply::Committed { result, duplicate, attr }))
                }
                Err(error) => (tips[&one.branch], Err(refused(&error))),
            };
            (one.answer, said)
        });
        answered.collect()
    }

    /// The hold on a branch, if it is in force in this round.
    fn in_force(&self, branch: BranchId) -> Option<&Hold> {
        self.holds.get(&branch).filter(|hold| self.now < hold.until)
    }

    /// Ends the hold the connection `conn` asked for, and gives it. The branch rests from then,
    /// or from when the hold's time ran out.
    fn release(&mut self, conn: u64) -> Option<Hold> {
        let branch = *self.holds.iter().find(|(_, hold)| hold.conn == conn)?.0;
        let hold = self.holds.remove(&branch)?;
        self.rests.insert(branch, self.now.min(hold.until) + REST);
        Some(hold)
    }

    /// Holds still the branch the machine `who` is on. Which that is its daemon's connection
    /// says, the one that may commit: the volume's record alone gives the main branch to a
    /// fork whose first hello is still to come, and the wrong branch would be held.
    fn hold(&mut self, store: &LogStore, conn: u64, who: &Who, machines: Vec<String>, for_ms: u32) -> Said {
        let no = |errno, why: &str| (0, Err(Refusal::Volume { errno, why: why.into() }));
        let speaker = self.newest.get(&who.id).and_then(|newest| self.speaking.get(newest));
        let Some(&Speaker { branch, .. }) = speaker else {
            return no(libc::ENOTCONN, "this machine's daemon has no connection to the volume: there is no branch to hold");
        };
        if machines.is_empty() {
            return no(libc::EINVAL, "a hold names the machines that will be captured");
        }
        if self.in_force(branch).is_some() {
            return no(libc::EBUSY, "the branch is held already");
        }
        let rests = self.holds.get(&branch).map(|hold| hold.until + REST).or(self.rests.get(&branch).copied());
        if rests.is_some_and(|until| self.now < until) {
            return no(libc::EBUSY, "the branch was held a moment ago: what waited is done first");
        }
        self.rests.remove(&branch);
        if self.holds.values().any(|hold| hold.conn == conn) {
            return no(libc::EINVAL, "this connection holds a branch already");
        }
        let cut = Cut { token: self.issue(), at: tip(store, branch) };
        let until = self.now + Duration::from_millis(for_ms.min(MAX_HOLD_MS).into());
        log!(
            "machine {} holds branch {} at {} for {for_ms} ms, token {:032x}, for the captures of {machines:?}",
            who.id,
            branch.0,
            cut.at,
            cut.token
        );
        // One whose time ran out and that was never released is replaced, and forgotten.
        self.holds.insert(branch, Hold { conn, cut, until, invited: machines, told: Vec::new() });
        (cut.at, Ok(Reply::Held { token: cut.token, branch }))
    }

    /// Finds the machine's branch, gives the memory a session if it asks for one, and lets
    /// this connection alone speak for the machine.
    fn attach(&mut self, store: &mut LogStore, greeting: Greeting) -> Result<Attached, Refusal> {
        let Greeting { conn, mark, who, session, seen, was, held } = greeting;
        if who.id.is_empty() || [NAMED, FLEET, MEMBER].iter().any(|kind| who.id.starts_with(kind)) {
            return Err(Refusal::Unplaced(format!("{:?} is no machine's id", who.id)));
        }
        // The hello itself was held up, and a newer connection of its machine was quicker. Also
        // the hello of a daemon that has crashed since: the one after it may have been given the
        // main branch, and must not find its machine moved to a branch this one would make.
        if self.newest.get(&who.id).is_some_and(|newer| *newer > conn) {
            return Err(Refusal::Fenced);
        }
        let (branch, origin) = self.place(store, mark, &who, seen, was, held)?;
        let session = session.unwrap_or_else(|| self.issue());
        if let Some(older) = self.newest.insert(who.id.clone(), conn) {
            self.speaking.remove(&older);
        }
        self.speaking.insert(conn, Speaker { session, branch });
        // A machine that is to be captured while its branch is held is told of the cut. The
        // answer's version is the branch's tip, and nothing is committed on a held branch: so
        // it is the cut's version, and that is what this memory has seen when it is copied.
        let now = self.now;
        let hold = self.holds.get_mut(&branch).filter(|hold| now < hold.until && hold.invited.contains(&who.id));
        let held = hold.map(|hold| {
            hold.told.retain(|(machine, _)| *machine != who.id);
            hold.told.push((who.id.clone(), conn));
            hold.cut
        });
        Ok(Attached { who, volume: self.volume, session, branch, origin, held })
    }

    /// A session nobody has.
    fn issue(&mut self) -> u128 {
        let session = self.next;
        self.next = session.wrapping_add(1);
        session
    }

    /// The branch the volume's record gives a machine: its own, or the main one.
    fn recorded(&self, machine: &str) -> Place {
        self.branches.get(machine).map_or((BranchId::MAIN, None), |(branch, origin)| (*branch, Some(*origin)))
    }

    /// Where a memory belongs that now runs in the machine `who`.
    fn place(&mut self, store: &mut LogStore, mark: u64, who: &Who, seen: Seq, was: Option<Was>, held: Option<Cut>) -> Result<Place, Refusal> {
        if self.plain {
            return Ok((BranchId::MAIN, None));
        }
        // A daemon with no past: new, or started again after a crash.
        let Some(was) = was else { return Ok(self.recorded(&who.id)) };
        let stranded = |why: String| {
            log!("machine {} is STRANDED: {why}; it was {was:?} and has seen {seen}", who.id);
            Err(Refusal::Stranded(why))
        };
        if was.volume != self.volume {
            // Of that other volume it has seen nothing, so nothing here can contradict it: no past.
            if seen == 0 {
                return Ok(self.recorded(&who.id));
            }
            // Its versions are of another history: the log was lost or replaced, or this is another worker's.
            return stranded(format!("it was on volume {:032x}, and this is volume {:032x}", was.volume, self.volume));
        }
        let Ok(end) = store.tip(was.branch) else {
            return stranded(format!("the volume has no branch {}", was.branch.0));
        };
        let (branch, _) = self.recorded(&was.machine);
        if branch != was.branch {
            return stranded(format!("it was on branch {}, and the volume has that machine on {}", was.branch.0, branch.0));
        }
        // A version this volume never had. The name is the volume's and yet the memory is ahead
        // of it: an older copy of the log was put in its place. This catches it only while the
        // copy is shorter than what the memory saw; see the top of `volume.rs`.
        if seen > end {
            return stranded(format!("it has seen version {seen} of branch {}, which ends at {end}", was.branch.0));
        }
        if was.machine == who.id {
            return Ok(self.recorded(&who.id));
        }
        // Told who it is under this very mark, the memory was not carried on from a point
        // since, so it is still in that machine: and the worker names another. A hello is worded
        // by the memory of the machine the worker named at its knock (see `server.rs`), so this is
        // not a word of a machine that is gone: one of the worker's two answers was wrong. Nothing
        // is made on a contradiction, and the next hello may find the worker of one mind.
        if mark == was.mark {
            log!("a hello of machine {} came from the address machine {} has now: not placed", was.machine, who.id);
            return Err(Refusal::Unplaced(format!("this memory is machine {}'s, and its address is now machine {}'s", was.machine, who.id)));
        }
        // Another machine's memory: a fork. Its branch is cut at what that memory had seen.
        let cut = Version { branch: was.branch, seq: seen };
        match self.branches.get(&who.id) {
            // It said this before. Either the answer was lost, or the machine was started again
            // from its point: then the branch has gone on, and this run goes on from there.
            Some((branch, origin)) if *origin == cut => {
                let newest = tip(store, *branch);
                if newest > cut.seq {
                    log!("machine {} was started AGAIN from its point: its branch {} is at {newest}, cut at {}", who.id, branch.0, cut.seq);
                }
                return Ok((*branch, Some(cut)));
            }
            Some((branch, _)) => return stranded(format!("this machine's branch {} was cut elsewhere", branch.0)),
            None => {}
        }
        // A copy of one of a fleet's machines goes on with the fleet's other copies.
        if let Some(joined) = held.and_then(|held| self.join(store, who, &was, cut, held)) {
            return Ok(joined);
        }
        let branch = store.branch(cut.branch, cut.seq, &who.id).map_err(|error| {
            log!("a branch for machine {} FAILED: {error}", who.id);
            refused(&error)
        })?;
        log!("machine {} is a fork of {}: branch {} made from branch {} at {}", who.id, was.machine, branch.0, cut.branch.0, cut.seq);
        self.branches.insert(who.id.clone(), (branch, cut));
        Ok((branch, Some(cut)))
    }
}

impl Committer {
    /// Puts the fork `who`, whose memory is `was.machine`'s and was told of the cut `held`, on
    /// the branch of a universe of that fleet: the first that has no copy of that memory yet.
    /// `None` if it does not belong there or cannot be put there; it is then a fork like any
    /// other, with a branch of its own.
    ///
    /// It belongs there if it has seen exactly the cut's version, no more and no less. More, and
    /// it knows what the universe does not have. Less, and the machine it is a copy of may have
    /// written, after this memory was copied, something that is in the universe: an effect
    /// whose cause this copy would do again.
    fn join(&mut self, store: &mut LogStore, who: &Who, was: &Was, cut: Version, held: Cut) -> Option<Place> {
        let alone = |why: String| {
            log!("machine {} is NOT with the fleet {:032x}: {why}", who.id, held.token);
            None
        };
        if held.at != cut.seq {
            return alone(format!("its memory was told of a cut at {}, and has seen {}", held.at, cut.seq));
        }
        let Some(named) = self.named else { return alone("the volume has no name, and no place for a member's mark".into()) };
        let mut universe = Universe { token: held.token, n: 0 };
        while self.taken.contains(&(universe, was.machine.clone())) {
            universe.n = universe.n.checked_add(1)?;
        }
        let mark = Member { universe, parent: was.machine.clone(), machine: who.id.clone() }.key();
        if was.machine.is_empty() {
            return alone("its memory names no machine it was in".into());
        }
        if mark.len() > MAX_KEY {
            return alone("the two machines' ids are too long for a key".into());
        }
        // First the universe, then the mark: a host that ends between the two has made a branch
        // nobody is on, and finds it again when this hello is said again.
        let branch = match self.universes.get(&universe) {
            Some((branch, origin)) if *origin == cut => *branch,
            Some((branch, origin)) => {
                return alone(format!("its universe, branch {}, was cut from branch {} at {}", branch.0, origin.branch.0, origin.seq));
            }
            None => match store.branch(cut.branch, cut.seq, &universe.key()) {
                Ok(branch) => {
                    log!("{} is branch {}, made from branch {} at {}", universe.key(), branch.0, cut.branch.0, cut.seq);
                    self.universes.insert(universe, (branch, cut));
                    branch
                }
                Err(error) => return alone(format!("a branch for its universe FAILED: {error}")),
            },
        };
        if let Err(error) = store.branch(named, 0, &mark) {
            return alone(format!("its mark FAILED: {error}"));
        }
        log!("machine {} is a copy of {} in {}: on branch {} with the fleet's other copies", who.id, was.machine, universe.key(), branch.0);
        self.taken.insert((universe, was.machine.clone()));
        self.branches.insert(who.id.clone(), (branch, cut));
        Some((branch, Some(cut)))
    }
}

/// Whether the operation that has this one's number, at `seq`, is this one. All that is
/// done once is so because no two operations share a number; were it ever not so, the second
/// would be answered as done and be lost without a trace.
///
/// It is this one if the host, asked this at that moment, would have stored that very record:
/// the question filled in with the record's time and the file's end just before it.
fn repeats(store: &LogStore, seq: Seq, one: &Waiting) -> bool {
    let Ok(records) = store.tail(one.branch, seq - 1, 1) else { return false };
    let before = Version { branch: one.branch, seq: seq - 1 };
    records.first().is_some_and(|record| filled(one.asked.clone(), one.fill, record.time_ns, store, before) == record.op)
}

/// The operation with what the machine left to the host, as of the version `at` and the
/// time `now`. Nothing before it in its batch changes the size of a file it appends to,
/// see `Job::must_follow`, so the newest version before the batch is the one before it.
fn filled(mut op: Op, fill: Fill, now: i64, store: &LogStore, at: Version) -> Op {
    match &mut op {
        Op::SetAttr { atime_ns, mtime_ns, .. } => {
            *atime_ns = if fill.atime { Some(now) } else { *atime_ns };
            *mtime_ns = if fill.mtime { Some(now) } else { *mtime_ns };
        }
        Op::Write { ino, offset, .. } if fill.end => {
            // Where there is no such file the store says so when it is asked to write.
            *offset = store.getattr(at, *ino).map_or(0, |attr| attr.size);
        }
        _ => {}
    }
    op
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume::Volume;
    use fools_proto::wire::Question;
    use fools_store::ROOT_INO;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("fools-committer-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Opens a log, waiting for the committer that had it before to let it go.
    fn open(path: &Path) -> Volume {
        loop {
            match Volume::open(path) {
                Ok(volume) => return volume,
                Err(fools_store::Error::Locked) => std::thread::sleep(Duration::from_millis(5)),
                Err(error) => panic!("{error}"),
            }
        }
    }

    fn machine(id: &str) -> Who {
        Who { id: id.into(), ..Who::default() }
    }

    fn create(name: &str) -> Op {
        Op::Create { parent: ROOT_INO, name: name.to_owned().into(), mode: 0o644 }
    }

    /// The hello of a memory with no past in machine `id`, for a session it has or for a new one.
    fn hello(conn: u64, id: &str, session: Option<u128>) -> Greeting {
        Greeting { conn, mark: 0, who: machine(id), session, seen: 0, was: None, held: None }
    }

    /// The hello of a memory that was told `told` under the mark `under` and has seen `seen`; now in machine `id`, under `mark`.
    fn memory(conn: u64, id: &str, mark: u64, session: Option<u128>, seen: Seq, told: &Attached, under: u64) -> Greeting {
        let was = Was { volume: told.volume, machine: told.who.id.clone(), branch: told.branch, mark: under };
        Greeting { conn, mark, who: machine(id), session, seen, was: Some(was), held: None }
    }

    async fn attached(volume: &Volume, greeting: Greeting) -> Attached {
        match volume.hello(greeting).await {
            (_, Ok(Reply::Hello(attached))) => attached,
            other => panic!("the hello was answered {other:?}"),
        }
    }

    async fn commit(volume: &Volume, conn: u64, counter: u64, op: Op) -> Said {
        volume.commit(conn, counter, op, Fill::default()).await
    }

    enum Asked {
        Hello(Greeting),
        Commit(u64, u64, Op),
        /// By the connection, in the machine, for the captures of these.
        Hold(u64, &'static str, &'static [&'static str]),
    }

    /// Queues jobs in order while nothing can commit, so that they become one batch.
    async fn in_one_batch(volume: &Volume, jobs: Vec<Asked>) -> Vec<Said> {
        let before = volume.batches();
        // The committer takes this one alone and then waits for the lock.
        let held = volume.store().await;
        let first = volume.clone();
        let first = tokio::spawn(async move { first.hello(hello(0, "decoy", None)).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut asked = Vec::new();
        for job in jobs {
            let volume = volume.clone();
            asked.push(tokio::spawn(async move {
                match job {
                    Asked::Commit(conn, counter, op) => commit(&volume, conn, counter, op).await,
                    Asked::Hello(greeting) => volume.hello(greeting).await,
                    Asked::Hold(conn, id, machines) => volume.hold(conn, machine(id), ids(machines), 10_000).await,
                }
            }));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        drop(held);
        first.await.unwrap().1.unwrap();
        let mut said = Vec::new();
        for one in asked {
            said.push(one.await.unwrap());
        }
        assert_eq!(volume.batches() - before, 1);
        said
    }

    fn ids(machines: &[&str]) -> Vec<String> {
        machines.iter().map(|id| id.to_string()).collect()
    }

    /// The first hello of a copy of the memory that was told `told` and has seen `seen`, in machine `id`.
    fn copy(conn: u64, id: &str, seen: Seq, told: &Attached) -> Greeting {
        Greeting { held: told.held, ..memory(conn, id, 1, Some(told.session), seen, told, 0) }
    }

    /// Holds the branch of machine `id` by the connection `conn`, and gives the cut.
    async fn held(volume: &Volume, conn: u64, id: &str, machines: &[&str], for_ms: u32) -> (Cut, BranchId) {
        match volume.hold(conn, machine(id), ids(machines), for_ms).await {
            (at, Ok(Reply::Held { token, branch })) => (Cut { token, at }, branch),
            other => panic!("the hold was answered {other:?}"),
        }
    }

    /// Three machines on the main branch with two files, and a hold for the captures of `a` and `b`.
    /// Gives what the hellos of the three were answered during the hold.
    async fn a_fleet_held(volume: &Volume) -> (Cut, [Attached; 3]) {
        let a = attached(volume, hello(1, "a", None)).await;
        attached(volume, hello(2, "b", None)).await;
        attached(volume, hello(3, "c", None)).await;
        commit(volume, 1, 1, create("one")).await.1.unwrap();
        commit(volume, 2, 1, create("two")).await.1.unwrap();
        let (cut, branch) = held(volume, 10, "a", &["a", "b"], 10_000).await;
        assert_eq!((cut.at, branch), (2, BranchId::MAIN));
        // What the hook before each capture asks. The third machine is none of the fleet's.
        let a = attached(volume, hello(4, "a", Some(a.session))).await;
        let b = attached(volume, hello(5, "b", None)).await;
        let c = attached(volume, hello(6, "c", None)).await;
        (cut, [a, b, c])
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nothing_is_committed_on_a_held_branch_and_only_the_fleet_is_told_of_the_cut() {
        let dir = Scratch::new("hold");
        let volume = open(&dir.0.join("log"));
        let (cut, [a, b, c]) = a_fleet_held(&volume).await;
        assert_eq!((a.held, b.held, c.held), (Some(cut), Some(cut), None));
        // Not done, told the version the branch is held at, and the connection may ask again.
        assert_eq!(commit(&volume, 6, 1, create("late")).await, (2, Err(Refusal::Held)));
        assert_eq!(commit(&volume, 4, 2, create("late")).await, (2, Err(Refusal::Held)));
        // Reads are answered, from the version it is held at.
        assert!(matches!(volume.read(BranchId::MAIN, Question::Getattr { ino: ROOT_INO }).await, (2, Ok(_))));
        // A fork that is on a branch of its own is not held.
        let aside = attached(&volume, memory(7, "aside", 1, None, 1, &c, 0)).await;
        assert!(matches!(commit(&volume, 7, 1, create("aside")).await, (2, Ok(Reply::Committed { .. }))));
        assert_eq!(aside.held, None);
        // One hold of a branch at a time, and one of a connection.
        assert!(matches!(volume.hold(11, machine("b"), ids(&["b"]), 100).await.1, Err(Refusal::Volume { errno: libc::EBUSY, .. })));
        assert!(matches!(volume.hold(10, machine("aside"), ids(&["b"]), 100).await.1, Err(Refusal::Volume { errno: libc::EINVAL, .. })));
        assert_eq!(volume.release(10).await, (2, Ok(Reply::Released { intact: true, told: ids(&["a", "b"]) })));
        // Then the same operation, under its number, is done: the refusal left nothing of it.
        assert!(matches!(commit(&volume, 6, 1, create("late")).await, (3, Ok(Reply::Committed { duplicate: false, .. }))));
        assert_eq!(volume.release(10).await, (0, Ok(Reply::Released { intact: false, told: Vec::new() })));
        // The branch rests after a hold: what waited is done before it is held again.
        assert!(matches!(volume.hold(12, machine("b"), ids(&["b"]), 100).await.1, Err(Refusal::Volume { errno: libc::EBUSY, .. })));
        // And a hello is told of no cut.
        assert_eq!(attached(&volume, hello(8, "a", Some(a.session))).await.held, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_copies_of_a_fleet_go_on_together_on_one_branch_cut_where_it_was_held() {
        let dir = Scratch::new("fleet");
        let volume = open(&dir.0.join("log"));
        let (cut, [a, b, c]) = a_fleet_held(&volume).await;
        volume.release(10).await.1.unwrap();
        commit(&volume, 6, 1, create("of-main")).await.1.unwrap();

        let origin = Some(Version { branch: BranchId::MAIN, seq: 2 });
        let a1 = attached(&volume, copy(20, "a1", 2, &a)).await;
        let b1 = attached(&volume, copy(21, "b1", 2, &b)).await;
        assert_ne!(a1.branch, BranchId::MAIN);
        assert_eq!((a1.branch, a1.origin, a1.held), (b1.branch, origin, None));
        assert_eq!(b1.origin, origin);
        // What one writes the other has, and the main branch has not; nor they what it got since.
        assert!(matches!(commit(&volume, 20, 9, create("of-a1")).await, (3, Ok(_))));
        let has = |branch, name: &'static str| {
            let volume = volume.clone();
            async move { volume.read(branch, Question::Lookup { parent: ROOT_INO, name: name.into() }).await.1.is_ok() }
        };
        assert!(has(b1.branch, "of-a1").await && has(b1.branch, "two").await);
        assert!(!has(b1.branch, "of-main").await && !has(BranchId::MAIN, "of-a1").await);

        // The same hello again, its answer lost: the same place, and nothing more is made.
        let branches = volume.store().await.branches().len();
        assert_eq!(attached(&volume, copy(22, "a1", 2, &a)).await.branch, a1.branch);
        assert_eq!(volume.store().await.branches().len(), branches);

        // The points are started once more: the second copies have a universe of their own, together.
        let a2 = attached(&volume, copy(23, "a2", 2, &a)).await;
        let b2 = attached(&volume, copy(24, "b2", 2, &b)).await;
        assert_eq!((a2.branch, a2.origin), (b2.branch, origin));
        assert!(a2.branch != a1.branch && a2.branch != BranchId::MAIN);
        // An operation that was under way in `a` at its capture is done once in each universe.
        assert!(matches!(commit(&volume, 22, 7, create("under-way")).await, (4, Ok(Reply::Committed { duplicate: false, .. }))));
        assert!(matches!(commit(&volume, 23, 7, create("under-way")).await, (3, Ok(Reply::Committed { duplicate: false, .. }))));

        // A copy that has seen less than the cut, or more, or that was told of none, is a fork like any other.
        let early = attached(&volume, copy(25, "early", 1, &a)).await;
        let late = attached(&volume, copy(26, "late", 3, &b)).await;
        let untold = attached(&volume, copy(27, "untold", 2, &c)).await;
        let own: HashSet<BranchId> = [early.branch, late.branch, untold.branch, a1.branch, a2.branch, BranchId::MAIN].into();
        assert_eq!(own.len(), 6);
        assert_eq!((early.origin.unwrap().seq, late.origin.unwrap().seq, untold.origin), (1, 3, origin));
        let _ = cut;

        // A fork of a member is cut from the universe, and a member's later hellos find it there.
        let after = attached(&volume, memory(28, "a1", 1, Some(a1.session), 4, &a1, 1)).await;
        assert_eq!((after.branch, after.origin), (a1.branch, origin));
        let child = attached(&volume, memory(29, "child", 2, None, 4, &a1, 1)).await;
        assert_eq!(child.origin, Some(Version { branch: a1.branch, seq: 4 }));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_started_again_finds_every_member_in_its_universe() {
        let dir = Scratch::new("fleet-again");
        let path = dir.0.join("log");
        let volume = open(&path);
        let (_, [a, b, _]) = a_fleet_held(&volume).await;
        // The host ends during the hold: the copies are placed by one that never held anything.
        drop(volume);
        let volume = open(&path);
        let a1 = attached(&volume, copy(1, "a1", 2, &a)).await;
        let b1 = attached(&volume, copy(2, "b1", 2, &b)).await;
        assert_eq!(a1.branch, b1.branch);
        commit(&volume, 1, 9, create("of-a1")).await.1.unwrap();
        drop(volume);
        let volume = open(&path);
        let origin = Some(Version { branch: BranchId::MAIN, seq: 2 });
        // A daemon started anew in a member, with no past; a member's memory; and its first hello once more.
        let new = attached(&volume, hello(1, "b1", None)).await;
        assert_eq!((new.branch, new.origin), (a1.branch, origin));
        assert_eq!(attached(&volume, memory(2, "a1", 1, Some(a1.session), 3, &a1, 1)).await.branch, a1.branch);
        assert_eq!(attached(&volume, copy(3, "a1", 2, &a)).await.branch, a1.branch);
        // Which memories have a copy in the universe is in the log too: another copy of `a` is not put there.
        let a2 = attached(&volume, copy(4, "a2", 2, &a)).await;
        assert!(a2.branch != a1.branch && a2.origin == origin);
        // Main, the volume's name, two universes and three marks.
        assert_eq!(volume.store().await.branches().len(), 7);
        let report = crate::check::check(&*volume.store().await).unwrap();
        assert!(report.sound(), "{:?}", report.faults);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_hold_is_cut_after_all_that_was_let_in_before_it() {
        let dir = Scratch::new("hold-batch");
        let volume = open(&dir.0.join("log"));
        let a = attached(&volume, hello(1, "a", None)).await;
        attached(&volume, hello(2, "b", None)).await;
        let jobs = vec![
            Asked::Commit(1, 1, create("before")),
            Asked::Commit(2, 1, create("before-too")),
            Asked::Hold(10, "a", &["a", "b"]),
            Asked::Commit(2, 2, create("after")),
            Asked::Hello(hello(3, "a", Some(a.session))),
        ];
        let said = in_one_batch(&volume, jobs).await;
        assert!(matches!(said[1], (2, Ok(Reply::Committed { .. }))), "{said:?}");
        // The cut is at the version of the last operation before the hold, and a member is told that one.
        assert!(matches!(said[2], (2, Ok(Reply::Held { branch: BranchId::MAIN, .. }))), "{said:?}");
        assert_eq!(said[3], (2, Err(Refusal::Held)));
        let (2, Ok(Reply::Hello(told))) = &said[4] else { panic!("{said:?}") };
        assert_eq!(told.held.map(|cut| cut.at), Some(2));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_hold_ends_by_itself_or_with_its_connection_and_says_so() {
        let dir = Scratch::new("hold-ends");
        let volume = open(&dir.0.join("log"));
        let a = attached(&volume, hello(1, "a", None)).await;
        // No daemon of that machine has said hello: there is no branch to hold.
        assert!(matches!(volume.hold(10, machine("nobody"), ids(&["a"]), 100).await.1, Err(Refusal::Volume { errno: libc::ENOTCONN, .. })));
        assert!(matches!(volume.hold(10, machine("a"), Vec::new(), 100).await.1, Err(Refusal::Volume { errno: libc::EINVAL, .. })));

        held(&volume, 10, "a", &["a"], 60).await;
        assert_eq!(commit(&volume, 1, 1, create("x")).await.1, Err(Refusal::Held));
        tokio::time::sleep(Duration::from_millis(120)).await;
        // Its time is over: operations are done again, a hello is told of no cut, and the release says it broke.
        assert!(matches!(commit(&volume, 1, 1, create("x")).await, (1, Ok(_))));
        assert_eq!(attached(&volume, hello(2, "a", Some(a.session))).await.held, None);
        assert_eq!(volume.release(10).await, (0, Ok(Reply::Released { intact: false, told: Vec::new() })));

        // A hold whose time ran out and that nobody released is no hold: once the branch has
        // rested another can be asked for, and the first is told that it broke.
        tokio::time::sleep(REST).await;
        held(&volume, 11, "a", &["a"], 60).await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(matches!(volume.hold(12, machine("a"), ids(&["a"]), 100).await.1, Err(Refusal::Volume { errno: libc::EBUSY, .. })));
        tokio::time::sleep(REST).await;
        held(&volume, 12, "a", &["a"], 10_000).await;
        assert_eq!(volume.release(11).await, (0, Ok(Reply::Released { intact: false, told: Vec::new() })));
        assert_eq!(commit(&volume, 2, 2, create("y")).await.1, Err(Refusal::Held));
        // A daemon whose connection ended after it was told is told of no more: its memory may not have the cut.
        assert_eq!(attached(&volume, hello(3, "a", Some(a.session))).await.held.map(|cut| cut.at), Some(1));
        volume.gone(3).await;
        // Its connection ends, and the hold with it.
        volume.gone(12).await;
        attached(&volume, hello(6, "a", Some(a.session))).await;
        assert!(matches!(commit(&volume, 6, 2, create("y")).await, (2, Ok(_))));
        // The longest hold is 20 s, whatever is asked for.
        tokio::time::sleep(REST).await;
        held(&volume, 13, "a", &["a"], u32::MAX).await;
        attached(&volume, hello(7, "a", Some(a.session))).await;
        attached(&volume, hello(8, "a", Some(a.session))).await;
        volume.gone(7).await;
        assert_eq!(volume.release(13).await, (2, Ok(Reply::Released { intact: true, told: ids(&["a"]) })));
        // And one whose only connection that was told has ended is told of no more.
        tokio::time::sleep(REST).await;
        held(&volume, 14, "a", &["a"], 10_000).await;
        assert!(attached(&volume, hello(15, "a", Some(a.session))).await.held.is_some());
        volume.gone(15).await;
        assert_eq!(volume.release(14).await, (2, Ok(Reply::Released { intact: true, told: Vec::new() })));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_machine_has_an_id_that_reads_as_a_fleets_key() {
        let dir = Scratch::new("fleet-ids");
        let volume = open(&dir.0.join("log"));
        for id in ["", "fleet:x", "member:x", "fleet:00000000000000000000000000000001:0"] {
            assert!(matches!(volume.hello(hello(1, id, None)).await.1, Err(Refusal::Unplaced(_))), "{id}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_hello_between_two_operations_takes_effect_between_them() {
        let dir = Scratch::new("order");
        let volume = open(&dir.0.join("log"));
        let old = attached(&volume, hello(1, "a", None)).await;

        let jobs = vec![
            Asked::Commit(1, 1, create("before")),
            Asked::Hello(hello(2, "a", Some(old.session))),
            Asked::Commit(1, 2, create("after")),
            Asked::Commit(2, 3, create("new")),
        ];
        let said = in_one_batch(&volume, jobs).await;
        assert!(matches!(said[0], (1, Ok(Reply::Committed { .. }))), "{said:?}");
        // The hello is answered when what was before it is done, and says so.
        assert!(matches!(said[1], (2, Ok(Reply::Hello(_)))), "{said:?}");
        assert_eq!(said[2], (0, Err(Refusal::Fenced)));
        assert!(matches!(said[3], (2, Ok(Reply::Committed { .. }))), "{said:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refusal_in_a_batch_names_the_version_it_saw() {
        let dir = Scratch::new("refusal");
        let volume = open(&dir.0.join("log"));
        attached(&volume, hello(1, "a", None)).await;
        attached(&volume, hello(2, "b", None)).await;
        // b is told that the name exists: that is known only from version 1 on.
        let jobs = vec![Asked::Commit(1, 1, create("x")), Asked::Commit(2, 1, create("x")), Asked::Commit(1, 2, create("y"))];
        let said = in_one_batch(&volume, jobs).await;
        assert!(matches!(said[1], (1, Err(Refusal::Volume { errno: libc::EEXIST, .. }))), "{said:?}");
        assert_eq!(said[2].0, 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_machine_is_its_newest_connection() {
        let dir = Scratch::new("bind");
        let volume = open(&dir.0.join("log"));
        assert_eq!(commit(&volume, 5, 1, create("x")).await.1, Err(Refusal::Fenced), "no hello yet");
        let a = attached(&volume, hello(5, "a", None)).await;
        assert_eq!(volume.hello(hello(4, "a", Some(a.session))).await.1, Err(Refusal::Fenced), "a hello overtaken by a newer connection's");
        assert_eq!(volume.hello(hello(4, "a", None)).await.1, Err(Refusal::Fenced), "whatever session it is for");

        // A fork of `a` in machine `b`, which sends in the session it has from `a` what was under way at the capture.
        let fork = attached(&volume, memory(6, "b", 1, Some(a.session), 0, &a, 0)).await;
        assert_eq!((fork.branch, fork.origin, fork.session), (BranchId(2), Some(Version { branch: BranchId::MAIN, seq: 0 }), a.session));
        // Neither took the other's place, and each is on its own branch.
        commit(&volume, 5, 1, create("x")).await.1.unwrap();
        assert!(matches!(commit(&volume, 6, 1, create("x")).await, (1, Ok(Reply::Committed { duplicate: false, .. }))));

        // In the fork the newest connection speaks as well, whatever its session.
        let own = attached(&volume, memory(7, "b", 1, None, 1, &fork, 1)).await;
        assert_eq!(own.branch, fork.branch);
        assert_eq!(commit(&volume, 6, 2, create("y")).await.1, Err(Refusal::Fenced));
        // A connection that has ended commits no more, and still fences what is older.
        volume.gone(7).await;
        assert_eq!(commit(&volume, 7, 2, create("y")).await.1, Err(Refusal::Fenced));
        assert_eq!(volume.hello(memory(6, "b", 1, Some(a.session), 1, &fork, 1)).await.1, Err(Refusal::Fenced));
        attached(&volume, memory(8, "b", 1, Some(own.session), 1, &fork, 1)).await;
        commit(&volume, 8, 2, create("y")).await.1.unwrap();
        // The main branch, the one that holds the volume's name, and the fork's.
        assert_eq!(volume.store().await.branches().len(), 3);
    }

    /// The daemon of a fork crashes with its first hello on the way, and the one started after it is quicker.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_late_hello_does_not_move_a_machine_that_was_given_the_main_branch() {
        let dir = Scratch::new("late");
        let volume = open(&dir.0.join("log"));
        let parent = attached(&volume, hello(1, "a", None)).await;
        let anew = attached(&volume, hello(3, "fork", None)).await;
        assert_eq!(volume.hello(memory(2, "fork", 1, Some(parent.session), 0, &parent, 0)).await.1, Err(Refusal::Fenced));
        assert_eq!(volume.store().await.branches().len(), 2);
        let later = attached(&volume, memory(4, "fork", 1, Some(anew.session), 0, &anew, 1)).await;
        assert_eq!(later.branch, BranchId::MAIN);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_is_given_to_one_memory_only() {
        let dir = Scratch::new("sessions");
        let path = dir.0.join("log");
        let volume = open(&path);
        let (one, two) = (attached(&volume, hello(1, "a", None)).await, attached(&volume, hello(2, "b", None)).await);
        assert_ne!(one.session, two.session);
        // The one it has is the one it keeps.
        assert_eq!(attached(&volume, hello(3, "a", Some(one.session))).await.session, one.session);
        // Another run of the service gives out others, and the volume is the same one.
        let name = volume.id();
        drop(volume);
        let volume = open(&path);
        let three = attached(&volume, hello(1, "a", None)).await;
        assert!(![one.session, two.session].contains(&three.session));
        assert_eq!((volume.id(), three.volume), (name, name));
        // A log with nothing in it is a new volume.
        drop(volume);
        std::fs::remove_file(&path).unwrap();
        assert_ne!(open(&path).id(), name);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_memory_of_another_volume_is_refused_unless_it_has_seen_nothing() {
        let dir = Scratch::new("named");
        let (volume, other) = (open(&dir.0.join("log")), open(&dir.0.join("other")));
        assert_ne!(volume.id(), other.id());
        let there = attached(&other, hello(1, "a", None)).await;
        attached(&volume, hello(1, "b", None)).await;
        for counter in 1..=5 {
            commit(&volume, 1, counter, create(&format!("f{counter}"))).await.1.unwrap();
        }
        // It has seen version 3 of that one. This one has a version 3 too, of something else.
        let refused = volume.hello(memory(2, "a", 0, Some(there.session), 3, &there, 0)).await.1;
        assert!(matches!(&refused, Err(Refusal::Stranded(why)) if why.contains("volume")), "{refused:?}");
        // As a fork it is refused as well, and no branch is made for it.
        assert!(matches!(volume.hello(memory(3, "c", 1, None, 3, &there, 0)).await.1, Err(Refusal::Stranded(_))));
        assert_eq!(volume.store().await.branches().len(), 2);
        // Having seen nothing, it has nothing that could be wrong here.
        let placed = attached(&volume, memory(4, "a", 0, Some(there.session), 0, &there, 0)).await;
        assert_eq!((placed.branch, placed.volume), (BranchId::MAIN, volume.id()));
    }

    /// A hello is held up until its machine is gone and another has its address.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_word_of_a_machine_that_is_gone_makes_nothing() {
        let dir = Scratch::new("stale");
        let volume = open(&dir.0.join("log"));
        let parent = attached(&volume, hello(1, "a", None)).await;
        // Told who it is under mark 4 and saying so under mark 4, it was not carried on since: it is no fork.
        let refused = volume.hello(memory(2, "b", 4, Some(parent.session), 0, &parent, 4)).await.1;
        assert!(matches!(refused, Err(Refusal::Unplaced(_))), "{refused:?}");
        assert_eq!(volume.store().await.branches().len(), 2);
        // Carried on since, it is one.
        assert_eq!(attached(&volume, memory(3, "b", 5, None, 0, &parent, 4)).await.branch, BranchId(2));
    }

    /// The key of the branch that holds the volume's name is no machine's id, and no machine's id may be such a key.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_machine_whose_id_would_be_a_volumes_name_is_not_placed() {
        let dir = Scratch::new("named-machine");
        let volume = open(&dir.0.join("log"));
        let parent = attached(&volume, hello(1, "a", None)).await;
        let id = format!("{NAMED}{:032x}", 7);
        let refused = volume.hello(hello(2, &id, None)).await.1;
        assert!(matches!(refused, Err(Refusal::Unplaced(_))), "{refused:?}");
        // As a fork it would be given a branch whose key names a volume.
        let refused = volume.hello(memory(3, &id, 1, None, 0, &parent, 0)).await.1;
        assert!(matches!(refused, Err(Refusal::Unplaced(_))), "{refused:?}");
        assert_eq!(volume.store().await.branches().len(), 2);
    }

    /// virtax starts a machine from its point a second time, with the memory of the first.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_run_from_one_point_is_not_taken_for_the_first() {
        let dir = Scratch::new("again");
        let volume = open(&dir.0.join("log"));
        let parent = attached(&volume, hello(1, "a", None)).await;
        let first = attached(&volume, memory(2, "fork", 1, None, 0, &parent, 0)).await;
        assert!(matches!(commit(&volume, 2, 1, create("x")).await, (1, Ok(Reply::Committed { duplicate: false, .. }))));

        // The same memory, the same mark, the same machine id.
        let (tip, second) = volume.hello(memory(3, "fork", 1, None, 0, &parent, 0)).await;
        let Ok(Reply::Hello(second)) = second else { panic!("the second run was refused: {second:?}") };
        assert_eq!((second.branch, second.origin, tip), (first.branch, first.origin, 1));
        assert_ne!(second.session, first.session);
        // Its first operation has the number of the first run's first, and is its own all the same.
        assert!(matches!(commit(&volume, 3, 1, create("x")).await.1, Err(Refusal::Volume { errno: libc::EEXIST, .. })));
        assert!(matches!(commit(&volume, 3, 1, create("y")).await, (2, Ok(Reply::Committed { duplicate: false, .. }))));
        // What was under way at the capture is sent by both in the session they have from then, and done once.
        for (conn, expected) in [(4, false), (5, true)] {
            attached(&volume, memory(conn, "fork", 1, Some(parent.session), 0, &parent, 0)).await;
            let (seq, said) = commit(&volume, conn, 9, create("under way")).await;
            assert!(matches!(said, Ok(Reply::Committed { duplicate, .. }) if duplicate == expected), "{said:?}");
            assert_eq!(seq, 3);
        }
    }

    /// Whether what is asked under a number that was used is what was done under it.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_the_same_question_is_a_repetition() {
        let dir = Scratch::new("same");
        let volume = open(&dir.0.join("log"));
        attached(&volume, hello(1, "a", None)).await;
        commit(&volume, 1, 1, create("x")).await.1.unwrap();
        let ask = |counter, op, fill| {
            let volume = volume.clone();
            async move {
                match volume.commit(1, counter, op, fill).await.1 {
                    Ok(Reply::Committed { duplicate, .. }) => Ok(duplicate),
                    Err(refusal) => Err(refusal),
                    Ok(other) => panic!("{other:?}"),
                }
            }
        };
        let set = |mode, atime_ns, mtime_ns| Op::SetAttr { ino: 2, mode, atime_ns, mtime_ns };
        let write = |offset, data: &'static [u8]| Op::Write { ino: 2, offset, data: data.into() };
        let (plain, now, end) = (Fill::default(), Fill { mtime: true, ..Fill::default() }, Fill { end: true, ..Fill::default() });

        // Times that the machine named.
        assert_eq!(ask(2, set(None, Some(1), Some(2)), plain).await, Ok(false));
        assert_eq!(ask(2, set(None, Some(1), Some(2)), plain).await, Ok(true));
        // The same change with a time left to the host is another question: it asks for the present.
        assert_eq!(ask(2, set(None, Some(1), None), now).await, Err(Refusal::Collision));
        assert_eq!(ask(2, set(None, Some(1), Some(3)), plain).await, Err(Refusal::Collision));
        assert_eq!(ask(2, set(Some(0o600), Some(1), Some(2)), plain).await, Err(Refusal::Collision));

        // A time the host filled in is whatever it was then.
        assert_eq!(ask(3, set(None, Some(1), None), now).await, Ok(false));
        assert_eq!(ask(3, set(None, Some(1), None), now).await, Ok(true));
        assert_eq!(ask(3, set(None, Some(1), Some(2)), plain).await, Err(Refusal::Collision));
        assert_eq!(ask(3, set(None, None, None), Fill { atime: true, mtime: true, end: false }).await, Err(Refusal::Collision));

        // An append is where the file ended then, also when it has grown since.
        assert_eq!(ask(4, write(0, b"one"), end).await, Ok(false));
        assert_eq!(ask(5, write(0, b"two"), end).await, Ok(false));
        assert_eq!(ask(5, write(0, b"two"), end).await, Ok(true));
        assert_eq!(ask(4, write(0, b"one"), end).await, Ok(true));
        assert_eq!(ask(5, write(0, b"TWO"), end).await, Err(Refusal::Collision));
        // A write at a place the machine named is not the append that went elsewhere.
        assert_eq!(ask(5, write(0, b"two"), plain).await, Err(Refusal::Collision));
        assert_eq!(ask(6, create("y"), plain).await, Ok(false));
        assert_eq!(ask(6, create("z"), plain).await, Err(Refusal::Collision));
        let text = volume.store().await.read(Version { branch: BranchId::MAIN, seq: 6 }, 2, 0, 100).unwrap();
        assert_eq!(text, b"onetwo");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_a_machine_cannot_know_is_the_hosts_to_say() {
        let dir = Scratch::new("fill");
        let volume = open(&dir.0.join("log"));
        attached(&volume, hello(1, "a", None)).await;
        commit(&volume, 1, 1, create("x")).await.1.unwrap();

        let set = Op::SetAttr { ino: 2, mode: None, atime_ns: Some(1), mtime_ns: None };
        let (_, Ok(Reply::Committed { attr: Some(attr), .. })) = volume.commit(1, 2, set, Fill { mtime: true, ..Fill::default() }).await else {
            panic!("no attributes")
        };
        assert_eq!((attr.atime_ns, attr.mtime_ns), (1, attr.ctime_ns));

        // Appends that wait together each start where the one before ended.
        let held = volume.store().await;
        let mut asked = tokio::task::JoinSet::new();
        for counter in 3..23 {
            let volume = volume.clone();
            let write = Op::Write { ino: 2, offset: 0, data: vec![counter as u8; 10].into() };
            asked.spawn(async move { volume.commit(1, counter, write, Fill { end: true, ..Fill::default() }).await.1.unwrap() });
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(held);
        asked.join_all().await;
        let text = volume.store().await.read(Version { branch: BranchId::MAIN, seq: 22 }, 2, 0, 1000).unwrap();
        assert!(text.chunks(10).all(|part| part == [part[0]; 10]));
        let mut writers: Vec<u8> = text.chunks(10).map(|part| part[0]).collect();
        writers.sort_unstable();
        assert!(writers.into_iter().eq(3..23));
    }
}
