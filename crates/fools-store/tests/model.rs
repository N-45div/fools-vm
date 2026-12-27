//! Random histories, checked against a model too simple to be wrong in the
//! same way: a branch is a plain `Vec` of everything that ever happened on it
//! (copied when branching), and reading a version replays that `Vec` from the
//! start into `BTreeMap`s and byte vectors. It shares no code with the crate
//! beyond the data types.
//!
//! The same histories are also run with simulated crashes: the bytes that one
//! call appended to the log are damaged, and the store is reopened. That is an
//! edit of the file, not a machine that stops, so it says nothing about syncing.

mod common;
use common::*;
use fools_store::*;
use proptest::prelude::*;
use proptest::test_runner::{RngAlgorithm, TestRng, TestRunner};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Write;
use std::mem::discriminant;
use std::path::Path;

// ---- the model ----

#[derive(Clone)]
struct MNode {
    dir: bool,
    data: Vec<u8>,
    entries: BTreeMap<Vec<u8>, Ino>,
    mode: u32,
    times: [i64; 3],
    removed: bool,
}

struct MFs(BTreeMap<Ino, MNode>);

const A: usize = 0;
const M: usize = 1;
const C: usize = 2;

fn node(dir: bool, mode: u32, t: i64) -> MNode {
    let entries = BTreeMap::new();
    MNode { dir, data: Vec::new(), entries, mode: mode & 0o7777, times: [t; 3], removed: false }
}

impl MFs {
    fn new() -> Self {
        MFs(BTreeMap::from([(1, node(true, 0o755, 0))]))
    }

    fn get(&self, ino: Ino) -> Result<&MNode> {
        self.0.get(&ino).ok_or(Error::NoSuchInode(ino))
    }

    fn dir(&self, ino: Ino) -> Result<&MNode> {
        let n = self.get(ino)?;
        if n.dir {
            Ok(n)
        } else {
            Err(Error::NotADirectory)
        }
    }

    fn file(&self, ino: Ino) -> Result<()> {
        if self.get(ino)?.dir {
            Err(Error::IsADirectory)
        } else {
            Ok(())
        }
    }

    fn find(&self, dir: Ino, name: &[u8]) -> Result<Ino> {
        let d = self.dir(dir)?;
        name_ok(name)?;
        d.entries.get(name).copied().ok_or(Error::NotFound)
    }

    fn room(&self, dir: Ino, name: &[u8]) -> Result<()> {
        let d = self.dir(dir)?;
        name_ok(name)?;
        if d.removed {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    fn at(&mut self, ino: Ino) -> &mut MNode {
        self.0.get_mut(&ino).unwrap()
    }

    fn stamp(&mut self, ino: Ino, which: &[usize], t: i64) {
        for w in which {
            self.at(ino).times[*w] = t;
        }
    }

    /// Whether `below` is `top` or reachable from it.
    fn reaches(&self, top: Ino, below: Ino) -> bool {
        top == below || self.0[&top].entries.values().any(|c| self.reaches(*c, below))
    }

    fn drop_name(&mut self, dir: Ino, name: &[u8], t: i64) {
        let ino = self.at(dir).entries.remove(name).unwrap();
        self.at(ino).removed = true;
        self.stamp(dir, &[M, C], t);
        self.stamp(ino, &[C], t);
    }

    fn make(&mut self, dir: Ino, name: &[u8], new: MNode) -> Result<OpResult> {
        self.room(dir, name)?;
        if self.0[&dir].entries.contains_key(name) {
            return Err(Error::Exists);
        }
        let ino = self.0.len() as Ino + 1;
        self.stamp(dir, &[M, C], new.times[C]);
        self.0.insert(ino, new);
        self.at(dir).entries.insert(name.to_vec(), ino);
        Ok(OpResult::Created(ino))
    }

    /// Checks come before changes, so an error leaves the model as it was.
    fn run(&mut self, t: i64, op: &Op) -> Result<OpResult> {
        match op {
            Op::Noop => {}
            Op::Create { parent, name, mode } => return self.make(*parent, name, node(false, *mode, t)),
            Op::Mkdir { parent, name, mode } => return self.make(*parent, name, node(true, *mode, t)),
            Op::Write { ino, offset, data } => {
                self.file(*ino)?;
                if !data.is_empty() {
                    let (from, to) = (*offset as usize, *offset as usize + data.len());
                    let old = &mut self.at(*ino).data;
                    if old.len() < to {
                        old.resize(to, 0);
                    }
                    old[from..to].copy_from_slice(data);
                    self.stamp(*ino, &[M, C], t);
                }
                return Ok(OpResult::Written(data.len() as u64));
            }
            Op::Truncate { ino, size } => {
                self.file(*ino)?;
                self.at(*ino).data.resize(*size as usize, 0);
                self.stamp(*ino, &[M, C], t);
            }
            Op::Unlink { parent, name } => {
                let ino = self.find(*parent, name)?;
                self.file(ino)?;
                self.drop_name(*parent, name, t);
            }
            Op::Rmdir { parent, name } => {
                let ino = self.find(*parent, name)?;
                if !self.dir(ino)?.entries.is_empty() {
                    return Err(Error::NotEmpty);
                }
                self.drop_name(*parent, name, t);
            }
            Op::Rename { parent, name, new_parent, new_name } => {
                let ino = self.find(*parent, name)?;
                self.room(*new_parent, new_name)?;
                if self.reaches(ino, *new_parent) {
                    return Err(Error::InvalidArgument(""));
                }
                if let Some(old) = self.0[new_parent].entries.get(new_name.as_ref()).copied() {
                    if old == ino {
                        return Ok(OpResult::Done);
                    }
                    match (self.0[&ino].dir, self.0[&old].dir) {
                        (true, false) => return Err(Error::NotADirectory),
                        (false, true) => return Err(Error::IsADirectory),
                        _ if !self.0[&old].entries.is_empty() => return Err(Error::NotEmpty),
                        _ => self.drop_name(*new_parent, new_name, t),
                    }
                }
                self.at(*parent).entries.remove(name.as_ref());
                self.at(*new_parent).entries.insert(new_name.to_vec(), ino);
                self.stamp(*parent, &[M, C], t);
                self.stamp(*new_parent, &[M, C], t);
                self.stamp(ino, &[C], t);
            }
            Op::SetAttr { ino, mode, atime_ns, mtime_ns } => {
                self.get(*ino)?;
                let n = self.at(*ino);
                n.mode = mode.map_or(n.mode, |m| m & 0o7777);
                n.times = [atime_ns.unwrap_or(n.times[A]), mtime_ns.unwrap_or(n.times[M]), t];
            }
        }
        Ok(OpResult::Done)
    }

    fn view(&self) -> View {
        let kind = |ino: &Ino| if self.0[ino].dir { FileKind::Dir } else { FileKind::File };
        let one = |(ino, n): (&Ino, &MNode)| {
            let subdirs = n.entries.values().filter(|c| self.0[c].dir).count() as u32;
            let nlink = match (n.removed, n.dir) {
                (true, _) => 0,
                (false, true) => 2 + subdirs,
                (false, false) => 1,
            };
            Node {
                attr: Attr {
                    ino: *ino,
                    kind: kind(ino),
                    mode: n.mode,
                    size: n.data.len() as u64,
                    nlink,
                    atime_ns: n.times[A],
                    mtime_ns: n.times[M],
                    ctime_ns: n.times[C],
                },
                data: n.data.clone(),
                entries: n.entries.iter().map(|(k, i)| (k.clone(), *i, kind(i))).collect(),
            }
        };
        self.0.iter().map(one).collect()
    }
}

fn name_ok(name: &[u8]) -> Result<()> {
    if name.is_empty() || name == b".." {
        Err(Error::InvalidName)
    } else {
        Ok(())
    }
}

#[derive(Clone)]
struct MBranch {
    info: BranchInfo,
    log: Vec<Record>,
}

#[derive(Clone)]
struct Model(Vec<MBranch>);

impl Model {
    fn new() -> Self {
        let info = BranchInfo { id: MAIN, parent: None, key: None, tip: 0 };
        Model(vec![MBranch { info, log: Vec::new() }])
    }

    fn replay(&self, v: Version) -> MFs {
        let mut fs = MFs::new();
        for r in &self.0[v.branch.0 as usize].log[..v.seq as usize] {
            assert_eq!(fs.run(r.time_ns, &r.op).unwrap(), r.result);
        }
        fs
    }

    fn commit(&mut self, r: &Request) -> Result<Committed> {
        let b = self.0.get(r.branch.0 as usize).ok_or(Error::NoSuchBranch(r.branch))?;
        if let Some(old) = b.log.iter().find(|old| old.id == r.id) {
            return Ok(Committed { seq: old.seq, result: old.result, duplicate: true });
        }
        let seq = b.log.len() as Seq + 1;
        let result = self.replay(at(r.branch, seq - 1)).run(r.time_ns, &r.op)?;
        let b = &mut self.0[r.branch.0 as usize];
        b.log.push(Record { seq, id: r.id, time_ns: r.time_ns, op: r.op.clone(), result });
        b.info.tip = seq;
        Ok(Committed { seq, result, duplicate: false })
    }

    fn branch(&mut self, parent: BranchId, seq: Seq, key: &str) -> Result<BranchId> {
        let origin = Some(at(parent, seq));
        if let Some(b) = self.0.iter().find(|b| b.info.key.as_deref() == Some(key)) {
            let existing = b.info.id;
            return if b.info.parent == origin { Ok(existing) } else { Err(Error::KeyConflict { existing }) };
        }
        let p = &self.0[parent.0 as usize];
        let tip = p.info.tip;
        if seq > tip {
            return Err(Error::BeyondTip { branch: parent, requested: seq, tip });
        }
        let id = BranchId(self.0.len() as u64);
        let log = p.log[..seq as usize].to_vec();
        let info = BranchInfo { id, parent: origin, key: Some(key.to_owned()), tip: seq };
        self.0.push(MBranch { info, log });
        Ok(id)
    }

    fn dump(&self) -> Dump {
        let views = |b: &MBranch| (0..=b.info.tip).map(|s| self.replay(at(b.info.id, s)).view()).collect();
        Dump {
            branches: self.0.iter().map(|b| b.info.clone()).collect(),
            logs: self.0.iter().map(|b| b.log.clone()).collect(),
            views: self.0.iter().map(views).collect(),
        }
    }
}

// ---- random histories ----

/// Raw choices; small numbers are folded onto the branches, versions and ids
/// that exist when the step is reached.
#[derive(Clone, Debug)]
enum Step {
    Commit(usize, Op),
    Batch(usize, Vec<Op>),
    /// Send a request made earlier, unchanged, on some branch: a duplicate
    /// there if and only if that branch's history has it.
    Resend(usize, usize),
    Branch {
        parent: usize,
        seq: usize,
        key: usize,
    },
    /// Close and reopen the log store.
    Reopen,
    /// Crash during the next call that appends to the log.
    Crash(Crash),
}

/// What a simulated crash does to the bytes that one call appended. The number
/// is folded onto those bytes.
#[derive(Clone, Copy, Debug)]
enum Crash {
    /// All of them are there: the crash came just before the answer.
    Nothing,
    /// The file ends after this many of them: from none to all.
    Cut(usize),
    /// From this one on they are zeros.
    Zeros(usize),
    /// From this one on they are garbage, made from the second number.
    Garbage(usize, u64),
}

fn op() -> impl Strategy<Value = Op> {
    let page = PAGE_SIZE as u64;
    let ino = || 1..9u64;
    let name = || {
        prop_oneof![
            8 => prop::sample::select(vec!["a", "b", "c"]),
            1 => prop::sample::select(vec!["", ".."])
        ]
        .prop_map(Bytes::from)
    };
    let place = move || prop_oneof![0..3 * page, (0..4u64, 0..3u64).prop_map(move |(p, d)| (p * page + d).saturating_sub(1))];
    let data = (place(), any::<u8>()).prop_map(|(len, x)| Bytes::from((0..len).map(|i| x.wrapping_add((i % 253) as u8)).collect::<Vec<_>>()));
    prop_oneof![
        4 => (ino(), name(), any::<u32>())
            .prop_map(|(parent, name, mode)| Op::Create { parent, name, mode }),
        3 => (ino(), name(), any::<u32>())
            .prop_map(|(parent, name, mode)| Op::Mkdir { parent, name, mode }),
        8 => (ino(), place(), data).prop_map(|(ino, offset, data)| Op::Write { ino, offset, data }),
        3 => (ino(), place()).prop_map(|(ino, size)| Op::Truncate { ino, size }),
        2 => (ino(), name()).prop_map(|(parent, name)| Op::Unlink { parent, name }),
        2 => (ino(), name()).prop_map(|(parent, name)| Op::Rmdir { parent, name }),
        4 => (ino(), name(), ino(), name()).prop_map(|(parent, name, new_parent, new_name)| {
            Op::Rename { parent, name, new_parent, new_name }
        }),
        1 => (ino(), any::<Option<u32>>(), any::<Option<i64>>(), any::<Option<i64>>()).prop_map(
            |(ino, mode, atime_ns, mtime_ns)| Op::SetAttr { ino, mode, atime_ns, mtime_ns }
        ),
        1 => Just(Op::Noop),
    ]
}

/// Operations that build a small tree, so that random ones find something.
fn seed() -> Vec<Step> {
    let ops = vec![mkdir(1, "a"), create(1, "b"), mkdir(2, "a"), create(2, "b"), write(3, 4000, vec![7; 5000])];
    vec![Step::Batch(0, ops)]
}

fn step() -> impl Strategy<Value = Step> {
    let n = || 0..1000usize;
    prop_oneof![
        10 => (n(), op()).prop_map(|(b, op)| Step::Commit(b, op)),
        2 => (n(), prop::collection::vec(op(), 0..4)).prop_map(|(b, ops)| Step::Batch(b, ops)),
        5 => (n(), n()).prop_map(|(b, i)| Step::Resend(b, i)),
        3 => (n(), n(), 0..6usize).prop_map(|(parent, seq, key)| Step::Branch { parent, seq, key }),
        1 => Just(Step::Reopen),
    ]
}

fn same<T: PartialEq + std::fmt::Debug>(want: &Result<T>, got: &Result<T>, what: &str) {
    match (want, got) {
        (Ok(a), Ok(b)) => assert_eq!(a, b, "{what}"),
        (Err(a), Err(b)) => assert_eq!(discriminant(a), discriminant(b), "{what}: {a} vs {b}"),
        _ => panic!("{what}: model {want:?}, store {got:?}"),
    }
}

/// One call on a store. It can be sent again as it is.
enum Call {
    Commit(Request),
    Batch(Vec<Request>),
    Branch(BranchId, Seq, String),
}

#[derive(Debug, PartialEq)]
enum Answer {
    Commit(Committed),
    Branch(BranchId),
}

impl Call {
    fn on(&self, store: &mut dyn Store) -> Vec<Result<Answer>> {
        match self {
            Call::Commit(r) => vec![store.commit(r.clone()).map(Answer::Commit)],
            Call::Batch(rs) => store.commit_batch(rs.clone()).unwrap().into_iter().map(|r| r.map(Answer::Commit)).collect(),
            Call::Branch(parent, seq, key) => vec![store.branch(*parent, *seq, key).map(Answer::Branch)],
        }
    }

    fn on_model(&self, model: &mut Model) -> Vec<Result<Answer>> {
        match self {
            Call::Commit(r) => vec![model.commit(r).map(Answer::Commit)],
            Call::Batch(rs) => rs.iter().map(|r| model.commit(r).map(Answer::Commit)).collect(),
            Call::Branch(parent, seq, key) => vec![model.branch(*parent, *seq, key).map(Answer::Branch)],
        }
    }

    fn requests(&self) -> &[Request] {
        match self {
            Call::Commit(r) => std::slice::from_ref(r),
            Call::Batch(rs) => rs,
            Call::Branch(..) => &[],
        }
    }
}

fn all_same(want: &[Result<Answer>], got: &[Result<Answer>], what: &str) {
    assert_eq!(want.len(), got.len(), "{what}");
    for (w, g) in want.iter().zip(got) {
        same(w, g, what);
    }
}

impl Crash {
    /// Damage bytes `start..` of the file. Returns whether that changed it, and
    /// its length afterwards.
    fn damage(self, path: &Path, start: usize, seen: &mut Seen) -> (bool, usize) {
        let whole = std::fs::read(path).unwrap();
        let added = whole.len() - start;
        let mut bytes = whole.clone();
        match self {
            Crash::Nothing => seen.cut_none += 1,
            Crash::Cut(n) => {
                let keep = n % (added + 1);
                bytes.truncate(start + keep);
                match added - keep {
                    0 => seen.cut_none += 1,
                    _ if keep == 0 => seen.cut_all += 1,
                    _ => seen.cut_part += 1,
                }
            }
            Crash::Zeros(n) => {
                bytes[start + n % added..].fill(0);
                seen.zeros += 1;
            }
            Crash::Garbage(n, mut x) => {
                for b in &mut bytes[start + n % added..] {
                    x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                    *b = (x >> 56) as u8;
                }
                seen.garbage += 1;
            }
        }
        std::fs::write(path, &bytes).unwrap();
        (bytes != whole, bytes.len())
    }
}

/// What histories went through, to show that they reach what they should.
#[derive(Clone, Copy, Default)]
struct Seen {
    histories: usize,
    /// Branches there were at the end, the main ones included.
    branches: usize,
    /// Resends answered as duplicates, and executed anew.
    duplicates: usize,
    executed: usize,
    // Crashes by the call they hit; `batches` had two or more records in the
    // log, so that a part of the call could have been kept.
    commits: usize,
    batches: usize,
    small_batches: usize,
    branchings: usize,
    // By damage.
    cut_none: usize,
    cut_part: usize,
    cut_all: usize,
    zeros: usize,
    garbage: usize,
    // By what was there after reopening.
    before: usize,
    after: usize,
}

impl Seen {
    fn add(&mut self, o: Seen) {
        self.histories += o.histories;
        self.branches += o.branches;
        self.duplicates += o.duplicates;
        self.executed += o.executed;
        self.commits += o.commits;
        self.batches += o.batches;
        self.small_batches += o.small_batches;
        self.branchings += o.branchings;
        self.cut_none += o.cut_none;
        self.cut_part += o.cut_part;
        self.cut_all += o.cut_all;
        self.zeros += o.zeros;
        self.garbage += o.garbage;
        self.before += o.before;
        self.after += o.after;
    }

    fn crashes(&self) -> usize {
        self.before + self.after
    }
}

fn file_len(path: &Path) -> usize {
    std::fs::metadata(path).unwrap().len() as usize
}

fn check(steps: Vec<Step>) -> Seen {
    let dir = TempDir::new();
    let mut model = Model::new();
    let mut mem = MemStore::new();
    let mut log = open_fast(&dir.log()).unwrap();
    let mut sent: Vec<Request> = Vec::new();
    let mut seen = Seen { histories: 1, ..Seen::default() };
    let mut armed = None;
    // Every operation acknowledged as executed, by the branch it ran on.
    let mut acked: BTreeMap<(BranchId, OpId), Seq> = BTreeMap::new();

    for step in seed().into_iter().chain(steps) {
        let what = format!("{step:?}");
        let branches = model.0.len();
        let mut new = |b: usize, op| {
            let r = req(BranchId((b % branches) as u64), sent.len() as u64, op);
            sent.push(r.clone());
            r
        };
        let mut resend = false;
        let call = match step {
            Step::Commit(b, op) => Call::Commit(new(b, op)),
            Step::Batch(b, ops) => Call::Batch(ops.into_iter().enumerate().map(|(i, op)| new(b + i, op)).collect()),
            Step::Resend(b, i) => {
                resend = true;
                Call::Commit(Request { branch: BranchId((b % branches) as u64), ..sent[i % sent.len()].clone() })
            }
            Step::Branch { parent, seq, key } => {
                let parent = parent % branches;
                // One past the tip is possible, and refused.
                let seq = seq % (model.0[parent].log.len() + 2);
                Call::Branch(BranchId(parent as u64), seq as Seq, format!("vm{key}"))
            }
            Step::Reopen => {
                drop(log);
                log = open_fast(&dir.log()).unwrap();
                assert_eq!(log.recovery().truncated_bytes, 0);
                continue;
            }
            Step::Crash(crash) => {
                armed = Some(crash);
                continue;
            }
        };

        let before = armed.is_some().then(|| model.clone());
        let start = file_len(&dir.log());
        let mut want = call.on_model(&mut model);
        all_same(&want, &call.on(&mut log), &what);
        if resend {
            match &want[0] {
                Ok(Answer::Commit(c)) if c.duplicate => seen.duplicates += 1,
                Ok(_) => seen.executed += 1,
                Err(_) => {}
            }
        }

        // Only a call that appended something can lose something.
        let crash = armed.filter(|_| file_len(&dir.log()) > start);
        if let (Some(crash), Some(before)) = (crash, before) {
            armed = None;
            let what = format!("{crash:?} during {what}");
            let is_new = |w: &&Result<Answer>| matches!(w, Ok(Answer::Commit(c)) if !c.duplicate);
            match (&call, want.iter().filter(is_new).count()) {
                (Call::Commit(_), _) => seen.commits += 1,
                (Call::Batch(_), 0 | 1) => seen.small_batches += 1,
                (Call::Batch(_), _) => seen.batches += 1,
                (Call::Branch(..), _) => seen.branchings += 1,
            }

            drop(log);
            let (damaged, len) = crash.damage(&dir.log(), start, &mut seen);
            log = LogStore::open(dir.log()).unwrap_or_else(|e| panic!("{what}: {e}"));
            let found = dump(&log);
            let survived = found == model.dump();
            assert!(survived || found == before.dump(), "{what}: the store is neither as before the call nor as after it");
            // Stronger: the call is gone exactly if any of its bytes changed.
            assert_eq!(survived, !damaged, "{what}: whether the call survived");
            assert_eq!(log.recovery().truncated_bytes, if damaged { len - start } else { 0 } as u64, "{what}");

            // From here on the call happened, or it never did.
            if survived {
                seen.after += 1;
                all_same(&want, &call.on(&mut mem), &what);
            } else {
                seen.before += 1;
                model = before;
            }
            // The client heard nothing, and sends the whole call again. An
            // operation that was refused may succeed now: it left no record.
            let again = call.on_model(&mut model);
            all_same(&again, &call.on(&mut mem), &what);
            all_same(&again, &call.on(&mut log), &what);
            for (first, second) in want.iter().zip(&again) {
                match (first, second) {
                    (Ok(Answer::Commit(a)), Ok(Answer::Commit(b))) => {
                        assert_eq!(*b, Committed { duplicate: a.duplicate || survived, ..*a }, "{what}");
                    }
                    (Ok(a), b) => assert_eq!(Some(a), b.as_ref().ok(), "{what}"),
                    (Err(_), _) => {}
                }
            }
            acknowledge(&mut acked, &call, &want);
            want = again;
            // Go on without syncing, which is most of the time this test takes.
            drop(log);
            log = open_fast(&dir.log()).unwrap();
            assert_eq!(log.recovery().truncated_bytes, 0, "{what}");
        } else {
            all_same(&want, &call.on(&mut mem), &what);
        }
        acknowledge(&mut acked, &call, &want);
    }

    let want = model.dump();
    assert_eq!(dump(&mem), want, "MemStore differs from the model");
    assert_eq!(dump(&log), want, "LogStore differs from the model");
    drop(log);
    let log = open_fast(&dir.log()).unwrap();
    assert_eq!(dump(&log), want, "LogStore differs after reopening");

    // Without the model's help: what a branch committed itself is what was
    // acknowledged on it, each operation once and at the version acknowledged.
    let mut own = Vec::new();
    for b in log.branches() {
        let records = log.tail(b.id, b.parent.map_or(0, |p| p.seq), usize::MAX).unwrap();
        own.extend(records.into_iter().map(|r| ((b.id, r.id), r.seq)));
    }
    own.sort();
    assert_eq!(own, acked.into_iter().collect::<Vec<_>>(), "operations executed and acknowledged");
    seen.branches = want.branches.len();
    seen
}

fn acknowledge(acked: &mut BTreeMap<(BranchId, OpId), Seq>, call: &Call, answers: &[Result<Answer>]) {
    for (r, answer) in call.requests().iter().zip(answers) {
        if let Ok(Answer::Commit(c)) = answer {
            if !c.duplicate {
                let first = *acked.entry((r.branch, r.id)).or_insert(c.seq);
                assert_eq!(first, c.seq, "{:?} executed at two versions of {:?}", r.id, r.branch);
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Contents, attributes, logs and every outcome agree at every version of
    /// every branch.
    #[test]
    fn random_histories_agree_with_the_model(steps in prop::collection::vec(step(), 1..50)) {
        check(steps);
    }
}

/// The generator is worth something only if it reaches both sides of the
/// resend rule.
#[test]
fn random_histories_reach_both_kinds_of_resend() {
    use proptest::strategy::ValueTree;
    let mut runner = TestRunner::deterministic();
    let mut total = Seen::default();
    for _ in 0..40 {
        let steps = prop::collection::vec(step(), 50).new_tree(&mut runner).unwrap().current();
        total.add(check(steps));
    }
    let (duplicates, executed) = (total.duplicates, total.executed);
    assert!(duplicates > 20 && executed > 20, "duplicates and executions: {duplicates}, {executed}");
}

fn crash() -> impl Strategy<Value = Crash> {
    // Losing all of a call, and nothing, are common enough to count.
    let at = || prop_oneof![1 => Just(0), 9 => any::<usize>()];
    prop_oneof![
        2 => Just(Crash::Nothing),
        4 => at().prop_map(Crash::Cut),
        2 => at().prop_map(Crash::Zeros),
        2 => (at(), any::<u64>()).prop_map(|(from, x)| Crash::Garbage(from, x)),
    ]
}

fn number_from_env(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |v| v.parse().unwrap_or_else(|_| panic!("{name} is not a number: {v}")))
}

/// After a crash during a call the store holds all of the call or nothing of
/// it, and sending the call again leaves every operation executed once.
///
/// Always the same histories, so that the counts printed can be quoted.
/// `FOOLS_STORE_CRASH_CASES` sets how many, `FOOLS_STORE_CRASH_SEED` picks others.
#[test]
fn a_crash_during_a_call_leaves_all_of_it_or_nothing() {
    let cases = number_from_env("FOOLS_STORE_CRASH_CASES", 400);
    let seed_number = number_from_env("FOOLS_STORE_CRASH_SEED", 1);
    let mut key = [0; 32];
    key[..8].copy_from_slice(&seed_number.to_le_bytes());
    let config = ProptestConfig { cases: cases as u32, failure_persistence: None, ..ProptestConfig::default() };
    let mut runner = TestRunner::new_with_rng(config, TestRng::from_seed(RngAlgorithm::ChaCha, &key));

    let total = RefCell::new(Seen::default());
    // Most random operations are refused, so a batch must be long to append
    // several records; only then is there a part of it that could be kept.
    let long_batch = (0..1000usize, prop::collection::vec(op(), 4..16)).prop_map(|(b, ops)| Step::Batch(b, ops));
    let step = prop_oneof![5 => step(), 3 => long_batch, 4 => crash().prop_map(Step::Crash)];
    let steps = prop::collection::vec(step, 1..40);
    let done = runner.run(&steps, |steps| {
        total.borrow_mut().add(check(steps));
        Ok(())
    });
    if let Err(e) = done {
        panic!("{e}");
    }

    let t = total.into_inner();
    // Straight to stderr, which the test harness does not capture.
    let _ = writeln!(
        std::io::stderr(),
        "\n{} simulated crashes in {} random histories (seed {seed_number}), {} branches\n\
         \x20 during: {} single commits, {} batches of 2+ records, {} batches of 1 record, {} branch calls\n\
         \x20 damage: {} cut nothing, {} cut part, {} cut all, {} zeroed a suffix, {} garbled a suffix\n\
         \x20 reopened: {} as before the call, {} as after it",
        t.crashes(),
        t.histories,
        t.branches,
        t.commits,
        t.batches,
        t.small_batches,
        t.branchings,
        t.cut_none,
        t.cut_part,
        t.cut_all,
        t.zeros,
        t.garbage,
        t.before,
        t.after,
    );
    if cases >= 100 {
        let reached = [t.commits, t.batches, t.branchings, t.cut_none, t.cut_part, t.cut_all, t.zeros, t.garbage, t.before, t.after];
        assert!(reached.iter().all(|n| *n > 5), "some kind of crash is hardly reached: {reached:?}");
    }
}
