//! The tools that compare worlds (`fools_host::worlds`) held to worlds whose files are known: worlds
//! made by hand, and a few hundred made at random and compared with every byte of them read out.

use fools_host::worlds::{changes, common, export, last_cut, render, search, told, tree, world, Change, Search, Who};
use fools_store::{BranchId, FileKind, Ino, LogStore, MemStore, Op, OpId, OpResult, Request, Seq, Store, Version, ROOT_INO};
use std::collections::BTreeMap;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const MAIN: BranchId = BranchId::MAIN;

/// Commits `op` on `branch`, and gives the inode it made, if it made one.
fn done(store: &mut impl Store, branch: BranchId, op: Op) -> Ino {
    let counter = store.branches().iter().map(|info| info.tip).sum::<u64>() + 1;
    match store.commit(Request { branch, id: OpId { session: 9, counter }, time_ns: 0, op }).unwrap().result {
        OpResult::Created(ino) => ino,
        _ => 0,
    }
}

fn file(store: &mut impl Store, branch: BranchId, parent: Ino, name: &str, text: &str) -> Ino {
    let ino = done(store, branch, Op::Create { parent, name: name.to_owned().into(), mode: 0o644 });
    write(store, branch, ino, 0, text);
    ino
}

fn write(store: &mut impl Store, branch: BranchId, ino: Ino, offset: u64, text: &str) {
    done(store, branch, Op::Write { ino, offset, data: text.to_owned().into() });
}

fn directory(store: &mut impl Store, branch: BranchId, name: &str) -> Ino {
    done(store, branch, Op::Mkdir { parent: ROOT_INO, name: name.to_owned().into(), mode: 0o755 })
}

fn tip(store: &impl Store, branch: BranchId) -> Version {
    Version { branch, seq: store.tip(branch).unwrap() }
}

/// What the two tips did since the version they both come from.
fn between(store: &impl Store, a: BranchId, b: BranchId) -> Vec<Change> {
    let (a, b) = (tip(store, a), tip(store, b));
    changes(store, common(&store.branches(), a, b), a, b).unwrap()
}

fn who(changes: &[Change]) -> Vec<(String, Who)> {
    changes.iter().map(|change| (String::from_utf8(change.path.clone()).unwrap(), change.who)).collect()
}

/// A directory of this test alone, removed at the end.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("fools-worlds-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir(&path).unwrap();
        Scratch(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---- Which version two worlds both come from ----

/// Main to 10; branch 1 cut at 4 and branch 2 at 7, both to 12; branch 3 cut from branch 1 at 9, and
/// branch 4 from branch 1 at 4, its own beginning. Would catch: the cut of one world taken for that
/// of both, and a version before a world's cut taken as the branch's own.
#[test]
fn the_common_version_is_the_newest_in_both_histories() {
    let mut store = MemStore::new();
    let grow = |store: &mut MemStore, branch: BranchId, to: Seq| {
        while store.tip(branch).unwrap() < to {
            done(store, branch, Op::Noop);
        }
    };
    grow(&mut store, MAIN, 10);
    let one = store.branch(MAIN, 4, "one").unwrap();
    let two = store.branch(MAIN, 7, "two").unwrap();
    grow(&mut store, one, 12);
    grow(&mut store, two, 12);
    let three = store.branch(one, 9, "three").unwrap();
    let four = store.branch(one, 4, "four").unwrap();
    grow(&mut store, three, 11);
    grow(&mut store, four, 6);
    let at = |branch, seq| Version { branch, seq };
    for (a, b, expected) in [
        (at(one, 12), at(two, 12), at(MAIN, 4)),
        (at(MAIN, 10), at(two, 12), at(MAIN, 7)),
        (at(MAIN, 5), at(two, 12), at(MAIN, 5)),
        (at(three, 11), at(one, 12), at(one, 9)),
        (at(three, 11), at(two, 12), at(MAIN, 4)),
        (at(three, 11), at(four, 6), at(one, 4)),
        (at(three, 7), at(one, 12), at(one, 7)),
        (at(three, 2), at(two, 12), at(MAIN, 2)),
        (at(one, 6), at(one, 12), at(one, 6)),
    ] {
        assert_eq!(common(&store.branches(), a, b), expected, "{a:?} {b:?}");
        assert_eq!(common(&store.branches(), b, a), expected, "{b:?} {a:?}");
    }
}

// ---- What each did ----

/// Would catch: a file both made taken for one; files told by their number, which two worlds give to
/// different files; a file written with the same bytes called changed.
#[test]
fn each_change_is_told_of_the_world_that_made_it() {
    let mut store = MemStore::new();
    let plan = file(&mut store, MAIN, ROOT_INO, "plan", "step one\n");
    let notes = file(&mut store, MAIN, ROOT_INO, "notes", "begin\n");
    file(&mut store, MAIN, ROOT_INO, "still", "as it was\n");
    let old = file(&mut store, MAIN, ROOT_INO, "touched", "the same\n");
    file(&mut store, MAIN, ROOT_INO, "gone", "x");
    let cut = store.tip(MAIN).unwrap();
    let (a, b) = (store.branch(MAIN, cut, "a").unwrap(), store.branch(MAIN, cut, "b").unwrap());
    write(&mut store, a, plan, 9, "step two\n");
    write(&mut store, a, notes, 6, "left\n");
    write(&mut store, b, notes, 6, "right\n");
    write(&mut store, b, old, 0, "the same\n");
    // The first file each makes has the same number in both.
    let (left, right) = (file(&mut store, a, ROOT_INO, "left", "1"), file(&mut store, b, ROOT_INO, "right", "1"));
    assert_eq!(left, right);
    file(&mut store, a, ROOT_INO, "agreed", "yes");
    file(&mut store, b, ROOT_INO, "agreed", "yes");
    done(&mut store, b, Op::Unlink { parent: ROOT_INO, name: "gone".into() });
    let found = between(&store, a, b);
    let expected = [("agreed", Who::Alike), ("gone", Who::B), ("left", Who::A), ("notes", Who::Apart), ("plan", Who::A), ("right", Who::B)];
    assert_eq!(who(&found), expected.map(|(path, who)| (path.to_owned(), who)));
    assert_eq!(
        render(&found).join("\n"),
        "\
only A: 2
  left  new, 1 bytes
  plan  18 bytes, was 9 bytes
only B: 2
  gone  removed
  right  new, 1 bytes
both, alike: 1
  agreed  new, 3 bytes
BOTH, APART: 1
  notes  A 11 bytes, was 6 bytes; B 12 bytes, was 6 bytes; the same up to byte 6"
    );
}

/// Would catch: two worlds said to fit together where one put a file into a directory that the
/// other removed.
#[test]
fn a_file_in_a_directory_the_other_world_removed_is_apart() {
    let mut store = MemStore::new();
    let out = directory(&mut store, MAIN, "out");
    let cut = store.tip(MAIN).unwrap();
    let (a, b) = (store.branch(MAIN, cut, "a").unwrap(), store.branch(MAIN, cut, "b").unwrap());
    file(&mut store, a, out, "result", "42");
    done(&mut store, b, Op::Rmdir { parent: ROOT_INO, name: "out".into() });
    let expected = |one, two| vec![("out".to_owned(), one), ("out/result".to_owned(), two)];
    assert_eq!(who(&between(&store, a, b)), expected(Who::B, Who::Apart));
    assert_eq!(who(&between(&store, b, a)), expected(Who::A, Who::Apart));
}

/// Would catch: a log that writes to the terminal of who reads it.
#[test]
fn a_name_with_control_codes_is_shown_without_them() {
    let mut store = MemStore::new();
    let (a, b) = (store.branch(MAIN, 0, "a").unwrap(), store.branch(MAIN, 0, "b").unwrap());
    file(&mut store, a, ROOT_INO, "red\u{1b}[31m\n", "1");
    assert_eq!(render(&between(&store, a, b))[1], "  red\\u{1b}[31m\\n  new, 1 bytes");
}

// ---- Worlds made at random ----

/// Repeatable from its seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }
}

/// An operation on what is there, with few names and few bytes, so that two worlds often meet. It
/// may be refused.
fn any(store: &impl Store, branch: BranchId, dice: &mut Dice) -> Op {
    let tree: Vec<_> = tree(store, tip(store, branch)).unwrap().into_values().collect();
    let pick = |kind: FileKind, dice: &mut Dice| {
        let of: Vec<Ino> = tree.iter().filter(|attr| attr.kind == kind).map(|attr| attr.ino).chain((kind == FileKind::Dir).then_some(ROOT_INO)).collect();
        if of.is_empty() { ROOT_INO } else { of[dice.roll(of.len() as u64) as usize] }
    };
    let name = |dice: &mut Dice| ["a", "b", "c"][dice.roll(3) as usize].into();
    match dice.roll(9) {
        0 | 1 => Op::Create { parent: pick(FileKind::Dir, dice), name: name(dice), mode: 0o644 },
        2 => Op::Mkdir { parent: pick(FileKind::Dir, dice), name: name(dice), mode: 0o755 },
        3 | 4 => Op::Write { ino: pick(FileKind::File, dice), offset: dice.roll(3), data: vec![b'0' + dice.roll(2) as u8; 1 + dice.roll(3) as usize].into() },
        5 => Op::Truncate { ino: pick(FileKind::File, dice), size: dice.roll(4) },
        6 => Op::Unlink { parent: pick(FileKind::Dir, dice), name: name(dice) },
        7 => Op::Rename { parent: pick(FileKind::Dir, dice), name: name(dice), new_parent: pick(FileKind::Dir, dice), new_name: name(dice) },
        _ => Op::SetAttr { ino: pick(FileKind::File, dice), mode: Some(0o600 + dice.roll(2) as u32 * 0o44), atime_ns: None, mtime_ns: None },
    }
}

fn play(store: &mut MemStore, branch: BranchId, dice: &mut Dice, steps: u64) {
    for counter in 0..steps {
        let op = any(store, branch, dice);
        let _ = store.commit(Request { branch, id: OpId { session: 1 + branch.0 as u128, counter }, time_ns: 0, op });
    }
}

/// Every path of a world: its permissions, and its bytes if it is a file.
type Files = BTreeMap<Vec<u8>, (u32, Option<Vec<u8>>)>;

fn files(store: &impl Store, at: Version) -> Files {
    let read = |attr: &fools_store::Attr| (attr.kind == FileKind::File).then(|| store.read(at, attr.ino, 0, 100).unwrap());
    tree(store, at).unwrap().into_iter().map(|(path, attr)| (path, (attr.mode, read(&attr)))).collect()
}

/// A common past and two worlds from it, 400 times. What the tool says of each world, put over the
/// files of the common version, must give the files of that world; what it says one world did, the
/// other must not have; and what it says nothing of must be in both as it was. Would catch: a change
/// left out, one told of the wrong world, and two that are alike or apart taken for the other.
#[test]
fn what_is_told_of_two_worlds_makes_them_from_their_common_past() {
    let mut seen = BTreeMap::new();
    for seed in 1..=400 {
        let (mut store, mut dice) = (MemStore::new(), Dice(0x9e37_79b9_7f4a_7c15u64.wrapping_mul(seed)));
        play(&mut store, MAIN, &mut dice, 12);
        let base = tip(&store, MAIN);
        let (a, b) = (store.branch(MAIN, base.seq, "a").unwrap(), store.branch(MAIN, base.seq, "b").unwrap());
        play(&mut store, a, &mut dice, 8);
        play(&mut store, b, &mut dice, 8);
        play(&mut store, MAIN, &mut dice, 3);
        let (before, in_a, in_b) = (files(&store, base), files(&store, tip(&store, a)), files(&store, tip(&store, b)));
        let (mut made_a, mut made_b) = (before.clone(), before.clone());
        for Change { path, who, .. } in between(&store, a, b) {
            *seen.entry(who).or_insert(0) += 1;
            let (was, one, two) = (before.get(&path), in_a.get(&path), in_b.get(&path));
            let put = |made: &mut Files, now: Option<&(u32, Option<Vec<u8>>)>| match now {
                Some(now) => drop(made.insert(path.clone(), now.clone())),
                None => drop(made.remove(&path)),
            };
            match who {
                Who::A => assert!(one != was && two == was, "seed {seed}"),
                Who::B => assert!(two != was && one == was, "seed {seed}"),
                Who::Alike => assert!(one != was && one == two, "seed {seed}"),
                Who::Apart => assert!(one != two, "seed {seed}"),
            }
            put(&mut made_a, one);
            put(&mut made_b, two);
        }
        assert_eq!((made_a, made_b), (in_a, in_b), "seed {seed}");
    }
    // Each kind came up often enough to have been tested.
    assert!(seen.len() == 4 && seen.values().all(|&times| times >= 20), "{seen:?}");
}

// ---- A world written out ----

/// Would catch: a file or a directory left out or with other bytes, a hole that is not zeros, and a
/// set-user-id bit handed to who runs the tool.
#[test]
fn an_exported_world_has_the_files_of_that_version() {
    let scratch = Scratch::new("export");
    for seed in 1..=40 {
        let (mut store, mut dice) = (MemStore::new(), Dice(0x9e37_79b9_7f4a_7c15u64.wrapping_mul(seed)));
        play(&mut store, MAIN, &mut dice, 30);
        let at = Version { branch: MAIN, seq: store.tip(MAIN).unwrap() / 2 };
        let to = scratch.0.join(seed.to_string());
        export(&store, at, &to).unwrap();
        let (mut found, mut todo) = (Files::new(), vec![to.clone()]);
        while let Some(directory) = todo.pop() {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                let about = path.symlink_metadata().unwrap();
                let bytes = about.is_file().then(|| std::fs::read(&path).unwrap());
                let name = path.strip_prefix(&to).unwrap().as_os_str().as_bytes().to_vec();
                found.insert(name, (about.permissions().mode() & 0o7777, bytes));
                if about.is_dir() {
                    todo.push(path);
                }
            }
        }
        assert_eq!(found, files(&store, at), "seed {seed}");
        assert!(export(&store, at, &to).is_err(), "it wrote into a directory that was there");
    }
    let mut store = MemStore::new();
    let ino = done(&mut store, MAIN, Op::Create { parent: ROOT_INO, name: "holes".into(), mode: 0o4755 });
    write(&mut store, MAIN, ino, 5 << 20, "end");
    let to = scratch.0.join("holes");
    export(&store, tip(&store, MAIN), &to).unwrap();
    let bytes = std::fs::read(to.join("holes")).unwrap();
    assert!(bytes.len() == (5 << 20) + 3 && bytes.ends_with(b"end") && bytes[..5 << 20].iter().all(|&byte| byte == 0));
    assert_eq!(to.join("holes").metadata().unwrap().permissions().mode() & 0o7777, 0o755);
}

// ---- Where it goes wrong ----

/// Every place a fault can be in every stretch up to 40 versions long. Would catch: a place beside
/// the right one, one said without both it and the version before it having been tried, and more
/// tries than halving needs.
#[test]
fn the_search_finds_the_first_version_that_fails() {
    for (from, to) in (0..=40).map(|length| (7, 7 + length)) {
        for bad in from..=to + 1 {
            let mut tried = Vec::new();
            let found = search(from, to, |seq| {
                assert!((from..=to).contains(&seq));
                tried.push(seq);
                Ok(seq < bad)
            });
            let expected = match bad {
                bad if bad == from => Search::BadFrom,
                bad if bad > to => Search::GoodTo,
                bad => Search::First(bad),
            };
            assert_eq!(found.unwrap(), expected);
            if expected == Search::First(bad) {
                assert!(tried.contains(&bad) && tried.contains(&(bad - 1)));
                assert!(tried.len() as u32 <= 2 + (to - from).next_power_of_two().ilog2(), "{} tries of {from}..{to}", tried.len());
            }
        }
    }
}

/// Would catch: an operation told of a file by the name it has in another version, or of none.
#[test]
fn each_kind_of_operation_is_told_in_words() {
    let mut store = MemStore::new();
    let out = directory(&mut store, MAIN, "out");
    let ino = file(&mut store, MAIN, out, "log", "hello");
    let rename = |name: &str, new_name: &str| Op::Rename { parent: out, name: name.to_owned().into(), new_parent: ROOT_INO, new_name: new_name.to_owned().into() };
    done(&mut store, MAIN, rename("log", "kept"));
    done(&mut store, MAIN, Op::Truncate { ino, size: 2 });
    done(&mut store, MAIN, Op::Unlink { parent: ROOT_INO, name: "kept".into() });
    write(&mut store, MAIN, ino, 0, "x");
    done(&mut store, MAIN, Op::Rmdir { parent: ROOT_INO, name: "out".into() });
    let said: Vec<String> = store.tail(MAIN, 0, 99).unwrap().iter().map(|record| told(&store, Version { branch: MAIN, seq: record.seq }, record).unwrap()).collect();
    let expected = [
        "made the directory /out",
        "made the file /out/log",
        "wrote 5 bytes at byte 0 of /out/log",
        "moved /out/log to /kept",
        "set the size of /kept to 2",
        "removed the file /kept",
        &format!("wrote 1 bytes at byte 0 of inode {ino}, which has no name"),
        "removed the directory /out",
    ];
    assert_eq!(said, expected);
}

/// Would catch: a cut after the fault, one of a world this one does not come from, or the branch that
/// holds the volume's name, given as the place to start again from.
#[test]
fn the_last_cut_before_a_fault_is_one_of_this_worlds_past() {
    let mut store = MemStore::new();
    store.branch(MAIN, 0, "volume:0000000000000000000000000000002a").unwrap();
    for _ in 0..10 {
        done(&mut store, MAIN, Op::Noop);
    }
    let one = store.branch(MAIN, 3, "one").unwrap();
    let two = store.branch(MAIN, 6, "two").unwrap();
    for branch in [one, one, one, one, two, two] {
        done(&mut store, branch, Op::Noop);
    }
    let three = store.branch(one, 5, "three").unwrap();
    let branches = store.branches();
    let last = |branch, bad| last_cut(&branches, tip(&store, branch), bad);
    assert_eq!(last(one, 7), Some((three, 5)));
    assert_eq!(last(one, 6), Some((three, 5)));
    assert_eq!(last(one, 5), Some((one, 3)));
    assert_eq!(last(one, 3), None);
    assert_eq!(last(two, 8), Some((two, 6)));
    assert_eq!(last(MAIN, 10), Some((two, 6)));
}

// ---- As it is used ----

/// The binary on a log on disk: a team's run with one bad write in it, and the other world of it.
fn host(arguments: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_fools-host")).args(arguments).output().unwrap();
    (out.status.code().unwrap(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// A log in which the file `config` is broken at version 60 of branch 1 alone.
fn log(path: &Path) {
    let mut store = LogStore::open(path).unwrap();
    let config = file(&mut store, MAIN, ROOT_INO, "config", "port = 80\n");
    let work = file(&mut store, MAIN, ROOT_INO, "work", "");
    while store.tip(MAIN).unwrap() < 40 {
        write(&mut store, MAIN, work, 0, "main");
    }
    let (bad, good) = (store.branch(MAIN, 30, "mch_bad").unwrap(), store.branch(MAIN, 30, "mch_good").unwrap());
    while store.tip(bad).unwrap() < 100 {
        if store.tip(bad).unwrap() == 59 {
            write(&mut store, bad, config, 7, "no");
        }
        write(&mut store, bad, work, 0, "busy");
    }
    write(&mut store, good, work, 0, "done");
}

#[test]
fn the_commands_compare_two_worlds_and_find_the_bad_write() {
    let scratch = Scratch::new("commands");
    let path = scratch.0.join("volume.log");
    log(&path);
    let bytes = std::fs::read(&path).unwrap();
    let log = path.to_str().unwrap();

    let (code, said) = host(&["diff", log, "1", "2"]);
    assert!(code == 1 && said.contains("both come from branch 0 at version 30"), "{said}");
    assert!(said.contains("only A: 1\n  config  10 bytes, was 10 bytes") && said.contains("BOTH, APART: 1\n  work  "), "{said}");
    assert!(said.ends_with("2 paths changed, 1 of them in both and not alike\n"), "{said}");
    assert_eq!(host(&["diff", log, "0@30", "2@30"]).0, 0);

    let (code, said) = host(&["bisect", log, "10", "1", "grep", "-q", "port = 80", "config"]);
    assert!(code == 0 && said.contains("version 60 is where it goes wrong") && said.contains("wrote 2 bytes at byte 7 of /config"), "{said}");
    assert!(said.contains("the last cut before it is branch 2's, at version 30"), "{said}");
    let (code, said) = host(&["bisect", log, "10", "2", "grep", "-q", "port = 80", "config"]);
    assert!(code == 1 && said.contains("it does not fail at version 31"), "{said}");
    let (code, said) = host(&["bisect", log, "0", "1", "grep", "-q", "port = 80", "config"]);
    assert!(code == 1 && said.contains("it fails at version 0 already"), "{said}");
    // A command that cannot run says nothing of the files.
    for command in [&["no-such-command-here"][..], &["sh", "-c", "no-such-command-here"], &["sh", "-c", "kill -9 $$"]] {
        let (code, said) = host(&[&["bisect", log, "10", "1"][..], command].concat());
        assert!(code == 1 && !said.contains("fails") && said.contains("Error: "), "{said}");
    }

    for short in [&["bisect"][..], &["bisect", log, "10", "1"], &["diff", log, "1"], &["export", log]] {
        let (code, said) = host(short);
        assert!(code == 1 && said.contains("fools-host bisect LOG VERSION WORLD COMMAND..."), "{said}");
    }

    let out = scratch.0.join("out");
    assert_eq!(host(&["export", log, "1@59", out.to_str().unwrap()]).0, 0);
    assert_eq!(std::fs::read(out.join("config")).unwrap(), b"port = 80\n");
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "a tool that only reads changed the log");
    for wrong in ["7", "1@101", "x", "1@", "@3", ""] {
        assert!(host(&["export", log, wrong, scratch.0.join("no").to_str().unwrap()]).1.contains("Error: "), "{wrong:?}");
    }
}

#[test]
fn a_world_is_a_branch_or_a_version_of_one() {
    let mut store = MemStore::new();
    done(&mut store, MAIN, Op::Noop);
    assert_eq!(world(&store, "0").unwrap(), tip(&store, MAIN));
    assert_eq!(world(&store, "0@0").unwrap(), Version { branch: MAIN, seq: 0 });
}
