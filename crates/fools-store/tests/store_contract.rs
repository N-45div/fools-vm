//! The `Store` contract: one suite, run against every implementation.

mod common;
use common::*;
use fools_store::*;

/// Run each named check against a fresh `MemStore` and a fresh `LogStore`.
/// The log store is then reopened, and must show exactly what it showed before.
macro_rules! contract {
    ($($name:ident)*) => {
        mod mem_store {
            $(#[test] fn $name() { super::$name(&mut fools_store::MemStore::new()); })*
        }
        mod log_store {
            use super::common::*;
            $(#[test] fn $name() {
                let dir = TempDir::new();
                let mut store = fools_store::LogStore::open(dir.log()).unwrap();
                super::$name(&mut store);
                let before = dump(&store);
                drop(store);
                let store = fools_store::LogStore::open(dir.log()).unwrap();
                assert_eq!(store.recovery().truncated_bytes, 0);
                assert_eq!(dump(&store), before);
            })*
        }
    };
}

contract! {
    basic_file_operations
    directories_and_renames
    refused_operations_change_nothing
    writes_across_pages_holes_and_truncation
    reads_your_writes
    old_versions_do_not_change
    branches_are_isolated_both_ways
    inode_numbers_are_stable_across_branches
    branch_is_idempotent_by_key
    refuses_versions_beyond_the_tip_and_unknown_branches
    fork_resending_an_operation_the_parent_committed_after_the_fork
    resend_on_the_same_branch_has_no_second_effect
    ids_before_the_branch_point_are_inherited
    every_bit_of_a_session_id_counts
    batch_is_the_same_as_one_by_one
    tail_follows_the_log_through_ancestors
    bad_input_is_an_error
}

fn ok(store: &mut dyn Store, branch: BranchId, counter: u64, op: Op) -> Committed {
    let done = store.commit(req(branch, counter, op)).unwrap();
    assert!(!done.duplicate);
    assert_eq!(store.tip(branch).unwrap(), done.seq);
    done
}

fn made(c: Committed) -> Ino {
    match c.result {
        OpResult::Created(ino) => ino,
        other => panic!("expected a new inode, got {other:?}"),
    }
}

fn names(store: &dyn Store, v: Version, dir: Ino) -> Vec<String> {
    let list = store.readdir(v, dir).unwrap();
    list.into_iter().map(|e| String::from_utf8(e.name.to_vec()).unwrap()).collect()
}

fn text(store: &dyn Store, v: Version, ino: Ino) -> String {
    String::from_utf8(store.read(v, ino, 0, 100).unwrap()).unwrap()
}

fn basic_file_operations(s: &mut dyn Store) {
    let root = s.getattr(at(MAIN, 0), ROOT_INO).unwrap();
    assert_eq!((root.kind, root.nlink), (FileKind::Dir, 2));

    let f = made(ok(s, MAIN, 1, create(ROOT_INO, "b")));
    assert_eq!(ok(s, MAIN, 2, write(f, 0, "hello world")).result, OpResult::Written(11));
    let v = at(MAIN, 2);
    let a = s.lookup(v, ROOT_INO, b"b").unwrap();
    assert_eq!((a.ino, a.size, a.mode, a.nlink), (f, 11, 0o644, 1));
    assert_eq!((a.atime_ns, a.mtime_ns, a.ctime_ns), (10, 20, 20));
    assert_eq!(s.read(v, f, 6, 100).unwrap(), b"world");
    assert_eq!(s.read(v, f, 11, 100).unwrap(), b"");

    let op = Op::SetAttr { ino: f, mode: Some(0o100600), atime_ns: Some(-5), mtime_ns: None };
    ok(s, MAIN, 3, op);
    let a = s.getattr(at(MAIN, 3), f).unwrap();
    assert_eq!((a.mode, a.atime_ns, a.mtime_ns, a.ctime_ns), (0o600, -5, 20, 30));

    ok(s, MAIN, 4, create(ROOT_INO, "a"));
    assert_eq!(names(s, at(MAIN, 4), ROOT_INO), ["a", "b"]);
    ok(s, MAIN, 5, unlink(ROOT_INO, "b"));
    let v = at(MAIN, 5);
    assert_eq!(names(s, v, ROOT_INO), ["a"]);
    assert!(matches!(s.lookup(v, ROOT_INO, b"b"), Err(Error::NotFound)));
    // An open file outlives its name.
    assert_eq!(s.getattr(v, f).unwrap().nlink, 0);
    assert_eq!(text(s, v, f), "hello world");
    ok(s, MAIN, 6, write(f, 0, "J"));
    assert_eq!(text(s, at(MAIN, 6), f), "Jello world");

    assert_eq!(ok(s, MAIN, 7, Op::Noop).seq, 7);
    assert_eq!(view(s, at(MAIN, 6)), view(s, at(MAIN, 7)));
}

fn directories_and_renames(s: &mut dyn Store) {
    let d = made(ok(s, MAIN, 1, mkdir(ROOT_INO, "d")));
    let e = made(ok(s, MAIN, 2, mkdir(d, "e")));
    let f = made(ok(s, MAIN, 3, create(e, "f")));
    let g = made(ok(s, MAIN, 4, create(ROOT_INO, "g")));
    assert_eq!(s.getattr(at(MAIN, 4), d).unwrap().nlink, 3);

    // A directory cannot go below itself; a non-empty one cannot go away.
    let bad = |s: &mut dyn Store, op| s.commit(req(MAIN, 99, op)).unwrap_err();
    assert!(matches!(bad(s, rename(ROOT_INO, "d", e, "x")), Error::InvalidArgument(_)));
    assert!(matches!(bad(s, rename(ROOT_INO, "d", d, "x")), Error::InvalidArgument(_)));
    assert!(matches!(bad(s, rmdir(ROOT_INO, "d")), Error::NotEmpty));
    assert!(matches!(bad(s, rename(ROOT_INO, "g", ROOT_INO, "d")), Error::IsADirectory));
    assert!(matches!(bad(s, rename(ROOT_INO, "d", ROOT_INO, "g")), Error::NotADirectory));

    // Replace a file.
    ok(s, MAIN, 5, rename(e, "f", ROOT_INO, "g"));
    let v = at(MAIN, 5);
    assert_eq!(s.lookup(v, ROOT_INO, b"g").unwrap().ino, f);
    assert_eq!(s.getattr(v, g).unwrap().nlink, 0);
    assert!(names(s, v, e).is_empty());

    // Move a directory, then replace an empty one with it.
    ok(s, MAIN, 6, rename(d, "e", ROOT_INO, "e"));
    let v = at(MAIN, 6);
    assert_eq!(s.getattr(v, d).unwrap().nlink, 2);
    assert_eq!(s.getattr(v, ROOT_INO).unwrap().nlink, 4);
    ok(s, MAIN, 7, rename(ROOT_INO, "e", ROOT_INO, "d"));
    let v = at(MAIN, 7);
    assert_eq!(names(s, v, ROOT_INO), ["d", "g"]);
    assert_eq!(s.lookup(v, ROOT_INO, b"d").unwrap().ino, e);
    assert_eq!(s.getattr(v, ROOT_INO).unwrap().nlink, 3);

    // Nothing can be made in a removed directory.
    assert!(matches!(bad(s, create(d, "x")), Error::NotFound));
    ok(s, MAIN, 8, rmdir(ROOT_INO, "d"));
    assert_eq!(names(s, at(MAIN, 8), ROOT_INO), ["g"]);

    // Onto itself: allowed, no change.
    ok(s, MAIN, 9, rename(ROOT_INO, "g", ROOT_INO, "g"));
    assert_eq!(view(s, at(MAIN, 8)), view(s, at(MAIN, 9)));
}

fn refused_operations_change_nothing(s: &mut dyn Store) {
    ok(s, MAIN, 1, create(ROOT_INO, "f"));
    let before = dump(s);
    assert!(matches!(s.commit(req(MAIN, 2, create(ROOT_INO, "f"))), Err(Error::Exists)));
    assert_eq!(dump(s), before);
    // The id was not used up: the operation can succeed later.
    ok(s, MAIN, 3, unlink(ROOT_INO, "f"));
    ok(s, MAIN, 2, create(ROOT_INO, "f"));
}

fn writes_across_pages_holes_and_truncation(s: &mut dyn Store) {
    let page = PAGE_SIZE as u64;
    let f = made(ok(s, MAIN, 1, create(ROOT_INO, "f")));
    let truncate = |size| Op::Truncate { ino: f, size };
    let read = |s: &dyn Store, seq| s.read(at(MAIN, seq), f, 0, MAX_IO).unwrap();
    let mut want = vec![0u8; 3 * PAGE_SIZE + 5];

    // Starting in a hole on page 1, ending on page 3.
    let data: Vec<u8> = (0..2 * PAGE_SIZE).map(|i| (i % 251) as u8 + 1).collect();
    ok(s, MAIN, 2, write(f, page + 5, data.clone()));
    want[PAGE_SIZE + 5..].copy_from_slice(&data);
    assert_eq!(read(s, 2), want);
    assert_eq!(s.read(at(MAIN, 2), f, page + 4, 3).unwrap(), [0, 1, 2]);

    // Shrink into page 1, then grow: the cut bytes must not come back.
    ok(s, MAIN, 3, truncate(page + 7));
    ok(s, MAIN, 4, truncate(3 * page));
    want.truncate(PAGE_SIZE + 7);
    assert_eq!(read(s, 3), want);
    want.resize(3 * PAGE_SIZE, 0);
    assert_eq!(read(s, 4), want);

    // A short overwrite at the start of a page keeps the rest of it.
    ok(s, MAIN, 5, write(f, page, "xyz"));
    want[PAGE_SIZE..PAGE_SIZE + 3].copy_from_slice(b"xyz");
    assert_eq!(read(s, 5), want);

    ok(s, MAIN, 6, truncate(0));
    assert!(read(s, 6).is_empty());
    // Writing nothing does not extend the file.
    ok(s, MAIN, 7, write(f, 100, ""));
    assert_eq!(s.getattr(at(MAIN, 7), f).unwrap().size, 0);
    ok(s, MAIN, 8, truncate(MAX_FILE_SIZE));
    assert_eq!(s.read(at(MAIN, 8), f, MAX_FILE_SIZE - 2, 100).unwrap(), [0, 0]);
    ok(s, MAIN, 9, truncate(1));
}

fn reads_your_writes(s: &mut dyn Store) {
    let f = made(ok(s, MAIN, 1, create(ROOT_INO, "f")));
    for n in 2..20u64 {
        let done = ok(s, MAIN, n, write(f, 0, format!("{n:03}")));
        assert_eq!(text(s, at(MAIN, done.seq), f), format!("{n:03}"));
    }
}

fn old_versions_do_not_change(s: &mut dyn Store) {
    let f = made(ok(s, MAIN, 1, create(ROOT_INO, "f")));
    let ops = [
        write(f, 0, "one"),
        write(f, 1, "two"),
        write(f, 5000, "far"),
        Op::Truncate { ino: f, size: 2 },
        mkdir(ROOT_INO, "d"),
        rename(ROOT_INO, "f", ROOT_INO, "g"),
        unlink(ROOT_INO, "g"),
    ];
    let mut seen = vec![view(s, at(MAIN, 0)), view(s, at(MAIN, 1))];
    for (i, op) in ops.into_iter().enumerate() {
        ok(s, MAIN, i as u64 + 2, op);
        for (seq, old) in seen.iter().enumerate() {
            assert_eq!(&view(s, at(MAIN, seq as u64)), old, "version {seq} changed");
        }
        seen.push(view(s, at(MAIN, seen.len() as u64)));
    }
}

fn branches_are_isolated_both_ways(s: &mut dyn Store) {
    let f = made(ok(s, MAIN, 1, create(ROOT_INO, "f")));
    ok(s, MAIN, 2, write(f, 0, "base"));
    ok(s, MAIN, 3, write(f, 0, "late"));
    let child = s.branch(MAIN, 2, "vm").unwrap();
    assert_eq!(s.tip(child).unwrap(), 2);
    assert_eq!(text(s, at(child, 2), f), "base");

    ok(s, child, 100, write(f, 0, "kid!"));
    ok(s, child, 101, create(ROOT_INO, "kid"));
    ok(s, MAIN, 4, create(ROOT_INO, "mom"));
    assert_eq!(text(s, at(MAIN, 4), f), "late");
    assert_eq!(names(s, at(MAIN, 4), ROOT_INO), ["f", "mom"]);
    assert_eq!(text(s, at(child, 4), f), "kid!");
    assert_eq!(names(s, at(child, 4), ROOT_INO), ["f", "kid"]);
    // The shared prefix reads the same from both.
    for seq in 0..=2 {
        assert_eq!(view(s, at(MAIN, seq)), view(s, at(child, seq)));
    }
}

fn inode_numbers_are_stable_across_branches(s: &mut dyn Store) {
    let f = made(ok(s, MAIN, 1, create(ROOT_INO, "f")));
    let child = s.branch(MAIN, 1, "vm").unwrap();
    ok(s, MAIN, 2, rename(ROOT_INO, "f", ROOT_INO, "g"));
    ok(s, child, 3, create(ROOT_INO, "x"));
    assert_eq!(s.lookup(at(MAIN, 2), ROOT_INO, b"g").unwrap().ino, f);
    assert_eq!(s.lookup(at(child, 2), ROOT_INO, b"f").unwrap().ino, f);
}

fn branch_is_idempotent_by_key(s: &mut dyn Store) {
    for n in 1..=3 {
        ok(s, MAIN, n, Op::Noop);
    }
    let a = s.branch(MAIN, 2, "vm-a").unwrap();
    ok(s, a, 10, Op::Noop);
    assert_eq!(s.branch(MAIN, 2, "vm-a").unwrap(), a);
    assert_eq!(s.tip(a).unwrap(), 3);
    let b = s.branch(MAIN, 2, "vm-b").unwrap();
    assert_ne!(a, b);
    let conflict = |r| matches!(r, Err(Error::KeyConflict { existing }) if existing == a);
    assert!(conflict(s.branch(MAIN, 1, "vm-a")));
    assert!(conflict(s.branch(b, 2, "vm-a")));
    assert_eq!(s.branches().len(), 3);
    let info = &s.branches()[1];
    assert_eq!((info.id, info.parent, info.tip), (a, Some(at(MAIN, 2)), 3));
    assert_eq!(info.key.as_deref(), Some("vm-a"));
}

fn refuses_versions_beyond_the_tip_and_unknown_branches(s: &mut dyn Store) {
    let f = made(ok(s, MAIN, 1, create(ROOT_INO, "f")));
    let child = s.branch(MAIN, 0, "vm").unwrap();
    // Version 1 exists on the parent, but not on the child.
    for (branch, seq, tip) in [(MAIN, 2, 1), (MAIN, u64::MAX, 1), (child, 1, 0)] {
        let v = at(branch, seq);
        let refused = |e: Error| match e {
            Error::BeyondTip { branch: b, requested, tip: t } => {
                assert_eq!((b, requested, t), (branch, seq, tip))
            }
            other => panic!("{other}"),
        };
        refused(s.getattr(v, ROOT_INO).unwrap_err());
        refused(s.lookup(v, ROOT_INO, b"f").unwrap_err());
        refused(s.readdir(v, ROOT_INO).unwrap_err());
        refused(s.read(v, f, 0, 1).unwrap_err());
        refused(s.tail(branch, seq, 1).unwrap_err());
        refused(s.branch(branch, seq, "too-new").unwrap_err());
    }
    for id in [BranchId(2), BranchId(u64::MAX)] {
        let none = |e: Error| assert!(matches!(e, Error::NoSuchBranch(b) if b == id));
        none(s.getattr(at(id, 0), ROOT_INO).unwrap_err());
        none(s.tip(id).unwrap_err());
        none(s.tail(id, 0, 1).unwrap_err());
        none(s.branch(id, 0, "x").unwrap_err());
        none(s.commit(req(id, 9, Op::Noop)).unwrap_err());
    }
    assert_eq!(s.branches().len(), 2);
}

/// A client whose memory is at version V has sent operation 57. The parent
/// commits it at V+1. The machine is then forked from its snapshot at V, and
/// the fork, not knowing, sends 57 again on its own branch.
fn fork_resending_an_operation_the_parent_committed_after_the_fork(s: &mut dyn Store) {
    let f = made(ok(s, MAIN, 1, create(ROOT_INO, "f")));
    let v = ok(s, MAIN, 2, write(f, 0, "old")).seq;
    let op57 = write(f, 0, "new");

    let on_parent = ok(s, MAIN, 57, op57.clone());
    assert_eq!(on_parent.seq, v + 1);
    let child = s.branch(MAIN, v, "fork").unwrap();
    assert_eq!(text(s, at(child, v), f), "old");

    let on_child = s.commit(req(child, 57, op57.clone())).unwrap();
    assert!(!on_child.duplicate, "the child was told its write had already happened");
    assert_eq!(on_child.seq, v + 1);
    assert_eq!(text(s, at(child, v + 1), f), "new");

    // From here on, each side knows its own 57.
    for (branch, first) in [(MAIN, on_parent), (child, on_child)] {
        let again = s.commit(req(branch, 57, op57.clone())).unwrap();
        assert_eq!(again, Committed { duplicate: true, ..first });
        assert_eq!(s.tip(branch).unwrap(), v + 1);
    }
}

fn resend_on_the_same_branch_has_no_second_effect(s: &mut dyn Store) {
    let first = ok(s, MAIN, 1, create(ROOT_INO, "f"));
    let f = made(first);
    ok(s, MAIN, 2, write(f, 0, "aaa"));
    ok(s, MAIN, 3, write(f, 0, "bbb"));
    ok(s, MAIN, 4, unlink(ROOT_INO, "f"));
    let before = dump(s);
    // Executed again, 1 would make a file and 2 would undo 3.
    let again = s.commit(req(MAIN, 1, create(ROOT_INO, "f"))).unwrap();
    assert_eq!(again, Committed { duplicate: true, ..first });
    let again = s.commit(req(MAIN, 2, write(f, 0, "aaa"))).unwrap();
    assert_eq!((again.seq, again.result), (2, OpResult::Written(3)));
    assert_eq!(dump(s), before);
    // Same counter, other session: another operation.
    let other = Request { id: OpId { session: 2, counter: 1 }, ..req(MAIN, 1, Op::Noop) };
    assert!(!s.commit(other).unwrap().duplicate);
}

fn ids_before_the_branch_point_are_inherited(s: &mut dyn Store) {
    let first = ok(s, MAIN, 1, create(ROOT_INO, "f"));
    ok(s, MAIN, 2, Op::Noop);
    let child = s.branch(MAIN, 1, "child").unwrap();
    let grandchild = s.branch(child, 1, "grandchild").unwrap();
    for b in [child, grandchild] {
        let again = s.commit(req(b, 1, create(ROOT_INO, "f"))).unwrap();
        assert_eq!(again, Committed { duplicate: true, ..first });
        assert_eq!(s.tip(b).unwrap(), 1);
    }
    // And a child's ids stay out of its parent.
    ok(s, child, 7, Op::Noop);
    ok(s, MAIN, 7, Op::Noop);
    ok(s, grandchild, 7, Op::Noop);
}

/// The reopening at the end of the contract is what makes this hold in the log
/// as well as in memory.
fn every_bit_of_a_session_id_counts(s: &mut dyn Store) {
    let sessions = [5, 5 | 1 << 64, 5 | 1 << 127, u128::MAX];
    let request = |i: usize| Request { id: OpId { session: sessions[i], counter: 1 }, ..req(MAIN, 1, create(ROOT_INO, &format!("f{i}"))) };
    for i in 0..sessions.len() {
        let done = s.commit(request(i)).unwrap();
        assert_eq!((done.seq, done.duplicate), (i as u64 + 1, false));
    }
    for i in 0..sessions.len() {
        let again = s.commit(request(i)).unwrap();
        assert_eq!((again.seq, again.duplicate), (i as u64 + 1, true));
    }
}

fn batch_is_the_same_as_one_by_one(s: &mut dyn Store) {
    let child = s.branch(MAIN, 0, "vm").unwrap();
    let batch = vec![
        req(MAIN, 1, create(ROOT_INO, "f")),
        req(MAIN, 2, write(2, 0, "x")),
        req(MAIN, 3, create(ROOT_INO, "f")),
        req(MAIN, 2, write(2, 0, "x")),
        req(child, 1, create(ROOT_INO, "g")),
        req(BranchId(9), 1, Op::Noop),
        req(MAIN, 4, Op::Noop),
    ];
    let mut one = MemStore::new();
    one.branch(MAIN, 0, "vm").unwrap();
    let want: Vec<_> = batch.iter().map(|r| format!("{:?}", one.commit(r.clone()))).collect();
    let got = s.commit_batch(batch).unwrap();
    assert_eq!(got.iter().map(|r| format!("{r:?}")).collect::<Vec<_>>(), want);
    assert!(got[3].as_ref().unwrap().duplicate);
    assert_eq!(dump(s), dump(&one));
    assert!(s.commit_batch(Vec::new()).unwrap().is_empty());
}

fn tail_follows_the_log_through_ancestors(s: &mut dyn Store) {
    for n in 1..=5 {
        ok(s, MAIN, n, Op::Noop);
    }
    let child = s.branch(MAIN, 3, "child").unwrap();
    for n in 14..=16 {
        ok(s, child, n, Op::Noop);
    }
    let grandchild = s.branch(child, 5, "grandchild").unwrap();
    // Branched inside what the child itself inherited.
    let early = s.branch(child, 2, "early").unwrap();
    ok(s, grandchild, 26, Op::Noop);
    ok(s, early, 33, Op::Noop);

    let ids = |s: &dyn Store, b, after, limit| -> Vec<u64> {
        let got = s.tail(b, after, limit).unwrap();
        for (i, r) in got.iter().enumerate() {
            assert_eq!(r.seq, after + 1 + i as u64);
        }
        got.iter().map(|r| r.id.counter).collect()
    };
    assert_eq!(ids(s, MAIN, 0, 99), [1, 2, 3, 4, 5]);
    assert_eq!(ids(s, child, 0, usize::MAX), [1, 2, 3, 14, 15, 16]);
    assert_eq!(ids(s, grandchild, 0, 99), [1, 2, 3, 14, 15, 26]);
    assert_eq!(ids(s, early, 0, 99), [1, 2, 33]);
    assert_eq!(ids(s, grandchild, 2, 3), [3, 14, 15]);
    assert_eq!(ids(s, grandchild, 1, 1), [2]);
    assert!(ids(s, grandchild, 6, 9).is_empty());
    assert!(ids(s, grandchild, 0, 0).is_empty());
}

fn bad_input_is_an_error(s: &mut dyn Store) {
    let f = made(ok(s, MAIN, 1, create(ROOT_INO, "f")));
    let before = dump(s);
    let long = "n".repeat(MAX_NAME + 1);
    for name in ["", ".", "..", "a/b", "a\0b", long.as_str()] {
        assert!(matches!(s.commit(req(MAIN, 2, create(ROOT_INO, name))), Err(Error::InvalidName)));
        let looked = s.lookup(at(MAIN, 1), ROOT_INO, name.as_bytes());
        assert!(matches!(looked, Err(Error::InvalidName)));
    }
    let fails = |s: &mut dyn Store, op| s.commit(req(MAIN, 2, op)).unwrap_err();
    assert!(matches!(fails(s, write(f, u64::MAX, "x")), Error::TooLarge));
    assert!(matches!(fails(s, write(f, MAX_FILE_SIZE, "x")), Error::TooLarge));
    assert!(matches!(fails(s, write(f, 0, vec![0; MAX_IO + 1])), Error::TooLarge));
    assert!(matches!(fails(s, Op::Truncate { ino: f, size: u64::MAX }), Error::TooLarge));
    assert!(matches!(fails(s, write(ROOT_INO, 0, "x")), Error::IsADirectory));
    assert!(matches!(fails(s, write(77, 0, "x")), Error::NoSuchInode(77)));
    assert!(matches!(fails(s, create(f, "x")), Error::NotADirectory));
    assert!(matches!(fails(s, rmdir(ROOT_INO, "f")), Error::NotADirectory));
    assert!(matches!(fails(s, unlink(ROOT_INO, "nope")), Error::NotFound));
    assert!(matches!(s.read(at(MAIN, 1), f, 0, MAX_IO + 1), Err(Error::TooLarge)));
    assert!(matches!(s.read(at(MAIN, 1), ROOT_INO, 0, 1), Err(Error::IsADirectory)));
    assert_eq!(s.read(at(MAIN, 1), f, u64::MAX, 10).unwrap(), b"");
    assert!(matches!(s.readdir(at(MAIN, 1), f), Err(Error::NotADirectory)));
    for key in [String::new(), "k".repeat(MAX_KEY + 1)] {
        assert!(matches!(s.branch(MAIN, 0, &key), Err(Error::InvalidArgument(_))));
    }
    let huge = vec![req(MAIN, 2, write(f, 0, vec![0; MAX_IO])); 5];
    assert!(matches!(s.commit_batch(huge), Err(Error::TooLarge)));
    assert_eq!(dump(s), before);
}
