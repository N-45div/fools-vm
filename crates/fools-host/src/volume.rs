//! The volume all connections share: a store behind a lock. Reads take the lock
//! here; everything that writes goes to the one committer.

use crate::committer::{Caller, Committer, Job, Said};
use fools_proto::codec::ENTRY;
use fools_proto::errno::errno;
use fools_proto::wire::{Fill, Question, Refusal, Reply, Was, Who, MAX_DATA};
use fools_store::{BranchId, Error, LogStore, Op, Recovery, Seq, Store, Version};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, RwLock, RwLockReadGuard};

/// The most jobs that wait for the committer. Each connection has at most one, so
/// past this many connections some wait to hand theirs over.
const WAITING: usize = 1024;

#[derive(Clone)]
pub struct Volume {
    store: Arc<RwLock<LogStore>>,
    jobs: mpsc::Sender<Job>,
    batches: Arc<AtomicU64>,
    recovery: Recovery,
}

pub(crate) fn refused(error: &Error) -> Refusal {
    Refusal::Volume { errno: errno(error), why: error.to_string() }
}

impl Volume {
    /// Opens the log at `path`, made if missing, and starts its committer, which
    /// ends once every copy of this is dropped. Blocks.
    pub fn open(path: &Path) -> fools_store::Result<Self> {
        let store = LogStore::open(path)?;
        let recovery = store.recovery();
        let branches = store.branches();
        let store = Arc::new(RwLock::new(store));
        let batches = Arc::default();
        let (jobs, waiting) = mpsc::channel(WAITING);
        let committer = Committer::new(Arc::clone(&store), Arc::clone(&batches), branches);
        std::thread::Builder::new().name("committer".into()).spawn(move || committer.run(waiting))?;
        Ok(Self { store, jobs, batches, recovery })
    }

    /// What opening the log found.
    pub fn recovery(&self) -> Recovery {
        self.recovery
    }

    /// How many batches have been committed: one sync each.
    pub fn batches(&self) -> u64 {
        self.batches.load(Ordering::Relaxed)
    }

    /// The store, to look at. Nothing is committed while this is held.
    pub async fn store(&self) -> RwLockReadGuard<'_, LogStore> {
        self.store.read().await
    }

    /// Finds the branch of the machine `who` whose memory says it had `seen` and that
    /// it `was`, makes it if this is a fork's first hello, and binds the session in
    /// that machine to this connection.
    pub async fn hello(&self, caller: Caller, who: Who, seen: Seq, was: Option<Was>) -> Said {
        self.job(|answer| Job::Hello { caller, who, seen, was, answer }).await
    }

    pub async fn commit(&self, caller: Caller, counter: u64, op: Op, fill: Fill) -> Said {
        self.job(|answer| Job::Commit { caller, counter, op, fill, answer }).await
    }

    async fn job(&self, job: impl FnOnce(oneshot::Sender<Said>) -> Job) -> Said {
        let (answer, said) = oneshot::channel();
        // Either fails only if the committer's thread is gone, by a panic.
        let _ = self.jobs.send(job(answer)).await;
        said.await.unwrap_or_else(|_| (0, Err(Refusal::Volume { errno: libc::EIO, why: "the committer has ended".into() })))
    }

    /// Answers a question that changes nothing, from the branch's tip.
    pub async fn read(&self, branch: BranchId, question: Question) -> Said {
        let store = self.store.read().await;
        let seq = match store.tip(branch) {
            Ok(tip) => tip,
            Err(error) => return (0, Err(refused(&error))),
        };
        let at = Version { branch, seq };
        let reply = match question {
            Question::Lookup { parent, name } => store.lookup(at, parent, &name).map(Reply::Attr),
            Question::Getattr { ino } => store.getattr(at, ino).map(Reply::Attr),
            Question::Read { ino, offset, size } if size as usize <= MAX_DATA => {
                store.read(at, ino, offset, size as usize).map(|data| Reply::Data(data.into()))
            }
            Question::Read { .. } => Err(Error::InvalidArgument("a read of more than one message holds")),
            Question::Readdir { ino, after: None } => page(&*store, at, ino, None),
            Question::Readdir { ino, after: Some((seq, name)) } => {
                // Of the first page's version, which the caller has seen: not the tip.
                return (seq, page(&*store, Version { branch, seq }, ino, Some(&name)).map_err(|error| refused(&error)));
            }
            Question::Hello { .. } | Question::Commit { .. } => Err(Error::InvalidArgument("not a read")),
        };
        (seq, reply.map_err(|error| refused(&error)))
    }
}

/// The entries of `ino` after the name `after`, as many as one message holds.
fn page(store: &impl Store, at: Version, ino: u64, after: Option<&[u8]>) -> fools_store::Result<Reply> {
    let mut entries = store.readdir(at, ino)?;
    if let Some(after) = after {
        entries.drain(..entries.partition_point(|entry| entry.name[..] <= *after));
    }
    let mut size = 0;
    let fit = entries.iter().take_while(|entry| {
        size += entry.name.len() + ENTRY;
        size <= MAX_DATA
    });
    let fit = fit.count();
    let more = fit < entries.len();
    entries.truncate(fit);
    Ok(Reply::Entries { entries, more })
}

/// The newest version of a branch, 0 if there is no such branch.
pub(crate) fn tip(store: &LogStore, branch: BranchId) -> Seq {
    store.tip(branch).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fools_store::{MemStore, OpId, Request, ROOT_INO};

    #[test]
    fn pages_of_a_directory_give_every_name_once_and_of_one_version() {
        let mut store = MemStore::new();
        let mut make = |counter: u64, name: String| {
            let op = Op::Create { parent: ROOT_INO, name: name.into(), mode: 0o644 };
            store.commit(Request { branch: BranchId::MAIN, id: OpId { session: 1, counter }, time_ns: 0, op }).unwrap().seq
        };
        // Names so long that one message holds some 3900 of them.
        let names: Vec<String> = (0..9000).map(|n| format!("{n:0>250}")).collect();
        let mut seq = 0;
        for (counter, name) in (1..).zip(&names) {
            seq = make(counter, name.clone());
        }
        make(9001, "5000 made after the first page".into());

        let at = Version { branch: BranchId::MAIN, seq };
        let (mut got, mut pages) = (Vec::new(), 0);
        loop {
            let after = got.last().cloned();
            let Reply::Entries { entries, more } = page(&store, at, ROOT_INO, after.as_deref()).unwrap() else { unreachable!() };
            got.extend(entries.into_iter().map(|entry| entry.name.to_vec()));
            pages += 1;
            if !more {
                break;
            }
        }
        assert_eq!(pages, 3);
        assert!(got.iter().map(Vec::as_slice).eq(names.iter().map(String::as_bytes)));
    }
}
