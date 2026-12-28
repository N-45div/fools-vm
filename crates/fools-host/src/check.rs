//! An offline recount: reads a whole volume and says whether its log is what the
//! service promises of it. It asks only what any reader of the store can ask, so
//! it shares no code with the committer whose work it judges.
//!
//! For every branch it checks that
//!
//! * its versions are 1, 2, 3, … up to its tip, with no gap;
//! * no operation id stands in its history twice: nothing was done twice;
//! * up to its cut, its history is its parent's, record for record;
//! * it was cut at a version its parent has, and is the only branch of its key.
//!
//! It also counts, for each fork, the operation ids used on both sides of its
//! cut. A parent and its fork count on from the same number in the same session,
//! so there are many, and most are for different operations. The few that are for
//! the same one (same kind, same file, same bytes) were under way when the machine
//! was captured: begun in the one memory, and done once on each side.

use fools_store::{BranchId, BranchInfo, Error, LogStore, Op, OpId, Result, Seq, Store};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// How many records are read at a time.
const PAGE: usize = 4096;
/// The most faults told of one branch: after the first, the rest are often its echo.
const MOST: usize = 8;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// One line for each branch, in the order they were made.
    pub branches: Vec<String>,
    /// What is wrong, if anything.
    pub faults: Vec<String>,
    /// The records all branches own together: the commits in the log.
    pub commits: u64,
}

impl Report {
    pub fn sound(&self) -> bool {
        self.faults.is_empty()
    }
}

/// What is wrong with one branch, cut short at [`MOST`].
struct Faults<'a> {
    of: String,
    told: usize,
    all: &'a mut Vec<String>,
}

impl Faults<'_> {
    fn add(&mut self, what: String) {
        self.told += 1;
        match self.told.cmp(&(MOST + 1)) {
            std::cmp::Ordering::Less => self.all.push(format!("{}: {what}", self.of)),
            std::cmp::Ordering::Equal => self.all.push(format!("{}: and more", self.of)),
            std::cmp::Ordering::Greater => {}
        }
    }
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
        let mut faults = Faults { of: called(info), told: 0, all: &mut report.faults };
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
        let (line, own) = branch(store, info, &mut faults)?;
        report.commits += own;
        report.branches.push(line);
    }
    Ok(report)
}

/// `fools-host check LOG`: says what the log at `path` holds, and whether it is
/// sound. For a copy of a log: one that is being served is locked, and opening a
/// log cuts a torn end off it.
pub fn run(path: &Path) -> anyhow::Result<bool> {
    anyhow::ensure!(path.is_file(), "there is no log at {}", path.display());
    let store = match LogStore::open(path) {
        Err(Error::Locked) => anyhow::bail!("{} is being served: check a copy of it", path.display()),
        opened => opened.map_err(|error| anyhow::anyhow!("cannot open {}: {error}", path.display()))?,
    };
    let found = store.recovery();
    println!(
        "{}: {} commits, {} branches made, {} bytes of a torn end cut off",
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
    for line in &report.branches {
        println!("{line}");
    }
    for fault in &report.faults {
        println!("FAULT {fault}");
    }
    match report.faults.len() {
        0 => println!("sound: {} branches, {} commits, each version once and in its place", report.branches.len(), report.commits),
        faults => println!("NOT SOUND: {faults} faults"),
    }
    Ok(report.sound())
}

/// One branch: its line, and how many records it owns.
fn branch(store: &impl Store, info: &BranchInfo, faults: &mut Faults) -> Result<(String, u64)> {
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
    let mut sessions: HashSet<u128> = HashSet::new();
    let mut own: HashMap<OpId, Op> = HashMap::new();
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
            sessions.insert(record.id.session);
            if record.seq > cut {
                own.insert(record.id, record.op);
            }
        }
    }

    let mut line = match info.parent {
        Some(from) => format!("{} from branch {} at version {cut}", faults.of, from.branch.0),
        None => format!("{} (main)", faults.of),
    };
    line += &format!(": tip {}, {} of its own, {} sessions", info.tip, info.tip.saturating_sub(cut), sessions.len());
    if let Some((from, tip)) = parent {
        // What the parent did after the cut, under ids this branch used too.
        let (mut both, mut same, mut after) = (0u64, 0u64, cut);
        while after < tip {
            let page = store.tail(from, after, PAGE)?;
            let Some(last) = page.last() else { break };
            after = last.seq.max(after + 1);
            for record in &page {
                if let Some(op) = own.get(&record.id) {
                    both += 1;
                    same += u64::from(alike(op, &record.op));
                }
            }
        }
        line += &format!("; {both} operation ids on both sides of the cut, {same} of them the same operation, under way at the capture");
    }
    Ok((line, info.tip.saturating_sub(cut)))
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

    fn send(store: &mut MemStore, branch: BranchId, counter: u64, op: Op) -> Seq {
        store.commit(Request { branch, id: OpId { session: 7, counter }, time_ns: 0, op }).unwrap().seq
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
        // The fork sends the write that was in flight again, then one of its own under
        // a number its parent uses for another.
        send(&mut store, FORK, 3, append("2\n", 2));
        send(&mut store, FORK, 4, create("of-the-fork"));
        send(&mut store, BranchId::MAIN, 4, create("of-the-parent"));
        store
    }

    #[test]
    fn a_forked_volume_is_sound_and_its_fork_is_told() {
        let report = check(&forked()).unwrap();
        assert!(report.sound(), "{:?}", report.faults);
        assert_eq!(report.commits, 6);
        assert_eq!(report.branches[0], "branch 0 (main): tip 4, 4 of its own, 1 sessions");
        let fork = "branch 1 \"mch_fork\" from branch 0 at version 2: tip 4, 2 of its own, 1 sessions; \
                    2 operation ids on both sides of the cut, 1 of them the same operation, under way at the capture";
        assert_eq!(report.branches[1], fork);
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
                record.id.counter = 2;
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
