//! Several machines on one volume, over real connections: what one does the
//! others see at once, and every operation happens once, whatever becomes of
//! connections, of the host, or of messages that arrive late.

mod common;
#[path = "common/play.rs"]
mod play;
#[path = "common/proxy.rs"]
mod proxy;

use common::{client, Host};
use fools_guest::client::{Changes, Client, Done, Fault, Time};
use fools_proto::wire::{Answer, Fill, Question, Refusal, Reply};
use fools_store::{BranchId, MemStore, Op, OpId, OpResult, Request, Store, ROOT_INO};
use play::{any_op, create, errno, names, unlink, Dice, Raw, LONG};
use proxy::Fate;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
fn only_a_machine_that_says_hello_is_served() {
    let host = Host::start("order");
    assert!(matches!(Raw::open(&host, 2).commit(0, 1, create("x")), Err(Refusal::Protocol(_))));
    assert!(matches!(Raw::open(&host, 251).hello(0, 7), Err(Refusal::Unplaced(_))));
    let mut twice = Raw::open(&host, 2);
    twice.hello(0, 7).unwrap();
    assert!(matches!(twice.hello(0, 7), Err(Refusal::Protocol(_))));
    assert_eq!(host.history().len(), 0);
}

/// A daemon whose memory turns out to be a copy: it must introduce itself anew before anything else.
#[test]
fn a_daemon_that_came_back_says_hello_again() {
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
    assert_eq!(questions.load(Ordering::SeqCst), 4, "a knock, a hello and two questions");
    let session = daemon.session().unwrap();

    // A wake: the same machine carries on, on a new connection. Nothing more is said on the old one, also not by
    // a thread that sends again, in the session it has on its stack, what it sent there before.
    mark.store(1, Ordering::SeqCst);
    daemon.commit_as(session, 2, create("y"), Fill::default()).unwrap();
    assert_eq!(questions.load(Ordering::SeqCst), 7, "a knock, a hello and the operation");
    // And what the woken memory begins itself, it begins in a session of its own.
    daemon.lookup(ROOT_INO, b"x").unwrap();
    assert_eq!(questions.load(Ordering::SeqCst), 10, "a knock, a hello and a question");
    assert_ne!(daemon.session(), Some(session));
}

/// What the daemon asks in a hook must end in the hook's time, also when the host takes the
/// connection and then says nothing, to the knock or to the hello, or does not take it: init
/// waits five seconds for all of a hook.
#[test]
fn a_hello_in_a_hook_does_not_wait_longer_than_it_was_given() {
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    // One that answers each knock and then says nothing.
    let deaf = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let deaf_at = deaf.local_addr().unwrap();
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        for stream in deaf.incoming() {
            let mut stream = stream.unwrap();
            // A knock is short and comes in one piece.
            let _ = stream.read(&mut [0; 256]);
            stream.write_all(&Answer { n: 1, seq: 0, body: Ok(Reply::Word(1)) }.encode().unwrap()).unwrap();
            kept.push(stream);
        }
    });
    for (what, at) in [("its knock", silent.local_addr().unwrap()), ("its hello", deaf_at)] {
        let daemon = client(at, 2, LONG, Arc::default());
        let begun = Instant::now();
        let (greeted, tries) = daemon.greet(Duration::from_millis(300));
        assert!(matches!(greeted, Err(Fault::GaveUp(_))), "no answer to {what}: {greeted:?}");
        let took = begun.elapsed();
        assert!((Duration::from_millis(300)..Duration::from_millis(900)).contains(&took), "no answer to {what}: {took:?} after {tries} tries");
    }

    // A host whose queue of connections is full: the kernel lets a new one wait, longer than a try may.
    let full = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    full.bind(&std::net::SocketAddr::from(([127, 0, 0, 251], 0)).into()).unwrap();
    full.listen(0).unwrap();
    let at = full.local_addr().unwrap().as_socket().unwrap();
    let _queued = std::net::TcpStream::connect(at).unwrap();
    let daemon = client(at, 2, LONG, Arc::default());
    let begun = Instant::now();
    let (greeted, tries) = daemon.greet(Duration::from_millis(60));
    let took = begun.elapsed();
    assert!(matches!(greeted, Err(Fault::GaveUp(_))), "{greeted:?}");
    assert!(took < Duration::from_millis(200), "{took:?} after {tries} tries");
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

/// Stops at an operation the client gave up on or was refused: that fails the test, and each more would wait as long again.
fn play(client: &Client, dice: &mut Dice, rounds: usize) -> Told {
    let mut told = Told::new();
    for _ in 0..rounds {
        let op = any_op(client, dice);
        let said = client.commit(op.clone()).map(|done| (done.seq, done.result));
        let failed = matches!(said, Err(Fault::GaveUp(_) | Fault::Refused(_)));
        told.push((op, said));
        if failed {
            break;
        }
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
            std::thread::spawn(move || {
                let told = play(&client, &mut Dice(0xF001 + u64::from(n)), 300);
                (client.session().unwrap(), told)
            })
        })
        .collect();
    let told: HashMap<u128, Told> = players.into_iter().map(|player| player.join().unwrap()).collect();
    check_history(&host, &told);
    let refused = told.values().flatten().filter(|(_, said)| said.is_err()).count();
    let (done, lost) = (host.history().len(), lost.load(Ordering::SeqCst));
    // How many are done turns on how the three clients fall in with each other: 209 to 285 in
    // 28 runs on four processors, some of them busy, and once no more than 200.
    assert!(done > 100 && refused > 100 && lost > 100, "too tame a run: {done} done, {refused} refused, {lost} messages lost");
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
                (client.session().unwrap(), told)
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
    // Each operation synced alone would make as many batches as operations. How many it is turns
    // on the disk and on how busy the machine is: 97 to 374 in 60 runs on four processors, the
    // fewer the busier.
    assert!(batches < operations * 3 / 4, "{batches} batches for {operations} operations");
}

/// The next whole answer on a connection that is not a `Link`.
fn answer_on(stream: &mut std::net::TcpStream) -> Answer {
    let mut prefix = [0; 4];
    stream.read_exact(&mut prefix).unwrap();
    let mut payload = vec![0; u32::from_le_bytes(prefix) as usize];
    stream.read_exact(&mut payload).unwrap();
    Answer::decode(fools_store::Bytes::from(payload)).unwrap()
}

/// A daemon of protocol 3 says hello first: the magic and its version, as a knock begins, then its
/// session, `seen` and `was`. It must be told its version at once, without a number, which it takes
/// for the answer; and the connection is closed.
#[test]
fn a_daemon_of_protocol_3_is_told_at_once_that_the_host_speaks_another() {
    let host = Host::start("older-daemon");
    let mut hello = Vec::new();
    hello.extend_from_slice(&1u64.to_le_bytes());
    hello.extend_from_slice(&0u64.to_le_bytes());
    hello.push(0);
    hello.extend_from_slice(b"FOOLSVOL");
    hello.extend_from_slice(&3u16.to_le_bytes());
    // No session, seen 0, no was.
    hello.extend_from_slice(&[0; 10]);
    let mut stream = std::net::TcpStream::connect(host.at).unwrap();
    stream.write_all(&[&(hello.len() as u32).to_le_bytes()[..], &hello].concat()).unwrap();
    let said = answer_on(&mut stream);
    assert!(matches!(&said, Answer { n: 0, body: Err(Refusal::Protocol(why)), .. } if why.contains("version 3")), "{said:?}");
    assert_eq!(stream.read(&mut [0]).unwrap_or(0), 0, "closed");
}

/// A host of protocol 3 reads a knock as a hello of another version and refuses it without a number,
/// as every host has since the first. The daemon takes that for the answer: its programs get `EIO` at
/// once, not when its patience is over, and the status says why.
#[test]
fn a_daemon_refused_at_its_knock_by_a_host_of_another_version_gives_up_at_once() {
    let older = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = older.local_addr().unwrap();
    let knocks = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&knocks);
    std::thread::spawn(move || {
        for stream in older.incoming() {
            let mut stream = stream.unwrap();
            let mut prefix = [0; 4];
            if stream.read_exact(&mut prefix).is_err() {
                continue;
            }
            let mut payload = vec![0; u32::from_le_bytes(prefix) as usize];
            if stream.read_exact(&mut payload).is_err() {
                continue;
            }
            counted.fetch_add(1, Ordering::SeqCst);
            let why = Refusal::Protocol("the caller speaks version 4, this is version 3".into());
            let _ = stream.write_all(&Answer { n: 0, seq: 0, body: Err(why) }.encode().unwrap());
        }
    });
    let daemon = client(at, 2, LONG, Arc::default());
    let begun = Instant::now();
    let fault = daemon.getattr(ROOT_INO).unwrap_err();
    let took = begun.elapsed();
    assert!(matches!(&fault, Fault::Refused(Refusal::Protocol(why)) if why.contains("version")) && fault.errno() == libc::EIO, "{fault:?}");
    assert!(took < LONG / 4, "{took:?}");
    assert_eq!(knocks.load(Ordering::SeqCst), 1, "it knocked once");
    assert!(matches!(daemon.greeted(), Some(Err(Refusal::Protocol(_)))), "the status shows {:?}", daemon.greeted());
    let (greeted, tries) = daemon.greet(Duration::from_secs(2));
    assert!(matches!(greeted, Err(Fault::Refused(Refusal::Protocol(_)))) && tries == 1, "{greeted:?} after {tries} tries");
}

/// The worker may be slow. The host waits for it less than a daemon waits for one answer (5 s), and
/// refuses the knock so that the daemon asks again; the next knock is let in.
#[test]
fn a_knock_the_worker_is_slow_to_place_is_refused_in_time_and_asked_again() {
    let host = Host::start("slow-worker");
    host.machines.slow_once(Duration::from_secs(3));
    let begun = Instant::now();
    let said = Raw::open(&host, 2).knock(0);
    let took = begun.elapsed();
    assert!(matches!(said, Err(Refusal::Unplaced(_))), "{said:?} after {took:?}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    host.machines.slow_once(Duration::from_secs(3));
    host.client(2).create(ROOT_INO, b"x", 0o644).unwrap();
}

/// A word is 128 random bits, so that nobody who did not hear it can give it back: no bit is the
/// same in every word.
#[test]
fn every_bit_of_a_word_is_drawn() {
    let host = Host::start("words");
    let (mut any, mut every) = (0u128, u128::MAX);
    for _ in 0..64 {
        let word = Raw::open(&host, 2).knock(0).unwrap();
        (any, every) = (any | word, every & word);
    }
    assert_eq!((any, every), (u128::MAX, 0), "{any:032x} {every:032x}");
}

/// Would catch: a word of 64 random bits said twice, as they are or with some of them turned. Every
/// bit of such a word changes, and the test above sees nothing. It does not catch a half made from
/// the other in some other way: no test can try them all.
#[test]
fn the_two_halves_of_a_word_are_drawn_apart() {
    let host = Host::start("halves");
    let (mut any, mut every) = (0u64, u64::MAX);
    for _ in 0..64 {
        let word = Raw::open(&host, 2).knock(0).unwrap();
        let apart = (word >> 64) as u64 ^ word as u64;
        (any, every) = (any | apart, every & apart);
    }
    assert_eq!((any, every), (u64::MAX, 0), "{any:016x} {every:016x}");
}

/// A hello that cannot be read is refused as a knock that cannot be read is: without a number, which
/// the daemon takes for the answer, and the connection is closed.
#[test]
fn a_hello_that_cannot_be_read_is_refused_without_a_number() {
    let host = Host::start("unreadable-hello");
    let knock = fools_proto::wire::Ask { n: 1, mark: 0, body: Question::Knock };
    let mut stream = play::left_behind(&host, 2, &[knock]);
    let Answer { n: 1, body: Ok(Reply::Word(word)), .. } = answer_on(&mut stream) else { panic!("the knock was not answered") };
    let hello = fools_proto::wire::Ask { n: 2, mark: 0, body: Question::Hello { word, session: None, seen: 0, was: None, held: None } };
    // One byte more than a hello has.
    let mut frame = hello.encode().unwrap();
    frame.push(0);
    let length = (frame.len() - 4) as u32;
    frame[..4].copy_from_slice(&length.to_le_bytes());
    stream.write_all(&frame).unwrap();
    let said = answer_on(&mut stream);
    assert!(matches!(said, Answer { n: 0, body: Err(Refusal::Protocol(_)), .. }), "{said:?}");
    assert_eq!(stream.read(&mut [0]).unwrap_or(0), 0, "closed");
}

/// Would catch: a question after a knock that is no hello refused as something the daemon may ask
/// again. Only a hello may come second; anything else is said by a daemon of another mind.
#[test]
fn a_question_after_a_knock_that_is_no_hello_is_refused_for_good() {
    let host = Host::start("no-hello");
    let mut connection = Raw::open(&host, 2);
    connection.knock(0).unwrap();
    let said = connection.commit(0, 1, create("x"));
    assert!(matches!(&said, Err(Refusal::Protocol(_))), "{said:?}");
    assert!(connection.closed());
    assert_eq!(host.history().len(), 0);
}

/// Would catch: a second knock answered, with its word again or with another. The word is given
/// once on a connection, and only a hello may come second.
#[test]
fn a_second_knock_on_one_connection_is_refused_for_good() {
    let host = Host::start("knock-twice");
    let mut connection = Raw::open(&host, 2);
    connection.knock(0).unwrap();
    let said = connection.ask(0, Question::Knock).unwrap().body;
    assert!(matches!(&said, Err(Refusal::Protocol(_))), "{said:?}");
    assert!(connection.closed());
}

/// Would catch: the worker asked again at the hello or at a later question, and that answer
/// taken, which may name whoever has the address by then; or not asked at the knock. Only what
/// it said before the word was given names the one who heard it, and that holds for the
/// connection.
#[test]
fn the_worker_is_asked_once_for_a_connection_and_at_its_knock() {
    let host = Host::start("asked-once");
    let daemon = host.client(2);
    daemon.create(ROOT_INO, b"x", 0o644).unwrap();
    daemon.lookup(ROOT_INO, b"x").unwrap();
    daemon.getattr(ROOT_INO).unwrap();
    assert_eq!(host.machines.asked(), 1, "one connection: a knock, a hello and three questions");
    // A knock with no hello after it is asked about, before it is answered.
    Raw::open(&host, 3).knock(0).unwrap();
    assert_eq!(host.machines.asked(), 2);
    // Something else than a knock first is not.
    assert!(Raw::open(&host, 3).ask(0, Question::Getattr { ino: ROOT_INO }).unwrap().body.is_err());
    assert_eq!(host.machines.asked(), 2);
}

/// Would catch: a connection that never knocks, or knocks and never says hello, kept as long as
/// one that said hello may be silent, an hour. A machine that is removed leaves such connections
/// behind, and only the host ends them.
#[test]
fn a_connection_without_a_knock_or_without_a_hello_is_ended_in_time() {
    let host = Host::start("silent");
    let begun = Instant::now();
    let mute = play::left_behind(&host, 2, &[]);
    let knocked = play::left_behind(&host, 3, &[fools_proto::wire::Ask { n: 1, mark: 0, body: Question::Knock }]);
    // Meanwhile the host serves.
    host.client(4).create(ROOT_INO, b"x", 0o644).unwrap();
    for (what, mut stream) in [("no knock", mute), ("no hello", knocked)] {
        stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        let mut said = Vec::new();
        stream.read_to_end(&mut said).unwrap_or_else(|error| panic!("{what}: not ended after {:?}: {error}", begun.elapsed()));
    }
    let took = begun.elapsed();
    assert!((Duration::from_secs(9)..Duration::from_secs(13)).contains(&took), "{took:?}");
}

/// Would catch: a wait for an answer that looks at the page seldom. A copy leaves its parent's
/// connection only at a look, and a hello in a hook ends only at one: they are some 20 ms apart.
#[test]
fn a_wait_for_an_answer_looks_at_the_page_about_every_twenty_milliseconds() {
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let looks = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&looks);
    let options = fools_guest::client::Options { host: silent.local_addr().unwrap(), local: None, patience: LONG };
    let sequence = move || {
        counted.fetch_add(1, Ordering::SeqCst);
        0
    };
    let daemon = Client::new(options, sequence, Arc::new(fools_guest::events::Events::default()));
    let begun = Instant::now();
    let (greeted, _) = daemon.greet(Duration::from_secs(1));
    assert!(matches!(greeted, Err(Fault::GaveUp(_))), "{greeted:?}");
    // Some fifty. One that is held up now and then still makes more than twenty.
    let (looks, took) = (looks.load(Ordering::SeqCst), begun.elapsed());
    assert!(looks > 20, "{looks} looks in {took:?}");
}

/// Would catch: a knock answered with something else than a word taken as the host's last word,
/// so that programs get `EIO` at once. It is a try that failed, as a hello answered with
/// something else is, and the daemon asks again.
#[test]
fn a_knock_answered_with_something_else_than_a_word_is_asked_again() {
    let host = Host::start("no-word");
    let between = std::net::TcpListener::bind("127.0.0.251:0").unwrap();
    let (at, to) = (between.local_addr().unwrap(), host.at);
    let connections = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&connections);
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        for stream in between.incoming() {
            let mut daemon = stream.unwrap();
            if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                // The whole knock is read, so that the answer is not lost to a reset.
                let mut prefix = [0; 4];
                daemon.read_exact(&mut prefix).unwrap();
                daemon.read_exact(&mut vec![0; u32::from_le_bytes(prefix) as usize]).unwrap();
                daemon.write_all(&Answer { n: 1, seq: 0, body: Ok(Reply::Data(b"no word"[..].into())) }.encode().unwrap()).unwrap();
                kept.push(daemon);
                continue;
            }
            // The next go to the host, from the daemon's address.
            let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
            socket.bind(&std::net::SocketAddr::new(daemon.peer_addr().unwrap().ip(), 0).into()).unwrap();
            socket.connect(&to.into()).unwrap();
            let mut there = std::net::TcpStream::from(socket);
            let (mut back, mut answered) = (there.try_clone().unwrap(), daemon.try_clone().unwrap());
            std::thread::spawn(move || std::io::copy(&mut back, &mut answered));
            std::thread::spawn(move || std::io::copy(&mut daemon, &mut there));
        }
    });
    let daemon = client(at, 2, LONG, Arc::default());
    let begun = Instant::now();
    let made = daemon.create(ROOT_INO, b"x", 0o644);
    assert!(made.is_ok(), "{made:?}");
    assert!(begun.elapsed() < LONG / 4, "{:?}", begun.elapsed());
    assert_eq!((connections.load(Ordering::SeqCst), host.history().len()), (2, 1));
}
