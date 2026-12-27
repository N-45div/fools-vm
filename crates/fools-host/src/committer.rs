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

use crate::log::{log, wall};
use crate::volume::{refused, tip};
use fools_proto::wire::{Attached, Fill, Refusal, Reply, Who};
use fools_store::{BranchId, Committed, Ino, LogStore, Op, OpId, OpResult, Request, Seq, Store, Version, MAX_BATCH_BYTES};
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
    Hello { caller: Caller, who: Who, answer: oneshot::Sender<Said> },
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

/// What a session is bound to.
struct Binding {
    machine: String,
    branch: BranchId,
    conn: u64,
}

pub struct Committer {
    store: Arc<RwLock<LogStore>>,
    batches: Arc<AtomicU64>,
    /// Kept while the service runs: a session is a daemon's life, and there are few.
    bound: HashMap<u128, Binding>,
}

/// An operation in the batch, waiting to be told what became of it.
struct Waiting {
    branch: BranchId,
    /// The inode whose attributes the answer holds, if it is not the one made.
    changes: Option<Ino>,
    answer: oneshot::Sender<Said>,
}

impl Committer {
    pub fn new(store: Arc<RwLock<LogStore>>, batches: Arc<AtomicU64>) -> Self {
        Self { store, batches, bound: HashMap::new() }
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
                Job::Hello { caller, who, answer } => hellos.push((self.attach(caller, who), answer)),
                Job::Commit { caller, counter, op, fill, answer } => {
                    let Some(branch) = self.bound.get(&caller.session).filter(|bound| bound.conn == caller.conn).map(|bound| bound.branch) else {
                        let _ = answer.send((0, Err(Refusal::Fenced)));
                        continue;
                    };
                    let changes = match op {
                        Op::Truncate { ino, .. } | Op::SetAttr { ino, .. } => Some(ino),
                        _ => None,
                    };
                    let time_ns = wall() as i64;
                    let id = OpId { session: caller.session, counter };
                    requests.push(Request { branch, id, time_ns, op: filled(op, fill, time_ns, &store, branch) });
                    waiting.push(Waiting { branch, changes, answer });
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

    /// Binds a session to the machine and the connection that say hello for it.
    fn attach(&mut self, Caller { conn, session }: Caller, who: Who) -> Result<Attached, Refusal> {
        let branch = match self.bound.get(&session) {
            None => BranchId::MAIN,
            // A fork carries its parent's session in its memory. It may not write as its
            // parent, and a branch of its own is not made yet.
            Some(bound) if bound.machine != who.id => return Err(Refusal::OtherMachine(who)),
            // The hello itself was held up, and a newer connection was quicker.
            Some(bound) if bound.conn > conn => return Err(Refusal::Fenced),
            Some(bound) => bound.branch,
        };
        self.bound.insert(session, Binding { machine: who.id.clone(), branch, conn });
        Ok(Attached { who, branch })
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
        let first = tokio::spawn(async move { first.hello(decoy, machine("decoy")).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut asked = Vec::new();
        for (caller, op) in jobs {
            let volume = volume_.clone();
            asked.push(tokio::spawn(async move {
                match op {
                    Some((counter, op)) => volume.commit(caller, counter, op, Fill::default()).await,
                    None => volume.hello(caller, machine("a")).await,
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
        volume.hello(old, machine("a")).await.1.unwrap();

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
            volume.hello(caller, machine("a")).await.1.unwrap();
        }
        // b is told that the name exists: that is known only from version 1 on.
        let said = in_one_batch(&volume, vec![(a, Some((1, create("x")))), (b, Some((1, create("x")))), (a, Some((2, create("y"))))]).await;
        assert!(matches!(said[1], (1, Err(Refusal::Volume { errno: libc::EEXIST, .. }))), "{said:?}");
        assert_eq!(said[2].0, 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_is_one_machines_and_its_newest_connections() {
        let dir = Scratch::new("bind");
        let volume = Volume::open(&dir.0.join("log")).unwrap();
        let at = |conn| Caller { conn, session: 7 };
        assert_eq!(volume.commit(at(5), 1, create("x"), Fill::default()).await.1, Err(Refusal::Fenced), "no hello yet");
        volume.hello(at(5), machine("a")).await.1.unwrap();
        assert_eq!(volume.hello(at(6), machine("b")).await.1, Err(Refusal::OtherMachine(machine("b"))));
        assert_eq!(volume.hello(at(4), machine("a")).await.1, Err(Refusal::Fenced), "a hello overtaken by a newer connection's");
        // Neither took the session from the connection that has it.
        volume.commit(at(5), 1, create("x"), Fill::default()).await.1.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_a_machine_cannot_know_is_the_hosts_to_say() {
        let dir = Scratch::new("fill");
        let volume = Volume::open(&dir.0.join("log")).unwrap();
        let caller = Caller { conn: 1, session: 7 };
        volume.hello(caller, machine("a")).await.1.unwrap();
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
