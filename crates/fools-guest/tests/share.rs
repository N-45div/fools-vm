//! Several machines on one volume, over real connections: what one does the
//! others see at once, and every operation happens once, whatever becomes of
//! connections, of the host, or of messages that arrive late.

mod common;
#[path = "common/proxy.rs"]
mod proxy;

use common::{address, client, Host};
use fools_guest::client::{Changes, Client, Done, Fault, Time};
use fools_guest::link::Link;
use fools_proto::wire::{Answer, Fill, Question, Refusal, Reply, Who};
use fools_store::{BranchId, Bytes, MemStore, Op, OpId, OpResult, Request, Store, ROOT_INO};
use proxy::Fate;
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LONG: Duration = Duration::from_secs(10);

/// The errno a call failed with.
fn errno<T: std::fmt::Debug>(result: Result<T, Fault>) -> i32 {
    match result.unwrap_err() {
        Fault::Volume { errno, .. } => errno,
        other => panic!("not the volume's word: {other:?}"),
    }
}

fn names(client: &Client, dir: u64) -> Vec<String> {
    client.readdir(dir).unwrap().iter().map(|entry| String::from_utf8_lossy(&entry.name).into_owned()).collect()
}

/// A connection the test itself speaks on, question by question.
struct Raw(Link);

impl Raw {
    fn open(host: &Host, n: u8) -> Self {
        Self(Link::open(host.at, Some(address(n)), LONG).unwrap())
    }

    fn ask(&mut self, mark: u64, question: Question) -> io::Result<Answer> {
        self.0.ask(mark, question, LONG, || true)
    }

    fn hello(&mut self, mark: u64, session: u128) -> Result<Reply, Refusal> {
        self.ask(mark, Question::Hello { session, seen: 0 }).unwrap().body
    }

    fn commit(&mut self, mark: u64, counter: u64, op: Op) -> Result<Reply, Refusal> {
        self.ask(mark, Question::Commit { counter, op, fill: Fill::default() }).unwrap().body
    }

    /// Whether the host has closed it.
    fn closed(&mut self) -> bool {
        self.ask(0, Question::Getattr { ino: ROOT_INO }).is_err()
    }
}

fn create(name: &str) -> Op {
    Op::Create { parent: ROOT_INO, name: name.to_owned().into(), mode: 0o644 }
}

fn unlink(name: &str) -> Op {
    Op::Unlink { parent: ROOT_INO, name: name.to_owned().into() }
}

#[test]
fn what_one_machine_does_the_other_sees_at_once() {
    let host = Host::start("share");
    let (a, b) = (host.client(2), host.client(3));

    let file = a.create(ROOT_INO, b"notes", 0o640).unwrap();
    assert_eq!(b.lookup(ROOT_INO, b"notes").unwrap(), file);
    a.write(file.ino, 0, b"hello from a").unwrap();
    assert_eq!(b.read(file.ino, 0, 100).unwrap(), b"hello from a"[..]);
    b.write(file.ino, 11, b"b, too").unwrap();
    assert_eq!(a.read(file.ino, 0, 100).unwrap(), b"hello from b, too"[..]);
    assert_eq!(a.getattr(file.ino).unwrap().size, 17);

    let dir = b.mkdir(ROOT_INO, b"dir", 0o755).unwrap();
    a.rename(ROOT_INO, b"notes", dir.ino, b"moved").unwrap();
    assert_eq!((names(&b, ROOT_INO), names(&b, dir.ino)), (vec!["dir".into()], vec!["moved".into()]));
    assert_eq!(errno(b.lookup(ROOT_INO, b"notes")), libc::ENOENT);
    assert_eq!(errno(b.rmdir(ROOT_INO, b"dir")), libc::ENOTEMPTY);

    let changes = Changes { size: Some(5), mode: Some(0o600), atime: Some(Time::At(-7)), mtime: Some(Time::Now) };
    let before = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos() as i64;
    let changed = b.setattr(file.ino, changes).unwrap();
    assert_eq!(a.getattr(file.ino).unwrap(), changed);
    assert_eq!((changed.size, changed.mode, changed.atime_ns), (5, 0o600, -7));
    assert!(changed.mtime_ns >= before, "the host's present");

    a.unlink(dir.ino, b"moved").unwrap();
    assert_eq!(errno(b.lookup(dir.ino, b"moved")), libc::ENOENT);
    // Its number still serves whoever has it open.
    assert_eq!(b.read(file.ino, 0, 100).unwrap(), b"hello"[..]);
    b.rmdir(ROOT_INO, b"dir").unwrap();
    assert_eq!(names(&a, ROOT_INO), Vec::<String>::new());
    assert_eq!(errno(a.create(ROOT_INO, &[b'n'; 256], 0o644)), libc::ENAMETOOLONG);
}

#[test]
fn seen_is_as_new_as_anything_the_mount_was_told() {
    let host = Host::start("seen");
    let (a, b) = (host.client(2), host.client(3));
    assert_eq!(b.seen(), 0);
    let made = a.create(ROOT_INO, b"x", 0o644).unwrap();
    assert_eq!(a.seen(), 1);
    b.getattr(ROOT_INO).unwrap();
    assert_eq!(b.seen(), 1);
    let wrote = a.write(made.ino, 0, b"1").unwrap();
    b.read(made.ino, 0, 1).unwrap();
    assert_eq!((wrote.seq, b.seen()), (2, 2));
    // That something is not there is news, too, whether looked up or refused.
    a.unlink(ROOT_INO, b"x").unwrap();
    assert_eq!(errno(b.lookup(ROOT_INO, b"x")), libc::ENOENT);
    assert_eq!(b.seen(), 3);
    a.create(ROOT_INO, b"y", 0o644).unwrap();
    assert_eq!(errno(b.create(ROOT_INO, b"y", 0o644)), libc::EEXIST);
    assert_eq!(b.seen(), 4);
}

#[test]
fn an_operation_whose_answer_was_lost_happens_once() {
    let host = Host::start("lost-answer");
    let armed = Arc::new(AtomicBool::new(false));
    let arm = Arc::clone(&armed);
    let through = proxy::start(host.at, move |ask| match ask.body {
        Question::Commit { .. } if arm.swap(false, Ordering::SeqCst) => Fate::LoseAnswer,
        _ => Fate::Pass,
    });
    let a = client(through, 2, LONG, Arc::default());
    let file = a.create(ROOT_INO, b"x", 0o644).unwrap();

    armed.store(true, Ordering::SeqCst);
    let Done { seq, result, duplicate, .. } = a.write(file.ino, 0, b"once").unwrap();
    assert!(!armed.load(Ordering::SeqCst), "the fault was never injected");
    assert_eq!((seq, result, duplicate), (2, OpResult::Written(4), true));

    // An unlink is where doing it twice would show: the second time the name is gone.
    armed.store(true, Ordering::SeqCst);
    let gone = a.unlink(ROOT_INO, b"x").unwrap();
    assert_eq!((gone.seq, gone.duplicate), (3, true));
    assert_eq!(host.history().len(), 3);
}

/// The store keeps no trace of what it refused. So a copy of a refused
/// operation, held up on an old connection, would be executed when it arrives.
#[test]
fn a_late_copy_of_a_refused_operation_is_fenced() {
    let host = Host::start("fence");
    let (mut first, mut second) = (Raw::open(&host, 2), Raw::open(&host, 2));
    first.hello(0, 7).unwrap();
    // The first copy of "unlink x" is sent on the first connection and held up on the way.
    // The daemon gives the connection up and sends the operation again on another.
    second.hello(0, 7).unwrap();
    assert!(matches!(second.commit(0, 1, unlink("x")), Err(Refusal::Volume { errno: libc::ENOENT, .. })));
    // Its program was told that there is no x; now there is one.
    second.commit(0, 2, create("x")).unwrap();
    // The late copy arrives.
    assert_eq!(first.commit(0, 1, unlink("x")), Err(Refusal::Fenced));
    assert!(first.closed());
    assert!(host.client(3).lookup(ROOT_INO, b"x").is_ok(), "x was removed by an operation that had failed");
    assert!(!second.closed());
}

#[test]
fn a_hello_overtaken_by_a_newer_connections_does_not_take_the_session_back() {
    let host = Host::start("overtaken");
    let (mut first, mut second) = (Raw::open(&host, 2), Raw::open(&host, 2));
    host.machines.slow_once(Duration::from_millis(500));
    let late = std::thread::spawn(move || first.hello(0, 7));
    std::thread::sleep(Duration::from_millis(200));
    second.hello(0, 7).unwrap();
    assert_eq!(late.join().unwrap(), Err(Refusal::Fenced));
    second.commit(0, 1, create("x")).unwrap();
}

#[test]
fn a_connection_that_speaks_from_other_memory_is_refused() {
    let host = Host::start("mark");
    // A fork given its parent's address goes on on its parent's connection.
    let mut connection = Raw::open(&host, 2);
    connection.hello(0, 7).unwrap();
    connection.commit(0, 1, create("x")).unwrap();
    assert_eq!(connection.commit(1, 2, unlink("x")), Err(Refusal::MarkChanged));
    assert!(connection.closed());
    let mut reading = Raw::open(&host, 2);
    reading.hello(0, 7).unwrap();
    assert_eq!(reading.ask(1, Question::Getattr { ino: ROOT_INO }).unwrap().body, Err(Refusal::MarkChanged));
    assert_eq!(host.history().len(), 1);
}

#[test]
fn a_session_is_refused_to_another_machine_and_the_first_keeps_it() {
    let host = Host::start("other");
    host.machines.place(address(3), "mch_fork", Some("pnt_1"));
    let (mut parent, mut fork) = (Raw::open(&host, 2), Raw::open(&host, 3));
    parent.hello(0, 7).unwrap();
    let who = Who { id: "mch_fork".into(), name: "name-of-mch_fork".into(), from: Some("pnt_1".into()) };
    assert_eq!(fork.hello(1, 7), Err(Refusal::OtherMachine(who)));
    assert!(fork.closed());
    parent.commit(0, 1, create("x")).unwrap();
}

#[test]
fn only_a_machine_that_says_hello_is_served() {
    let host = Host::start("order");
    assert!(matches!(Raw::open(&host, 2).commit(0, 1, create("x")), Err(Refusal::Protocol(_))));
    assert!(matches!(Raw::open(&host, 99).hello(0, 7), Err(Refusal::Unplaced(_))));
    let mut twice = Raw::open(&host, 2);
    twice.hello(0, 7).unwrap();
    assert!(matches!(twice.hello(0, 7), Err(Refusal::Protocol(_))));
    assert_eq!(host.history().len(), 0);
}

/// A daemon whose memory turns out to be a copy: it must introduce itself anew before anything else.
#[test]
fn a_daemon_that_came_back_says_hello_again_and_a_fork_is_told_who_it_is() {
    let host = Host::start("came-back");
    let mark = Arc::new(AtomicU64::new(0));
    let questions = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&questions);
    let through = proxy::start(host.at, move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        Fate::Pass
    });
    let daemon = client(through, 2, LONG, Arc::clone(&mark));
    daemon.create(ROOT_INO, b"x", 0o644).unwrap();
    daemon.lookup(ROOT_INO, b"x").unwrap();
    assert_eq!(questions.load(Ordering::SeqCst), 3, "a hello and two questions");

    // A wake: the same machine carries on, on a new connection. Nothing more is said on the old one.
    mark.store(1, Ordering::SeqCst);
    daemon.lookup(ROOT_INO, b"x").unwrap();
    assert_eq!(questions.load(Ordering::SeqCst), 5, "a hello and a question");

    // A fork: the same memory, but the host is told of another machine.
    mark.store(2, Ordering::SeqCst);
    host.machines.place(address(2), "mch_fork", Some("pnt_1"));
    let begun = Instant::now();
    let Err(Fault::Refused(Refusal::OtherMachine(who))) = daemon.unlink(ROOT_INO, b"x") else { panic!("a fork wrote as its parent") };
    assert_eq!((who.id.as_str(), who.from.as_deref()), ("mch_fork", Some("pnt_1")));
    assert!(begun.elapsed() < LONG / 2, "asking longer would not help");
    assert_eq!(host.history().len(), 1);
}

#[test]
fn a_call_waits_for_a_host_that_is_not_there_yet_but_not_for_ever() {
    let mut host = Host::start("wait");
    host.stop();
    let hasty = client(host.at, 2, Duration::from_millis(300), Arc::default());
    let begun = Instant::now();
    let fault = hasty.getattr(ROOT_INO).unwrap_err();
    assert!(matches!(fault, Fault::GaveUp(_)) && fault.errno() == libc::EIO, "{fault:?}");
    assert!((Duration::from_millis(300)..Duration::from_secs(3)).contains(&begun.elapsed()));

    let patient = host.client(3);
    let waiting = std::thread::spawn(move || patient.create(ROOT_INO, b"x", 0o644));
    std::thread::sleep(Duration::from_millis(500));
    host.resume();
    waiting.join().unwrap().unwrap();
    assert_eq!(host.history().len(), 1);
}

#[test]
fn an_operation_in_flight_when_the_host_ends_happens_once() {
    let mut host = Host::start("in-flight");
    let a = Arc::new(host.client(2));
    let file = a.create(ROOT_INO, b"x", 0o644).unwrap();

    // The operation waits in the committer's queue, which cannot commit while the store is looked at.
    let volume = host.volume().clone();
    let looking = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let held = looking.block_on(volume.store());
    let (writer, ino) = (Arc::clone(&a), file.ino);
    let writing = std::thread::spawn(move || writer.write(ino, 0, b"across"));
    std::thread::sleep(Duration::from_millis(300));
    host.stop();
    // Nobody is left to be answered, and the operation is done all the same.
    drop(held);
    drop(volume);
    host.resume();
    let done = writing.join().unwrap().unwrap();
    assert_eq!((done.seq, done.duplicate), (2, true));
    assert_eq!(host.history().len(), 2);
    assert_eq!(a.read(file.ino, 0, 100).unwrap(), b"across"[..]);
}

/// What a client was told of its operations; its `n`th has counter `n`.
type Told = Vec<(Op, Result<(u64, OpResult), Fault>)>;

/// Checks the host's log against everything the clients were told.
fn check_history(host: &Host, told: &HashMap<u128, Told>) {
    let history = host.history();
    let mut replay = MemStore::new();
    for (seq, record) in (1..).zip(&history) {
        assert_eq!(record.seq, seq);
        let (op, said) = &told[&record.id.session][record.id.counter as usize - 1];
        assert_eq!(&record.op, op);
        assert_eq!(said, &Ok((record.seq, record.result)), "{:?}", record.id);
        let request = Request { branch: BranchId::MAIN, id: record.id, time_ns: record.time_ns, op: record.op.clone() };
        let again = replay.commit(request).unwrap();
        assert_eq!((again.seq, again.result, again.duplicate), (record.seq, record.result, false));
    }
    // And nothing a client was told is missing, nor anything it was refused there.
    let logged: std::collections::HashSet<OpId> = history.iter().map(|record| record.id).collect();
    for (session, told) in told {
        for (counter, (op, said)) in (1..).zip(told) {
            assert!(!matches!(said, Err(Fault::GaveUp(_) | Fault::Refused(_))), "{op:?}: {said:?}");
            assert_eq!(logged.contains(&OpId { session: *session, counter }), said.is_ok(), "{op:?}: {said:?}");
        }
    }
}

/// A small generator of repeatable random numbers (xorshift).
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }
}

/// Random operations on few names in two directories, so that machines get in each other's way.
fn play(client: &Client, dice: &mut Dice, rounds: usize) -> Told {
    let mut told = Told::new();
    for _ in 0..rounds {
        let mut place = || {
            let parent = match dice.roll(2) {
                0 => ROOT_INO,
                _ => client.lookup(ROOT_INO, b"d").map_or(ROOT_INO, |dir| dir.ino),
            };
            (parent, Bytes::from(["a", "b", "c", "d"][dice.roll(4) as usize]))
        };
        let ((parent, name), (new_parent, new_name)) = (place(), place());
        let ino = client.lookup(parent, &name).map_or(ROOT_INO, |attr| attr.ino);
        let op = match dice.roll(8) {
            0 | 1 => Op::Create { parent, name, mode: 0o644 },
            2 => Op::Mkdir { parent, name, mode: 0o755 },
            3 => Op::Write { ino, offset: dice.roll(9000), data: vec![dice.roll(256) as u8; dice.roll(6000) as usize].into() },
            4 => Op::Truncate { ino, size: dice.roll(9000) },
            5 => Op::Unlink { parent, name },
            6 => Op::Rmdir { parent, name },
            _ => Op::Rename { parent, name, new_parent, new_name },
        };
        told.push((op.clone(), client.commit(op).map(|done| (done.seq, done.result))));
    }
    told
}

#[test]
fn the_log_tells_what_clients_were_told_also_over_bad_connections() {
    let host = Host::start("history");
    let lost = Arc::new(AtomicU64::new(0));
    let players: Vec<_> = (2..5u8)
        .map(|n| {
            // One question in eight is lost on the way there, one on the way back. The third client has it good.
            let (count, asked) = (Arc::clone(&lost), AtomicU64::new(n.into()));
            let through = proxy::start(host.at, move |_| {
                let mut dice = Dice(asked.fetch_add(1, Ordering::SeqCst).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
                dice.roll(2);
                let fate = [Fate::LoseQuestion, Fate::LoseAnswer].get(dice.roll(8) as usize).copied().unwrap_or(Fate::Pass);
                count.fetch_add(u64::from(fate != Fate::Pass), Ordering::SeqCst);
                fate
            });
            let client = client(if n == 4 { host.at } else { through }, n, LONG, Arc::default());
            std::thread::spawn(move || (client.session(), play(&client, &mut Dice(0xF001 + u64::from(n)), 300)))
        })
        .collect();
    let told: HashMap<u128, Told> = players.into_iter().map(|player| player.join().unwrap()).collect();
    check_history(&host, &told);
    let refused = told.values().flatten().filter(|(_, said)| said.is_err()).count();
    let (done, lost) = (host.history().len(), lost.load(Ordering::SeqCst));
    assert!(done > 200 && refused > 100 && lost > 100, "too tame a run: {done} done, {refused} refused, {lost} messages lost");
}

#[test]
fn clients_carry_on_over_restarts_of_the_host() {
    let mut host = Host::start("restarts");
    let ended = Arc::new(AtomicBool::new(false));
    let players: Vec<_> = (2..5u8)
        .map(|n| {
            let (client, ended) = (host.client(n), Arc::clone(&ended));
            std::thread::spawn(move || {
                let mut dice = Dice(0xBEE + u64::from(n));
                let mut told = Told::new();
                while !ended.load(Ordering::SeqCst) {
                    told.extend(play(&client, &mut dice, 5));
                }
                (client.session(), told)
            })
        })
        .collect();
    let mut before = 0;
    for _ in 0..4 {
        std::thread::sleep(Duration::from_millis(250));
        let committed = host.history().len();
        assert!(committed > before, "nobody carried on");
        before = committed;
        host.stop();
        std::thread::sleep(Duration::from_millis(50));
        host.resume();
    }
    std::thread::sleep(Duration::from_millis(250));
    ended.store(true, Ordering::SeqCst);
    let told = players.into_iter().map(|player| player.join().unwrap()).collect();
    assert!(host.history().len() > before);
    check_history(&host, &told);
}

#[test]
fn many_writers_share_syncs_and_get_every_version_once() {
    const WRITERS: u8 = 16;
    const EACH: u64 = 50;
    let host = Host::start("group");
    let writers: Vec<_> = (0..WRITERS)
        .map(|n| {
            let client = host.client(2 + n);
            std::thread::spawn(move || {
                let file = client.create(ROOT_INO, format!("of-{n}").as_bytes(), 0o644).unwrap();
                let mut versions = vec![client.seen()];
                versions.extend((1..EACH).map(|n| client.write(file.ino, n * 100, &[n as u8; 100]).unwrap().seq));
                versions
            })
        })
        .collect();
    let mut versions: Vec<u64> = Vec::new();
    for writer in writers {
        let own = writer.join().unwrap();
        assert!(own.is_sorted_by(|a, b| a < b), "a client's operations are done in its order");
        versions.extend(own);
    }
    versions.sort_unstable();
    let operations = u64::from(WRITERS) * EACH;
    assert!(versions.iter().copied().eq(1..=operations));
    let batches = host.volume().batches();
    eprintln!("{operations} operations in {batches} batches");
    assert!(batches < operations / 2, "{batches} batches for {operations} operations");
}
