//! The real committer fills in what the machine left to it, an append's offset and a time that is
//! "now", also for an operation that is sent again on another branch; and the recount, which knows
//! nothing of it, must take each operation sent again for one.

use fools_host::check::check;
use fools_host::committer::{Greeting, Said};
use fools_host::volume::Volume;
use fools_proto::wire::{Attached, Fill, Reply, Was, Who};
use fools_store::{BranchId, Ino, Op, OpId, Record, Store, ROOT_INO};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("fools-recount-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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

/// The hello of a memory with no past in machine `id`.
fn hello(conn: u64, id: &str, session: Option<u128>) -> Greeting {
    Greeting { conn, mark: 0, who: machine(id), session, seen: 0, was: None, held: None }
}

/// The hello of a memory that was told `told` under the mark `under` and has seen `seen`; now in machine `id`, under `mark`.
fn memory(conn: u64, id: &str, mark: u64, session: Option<u128>, seen: u64, told: &Attached, under: u64) -> Greeting {
    let was = Was { volume: told.volume, machine: told.who.id.clone(), branch: told.branch, mark: under };
    Greeting { conn, mark, who: machine(id), session, seen, was: Some(was), held: None }
}

async fn attached(volume: &Volume, greeting: Greeting) -> (u64, Attached) {
    match volume.hello(greeting).await {
        (seq, Ok(Reply::Hello(attached))) => (seq, attached),
        other => panic!("the hello was answered {other:?}"),
    }
}

async fn done(volume: &Volume, conn: u64, counter: u64, op: Op, fill: Fill) -> u64 {
    match volume.commit(conn, counter, op.clone(), fill).await {
        (seq, Ok(Reply::Committed { duplicate: false, .. })) => seq,
        other => panic!("{op:?} was answered {other:?}"),
    }
}

fn create(name: &str) -> Op {
    Op::Create { parent: ROOT_INO, name: name.to_owned().into(), mode: 0o644 }
}

fn append(ino: Ino, data: &str) -> (Op, Fill) {
    (Op::Write { ino, offset: 0, data: data.to_owned().into() }, Fill { end: true, ..Fill::default() })
}

const END: Fill = Fill { atime: false, mtime: false, end: true };

/// Queues commits in order while nothing can commit, so that they become one batch.
async fn in_one_batch(volume: &Volume, jobs: Vec<(u64, u64, Op, Fill)>) -> Vec<Said> {
    let before = volume.batches();
    let held = volume.store().await;
    let first = volume.clone();
    let first = tokio::spawn(async move { first.hello(hello(0, "decoy", None)).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut asked = Vec::new();
    for (conn, counter, op, fill) in jobs {
        let volume = volume.clone();
        asked.push(tokio::spawn(async move { volume.commit(conn, counter, op, fill).await }));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(held);
    first.await.unwrap().1.unwrap();
    let mut said = Vec::new();
    for one in asked {
        said.push(one.await.unwrap());
    }
    assert_eq!(volume.batches() - before, 1, "{said:?}");
    said
}

/// The records of every branch's own part under `id`.
async fn records_of(volume: &Volume, id: OpId) -> Vec<(BranchId, Record)> {
    let store = volume.store().await;
    let mut all = Vec::new();
    for info in store.branches() {
        let cut = info.parent.map_or(0, |cut| cut.seq);
        all.extend(store.tail(info.id, cut, usize::MAX).unwrap().into_iter().filter(|record| record.id == id).map(|record| (info.id, record)));
    }
    all
}

async fn recount(volume: &Volume) {
    let report = check(&*volume.store().await).unwrap();
    assert!(report.sound(), "{:#?}", report.faults);
}

/// Would catch: the end an append is filled in with, in a batch where something before it changed
/// its file without changing its size, taken by the recount for another end than the one just
/// before its record. The parent appends to a file in one batch after it removed the file's name,
/// gave it another's, set its mode, or made or wrote another file; its fork sends the append again
/// in the session it was under way in, where the file is longer.
#[tokio::test(flavor = "multi_thread")]
async fn an_append_in_a_batch_after_a_change_that_keeps_its_files_size_is_one_operation_on_both_branches() {
    let before = [
        Op::Unlink { parent: ROOT_INO, name: "f".into() },
        Op::Rename { parent: ROOT_INO, name: "g".into(), new_parent: ROOT_INO, new_name: "f".into() },
        Op::SetAttr { ino: 2, mode: Some(0o600), atime_ns: None, mtime_ns: None },
        create("h"),
        Op::Write { ino: 3, offset: 0, data: "zz".into() },
    ];
    for (case, before) in before.into_iter().enumerate() {
        let dir = Scratch::new(&format!("batch-{case}"));
        let volume = open(&dir.0.join("log"));
        let (_, a) = attached(&volume, hello(1, "a", None)).await;
        done(&volume, 1, 1, create("f"), Fill::default()).await;
        done(&volume, 1, 2, create("g"), Fill::default()).await;
        let seen = done(&volume, 1, 3, Op::Write { ino: 2, offset: 0, data: "0123456789".into() }, Fill::default()).await;
        // A fork of the parent as it was then: the file grows to 15 bytes there.
        let (_, b) = attached(&volume, memory(2, "b", 1, None, seen, &a, 0)).await;
        done(&volume, 2, 1, Op::Write { ino: 2, offset: 10, data: "abcde".into() }, Fill::default()).await;

        let (op, fill) = append(2, "x");
        let said = in_one_batch(&volume, vec![(1, 4, before.clone(), Fill::default()), (1, 5, op.clone(), fill)]).await;
        assert!(said.iter().all(|said| said.1.is_ok()), "{case}: {said:?}");
        // The fork's thread that waited for the append sends it again, in the session it was sent in.
        let (seen, _) = attached(&volume, memory(3, "b", 1, Some(a.session), seen, &b, 1)).await;
        assert!(seen > 0);
        done(&volume, 3, 5, op, fill).await;

        let twice = records_of(&volume, OpId { session: a.session, counter: 5 }).await;
        let offsets: Vec<u64> = twice.iter().map(|(_, record)| if let Op::Write { offset, .. } = record.op { offset } else { 0 }).collect();
        assert_eq!(offsets, [10, 15], "{case}");
        recount(&volume).await;
    }
}

/// A small random number generator, so that a seed gives the same again.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) % sides
    }
}

/// A question that leaves its offset or its times to the host, or names them.
fn question(dice: &mut Dice) -> (Op, Fill) {
    let ino = 2 + dice.roll(2);
    let data: fools_store::Bytes = vec![b'a' + dice.roll(26) as u8; 1 + dice.roll(5) as usize].into();
    match dice.roll(6) {
        0..=2 => (Op::Write { ino, offset: 0, data }, END),
        3 => (Op::Write { ino, offset: dice.roll(20), data }, Fill::default()),
        _ => {
            let (atime, mtime) = (dice.roll(2) == 0, dice.roll(2) == 0);
            let named = |left: bool, dice: &mut Dice| (!left && dice.roll(2) == 0).then(|| dice.roll(1000) as i64);
            let (atime_ns, mtime_ns) = (named(atime, dice), named(mtime, dice));
            (Op::SetAttr { ino, mode: None, atime_ns, mtime_ns }, Fill { atime, mtime, end: false })
        }
    }
}

/// Something else that changes the files on a branch.
fn other(dice: &mut Dice) -> Op {
    let ino = 2 + dice.roll(2);
    match dice.roll(4) {
        0 => Op::Truncate { ino, size: dice.roll(20) },
        1 => Op::Write { ino, offset: dice.roll(20), data: vec![b'z'; 1 + dice.roll(7) as usize].into() },
        2 => Op::Unlink { parent: ROOT_INO, name: ["f", "g"][dice.roll(2) as usize].into() },
        _ => create(["f", "g"][dice.roll(2) as usize]),
    }
}

/// Would catch: an operation that the host filled in on each of three branches, in batches with
/// whatever else was waiting, taken by the recount for two. The parent and two forks of it send the
/// same questions under the same numbers at the same time, appends and times left to the host among
/// them, while others on each branch write, cut, remove and make the same files.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_host_filled_in_on_three_branches_at_once_is_one_operation_each() {
    for seed in 1..=6u64 {
        let dir = Scratch::new(&format!("at-once-{seed}"));
        let volume = open(&dir.0.join("log"));
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let (_, a) = attached(&volume, hello(1, "a", None)).await;
        attached(&volume, hello(2, "c", None)).await;
        done(&volume, 1, 1, create("f"), Fill::default()).await;
        done(&volume, 1, 2, create("g"), Fill::default()).await;
        let seen = done(&volume, 1, 3, Op::Write { ino: 2, offset: 0, data: "0123456789".into() }, Fill::default()).await;
        // Two forks of that point, each speaking in the parent's session, as for what was under way.
        let (_, b) = attached(&volume, memory(3, "b", 1, Some(a.session), seen, &a, 0)).await;
        let (_, e) = attached(&volume, memory(4, "e", 1, Some(a.session), seen, &a, 0)).await;
        assert!(b.branch != e.branch && b.session == a.session && e.session == a.session);
        let mut asked = Vec::new();
        for counter in 4..300u64 {
            let (op, fill) = question(&mut dice);
            // The same question on each branch, and other operations in between.
            let mut jobs = vec![(1, counter, op.clone(), fill), (3, counter, op.clone(), fill), (4, counter, op, fill)];
            jobs.push((2, counter, other(&mut dice), Fill::default()));
            jobs.push((3, 10_000 + counter, other(&mut dice), Fill::default()));
            jobs.push((4, 20_000 + counter, other(&mut dice), Fill::default()));
            for (conn, counter, op, fill) in jobs {
                let volume = volume.clone();
                asked.push(tokio::spawn(async move { volume.commit(conn, counter, op, fill).await }));
            }
            if dice.roll(4) == 0 {
                tokio::task::yield_now().await;
            }
        }
        for one in asked {
            let _ = one.await.unwrap();
        }
        // How many operations were done on more than one branch, and how many of those are not the same bytes.
        let store = volume.store().await;
        let mut ops: HashMap<OpId, Vec<Op>> = HashMap::new();
        for info in store.branches() {
            let cut = info.parent.map_or(0, |cut| cut.seq);
            for record in store.tail(info.id, cut, usize::MAX).unwrap() {
                ops.entry(record.id).or_default().push(record.op);
            }
        }
        drop(store);
        let shared = ops.values().filter(|ops| ops.len() > 1).count();
        let filled = ops.values().filter(|ops| ops.len() > 1 && ops.iter().any(|op| *op != ops[0])).count();
        eprintln!("seed {seed}: {shared} operations on more than one branch, {filled} of them filled in otherwise; {} batches", volume.batches());
        assert!(filled > 20, "too tame");
        recount(&volume).await;
    }
}
