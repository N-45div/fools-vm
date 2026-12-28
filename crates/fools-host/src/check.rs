//! An offline recount: `fools-host check LOG` reads a copy of a volume's log
//! through the store alone, without the committer or the wire, and says whether
//! it holds what the store and the service promise.
//!
//! That the copy opens shows that it replays. At open the store does every record
//! again, checks that it has the outcome the log says it had, and refuses a log in
//! which one has not. So on a log the store wrote, the first part of the recount
//! finds nothing the store has not refused already: it counts again what the store
//! promises. For every branch:
//!
//! * its versions are 1, 2, 3, … up to its tip, with no gap;
//! * no operation id stands in its history twice;
//! * up to its cut, its history is its parent's, record for record;
//! * it was cut at a version its parent has, and is the only branch of its key.
//!
//! One branch is nobody's: the service keeps the volume's name in its key, see
//! `volume.rs`. It is cut from the main branch at its beginning and must be empty.
//!
//! The tests show that it finds each of these in a store that tells its records
//! other than they are.
//!
//! Beyond the store it checks one promise of the service. An operation id on both
//! sides of a cut, in a fork's own part and on its parent's branch above the cut,
//! is one operation: the same kind, the same file, the same bytes. Where a write
//! lands and the times of a setattr may differ, because the host fills those in.
//! Two operations under one id there mean that two memories used one number. The
//! store cannot see that, because it looks for an id only in one branch's history.
//!
//! It also counts, for each fork, its own records in sessions from before the cut,
//! and how many of those are on its parent's side too. The host hands out a
//! session for one run of one memory, and after a start from a point the daemon
//! asks for a new one before it begins anything new. So in a log the service
//! wrote, these are the operations that were under way at the capture: sent
//! before it, not yet answered, and sent again by the fork. There are few. The log
//! alone cannot tell that they were under way, so the recount only counts them.

use crate::volume::named;
use anyhow::Context;
use fools_store::{BranchId, BranchInfo, Error, LogStore, Op, OpId, Result, Seq, Store, Version};
use std::collections::{HashMap, HashSet};
use std::fs::File;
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
    /// The records all branches own together: the commits in the log.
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
    /// Its records above the cut.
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
}

/// A record of a fork's own part, kept to compare it with its parent's side of the cut.
struct Own {
    seq: Seq,
    op: Op,
    /// Its session has a record at or below the cut.
    old: bool,
    /// Its id is on the parent's branch above the cut too.
    both: bool,
}

fn called(info: &BranchInfo) -> String {
    match &info.key {
        Some(key) => format!("branch {} {key:?}", info.id.0),
        None => format!("branch {}", info.id.0),
    }
}

/// Whether two records are one operation, sent twice. What the host fills in as
/// it commits may differ: where an append lands, and a time that was "now".
pub fn alike(one: &Op, other: &Op) -> bool {
    match (one, other) {
        (Op::Write { ino, data, .. }, Op::Write { ino: other_ino, data: other_data, .. }) => ino == other_ino && data == other_data,
        (Op::SetAttr { ino, mode, .. }, Op::SetAttr { ino: other_ino, mode: other_mode, .. }) => ino == other_ino && mode == other_mode,
        _ => one == other,
    }
}

/// Reads every record of every branch. An error is the store's, on a read.
pub fn check(store: &impl Store) -> Result<Report> {
    let mut report = Report::default();
    let branches = store.branches();
    let mut keys: HashMap<&str, BranchId> = HashMap::new();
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
        let (line, counted) = branch(store, info, &mut faults)?;
        report.commits += counted.own;
        // The branch that holds the volume's name is no machine's, and no fork.
        if let Some(name) = named(info.key.as_deref()) {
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
    Ok(report)
}

/// `fools-host check LOG`: says what the log at `path` holds, and whether it is
/// sound. For a copy of a log: one that is being served is locked, and opening a
/// log cuts a torn end off it.
pub fn run(path: &Path) -> anyhow::Result<bool> {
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
    println!(
        "{} replays: {} commits, {} branches made, {} bytes of a torn end cut off",
        path.display(),
        found.commits,
        found.branches,
        found.truncated_bytes
    );
    let mut report = check(&store).map_err(|error| anyhow::anyhow!("cannot read {}: {error}", path.display()))?;
    // Two counts that were made apart: by the replay of the file, and by this reading.
    if report.commits != found.commits {
        report.faults.push(format!("the branches own {} records, and the log holds {} commits", report.commits, found.commits));
    }
    if report.branches.len() as u64 != found.branches + 1 {
        report.faults.push(format!("there are {} branches, and the log made {}", report.branches.len(), found.branches));
    }
    match report.volume {
        Some(name) => println!("volume {name:032x}"),
        None => println!("the volume has no name: its log is from before volumes had one"),
    }
    for line in &report.branches {
        println!("{line}");
    }
    for fault in &report.faults {
        println!("FAULT {fault}");
    }
    if report.untold > 0 {
        println!("and {} faults more, not told: at most {MOST} are told of one branch", report.untold);
    }
    match report.found() {
        0 => println!(
            "sound: {} branches, {} commits: the copy replays, the recount agrees with the store, \
             and no operation id stands for two operations across a cut",
            report.branches.len(),
            report.commits
        ),
        faults => println!("NOT SOUND: {faults} faults"),
    }
    Ok(report.sound())
}

/// One branch: its line, and what it has of its own.
fn branch(store: &impl Store, info: &BranchInfo, faults: &mut Faults) -> Result<(String, Counted)> {
    // The cut, and the parent's tip if the parent is a branch made before this one.
    let (cut, parent) = match info.parent {
        None => (0, None),
        Some(from) if from.branch >= info.id => {
            faults.add(format!("its parent is branch {}, which was not made before it", from.branch.0));
            (from.seq, None)
        }
        Some(from) => {
            let tip = store.tip(from.branch)?;
            if from.seq > tip {
                faults.add(format!("it was cut at version {}, and its parent's tip is {tip}", from.seq));
            }
            (from.seq, Some((from.branch, tip)))
        }
    };
    if cut > info.tip {
        faults.add(format!("it was cut at version {cut}, above its own tip {}", info.tip));
    }

    let mut versions: HashMap<OpId, Seq> = HashMap::new();
    // The sessions with a record at or below the cut, and those of the branch's own part.
    let (mut before, mut sessions): (HashSet<u128>, HashSet<u128>) = Default::default();
    // A fork's own part. The main branch has no other side to compare with.
    let mut own: HashMap<OpId, Own> = HashMap::new();
    let mut after = 0;
    'pages: while after < info.tip {
        let page = store.tail(info.id, after, PAGE)?;
        if page.is_empty() {
            faults.add(format!("its history ends at version {after}, and its tip is {}", info.tip));
            break;
        }
        if let Some((from, tip)) = parent.filter(|_| after < cut) {
            let shared = (cut.min(tip).saturating_sub(after) as usize).min(page.len());
            let theirs = store.tail(from, after, shared)?;
            if let Some(at) = (0..shared).find(|&at| theirs.get(at) != Some(&page[at])) {
                faults.add(format!("version {} is not its parent's, though it was cut at {cut}", after + 1 + at as u64));
            }
        }
        for record in page {
            if record.seq != after + 1 {
                faults.add(format!("after version {after} comes version {}", record.seq));
                break 'pages;
            }
            after = record.seq;
            if let Some(first) = versions.insert(record.id, record.seq) {
                let OpId { session, counter } = record.id;
                faults.add(format!("operation {counter} of session {session:032x} is at version {first} and again at {}", record.seq));
            }
            // Every record at or below the cut comes before the first one above it.
            if record.seq <= cut {
                before.insert(record.id.session);
            } else {
                sessions.insert(record.id.session);
                if info.parent.is_some() {
                    let old = before.contains(&record.id.session);
                    own.insert(record.id, Own { seq: record.seq, op: record.op, old, both: false });
                }
            }
        }
    }

    if let Some((from, tip)) = parent {
        // What the parent did after the cut, under ids this branch used too.
        let mut after = cut;
        while after < tip {
            let page = store.tail(from, after, PAGE)?;
            let Some(last) = page.last() else { break };
            after = last.seq.max(after + 1);
            for record in &page {
                let Some(mine) = own.get_mut(&record.id) else { continue };
                mine.both = true;
                if !alike(&mine.op, &record.op) {
                    let OpId { session, counter } = record.id;
                    faults.add(format!(
                        "operation {counter} of session {session:032x} is at version {} here and at {} on its parent's branch, \
                         as two operations: two memories used one number",
                        mine.seq, record.seq
                    ));
                }
            }
        }
    }

    let counted = Counted {
        branch: info.id,
        own: info.tip.saturating_sub(cut),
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
    Ok((line, counted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fools_store::{Attr, DirEntry, Ino, MemStore, Record, Request, Version, ROOT_INO};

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

        // Nobody is on that branch. Something committed there, or a second name, is a fault.
        send_in(&mut store, held, 9, 2, create("on the name's branch"));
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

    /// Would catch: the two sides of a cut not compared, so that one number for two operations passes.
    #[test]
    fn two_operations_under_one_number_are_found() {
        let report = check(&ticked(4, "tock")).unwrap();
        assert!(!report.sound());
        let expected = format!(
            "branch 1 \"mch_fork\": operation 4 of session {:032x} is at version 4 here and at 4 on its parent's branch, \
             as two operations: two memories used one number",
            7
        );
        assert_eq!(report.faults, [expected]);
        assert_eq!(report.forks, [Counted { branch: FORK, own: 3, carried: 3, both: 3 }]);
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
        // A torn end is no fault: it is what a copy taken in the middle of a write has.
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, &whole[..whole.len() - 3]).unwrap();
        assert!(run(&path).unwrap());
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

    #[test]
    fn what_the_host_fills_in_does_not_make_two_operations_of_one() {
        assert!(alike(&append("x", 0), &append("x", 9)));
        assert!(!alike(&append("x", 0), &append("y", 0)));
        let set = |mode, atime_ns| Op::SetAttr { ino: 2, mode, atime_ns, mtime_ns: None };
        assert!(alike(&set(Some(0o600), Some(1)), &set(Some(0o600), Some(2))));
        assert!(!alike(&set(Some(0o600), None), &set(Some(0o644), None)));
        assert!(!alike(&create("a"), &create("b")));
    }
}
