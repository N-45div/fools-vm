//! The history check (`fools_host::history`) held to histories made by hand in a `MemStore`: a log,
//! and the journals the witnesses would have written of it. One history is good, and must be found
//! sound and counted whole. Each of the others is that history with one thing changed, and must be
//! found with the class of fault that thing is, and with no other but what follows from it.
//!
//! The good history. Two machines are created on the main branch: A appends to `proof/a` and reads
//! `proof/b`, B the other way round. A is forked alone as F while its third append is under way:
//! F's branch is cut, the main branch then has the line, and F's daemon sends the append again, so
//! that F's branch has it too. A and B are then held and started again together as A2 and B2, in a
//! universe. All five go on: A and B on the main branch, F on its own branch where `proof/b` stands
//! still, A2 and B2 in the universe where each sees the other's file grow. The reads are where the
//! history needs them, not after every fourth append as the witness has them: the check holds a
//! read to the appends around it, not to a place.

use fools_host::fleet::{Member, Universe};
use fools_host::history::{check, Machine, Report};
use fools_proto::witness::{self, Entry, LINE};
use fools_store::{BranchId, Bytes, Committed, Ino, MemStore, Op, OpId, OpResult, Request, Seq, Store, Version, ROOT_INO};
use std::collections::BTreeMap;

const MAIN: BranchId = BranchId::MAIN;
/// Bytes of a line.
const L: u64 = LINE as u64;

const FILE_A: &str = "proof/a";
const FILE_B: &str = "proof/b";
/// The file of a machine created at the end that is not a second writer of A's.
const FILE_C: &str = "proof/c";

/// The witnesses, in the order the run starts them.
const A: usize = 0;
const B: usize = 1;
const F: usize = 2;
const A2: usize = 3;
const B2: usize = 4;
/// The copies of A and B of a second start of the fleet, where a history has one.
const A3: usize = 5;
const B3: usize = 6;

/// The tags the witnesses draw, told apart at a glance in a fault.
const TAG_A: u64 = 0xaaaa_0000_0000_0001;
const TAG_B: u64 = 0xbbbb_0000_0000_0002;
const TAG_F: u64 = 0xffff_0000_0000_0003;
const TAG_A2: u64 = 0xa2a2_0000_0000_0004;
const TAG_B2: u64 = 0xb2b2_0000_0000_0005;
const TAG_C: u64 = 0xcccc_0000_0000_0006;
const TAG_A3: u64 = 0xa3a3_0000_0000_0007;
const TAG_B3: u64 = 0xb3b3_0000_0000_0008;

/// What an append that failed is answered.
const EIO: i32 = 5;

/// The hold A and B are captured under as a fleet.
const TOKEN: u128 = 0x0123_4567_89ab_cdef_0123_4567_89ab_cdef;

/// The words the manifest has for the copies of the fleet's first start, and of its second.
const START_0: &str = "start-0";
const START_1: &str = "start-1";

/// The one thing changed in the good history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plant {
    Nothing,
    /// A's third append is in the log at the version F's branch is cut at. F's daemon sends it
    /// again, and F's branch answers it from its own history: nothing was under way.
    DoneAtCut,
    /// A's last append returns, and the log does not have it.
    Dropped,
    /// A's last append is in the log, and its witness is never answered: its journal has no entry
    /// for it, and ends at the count before.
    Unanswered,
    /// F's third line of its own is in the log with A's tag.
    Foreign,
    /// A machine created at the end, C, appends one line to A's file.
    TwoWriters,
    /// F's second read is served from the main branch as it is then.
    ReadFromParent,
    /// A2's first read is served from the universe as it was cut.
    ReadStale,
    /// B2's first read, before an append of its own, is served from the main branch as it was
    /// before the cut.
    BelowCut,
    /// B's last read ends where the log says, and gives the universe's line 5 for the main branch's.
    ReadWrong,
    /// B's last read ends where the log says with the log's last line, and the bytes before it are
    /// not the log's: its line 2 has A2's tag.
    ReadWrongBefore,
    /// F is given no branch, and goes on on the main branch.
    OnMain,
    /// F's branch is cut from a branch that was cut from the main branch, not from the main branch.
    OtherParent,
    /// F's branch is cut at 5, before A's second line is in the log, which F's memory was told of.
    EarlyCut,
    /// The fleet is started twice, and each of its four copies is given a branch of its own.
    Alone,
    /// The fleet is started twice, and its two copies of B are each in the other start's universe.
    Exchanged,
    /// B2 draws the tag A2 drew.
    SameTag,
    /// B2 draws its tag and does nothing more.
    Idle,
    /// A machine created at the end, C, with a file of its own, reads A's file and appends nothing.
    Reader,
    /// C, created at the end with a file of its own, reads A's file and then appends a line.
    Third,
    /// A says at its end that its file is a line longer than it is.
    LongerEnd,
    /// A says at its end that its file has another hash.
    OtherHash,
    /// A2's first append of its own is in the log, and is answered with an error.
    FailedThere,
    /// A2's first append of its own is not in the log, and is answered with an error.
    FailedGone,
}

/// One witness as the run keeps it: where its machine runs, what its memory has, its journal.
struct Witness {
    id: &'static str,
    parent: Option<&'static str>,
    /// The word of the fleet's start it is a copy of, if it is.
    fleet: Option<&'static str>,
    branch: BranchId,
    file: &'static str,
    other: &'static str,
    /// The tag its memory has, the count of the last line it sent, and the operation it sent it as.
    tag: u64,
    n: u64,
    sent: u64,
    journal: Vec<Entry>,
}

/// A run: the volume's log, and every witness.
struct Run {
    store: MemStore,
    /// Operations committed so far: each has an id of its own, but for one sent again.
    ops: u64,
    /// The directory `proof`.
    dir: Ino,
    /// The files' inodes. The first two are made on the main branch before any branch is cut, so
    /// they are the same on every branch.
    inos: Vec<(&'static str, Ino)>,
    witnesses: Vec<Witness>,
}

/// The inode an operation made.
fn made(committed: Committed) -> Ino {
    let OpResult::Created(ino) = committed.result else { panic!("{committed:?} made nothing") };
    ino
}

impl Run {
    /// A volume with the directory `proof` and the two files in it, empty: versions 1 to 3.
    fn new() -> Self {
        let mut run = Run { store: MemStore::new(), ops: 0, dir: ROOT_INO, inos: Vec::new(), witnesses: Vec::new() };
        run.dir = made(run.commit(MAIN, Op::Mkdir { parent: ROOT_INO, name: "proof".into(), mode: 0o755 }));
        run.create(FILE_A);
        run.create(FILE_B);
        run
    }

    /// The empty file `path`, made now in `proof` on the main branch.
    fn create(&mut self, path: &'static str) {
        let (parent, name) = (self.dir, path.trim_start_matches("proof/"));
        let ino = made(self.commit(MAIN, Op::Create { parent, name: name.into(), mode: 0o644 }));
        self.inos.push((path, ino));
    }

    fn commit(&mut self, branch: BranchId, op: Op) -> Committed {
        self.ops += 1;
        let counter = self.ops;
        self.commit_as(branch, counter, op)
    }

    /// Commits `op` as the operation numbered `counter`. One the branch's history has already is
    /// answered from it, and changes nothing.
    fn commit_as(&mut self, branch: BranchId, counter: u64, op: Op) -> Committed {
        self.store.commit(Request { branch, id: OpId { session: 1, counter }, time_ns: 0, op }).unwrap()
    }

    fn ino(&self, path: &str) -> Ino {
        self.inos.iter().find(|(file, _)| *file == path).map(|&(_, ino)| ino).unwrap()
    }

    fn tip(&self, branch: BranchId) -> Version {
        Version { branch, seq: self.store.tip(branch).unwrap() }
    }

    fn size(&self, at: Version, path: &str) -> u64 {
        self.store.getattr(at, self.ino(path)).map_or(0, |attr| attr.size)
    }

    /// The first `end` bytes of `path` at `at`.
    fn bytes(&self, at: Version, path: &str, end: u64) -> Vec<u8> {
        self.store.read(at, self.ino(path), 0, end as usize).unwrap()
    }

    /// A start of the fleet: the universe numbered `n`, cut from the main branch at `held`, and a
    /// mark for each of `copies`, a parent and the copy of it that goes on there. The service cuts
    /// a mark from the branch of the volume's name; the check reads the keys alone.
    fn universe(&mut self, n: u32, held: Seq, copies: [(&str, &str); 2]) -> BranchId {
        let universe = Universe { token: TOKEN, n };
        let branch = self.store.branch(MAIN, held, &universe.key()).unwrap();
        for (parent, machine) in copies {
            let member = Member { universe, parent: parent.into(), machine: machine.into() };
            self.store.branch(MAIN, 0, &member.key()).unwrap();
        }
        branch
    }

    /// A machine created now on the main branch. Its witness draws `tag` as it starts.
    fn start(&mut self, id: &'static str, file: &'static str, other: &'static str, tag: u64) -> usize {
        let journal = vec![Entry::Tag(tag)];
        self.witnesses.push(Witness { id, parent: None, fleet: None, branch: MAIN, file, other, tag, n: 0, sent: 0, journal });
        self.witnesses.len() - 1
    }

    /// A copy of `parent`'s memory as it is now, started as `id` on `branch`, of the fleet's start
    /// `fleet` if it is one. Its journal, its count, its tag and the operation it last sent are its
    /// parent's until its witness sees that its memory was carried on.
    fn copy(&mut self, parent: usize, id: &'static str, branch: BranchId, fleet: Option<&'static str>) -> usize {
        let of = &self.witnesses[parent];
        let copy = Witness {
            id,
            parent: Some(of.id),
            fleet,
            branch,
            file: of.file,
            other: of.other,
            tag: of.tag,
            n: of.n,
            sent: of.sent,
            journal: of.journal.clone(),
        };
        self.witnesses.push(copy);
        self.witnesses.len() - 1
    }

    /// The witness sees that its memory was carried on, and draws `tag`.
    fn draw(&mut self, who: usize, tag: u64) {
        self.witnesses[who].tag = tag;
        self.note(who, Entry::Tag(tag));
    }

    fn note(&mut self, who: usize, entry: Entry) {
        self.witnesses[who].journal.push(entry);
    }

    /// The append of line `n` with `tag` on it, at the end of the witness's file on its branch, as
    /// the operation numbered `counter`.
    fn put(&mut self, who: usize, n: u64, tag: u64, counter: u64) {
        let (branch, file) = (self.witnesses[who].branch, self.witnesses[who].file);
        let (ino, offset) = (self.ino(file), self.size(self.tip(branch), file));
        self.commit_as(branch, counter, Op::Write { ino, offset, data: Bytes::copy_from_slice(&witness::line(n, tag)) });
    }

    /// The witness sends the append of its next line with `tag` on it, as a new operation, and has
    /// no answer yet.
    fn send_with(&mut self, who: usize, tag: u64) -> u64 {
        self.ops += 1;
        let (n, counter) = (self.witnesses[who].n + 1, self.ops);
        self.witnesses[who].n = n;
        self.witnesses[who].sent = counter;
        self.put(who, n, tag, counter);
        n
    }

    fn send(&mut self, who: usize) -> u64 {
        let tag = self.witnesses[who].tag;
        self.send_with(who, tag)
    }

    /// The witness's daemon sends again the append its memory was waiting for when it was carried
    /// on: the same line, as the same operation. A branch whose history has that operation answers
    /// it from there, and nothing changes.
    fn again(&mut self, who: usize) {
        let me = &self.witnesses[who];
        let (n, tag, sent) = (me.n, me.tag, me.sent);
        self.put(who, n, tag, sent);
    }

    /// The witness sends the append of its next line, and the log never has it.
    fn dropped(&mut self, who: usize) -> u64 {
        self.witnesses[who].n += 1;
        self.witnesses[who].n
    }

    /// An append that returned.
    fn append(&mut self, who: usize) {
        let n = self.send(who);
        self.note(who, Entry::Wrote(n));
    }

    /// What a read of `path` to its end at `at` finds: where it ends, its last line, and the hash of
    /// all it read.
    fn seen(&self, at: Version, path: &str) -> Entry {
        let end = self.size(at, path);
        let bytes = self.bytes(at, path, end);
        let (n, tag) = witness::read(&bytes[bytes.len() - LINE..]).unwrap();
        Entry::Read(end, n, tag, witness::hash(&bytes))
    }

    /// The witness reads the other file to its end, on its own branch as it is now.
    fn read(&mut self, who: usize) {
        let (branch, other) = (self.witnesses[who].branch, self.witnesses[who].other);
        let seen = self.seen(self.tip(branch), other);
        self.note(who, seen);
    }

    /// The witness is stopped: it reads its own file whole, on its own branch as it is now, and says
    /// so with the count of the last line its journal has an answer for.
    fn stop(&mut self, who: usize) {
        let me = &self.witnesses[who];
        let (branch, file) = (me.branch, me.file);
        let counted = |entry: &Entry| match *entry {
            Entry::Wrote(n) | Entry::Failed(n, _) => Some(n),
            _ => None,
        };
        let n = me.journal.iter().rev().find_map(counted).unwrap_or(0);
        let at = self.tip(branch);
        let length = self.size(at, file);
        let bytes = self.bytes(at, file, length);
        self.note(who, Entry::End { n, length, hash: witness::hash(&bytes) });
    }

    /// The machines as the manifest and the journals tell them.
    fn machines(&self) -> Vec<Machine> {
        self.witnesses
            .iter()
            .map(|me| Machine {
                id: me.id.into(),
                parent: me.parent.map(String::from),
                file: me.file.into(),
                other: me.other.into(),
                fleet: me.fleet.map(String::from),
                journal: Some(me.journal.iter().map(Entry::text).collect()),
            })
            .collect()
    }
}

/// The good history with `plant` changed in it: the log, and the machines.
///
/// The main branch: 1 makes `proof`, 2 and 3 the two files. A and B append in turn, 4 to 7, and
/// each reads the other's file. F's branch is cut at 7 while A's third append is under way; the
/// main branch has the line at 8, and F's branch at 8 too, where F's daemon sent it again. B
/// appends at 9 and A at 10, both read, and the two are held at 10, where the universe is cut. On
/// the main branch B and A go on to 15. F appends lines 4 to 7 of its own and reads twice;
/// `proof/b` has two lines on its branch. A2 and B2 append in turn in the universe, 11 to 15, and
/// each reads the other's file as it grows.
fn history(plant: Plant) -> (MemStore, Vec<Machine>) {
    let mut run = Run::new();
    run.start("mch_a", FILE_A, FILE_B, TAG_A);
    run.start("mch_b", FILE_B, FILE_A, TAG_B);
    for _ in 0..2 {
        run.append(A);
        run.append(B);
    }
    run.read(A);
    run.read(B);

    // A's third append is under way when its machine is forked alone. F's branch is cut, the main
    // branch then has the line, and A's memory has no answer yet. F's daemon sends the append
    // again as the same operation, which F's branch has not seen, and F's branch has the line too,
    // above the cut. Both memories are then answered, and F's witness notes it, as A's does, before
    // it looks and sees that its memory was carried on.
    if plant == Plant::DoneAtCut {
        run.send(A);
    }
    let cut = match plant {
        // Before A's second line, which is at 6.
        Plant::EarlyCut => 5,
        _ => run.tip(MAIN).seq,
    };
    let branch = match plant {
        Plant::OnMain => MAIN,
        Plant::OtherParent => {
            let spare = run.store.branch(MAIN, cut, "spare").unwrap();
            run.store.branch(spare, cut, "mch_f").unwrap()
        }
        _ => run.store.branch(MAIN, cut, "mch_f").unwrap(),
    };
    if plant != Plant::DoneAtCut {
        run.send(A);
    }
    run.copy(A, "mch_f", branch, None);
    run.again(F);
    let n = run.witnesses[A].n;
    run.note(A, Entry::Wrote(n));
    run.note(F, Entry::Wrote(n));
    run.draw(F, TAG_F);

    run.append(B);
    run.append(A);
    run.read(A);
    run.read(B);

    // A and B are held, and started again together: a universe cut where they were held, and a mark
    // for each copy. Where the fleet is started twice, A3 and B3 are the second start's copies.
    let held = run.tip(MAIN).seq;
    let twice = matches!(plant, Plant::Alone | Plant::Exchanged);
    // Where A2, B2, A3 and B3 go on.
    let places: [BranchId; 4] = match plant {
        Plant::Alone => ["mch_a2", "mch_b2", "mch_a3", "mch_b3"].map(|id| run.store.branch(MAIN, held, id).unwrap()),
        Plant::Exchanged => {
            let first = run.universe(0, held, [("mch_a", "mch_a2"), ("mch_b", "mch_b3")]);
            let second = run.universe(1, held, [("mch_a", "mch_a3"), ("mch_b", "mch_b2")]);
            [first, second, second, first]
        }
        _ => [run.universe(0, held, [("mch_a", "mch_a2"), ("mch_b", "mch_b2")]); 4],
    };
    run.copy(A, "mch_a2", places[0], Some(START_0));
    run.copy(B, "mch_b2", places[1], Some(START_0));
    run.draw(A2, TAG_A2);
    run.draw(B2, if plant == Plant::SameTag { TAG_A2 } else { TAG_B2 });
    if twice {
        run.copy(A, "mch_a3", places[2], Some(START_1));
        run.copy(B, "mch_b3", places[3], Some(START_1));
        run.draw(A3, TAG_A3);
        run.draw(B3, TAG_B3);
    }

    // A and B go on on the main branch.
    run.append(B);
    run.append(A);
    run.read(A);
    run.append(B);
    match plant {
        Plant::ReadWrong => {
            let Entry::Read(end, n, _, hash) = run.seen(run.tip(MAIN), FILE_A) else { unreachable!() };
            run.note(B, Entry::Read(end, n, TAG_A2, hash));
        }
        Plant::ReadWrongBefore => {
            let at = run.tip(MAIN);
            let Entry::Read(end, n, tag, _) = run.seen(at, FILE_A) else { unreachable!() };
            let mut bytes = run.bytes(at, FILE_A, end);
            bytes[LINE..2 * LINE].copy_from_slice(&witness::line(2, TAG_A2));
            run.note(B, Entry::Read(end, n, tag, witness::hash(&bytes)));
        }
        _ => run.read(B),
    }
    match plant {
        Plant::Dropped => {
            let n = run.dropped(A);
            run.note(A, Entry::Wrote(n));
        }
        Plant::Unanswered => {
            run.send(A);
        }
        _ => run.append(A),
    }
    run.append(B);

    // F on its own branch, where `proof/b` stands still at the lines it had at the cut.
    run.append(F);
    run.read(F);
    run.append(F);
    if plant == Plant::Foreign {
        let n = run.send_with(F, TAG_A);
        run.note(F, Entry::Wrote(n));
    } else {
        run.append(F);
    }
    if plant == Plant::ReadFromParent {
        let seen = run.seen(run.tip(MAIN), FILE_B);
        run.note(F, seen);
    } else {
        run.read(F);
    }
    run.append(F);

    // A2 and B2 in the universe.
    if plant == Plant::BelowCut {
        let seen = run.seen(Version { branch: MAIN, seq: held - 1 }, FILE_A);
        run.note(B2, seen);
    }
    if plant == Plant::Idle {
        for _ in 0..2 {
            run.append(A2);
            run.read(A2);
        }
    } else {
        run.append(B2);
        match plant {
            Plant::FailedThere => {
                let n = run.send(A2);
                run.note(A2, Entry::Failed(n, EIO));
            }
            Plant::FailedGone => {
                let n = run.dropped(A2);
                run.note(A2, Entry::Failed(n, EIO));
            }
            _ => run.append(A2),
        }
        if plant == Plant::ReadStale {
            let seen = run.seen(Version { branch: places[0], seq: held }, FILE_B);
            run.note(A2, seen);
        } else {
            run.read(A2);
        }
        run.read(B2);
        run.append(B2);
        run.append(A2);
        run.read(A2);
        run.read(B2);
        run.append(B2);
    }
    // The second start's copies, where there is one: an append and a read each.
    if twice {
        for who in [A3, B3] {
            run.append(who);
            run.read(who);
        }
    }

    // A machine created at the end, where there is one.
    match plant {
        Plant::TwoWriters => {
            let c = run.start("mch_c", FILE_A, FILE_B, TAG_C);
            run.append(c);
        }
        Plant::Reader | Plant::Third => {
            run.create(FILE_C);
            let c = run.start("mch_c", FILE_C, FILE_A, TAG_C);
            run.read(c);
            if plant == Plant::Third {
                run.append(c);
            }
        }
        _ => {}
    }

    for who in 0..run.witnesses.len() {
        run.stop(who);
    }
    if let Some(Entry::End { length, hash, .. }) = run.witnesses[A].journal.last_mut() {
        match plant {
            Plant::LongerEnd => *length += L,
            Plant::OtherHash => *hash ^= 1,
            _ => {}
        }
    }
    let machines = run.machines();
    (run.store, machines)
}

/// What the check finds in the history with `plant` in it.
fn found(plant: Plant) -> Report {
    let (store, machines) = history(plant);
    check(&store, &machines)
}

/// What the check finds in the history with `plant` in it, with the journal of the machine `id`
/// changed by `change`.
fn changed(plant: Plant, id: &str, change: impl FnOnce(&mut Vec<Entry>)) -> Report {
    let (store, mut machines) = history(plant);
    let machine = machines.iter_mut().find(|machine| machine.id == id).unwrap();
    let mut journal: Vec<Entry> = machine.journal.as_deref().unwrap().lines().map(|line| Entry::of(line).unwrap()).collect();
    change(&mut journal);
    machine.journal = Some(journal.iter().map(Entry::text).collect());
    check(&store, &machines)
}

/// Asserts that `report` found these faults and no others, and told each of them of one of
/// `machines`.
fn among(report: &Report, machines: &[&str], faults: &[(&'static str, u64)]) {
    let wanted: BTreeMap<&'static str, u64> = faults.iter().copied().collect();
    assert_eq!(report.faults, wanted, "{:#?}", report.told);
    let of = |told: &String| machines.iter().any(|machine| told.starts_with(&format!("{machine} ")));
    assert!(report.told.iter().all(of), "told of another than {machines:?}: {:#?}", report.told);
}

/// Asserts that `report` found these faults and no others, and told each of them of `machine`.
fn only(report: &Report, machine: &str, faults: &[(&'static str, u64)]) {
    among(report, &[machine], faults);
}

// ---- The good history ----

/// Would catch: a check that finds a fault in a history that has none, among them a fork captured
/// with an append under way, and the copies of a fleet that see each other grow; or one that counts
/// for a copy what its parent did before the capture. Then the appends would be 31, not 21.
#[test]
fn a_good_history_is_sound_and_counted_whole() {
    let report = found(Plant::Nothing);
    assert!(report.sound(), "{:#?}", report.told);
    // Appends of their own: A 6, B 6, F 4, A2 2, B2 3. Reads: 3, 3, 2, 2, 2, and F's two alone had
    // to give one size exactly. Lines at the tips: 6, 6, 7, 6, 6.
    assert_eq!(
        (report.machines, report.copies, report.appends, report.errors, report.reads, report.exact, report.lines),
        (5, 3, 21, 0, 12, 2, 31),
        "{report:?}"
    );
}

/// F's branch is cut while A's third append is under way. The main branch has the line after the
/// cut, and A's memory has no answer yet; F's daemon sends the append again as the same operation,
/// which F's branch has not seen, so F's branch has the line too, above the cut, with A's tag. Both
/// witnesses are answered and note `w 3` before F's looks and sees that its memory was carried on;
/// F's own lines begin at 4. A2 and B2 were captured with nothing under way. Where A's third append
/// is in the log at the version F's branch is cut at, F's branch answers the append sent again from
/// its own history, the line is below the cut, and F too was captured with nothing under way.
/// Would catch: a fork captured with an append under way not counted, one counted that was not, or
/// either found unsound.
#[test]
fn a_fork_captured_with_an_append_under_way_is_counted() {
    let report = found(Plant::Nothing);
    assert_eq!(report.under_way, 1, "{report:?}");
    let report = found(Plant::DoneAtCut);
    assert!(report.sound(), "{:#?}", report.told);
    assert_eq!(report.under_way, 0, "{report:?}");
}

/// A2's first append of its own is answered with an error: once with its line in the log, once
/// without. `Report::errors` says such a line may be there or not. Where it is not, A2's next line,
/// numbered 6, stands fifth in its file, for the witness does not use a number again. Would catch: a
/// check that holds such a line to be in the log, or not to be.
#[test]
fn an_append_that_returned_an_error_may_be_in_the_log_or_not() {
    for plant in [Plant::FailedThere, Plant::FailedGone] {
        let report = found(plant);
        assert!(report.sound(), "{plant:?}: {:#?}", report.told);
        assert_eq!(report.errors, 1, "{plant:?}");
    }
}

// ---- One thing changed ----

/// A's last append returns, and the log does not have it. Would catch: an append that returned and
/// is not in the log, passed.
#[test]
fn an_append_that_returned_and_is_not_in_the_log_is_lost() {
    let report = found(Plant::Dropped);
    only(&report, "mch_a", &[("lost", 1)]);
    assert_eq!(report.told, ["mch_a lost: the append of line 6 returned, and proof/a has no such line"]);
}

/// F's branch is cut at 5, before A's second line is in the log at 6. F's memory was told of that
/// line, and of the third, which F's daemon sends again and its branch has after A's first. Would
/// catch: a copy whose file lacks a line its memory was told was appended before the capture,
/// passed; the part of a journal a copy has from its parent is held to the copy's file too. Count 2
/// is left out between 1 and 3, and the check has that as the lost append alone, not as a fault of
/// numbering as well.
#[test]
fn a_child_whose_file_lacks_an_inherited_acknowledged_line_has_lost_it() {
    let report = found(Plant::EarlyCut);
    only(&report, "mch_f", &[("lost", 1)]);
    assert_eq!(report.told, ["mch_f lost: the append of line 2 returned, and proof/a has no such line"]);
}

/// F's third line of its own is in the log with A's tag: the line A has at that count on the main
/// branch, where F's should be. Would catch: a line the copy did not write, above where its memory
/// was carried on, passed. It is foreign twice over: F's witness wrote that count with F's tag, and
/// A's is no tag F drew.
#[test]
fn the_parents_line_where_the_forks_own_should_be_is_foreign() {
    only(&found(Plant::Foreign), "mch_f", &[("foreign", 2)]);
}

/// A's last append is in the log, and its witness is never answered, so its journal has no entry
/// for it and ends at the count before. Would catch: a line in no entry of its writer's journal,
/// passed.
#[test]
fn a_line_nobody_was_told_of_is_unacked() {
    only(&found(Plant::Unanswered), "mch_a", &[("unacked", 1)]);
}

/// C, created at the end, appends its line 1 to A's file, where it stands seventh. Would catch: two
/// writers on one file passed. Each is told of it: A of C's line, numbered 1 after its own 6; C of
/// the same line, of A's six lines as foreign to it, the first written with another tag than C's
/// for that count and every one with a tag C never drew, and of A's lines 2 to 6 as in no entry of
/// its journal.
#[test]
fn two_writers_on_one_file_break_its_numbers() {
    let report = found(Plant::TwoWriters);
    among(&report, &["mch_a", "mch_c"], &[("foreign", 7), ("number", 2), ("unacked", 5)]);
    for machine in ["mch_a", "mch_c"] {
        let told = format!("{machine} number: line 7 of proof/a is numbered 1, after 6");
        assert!(report.told.contains(&told), "{:#?}", report.told);
    }
}

/// F's second read is served from the main branch, where B has gone on since the cut. Would catch:
/// a read past what the reader's own appends around it allow, and a fork alone whose reads of a file
/// that stands still in its world end at two places.
#[test]
fn a_forks_read_served_from_its_parents_branch_is_ahead_and_has_moved() {
    only(&found(Plant::ReadFromParent), "mch_f", &[("read-ahead", 1), ("read-moved", 1)]);
}

/// A2's first read of its own is served from the universe as it was cut, after B2 had appended and
/// A2's own append before the read was done. Would catch: a read that gives less than the file had
/// at the version of the reader's append before it.
#[test]
fn a_fleet_copys_read_older_than_its_own_append_before_it_is_stale() {
    only(&found(Plant::ReadStale), "mch_a2", &[("read-stale", 1)]);
}

/// B2 reads A's file before an append of its own, and is served from the main branch at 9, before
/// the cut at 10: A's line 4, which the universe has, is not in it. The append before the read in
/// B2's journal is B's third, at 9 as well, so the read is held below by the cut alone. Would catch:
/// a copy's read held to its appends and not to the version its branch was cut at.
#[test]
fn a_fleet_copys_read_from_below_its_cut_is_stale() {
    let report = found(Plant::BelowCut);
    only(&report, "mch_b2", &[("read-stale", 1)]);
    assert_eq!(report.told, ["mch_b2 read-stale: a read of proof/a ended at 84; it had 112 bytes when the append before the read was done"]);
}

/// B's last read ends where the log says, and gives A2's line 5 from the universe for A's. Would
/// catch: a read whose last line is not the one the log has there, passed.
#[test]
fn a_read_whose_last_line_is_not_the_logs_is_wrong() {
    only(&found(Plant::ReadWrong), "mch_b", &[("read-wrong", 1)]);
}

/// B's last read ends where the log says and with the log's last line, and what it read before that
/// line is not what the log has: its line 2 has A2's tag. Would catch: a read held to its end and
/// its last line alone, and not to all it read.
#[test]
fn a_read_with_other_bytes_before_the_right_last_line_is_wrong() {
    let report = found(Plant::ReadWrongBefore);
    only(&report, "mch_b", &[("read-wrong", 1)]);
    let told = "mch_b read-wrong: a read of proof/a ended at 140 with line 5 aaaa000000000001; the log has other bytes up to there";
    assert_eq!(report.told, [told]);
}

/// F is given no branch, and goes on on the main branch, into A's file after A's six lines. Would
/// catch: a fork with no branch of its key passed. Its lines among A's break A's file too, and that
/// is found as well: F's lines 4 to 6 come after A's 6, for A and for F; A's lines 4 to 6 stand
/// where F's journal has its own, twice foreign each for F; F's line 7 is in no entry of A's journal
/// and has a tag A never drew; and F's first read, held between the versions of A's lines 4 and 5,
/// which have F's counts, is ahead of them.
#[test]
fn a_fork_left_on_the_main_branch_has_no_branch() {
    let report = found(Plant::OnMain);
    let faults = [("foreign", 7), ("no-branch", 1), ("number", 6), ("read-ahead", 1), ("unacked", 1)];
    among(&report, &["mch_a", "mch_f"], &faults);
    assert!(report.told.iter().any(|told| told.starts_with("mch_f no-branch: ")), "{:#?}", report.told);
}

/// F's branch is cut, at the same version, from a branch cut from the main branch where A is: its
/// files are as they would be. Would catch: a copy alone on a branch that is not cut from the branch
/// of the machine it is a copy of, passed.
#[test]
fn a_fork_cut_from_another_branch_than_its_parents_is_misplaced() {
    let report = found(Plant::OtherParent);
    only(&report, "mch_f", &[("placement", 1)]);
    let told = "mch_f placement: its branch 2 was cut from branch Some(1), and mch_a, which it is a copy of, is on branch Some(0)";
    assert_eq!(report.told, [told]);
}

/// C, created at the end, reads A's file and appends a line to its own, and that history is sound.
/// Then the log has a branch with C's id for a key, cut from the main branch at its tip, where both
/// files are as on the main branch. Would catch: a machine that was created and that the log has on
/// a branch of its own, passed. No machine is a copy of C, so nothing else follows.
#[test]
fn a_created_machine_the_log_has_on_a_branch_is_misplaced() {
    let (mut store, machines) = history(Plant::Third);
    let report = check(&store, &machines);
    assert!(report.sound(), "{:#?}", report.told);
    let tip = store.tip(MAIN).unwrap();
    store.branch(MAIN, tip, "mch_c").unwrap();
    let report = check(&store, &machines);
    only(&report, "mch_c", &[("placement", 1)]);
    assert_eq!(report.told, ["mch_c placement: it was created, and the log has it on branch 5"]);
}

/// The fleet is started twice, and each of its four copies, A2 and B2 of the first start and A3 and
/// B3 of the second, is given a branch of its own instead of its start's universe, and goes on there
/// alone. Would catch: the copies of a fleet that cannot see each other, passed as a fleet.
#[test]
fn the_copies_of_a_fleet_each_alone_on_a_branch_are_misplaced() {
    let report = found(Plant::Alone);
    let copies = ["mch_a2", "mch_b2", "mch_a3", "mch_b3"];
    among(&report, &copies, &[("placement", 4)]);
    for copy in copies {
        let told = format!("{copy} placement: it is of a fleet, and the log has it alone on branch ");
        assert!(report.told.iter().any(|one| one.starts_with(&told)), "{:#?}", report.told);
    }
}

/// The fleet is started twice, and the log has B2, of the first start, in the second start's
/// universe, and B3, of the second, in the first's: each universe has a copy of A and one of B, and
/// each copy goes on where the log has it. Would catch: a copy of a fleet in another world than the
/// others of its start, passed.
#[test]
fn two_starts_of_a_fleet_with_their_members_exchanged_are_misplaced() {
    let report = found(Plant::Exchanged);
    among(&report, &["mch_b2", "mch_b3"], &[("placement", 2)]);
    assert_eq!(
        report.told,
        [
            "mch_b2 placement: it is on branch 5, and another of its fleet start-0 is on branch 2",
            "mch_b3 placement: it is on branch 2, and another of its fleet start-1 is on branch 5",
        ]
    );
}

/// The manifest says B2 was started from a point of A, and its mark in the log names B. Would
/// catch: a fleet's copy taken for a copy of whichever machine the run says, whatever the host
/// wrote down when it placed it.
#[test]
fn a_fleet_copy_whose_mark_names_another_parent_is_misplaced() {
    let (store, mut machines) = history(Plant::Nothing);
    machines.iter_mut().find(|machine| machine.id == "mch_b2").unwrap().parent = Some("mch_a".into());
    let report = check(&store, &machines);
    assert!(report.faults.get("placement").is_some_and(|&n| n >= 1), "{:#?}", report.told);
    assert!(report.told.iter().any(|told| told.starts_with("mch_b2 placement: its mark says it is a copy of")), "{:#?}", report.told);
}

/// The manifest has B2 of another start of the fleet than A2, and the log has the two in one
/// universe. Would catch: two starts of a fleet in one world, passed. Which of the two words the
/// check tells of first is its own to choose.
#[test]
fn two_fleet_words_in_one_world_are_misplaced() {
    let (store, mut machines) = history(Plant::Nothing);
    machines[B2].fleet = Some(START_1.into());
    let report = check(&store, &machines);
    among(&report, &["fleet"], &[("placement", 1)]);
    let told = |one: &str, other: &str| vec![format!("fleet {one} placement: it is on branch 2, and so is fleet {other}")];
    assert!(report.told == told(START_0, START_1) || report.told == told(START_1, START_0), "{:#?}", report.told);
}

/// B2 draws the tag A2 drew; each machine's lines, and the other's reads of them, are as the log has
/// them. Would catch: two machines with one tag passed, whose lines the check cannot tell apart.
#[test]
fn two_machines_that_drew_one_tag_are_found() {
    let report = found(Plant::SameTag);
    only(&report, "mch_b2", &[("tag", 1)]);
    assert_eq!(report.told, ["mch_b2 tag: it drew the tag a2a2000000000004, which mch_a2 drew too: their lines cannot be told apart"]);
}

/// B2 draws its tag and does nothing more; A2 goes on alone in the universe. Would catch: a copy that
/// neither appended nor read of its own, passed as tested.
#[test]
fn a_copy_that_neither_appends_nor_reads_has_tested_nothing() {
    only(&found(Plant::Idle), "mch_b2", &[("nothing-tested", 1)]);
}

/// C, created at the end with a file of its own, reads A's file and appends nothing. Would catch: a
/// machine that was created and never appended, passed as tested.
#[test]
fn a_created_machine_that_appends_nothing_has_tested_nothing() {
    let report = found(Plant::Reader);
    only(&report, "mch_c", &[("nothing-tested", 1)]);
    assert_eq!(report.told, ["mch_c nothing-tested: 0 appends and 1 reads of its own"]);
}

/// A says at its end that its file is a line longer than the log has it, or that it has another
/// hash. Would catch: either passed.
#[test]
fn a_wrong_length_or_hash_at_the_end_is_found() {
    for plant in [Plant::LongerEnd, Plant::OtherHash] {
        only(&found(plant), "mch_a", &[("end", 1)]);
    }
}

/// Would catch: a machine whose journal was not collected, or has a line that is no entry, passed.
/// Neither is the journal of a machine that another is a copy of, so each is one fault.
#[test]
fn a_missing_journal_and_one_with_a_line_that_is_no_entry_are_found() {
    let (store, mut machines) = history(Plant::Nothing);
    machines[F].journal = None;
    let report = check(&store, &machines);
    only(&report, "mch_f", &[("journal", 1)]);
    assert_eq!(report.told, ["mch_f journal: no journal was collected"]);

    let (store, mut machines) = history(Plant::Nothing);
    machines[A2].journal.as_mut().unwrap().push_str("this is no entry\n");
    only(&check(&store, &machines), "mch_a2", &[("journal", 1)]);
}

/// F's journal, each of its entries one a witness writes, in an order no witness writes them: `w 4`
/// twice; `w 2` before `w 1`; two ends; `w 8` after the end; no tag before `w 1`; an end at 6 after
/// `w 7`. Would catch: such a journal read as if it were well formed. No machine is a copy of F, so
/// each is one fault.
#[test]
fn a_journal_that_is_not_well_formed_is_found() {
    let cases = [
        changed(Plant::Nothing, "mch_f", |journal| {
            let at = journal.iter().position(|entry| *entry == Entry::Wrote(4)).unwrap();
            journal.insert(at + 1, Entry::Wrote(4));
        }),
        changed(Plant::Nothing, "mch_f", |journal| journal.swap(1, 2)),
        changed(Plant::Nothing, "mch_f", |journal| {
            let end = journal[journal.len() - 1];
            journal.push(end);
        }),
        changed(Plant::Nothing, "mch_f", |journal| journal.push(Entry::Wrote(8))),
        changed(Plant::Nothing, "mch_f", |journal| {
            journal.remove(0);
        }),
        changed(Plant::Nothing, "mch_f", |journal| {
            if let Some(Entry::End { n, .. }) = journal.last_mut() {
                *n -= 1;
            }
        }),
    ];
    let why = [
        "\"w 4\" is after the count 4",
        "\"w 2\" is after the count 0",
        " is after the end",
        "\"w 8\" is after the end",
        "it does not begin with a tag",
        "it ends at 6, and its last count is 7",
    ];
    for (report, why) in cases.iter().zip(why) {
        only(report, "mch_f", &[("journal", 1)]);
        let [told] = &report.told[..] else { panic!("{:#?}", report.told) };
        assert!(told.starts_with("mch_f journal: ") && told.ends_with(why), "{told}");
    }
}

/// B2 is in the manifest twice. Would catch: a manifest that names one machine twice, passed.
#[test]
fn a_machine_twice_in_the_manifest_is_found() {
    let (store, mut machines) = history(Plant::Nothing);
    let twice = machines[B2].clone();
    machines.push(twice);
    let report = check(&store, &machines);
    only(&report, "mch_b2", &[("journal", 1)]);
    assert_eq!(report.told, ["mch_b2 journal: it is in the manifest twice"]);
}

/// A witness notes its tag before it does anything else, and the check's own rule for a journal is
/// "a tag first". C, created at the end, reads A's file and then appends a line of its own, and its
/// history is sound. Then its journal has its read before its tag, or is empty. Would catch: a
/// journal that does not begin with a tag, read as if it were well formed.
///
/// The check as written finds neither: `history::entries` asks for a tag before the first count
/// only. The first journal is found sound, and the second to have tested nothing.
#[test]
fn a_journal_that_does_not_begin_with_its_tag_is_not_well_formed() {
    let report = found(Plant::Third);
    assert!(report.sound(), "{:#?}", report.told);
    let read_first = changed(Plant::Third, "mch_c", |journal| journal.swap(0, 1));
    let empty = changed(Plant::Third, "mch_c", |journal| journal.clear());
    for report in [read_first, empty] {
        only(&report, "mch_c", &[("journal", 1)]);
    }
}
