//! What a `LogStore` holds after its file was cut short, damaged, or its
//! process killed.

mod common;
use common::*;
use fools_store::*;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

const HEADER: usize = 16;

/// A log's bytes, and after each acknowledged call the file length and
/// everything the store showed.
struct History {
    bytes: Vec<u8>,
    acked: Vec<(usize, Dump)>,
}

fn history() -> History {
    let dir = TempDir::new();
    let mut s = LogStore::open(dir.log()).unwrap();
    let mut acked = Vec::new();
    let mut ack = |s: &LogStore| {
        acked.push((std::fs::metadata(dir.log()).unwrap().len() as usize, dump(s)));
    };
    ack(&s);
    let child = BranchId(1);
    let calls: Vec<Vec<Request>> = vec![
        vec![req(MAIN, 1, create(ROOT_INO, "f"))],
        vec![req(MAIN, 2, write(2, 0, "first"))],
        vec![],
        vec![req(child, 3, write(2, 4094, "over a page"))],
        vec![req(MAIN, 3, write(2, 2, "batch")), req(MAIN, 4, mkdir(ROOT_INO, "d")), req(child, 5, rename(ROOT_INO, "f", ROOT_INO, "g"))],
        vec![req(MAIN, 6, unlink(ROOT_INO, "f"))],
        vec![req(child, 6, Op::Truncate { ino: 2, size: 1 })],
    ];
    for call in calls {
        if call.is_empty() {
            assert_eq!(s.branch(MAIN, 1, "vm").unwrap(), child);
        }
        for done in s.commit_batch(call).unwrap() {
            done.unwrap();
        }
        ack(&s);
    }
    drop(s);
    History { bytes: std::fs::read(dir.log()).unwrap(), acked }
}

impl History {
    /// The last call acknowledged when the file was at most `len` long.
    fn before(&self, len: usize) -> &(usize, Dump) {
        self.acked.iter().rev().find(|(l, _)| *l <= len).unwrap_or(&self.acked[0])
    }
}

/// Open `path`, expect exactly `want` with `cut` bytes dropped, and check that
/// the store goes on working and stays correct over another reopen.
fn expect(path: &Path, options: Options, want: &Dump, cut: usize, what: &str) {
    let mut s = LogStore::open_with(path, options).unwrap_or_else(|e| panic!("{what}: {e}"));
    assert_eq!(&dump(&s), want, "{what}");
    assert_eq!(s.recovery().truncated_bytes, cut as u64, "{what}");
    s.commit(req(MAIN, 1000, create(ROOT_INO, "after"))).unwrap();
    let after = dump(&s);
    drop(s);
    let s = open_fast(path).unwrap();
    assert_eq!(s.recovery().truncated_bytes, 0, "{what}");
    assert_eq!(dump(&s), after, "{what}");
}

const FAST: Options = Options { sync: false, salvage: false };
const SALVAGE: Options = Options { sync: false, salvage: true };

#[test]
fn a_log_cut_at_any_byte_opens_at_the_last_whole_record() {
    let h = history();
    let dir = TempDir::new();
    for len in 0..=h.bytes.len() {
        std::fs::write(dir.log(), &h.bytes[..len]).unwrap();
        let (kept, want) = h.before(len);
        let cut = len.saturating_sub(*kept);
        expect(&dir.log(), FAST, want, cut, &format!("cut at {len}"));
    }
}

#[test]
fn a_tail_that_became_zeros_or_garbage_is_cut_off() {
    let h = history();
    let dir = TempDir::new();
    let (kept, want) = &h.acked[h.acked.len() - 2];
    for fill in [0u8, 0xA5] {
        for from in *kept..h.bytes.len() {
            let mut bytes = h.bytes.clone();
            bytes[from..].fill(fill);
            if bytes == h.bytes {
                continue;
            }
            std::fs::write(dir.log(), &bytes).unwrap();
            let what = format!("{fill:#x} from {from}");
            expect(&dir.log(), FAST, want, bytes.len() - kept, &what);
        }
    }
}

#[test]
fn a_flipped_byte_is_cut_off_in_the_last_record_and_refused_before_it() {
    let h = history();
    let dir = TempDir::new();
    let last = h.acked[h.acked.len() - 2].0;
    for i in 0..h.bytes.len() {
        for flip in [0x01, 0x80, 0xFF] {
            let what = format!("byte {i} ^ {flip:#x}");
            let mut bytes = h.bytes.clone();
            bytes[i] ^= flip;
            std::fs::write(dir.log(), &bytes).unwrap();
            if i < HEADER {
                assert!(matches!(open_fast(&dir.log()), Err(Error::NotALog)), "{what}");
                assert_eq!(std::fs::read(dir.log()).unwrap(), bytes, "{what}");
                continue;
            }
            let (kept, want) = h.before(i);
            if i >= last {
                expect(&dir.log(), FAST, want, bytes.len() - kept, &what);
                continue;
            }
            // Acknowledged records follow: dropping them must be asked for.
            match open_fast(&dir.log()) {
                Err(Error::Corrupt { offset, .. }) => assert_eq!(offset, *kept as u64, "{what}"),
                other => panic!("{what}: {:?}", other.map(|s| s.recovery())),
            }
            assert_eq!(std::fs::read(dir.log()).unwrap(), bytes, "{what}");
            expect(&dir.log(), SALVAGE, want, bytes.len() - kept, &what);
        }
    }
}

/// The bytes of a log whose only record is what `call` appends.
fn log_of_one_record(call: impl FnOnce(&mut LogStore)) -> Vec<u8> {
    let dir = TempDir::new();
    let mut s = open_fast(&dir.log()).unwrap();
    call(&mut s);
    drop(s);
    std::fs::read(dir.log()).unwrap()
}

/// Overwrite part of that record and give it the checksum that goes with it.
fn forge(log: &[u8], at: usize, field: &[u8]) -> Vec<u8> {
    const PAYLOAD: usize = HEADER + 12;
    let mut out = log.to_vec();
    out[PAYLOAD + at..PAYLOAD + at + field.len()].copy_from_slice(field);
    let mut sum = crc32fast::Hasher::new();
    sum.update(&(HEADER as u64).to_le_bytes());
    sum.update(&((log.len() - PAYLOAD) as u32).to_le_bytes());
    sum.update(&out[PAYLOAD..]);
    out[HEADER + 8..PAYLOAD].copy_from_slice(&sum.finalize().to_le_bytes());
    out
}

/// The checksum of such a record is fine; what it claims to have done is not.
#[test]
fn a_record_that_replays_to_another_outcome_is_refused() {
    let commit = log_of_one_record(|s| assert_eq!(s.commit(req(MAIN, 1, create(ROOT_INO, "f"))).unwrap().result, OpResult::Created(2)));
    let branch = log_of_one_record(|s| assert_eq!(s.branch(MAIN, 0, "vm").unwrap(), BranchId(1)));
    let number = |n: u64| n.to_le_bytes();
    let dir = TempDir::new();

    // The control: writing back the same version gives the same file, and
    // another time, which is no outcome, gives a log that opens.
    assert_eq!(forge(&commit, 9, &number(1)), commit);
    assert_eq!(forge(&branch, 1, &number(1)), branch);
    std::fs::write(dir.log(), forge(&commit, 41, &number(77))).unwrap();
    assert_eq!(open_fast(&dir.log()).unwrap().tail(MAIN, 0, 9).unwrap()[0].time_ns, 77);

    for (what, bytes) in [
        ("version", forge(&commit, 9, &number(2))),
        ("kind of result", forge(&commit, 49, &[0])),
        ("inode made", forge(&commit, 50, &number(3))),
        ("branch made", forge(&branch, 1, &number(2))),
    ] {
        std::fs::write(dir.log(), &bytes).unwrap();
        for options in [FAST, SALVAGE] {
            match LogStore::open_with(dir.log(), options) {
                Err(Error::Corrupt { offset, .. }) => assert_eq!(offset, HEADER as u64, "{what}"),
                other => panic!("{what}: {:?}", other.map(|s| s.recovery())),
            }
        }
        assert_eq!(std::fs::read(dir.log()).unwrap(), bytes, "{what}");
    }
}

/// 64 MiB, so that whatever a commit accepts, recovery accepts too.
#[test]
fn the_largest_batch_reopens() {
    let dir = TempDir::new();
    let mut s = open_fast(&dir.log()).unwrap();
    s.commit(req(MAIN, 0, create(ROOT_INO, "f"))).unwrap();
    let batch = |last: usize| -> Vec<Request> {
        let sizes = [MAX_IO, MAX_IO, MAX_IO, last];
        sizes.into_iter().enumerate().map(|(i, size)| req(MAIN, i as u64 + 1, write(2, 0, vec![i as u8 + 1; size]))).collect()
    };
    // Each request counts as its data plus 1 KiB.
    let most = MAX_BATCH_BYTES - 3 * MAX_IO - 4 * 1024;
    assert!(matches!(s.commit_batch(batch(most + 1)), Err(Error::TooLarge)));
    for done in s.commit_batch(batch(most)).unwrap() {
        done.unwrap();
    }
    let records = s.tail(MAIN, 0, 9).unwrap();
    drop(s);

    let s = open_fast(&dir.log()).unwrap();
    assert_eq!((s.recovery().commits, s.recovery().truncated_bytes), (5, 0));
    // Not `assert_eq`, which would print them.
    assert!(s.tail(MAIN, 0, 9).unwrap() == records);
}

#[test]
fn a_foreign_file_is_left_alone() {
    let dir = TempDir::new();
    for content in ["short", "something else entirely, and longer than a header"] {
        std::fs::write(dir.log(), content).unwrap();
        assert!(matches!(LogStore::open(dir.log()), Err(Error::NotALog)));
        assert_eq!(std::fs::read_to_string(dir.log()).unwrap(), content);
    }
}

#[test]
fn a_log_opens_once_at_a_time() {
    let dir = TempDir::new();
    let first = LogStore::open(dir.log()).unwrap();
    assert!(matches!(LogStore::open(dir.log()), Err(Error::Locked)));
    drop(first);
    LogStore::open(dir.log()).unwrap();
}

/// Not a test of its own: the process that the next test kills. It commits for
/// ever and prints each version once acknowledged.
#[test]
#[ignore = "helper process for a_killed_process_loses_nothing_it_acknowledged"]
fn helper_commit_until_killed() {
    let Some(path) = std::env::var_os("FOOLS_STORE_VICTIM") else {
        return;
    };
    let mut s = LogStore::open(path).unwrap();
    for n in s.tip(MAIN).unwrap() + 1..=u64::MAX {
        let op = if n == 1 { create(ROOT_INO, "f") } else { write(2, n * 100, vec![n as u8; 9000]) };
        println!("\nacked {}", s.commit(req(MAIN, n, op)).unwrap().seq);
    }
}

#[test]
fn a_killed_process_loses_nothing_it_acknowledged() {
    let dir = TempDir::new();
    let mut last = 0;
    for round in 1..=5u64 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "helper_commit_until_killed", "--ignored", "--nocapture"])
            .env("FOOLS_STORE_VICTIM", dir.log())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let goal = last + 20 + round;
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let acked = |line: String| line.strip_prefix("acked ").map(|n| n.parse::<u64>().unwrap());
        while last < goal {
            let line = lines.next().expect("helper stopped early").unwrap();
            last = acked(line).unwrap_or(last);
        }
        child.kill().unwrap();
        child.wait().unwrap();
        // Acknowledged between our last look and its death.
        last = lines.map_while(|l| l.ok()).filter_map(acked).last().unwrap_or(last);

        let s = LogStore::open(dir.log()).unwrap();
        let tip = s.tip(MAIN).unwrap();
        assert!(tip == last || tip == last + 1, "acknowledged {last}, found {tip}");
        let ids: Vec<u64> = s.tail(MAIN, 0, usize::MAX).unwrap().iter().map(|r| r.id.counter).collect();
        assert_eq!(ids, (1..=tip).collect::<Vec<_>>());
        last = tip;
    }
}
