//! The one thread that writes to the store. It takes whatever waits, commits it
//! as one batch with one sync, and answers; while it syncs the next batch
//! gathers, so many machines share a sync.
//!
//! It also keeps which connection speaks for each session. Hellos and operations
//! come through one queue and are looked at in its order, so a hello takes effect
//! exactly between the operations around it: once it is answered, nothing that an
//! older connection of the session sent can commit any more. The store cannot do
//! this: it keeps no trace of an operation it refused, so a late copy of one
//! would be executed after its caller was told it failed.
//!
//! And it decides at each hello which branch a machine is on. That rests on two
//! things only: what the worker says of who calls, and the volume's record of
//! branches, whose keys are machine ids. Who was bound before a restart plays no
//! part, so a fork is known as one also by a host that has never met its parent.

use crate::log::{log, wall};
use crate::volume::{refused, tip};
use fools_proto::wire::{Attached, Fill, Refusal, Reply, Was, Who};
use fools_store::{BranchId, BranchInfo, Committed, Ino, LogStore, Op, OpId, OpResult, Request, Seq, Store, Version, MAX_BATCH_BYTES};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, RwLock};

/// The most jobs in one batch.
const MOST: usize = 512;

/// An answer and the version it speaks of.
pub type Said = (Seq, Result<Reply, Refusal>);

/// Who a job comes from.
#[derive(Debug, Clone, Copy)]
pub struct Caller {
    /// The connection. Counted up as connections are accepted, so of two of one
    /// daemon the higher is the newer.
    pub conn: u64,
    pub session: u128,
}

pub enum Job {
    Hello { caller: Caller, who: Who, seen: Seq, was: Option<Was>, answer: oneshot::Sender<Said> },
    Commit { caller: Caller, counter: u64, op: Op, fill: Fill, answer: oneshot::Sender<Said> },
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

    /// What the store counts it as, see `MAX_BATCH_BYTES`.
    fn size(&self) -> usize {
        match self {
            Self::Commit { op: Op::Write { data, .. }, .. } => data.len() + 1024,
            _ => 1024,
        }
    }
}

/// The connection that speaks for a session in one machine, and that machine's branch.
struct Binding {
    branch: BranchId,
    conn: u64,
}

/// A branch and where it was cut; the main branch was cut nowhere.
type Place = (BranchId, Option<Version>);

pub struct Committer {
    store: Arc<RwLock<LogStore>>,
    batches: Arc<AtomicU64>,
    /// The branches made for forks, by the machine each was made for: the volume's record.
    branches: HashMap<String, (BranchId, Version)>,
    /// By session and machine: a fork has its parent's session, and each needs a
    /// connection of its own. Kept while the service runs, for there are few.
    bound: HashMap<u128, HashMap<String, Binding>>,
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
    /// `branches` are all that the store has.
    pub fn new(store: Arc<RwLock<LogStore>>, batches: Arc<AtomicU64>, branches: Vec<BranchInfo>) -> Self {
        let branches = branches.into_iter().filter_map(|branch| Some((branch.key?, (branch.id, branch.parent?)))).collect();
        Self { store, batches, branches, bound: HashMap::new() }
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
                if size > MAX_BATCH_BYTES || next.must_follow(&round) {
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
        for job in jobs {
            match job {
                Job::Hello { caller, who, seen, was, answer } => {
                    // A branch it makes is cut at a version some answer has told, so from before this batch.
                    hellos.push((self.attach(&mut store, caller, who, seen, was), answer));
                }
                Job::Commit { caller, counter, op, fill, answer } => {
                    let Some(branch) = self.speaks(caller) else {
                        let _ = answer.send((0, Err(Refusal::Fenced)));
                        continue;
                    };
                    let changes = match op {
                        Op::Truncate { ino, .. } | Op::SetAttr { ino, .. } => Some(ino),
                        _ => None,
                    };
                    let time_ns = wall() as i64;
                    let id = OpId { session: caller.session, counter };
                    waiting.push(Waiting { branch, changes, id, asked: op.clone(), fill, answer });
                    requests.push(Request { branch, id, time_ns, op: filled(op, fill, time_ns, &store, branch) });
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

    /// The branch the caller may commit on: that of the binding its connection has.
    fn speaks(&self, Caller { conn, session }: Caller) -> Option<BranchId> {
        self.bound.get(&session)?.values().find(|bound| bound.conn == conn).map(|bound| bound.branch)
    }

    /// Finds the machine's branch and binds the session in that machine to the connection.
    fn attach(&mut self, store: &mut LogStore, caller: Caller, who: Who, seen: Seq, was: Option<Was>) -> Result<Attached, Refusal> {
        let Caller { conn, session } = caller;
        // The hello itself was held up, and a newer connection was quicker.
        if self.bound.get(&session).and_then(|machines| machines.get(&who.id)).is_some_and(|bound| bound.conn > conn) {
            return Err(Refusal::Fenced);
        }
        let (branch, origin) = self.place(store, conn, &who, seen, was)?;
        self.bound.entry(session).or_default().insert(who.id.clone(), Binding { branch, conn });
        Ok(Attached { who, branch, origin })
    }

    /// The branch the volume's record gives a machine: its own, or the main one.
    fn recorded(&self, machine: &str) -> Place {
        self.branches.get(machine).map_or((BranchId::MAIN, None), |(branch, origin)| (*branch, Some(*origin)))
    }

    /// Where a memory belongs that now runs in the machine `who`.
    fn place(&mut self, store: &mut LogStore, conn: u64, who: &Who, seen: Seq, was: Option<Was>) -> Result<Place, Refusal> {
        // A daemon with no past: new, or started again after a crash.
        let Some(was) = was else { return Ok(self.recorded(&who.id)) };
        let stranded = |why: String| {
            log!("machine {} is STRANDED: {why}; it was {was:?} and has seen {seen}", who.id);
            Err(Refusal::Stranded(why))
        };
        let Ok(tip) = store.tip(was.branch) else {
            return stranded(format!("the volume has no branch {}", was.branch.0));
        };
        let (branch, _) = self.recorded(&was.machine);
        if branch != was.branch {
            return stranded(format!("it was on branch {}, and the volume has that machine on {}", was.branch.0, branch.0));
        }
        // Then the log was lost or replaced: the same version is something else here, or will be.
        if seen > tip {
            return stranded(format!("it has seen version {seen} of branch {}, which ends at {tip}", was.branch.0));
        }
        if was.machine == who.id {
            return Ok(self.recorded(&who.id));
        }
        // Another machine's memory: a fork. Its branch is cut at what that memory had seen.
        let cut = Version { branch: was.branch, seq: seen };
        match self.branches.get(&who.id) {
            // It said this before, and the answer was lost.
            Some((branch, origin)) if *origin == cut => return Ok((*branch, Some(cut))),
            Some((branch, _)) => return stranded(format!("this machine's branch {} was cut elsewhere", branch.0)),
            None => {}
        }
        // Said by a daemon that has since crashed: the one after it was given the main
        // branch and must not find the machine on another.
        if self.bound.values().filter_map(|machines| machines.get(&who.id)).any(|bound| bound.conn > conn) {
            return Err(Refusal::Fenced);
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

/// Whether the operation that has this one's number, at `seq`, is this one. All that is
/// done once is so because no two operations share a number; were it ever not so, the second
/// would be answered as done and be lost without a trace.
fn repeats(store: &LogStore, seq: Seq, one: &Waiting) -> bool {
    let Ok(records) = store.tail(one.branch, seq - 1, 1) else { return false };
    records.first().is_some_and(|record| same(&one.asked, one.fill, &record.op))
}

/// Whether `done` is what became of `asked`, but for what the host filled in.
fn same(asked: &Op, fill: Fill, done: &Op) -> bool {
    match (asked, done) {
        (Op::Write { ino, data, .. }, Op::Write { ino: to, data: written, .. }) if fill.end => (ino, data) == (to, written),
        (Op::SetAttr { ino, mode, atime_ns, mtime_ns }, Op::SetAttr { ino: of, mode: set, atime_ns: atime, mtime_ns: mtime }) => {
            (ino, mode) == (of, set) && (fill.atime || atime_ns == atime) && (fill.mtime || mtime_ns == mtime)
        }
        _ => asked == done,
    }
}

/// The operation with what the machine left to the host. Nothing before it in its
/// batch changes the size of a file it appends to, see `Job::must_follow`.
fn filled(mut op: Op, fill: Fill, now: i64, store: &LogStore, branch: BranchId) -> Op {
    match &mut op {
        Op::SetAttr { atime_ns, mtime_ns, .. } => {
            *atime_ns = if fill.atime { Some(now) } else { *atime_ns };
            *mtime_ns = if fill.mtime { Some(now) } else { *mtime_ns };
        }
        Op::Write { ino, offset, .. } if fill.end => {
            // Where there is no such file the store says so when it is asked to write.
            *offset = store.getattr(Version { branch, seq: tip(store, branch) }, *ino).map_or(0, |attr| attr.size);
        }
        _ => {}
    }
    op
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume::Volume;
    use fools_store::ROOT_INO;
    use std::path::PathBuf;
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

    fn machine(id: &str) -> Who {
        Who { id: id.into(), ..Who::default() }
    }

    fn was(machine: &str, branch: u64) -> Option<Was> {
        Some(Was { machine: machine.into(), branch: BranchId(branch) })
    }

    fn create(name: &str) -> Op {
        Op::Create { parent: ROOT_INO, name: name.to_owned().into(), mode: 0o644 }
    }

    /// Queues jobs in order while nothing can commit, so that they become one batch.
    async fn in_one_batch(volume: &Volume, jobs: Vec<(Caller, Option<(u64, Op)>)>) -> Vec<Said> {
        let before = volume.batches();
        // The committer takes this one alone and then waits for the lock.
        let held = volume.store().await;
        let decoy = Caller { conn: 0, session: 0 };
        let (first, volume_) = (volume.clone(), volume.clone());
        let first = tokio::spawn(async move { first.hello(decoy, machine("decoy"), 0, None).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut asked = Vec::new();
        for (caller, op) in jobs {
            let volume = volume_.clone();
            asked.push(tokio::spawn(async move {
                match op {
                    Some((counter, op)) => volume.commit(caller, counter, op, Fill::default()).await,
                    None => volume.hello(caller, machine("a"), 0, None).await,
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

    #[tokio::test(flavor = "multi_thread")]
    async fn a_hello_between_two_operations_takes_effect_between_them() {
        let dir = Scratch::new("order");
        let volume = Volume::open(&dir.0.join("log")).unwrap();
        let (old, new) = (Caller { conn: 1, session: 7 }, Caller { conn: 2, session: 7 });
        volume.hello(old, machine("a"), 0, None).await.1.unwrap();

        let jobs = vec![(old, Some((1, create("before")))), (new, None), (old, Some((2, create("after")))), (new, Some((3, create("new"))))];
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
        let volume = Volume::open(&dir.0.join("log")).unwrap();
        let [a, b] = [1, 2].map(|n| Caller { conn: n, session: n.into() });
        for caller in [a, b] {
            volume.hello(caller, machine("a"), 0, None).await.1.unwrap();
        }
        // b is told that the name exists: that is known only from version 1 on.
        let said = in_one_batch(&volume, vec![(a, Some((1, create("x")))), (b, Some((1, create("x")))), (a, Some((2, create("y"))))]).await;
        assert!(matches!(said[1], (1, Err(Refusal::Volume { errno: libc::EEXIST, .. }))), "{said:?}");
        assert_eq!(said[2].0, 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_in_a_machine_is_its_newest_connections() {
        let dir = Scratch::new("bind");
        let volume = Volume::open(&dir.0.join("log")).unwrap();
        let at = |conn| Caller { conn, session: 7 };
        assert_eq!(volume.commit(at(5), 1, create("x"), Fill::default()).await.1, Err(Refusal::Fenced), "no hello yet");
        volume.hello(at(5), machine("a"), 0, None).await.1.unwrap();
        assert_eq!(volume.hello(at(4), machine("a"), 0, None).await.1, Err(Refusal::Fenced), "a hello overtaken by a newer connection's");
        let (_, Ok(Reply::Hello(fork))) = volume.hello(at(6), machine("b"), 0, was("a", 0)).await else { panic!("no place for a fork") };
        assert_eq!((fork.branch, fork.origin), (BranchId(1), Some(Version { branch: BranchId::MAIN, seq: 0 })));
        // Neither took the session in `a` from the connection that has it, and each is on its own branch.
        volume.commit(at(5), 1, create("x"), Fill::default()).await.1.unwrap();
        assert!(matches!(volume.commit(at(6), 1, create("x"), Fill::default()).await, (1, Ok(Reply::Committed { duplicate: false, .. }))));
        // Within the fork's own binding the newest connection wins as well.
        volume.hello(at(7), machine("b"), 1, was("b", 1)).await.1.unwrap();
        assert_eq!(volume.commit(at(6), 2, create("y"), Fill::default()).await.1, Err(Refusal::Fenced));
        assert_eq!(volume.store().await.branches().len(), 2);
    }

    /// The daemon of a fork crashes with its first hello on the way, and the one started after it is quicker.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_late_hello_does_not_move_a_machine_that_was_given_the_main_branch() {
        let dir = Scratch::new("late");
        let volume = Volume::open(&dir.0.join("log")).unwrap();
        let (crashed, anew) = (Caller { conn: 1, session: 7 }, Caller { conn: 2, session: 8 });
        volume.hello(anew, machine("fork"), 0, None).await.1.unwrap();
        assert_eq!(volume.hello(crashed, machine("fork"), 0, was("a", 0)).await.1, Err(Refusal::Fenced));
        assert_eq!(volume.store().await.branches().len(), 1);
        volume.hello(Caller { conn: 3, session: 8 }, machine("fork"), 0, was("fork", 0)).await.1.unwrap();
    }

    #[test]
    fn only_what_the_host_fills_in_may_differ_in_a_repetition() {
        let write = |ino, offset, data: &'static [u8]| Op::Write { ino, offset, data: data.into() };
        let end = Fill { end: true, ..Fill::default() };
        assert!(same(&write(2, 0, b"x"), end, &write(2, 70, b"x")));
        assert!(!same(&write(2, 0, b"x"), Fill::default(), &write(2, 70, b"x")));
        assert!(!same(&write(2, 0, b"x"), end, &write(3, 0, b"x")) && !same(&write(2, 0, b"x"), end, &write(2, 0, b"y")));
        let set = |mode, atime_ns, mtime_ns| Op::SetAttr { ino: 2, mode, atime_ns, mtime_ns };
        let atime = Fill { atime: true, ..Fill::default() };
        assert!(same(&set(None, None, Some(1)), atime, &set(None, Some(9), Some(1))));
        assert!(!same(&set(None, None, Some(1)), atime, &set(None, Some(9), Some(2))));
        assert!(!same(&set(None, None, Some(1)), atime, &set(Some(0), Some(9), Some(1))));
        assert!(!same(&set(None, None, Some(1)), Fill::default(), &set(None, Some(9), Some(1))));
        assert!(!same(&create("x"), Fill::default(), &create("y")) && same(&create("x"), Fill::default(), &create("x")));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_a_machine_cannot_know_is_the_hosts_to_say() {
        let dir = Scratch::new("fill");
        let volume = Volume::open(&dir.0.join("log")).unwrap();
        let caller = Caller { conn: 1, session: 7 };
        volume.hello(caller, machine("a"), 0, None).await.1.unwrap();
        volume.commit(caller, 1, create("x"), Fill::default()).await.1.unwrap();

        let set = Op::SetAttr { ino: 2, mode: None, atime_ns: Some(1), mtime_ns: None };
        let (_, Ok(Reply::Committed { attr: Some(attr), .. })) = volume.commit(caller, 2, set, Fill { mtime: true, ..Fill::default() }).await else {
            panic!("no attributes")
        };
        assert_eq!((attr.atime_ns, attr.mtime_ns), (1, attr.ctime_ns));

        // Appends that wait together each start where the one before ended.
        let held = volume.store().await;
        let mut asked = tokio::task::JoinSet::new();
        for counter in 3..23 {
            let volume = volume.clone();
            let write = Op::Write { ino: 2, offset: 0, data: vec![counter as u8; 10].into() };
            asked.spawn(async move { volume.commit(caller, counter, write, Fill { end: true, ..Fill::default() }).await.1.unwrap() });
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
