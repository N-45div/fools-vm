//! Stores whose `tip` tells a branch's end other than its list of branches and its history do:
//! it will not tell it, or it tells the largest number there is. And the records the recount
//! tells of one operation id: those that no one question gives with all those taken before them.

use fools_host::check::{alike, check, Report};
use fools_store::{
    Attr, BranchId, BranchInfo, Committed, DirEntry, Error, Ino, MemStore, Op, OpId, OpResult, Record, Request, Result, Seq, Store, Version, ROOT_INO,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const MAIN: BranchId = BranchId::MAIN;
/// How many records the recount asks for at a time.
const PAGE: u64 = 4096;

/// A store that tells its tips as `tips` says, its records as `records` says, and its list of
/// branches as `list` leaves it.
struct Told<T, F, G> {
    store: MemStore,
    tips: T,
    records: F,
    list: G,
}

impl<T, F, G> Store for Told<T, F, G>
where
    T: Fn(&MemStore, BranchId) -> Result<Seq> + Send + Sync,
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
        (self.list)(&mut branches);
        branches
    }
    fn tip(&self, branch: BranchId) -> Result<Seq> {
        (self.tips)(&self.store, branch)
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

fn create(name: &str) -> Op {
    Op::Create { parent: ROOT_INO, name: name.to_owned().into(), mode: 0o644 }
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

/// The recount of `store`, run aside and given a minute.
fn recounted(store: impl Store + 'static) -> Report {
    let (done, report) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(check(&store).unwrap());
    });
    report.recv_timeout(Duration::from_secs(60)).expect("the recount did not end in a minute")
}

/// A history of the main branch that never ends: past version 4 `tail` makes records up, in
/// order, until it has made a hundred pages of them; `made` counts them.
fn endless(made: &'static AtomicU64) -> impl Fn(&MemStore, BranchId, Seq, usize) -> Result<Vec<Record>> + Send + Sync {
    move |store, branch, after, limit| {
        if branch != MAIN || after < 4 {
            return store.tail(branch, after, limit);
        }
        let more = (limit as u64).min((100 * PAGE).saturating_sub(made.load(Ordering::SeqCst)));
        if more == 0 {
            return Err(Error::InvalidArgument("made up enough"));
        }
        made.fetch_add(more, Ordering::SeqCst);
        let record = |seq| Record { seq, id: OpId { session: 99, counter: seq }, time_ns: 0, op: Op::Noop, result: OpResult::Done };
        Ok((after + 1..=after + more).map(record).collect())
    }
}

/// Would catch: a branch whose tip the store will not tell, passed. The fork is nobody's parent,
/// so nothing else asks for its tip; the recount said sound, though it says it checks that each
/// branch's tip is the same in the list of branches and when the store is asked for it.
#[test]
fn a_branch_whose_tip_the_store_will_not_tell_is_not_sound() {
    let tips = |store: &MemStore, branch: BranchId| if branch == BranchId(1) { Err(Error::NoSuchBranch(branch)) } else { store.tip(branch) };
    let records = |store: &MemStore, branch: BranchId, after: Seq, limit: usize| store.tail(branch, after, limit);
    let report = recounted(Told { store: small(), tips, records, list: |_: &mut Vec<BranchInfo>| {} });
    assert!(!report.sound(), "a store that will not tell a branch's tip is said to be sound: {report:?}");
    // It is told once, as what it is, and none of the branch is counted: nothing says where it ends.
    assert_eq!(report.faults, ["branch 1 \"mch_fork\": the store reads it, and will not tell its tip: no such branch: 1"]);
    assert_eq!(report.commits, 4);
}

/// Would catch: a recount that reads for as long as the store gives when the store will not tell
/// the main branch's tip, and its list of branches tells one of the largest number there is.
#[test]
fn a_history_that_never_ends_is_not_read_for_ever_when_the_store_will_not_tell_its_tip() {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let tips = |store: &MemStore, branch: BranchId| if branch == MAIN { Err(Error::NoSuchBranch(branch)) } else { store.tip(branch) };
    let list = |branches: &mut Vec<BranchInfo>| branches[0].tip = u64::MAX;
    let report = recounted(Told { store: small(), tips, records: endless(&MADE), list });
    let made = MADE.load(Ordering::SeqCst);
    assert!(made <= PAGE, "the recount read {made} records past the main branch's tip, and then: {:?}", report.faults);
}

/// Would catch: a fork's parent read for as long as the store gives, because the store tells the
/// parent's tip as the largest number there is, where its list of branches tells 4. The parent's
/// own branch is read up to the lesser, 4, and a page past it at most; the fork's count of what
/// its parent did after the cut reads the parent's history up to the tip the store told.
#[test]
fn a_parent_whose_tip_the_store_tells_as_the_largest_number_is_not_read_for_ever() {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let tips = |store: &MemStore, branch: BranchId| if branch == MAIN { Ok(u64::MAX) } else { store.tip(branch) };
    let report = recounted(Told { store: small(), tips, records: endless(&MADE), list: |_: &mut Vec<BranchInfo>| {} });
    let made = MADE.load(Ordering::SeqCst);
    assert!(!report.sound());
    assert!(made <= 2 * PAGE, "the recount read {made} records past the main branch's tip, and then: {:?}", report.faults);
}

/// The store an attack found, with both mistakes of the recount as it was then: a parent's side
/// read up to the tip the store tells when asked, and a page that does not go on asked for again.
/// Its `tail` gives the first records again whatever it is asked for, and the side was read one
/// version further each time, up to the largest number there is. Would catch: the two together.
/// Either alone ends here, and has a test of its own beside this one.
#[test]
fn a_parent_whose_tip_is_the_largest_number_and_whose_pages_come_again_is_read_to_an_end() {
    let tips = |store: &MemStore, branch: BranchId| if branch == MAIN { Ok(u64::MAX) } else { store.tip(branch) };
    let records = |store: &MemStore, branch: BranchId, after: Seq, limit: usize| {
        if branch == MAIN && after >= 4 {
            return store.tail(branch, 0, limit);
        }
        store.tail(branch, after, limit)
    };
    let report = recounted(Told { store: small(), tips, records, list: |_: &mut Vec<BranchInfo>| {} });
    assert!(!report.sound());
}

/// Would catch: the reading of a parent's side that asks again for a page that does not go on.
/// Both of the main branch's tips are the largest number there is, so nothing else ends it: past
/// version 4 the store gives the first records again whatever it is asked for.
#[test]
fn a_parents_page_that_does_not_go_on_ends_the_reading_of_its_side() {
    let tips = |store: &MemStore, branch: BranchId| if branch == MAIN { Ok(u64::MAX) } else { store.tip(branch) };
    let records = |store: &MemStore, branch: BranchId, after: Seq, limit: usize| {
        if branch == MAIN && after >= 4 {
            return store.tail(branch, 0, limit);
        }
        store.tail(branch, after, limit)
    };
    let report = recounted(Told { store: small(), tips, records, list: |branches: &mut Vec<BranchInfo>| branches[0].tip = u64::MAX });
    let fault = "branch 1 \"mch_fork\": its parent, branch 0, asked for what comes after version 4, gives version 1 as record 1";
    assert!(report.faults.iter().any(|told| told == fault), "{:?}", report.faults);
}

/// Would catch: a parent that the store tells a tip of and that is not in its list of branches,
/// taken for one. Nothing would bound its side then but the tip the store tells, here the largest
/// number, over a history that never ends.
#[test]
fn a_parent_that_is_not_in_the_list_of_branches_is_told_and_not_read() {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let mut store = small();
    // A fork of the fork, whose parent the list will leave out.
    let second = store.branch(BranchId(1), 3, "mch_second").unwrap();
    store.commit(Request { branch: second, id: OpId { session: 11, counter: 1 }, time_ns: 0, op: create("s") }).unwrap();
    let tips = |store: &MemStore, branch: BranchId| if branch == BranchId(1) { Ok(u64::MAX) } else { store.tip(branch) };
    let records = |store: &MemStore, branch: BranchId, after: Seq, limit: usize| {
        if branch != BranchId(1) || after < 4 {
            return store.tail(branch, after, limit);
        }
        MADE.fetch_add(limit as u64, Ordering::SeqCst);
        let record = |seq| Record { seq, id: OpId { session: 99, counter: seq }, time_ns: 0, op: Op::Noop, result: OpResult::Done };
        Ok((after + 1..=after + limit as u64).map(record).collect())
    };
    let list = |branches: &mut Vec<BranchInfo>| {
        branches.remove(1);
    };
    let report = recounted(Told { store, tips, records, list });
    let of = "branch 2 \"mch_second\"";
    assert_eq!(
        report.faults,
        [format!("{of}: it is number 1 of the branches"), format!("{of}: its parent, branch 1, is not in the list of branches")]
    );
    assert_eq!(MADE.load(Ordering::SeqCst), 0);
}

/// A file of ten bytes, and three forks of that point. On the second the file grows to fifteen
/// bytes, and on the third to twelve; then each fork does operation 1 of session 8 as `ops` says.
fn three_forks(ops: [Op; 3]) -> (MemStore, [(BranchId, Record); 3]) {
    let mut store = MemStore::new();
    let id = |session, counter| OpId { session, counter };
    let write = |offset, data: &str| Op::Write { ino: 2, offset, data: data.to_owned().into() };
    store.commit(Request { branch: MAIN, id: id(7, 1), time_ns: 0, op: create("lines") }).unwrap();
    let cut = store.commit(Request { branch: MAIN, id: id(7, 2), time_ns: 0, op: write(0, "0123456789") }).unwrap().seq;
    let forks = ["mch_one", "mch_two", "mch_three"].map(|key| store.branch(MAIN, cut, key).unwrap());
    store.commit(Request { branch: forks[1], id: id(9, 1), time_ns: 0, op: write(10, "abcde") }).unwrap();
    store.commit(Request { branch: forks[2], id: id(10, 1), time_ns: 0, op: write(10, "ab") }).unwrap();
    let mut at = Vec::new();
    for (branch, op) in forks.into_iter().zip(ops) {
        let seq = store.commit(Request { branch, id: id(8, 1), time_ns: 0, op }).unwrap().seq;
        at.push((branch, store.tail(branch, seq - 1, 1).unwrap().remove(0)));
    }
    (store, at.try_into().unwrap())
}

/// Would catch: a record held to each record before it one by one, and told only where it fits
/// none of them. The first fork appended at 10, its end; the second wrote at 10, not its end, so
/// the machine named 10; the third appended at 12, its end. The third fits the first alone, as an
/// append on both; it is told, for no one question gives it with the first and the second.
#[test]
fn the_third_of_three_forks_is_told_though_it_fits_the_first_alone() {
    let write = |offset| Op::Write { ino: 2, offset, data: "x".into() };
    let (store, [one, two, three]) = three_forks([write(10), write(10), write(12)]);
    assert!(alike(&store, (one.0, &one.1), (three.0, &three.1)));
    assert!(alike(&store, (one.0, &one.1), (two.0, &two.1)));
    assert!(!alike(&store, (two.0, &two.1), (three.0, &three.1)));
    let report = check(&store).unwrap();
    assert_eq!(report.faults.len(), 1, "{:?}", report.faults);
    assert!(report.faults[0].starts_with(&format!("branch {} \"mch_three\": operation 1 of session", three.0 .0)), "{:?}", report.faults);
}

// ---- What an attack on the first form of this found ----

/// Would catch: the reading of a parent's side that takes a page for going on where only its last
/// record goes on. Both of the main branch's tips are the largest number there is, and past version
/// 4 the store gives the first records again and then the next version, whatever it is asked for.
/// The main branch's own reading ends at the first such page, at a fault; its side, read for the
/// fork, goes on one version a page, up to the largest number there is. After 100 times 4096 such
/// pages the store gives up, so that the test ends.
#[test]
fn a_parents_page_that_goes_on_by_its_last_record_alone_ends_the_reading_of_its_side() {
    static ASKED: AtomicU64 = AtomicU64::new(0);
    let tips = |store: &MemStore, branch: BranchId| if branch == MAIN { Ok(u64::MAX) } else { store.tip(branch) };
    let records = |store: &MemStore, branch: BranchId, after: Seq, limit: usize| {
        if branch != MAIN || after < 4 {
            return store.tail(branch, after, limit);
        }
        if ASKED.fetch_add(1, Ordering::SeqCst) >= 100 * PAGE {
            return Err(Error::InvalidArgument("asked enough"));
        }
        let mut page = store.tail(branch, 0, limit)?;
        page.push(Record { seq: after + 1, id: OpId { session: 99, counter: after + 1 }, time_ns: 0, op: Op::Noop, result: OpResult::Done });
        Ok(page)
    };
    let report = recounted(Told { store: small(), tips, records, list: |branches: &mut Vec<BranchInfo>| branches[0].tip = u64::MAX });
    // Once for the main branch's own reading, and once for its side.
    let asked = ASKED.load(Ordering::SeqCst);
    assert!(asked <= 2, "the recount asked {asked} times for the main branch's history past version 4, and then: {:?}", report.faults);
}

/// Would catch: a parent's side read up to the tip of the parent's last entry in the list of
/// branches, not the lesser of its tips. The list tells the main branch twice: as it is, with its
/// tip 4, and again at its end with the largest number there is, which the store tells when asked
/// too. From its start the store gives the main branch's history without version 3, so that the
/// readings of both its entries end at that gap; past version 4 it makes records up, in order.
#[test]
fn a_parent_told_twice_in_the_list_is_read_no_further_than_its_lesser_tip() {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let tips = |store: &MemStore, branch: BranchId| if branch == MAIN { Ok(u64::MAX) } else { store.tip(branch) };
    let made_up = endless(&MADE);
    let records = move |store: &MemStore, branch: BranchId, after: Seq, limit: usize| {
        let mut page = made_up(store, branch, after, limit)?;
        if branch == MAIN && after == 0 {
            page.retain(|record| record.seq != 3);
        }
        Ok(page)
    };
    let list = |branches: &mut Vec<BranchInfo>| {
        let again = BranchInfo { tip: u64::MAX, ..branches[0].clone() };
        branches.push(again);
    };
    let report = recounted(Told { store: small(), tips, records, list });
    let made = MADE.load(Ordering::SeqCst);
    assert!(made <= PAGE, "the recount read {made} records past the main branch's tip 4, and then: {:?}", report.faults);
}

/// Would catch: a fork whose parent the store reads, and that the list of branches has under
/// another number, not compared with its parent up to its cut. The fork's version 2, which it has
/// from the main branch, is told as another operation; before the parent's place in the list was
/// checked, that was told.
#[test]
fn a_fork_whose_parent_is_not_in_the_list_is_still_compared_with_it() {
    let tips = |store: &MemStore, branch: BranchId| store.tip(branch);
    let records = |store: &MemStore, branch: BranchId, after: Seq, limit: usize| {
        let mut page = store.tail(branch, after, limit)?;
        for record in page.iter_mut().filter(|record| branch == BranchId(1) && record.seq == 2) {
            record.op = create("another");
        }
        Ok(page)
    };
    let report = recounted(Told { store: small(), tips, records, list: |branches: &mut Vec<BranchInfo>| branches[0].id = BranchId(9) });
    let fault = "branch 1 \"mch_fork\": version 2 is not its parent's, though it was cut at 2";
    assert!(report.faults.iter().any(|told| told == fault), "{:?}", report.faults);
}

/// Would catch: a record that the store gives on a parent's side at a version above the parent's
/// tip, taken for the parent's. Asked for what comes after the cut, 2, the store gives the main
/// branch's versions 3 and 4 and then a version 5, under the id of the fork's first record of its
/// own; read from its start, the main branch ends at its tip, 4. The recount counted that record as
/// on both sides of the cut, and said sound.
#[test]
fn a_record_above_its_parents_tip_on_the_parents_side_is_not_counted() {
    let tips = |store: &MemStore, branch: BranchId| store.tip(branch);
    let records = |store: &MemStore, branch: BranchId, after: Seq, limit: usize| {
        let mut page = store.tail(branch, after, limit)?;
        if branch == MAIN && after == 2 && limit as u64 == PAGE {
            page.push(Record { seq: 5, id: OpId { session: 9, counter: 1 }, time_ns: 0, op: create("f1"), result: OpResult::Done });
        }
        Ok(page)
    };
    let report = recounted(Told { store: small(), tips, records, list: |_: &mut Vec<BranchInfo>| {} });
    assert_eq!(report.forks[0].both, 0, "a version 5 of the main branch, whose tip is 4, was taken: {report:?}");
}

/// Would catch: a fork whose parent the list of branches does not have, not held to the tip the
/// store tells of that parent. The list tells the fork as cut at version 9 of the main branch, which
/// has four, and has the main branch under another number.
#[test]
fn a_fork_cut_above_the_tip_of_a_parent_that_is_not_in_the_list_is_told() {
    let tips = |store: &MemStore, branch: BranchId| store.tip(branch);
    let records = |store: &MemStore, branch: BranchId, after: Seq, limit: usize| store.tail(branch, after, limit);
    let list = |branches: &mut Vec<BranchInfo>| {
        branches[0].id = BranchId(9);
        branches[1].parent = Some(Version { branch: MAIN, seq: 9 });
    };
    let report = recounted(Told { store: small(), tips, records, list });
    let fault = "branch 1 \"mch_fork\": it was cut at version 9, and its parent's tip is 4";
    assert!(report.faults.iter().any(|told| told == fault), "{:?}", report.faults);
}

/// Would catch: a page of a parent's side held to its place with numbers that run over. The fork is
/// told as cut one below the largest number there is, and both of the main branch's tips are that
/// number. Asked for what comes after the cut, the store gives the one version that is left and
/// then a version 7, whose place would be one past the largest number.
#[test]
fn a_page_that_goes_on_past_the_largest_number_on_a_parents_side_is_told() {
    let tips = |store: &MemStore, branch: BranchId| if branch == MAIN { Ok(u64::MAX) } else { store.tip(branch) };
    let records = |store: &MemStore, branch: BranchId, after: Seq, limit: usize| {
        if branch == MAIN && after == u64::MAX - 1 {
            let record = |seq| Record { seq, id: OpId { session: 99, counter: seq }, time_ns: 0, op: Op::Noop, result: OpResult::Done };
            return Ok(vec![record(u64::MAX), record(7)]);
        }
        store.tail(branch, after, limit)
    };
    let list = |branches: &mut Vec<BranchInfo>| {
        branches[0].tip = u64::MAX;
        branches[1].parent = Some(Version { branch: MAIN, seq: u64::MAX - 1 });
    };
    let report = recounted(Told { store: small(), tips, records, list });
    let fault =
        format!("branch 1 \"mch_fork\": its parent, branch 0, asked for what comes after version {}, gives version 7 as record 2", u64::MAX - 1);
    assert!(report.faults.contains(&fault), "{:?}", report.faults);
}

// ---- What an attack on the second form of this found ----

/// Would catch: a branch the list tells twice read, for one of its entries, up to the tip of that
/// entry alone, not the least the list tells of the branch, which its side is held to. The list
/// tells the main branch twice: as it is, with its tip 4, and again at its end with the largest
/// number there is, which the store tells when asked too. Past version 4 the store makes records
/// up, in order. The fork's reading of the main branch's side ends at 4, and so does the reading of
/// the first entry, a page past it; that of the second goes on until the store gives up, after a
/// hundred pages.
#[test]
fn a_branch_told_twice_in_the_list_is_read_no_further_than_the_least_tip_the_list_tells() {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let tips = |store: &MemStore, branch: BranchId| if branch == MAIN { Ok(u64::MAX) } else { store.tip(branch) };
    let list = |branches: &mut Vec<BranchInfo>| {
        let again = BranchInfo { tip: u64::MAX, ..branches[0].clone() };
        branches.push(again);
    };
    let report = recounted(Told { store: small(), tips, records: endless(&MADE), list });
    let made = MADE.load(Ordering::SeqCst);
    assert!(made <= 2 * PAGE, "the recount read {made} records past the main branch's least tip 4, and then: {:?}", report.faults);
}
