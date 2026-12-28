//! The recount's rule for one operation id, judged against an oracle that tries every question
//! the host could have filled in, on many small random volumes; and stores that tell their
//! branches or their records other than they are.
//!
//! The oracle knows nothing of the recount's code. A question is a record's operation with, for
//! a write, its offset named or left to the host ("the end"), and for a setattr each time absent,
//! named, or left to the host ("now"). The host fills it in as `committer.rs` does: the end is
//! where the file ends just before the record on its own branch, "now" is the record's own time.

use fools_host::check::{alike, check};
use fools_store::{
    Attr, BranchId, BranchInfo, Committed, DirEntry, Error, Ino, MemStore, Op, OpId, OpResult, Record, Request, Result, Seq, Store, Version, ROOT_INO,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

const MAIN: BranchId = BranchId::MAIN;
/// The session whose numbers the branches share.
const SHARED: u128 = 8;
/// The directory every volume has besides the root.
const DIR: Ino = 4;
/// How many records the store reads at a time, as the recount asks for them.
const PAGE: u64 = 4096;

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) % sides
    }

    fn pick<T: Clone>(&mut self, of: &[T]) -> T {
        of[self.roll(of.len() as u64) as usize].clone()
    }
}

fn create(name: &str) -> Op {
    Op::Create { parent: ROOT_INO, name: name.to_owned().into(), mode: 0o644 }
}

fn write(ino: Ino, offset: u64, data: &str) -> Op {
    Op::Write { ino, offset, data: data.to_owned().into() }
}

fn set(atime_ns: Option<i64>, mtime_ns: Option<i64>) -> Op {
    Op::SetAttr { ino: 2, mode: None, atime_ns, mtime_ns }
}

fn size(store: &impl Store, branch: BranchId, ino: Ino) -> u64 {
    store.getattr(Version { branch, seq: store.tip(branch).unwrap() }, ino).map_or(0, |attr| attr.size)
}

/// A volume of a few branches, each cut anywhere in what its parent had, where files grow and
/// shrink, and where operations 1 and 2 of one session are done on several branches: the same
/// question, or one that differs in what the host fills in, or in anything else.
fn volume(seed: u64) -> MemStore {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut store = MemStore::new();
    let mut counter = 0;
    let mut other = |store: &mut MemStore, branch, op, time_ns| {
        counter += 1;
        let _ = store.commit(Request { branch, id: OpId { session: 1, counter }, time_ns, op });
    };
    other(&mut store, MAIN, create("f"), 0);
    other(&mut store, MAIN, create("g"), 0);
    other(&mut store, MAIN, Op::Mkdir { parent: ROOT_INO, name: "d".into(), mode: 0o755 }, 0);
    let bases = [any(&mut dice, &store, MAIN, 1), any(&mut dice, &store, MAIN, 1)];
    for _ in 0..8 + dice.roll(12) {
        let branches = store.branches();
        let branch = BranchId(dice.roll(branches.len() as u64));
        let time_ns = dice.pick(&[1, 2, 3]);
        match dice.roll(10) {
            0 | 1 if branches.len() < 5 => {
                let info = &branches[branch.0 as usize];
                let base = info.parent.map_or(0, |cut| cut.seq);
                let at = base + dice.roll(info.tip - base + 1);
                store.branch(branch, at, &format!("mch_{}", branches.len())).unwrap();
            }
            2..=4 => {
                let ino = dice.pick(&[2, 3]);
                let (parent, name) = (dice.pick(&[ROOT_INO, DIR]), dice.pick(&["a", "b"]));
                let op = match dice.roll(5) {
                    0 => Op::Truncate { ino, size: dice.roll(12) },
                    1 | 2 => write(ino, dice.roll(12), &"z".repeat(1 + dice.roll(4) as usize)),
                    3 => Op::Create { parent, name: name.into(), mode: 0o644 },
                    _ => Op::Mkdir { parent, name: name.into(), mode: 0o755 },
                };
                other(&mut store, branch, op, time_ns);
            }
            _ => {
                let counter = dice.pick(&[1, 2]);
                // Mostly the question of this number again, as the host may fill it in; at times another.
                let op = match dice.roll(5) {
                    0 => any(&mut dice, &store, branch, time_ns),
                    _ => again(&mut dice, &bases[counter as usize - 1], &store, branch, time_ns),
                };
                let _ = store.commit(Request { branch, id: OpId { session: SHARED, counter }, time_ns, op });
            }
        }
    }
    store
}

/// Any operation of a few kinds on few files, as it could stand in a record on `branch` at `time_ns`.
fn any(dice: &mut Dice, store: &MemStore, branch: BranchId, time_ns: i64) -> Op {
    let place = |dice: &mut Dice| (dice.pick(&[ROOT_INO, DIR]), fools_store::Bytes::from(dice.pick(&["a", "b"])));
    match dice.roll(32) {
        0..=9 => {
            let ino = dice.pick(&[2, 2, 3]);
            let offset = match dice.roll(3) {
                0 => size(store, branch, ino),
                _ => dice.pick(&[0, 4, 8, 10, 12]),
            };
            write(ino, offset, dice.pick(&["x", "x", "y"]))
        }
        10..=16 => {
            let mut time = || match dice.roll(4) {
                0 => None,
                1 => Some(time_ns),
                _ => Some(dice.pick(&[1, 2, 3])),
            };
            let (atime_ns, mtime_ns) = (time(), time());
            Op::SetAttr { ino: dice.pick(&[2, 2, 3]), mode: dice.pick(&[None, None, Some(0o600)]), atime_ns, mtime_ns }
        }
        17 | 18 => Op::Truncate { ino: dice.pick(&[2, 2, 3]), size: dice.pick(&[1, 2]) },
        19..=21 => {
            let (parent, name) = place(dice);
            Op::Create { parent, name, mode: dice.pick(&[0o644, 0o644, 0o600]) }
        }
        22 | 23 => {
            let (parent, name) = place(dice);
            Op::Mkdir { parent, name, mode: dice.pick(&[0o755, 0o755, 0o700]) }
        }
        24 | 25 => {
            let (parent, name) = place(dice);
            Op::Unlink { parent, name }
        }
        26 | 27 => {
            let (parent, name) = place(dice);
            Op::Rmdir { parent, name }
        }
        _ => {
            let ((parent, name), (new_parent, new_name)) = (place(dice), place(dice));
            Op::Rename { parent, name, new_parent, new_name }
        }
    }
}

/// `base` again, with what the host may fill in as it could stand in a record on `branch` at
/// `time_ns`: the end of the file there, or the offset or the times named, or another time.
fn again(dice: &mut Dice, base: &Op, store: &MemStore, branch: BranchId, time_ns: i64) -> Op {
    match base.clone() {
        Op::Write { ino, offset, data } => {
            let offset = match dice.roll(4) {
                0 | 1 => size(store, branch, ino),
                2 => offset,
                _ => dice.pick(&[0, 4, 8, 10, 12]),
            };
            Op::Write { ino, offset, data }
        }
        Op::SetAttr { ino, mode, atime_ns, mtime_ns } => {
            let mut time = |named: Option<i64>| match (named, dice.roll(8)) {
                (_, 0) => None,
                (_, 1) => Some(dice.pick(&[1, 2, 3])),
                (None, _) => None,
                (Some(_), 2..=4) => Some(time_ns),
                (Some(named), _) => Some(named),
            };
            let (atime_ns, mtime_ns) = (time(atime_ns), time(mtime_ns));
            Op::SetAttr { ino, mode, atime_ns, mtime_ns }
        }
        other => other,
    }
}

/// A record of the own part of a branch, with the branch.
type Placed = (BranchId, Record);

/// Every record of every branch's own part, by id, each id's in the order the recount reads them.
fn by_id(store: &impl Store) -> BTreeMap<OpId, Vec<Placed>> {
    let mut ids: BTreeMap<OpId, Vec<Placed>> = BTreeMap::new();
    for info in store.branches() {
        let cut = info.parent.map_or(0, |cut| cut.seq);
        for record in store.tail(info.id, cut, usize::MAX).unwrap() {
            ids.entry(record.id).or_default().push((info.id, record));
        }
    }
    ids
}

#[derive(Clone, Copy, Debug)]
enum Offset {
    Named(u64),
    End,
}

#[derive(Clone, Copy, Debug)]
enum When {
    Absent,
    Named(i64),
    Now,
}

/// What a machine could have sent: a record's operation, with what the host fills in left open.
#[derive(Clone, Debug)]
struct Question {
    op: Op,
    offset: Offset,
    atime: When,
    mtime: When,
}

/// Every question whose filling-in could have given `op`, and more.
fn questions(op: &Op) -> Vec<Question> {
    let whens = |time: Option<i64>| match time {
        None => vec![When::Absent],
        Some(time) => vec![When::Named(time), When::Now],
    };
    let plain = Question { op: op.clone(), offset: Offset::Named(0), atime: When::Absent, mtime: When::Absent };
    match op {
        Op::Write { offset, .. } => [Offset::Named(*offset), Offset::End].map(|offset| Question { offset, ..plain.clone() }).to_vec(),
        Op::SetAttr { atime_ns, mtime_ns, .. } => {
            let mut all = Vec::new();
            for atime in whens(*atime_ns) {
                for mtime in whens(*mtime_ns) {
                    all.push(Question { atime, mtime, ..plain.clone() });
                }
            }
            all
        }
        _ => vec![plain],
    }
}

/// Whether the host, asked `question`, would have stored this record where it is.
fn gives(store: &impl Store, question: &Question, (branch, record): &Placed) -> bool {
    let at = |when: When| match when {
        When::Absent => None,
        When::Named(time) => Some(time),
        When::Now => Some(record.time_ns),
    };
    let filled = match &question.op {
        Op::Write { ino, data, .. } => {
            let offset = match question.offset {
                Offset::Named(offset) => offset,
                Offset::End => store.getattr(Version { branch: *branch, seq: record.seq - 1 }, *ino).map_or(0, |attr| attr.size),
            };
            Op::Write { ino: *ino, offset, data: data.clone() }
        }
        Op::SetAttr { ino, mode, .. } => Op::SetAttr { ino: *ino, mode: *mode, atime_ns: at(question.atime), mtime_ns: at(question.mtime) },
        other => other.clone(),
    };
    filled == record.op
}

/// Whether one question could have given every one of `records`.
fn one_for_all(store: &impl Store, records: &[Placed]) -> bool {
    questions(&records[0].1.op).iter().any(|question| records.iter().all(|record| gives(store, question, record)))
}

fn one_for_both(store: &impl Store, one: &Placed, other: &Placed) -> bool {
    one_for_all(store, &[one.clone(), other.clone()])
}

fn told(store: &impl Store) -> String {
    let mut said = String::new();
    for info in store.branches() {
        said += &format!("branch {} from {:?}:\n", info.id.0, info.parent);
        let cut = info.parent.map_or(0, |cut| cut.seq);
        for record in store.tail(info.id, cut, usize::MAX).unwrap() {
            said += &format!("  {} {:?} at {} {:?}\n", record.seq, (record.id.session, record.id.counter), record.time_ns, record.op);
        }
    }
    said
}

/// How many volumes: `FOOLS_ORACLE_SEEDS`, or twenty thousand.
fn seeds() -> u64 {
    std::env::var("FOOLS_ORACLE_SEEDS").map_or(20_000, |seeds| seeds.parse().unwrap())
}

/// Would catch: a rule that takes a record for the operation of those of its id before it where no
/// one question could have given them all, or that takes it for another where one could. The
/// recount takes the records of an id in turn, each with those it took before, and tells one fault
/// for each that it cannot take.
#[test]
fn the_recount_tells_a_fault_for_each_record_that_no_question_gives_with_those_taken_before_it() {
    let (mut cases, mut shared, mut apart, mut wrong) = (0, 0, 0, Vec::new());
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for seed in 1..=seeds() {
        let store = volume(seed);
        let mut expected = 0;
        for records in by_id(&store).values().filter(|records| records.len() > 1) {
            cases += 1;
            *kinds.entry(format!("{:?}", records[0].1.op).split([' ', '{']).next().unwrap().to_owned()).or_default() += 1;
            let mut taken = vec![records[0].clone()];
            for record in &records[1..] {
                taken.push(record.clone());
                if one_for_all(&store, &taken) {
                    shared += 1;
                } else {
                    taken.pop();
                    apart += 1;
                    expected += 1;
                }
            }
        }
        let report = check(&store).unwrap();
        if report.found() != expected {
            wrong.push(format!("seed {seed}: the recount found {}, the oracle {expected}: {:?}\n{}", report.found(), report.faults, told(&store)));
        }
    }
    eprintln!(
        "{cases} ids on several branches, by the kind of the first: {kinds:?}; {shared} records one question gives with those taken before, {apart} not"
    );
    assert!(shared > 1000 && apart > 1000, "too tame");
    assert!(wrong.is_empty(), "{} of {} volumes disagree; the first:\n{}", wrong.len(), seeds(), wrong[0]);
}

/// Would catch: `alike` taking two records for one operation where no one question could have
/// given both, or for two where one could; for every two records of an id, not only the first.
#[test]
fn alike_says_what_the_oracle_says_of_every_two_records_of_an_id() {
    let mut wrong = Vec::new();
    for seed in 1..=seeds() / 4 {
        let store = volume(seed);
        for records in by_id(&store).values() {
            for one in records {
                for other in records {
                    let (said, oracle) = (alike(&store, (one.0, &one.1), (other.0, &other.1)), one_for_both(&store, one, other));
                    if said != oracle {
                        wrong.push(format!("seed {seed}: alike says {said} of {one:?} and {other:?}\n{}", told(&store)));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} pairs disagree; the first:\n{}", wrong.len(), wrong[0]);
}

/// Would catch: a recount that says "one question could have given all the records of each
/// operation id" of a volume where none could, because it holds each record to the first alone;
/// or one that finds a fault where one question gives them all.
#[test]
fn the_recount_says_sound_only_where_one_question_could_have_given_all_the_records_of_each_id() {
    let (mut wrong, mut three) = (Vec::new(), 0);
    for seed in 1..=seeds() {
        let store = volume(seed);
        three += by_id(&store).values().filter(|records| records.len() > 2).count();
        let oracle = by_id(&store).values().all(|records| one_for_all(&store, records));
        let sound = check(&store).unwrap().sound();
        if sound != oracle {
            wrong.push(format!(
                "seed {seed}: the recount says sound: {sound}; one question gives all of each id's records: {oracle}\n{}",
                told(&store)
            ));
        }
    }
    eprintln!("{three} ids with three records or more");
    assert!(three as u64 * 20 > seeds(), "too tame: {three} ids with three records or more");
    assert!(wrong.is_empty(), "{} of {} volumes are judged wrongly; the first:\n{}", wrong.len(), seeds(), wrong[0]);
}

/// A file of ten bytes, and three forks of that point. On the second the file grows to fifteen
/// bytes and on the third to twelve, each in a session of its own; then each fork does operation 1
/// of session 8, as `ops` says, at the time `times` says.
fn three_forks(ops: [Op; 3], times: [i64; 3]) -> MemStore {
    let mut store = MemStore::new();
    let id = |session, counter| OpId { session, counter };
    store.commit(Request { branch: MAIN, id: id(7, 1), time_ns: 0, op: create("lines") }).unwrap();
    let cut = store.commit(Request { branch: MAIN, id: id(7, 2), time_ns: 0, op: write(2, 0, "0123456789") }).unwrap().seq;
    let forks = ["mch_one", "mch_two", "mch_three"].map(|key| store.branch(MAIN, cut, key).unwrap());
    store.commit(Request { branch: forks[1], id: id(9, 1), time_ns: 0, op: write(2, 10, "abcde") }).unwrap();
    store.commit(Request { branch: forks[2], id: id(10, 1), time_ns: 0, op: write(2, 10, "ab") }).unwrap();
    for ((branch, op), time_ns) in forks.into_iter().zip(ops).zip(times) {
        store.commit(Request { branch, id: id(SHARED, 1), time_ns, op }).unwrap();
    }
    store
}

/// Would catch: three records of one id held each to the first alone. The first fork appended
/// at 10, its end; the second wrote at 10, which is not its end (15), so the machine named 10;
/// the third appended at 12, its end. The first and the second could be one question (offset 10),
/// and the first and the third (an append), but nothing gives the second and the third: two
/// memories used one number.
#[test]
fn three_writes_under_one_number_that_no_one_question_could_have_given_are_not_sound() {
    let store = three_forks([write(2, 10, "x"), write(2, 10, "x"), write(2, 12, "x")], [0; 3]);
    let records = &by_id(&store)[&OpId { session: SHARED, counter: 1 }];
    assert!(!one_for_all(&store, records));
    let report = check(&store).unwrap();
    assert!(!report.sound(), "said to be sound: {report:?}");
}

/// Would catch: the same, of the times of a setattr. The first set the access time to 50 at 50,
/// "now" or named; the second to 50 at 60, so the machine named 50; the third to 70 at 70, "now"
/// or named. No one question gives the second and the third.
#[test]
fn three_setattrs_under_one_number_that_no_one_question_could_have_given_are_not_sound() {
    let store = three_forks([set(Some(50), None), set(Some(50), None), set(Some(70), None)], [50, 60, 70]);
    let records = &by_id(&store)[&OpId { session: SHARED, counter: 1 }];
    assert!(!one_for_all(&store, records));
    let report = check(&store).unwrap();
    assert!(!report.sound(), "said to be sound: {report:?}");
}

/// A store that tells its branches, or its records, other than they are.
struct Lying<F, G> {
    store: MemStore,
    records: F,
    branches: G,
}

impl<F, G> Store for Lying<F, G>
where
    F: Fn(&MemStore, BranchId, Seq, usize) -> Result<Vec<Record>> + Send + Sync,
    G: Fn(&mut Vec<BranchInfo>) + Send + Sync,
{
    fn commit_batch(&mut self, requests: Vec<Request>) -> Result<Vec<Result<Committed>>> {
        self.store.commit_batch(requests)
    }
    fn branch(&mut self, parent: BranchId, at: Seq, key: &str) -> Result<BranchId> {
        self.store.branch(parent, at, key)
    }
    fn branches(&self) -> Vec<BranchInfo> {
        let mut branches = self.store.branches();
        (self.branches)(&mut branches);
        branches
    }
    fn tip(&self, branch: BranchId) -> Result<Seq> {
        self.store.tip(branch)
    }
    fn lookup(&self, at: Version, parent: Ino, name: &[u8]) -> Result<Attr> {
        self.store.lookup(at, parent, name)
    }
    fn getattr(&self, at: Version, ino: Ino) -> Result<Attr> {
        self.store.getattr(at, ino)
    }
    fn readdir(&self, at: Version, ino: Ino) -> Result<Vec<DirEntry>> {
        self.store.readdir(at, ino)
    }
    fn read(&self, at: Version, ino: Ino, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.store.read(at, ino, offset, len)
    }
    fn tail(&self, branch: BranchId, after: Seq, limit: usize) -> Result<Vec<Record>> {
        (self.records)(&self.store, branch, after, limit)
    }
}

/// Four records on the main branch, and a fork cut at 2 with two of its own.
fn small() -> MemStore {
    let mut store = MemStore::new();
    for counter in 1..=4 {
        store.commit(Request { branch: MAIN, id: OpId { session: 7, counter }, time_ns: 0, op: create(&counter.to_string()) }).unwrap();
    }
    let fork = store.branch(MAIN, 2, "mch_fork").unwrap();
    for counter in 1..=2 {
        store.commit(Request { branch: fork, id: OpId { session: 9, counter }, time_ns: 0, op: create(&format!("f{counter}")) }).unwrap();
    }
    store
}

/// Would catch: a recount that reads for as long as the store gives, though the store itself says
/// where the branch ends. The list of branches tells a tip of the largest number there is, and
/// `tip` tells 4; past 4, `tail` makes records up, in order, until it has made a hundred pages of them.
#[test]
fn a_history_that_never_ends_is_not_read_far_past_the_tip_the_store_tells() {
    let made = AtomicU64::new(0);
    let most = 100 * PAGE;
    let records = |store: &MemStore, branch: BranchId, after: Seq, limit: usize| {
        if branch != MAIN || after < 4 {
            return store.tail(branch, after, limit);
        }
        let more = (limit as u64).min(most.saturating_sub(made.load(Ordering::SeqCst)));
        if more == 0 {
            return Err(Error::InvalidArgument("made up enough"));
        }
        made.fetch_add(more, Ordering::SeqCst);
        let record = |seq| Record { seq, id: OpId { session: 99, counter: seq }, time_ns: 0, op: Op::Noop, result: OpResult::Done };
        Ok((after + 1..=after + more).map(record).collect())
    };
    let lie = |branches: &mut Vec<BranchInfo>| branches[0].tip = u64::MAX;
    let report = check(&Lying { store: small(), records, branches: lie }).unwrap();
    let made = made.load(Ordering::SeqCst);
    assert!(made <= PAGE, "the recount read {made} records past the tip the store tells, and then: {:?}", report.faults);
}

/// Would catch: a recount that finds a store with no branch at all sound, where every volume has
/// its main branch.
#[test]
fn a_store_that_tells_no_branch_is_not_sound() {
    let records = |store: &MemStore, branch: BranchId, after: Seq, limit: usize| store.tail(branch, after, limit);
    let report = check(&Lying { store: small(), records, branches: |branches: &mut Vec<BranchInfo>| branches.clear() }).unwrap();
    assert!(!report.sound(), "{report:?}");
}

/// A store whose `tail` gives the first records again whatever it is asked for: the recount ends,
/// and tells the fault.
///
/// Would catch: a recount that takes whatever version comes next, and so reads such a store for
/// ever. It is run aside and given a minute, so that this is a test that fails and not one that
/// never ends.
#[test]
fn a_store_that_gives_the_same_page_again_is_read_to_an_end() {
    let (done, report) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let records = |store: &MemStore, branch: BranchId, _after: Seq, limit: usize| store.tail(branch, 0, limit);
        let _ = done.send(check(&Lying { store: small(), records, branches: |_: &mut Vec<BranchInfo>| {} }).unwrap());
    });
    let report = report.recv_timeout(std::time::Duration::from_secs(60)).expect("the recount did not end in a minute");
    assert!(!report.sound());
    assert!(report.faults.iter().any(|fault| fault.contains("after version")), "{:?}", report.faults);
}

// ---- What the recount's own tests leave open: each passes now, and fails with a bug planted in check.rs ----

/// The faults of `store` with its branches told as `lie` leaves them.
fn faults_told(store: MemStore, lie: impl Fn(&mut Vec<BranchInfo>) + Send + Sync) -> Vec<String> {
    let records = |store: &MemStore, branch: BranchId, after: Seq, limit: usize| store.tail(branch, after, limit);
    check(&Lying { store, records, branches: lie }).unwrap().faults
}

/// Would catch: a fork told as cut above its own tip passed, when its parent has that version: what
/// it has from its parent then ends before the cut, and nothing else tells it.
#[test]
fn a_fork_told_as_cut_above_its_own_tip_is_found() {
    let mut store = MemStore::new();
    for counter in 1..=4 {
        store.commit(Request { branch: MAIN, id: OpId { session: 7, counter }, time_ns: 0, op: create(&counter.to_string()) }).unwrap();
    }
    store.branch(MAIN, 2, "mch_fork").unwrap();
    let said = faults_told(store, |branches| branches[1].parent = Some(Version { branch: MAIN, seq: 3 }));
    assert_eq!(said, ["branch 1 \"mch_fork\": it was cut at version 3, above its own tip 2"]);
}

/// Would catch: a second branch with neither a key nor a parent taken for a main branch.
#[test]
fn a_second_branch_with_neither_key_nor_parent_is_found() {
    let said = faults_told(small(), |branches| {
        branches[1].key = None;
        branches[1].parent = None;
    });
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("branch 1: it has the key None and the parent None"), "{said:?}");
}

/// Would catch: the branch of a volume's name cut at the beginning of a fork passed.
#[test]
fn the_branch_of_the_name_cut_from_a_fork_is_found() {
    let mut store = MemStore::new();
    store.commit(Request { branch: MAIN, id: OpId { session: 7, counter: 1 }, time_ns: 0, op: create("x") }).unwrap();
    let fork = store.branch(MAIN, 1, "mch_fork").unwrap();
    store.branch(fork, 0, &format!("volume:{:032x}", 7)).unwrap();
    let said = check(&store).unwrap().faults;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].ends_with("is not an empty branch cut from the main one at its beginning"), "{said:?}");
}

/// Would catch: at most eight faults told in all, not of each branch. Two forks of one point each
/// used five numbers of the main branch for other operations.
#[test]
fn eight_faults_are_told_of_each_branch_not_of_all() {
    let mut store = MemStore::new();
    let id = |counter| OpId { session: 7, counter };
    store.commit(Request { branch: MAIN, id: id(1), time_ns: 0, op: create("before") }).unwrap();
    let forks = ["mch_one", "mch_two"].map(|key| store.branch(MAIN, 1, key).unwrap());
    for counter in 2..7 {
        store.commit(Request { branch: MAIN, id: id(counter), time_ns: 0, op: create(&format!("main {counter}")) }).unwrap();
        for fork in forks {
            store.commit(Request { branch: fork, id: id(counter), time_ns: 0, op: create(&format!("{} {counter}", fork.0)) }).unwrap();
        }
    }
    let report = check(&store).unwrap();
    assert_eq!((report.faults.len(), report.untold), (10, 0), "{:?}", report.faults);
}

/// Whether the recount tells two operations under one number when two forks of one point did
/// `one` and `other` under it: the store holds a `Noop` for each, and tells it as the operation.
fn told_apart(one: Op, other: Op) -> bool {
    let mut store = MemStore::new();
    let forks = ["mch_one", "mch_two"].map(|key| store.branch(MAIN, 0, key).unwrap());
    for fork in forks {
        store.commit(Request { branch: fork, id: OpId { session: SHARED, counter: 1 }, time_ns: 0, op: Op::Noop }).unwrap();
    }
    let told = [(forks[0], one), (forks[1], other)];
    let records = move |store: &MemStore, branch: BranchId, after: Seq, limit: usize| {
        let mut records = store.tail(branch, after, limit)?;
        for record in &mut records {
            if let Some((_, op)) = told.iter().find(|(fork, _)| *fork == branch && record.seq == 1) {
                record.op = op.clone();
            }
        }
        Ok(records)
    };
    !check(&Lying { store, records, branches: |_: &mut Vec<BranchInfo>| {} }).unwrap().sound()
}

/// Would catch: a print that leaves out a file, a directory or a mode, so that two operations
/// that differ in it alone pass for one.
#[test]
fn operations_that_differ_in_one_file_directory_or_mode_alone_are_two() {
    let name = || fools_store::Bytes::from("a");
    let create = |parent, mode| Op::Create { parent, name: name(), mode };
    let mkdir = |parent, mode| Op::Mkdir { parent, name: name(), mode };
    let rename = |parent, new_parent| Op::Rename { parent, name: name(), new_parent, new_name: "b".into() };
    let set = |ino| Op::SetAttr { ino, mode: Some(0o600), atime_ns: None, mtime_ns: None };
    let pairs = [
        (set(2), set(3)),
        (create(ROOT_INO, 0o644), create(ROOT_INO, 0o600)),
        (create(ROOT_INO, 0o644), create(DIR, 0o644)),
        (mkdir(ROOT_INO, 0o755), mkdir(ROOT_INO, 0o700)),
        (mkdir(ROOT_INO, 0o755), mkdir(DIR, 0o755)),
        (Op::Unlink { parent: ROOT_INO, name: name() }, Op::Unlink { parent: DIR, name: name() }),
        (Op::Rmdir { parent: ROOT_INO, name: name() }, Op::Rmdir { parent: DIR, name: name() }),
        (rename(ROOT_INO, ROOT_INO), rename(DIR, ROOT_INO)),
        (rename(ROOT_INO, ROOT_INO), rename(ROOT_INO, DIR)),
        (Op::Truncate { ino: 2, size: 1 }, Op::Truncate { ino: 3, size: 1 }),
    ];
    for (one, other) in pairs {
        assert!(told_apart(one.clone(), other.clone()), "{one:?} {other:?}");
    }
    // And one operation told twice is one.
    assert!(!told_apart(set(2), set(2)));
}

/// Would catch: random volumes too tame to judge the rule by, where what the rule is for is rare:
/// an id whose writes are each at their file's end, at offsets that differ, that one question
/// gives; an id of four records or more; a setattr with both times. The guards above count records
/// in general: with every write sent again at the first one's offset unless the dice give another,
/// the tests above all passed, on 12 such ids in twenty thousand volumes where there are 365.
#[test]
fn the_random_volumes_have_what_the_rule_is_for() {
    let (mut elsewhere, mut four, mut both) = (0, 0, 0);
    for seed in 1..=seeds() {
        let store = volume(seed);
        for records in by_id(&store).values().filter(|records| records.len() > 1) {
            four += usize::from(records.len() > 3);
            both += records.iter().filter(|(_, record)| matches!(record.op, Op::SetAttr { atime_ns: Some(_), mtime_ns: Some(_), .. })).count();
            let ends: Vec<Option<u64>> = records
                .iter()
                .map(|(branch, record)| match record.op {
                    Op::Write { ino, offset, .. } => {
                        let end = store.getattr(Version { branch: *branch, seq: record.seq - 1 }, ino).ok().map(|attr| attr.size);
                        end.filter(|&end| end == offset)
                    }
                    _ => None,
                })
                .collect();
            let apart = ends.iter().all(Option::is_some) && ends.iter().any(|end| *end != ends[0]);
            elsewhere += usize::from(apart && one_for_all(&store, records));
        }
    }
    eprintln!(
        "{elsewhere} ids whose writes are each at their end at offsets that differ, {four} of four records or more, {both} setattrs with both times"
    );
    let enough = (seeds() / 200).max(1) as usize;
    assert!(elsewhere >= enough && four >= enough && both >= enough, "too tame: {elsewhere}, {four}, {both}");
}

/// Would catch: a recount that tells as many faults as the oracle finds records it cannot take, but
/// of other records: the count above alone would pass it. Each fault names the branch and the
/// version of the record it is told of; they must be those the oracle cannot take.
#[test]
fn the_recount_tells_the_very_records_that_no_question_gives_with_those_taken_before_them() {
    let mut wrong = Vec::new();
    for seed in 1..=seeds() / 4 {
        let store = volume(seed);
        let mut expected = Vec::new();
        for records in by_id(&store).values() {
            let mut taken = vec![records[0].clone()];
            for record in &records[1..] {
                taken.push(record.clone());
                if !one_for_all(&store, &taken) {
                    let (branch, record) = taken.pop().unwrap();
                    expected.push((branch.0, record.seq));
                }
            }
        }
        let place = |fault: &String| {
            let branch = fault.strip_prefix("branch ")?.split([' ', ':']).next()?.parse::<u64>().ok()?;
            let seq = fault.split(" is at version ").nth(1)?.split(' ').next()?.parse::<u64>().ok()?;
            Some((branch, seq))
        };
        let mut said: Vec<(u64, u64)> = check(&store).unwrap().faults.iter().map(|fault| place(fault).unwrap_or((u64::MAX, 0))).collect();
        expected.sort_unstable();
        said.sort_unstable();
        if said != expected {
            wrong.push(format!("seed {seed}: the recount told {said:?}, the oracle {expected:?}\n{}", told(&store)));
        }
    }
    assert!(wrong.is_empty(), "{} volumes disagree; the first:\n{}", wrong.len(), wrong[0]);
}
