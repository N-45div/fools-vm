//! The volume all connections share: a store behind a lock. Reads take the lock
//! here; everything that writes goes to the one committer.
//!
//! A volume has a name of its own: sixteen random bytes, written into its log
//! when the log is first opened, as the key of a branch that nobody is on. Every
//! hello is answered with it, and a memory says it back. So a log that was lost,
//! emptied, or put in the place of another is another volume, and a memory of the
//! old one is refused instead of being shown files whose versions only happen to
//! have its numbers. In the log and not beside it: the name cannot be parted from
//! the history it names. A copy of a log has its name, and so has an older copy:
//! if one is put in the log's place while machines that saw later versions still
//! run, their memories are refused only for as long as the copy is shorter than
//! what they saw. Whoever puts an older copy back must end those machines first.

use crate::committer::{Committer, Greeting, Job, Said};
use crate::log::log;
use fools_proto::codec::ENTRY;
use fools_proto::errno::errno;
use fools_proto::wire::{Fill, Question, Refusal, Reply, Who, MAX_DATA};
use fools_store::{BranchId, Error, LogStore, Op, Recovery, Seq, Store, Version};
use std::fs::File;
use std::io::{self, Read};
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
    id: u128,
}

/// Sixteen bytes nobody else has: of this process, which is no copy of another.
pub(crate) fn random() -> io::Result<u128> {
    let mut bytes = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(u128::from_le_bytes(bytes))
}

/// What the key of the branch that holds a volume's name begins with; 32 hex digits follow.
/// The branch is cut from the main one at its beginning and nothing is ever committed on it.
pub const NAMED: &str = "volume:";

/// The name in a branch's key, if it is the branch that holds one.
pub fn named(key: Option<&str>) -> Option<u128> {
    let digits = key?.strip_prefix(NAMED)?;
    // Nothing but the digits: `from_str_radix` alone would take a sign as well.
    let hex = digits.len() == 32 && digits.bytes().all(|digit| digit.is_ascii_hexdigit());
    u128::from_str_radix(digits, 16).ok().filter(|_| hex)
}

/// The volume's name, given now if its log has none: a new log, or one from before volumes
/// had names. The store has it on disk before this returns, so before anyone is answered.
fn identity(store: &mut LogStore) -> Result<u128, Error> {
    if let Some(id) = store.branches().iter().find_map(|branch| named(branch.key.as_deref())) {
        return Ok(id);
    }
    let id = random()?;
    let branch = store.branch(BranchId::MAIN, 0, &format!("{NAMED}{id:032x}"))?;
    log!("the volume is named {id:032x}, in the key of branch {}", branch.0);
    Ok(id)
}

pub(crate) fn refused(error: &Error) -> Refusal {
    Refusal::Volume { errno: errno(error), why: error.to_string() }
}

impl Volume {
    /// Opens the log at `path`, made if missing, and starts its committer, which
    /// ends once every copy of this is dropped. Blocks.
    pub fn open(path: &Path) -> fools_store::Result<Self> {
        Self::open_as(path, false)
    }

    /// Opens the volume; with `plain`, as one that gives no fork a branch. See `flags::Config`.
    pub fn open_as(path: &Path, plain: bool) -> fools_store::Result<Self> {
        let mut store = LogStore::open(path)?;
        let recovery = store.recovery();
        let id = identity(&mut store)?;
        let branches = store.branches();
        // Sessions are counted on from here. Drawn anew each time the service starts, so
        // that it need not remember which it gave out before.
        let first = random()?;
        let store = Arc::new(RwLock::new(store));
        let batches = Arc::default();
        let (jobs, waiting) = mpsc::channel(WAITING);
        let committer = Committer::new(Arc::clone(&store), Arc::clone(&batches), branches, id, first).plain(plain);
        std::thread::Builder::new().name("committer".into()).spawn(move || committer.run(waiting))?;
        Ok(Self { store, jobs, batches, recovery, id })
    }

    /// What opening the log found.
    pub fn recovery(&self) -> Recovery {
        self.recovery
    }

    /// The volume's own name.
    pub fn id(&self) -> u128 {
        self.id
    }

    /// How many batches have been committed: one sync each.
    pub fn batches(&self) -> u64 {
        self.batches.load(Ordering::Relaxed)
    }

    /// The store, to look at. Nothing is committed while this is held.
    pub async fn store(&self) -> RwLockReadGuard<'_, LogStore> {
        self.store.read().await
    }

    /// Finds the branch of the machine whose memory says what it had seen and what it
    /// was, makes it if this is a fork's first hello, gives the memory a session if it
    /// asks for one, and lets this connection alone speak for that session in that machine.
    pub async fn hello(&self, greeting: Greeting) -> Said {
        self.job(|answer| Job::Hello { greeting, answer }).await
    }

    /// Commits `op` as number `counter` of the session of the connection `conn`.
    pub async fn commit(&self, conn: u64, counter: u64, op: Op, fill: Fill) -> Said {
        self.job(|answer| Job::Commit { conn, counter, op, fill, answer }).await
    }

    /// Holds still the branch of the machine `who`, for the captures of `machines`, until the
    /// connection `conn` releases it or ends, or `for_ms` have passed.
    pub async fn hold(&self, conn: u64, who: Who, machines: Vec<String>, for_ms: u32) -> Said {
        self.job(|answer| Job::Hold { conn, who, machines, for_ms, answer }).await
    }

    /// Ends the hold the connection `conn` asked for.
    pub async fn release(&self, conn: u64) -> Said {
        self.job(|answer| Job::Release { conn, answer }).await
    }

    /// The connection `conn` has ended.
    pub async fn gone(&self, conn: u64) {
        let _ = self.jobs.send(Job::Gone { conn }).await;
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
            Question::Knock | Question::Hello { .. } | Question::Commit { .. } | Question::Hold { .. } | Question::Release => {
                Err(Error::InvalidArgument("not a read"))
            }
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
