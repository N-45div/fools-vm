//! Forks: a machine's memory carried on in another machine lands on a branch of
//! its own, cut exactly at what it had seen, and every operation is done once on
//! each branch, also one that was in flight at the capture.
//!
//! No machine is captured here. A fork is a second client with a copy of the
//! first one's memory (`Client::carried_on`), at the address of another machine
//! and with another `sequence`. A thread that waited for an answer as the
//! machine was captured is `Client::commit_as` in the copy, with the session it
//! had sent in.

mod common;
#[path = "common/play.rs"]
mod play;
#[path = "common/proxy.rs"]
mod proxy;

use common::{address, client, fork, Host, Machines};
use fools_guest::client::{Changes, Client, Done, Fault, Options, Time};
use fools_guest::events::Events;
use fools_proto::wire::{Answer, Ask, Attached, Fill, Question, Refusal, Reply, Was};
use fools_store::{BranchId, MemStore, Op, OpId, OpResult, Record, Request, Seq, Store, Version, ROOT_INO};
use play::{any_op, create, left_behind, names, unlink, Dice, Raw, LONG};
use proxy::{Door, Fate};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

const MAIN: BranchId = BranchId::MAIN;
/// The first branch made for a fork. Branch 1 holds the volume's name.
const FIRST: BranchId = BranchId(2);

/// Where the host put a daemon.
fn attached(client: &Client) -> Attached {
    client.greeted().expect("no hello was answered").expect("refused")
}

fn at(branch: BranchId, seq: u64) -> Option<Version> {
    Some(Version { branch, seq })
}

fn times(history: &[Record], session: u128, counter: u64) -> usize {
    history.iter().filter(|record| record.id == OpId { session, counter }).count()
}

/// The session a daemon begins its operations in.
fn own(client: &Client) -> u128 {
    client.session().expect("the host has given it no session")
}

#[test]
fn a_fork_has_what_its_memory_had_seen_and_nothing_after() {
    let host = Host::start("fork");
    let (parent, third) = (host.client(2), host.client(3));
    let file = parent.create(ROOT_INO, b"file", 0o644).unwrap().ino;
    parent.write(file, 0, b"before").unwrap();
    // The volume has it, but nobody has told the parent.
    third.create(ROOT_INO, b"untold", 0o644).unwrap();

    let forked = fork(&parent, host.at, 4, 1);
    parent.write(file, 0, b"parent").unwrap();
    third.create(ROOT_INO, b"after", 0o644).unwrap();
    assert_eq!((names(&forked, ROOT_INO), forked.read(file, 0, 9).unwrap()), (vec!["file".into()], b"before"[..].into()));
    let Attached { who, branch, origin, volume, .. } = attached(&forked);
    assert_eq!((who.id.as_str(), branch, origin), ("mch_4", FIRST, at(MAIN, 2)));
    assert_eq!((volume, attached(&parent).volume), (host.volume().id(), volume));

    forked.write(file, 0, b"forked").unwrap();
    forked.create(ROOT_INO, b"of the fork", 0o644).unwrap();
    for other in [&parent, &third] {
        assert_eq!((names(other, ROOT_INO).len(), other.read(file, 0, 9).unwrap()), (3, b"parent"[..].into()));
        assert_eq!((attached(other).branch, attached(other).origin), (MAIN, None));
    }
    assert_eq!(names(&forked, ROOT_INO), ["file", "of the fork"]);
    let (main, own) = (host.history(), host.history_of(branch));
    assert_eq!((main.len(), own.len(), &own[..2]), (5, 4, &main[..2]));
}

/// A daemon in machine 2 whose memory is copied in the middle of its second operation:
/// as `when` says, for the `n`th try and before (`false`) or after (`true`) the host did it.
fn caught_in_the_middle(host: &Host, op: Op, lose_first: bool, when: (u64, bool)) -> (Client, Done, Client) {
    let parent: Arc<OnceLock<Arc<Client>>> = Arc::default();
    let copy: Arc<Mutex<Option<Client>>> = Arc::default();
    let tries = Arc::new(AtomicU64::new(0));
    let (at, second) = (host.at, |question: &Question| matches!(question, Question::Commit { counter: 2, .. }));
    let look = {
        let (parent, copy, tries) = (Arc::clone(&parent), Arc::clone(&copy), Arc::clone(&tries));
        move |done| {
            if (tries.load(Ordering::SeqCst), done) == when {
                *copy.lock().unwrap() = Some(fork(parent.get().unwrap(), at, 4, 1));
            }
        }
    };
    let look_after = look.clone();
    let through = proxy::start_with(
        host.at,
        move |ask| {
            if second(&ask.body) {
                let n = tries.fetch_add(1, Ordering::SeqCst) + 1;
                look(false);
                if lose_first && n == 1 {
                    return Fate::LoseAnswer;
                }
            }
            Fate::Pass
        },
        move |ask, _| {
            if second(&ask.body) {
                look_after(true);
            }
        },
    );
    let client = Arc::new(client(through.at, 2, LONG, Arc::default()));
    assert!(parent.set(Arc::clone(&client)).is_ok());
    client.commit(create("x")).unwrap();
    let done = client.commit(op).unwrap();
    let copy = copy.lock().unwrap().take().expect("the capture was never made");
    // Not the parent itself, whose proxy holds it, but the same daemon on a good connection.
    (fork(&client, host.at, 2, 0), done, copy)
}

#[test]
fn an_operation_in_flight_at_the_capture_is_done_once_on_each_branch() {
    for committed in [true, false] {
        let host = Host::start("mid-write");
        let (parent, done, forked) = caught_in_the_middle(&host, unlink("x"), false, (1, committed));
        assert_eq!((done.seq, done.duplicate), (2, false));
        // Someone makes an x again. It is not the fork's to remove, and the parent must not remove it again.
        parent.commit(create("x")).unwrap();

        // The fork's thread wakes up, finds its connection dead and asks again.
        let again = forked.commit_as(own(&parent), 2, unlink("x"), Fill::default()).unwrap();
        assert_eq!((again.seq, again.result, again.duplicate), (2, OpResult::Done, false), "committed before the capture: {committed}");
        assert_eq!(attached(&forked).origin, at(MAIN, 1));
        assert_eq!((names(&parent, ROOT_INO), names(&forked, ROOT_INO)), (vec!["x".into()], vec![]));
        for history in [host.history(), host.history_of(FIRST)] {
            assert_eq!(times(&history, own(&parent), 2), 1);
        }
        // What the fork begins from here on is in a session of its own.
        forked.commit(create("fork's")).unwrap();
        assert_ne!(own(&forked), own(&parent));
        assert_eq!(times(&host.history_of(FIRST), own(&forked), 3), 1);
    }
}

/// The answer was lost, and the hello after it has told the daemon of its own operation's
/// version. A fork from there has the operation in its history, and is told that it was done.
#[test]
fn an_operation_that_the_memory_has_seen_unknowingly_is_not_done_again() {
    // The second try is on its way, or its answer is on the way back.
    for answered in [false, true] {
        let host = Host::start("seen-unknowingly");
        let write = Op::Write { ino: 2, offset: 0, data: b"once"[..].into() };
        let (parent, done, forked) = caught_in_the_middle(&host, write.clone(), true, (2, answered));
        assert_eq!((done.seq, done.duplicate), (2, true));
        // Its parent's session is not the fork's to begin anything in.
        assert_eq!((forked.seen(), forked.session()), (2, None));
        parent.commit(create("later")).unwrap();
        let again = forked.commit_as(own(&parent), 2, write, Fill::default()).unwrap();
        assert_eq!((again.seq, again.result, again.duplicate), (2, OpResult::Written(4), true));
        assert_eq!(attached(&forked).origin, at(MAIN, 2));
        assert_eq!(host.history_of(FIRST), host.history()[..2]);
        assert_eq!(times(&host.history(), own(&parent), 2), 1);
    }
}

/// Their numbers are the same, and each number is another operation in each: the sessions differ.
#[test]
fn parent_and_fork_count_on_alike_each_in_a_session_of_its_own() {
    let host = Host::start("counters");
    let parent = host.client(2);
    parent.commit(create("x")).unwrap();
    let forked = fork(&parent, host.at, 3, 1);
    for n in 0..5 {
        for (client, name) in [(&parent, format!("parent-{n}")), (&forked, format!("fork-{n}"))] {
            let done = client.commit(create(&name)).unwrap();
            assert_eq!((done.seq, done.duplicate), (n + 2, false), "{name}");
        }
    }
    let counters = |history: Vec<Record>| history.into_iter().map(|record| record.id.counter).collect::<Vec<_>>();
    assert_eq!(counters(host.history()), counters(host.history_of(FIRST)));
    let sessions = |history: Vec<Record>| history.into_iter().map(|record| record.id.session).collect::<HashSet<_>>();
    assert_eq!(sessions(host.history()), HashSet::from([own(&parent)]));
    assert_eq!(sessions(host.history_of(FIRST)), HashSet::from([own(&parent), own(&forked)]));
    assert_ne!(own(&parent), own(&forked));
    assert_eq!((names(&parent, ROOT_INO)[0].as_str(), names(&forked, ROOT_INO)[0].as_str()), ("parent-0", "fork-0"));
}

#[test]
fn forks_of_one_point_and_a_fork_of_a_fork() {
    let host = Host::start("family");
    let parent = host.client(2);
    parent.commit(create("x")).unwrap();
    let point = fork(&parent, host.at, 2, 0);
    parent.commit(create("later")).unwrap();
    let [one, two] = [3, 4].map(|n| fork(&point, host.at, n, 1));
    for (client, name) in [(&one, "one"), (&two, "two")] {
        client.commit(create(name)).unwrap();
        assert_eq!(attached(client).origin, at(MAIN, 1));
    }
    let child = fork(&one, host.at, 5, 2);
    one.commit(create("one, later")).unwrap();
    child.commit(create("child")).unwrap();
    assert_eq!(attached(&child).origin, at(attached(&one).branch, 2));

    let all = [&parent, &one, &two, &child].map(|client| (attached(client).branch.0, names(client, ROOT_INO).join(" ")));
    let expected = [(0, "later x"), (2, "one one, later x"), (3, "two x"), (4, "child one x")];
    assert_eq!(all, expected.map(|(branch, names)| (branch, names.to_owned())));
}

#[test]
fn a_forks_first_hello_asked_again_finds_the_same_branch() {
    let host = Host::start("again");
    let parent = host.client(2);
    parent.commit(create("x")).unwrap();
    let hellos = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&hellos);
    let through = proxy::start(host.at, move |ask| match ask.body {
        Question::Hello { .. } if count.fetch_add(1, Ordering::SeqCst) < 2 => Fate::LoseAnswer,
        _ => Fate::Pass,
    });
    let forked = fork(&parent, through, 3, 1);
    // The volume goes on between the tries as well.
    let going_on = std::thread::spawn(move || {
        for n in 0..20 {
            parent.commit(create(&n.to_string())).unwrap();
        }
    });
    assert_eq!(names(&forked, ROOT_INO), ["x"]);
    going_on.join().unwrap();
    assert_eq!(hellos.load(Ordering::SeqCst), 3);
    assert_eq!((attached(&forked).branch, attached(&forked).origin), (FIRST, at(MAIN, 1)));
    assert_eq!(host.branches().len(), 2);
}

#[test]
fn a_fork_that_speaks_before_its_parent_to_a_new_host_is_still_a_fork() {
    let mut host = Host::start("new-host");
    let (parent, _, forked) = caught_in_the_middle(&host, unlink("x"), false, (1, true));
    parent.commit(create("parent's third")).unwrap();
    host.stop();
    host.resume();

    let again = forked.commit_as(own(&parent), 2, unlink("x"), Fill::default()).unwrap();
    assert_eq!((again.seq, again.duplicate), (2, false));
    // The parent has used this number for something else.
    let third = forked.commit(create("fork's third")).unwrap();
    assert_eq!((third.seq, third.duplicate), (3, false));
    assert_eq!(names(&forked, ROOT_INO), ["fork's third"]);
    assert_eq!((attached(&forked).branch, attached(&forked).origin), (FIRST, at(MAIN, 1)));

    assert_eq!(names(&parent, ROOT_INO), ["parent's third"]);
    assert_eq!((attached(&parent).branch, host.history().len()), (MAIN, 3));
    parent.commit(create("fourth")).unwrap();
}

#[test]
fn a_daemon_started_anew_in_a_fork_finds_its_branch() {
    let mut host = Host::start("anew");
    let parent = host.client(2);
    parent.commit(create("x")).unwrap();
    let forked = fork(&parent, host.at, 3, 1);
    forked.commit(create("fork's")).unwrap();
    for restart in [false, true] {
        if restart {
            host.stop();
            host.resume();
        }
        let anew = host.client(3);
        assert_eq!(names(&anew, ROOT_INO), ["fork's", "x"]);
        assert_eq!((attached(&anew).branch, attached(&anew).origin), (FIRST, at(MAIN, 1)));
        assert_ne!(own(&anew), own(&forked));
    }
    assert_eq!(names(&forked, ROOT_INO), ["fork's", "x"]);
    assert_eq!(names(&host.client(2), ROOT_INO), ["x"]);
    assert_eq!(host.branches().len(), 2);
}

#[test]
fn a_wake_is_not_a_fork() {
    let mut host = Host::start("wake");
    let asleep = host.client(2);
    asleep.commit(create("x")).unwrap();
    host.client(3).commit(create("meanwhile")).unwrap();
    // The same memory in the same machine, with another sequence.
    let awake = fork(&asleep, host.at, 2, 1);
    assert_eq!(names(&awake, ROOT_INO), ["meanwhile", "x"]);
    assert_eq!((attached(&awake).branch, host.branches().len()), (MAIN, 1));

    let forked = fork(&awake, host.at, 4, 2);
    forked.commit(create("fork's")).unwrap();
    host.stop();
    host.resume();
    let awake = fork(&forked, host.at, 4, 3);
    awake.commit(create("awake")).unwrap();
    assert_eq!((attached(&awake).branch, host.branches().len()), (FIRST, 2));
}

#[test]
fn a_fork_at_its_parents_address_is_sent_away_from_its_parents_connection() {
    let host = Host::start("same-address");
    let mut old = Raw::open(&host, 2);
    old.hello(0, 7).unwrap();
    old.commit(0, 1, create("x")).unwrap();
    // The parent is gone and the fork has its address, and with it the connection.
    host.machines.place(address(2), "mch_fork", Some("pnt_1"));
    assert_eq!(old.commit(1, 2, unlink("x")), Err(Refusal::MarkChanged));
    assert!(old.closed());
    let mut new = Raw::open(&host, 2);
    let Attached { who, branch, origin, .. } = new.hello_as(7, "mch_2", MAIN, 1).unwrap();
    assert_eq!((who.id.as_str(), branch, origin), ("mch_fork", FIRST, at(MAIN, 1)));
    assert!(matches!(new.commit(1, 2, unlink("x")), Ok(Reply::Committed { duplicate: false, .. })));
    assert_eq!((host.history().len(), host.history_of(branch).len()), (1, 2));
}

/// The parent's question was answered, and the answer lay in the socket as the machine was captured.
#[test]
fn an_answer_to_the_parent_is_not_used_by_the_fork() {
    let host = Host::start("parents-answer");
    let mark = Arc::new(AtomicU64::new(0));
    let (machines, moved) = (host.machines.clone(), Arc::clone(&mark));
    let through = proxy::start_with(
        host.at,
        |_| Fate::Pass,
        move |ask, _| {
            if matches!(ask.body, Question::Commit { counter: 2, .. }) && moved.swap(1, Ordering::SeqCst) == 0 {
                machines.place(address(2), "mch_fork", None);
            }
        },
    );
    let daemon = client(through.at, 2, LONG, mark);
    daemon.commit(create("x")).unwrap();
    let done = daemon.commit(unlink("x")).unwrap();
    assert_eq!((done.seq, done.duplicate), (2, false));
    // Had it taken the parent's answer it would have seen version 2, and be cut there.
    assert_eq!((attached(&daemon).branch, attached(&daemon).origin), (FIRST, at(MAIN, 1)));
    assert_eq!((host.history().len(), host.history_of(FIRST).len()), (2, 2));
}

#[test]
fn parent_and_fork_each_keep_their_connection() {
    let host = Host::start("both");
    let (mut parent, mut forked) = (Raw::open(&host, 2), Raw::open(&host, 3));
    parent.hello(0, 7).unwrap();
    parent.commit(0, 1, create("x")).unwrap();
    forked.hello_as(7, "mch_2", MAIN, 1).unwrap();
    for (counter, name) in [(2, "y"), (3, "z")] {
        for (connection, mark) in [(&mut parent, 0), (&mut forked, 1)] {
            let said = connection.commit(mark, counter, create(name));
            assert!(matches!(said, Ok(Reply::Committed { duplicate: false, .. })), "mark {mark}: {said:?}");
        }
    }
    // A new connection of the one takes nothing from the other.
    Raw::open(&host, 2).hello_as(7, "mch_2", MAIN, 3).unwrap();
    assert_eq!(parent.commit(0, 4, unlink("x")), Err(Refusal::Fenced));
    forked.commit(1, 4, unlink("x")).unwrap();
}

#[test]
fn a_memory_the_volume_cannot_place_is_refused_and_nothing_is_made() {
    let host = Host::start("stranded");
    let parent = host.client(2);
    parent.commit(create("x")).unwrap();
    let early = fork(&parent, host.at, 3, 1);
    parent.commit(create("y")).unwrap();
    early.commit(create("fork's")).unwrap();
    let (before, histories) = (host.branches(), [MAIN, FIRST].map(|branch| host.history_of(branch)));

    let refused = [
        ("no such branch", 5, "mch_2", 9, 0),
        ("more than the branch has", 5, "mch_2", 0, 3),
        ("more than the branch has, in the same machine", 2, "mch_2", 0, 3),
        ("mch_2 is on the main branch", 5, "mch_2", 2, 1),
        ("nobody is on the branch that holds the volume's name", 5, "mch_2", 1, 0),
        ("mch_3 has a branch of its own", 5, "mch_3", 0, 1),
        ("mch_3 has a branch of its own, it says itself", 3, "mch_3", 0, 1),
        ("mch_3 was made from version 1, not 2", 3, "mch_2", 0, 2),
        ("mch_3 was not made from itself", 3, "mch_5", 0, 0),
    ];
    for (why, n, machine, branch, seen) in refused {
        let mut connection = Raw::open(&host, n);
        let said = connection.hello_as(9, machine, BranchId(branch), seen);
        assert!(matches!(said, Err(Refusal::Stranded(_))), "{why}: {said:?}");
        assert!(connection.closed());
    }
    // What it has seen fits, but it has seen it of another volume: in its own machine, and as a fork.
    for n in [2, 5] {
        let mut connection = Raw::open(&host, n);
        connection.volume ^= 1;
        let said = connection.hello_as(9, "mch_2", MAIN, 1);
        assert!(matches!(&said, Err(Refusal::Stranded(why)) if why.contains("volume")), "machine {n}: {said:?}");
        // Having seen nothing of it, it has nothing that could be wrong here.
        let mut connection = Raw::open(&host, n);
        connection.volume ^= 1;
        assert_eq!(connection.hello_as(9, "mch_2", MAIN, 0).unwrap().branch, MAIN, "machine {n}");
    }
    // A memory that was told under this very mark that it is mch_2, and calls from mch_6's address: the worker contradicts itself.
    let mut held_up = Raw::open(&host, 6);
    let was = Some(Was { volume: held_up.volume, machine: "mch_2".into(), branch: MAIN, mark: 4 });
    let said = held_up.say(4, Some(9), 2, was);
    assert!(matches!(said, Err(Refusal::Unplaced(_))), "{said:?}");
    // The daemon does not ask for long, and its programs get an error.
    let late = fork(&parent, host.at, 3, 1);
    let begun = Instant::now();
    let fault = late.lookup(ROOT_INO, b"x").unwrap_err();
    assert!(matches!(fault, Fault::Refused(Refusal::Stranded(_))) && fault.errno() == libc::EIO, "{fault:?}");
    assert!(begun.elapsed() < LONG / 2);
    assert_eq!((host.branches(), [MAIN, FIRST].map(|branch| host.history_of(branch))), (before, histories));
}

/// A machine sent its knock and its hello in one go and was gone, and its address was `now`'s
/// before the worker said whose it is. The hello says `was` and `seen`, under `mark`. Returns once
/// the host has ended the connection.
fn left_by_a_machine_that_is_gone(host: &Host, n: u8, now: &str, mark: u64, was: Was, seen: Seq) {
    host.machines.slow_once(Duration::from_millis(300));
    let knock = Ask { n: 1, mark, body: Question::Knock };
    // It did not wait for the host's word, so it has none to give back.
    let hello = Ask { n: 2, mark, body: Question::Hello { word: 0, session: None, seen, was: Some(was), held: None } };
    let mut left = left_behind(host, n, &[knock, hello]);
    std::thread::sleep(Duration::from_millis(100));
    host.machines.place(address(n), now, None);
    left.set_read_timeout(Some(LONG)).unwrap();
    left.read_to_end(&mut Vec::new()).expect("the host did not end the connection");
}

/// Would catch: a hello taken without the word of its knock, as every hello was before there
/// were knocks. The worker, asked late, names whoever has the address by then: the hello of a
/// fork made a branch for a machine that was only booted there, which then saw old files and
/// wrote where nobody read; or one for a machine that was itself a fork, which was then
/// refused for good.
#[test]
fn what_a_machine_that_is_gone_left_behind_makes_nothing() {
    let host = Host::start("left-behind");
    let parent = host.client(2);
    parent.commit(create("x")).unwrap();
    let other = host.client(3);
    other.commit(create("y")).unwrap();
    let was = |machine: &str| Was { volume: host.volume().id(), machine: machine.into(), branch: MAIN, mark: 0 };

    // A fork of mch_2 in mch_4, gone before it was heard. What is booted at its address has no past.
    left_by_a_machine_that_is_gone(&host, 4, "mch_new", 1, was("mch_2"), 1);
    parent.commit(create("z")).unwrap();
    let booted = host.client(4);
    booted.commit(create("booted")).unwrap();
    let told = attached(&booted);
    assert_eq!((told.who.id.as_str(), told.branch, told.origin), ("mch_new", MAIN, None));
    assert_eq!(names(&booted, ROOT_INO), ["booted", "x", "y", "z"]);

    // The same, and what has its address then is a fork of mch_3: it gets its own branch, from what it had seen.
    left_by_a_machine_that_is_gone(&host, 5, "mch_fork", 1, was("mch_2"), 1);
    let forked = fork(&other, host.at, 5, 1);
    forked.commit(create("fork's")).unwrap();
    let told = attached(&forked);
    assert_eq!((told.who.id.as_str(), told.branch, told.origin), ("mch_fork", FIRST, at(MAIN, other.seen())));

    // A machine that woke, said so, and was gone: a wake raises the mark as a fork does.
    left_by_a_machine_that_is_gone(&host, 6, "mch_woken", 1, was("mch_6"), 1);
    let keys: Vec<_> = host.branches().into_iter().map(|branch| branch.key).collect();
    assert_eq!(keys, [None, Some("mch_fork".to_owned())]);
    host.recount();
}

/// As `left_by_a_machine_that_is_gone`, but does not wait for the host to end the connection:
/// gives what the host answered within 2 s, and the connection. So a test that the left hello
/// made nothing gets to its own assertions also where the host took it and waits for more.
fn left_behind_and_answered(host: &Host, n: u8, now: &str, was: Was) -> (std::net::TcpStream, Vec<Answer>) {
    host.machines.slow_once(Duration::from_millis(300));
    let knock = Ask { n: 1, mark: 1, body: Question::Knock };
    let hello = Ask { n: 2, mark: 1, body: Question::Hello { word: 0, session: None, seen: 1, was: Some(was), held: None } };
    let mut left = left_behind(host, n, &[knock, hello]);
    std::thread::sleep(Duration::from_millis(100));
    host.machines.place(address(n), now, None);
    left.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut answers = Vec::new();
    while answers.len() < 2 {
        let mut prefix = [0; fools_proto::codec::PREFIX];
        if left.read_exact(&mut prefix).is_err() {
            break;
        }
        let mut payload = vec![0; fools_proto::codec::length(prefix).unwrap()];
        left.read_exact(&mut payload).unwrap();
        answers.push(Answer::decode(payload.into()).unwrap());
    }
    (left, answers)
}

/// What a machine left behind was refused at its hello, and the host ended the connection.
fn refused_and_ended((mut left, answers): (std::net::TcpStream, Vec<Answer>)) {
    let bodies: Vec<_> = answers.into_iter().map(|answer| answer.body).collect();
    assert!(matches!(&bodies[..], [Ok(Reply::Word(_)), Err(Refusal::Protocol(_))]), "{bodies:?}");
    left.set_read_timeout(Some(LONG)).unwrap();
    left.read_to_end(&mut Vec::new()).expect("the host did not end the connection");
}

fn was_of(host: &Host, machine: &str) -> Was {
    Was { volume: host.volume().id(), machine: machine.into(), branch: MAIN, mark: 0 }
}

/// The first case of `what_a_machine_that_is_gone_left_behind_makes_nothing` on its own, with its
/// own assertions first. Would catch: the hello a fork left behind as it was removed made a
/// branch for the machine booted at its address, which then sees old files and writes where
/// nobody reads.
#[test]
fn what_a_fork_that_is_gone_left_behind_does_not_move_the_machine_booted_at_its_address() {
    let host = Host::start("left-behind-booted");
    let parent = host.client(2);
    parent.commit(create("x")).unwrap();
    host.client(3).commit(create("y")).unwrap();
    let left = left_behind_and_answered(&host, 4, "mch_new", was_of(&host, "mch_2"));
    parent.commit(create("z")).unwrap();
    let booted = host.client(4);
    booted.commit(create("booted")).unwrap();
    let told = attached(&booted);
    assert_eq!((told.who.id.as_str(), told.branch, told.origin), ("mch_new", MAIN, None));
    assert_eq!(names(&booted, ROOT_INO), ["booted", "x", "y", "z"]);
    refused_and_ended(left);
}

/// The second case on its own. Would catch: the hello a fork left behind made a branch for the
/// next fork at its address, cut where the first had seen, so that the next one is refused for good.
#[test]
fn what_a_fork_that_is_gone_left_behind_does_not_strand_the_fork_given_its_address() {
    let host = Host::start("left-behind-fork");
    host.client(2).commit(create("x")).unwrap();
    let other = host.client(3);
    other.commit(create("y")).unwrap();
    let left = left_behind_and_answered(&host, 5, "mch_fork", was_of(&host, "mch_2"));
    let forked = fork(&other, host.at, 5, 1);
    let done = forked.commit(create("fork's"));
    assert!(done.is_ok(), "{done:?}");
    let told = attached(&forked);
    assert_eq!((told.who.id.as_str(), told.branch, told.origin), ("mch_fork", FIRST, at(MAIN, other.seen())));
    refused_and_ended(left);
}

/// The third case on its own. Would catch: the hello of a machine that woke, said so and was
/// removed made a branch for whatever has its address next.
#[test]
fn what_a_woken_machine_that_is_gone_left_behind_makes_no_branch() {
    let host = Host::start("left-behind-woken");
    host.client(2).commit(create("x")).unwrap();
    host.client(3).commit(create("y")).unwrap();
    let left = left_behind_and_answered(&host, 6, "mch_woken", was_of(&host, "mch_6"));
    let keys: Vec<_> = host.branches().into_iter().map(|branch| branch.key).collect();
    assert_eq!(keys, [None]);
    let booted = host.client(6);
    booted.commit(create("woken's")).unwrap();
    assert_eq!((attached(&booted).branch, names(&booted, ROOT_INO)), (MAIN, vec!["woken's".to_owned(), "x".into(), "y".into()]));
    refused_and_ended(left);
}

/// Would catch: a hello taken with any word, or with the word of another connection.
#[test]
fn a_hello_counts_only_with_the_word_of_its_own_knock() {
    let host = Host::start("word");
    host.client(2).commit(create("x")).unwrap();
    let was = || Some(Was { volume: host.volume().id(), machine: "mch_2".into(), branch: MAIN, mark: 0 });
    let hello = |word| Question::Hello { word, session: None, seen: 1, was: was(), held: None };
    let refused = |connection: &mut Raw, question| {
        let said = connection.ask(1, question).unwrap().body;
        assert!(matches!(&said, Err(Refusal::Protocol(_))), "{said:?}");
        assert!(connection.closed());
    };

    // No knock before it; a word that is not the one given; the word another connection of the same machine was given.
    refused(&mut Raw::open(&host, 4), hello(0));
    let mut guessing = Raw::open(&host, 4);
    let word = guessing.knock(1).unwrap();
    refused(&mut guessing, hello(word ^ 1));
    let (mut one, mut two) = (Raw::open(&host, 4), Raw::open(&host, 4));
    let (first, second) = (one.knock(1).unwrap(), two.knock(1).unwrap());
    assert_ne!(first, second);
    refused(&mut one, hello(second));
    // The right word under another mark than its knock: a copy of the memory that knocked.
    let mut copied = Raw::open(&host, 4);
    let word = copied.knock(1).unwrap();
    assert_eq!(copied.ask(2, hello(word)).unwrap().body, Err(Refusal::MarkChanged));
    assert_eq!(host.branches().len(), 1, "nothing was made");

    // Its own word, and it is let in. A word is good for one hello.
    let said = two.ask(1, hello(second)).unwrap().body;
    assert!(matches!(&said, Ok(Reply::Hello(told)) if told.who.id == "mch_4" && told.branch == FIRST), "{said:?}");
    refused(&mut two, hello(second));
}

/// Would catch: a word kept as good once a hello gave it back, so that a hello on another
/// connection may give it back too. The test above gives another connection's word before that
/// one said hello; this one after. A word is made for one connection.
#[test]
fn a_word_that_let_a_hello_in_lets_no_hello_of_another_connection_in() {
    let host = Host::start("spent-word");
    host.client(2).commit(create("x")).unwrap();
    let was = Some(Was { volume: host.volume().id(), machine: "mch_2".into(), branch: MAIN, mark: 0 });
    let mut first = Raw::open(&host, 4);
    let word = first.knock(1).unwrap();
    let said = first.ask(1, Question::Hello { word, session: None, seen: 1, was: was.clone(), held: None }).unwrap().body;
    assert!(matches!(&said, Ok(Reply::Hello(told)) if told.branch == FIRST), "{said:?}");
    // The same memory on a new connection, which it knocked on, gives the first one's word.
    let mut second = Raw::open(&host, 4);
    second.knock(1).unwrap();
    let said = second.ask(1, Question::Hello { word, session: None, seen: 1, was, held: None }).unwrap().body;
    assert!(matches!(&said, Err(Refusal::Protocol(_))), "{said:?}");
    assert!(second.closed());
}

/// Would catch: the worker asked who calls when the hello is read, not before the caller is
/// given its word. The hello proves only that its caller was there when it heard the word, so
/// only an answer of the worker from before that names it.
#[test]
fn the_worker_is_asked_who_calls_before_the_caller_is_given_its_word() {
    let host = Host::start("asked-first");
    host.client(2).commit(create("x")).unwrap();
    // A fork of mch_2 in mch_4 hears the word, says hello, and is gone; its address is another's before the host reads on.
    let mut gone = Raw::open(&host, 4);
    let word = gone.knock(1).unwrap();
    host.machines.place(address(4), "mch_new", None);
    let was = Some(Was { volume: gone.volume, machine: "mch_2".into(), branch: MAIN, mark: 0 });
    let said = gone.ask(1, Question::Hello { word, session: None, seen: 1, was, held: None }).unwrap().body;
    // The branch is the fork's, which was there. What is booted at its address has none.
    assert!(matches!(&said, Ok(Reply::Hello(told)) if told.who.id == "mch_4" && told.branch == FIRST), "{said:?}");
    let booted = host.client(4);
    booted.commit(create("booted")).unwrap();
    let told = attached(&booted);
    assert_eq!((told.who.id.as_str(), told.branch, names(&booted, ROOT_INO)), ("mch_new", MAIN, vec!["booted".to_owned(), "x".into()]));
}

/// A capture can fall between the look that lets the word be taken and the hello that gives it back,
/// and no look closes that gap: what the daemon does after its last look, a copy does too. The copy
/// then says the hello its parent was about to say: the word its parent heard, under the knock's
/// mark, with its parent's session, `seen` and `was`, on its parent's connection. The host cannot
/// tell it from the parent's, and places it as the machine the worker named, whose words they are.
/// What keeps that right is in the daemon, not in the word: the hello is worded from what the
/// memory had at the capture, without a look at the page, and no answer is taken without one. So
/// the copy keeps nothing of what its parent was told, and knocks again as itself.
///
/// Would catch: a copy that takes the answer to the hello it said in its parent's words. It would
/// go on as its parent, on its parent's branch and in its parent's session; or, sent away at a
/// later look, be cut where its parent was told the volume stood and not where its own memory had
/// seen it. What that hello says, word by word, the next test holds.
#[test]
fn a_copy_that_gives_back_its_parents_word_says_its_parents_hello_and_keeps_nothing_of_the_answer() {
    // How often the capture fell where it was aimed: the daemon may be late for its look, and then
    // the copy does not get as far as a hello. Nor would it ever, in a daemon that looked at the page
    // again before its hello and gave up there: the test would then show nothing, and says so at its end.
    let mut hit = 0;
    for run in 0..6 {
        let host = Host::start("word-heard-then-copied");
        let (mark, armed, looks) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let sequence = {
            let (mark, armed, looks, machines) = (Arc::clone(&mark), Arc::clone(&armed), Arc::clone(&looks), host.machines.clone());
            move || {
                let now = mark.load(Ordering::SeqCst);
                // The look that lets the word be taken; the capture comes right after it.
                if armed.swap(false, Ordering::SeqCst) {
                    carry_on(&mark, &machines);
                }
                looks.fetch_add(1, Ordering::SeqCst);
                now
            }
        };
        let aimed = Arc::new(AtomicBool::new(false));
        // Each hello the host let in: the mark it was said under, and what it was told.
        let placed: Arc<Mutex<Vec<(u64, Attached)>>> = Arc::default();
        let through = {
            let (aimed, armed, looks, placed) = (Arc::clone(&aimed), Arc::clone(&armed), Arc::clone(&looks), Arc::clone(&placed));
            proxy::start_with(
                host.at,
                |_| Fate::Pass,
                move |ask, answer| match (&ask.body, &answer.body) {
                    (Question::Knock, Ok(Reply::Word(_))) if aimed.swap(false, Ordering::SeqCst) => {
                        // Right after a look while it waits: the next comes once the word is there, or 20 ms from now.
                        let (before, since) = (looks.load(Ordering::SeqCst), Instant::now());
                        while looks.load(Ordering::SeqCst) == before && since.elapsed() < LONG {
                            std::thread::sleep(Duration::from_micros(50));
                        }
                        armed.store(true, Ordering::SeqCst);
                    }
                    (Question::Hello { .. }, Ok(Reply::Hello(told))) => placed.lock().unwrap().push((ask.mark, told.clone())),
                    _ => {}
                },
            )
        };
        let options = Options { host: through.at, local: Some(address(2)), patience: LONG };
        let daemon = Client::new(options, sequence, Arc::new(Events::default()));
        daemon.commit(create("x")).unwrap();
        host.client(3).commit(create("y")).unwrap();
        let parents = daemon.session().unwrap();
        // The hello in the hook before a capture; the machine is captured in it, and its memory goes on in place.
        aimed.store(true, Ordering::SeqCst);
        let greeted = daemon.greet(LONG).0.unwrap();

        let placed = placed.lock().unwrap().clone();
        let told: Vec<_> = placed.iter().map(|(mark, told)| (*mark, told.who.id.as_str(), told.branch, told.session == parents)).collect();
        // The parent's first hello and the copy's own; between them, if the capture fell where it was
        // aimed, the hello the copy said in its parent's words: placed as the parent's, in its session.
        let (first, own, parents_words) = ((0, "mch_2", MAIN, true), (1, "mch_fork", FIRST, false), (0, "mch_2", MAIN, true));
        if told == [first, parents_words, own] {
            hit += 1;
        } else {
            assert_eq!(told, [first, own], "run {run}");
        }
        // The copy is the fork, cut at what its memory had seen and not at what its parent was told.
        assert_eq!((greeted.who.id.as_str(), greeted.branch, greeted.origin), ("mch_fork", FIRST, at(MAIN, 1)), "run {run}");
        assert_eq!((daemon.greeted(), daemon.session()), (Some(Ok(greeted.clone())), Some(greeted.session)), "run {run}");
        // Nothing was done under the hello in its parent's words. What the copy does next is its own.
        let done = daemon.commit(create("of the copy")).unwrap();
        assert_eq!(host.history_of(MAIN).len(), 2, "run {run}");
        let history = host.history_of(FIRST);
        assert_eq!((history.len() as Seq, history.last().unwrap().id.session), (done.seq, greeted.session), "run {run}");
        let recount = host.recount();
        assert!(recount.sound(), "run {run}: {:?}", recount.faults);
    }
    let never = "the capture never fell between the word and the hello, or the daemon looks at the page again and gives up before it says hello";
    assert!(hit > 0, "in six runs no copy said its parent's hello: {never}");
}

/// The same capture, and every word of the hello the copy says held to what the memory had: the word
/// of its knock, under the knock's mark, with its session, `seen` and `was`. The test above holds
/// where the host puts that hello; this holds what it says, which is why the host may put it there.
/// Once in a daemon that was told before and has a session, as above, and once in the first hello of
/// a fork, whose words make its branch. The copy's own hello after it says the same `seen` and
/// `was`: it kept nothing of the answer.
///
/// Would catch: a hello worded anew after a look at the page in its `was` or its `seen`, which the
/// host places as the parent's all the same and the test above takes for its parent's. Without its
/// `was` the parent, a fork of another machine, would be put on the main branch and share it; with
/// another `seen` its branch would be cut elsewhere.
#[test]
fn a_copy_that_says_its_parents_hello_says_every_word_of_it() {
    let mut hits = [0, 0];
    for (run, first) in (0..8).map(|run| (run, run % 2 == 0)) {
        let host = Host::start("words-copied");
        let older = host.client(3);
        older.commit(create("x")).unwrap();
        // The daemon in mch_2: a fork of mch_3 that has said nothing yet, under mark 1, or one that has.
        let under = u64::from(first);
        let (mark, armed, looks) = (Arc::new(AtomicU64::new(under)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let sequence = {
            let (mark, armed, looks, machines) = (Arc::clone(&mark), Arc::clone(&armed), Arc::clone(&looks), host.machines.clone());
            move || {
                let now = mark.load(Ordering::SeqCst);
                // The look that lets the word be taken; the capture comes right after it.
                if armed.swap(false, Ordering::SeqCst) {
                    machines.place(address(2), "mch_fork", Some("pnt_2"));
                    mark.store(under + 1, Ordering::SeqCst);
                }
                looks.fetch_add(1, Ordering::SeqCst);
                now
            }
        };
        let aimed = Arc::new(AtomicBool::new(false));
        // Every word a knock was answered with, and every hello the host let in with what it told.
        let heard: Arc<Mutex<Vec<u128>>> = Arc::default();
        let placed: Arc<Mutex<Vec<(Ask, Attached)>>> = Arc::default();
        let through = {
            let (aimed, armed, looks, heard, placed) =
                (Arc::clone(&aimed), Arc::clone(&armed), Arc::clone(&looks), Arc::clone(&heard), Arc::clone(&placed));
            proxy::start_with(
                host.at,
                |_| Fate::Pass,
                move |ask, answer| match (&ask.body, &answer.body) {
                    (Question::Knock, Ok(Reply::Word(word))) => {
                        heard.lock().unwrap().push(*word);
                        if aimed.swap(false, Ordering::SeqCst) {
                            let (before, since) = (looks.load(Ordering::SeqCst), Instant::now());
                            while looks.load(Ordering::SeqCst) == before && since.elapsed() < LONG {
                                std::thread::sleep(Duration::from_micros(50));
                            }
                            armed.store(true, Ordering::SeqCst);
                        }
                    }
                    (Question::Hello { .. }, Ok(Reply::Hello(told))) => placed.lock().unwrap().push((ask.clone(), told.clone())),
                    _ => {}
                },
            )
        };
        let options = Options { host: through.at, local: Some(address(2)), patience: LONG };
        let daemon = if first {
            older.carried_on(options, sequence, Arc::new(Events::default()))
        } else {
            let daemon = Client::new(options, sequence, Arc::new(Events::default()));
            daemon.commit(create("of the parent")).unwrap();
            daemon
        };
        // Not told to the memory that is copied below.
        host.client(4).commit(create("y")).unwrap();
        let (session, seen, was) = (daemon.session(), daemon.seen(), daemon.was());
        let told_as = if first { "mch_3" } else { "mch_2" };
        let told_was = Was { volume: host.volume().id(), machine: told_as.into(), branch: MAIN, mark: 0 };
        assert_eq!((session.is_some(), seen, was.clone()), (!first, 1 + u64::from(!first), Some(told_was)), "run {run}");
        heard.lock().unwrap().clear();
        placed.lock().unwrap().clear();
        aimed.store(true, Ordering::SeqCst);
        let greeted = daemon.greet(LONG).0.unwrap();

        let (heard, mut placed) = (heard.lock().unwrap().clone(), placed.lock().unwrap().clone());
        // By mark: the host answers them in that order, and two threads of the proxy may tell it the other way round.
        placed.sort_by_key(|(ask, _)| ask.mark);
        let words = |word: u128, session: Option<u128>| Question::Hello { word, session, seen, was: was.clone(), held: None };
        let place = |told: &Attached| (told.who.id.clone(), told.branch, told.origin);
        let (cut, mut branch_of_the_copy) = (at(MAIN, seen), FIRST);
        let copy = match &placed[..] {
            [(parents, told), copy] => {
                hits[usize::from(first)] += 1;
                // The hello its parent was about to say, to the last word, and where it would have put the parent.
                assert_eq!(parents, &Ask { n: 2, mark: under, body: words(heard[0], session) }, "run {run}");
                if first {
                    assert_eq!(place(told), ("mch_2".to_owned(), FIRST, cut), "run {run}");
                    let mch_2 = host.branches().into_iter().find(|branch| branch.key.as_deref() == Some("mch_2"));
                    assert_eq!(mch_2.map(|branch| (branch.id, branch.parent)), Some((FIRST, cut)), "run {run}");
                    branch_of_the_copy = BranchId(3);
                } else {
                    assert_eq!((place(told), told.session), (("mch_2".to_owned(), MAIN, None), session.unwrap()), "run {run}");
                }
                copy
            }
            [copy] => copy,
            _ => panic!("run {run}: {placed:#?}"),
        };
        // The copy's own: under its own mark, with what its memory had before, and nothing of the answer.
        assert_eq!(copy.0, Ask { n: 2, mark: under + 1, body: words(*heard.last().unwrap(), None) }, "run {run}");
        assert_eq!((place(&copy.1), &copy.1), (("mch_fork".to_owned(), branch_of_the_copy, cut), &greeted), "run {run}");
        assert_eq!((daemon.greeted(), daemon.session()), (Some(Ok(greeted.clone())), Some(greeted.session)), "run {run}");
        let done = daemon.commit(create("of the copy")).unwrap();
        let history = host.history_of(greeted.branch);
        assert_eq!((history.len() as Seq, history.last().unwrap().id.session), (done.seq, greeted.session), "run {run}");
        assert!(!names(&daemon, ROOT_INO).contains(&"y".to_owned()), "run {run}");
        host.recount();
    }
    let never = "the capture never fell between the word and the hello, or the daemon looks at the page again and gives up before it says hello";
    assert!(hits.iter().all(|&hit| hit > 0), "in four runs of either kind no copy said its parent's hello: {never}: {hits:?}");
}

/// Would catch: a word compared in part. All its 128 bits were made for the connection, and all
/// must come back.
#[test]
fn a_hello_must_give_back_every_bit_of_its_word() {
    let host = Host::start("every-bit");
    for bit in [0, 63, 64, 127] {
        let mut connection = Raw::open(&host, 4);
        let word = connection.knock(1).unwrap();
        let said = connection.ask(1, Question::Hello { word: word ^ (1u128 << bit), session: None, seen: 0, was: None, held: None }).unwrap().body;
        assert!(matches!(&said, Err(Refusal::Protocol(_))), "bit {bit}: {said:?}");
        assert!(connection.closed(), "bit {bit}");
    }
}

/// A memory that is carried on while its knock waits for the word leaves that connection as a wait
/// for any other answer does, within some 20 ms: the word would come to its parent. It knocks anew,
/// and is not held up for as long as the worker takes to answer the first knock.
#[test]
fn a_copy_made_while_a_knock_waits_does_not_wait_for_the_parents_word() {
    let host = Host::start("in-a-knock");
    let mark = Arc::new(AtomicU64::new(0));
    let daemon = client(host.at, 2, LONG, Arc::clone(&mark));
    host.machines.slow_once(Duration::from_millis(1500));
    let machines = host.machines.clone();
    let carried = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        machines.place(address(2), "mch_fork", None);
        mark.store(1, Ordering::SeqCst);
    });
    let begun = Instant::now();
    let (greeted, tries) = daemon.greet(LONG);
    let took = begun.elapsed();
    carried.join().unwrap();
    assert_eq!(greeted.unwrap().who.id, "mch_fork");
    assert!(took < Duration::from_millis(1000), "{took:?} after {tries} tries");
}

#[test]
fn a_hello_before_the_capture_gives_forks_the_volumes_present() {
    let host = Host::start("idle");
    let (idle, silent, third) = (host.client(2), host.client(3), host.client(4));
    idle.getattr(ROOT_INO).unwrap();
    third.commit(create("x")).unwrap();
    let without = fork(&idle, host.at, 5, 1);
    assert_eq!((without.seen(), names(&without, ROOT_INO).len()), (0, 0));

    // What the daemon does in the hook, see `service.rs`.
    for (client, n) in [(&idle, 6), (&silent, 7)] {
        client.greet(LONG).0.unwrap();
        let forked = fork(client, host.at, n, 1);
        third.commit(create(&format!("after the capture for {n}"))).unwrap();
        assert!(names(&forked, ROOT_INO).contains(&"x".to_owned()));
        assert_eq!(attached(&forked).origin, at(MAIN, client.seen()));
    }
}

/// A capture before any hello was answered: the memory says nothing of what it is a copy of. All
/// copies are then on the main branch, where one's operations must not pass for another's.
#[test]
fn copies_of_a_daemon_that_was_never_told_anything_do_not_answer_for_each_other() {
    let host = Host::start("untold");
    let parent = host.client(2);
    let copies = [3, 4].map(|n| fork(&parent, host.at, n, 1));
    // And one that slept, still untold, and woke up in its own machine.
    let awake = fork(&fork(&parent, host.at, 5, 1), host.at, 5, 2);
    let all = [&parent, &copies[0], &copies[1], &awake];
    for (client, name) in [(&parent, "parent"), (&copies[0], "one"), (&copies[1], "two"), (&awake, "awake")] {
        let done = client.commit(create(name)).unwrap();
        assert!(!done.duplicate, "{name}");
        assert_eq!(attached(client).branch, MAIN);
    }
    assert_eq!(names(&parent, ROOT_INO), ["awake", "one", "parent", "two"]);
    let history = host.history();
    assert_eq!(history.len(), 4);
    for client in all {
        assert_eq!((times(&history, own(client), 1), client.collisions()), (1, 0));
    }
    assert_eq!(all.map(own).into_iter().collect::<HashSet<_>>().len(), 4);
    // A fork of one of them is a fork like any other: a branch and a session of its own.
    let forked = fork(&copies[0], host.at, 6, 2);
    forked.commit(create("fork's")).unwrap();
    assert_eq!(attached(&forked).branch, FIRST);
    assert_ne!(own(&forked), own(&copies[0]));
}

/// virtax can start a machine from its point a second time: the first start failed late, or the
/// machine was stopped before it was known to run. Both runs have one memory, one machine id and
/// one sequence. Their operations have the same numbers and are not the same operations.
#[test]
fn a_second_run_from_one_point_is_not_answered_with_what_the_first_did() {
    let host = Host::start("second-run");
    let parent = host.client(2);
    parent.commit(create("x")).unwrap();
    let first = fork(&parent, host.at, 3, 1);
    let made = first.commit(create("of the run")).unwrap();
    assert_eq!((made.seq, made.duplicate), (2, false));
    first.commit(create("of the first only")).unwrap();

    let second = fork(&parent, host.at, 3, 1);
    // The very operation the first run began with, under the very number. It is this run's own,
    // and the volume answers it for what it is now: the name is there.
    let fault = second.commit(create("of the run")).unwrap_err();
    assert!(matches!(fault, Fault::Volume { errno: libc::EEXIST, .. }), "{fault:?}");
    let other = second.commit(create("of the second only")).unwrap();
    assert_eq!((other.seq, other.duplicate), (4, false));
    assert_eq!((first.collisions(), second.collisions()), (0, 0));
    assert_ne!(own(&first), own(&second));
    // It goes on on the first run's branch, which is the machine's.
    assert_eq!((attached(&second).branch, attached(&second).origin, host.branches().len()), (FIRST, at(MAIN, 1), 2));
    assert_eq!(names(&second, ROOT_INO), ["of the first only", "of the run", "of the second only", "x"]);
    assert_eq!(names(&parent, ROOT_INO), ["x"]);
}

/// Two memories with one session, which must not be: here a memory is copied and nothing tells the
/// copy, its sequence is the old one. The host tells their operations apart all the same.
#[test]
fn an_operation_under_a_used_number_is_done_and_not_taken_for_the_other() {
    let host = Host::start("collision");
    let first = host.client(2);
    first.commit(create("x")).unwrap();
    let older = fork(&first, host.at, 2, 0);
    let session = own(&first);
    first.commit(create("of the first")).unwrap();
    let done = older.commit(create("of the older")).unwrap();
    assert_eq!((done.seq, done.duplicate), (3, false));
    assert_eq!((older.collisions(), first.collisions()), (1, 0));
    assert_ne!(own(&older), session);
    assert_eq!((older.counter(), attached(&older).branch), (2, MAIN));
    let history = host.history();
    assert_eq!((times(&history, session, 2), times(&history, own(&older), 2)), (1, 1));
    // From here on they keep out of each other's way.
    for (n, client) in [&first, &older, &first, &older].into_iter().enumerate() {
        assert!(!client.commit(create(&n.to_string())).unwrap().duplicate);
    }
    assert_eq!((older.collisions(), first.collisions(), names(&first, ROOT_INO).len()), (1, 0, 7));
}

/// One thread's operation was done and its answer lost. Before it asks again, another thread
/// meets a collision and the daemon takes a new session. In that one the first would be done twice.
#[test]
fn an_operation_already_sent_stays_in_its_session_when_the_daemon_takes_another() {
    let host = Host::start("two-threads");
    let first = host.client(2);
    first.commit(create("x")).unwrap();
    let (tried, collided) = (AtomicBool::new(false), Arc::new(AtomicBool::new(false)));
    let told = Arc::clone(&collided);
    let (done, was_done) = mpsc::channel();
    let ended = done.clone();
    let third = |question: &Question| matches!(question, Question::Commit { counter: 3, .. });
    // The order is the proxy's, not the threads' luck: the third operation is done and its answer lost, and
    // it gets through again only once the other thread was told of the collision.
    let through = proxy::start_with(
        host.at,
        move |ask| match &ask.body {
            body if third(body) && !tried.swap(true, Ordering::SeqCst) => Fate::LoseAnswer,
            body if third(body) && !told.load(Ordering::SeqCst) => Fate::LoseQuestion,
            _ => Fate::Pass,
        },
        move |ask, answer| {
            if third(&ask.body) {
                let _ = done.send(());
            }
            if matches!(ask.body, Question::Commit { counter: 2, .. }) && answer.body == Err(Refusal::Collision) {
                collided.store(true, Ordering::SeqCst);
            }
        },
    );
    let older = fork(&first, through.at, 2, 0);
    first.commit(create("of the first")).unwrap();
    let session = own(&older);
    let mkdir = Op::Mkdir { parent: ROOT_INO, name: "dir".into(), mode: 0o755 };
    let (sent, collided) = std::thread::scope(|scope| {
        let older = &older;
        let sent = scope.spawn(move || {
            let sent = older.commit_as(session, 3, mkdir, Fill::default());
            let _ = ended.send(());
            sent
        });
        // Once the third is done, or once its thread has ended without getting so far.
        was_done.recv().unwrap();
        let collided = older.commit_as(session, 2, create("of the older"), Fill::default());
        (sent.join().unwrap(), collided)
    });
    let (sent, collided) = (sent.unwrap(), collided.unwrap());
    assert_eq!((sent.seq, sent.duplicate, collided.duplicate, older.collisions()), (3, true, false, 1));
    let history = host.history();
    assert_eq!((times(&history, session, 3), times(&history, own(&older), 2), history.len()), (1, 1, 4));
}

/// The machine is captured while an operation's answer is on its way, and the point is started as the same
/// machine: a wake. The thread goes on in the woken memory and sends the operation again in the session it
/// sent it in, though the woken memory owns no session yet. So the host knows it, and does it once.
#[test]
fn an_operation_whose_answer_was_on_its_way_at_a_wake_is_done_once() {
    let host = Host::start("woken-in-flight");
    let mark = Arc::new(AtomicU64::new(0));
    let woken = Arc::clone(&mark);
    let through = proxy::start_with(
        host.at,
        |_| Fate::Pass,
        move |ask, _| {
            if matches!(ask.body, Question::Commit { counter: 2, .. }) {
                let _ = woken.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst);
            }
        },
    );
    let daemon = client(through.at, 2, LONG, mark);
    daemon.commit(create("x")).unwrap();
    let session = own(&daemon);
    let done = daemon.commit(unlink("x")).unwrap();
    assert_eq!((done.seq, done.duplicate), (2, true));
    assert_eq!(times(&host.history(), session, 2), 1);
    // What it begins from here on is in a session the woken memory was given.
    daemon.commit(create("woken")).unwrap();
    assert_ne!(own(&daemon), session);
    assert_eq!((attached(&daemon).branch, host.branches().len(), host.history().len()), (MAIN, 1, 3));
}

/// Where a capture comes in a hello: while it waits for its answer, or once the answer was read and looked at
/// and before what it says is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InHello {
    Waiting,
    Keeping,
}

/// What a daemon's status shows: what its hello was answered, and its session.
type Shown = (Option<Result<Attached, Refusal>>, Option<u128>);

/// The memory that goes on in this machine's daemon is from here on a copy: a fork, in what is now `mch_fork`'s address.
fn carry_on(mark: &AtomicU64, machines: &Machines) {
    machines.place(address(2), "mch_fork", Some("pnt_1"));
    mark.store(1, Ordering::SeqCst);
}

/// Machine 2's daemon says hello in a hook: its first, or one after it has done something and another machine
/// has done more. While that hello is under way the machine is captured, and its memory goes on in place as a
/// fork. Gives the host, the copy, the session the hello was answered with, what the hook got in the copy, and
/// what the copy showed while its own hello was under way.
fn captured_in_a_hello(later: bool, when: InHello) -> (Host, Arc<Client>, u128, Attached, Option<Shown>) {
    let host = Host::start("in-a-hello");
    let (mark, armed, looks) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
    let sequence = {
        let (mark, armed, looks, machines) = (Arc::clone(&mark), Arc::clone(&armed), Arc::clone(&looks), host.machines.clone());
        move || {
            let now = mark.load(Ordering::SeqCst);
            // This look is the one that lets the answer be kept, and the capture comes right after it.
            if armed.swap(false, Ordering::SeqCst) {
                carry_on(&mark, &machines);
            }
            looks.fetch_add(1, Ordering::SeqCst);
            now
        }
    };
    let (aimed, given, shown) = (Arc::new(AtomicBool::new(!later)), Arc::new(Mutex::new(None)), Arc::new(Mutex::new(None)));
    let daemon: Arc<OnceLock<Weak<Client>>> = Arc::default();
    let answered = {
        let (aimed, given, shown, daemon, machines) =
            (Arc::clone(&aimed), Arc::clone(&given), Arc::clone(&shown), Arc::clone(&daemon), host.machines.clone());
        move |ask: &fools_proto::wire::Ask, answer: &Answer| {
            let (Question::Hello { .. }, Ok(Reply::Hello(attached))) = (&ask.body, &answer.body) else { return };
            if aimed.swap(false, Ordering::SeqCst) {
                *given.lock().unwrap() = Some(attached.session);
                match when {
                    InHello::Waiting => carry_on(&mark, &machines),
                    InHello::Keeping => {
                        // Right after a look while it waits: the next comes once the answer is there, or 20 ms from now.
                        let (before, since) = (looks.load(Ordering::SeqCst), Instant::now());
                        while looks.load(Ordering::SeqCst) == before && since.elapsed() < LONG {
                            std::thread::sleep(Duration::from_micros(50));
                        }
                        armed.store(true, Ordering::SeqCst);
                    }
                }
            } else if ask.mark == 1 {
                // The copy's own hello, answered and not yet told.
                let copy = daemon.get().and_then(Weak::upgrade).unwrap();
                *shown.lock().unwrap() = Some((copy.greeted(), copy.session()));
            }
        }
    };
    let through = proxy::start_with(host.at, |_| Fate::Pass, answered);
    let options = Options { host: through.at, local: Some(address(2)), patience: LONG };
    let client = Arc::new(Client::new(options, sequence, Arc::new(Events::default())));
    assert!(daemon.set(Arc::downgrade(&client)).is_ok());
    if later {
        client.commit(create("x")).unwrap();
        host.client(3).commit(create("y")).unwrap();
        aimed.store(true, Ordering::SeqCst);
    }
    let greeted = client.greet(LONG).0.unwrap();
    std::mem::forget(through);
    let (given, shown) = (given.lock().unwrap().expect("no hello was aimed at"), shown.lock().unwrap().take());
    (host, client, given, greeted, shown)
}

/// A hello's answer is for the memory that said it. One that comes to a copy is not taken, and one taken just as
/// the copy was made is not shown as the copy's own, nor is the session it names the copy's to begin anything in.
#[test]
fn a_copy_made_while_a_hello_is_under_way_takes_nothing_of_its_answer_for_its_own() {
    for later in [false, true] {
        // Taken: the memory had seen what the answer said and was told it is machine 2. Not taken: neither.
        let (taken, not_taken) = if later { (at(MAIN, 2), at(MAIN, 1)) } else { (at(MAIN, 0), None) };
        for when in [InHello::Waiting, InHello::Keeping, InHello::Keeping, InHello::Keeping] {
            let case = format!("later: {later}, {when:?}");
            let (host, copy, given, greeted, shown) = captured_in_a_hello(later, when);
            assert_eq!(greeted.who.id, "mch_fork", "{case}");
            assert_eq!(shown, Some((None, None)), "{case}: what the copy showed before its own hello was answered");
            assert_eq!((copy.greeted(), copy.session()), (Some(Ok(greeted.clone())), Some(greeted.session)), "{case}");
            assert_ne!(greeted.session, given, "{case}");
            // A look at the page while the answer was still on its way would have made a `Keeping` a `Waiting`.
            let place = (greeted.branch, greeted.origin);
            let expected = |origin: Option<Version>| (origin.map_or(MAIN, |_| FIRST), origin);
            match when {
                InHello::Waiting => assert_eq!(place, expected(not_taken), "{case}"),
                InHello::Keeping => assert!(place == expected(taken) || place == expected(not_taken), "{case}: {place:?}"),
            }
            // It goes on in a session of its own.
            let done = copy.commit(create("of the copy")).unwrap();
            let history = host.history_of(greeted.branch);
            assert_eq!((history.len() as Seq, history.last().unwrap().id.session), (done.seq, greeted.session), "{case}");
        }
    }
}

/// What the host fills in differs from what was sent, and is no sign of another operation.
#[test]
fn a_repetition_of_what_the_host_filled_in_is_one() {
    let host = Host::start("filled");
    let tries = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&tries);
    let through = proxy::start(host.at, move |ask| match ask.body {
        Question::Commit { .. } if count.fetch_add(1, Ordering::SeqCst).is_multiple_of(2) => Fate::LoseAnswer,
        _ => Fate::Pass,
    });
    let daemon = client(through, 2, LONG, Arc::default());
    let file = daemon.create(ROOT_INO, b"log", 0o644).unwrap().ino;
    for line in [b"one ", b"two "] {
        assert!(daemon.append(file, line).unwrap().duplicate);
    }
    let changes = Changes { atime: Some(Time::Now), mtime: Some(Time::At(5)), ..Changes::default() };
    let attr = daemon.setattr(file, changes).unwrap();
    assert!(attr.atime_ns > 5 && attr.mtime_ns == 5);
    assert_eq!(daemon.read(file, 0, 99).unwrap(), b"one two "[..]);
    assert_eq!((tries.load(Ordering::SeqCst), host.history().len(), daemon.collisions()), (8, 4, 0));
}

// ---- random runs ----

/// What has reached a daemon from the host, as its proxy saw it: the branch the last hello that reached it was
/// answered with, and the highest version any answer that reached it told. `None` while no hello's answer has.
type Heard = Option<(BranchId, Seq)>;

/// Notes an answer that reached a daemon.
fn hear(heard: &mut Heard, answer: &Answer) {
    let seq = heard.map_or(0, |(_, seq)| seq).max(answer.seq);
    *heard = match &answer.body {
        Ok(Reply::Hello(attached)) => Some((attached.branch, seq)),
        _ => heard.map(|(branch, _)| (branch, seq)),
    };
}

/// A daemon's memory at a moment, to start machines from.
struct Point {
    /// The machine captured.
    n: u8,
    memory: Client,
    mark: u64,
    /// What had reached the daemon by then. A fork of the point must be cut there; the memory is not asked.
    heard: Heard,
    /// The operation its thread was waiting for, what it left to the host, and the session it had sent it in.
    in_flight: Option<(u128, u64, Op, Fill)>,
}

/// One machine: its daemon, calling over a proxy that loses messages and at times takes a point
/// while an operation is on its way there or its answer on its way back, or inside the first hello
/// of a memory that was never told who it is.
struct Machine {
    n: u8,
    /// Each start of a daemon is a run of its own, a second start from one point too.
    run: usize,
    client: Arc<Client>,
    mark: Arc<AtomicU64>,
    heard: Arc<Mutex<Heard>>,
    caught: Arc<Mutex<Vec<Point>>>,
    _through: Door,
}

impl Machine {
    /// Starts a daemon in machine `n`, with the memory of a point or with none.
    fn start(host: SocketAddr, n: u8, seed: u64, from: Option<&Point>) -> Self {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        let mark = Arc::new(AtomicU64::new(from.map_or(0, |point| point.mark + 1)));
        let heard = Arc::new(Mutex::new(from.and_then(|point| point.heard)));
        let caught: Arc<Mutex<Vec<Point>>> = Arc::default();
        let daemon: Arc<OnceLock<Weak<Client>>> = Arc::default();
        let dice = Arc::new(Mutex::new(Dice(seed | 1)));
        // The operation whose answer was lost last, and whether the one on its way is that one, sent again.
        // By then its daemon has said hello anew and seen the version at which it was done, and does not know
        // that it was. A point from there is the rare one, so it is taken more often.
        let lost: Arc<Mutex<(Option<u64>, bool)>> = Arc::default();
        let catch = {
            let (mark, heard, caught, daemon, dice, lost) =
                (Arc::clone(&mark), Arc::clone(&heard), Arc::clone(&caught), Arc::clone(&daemon), Arc::clone(&dice), Arc::clone(&lost));
            move |question: &Question, session: Option<u128>| {
                let in_flight = match question {
                    Question::Commit { counter, op, fill } => {
                        let odds = if lost.lock().unwrap().1 { 2 } else { 16 };
                        if dice.lock().unwrap().roll(odds) != 0 {
                            return;
                        }
                        Some((session.expect("an operation on a connection without a hello"), *counter, op.clone(), *fill))
                    }
                    // A memory that was never told who it is: copies of it have no past.
                    Question::Hello { .. } if heard.lock().unwrap().is_none() => {
                        if dice.lock().unwrap().roll(3) != 0 {
                            return;
                        }
                        None
                    }
                    _ => return,
                };
                let Some(client) = daemon.get().and_then(Weak::upgrade) else { return };
                let heard = *heard.lock().unwrap();
                caught.lock().unwrap().push(point(n, &client, &mark, heard, in_flight));
            }
        };
        let catch_after = catch.clone();
        let fate = move |ask: &fools_proto::wire::Ask, session: Option<u128>| {
            let sent = match &ask.body {
                Question::Commit { counter, .. } => Some(*counter),
                _ => None,
            };
            if sent.is_some() {
                let mut lost = lost.lock().unwrap();
                *lost = (None, lost.0 == sent);
            }
            catch(&ask.body, session);
            let roll = dice.lock().unwrap().roll(24);
            let fate = [Fate::LoseQuestion, Fate::LoseAnswer].get(roll as usize).copied().unwrap_or(Fate::Pass);
            if fate == Fate::LoseAnswer && sent.is_some() {
                lost.lock().unwrap().0 = sent;
            }
            fate
        };
        let answered = {
            let heard = Arc::clone(&heard);
            move |ask: &fools_proto::wire::Ask, answer: &Answer, session: Option<u128>, fate: Fate| {
                // A point taken now has not had this answer.
                catch_after(&ask.body, session);
                if fate != Fate::LoseAnswer {
                    hear(&mut heard.lock().unwrap(), answer);
                }
            }
        };
        let through = proxy::start_knowing(host, fate, answered);
        let client = Arc::new(match from {
            None => client(through.at, n, Duration::from_secs(20), Arc::clone(&mark)),
            Some(point) => {
                let options = Options { host: through.at, local: Some(address(n)), patience: Duration::from_secs(20) };
                let sequence = Arc::clone(&mark);
                point.memory.carried_on(options, move || sequence.load(Ordering::SeqCst), Arc::new(Events::default()))
            }
        });
        assert!(daemon.set(Arc::downgrade(&client)).is_ok());
        Self { n, run: RUNS.fetch_add(1, Ordering::SeqCst), client, mark, heard, caught, _through: through }
    }

    fn point(&self) -> Point {
        point(self.n, &self.client, &self.mark, *self.heard.lock().unwrap(), None)
    }
}

fn point(n: u8, client: &Client, mark: &AtomicU64, heard: Heard, in_flight: Option<(u128, u64, Op, Fill)>) -> Point {
    let nowhere = Options { host: SocketAddr::from(([127, 0, 0, 1], 1)), local: None, patience: Duration::ZERO };
    let mark = mark.load(Ordering::SeqCst);
    Point { n, memory: client.carried_on(nowhere, move || mark, Arc::new(Events::default())), mark, heard, in_flight }
}

/// What a client was told of an operation of its, with what it left to the host.
type Said = ((Op, Fill), Result<(u64, OpResult), Fault>);

/// An append: a write that the host puts where its file ends.
const END: Fill = Fill { atime: false, mtime: false, end: true };

/// The operation as the host fills it in, where its file is `size` bytes long just before it.
fn filled(op: &Op, fill: Fill, size: u64) -> Op {
    match op {
        Op::Write { ino, data, .. } if fill.end => Op::Write { ino: *ino, offset: size, data: data.clone() },
        other => other.clone(),
    }
}

/// What the clients were told and where each machine must be.
#[derive(Default)]
struct Book {
    /// By branch, session and counter.
    told: HashMap<(BranchId, u128, u64), Said>,
    /// The branch of each machine, and where it must have been cut.
    places: HashMap<u8, (BranchId, Option<Version>)>,
    /// The run that began operations in each session: one run, one memory, and none other.
    owners: HashMap<u128, usize>,
    /// How many forks had an operation in flight, and how many of these had seen it unknowingly. A fork that
    /// is started a second time from its point is counted once.
    in_flight: usize,
    inherited: usize,
    /// How many of the operations in flight were appends.
    appends: usize,
}

impl Book {
    /// Lets a machine do an operation, a new one or one that was in flight in a session, and notes what it was told.
    /// Returns whether it was one in flight that the machine's branch had from before its cut.
    fn does(book: &Mutex<Self>, machine: &Machine, in_flight: Option<(u128, u64)>, op: Op, fill: Fill) -> bool {
        let client = &machine.client;
        let counter = in_flight.map(|(_, counter)| counter);
        let done = match (in_flight, &op) {
            (Some((session, counter)), _) => client.commit_as(session, counter, op.clone(), fill),
            (None, Op::Write { ino, data, .. }) if fill == END => client.append(*ino, data),
            (None, _) => client.commit(op.clone()),
        };
        assert!(!matches!(done, Err(Fault::GaveUp(_) | Fault::Refused(_))), "{op:?}: {done:?}");
        let mut book = book.lock().unwrap();
        let place = book.places[&machine.n];
        assert_eq!((attached(client).branch, attached(client).origin), place, "machine {}", machine.n);
        let inherited = matches!((counter, &done, place), (Some(_), Ok(done), (_, Some(cut))) if done.seq <= cut.seq);
        assert_eq!(client.collisions(), 0, "machine {}", machine.n);
        // What it began itself is in its own session, which it has by now: no machine here has more than one thread
        // at a time. One that was under way at the capture is under its own number; the copy may have begun more since.
        let id = (place.0, in_flight.map_or_else(|| own(client), |(session, _)| session), counter.unwrap_or_else(|| client.counter()));
        assert!(counter.is_none_or(|counter| counter <= client.counter()));
        if in_flight.is_none() {
            let owner = *book.owners.entry(id.1).or_insert(machine.run);
            assert_eq!(owner, machine.run, "machine {}: session {:032x} is another run's as well", machine.n, id.1);
        }
        let said = ((op, fill), done.map(|done| (done.seq, done.result)));
        match book.told.entry(id) {
            Entry::Vacant(free) => {
                free.insert(said);
            }
            // A machine started a second time from its point sends again what was under way there, under its number:
            // the same operation, done once. Unless it was refused the first time, which leaves no trace.
            Entry::Occupied(mut before) if in_flight.is_some() && before.get().0 == said.0 => {
                if before.get().1.is_ok() {
                    assert_eq!(before.get(), &said, "machine {}: {id:?} again", machine.n);
                } else {
                    *before.get_mut() = said;
                }
            }
            Entry::Occupied(before) => panic!("{id:?} was used twice: {:?}, then {said:?}", before.get()),
        }
        inherited
    }

    /// Starts machine `n` from a point, and lets its thread go on that was waiting for an answer. If the
    /// machine was started from that point before, its first run has been stopped.
    fn forks(book: &Mutex<Self>, host: SocketAddr, n: u8, seed: u64, from: &Point) -> Machine {
        let machine = Machine::start(host, n, seed, Some(from));
        // Where its proxy says the memory was. What it was never told it cannot say, and then it has no past.
        let cut = from.heard.map(|(branch, seq)| Version { branch, seq });
        // Tries that lose their answer must find the same branch.
        let greeted = machine.client.greet(Duration::from_secs(20)).0.unwrap();
        assert_eq!(greeted.who.id, format!("mch_{n}"));
        assert_eq!(greeted.origin, cut, "machine {n} of {}", from.n);
        assert!(cut.is_some() || greeted.branch == MAIN, "machine {n} of {}, which was never told who it is", from.n);
        let first = {
            let mut book = book.lock().unwrap();
            // A second run goes on on the first one's branch.
            let place = (greeted.branch, greeted.origin);
            let before = book.places.insert(n, place);
            assert!(before.is_none_or(|before| before == place), "machine {n} again: {before:?}, now {place:?}");
            before.is_none()
        };
        if let Some((session, counter, op, fill)) = &from.in_flight {
            // At times another thread of the copy appends to the file first, and the append under way lands
            // further on in the fork than in the parent: one operation all the same.
            if let (Op::Write { ino, .. }, true) = (op, *fill == END && seed.is_multiple_of(2)) {
                Self::does(book, &machine, None, Op::Write { ino: *ino, offset: 0, data: b"first".to_vec().into() }, END);
            }
            let inherited = Self::does(book, &machine, Some((*session, *counter)), op.clone(), *fill);
            // A second run sends the same operation again: one fork, one operation in flight.
            if first {
                let mut book = book.lock().unwrap();
                book.in_flight += 1;
                book.inherited += usize::from(inherited);
                book.appends += usize::from(*fill == END);
            }
        }
        machine
    }

    /// Checks every branch's log against everything the clients were told. Returns how many appends
    /// are on more than one branch at offsets that differ: one operation, under way at a capture, which
    /// the host put where each branch's file ended.
    fn check(&self, host: &Host) -> usize {
        let branches = host.branches();
        // What `fools-host check` says of a copy of a log, which knows nothing of the clients.
        let recount = host.recount();
        // It also tells of the branch that holds the volume's name.
        assert_eq!((recount.branches.len(), recount.volume), (branches.len() + 1, Some(host.volume().id())));
        assert_eq!(recount.commits, branches.iter().map(|branch| branch.tip - branch.parent.map_or(0, |cut| cut.seq)).sum::<u64>());
        // What a fork has in sessions from before its cut is what was under way at its capture: no more
        // than the forks that had an operation under way, and in each fork at most the one its thread sent again.
        assert_eq!(recount.forks.len(), branches.len() - 1);
        assert!(recount.forks.iter().all(|fork| fork.carried <= 1), "{:?}", recount.forks);
        assert!(recount.forks.iter().map(|fork| fork.carried).sum::<u64>() <= self.in_flight as u64, "{:?}", recount.forks);
        let mut found = HashSet::new();
        // Where each append landed, on each branch that has it above its cut.
        let mut landed: HashMap<(u128, u64), HashSet<u64>> = HashMap::new();
        for branch in &branches {
            let place = (branch.id, branch.parent);
            match &branch.key {
                None => assert_eq!(place, (MAIN, None)),
                Some(key) => assert_eq!(place, self.places[&key.strip_prefix("mch_").unwrap().parse().unwrap()], "{key}"),
            }
            let history = host.history_of(branch.id);
            let cut = branch.parent.map_or(0, |cut| cut.seq) as usize;
            if let Some(parent) = branch.parent {
                assert_eq!(history[..cut], host.history_of(parent.branch)[..cut], "{branch:?} does not share its parent's history");
            }
            let mut replay = MemStore::new();
            for (seq, record) in (1..).zip(&history) {
                assert_eq!(record.seq, seq);
                // Where a file ends just before the record, for an append.
                let size = |ino| replay.getattr(Version { branch: MAIN, seq: seq - 1 }, ino).map_or(0, |attr| attr.size);
                let told = self.told.get(&(branch.id, record.id.session, record.id.counter));
                let asked = told.map(|((op, fill), _)| match op {
                    Op::Write { ino, .. } => filled(op, *fill, size(*ino)),
                    other => other.clone(),
                });
                let request = Request { branch: MAIN, id: record.id, time_ns: record.time_ns, op: record.op.clone() };
                let again = replay.commit(request).unwrap();
                assert_eq!((again.seq, again.result, again.duplicate), (record.seq, record.result, false), "{branch:?}: {:?}", record.id);
                if let (Some(((_, fill), said)), Some(op)) = (told, &asked) {
                    assert_eq!((op, said), (&record.op, &Ok((record.seq, record.result))), "{branch:?}: {:?}", record.id);
                    found.insert((branch.id, record.id.session, record.id.counter));
                    if let (Op::Write { offset, .. }, true) = (&record.op, *fill == END) {
                        landed.entry((record.id.session, record.id.counter)).or_default().insert(*offset);
                    }
                }
                assert!(told.is_some() || seq <= cut as u64, "nobody asked for {record:?} on {branch:?}");
            }
        }
        // And nothing a client was told is missing, nor anything it was refused there.
        for (id, (op, said)) in &self.told {
            assert_eq!(found.contains(id), said.is_ok(), "{id:?} {op:?}: {said:?}");
        }
        assert_eq!(branches.len() - 1, self.places.values().filter(|(_, cut)| cut.is_some()).count());
        landed.values().filter(|offsets| offsets.len() > 1).count()
    }

    /// The most forks in a row, each of the one before.
    fn depth(&self) -> usize {
        let parents: HashMap<BranchId, BranchId> = self.places.values().filter_map(|(branch, cut)| Some((*branch, cut.as_ref()?.branch))).collect();
        let depth = |branch| std::iter::successors(Some(branch), |branch| parents.get(branch).copied()).count() - 1;
        parents.keys().map(|branch| depth(*branch)).max().unwrap_or(0)
    }
}

/// What a run came to, to see that it was not too tame and that a seed gives the same again.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Tale {
    forks: usize,
    /// Forks of a memory that was never told who it is.
    untold: usize,
    /// Machines started a second time from their point.
    again: usize,
    depth: usize,
    in_flight: usize,
    inherited: usize,
    appends: usize,
    /// Appends that are on more than one branch, at offsets that differ.
    apart: usize,
    restarts: usize,
    wakes: usize,
    crashes: usize,
    committed: Vec<Vec<(Op, OpResult)>>,
}

/// Any operation, or now and then an append to a file of the root, which the host puts where the file ends.
fn any_question(client: &Client, dice: &mut Dice) -> (Op, Fill) {
    if dice.roll(4) != 0 {
        return (any_op(client, dice), Fill::default());
    }
    let name = ["a", "b", "c", "d"][dice.roll(4) as usize];
    let ino = client.lookup(ROOT_INO, name.as_bytes()).map_or(ROOT_INO, |attr| attr.ino);
    (Op::Write { ino, offset: 0, data: vec![dice.roll(256) as u8; 1 + dice.roll(3000) as usize].into() }, END)
}

/// One thing after another, so that the seed alone decides what happens.
fn story(seed: u64, steps: usize) -> Tale {
    // Shown only if the test fails.
    println!("seed {seed}");
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut host = Host::start("story");
    let book = Mutex::new(Book::default());
    let mut machines: Vec<Machine> = Vec::new();
    // The point each machine was started from, if it was.
    let mut origins: Vec<Option<Arc<Point>>> = Vec::new();
    for n in 2..5 {
        machines.push(Machine::start(host.at, n, dice.roll(u64::MAX), None));
        origins.push(None);
        book.lock().unwrap().places.insert(n, (MAIN, None));
    }
    let mut points: Vec<Arc<Point>> = Vec::new();
    let mut tale = Tale::default();
    for _ in 0..steps {
        let one = dice.roll(machines.len() as u64) as usize;
        let machine = &machines[one];
        match dice.roll(100) {
            0..=6 if !points.is_empty() && machines.len() < 40 => {
                let from = Arc::clone(&points[dice.roll(points.len() as u64) as usize]);
                let n = machines.len() as u8 + 2;
                machines.push(Book::forks(&book, host.at, n, dice.roll(u64::MAX), &from));
                tale.forks += 1;
                tale.untold += usize::from(from.heard.is_none());
                origins.push(Some(from));
            }
            // virtax starts a machine from its point once more when the first start failed late. The first run is
            // stopped by then, and the second has its memory, its machine id and its sequence.
            25..=27 if origins[one].is_some() => {
                let (from, n) = (origins[one].clone().unwrap(), machine.n);
                let first = machines.remove(one);
                let session = first.client.session();
                drop(first);
                machines.insert(one, Book::forks(&book, host.at, n, dice.roll(u64::MAX), &from));
                assert_ne!(machines[one].client.session(), session, "machine {n} started again");
                tale.again += 1;
            }
            7..=9 => {
                machine.client.greet(Duration::from_secs(20)).0.unwrap();
                points.push(Arc::new(machine.point()));
            }
            10..=12 => points.push(Arc::new(machine.point())),
            13..=15 => {
                machine.mark.fetch_add(1, Ordering::SeqCst);
                tale.wakes += 1;
            }
            16..=17 => {
                machines[one] = Machine::start(host.at, machine.n, dice.roll(u64::MAX), None);
                tale.crashes += 1;
            }
            18..=19 => {
                host.stop();
                host.resume();
                tale.restarts += 1;
            }
            20..=24 => {
                let listed = names(&machine.client, ROOT_INO);
                let branch = book.lock().unwrap().places[&machine.n].0;
                let there = host.look(|store| store.readdir(Version { branch, seq: store.tip(branch).unwrap() }, ROOT_INO).unwrap());
                assert_eq!(listed, there.iter().map(|entry| String::from_utf8_lossy(&entry.name).into_owned()).collect::<Vec<_>>());
            }
            _ => {
                let (op, fill) = any_question(&machine.client, &mut dice);
                Book::does(&book, machine, None, op, fill);
            }
        }
        for machine in &machines {
            points.extend(machine.caught.lock().unwrap().drain(..).map(Arc::new));
        }
        let old = points.len().saturating_sub(10);
        points.drain(..old);
    }
    let book = book.into_inner().unwrap();
    let apart = book.check(&host);
    tale.committed =
        (host.branches().iter()).map(|branch| host.history_of(branch.id).into_iter().map(|record| (record.op, record.result)).collect()).collect();
    Tale { depth: book.depth(), in_flight: book.in_flight, inherited: book.inherited, appends: book.appends, apart, ..tale }
}

/// `FOOLS_SEED` runs one seed, `FOOLS_SEEDS` that many from 1 on; without either, eight.
#[test]
fn every_branch_tells_what_its_clients_were_told() {
    let number = |name| std::env::var(name).ok().map(|text| text.parse::<u64>().unwrap());
    let seeds: Vec<u64> = number("FOOLS_SEED").map_or_else(|| (1..=number("FOOLS_SEEDS").unwrap_or(8)).collect(), |seed| vec![seed]);
    let mut tales = Vec::new();
    for some in seeds.chunks(8) {
        let running: Vec<_> = some.iter().map(|&seed| (seed, std::thread::spawn(move || story(seed, 400)))).collect();
        for (seed, run) in running {
            tales.push(run.join().unwrap_or_else(|_| panic!("seed {seed} FAILED; again with FOOLS_SEED={seed}")));
        }
    }
    let sum = |of: fn(&Tale) -> usize| tales.iter().map(of).sum::<usize>();
    let (forks, untold, again) = (sum(|tale| tale.forks), sum(|tale| tale.untold), sum(|tale| tale.again));
    let (in_flight, inherited) = (sum(|tale| tale.in_flight), sum(|tale| tale.inherited));
    let (appends, apart) = (sum(|tale| tale.appends), sum(|tale| tale.apart));
    let (restarts, wakes, crashes) = (sum(|tale| tale.restarts), sum(|tale| tale.wakes), sum(|tale| tale.crashes));
    let depth = tales.iter().map(|tale| tale.depth).max().unwrap();
    let said = format!(
        "{forks} forks, {untold} of a memory never told who it is, {again} started again from their point, {in_flight} with an operation \
         in flight, {inherited} of these seen unknowingly, {appends} of them appends; {apart} appends on more than one branch at offsets that differ; \
         up to {depth} forks in a row; {restarts} restarts, {wakes} wakes, {crashes} crashes"
    );
    eprintln!("{} runs: {said}", tales.len());
    let few = forks < 80 || untold < 10 || again < 20 || in_flight < 30 || appends < 10 || apart < 3 || inherited < 3 || depth < 3;
    let tame = tales.len() >= 8 && (few || restarts < 20 || wakes < 20 || crashes < 10);
    assert!(!tame, "too tame: {said}");
}

#[test]
fn a_seed_gives_the_same_story_again() {
    assert_eq!(story(77, 150), story(77, 150));
}

/// The same at the same time: parents, forks and restarts in each other's way.
#[test]
fn branches_hold_also_when_all_happens_at_once() {
    let mut host = Host::start("at-once");
    let book = Arc::new(Mutex::new(Book::default()));
    let (next, ended) = (Arc::new(AtomicU8::new(5)), Arc::new(AtomicBool::new(false)));

    fn live(machine: Machine, mut dice: Dice, host: SocketAddr, book: Arc<Mutex<Book>>, next: Arc<AtomicU8>, ended: Arc<AtomicBool>) {
        let mut children = Vec::new();
        while !ended.load(Ordering::SeqCst) {
            let (op, fill) = any_question(&machine.client, &mut dice);
            Book::does(&book, &machine, None, op, fill);
            if dice.roll(16) == 0 {
                let point = machine.point();
                machine.caught.lock().unwrap().push(point);
            }
            let caught = std::mem::take(&mut *machine.caught.lock().unwrap());
            for point in caught {
                let n = next.fetch_add(1, Ordering::SeqCst);
                if n >= 60 {
                    next.store(60, Ordering::SeqCst);
                    break;
                }
                let (dice, book, next, ended) = (Dice(dice.roll(u64::MAX) | 1), Arc::clone(&book), Arc::clone(&next), Arc::clone(&ended));
                children.push(std::thread::spawn(move || {
                    let machine = Book::forks(&book, host, n, dice.0, &point);
                    live(machine, dice, host, book, next, ended);
                }));
            }
        }
        children.into_iter().for_each(|child| child.join().unwrap());
    }

    let lives: Vec<_> = (2..5u8)
        .map(|n| {
            book.lock().unwrap().places.insert(n, (MAIN, None));
            let machine = Machine::start(host.at, n, 0xA0 + u64::from(n), None);
            let (host, book, next, ended) = (host.at, Arc::clone(&book), Arc::clone(&next), Arc::clone(&ended));
            std::thread::spawn(move || live(machine, Dice(0xB0 + u64::from(n)), host, book, next, ended))
        })
        .collect();
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(500));
        host.stop();
        host.resume();
    }
    std::thread::sleep(Duration::from_millis(500));
    ended.store(true, Ordering::SeqCst);
    lives.into_iter().for_each(|life| life.join().unwrap());
    let book = book.lock().unwrap();
    book.check(&host);
    eprintln!("{} branches, {} in a row, {} operations in flight", host.branches().len(), book.depth(), book.in_flight);
    assert!(host.branches().len() > 20 && book.in_flight > 5, "too tame a run");
}
