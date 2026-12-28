//! What the host fills in, an append's offset and a time that is "now", for an operation that was
//! under way at a capture and is sent again by every copy of that memory: siblings of one point,
//! a fork of a fork, a second start from one point, and a wake. The recount must take each for
//! one operation, as the host does.
//!
//! As in `fork.rs`, no machine is captured: a copy is `Client::carried_on`, and the thread that
//! waited for an answer is `Client::commit_as` in the copy, with the session it had sent in.

mod common;

use common::{fork, Host};
use fools_guest::client::{Changes, Client, Options, Time};
use fools_guest::events::Events;
use fools_proto::wire::Fill;
use fools_store::{Op, OpId, ROOT_INO};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

/// The memory of `client` now, kept to start machines from; it speaks to nobody.
fn point(client: &Client) -> Client {
    let nowhere = Options { host: SocketAddr::from(([127, 0, 0, 1], 1)), local: None, patience: Duration::ZERO };
    client.carried_on(nowhere, || 0, Arc::new(Events::default()))
}

const END: Fill = Fill { atime: false, mtime: false, end: true };
const NOW: Fill = Fill { atime: true, mtime: true, end: false };
const ATIME_NOW: Fill = Fill { atime: true, mtime: false, end: false };

/// Would catch: an append, or a time left to the host, that was under way at a capture and lands
/// otherwise on each branch that sends it again, taken by the recount for two operations.
#[test]
fn what_the_host_filled_in_of_an_operation_under_way_at_a_capture_is_one_operation_on_every_branch() {
    let host = Host::start("in-flight-filled");
    let parent = host.client(2);
    let file = parent.create(ROOT_INO, b"log", 0o644).unwrap().ino;
    let session = parent.session().unwrap();
    parent.append(file, b"0123456789").unwrap();
    // Captured with operation 3, an append, under way.
    let appending = point(&parent);
    let write = Op::Write { ino: file, offset: 0, data: "x".into() };
    assert_eq!(parent.append(file, b"x").unwrap().seq, 3);
    // Captured with operation 4, a touch, under way; then with 5, an access time of "now" and a named one.
    let touching = point(&parent);
    let touch = Op::SetAttr { ino: file, mode: None, atime_ns: None, mtime_ns: None };
    parent.setattr(file, Changes { atime: Some(Time::Now), mtime: Some(Time::Now), ..Changes::default() }).unwrap();
    let half = point(&parent);
    let half_op = Op::SetAttr { ino: file, mode: None, atime_ns: None, mtime_ns: Some(5) };
    parent.setattr(file, Changes { atime: Some(Time::Now), mtime: Some(Time::At(5)), ..Changes::default() }).unwrap();
    // Another machine makes the parent's file longer.
    let other = host.client(3);
    other.append(file, b"of another machine").unwrap();

    // Two forks of the first point: in one the file grows, in the other it is cut short and loses its name.
    let one = fork(&appending, host.at, 4, 1);
    one.append(file, b"of the first fork ").unwrap();
    let in_one = point(&one);
    assert!(!one.commit_as(session, 3, write.clone(), END).unwrap().duplicate);
    let two = fork(&appending, host.at, 5, 1);
    two.setattr(file, Changes { size: Some(3), ..Changes::default() }).unwrap();
    two.unlink(ROOT_INO, b"log").unwrap();
    assert!(!two.commit_as(session, 3, write.clone(), END).unwrap().duplicate);
    // A fork of the first fork, taken while its thread still waited, where the file grows again.
    let grandchild = fork(&in_one, host.at, 6, 2);
    grandchild.append(file, b"gg").unwrap();
    assert!(!grandchild.commit_as(session, 3, write.clone(), END).unwrap().duplicate);
    // The first fork started again from its point: on its branch the append is done already.
    drop(one);
    let again = fork(&appending, host.at, 4, 1);
    again.append(file, b"of the second start").unwrap();
    assert!(again.commit_as(session, 3, write.clone(), END).unwrap().duplicate);

    // The touch and the half touch, each sent again by two forks of its point, at their own times.
    for (n, from, counter, op, fill) in
        [(7, &touching, 4, &touch, NOW), (8, &touching, 4, &touch, NOW), (9, &half, 5, &half_op, ATIME_NOW), (10, &half, 5, &half_op, ATIME_NOW)]
    {
        let forked = fork(from, host.at, n, 1);
        std::thread::sleep(Duration::from_millis(2));
        assert!(!forked.commit_as(session, counter, op.clone(), fill).unwrap().duplicate, "{n}");
    }
    // The parent woken from its first point, in its own machine: done already on its branch.
    let woken = fork(&appending, host.at, 2, 1);
    assert!(woken.commit_as(session, 3, write, END).unwrap().duplicate);

    let report = host.recount();
    // The records differ, as the host filled them in on each branch.
    let all: Vec<_> = host
        .branches()
        .iter()
        .flat_map(|branch| {
            let cut = branch.parent.map_or(0, |cut| cut.seq) as usize;
            host.history_of(branch.id).split_off(cut)
        })
        .collect();
    let of =
        |counter| all.iter().filter(|record| record.id == OpId { session, counter }).map(|record| format!("{:?}", record.op)).collect::<Vec<_>>();
    let (appends, touches, halves) = (of(3), of(4), of(5));
    assert_eq!((appends.len(), touches.len(), halves.len()), (4, 3, 3), "{appends:?} {touches:?} {halves:?}");
    for (what, records) in [("appends", &appends), ("touches", &touches), ("halves", &halves)] {
        assert_eq!(records.iter().collect::<HashSet<_>>().len(), records.len(), "{what}: {records:?}");
    }
    assert!(report.sound());
}

/// Would catch: the records of one operation judged in the order they were made and not in the
/// order they are read, or an append sent again first thing on a fork, where the end is that of
/// the cut itself, taken for another operation; or a write at an offset the machine named, which is
/// its file's end on the parent's branch and not on its forks', taken for two operations. Every
/// copy of a point sends what was under way before the parent's own question is done, so the main
/// branch's record, which the recount reads first, is the last one made.
#[test]
fn what_was_under_way_and_is_done_by_its_copies_before_the_parent_is_one_operation_on_every_branch() {
    let host = Host::start("in-flight-first");
    let parent = host.client(2);
    let file = parent.create(ROOT_INO, b"log", 0o644).unwrap().ino;
    let session = parent.session().unwrap();
    parent.append(file, b"0123456789").unwrap();

    // Captured with operation 3, an append, under way.
    let appending = point(&parent);
    let append = Op::Write { ino: file, offset: 0, data: "x".into() };
    // A fork that sends it again first thing, after a hello of its own so that a fork of it is cut
    // from its branch; a fork of that one, taken while its thread still waited; and a fork where
    // the file is cut short first.
    let one = fork(&appending, host.at, 4, 1);
    one.getattr(file).unwrap();
    let in_one = point(&one);
    assert!(!one.commit_as(session, 3, append.clone(), END).unwrap().duplicate);
    let grandchild = fork(&in_one, host.at, 5, 2);
    assert!(!grandchild.commit_as(session, 3, append.clone(), END).unwrap().duplicate);
    let two = fork(&appending, host.at, 6, 1);
    two.setattr(file, Changes { size: Some(4), ..Changes::default() }).unwrap();
    assert!(!two.commit_as(session, 3, append.clone(), END).unwrap().duplicate);
    // Only now the parent's own.
    assert!(!parent.append(file, b"x").unwrap().duplicate);
    // The first fork started again from its point: on its branch the append is done already.
    drop(one);
    let again = fork(&appending, host.at, 4, 1);
    assert!(again.commit_as(session, 3, append.clone(), END).unwrap().duplicate);

    // Captured with operation 4 under way: a write at 11, where the parent's file ends. One fork
    // makes the file longer first, another cuts it to two bytes; then the parent's is done.
    let naming = point(&parent);
    let named = Op::Write { ino: file, offset: 11, data: "y".into() };
    let longer = fork(&naming, host.at, 7, 1);
    longer.append(file, b"longer").unwrap();
    assert!(!longer.commit_as(session, 4, named.clone(), Fill::default()).unwrap().duplicate);
    let shorter = fork(&naming, host.at, 8, 1);
    shorter.setattr(file, Changes { size: Some(2), ..Changes::default() }).unwrap();
    assert!(!shorter.commit_as(session, 4, named.clone(), Fill::default()).unwrap().duplicate);
    assert!(!parent.write(file, 11, b"y").unwrap().duplicate);

    // Operations 5, 6 and 7 under way: both times "now", a cut to one byte, and a file made. Two
    // forks of each point do it at their own times before the parent does.
    let both = Op::SetAttr { ino: file, mode: None, atime_ns: None, mtime_ns: None };
    let cut = Op::Truncate { ino: file, size: 1 };
    let made = Op::Create { parent: ROOT_INO, name: "made".into(), mode: 0o644 };
    for (n, counter, op, fill) in [(9, 5, &both, NOW), (11, 6, &cut, Fill::default()), (13, 7, &made, Fill::default())] {
        let from = point(&parent);
        for n in [n, n + 1] {
            std::thread::sleep(Duration::from_millis(2));
            assert!(!fork(&from, host.at, n, 1).commit_as(session, counter, op.clone(), fill).unwrap().duplicate, "{n}");
        }
        std::thread::sleep(Duration::from_millis(2));
        let done = match counter {
            5 => parent.setattr(file, Changes { atime: Some(Time::Now), mtime: Some(Time::Now), ..Changes::default() }),
            6 => parent.setattr(file, Changes { size: Some(1), ..Changes::default() }),
            _ => parent.create(ROOT_INO, b"made", 0o644),
        };
        assert!(done.is_ok(), "{counter}: {done:?}");
    }
    // The parent woken from its first point, in its own machine: done already on its branch.
    let woken = fork(&appending, host.at, 2, 1);
    assert!(woken.commit_as(session, 3, append, END).unwrap().duplicate);

    let report = host.recount();
    let all: Vec<_> = host
        .branches()
        .iter()
        .flat_map(|branch| {
            let cut = branch.parent.map_or(0, |cut| cut.seq) as usize;
            host.history_of(branch.id).split_off(cut).into_iter().map(|record| (branch.id, record))
        })
        .collect();
    let of = |counter| all.iter().filter(|(_, record)| record.id == OpId { session, counter }).collect::<Vec<_>>();
    let counts: Vec<usize> = (3..=7).map(|counter| of(counter).len()).collect();
    assert_eq!(counts, [4, 3, 3, 3, 3], "{all:#?}");
    // The main branch's record is read first and was made last.
    for counter in 3..=7 {
        let records = of(counter);
        assert_eq!(records[0].0, fools_store::BranchId::MAIN, "{counter}: {records:?}");
        assert!(records[1..].iter().all(|(_, record)| record.time_ns < records[0].1.time_ns), "{counter}: {records:?}");
    }
    let offsets: Vec<u64> = of(3).iter().map(|(_, record)| if let Op::Write { offset, .. } = record.op { offset } else { u64::MAX }).collect();
    assert_eq!(offsets, [10, 10, 10, 4], "{:?}", of(3));
    // The grandchild's branch is cut from the first fork's, at that fork's own cut.
    let grandchild = &host.branches()[2];
    assert_eq!(grandchild.parent.map(|cut| cut.branch), Some(of(3)[1].0), "{:?}", host.branches());
    assert!(report.sound());
}
