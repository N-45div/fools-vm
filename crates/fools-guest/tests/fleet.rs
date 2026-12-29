//! Fleets: machines captured one by one while their branch is held still, whose copies
//! go on together on one new branch, a universe, cut at the version it was held at.
//! Through the real daemon client and the real host service.
//!
//! As in `fork.rs` no machine is captured: a copy is `Client::carried_on`, at the address
//! of another machine and with another `sequence`, and a thread that waited for an answer
//! at the capture is `Client::commit_as` in the copy, with the session it had sent in. The
//! hold is asked for as `fools-guest cut` asks for it: by a program in a machine, on a
//! connection of its own, with `Question::Hold` in the hello's place. The hook before each
//! capture is what `service.rs` does: it forgets the cut, then says hello within its time.

mod common;
#[path = "common/play.rs"]
mod play;
#[path = "common/proxy.rs"]
mod proxy;

use common::{address, client, fork, Host};
use fools_guest::client::{Client, Done, Fault, Options};
use fools_guest::events::Events;
use fools_host::fleet::{Member, Universe};
use fools_proto::wire::{Attached, Cut, Fill, Question, Reply};
use fools_store::{BranchId, Ino, Op, OpId, Record, Seq, Version, ROOT_INO};
use play::{create, names, Raw, LONG};
use proxy::Fate;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAIN: BranchId = BranchId::MAIN;

/// How long the hook before a capture asks the host for, as in `service.rs`.
const IN_A_HOOK: Duration = Duration::from_secs(2);

/// What an append leaves to the host: the file's end.
const END: Fill = Fill { atime: false, mtime: false, end: true };

/// The append that is under way in a machine as it is captured.
const UNDER_WAY: &[u8] = b"a, under way\n";

/// How long the hold lasts in the test where it runs out before the captures are done.
const RUNS_OUT: u32 = 1000;

/// A hold, asked for as `fools-guest cut` asks: by a program in a machine, on a connection of its own.
struct Hold {
    raw: Raw,
    /// The version the branch is held at, and the hold's token.
    cut: Cut,
    branch: BranchId,
}

/// Holds still the branch that machine `n`'s daemon is on, for the captures of `machines`, for at most `for_ms`.
fn hold_still(host: &Host, n: u8, machines: &[&str], for_ms: u32) -> Hold {
    let mut raw = Raw::open(host, n);
    let word = raw.knock(0).unwrap();
    let machines: Vec<String> = machines.iter().map(|id| id.to_string()).collect();
    let answer = raw.ask(0, Question::Hold { word, machines, for_ms }).unwrap();
    let Ok(Reply::Held { token, branch }) = answer.body else { panic!("the hold was answered {:?}", answer.body) };
    Hold { raw, cut: Cut { token, at: answer.seq }, branch }
}

impl Hold {
    /// Releases it. Gives whether it was intact until then, and which of the machines were told of the cut.
    fn release(mut self) -> (bool, Vec<String>) {
        match self.raw.ask(0, Question::Release).unwrap().body {
            Ok(Reply::Released { intact, told }) => (intact, told),
            other => panic!("the release was answered {other:?}"),
        }
    }
}

/// The daemon in machine `n`, and its events: there an operation says that it waits for a hold to end.
fn daemon(host: &Host, n: u8) -> (Client, Arc<Events>) {
    let events = Arc::new(Events::default());
    let options = Options { host: host.at, local: Some(address(n)), patience: Duration::from_secs(20) };
    (Client::new(options, || 0, Arc::clone(&events)), events)
}

/// How many of a daemon's operations were told that their branch is held still.
fn waited(events: &Events) -> usize {
    // `mono wall what detail`, see `events.rs`.
    events.text().lines().filter(|line| line.split(' ').nth(2) == Some("held")).count()
}

/// Returns once more than `before` of a daemon's operations were told that their branch is held:
/// the last of them is waiting now, and asks again every 25 ms until the hold ends.
fn until_held(events: &Events, before: usize) {
    let begun = Instant::now();
    while waited(events) <= before {
        assert!(begun.elapsed() < LONG, "no operation of the daemon was told that its branch is held");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// What the daemon does in the hook before its machine is captured, see `service.rs`: it forgets any cut
/// it was told, and says hello on a new connection within the hook's time. Gives the cut that hello was
/// told of, which the memory now keeps.
fn before_capture(client: &Client) -> Option<Cut> {
    client.forget_held();
    let begun = Instant::now();
    let (greeted, tries) = client.greet(IN_A_HOOK);
    let greeted = greeted.unwrap_or_else(|fault| panic!("the hook's hello failed after {tries} tries: {fault:?}"));
    assert!(begun.elapsed() < IN_A_HOOK, "the hook's hello took {:?}", begun.elapsed());
    assert_eq!(client.held(), greeted.held);
    greeted.held
}

/// Where the host put a daemon.
fn attached(client: &Client) -> Attached {
    client.greeted().expect("no hello was answered").expect("refused")
}

/// The session a daemon begins its operations in.
fn own(client: &Client) -> u128 {
    client.session().expect("the host has given it no session")
}

fn at(branch: BranchId, seq: Seq) -> Option<Version> {
    Some(Version { branch, seq })
}

fn times(history: &[Record], session: u128, counter: u64) -> usize {
    history.iter().filter(|record| record.id == OpId { session, counter }).count()
}

/// A file's text, as a daemon reads it.
fn text(client: &Client, ino: Ino) -> String {
    String::from_utf8(client.read(ino, 0, 4096).unwrap().to_vec()).unwrap()
}

/// The keys of the volume's branches, but the one that holds its name, in order: `None` is the main branch's.
fn keys(host: &Host) -> Vec<Option<String>> {
    sorted(host.branches().into_iter().map(|branch| branch.key).collect())
}

fn sorted(mut keys: Vec<Option<String>>) -> Vec<Option<String>> {
    keys.sort();
    keys
}

/// The key of the branch of the `n`th universe of the fleet held at `cut`.
fn fleet_key(cut: Cut, n: u32) -> Option<String> {
    Some(Universe { token: cut.token, n }.key())
}

/// The key of the mark that says `machine`, a copy of `parent`'s memory, is in that universe.
fn member_key(cut: Cut, n: u32, parent: &str, machine: &str) -> Option<String> {
    Some(Member { universe: Universe { token: cut.token, n }, parent: parent.into(), machine: machine.into() }.key())
}

/// Three machines on the main branch, two of them a fleet. While the hold lasts every write waits, the
/// bystander's too, and none fails; the hook's hello before each capture is answered within its time, the
/// fleet's with the cut, and reads go on. Copies of the two, started after the release, go on together on
/// one new branch cut where the branch was held: each sees what the other writes, neither sees what the
/// main branch got after the cut, nor does the main branch see what they write.
#[test]
fn the_copies_of_a_fleet_go_on_together_on_one_branch_cut_where_it_was_held() {
    let host = Host::start("fleet");
    let [(a, a_said), (b, b_said), (c, c_said)] = [2, 3, 4].map(|n| daemon(&host, n));
    for (client, name) in [(&a, "a's"), (&b, "b's"), (&c, "c's")] {
        client.commit(create(name)).unwrap();
    }
    let hold = hold_still(&host, 2, &["mch_2", "mch_3"], 20_000);
    let cut = hold.cut;
    assert_eq!((cut.at, hold.branch), (3, MAIN));
    let waiting = [(&a, &*a_said, "a's during"), (&b, &*b_said, "b's during"), (&c, &*c_said, "c's during")];
    let ((a5, b6), written) = std::thread::scope(|scope| {
        let writers: Vec<_> = waiting
            .into_iter()
            .map(|(client, said, name)| {
                let writer = scope.spawn(move || client.commit(create(name)));
                until_held(said, 0);
                writer
            })
            .collect();
        // The hooks before the fleet's two captures, each told the cut; and a bystander's, told none.
        for client in [&a, &b] {
            assert_eq!(before_capture(client), Some(cut));
            assert_eq!(client.seen(), cut.at);
        }
        assert_eq!(before_capture(&c), None);
        assert_eq!(names(&c, ROOT_INO), ["a's", "b's", "c's"]);
        // The captures: each memory as it is now, to be started in machines 5 and 6.
        let copies = (fork(&a, host.at, 5, 1), fork(&b, host.at, 6, 1));
        assert_eq!(host.history().len() as Seq, cut.at, "something was committed on the held branch");
        assert!(writers.iter().all(|writer| !writer.is_finished()), "a write did not wait for the hold to end");
        assert_eq!(hold.release(), (true, vec!["mch_2".to_owned(), "mch_3".into()]));
        let written: Vec<Done> = writers.into_iter().map(|writer| writer.join().unwrap().unwrap()).collect();
        (copies, written)
    });
    assert!(written.iter().all(|done| done.seq > cut.at && !done.duplicate), "{written:?}");
    assert_eq!(host.history().len(), 6);

    // The points are started.
    a5.commit(create("of a5")).unwrap();
    b6.commit(create("of b6")).unwrap();
    let (one, other) = (attached(&a5), attached(&b6));
    assert_eq!((one.who.id.as_str(), other.who.id.as_str()), ("mch_5", "mch_6"));
    assert_eq!((one.branch, one.origin, one.held), (other.branch, at(MAIN, cut.at), None));
    assert_eq!(other.origin, one.origin);
    assert_ne!(one.branch, MAIN);
    for copy in [&a5, &b6] {
        assert_eq!(names(copy, ROOT_INO), ["a's", "b's", "c's", "of a5", "of b6"]);
    }
    assert_eq!(names(&c, ROOT_INO), ["a's", "a's during", "b's", "b's during", "c's", "c's during"]);
    let expected = vec![None, fleet_key(cut, 0), member_key(cut, 0, "mch_2", "mch_5"), member_key(cut, 0, "mch_3", "mch_6")];
    assert_eq!(keys(&host), sorted(expected));
    host.recount();
}

/// Two machines on the main branch, captured as a fleet with an append of the first under way.
struct Captured {
    host: Host,
    /// The daemons of the two, which go on on the main branch.
    a: Client,
    b: Client,
    /// The file both append to.
    log: Ino,
    cut: Cut,
    /// The session and the number of the append that was under way in `a` at its capture.
    under_way: (u128, u64),
    /// Copies of a's memory and of b's, all made at the captures: to be started in machines 5 and 6, 7 and 8, and so on.
    copies: Vec<(Client, Client)>,
}

/// Two machines that appended to one file are captured as one fleet while an append of the first waits for
/// the hold to end, and `starts` copies of each memory are made at the captures. Gives them once the hold is
/// released and the append under way is done on the main branch, once.
fn captured_with_an_append_under_way(tag: &str, starts: u8) -> Captured {
    let host = Host::start(tag);
    let ((a, said), b) = (daemon(&host, 2), host.client(3));
    let log = a.create(ROOT_INO, b"log", 0o644).unwrap().ino;
    a.append(log, b"a, before\n").unwrap();
    b.append(log, b"b, before\n").unwrap();
    let hold = hold_still(&host, 2, &["mch_2", "mch_3"], 20_000);
    let cut = hold.cut;
    assert_eq!(cut.at, 3);
    let under_way = (own(&a), a.counter() + 1);
    let copies = std::thread::scope(|scope| {
        let (a, b) = (&a, &b);
        let thread = scope.spawn(move || a.append(log, UNDER_WAY));
        until_held(&said, 0);
        for client in [a, b] {
            assert_eq!(before_capture(client), Some(cut));
        }
        let copies: Vec<_> = (0..starts).map(|k| (fork(a, host.at, 5 + 2 * k, 1), fork(b, host.at, 6 + 2 * k, 1))).collect();
        // Each copy was made with the append under way: its number was taken, and it was not done.
        assert!(copies.iter().all(|(copy, _)| copy.counter() == under_way.1), "the append was not under way at the capture");
        assert_eq!((thread.is_finished(), host.history().len() as Seq), (false, cut.at));
        assert_eq!(hold.release(), (true, vec!["mch_2".to_owned(), "mch_3".into()]));
        let done = thread.join().unwrap().unwrap();
        assert_eq!((done.seq, done.duplicate), (cut.at + 1, false));
        copies
    });
    Captured { host, a, b, log, cut, under_way, copies }
}

/// An append under way at the capture: its thread waited on the hold in the machine and goes on in the copy,
/// which sends it again under its number. It is done once in the universe, also when sent once more, and once
/// on the main branch; each side's file has it once, with what was there before the cut and nothing of the
/// other side's after it.
#[test]
fn an_append_under_way_at_the_capture_is_done_once_with_the_fleet_and_once_on_the_main_branch() {
    let captured = captured_with_an_append_under_way("fleet-under-way", 1);
    let Captured { host, a, b, log, cut, under_way: (session, counter), mut copies } = captured;
    let (a5, b6) = copies.pop().unwrap();
    // The thread in the copy finds its connection gone, and sends the append again under its number.
    let under_way = Op::Write { ino: log, offset: 0, data: UNDER_WAY.into() };
    let again = a5.commit_as(session, counter, under_way.clone(), END).unwrap();
    assert_eq!((again.seq, again.duplicate), (cut.at + 1, false));
    // Once more, as after an answer that was lost: the universe knows it.
    let once_more = a5.commit_as(session, counter, under_way, END).unwrap();
    assert_eq!((once_more.seq, once_more.duplicate), (again.seq, true));
    b6.append(log, b"b6\n").unwrap();
    b.append(log, b"b, after\n").unwrap();
    let universe = attached(&a5).branch;
    assert_eq!((attached(&b6).branch, attached(&a5).origin, attached(&b6).origin), (universe, at(MAIN, cut.at), at(MAIN, cut.at)));
    assert_ne!(universe, MAIN);
    assert_eq!(text(&b6, log), "a, before\nb, before\na, under way\nb6\n");
    assert_eq!(text(&a, log), "a, before\nb, before\na, under way\nb, after\n");
    for history in [host.history(), host.history_of(universe)] {
        assert_eq!(times(&history, session, counter), 1);
    }
    let expected = vec![None, fleet_key(cut, 0), member_key(cut, 0, "mch_2", "mch_5"), member_key(cut, 0, "mch_3", "mch_6")];
    assert_eq!(keys(&host), sorted(expected));
    host.recount();
}

/// The same two points started a second time, in two more machines: a universe has one copy of each memory
/// at most, so the second copies go on together in a second universe, cut where the first was. The append
/// that was under way is done once in each, and neither universe sees what the other's copies write.
#[test]
fn a_second_start_of_a_fleets_points_is_a_universe_of_its_own() {
    let captured = captured_with_an_append_under_way("fleet-twice", 2);
    let Captured { host, a, log, cut, under_way: (session, counter), copies, .. } = captured;
    let mut universes = Vec::new();
    for (start, (copy_of_a, copy_of_b)) in copies.iter().enumerate() {
        let under_way = Op::Write { ino: log, offset: 0, data: UNDER_WAY.into() };
        let again = copy_of_a.commit_as(session, counter, under_way, END).unwrap();
        assert_eq!((again.seq, again.duplicate), (cut.at + 1, false), "start {start}");
        copy_of_b.append(log, format!("b, start {start}\n").as_bytes()).unwrap();
        let (one, other) = (attached(copy_of_a), attached(copy_of_b));
        assert_eq!((one.branch, one.origin), (other.branch, at(MAIN, cut.at)), "start {start}");
        assert_eq!(other.origin, one.origin, "start {start}");
        universes.push(one.branch);
    }
    assert!(universes[0] != universes[1] && !universes.contains(&MAIN), "{universes:?}");
    for (start, (copy_of_a, _)) in copies.iter().enumerate() {
        assert_eq!(text(copy_of_a, log), format!("a, before\nb, before\na, under way\nb, start {start}\n"), "start {start}");
        assert_eq!(times(&host.history_of(universes[start]), session, counter), 1, "start {start}");
    }
    assert_eq!(text(&a, log), "a, before\nb, before\na, under way\n");
    assert_eq!(times(&host.history(), session, counter), 1);
    let marks = [(0, "mch_2", "mch_5"), (0, "mch_3", "mch_6"), (1, "mch_2", "mch_7"), (1, "mch_3", "mch_8")];
    let marks = marks.map(|(n, parent, machine)| member_key(cut, n, parent, machine));
    assert_eq!(keys(&host), sorted([None, fleet_key(cut, 0), fleet_key(cut, 1)].into_iter().chain(marks).collect()));
    host.recount();
}

/// A hold that ran out before the captures were done. What is committed then goes through without waiting,
/// a hook's hello then is told no cut, and the release says the hold was not intact. A memory captured after
/// that, and one that was told the cut in time and has seen more since, each go on alone on a branch of their
/// own, cut where they had seen, as any fork does.
#[test]
fn a_copy_captured_after_the_hold_ran_out_goes_on_alone() {
    let host = Host::start("ran-out");
    let (a, b, (c, c_said)) = (host.client(2), host.client(3), daemon(&host, 4));
    for (client, name) in [(&a, "a's"), (&b, "b's"), (&c, "c's")] {
        client.commit(create(name)).unwrap();
    }
    let hold = hold_still(&host, 2, &["mch_2", "mch_3"], RUNS_OUT);
    let (cut, held_at) = (hold.cut, Instant::now());
    // b's hook comes while the hold lasts, and is told the cut.
    assert_eq!(before_capture(&b), Some(cut));
    std::thread::sleep(Duration::from_millis(u64::from(RUNS_OUT) + 300).saturating_sub(held_at.elapsed()));
    // The hold has run out: a write goes through, and did not wait.
    let late = c.commit(create("c's late")).unwrap();
    assert_eq!((late.seq, waited(&c_said)), (cut.at + 1, 0));
    // a's hook comes too late: its hello is told no cut.
    assert_eq!(before_capture(&a), None);
    assert_eq!(a.seen(), cut.at + 1);
    // b has seen what came after the cut since its hook, and still has the cut that hook was told.
    b.getattr(ROOT_INO).unwrap();
    assert_eq!((b.held(), b.seen()), (Some(cut), cut.at + 1));
    let (a5, b6) = (fork(&a, host.at, 5, 1), fork(&b, host.at, 6, 1));
    assert_eq!(hold.release(), (false, vec!["mch_3".to_owned()]));

    a5.commit(create("of a5")).unwrap();
    b6.commit(create("of b6")).unwrap();
    let (one, other) = (attached(&a5), attached(&b6));
    assert!(one.branch != other.branch && one.branch != MAIN && other.branch != MAIN, "{one:?} {other:?}");
    assert_eq!((one.origin, other.origin), (at(MAIN, cut.at + 1), at(MAIN, cut.at + 1)));
    assert_eq!(names(&a5, ROOT_INO), ["a's", "b's", "c's", "c's late", "of a5"]);
    assert_eq!(names(&b6, ROOT_INO), ["a's", "b's", "c's", "c's late", "of b6"]);
    assert_eq!(keys(&host), [None, Some("mch_5".to_owned()), Some("mch_6".to_owned())]);
    host.recount();
}

/// A hook forgets the cut before it asks. A memory that was told the cut at one capture, has said nothing
/// since, and is captured again later with a hook whose hello fails, has seen exactly the cut's version and
/// still says no cut: its copy goes on alone, not in the universe of that earlier capture, though the
/// universe has room for a copy of that memory. A copy from the capture the cut was meant for goes in.
#[test]
fn a_memory_whose_later_hook_forgot_the_cut_is_kept_out_of_the_old_universe() {
    let host = Host::start("forget");
    let cut_off = Arc::new(AtomicBool::new(false));
    let off = Arc::clone(&cut_off);
    // a's daemon calls through this, which loses every question once the host is cut off.
    let through = proxy::start(host.at, move |_| if off.load(Ordering::SeqCst) { Fate::LoseQuestion } else { Fate::Pass });
    let (a, b) = (client(through, 2, LONG, Arc::default()), host.client(3));
    a.commit(create("a's")).unwrap();
    b.commit(create("b's")).unwrap();
    let hold = hold_still(&host, 2, &["mch_2", "mch_3"], 20_000);
    let cut = hold.cut;
    for client in [&a, &b] {
        assert_eq!(before_capture(client), Some(cut));
    }
    // Both are captured. Of b's point a copy is started now, in machine 6; of a's, later.
    let (a5, b6) = (fork(&a, host.at, 5, 1), fork(&b, host.at, 6, 1));
    assert_eq!(hold.release(), (true, vec!["mch_2".to_owned(), "mch_3".into()]));
    b6.commit(create("of b6")).unwrap();
    let universe = attached(&b6).branch;
    assert_eq!(attached(&b6).origin, at(MAIN, cut.at));
    b.commit(create("b's later")).unwrap();
    // a has said nothing since its hook: it still has the cut, and has seen exactly its version.
    assert_eq!((a.held(), a.seen()), (Some(cut), cut.at));

    // A later capture of a, with no hold. Its hook forgets the cut, and its hello does not get through.
    cut_off.store(true, Ordering::SeqCst);
    a.forget_held();
    let (greeted, _) = a.greet(Duration::from_millis(300));
    assert!(matches!(greeted, Err(Fault::GaveUp(_))), "{greeted:?}");
    assert_eq!((a.held(), a.seen()), (None, cut.at));
    let a7 = fork(&a, host.at, 7, 1);
    a7.commit(create("of a7")).unwrap();
    let alone = attached(&a7);
    assert!(alone.branch != universe && alone.branch != MAIN, "{alone:?}");
    assert_eq!(alone.origin, at(MAIN, cut.at));
    assert_eq!(names(&a7, ROOT_INO), ["a's", "b's", "of a7"]);
    // The universe had room for a copy of a's memory all along: the one from the capture it was meant for goes in.
    a5.commit(create("of a5")).unwrap();
    assert_eq!(attached(&a5).branch, universe);
    assert_eq!(names(&b6, ROOT_INO), ["a's", "b's", "of a5", "of b6"]);
    let marks = [member_key(cut, 0, "mch_2", "mch_5"), member_key(cut, 0, "mch_3", "mch_6")];
    assert_eq!(keys(&host), sorted([None, fleet_key(cut, 0), Some("mch_7".to_owned())].into_iter().chain(marks).collect()));
    host.recount();
}

/// A hold ends with the connection that asked for it, also when that ends without a release: the program that
/// held is gone, and the writes that waited go on at once. Would catch: a hold that lasts until its time runs
/// out whatever became of its holder, which keeps every machine on the branch waiting for up to 20 s.
#[test]
fn a_hold_ends_with_its_connection_also_without_a_release() {
    let host = Host::start("hold-gone");
    let [(a, a_said), (b, b_said)] = [2, 3].map(|n| daemon(&host, n));
    a.commit(create("a's")).unwrap();
    b.commit(create("b's")).unwrap();
    let hold = hold_still(&host, 2, &["mch_2", "mch_3"], 20_000);
    let waiting = [(&a, &*a_said, "a's during"), (&b, &*b_said, "b's during")];
    let took = std::thread::scope(|scope| {
        let writers: Vec<_> = waiting
            .into_iter()
            .map(|(client, said, name)| {
                let writer = scope.spawn(move || client.commit(create(name)));
                until_held(said, 0);
                writer
            })
            .collect();
        // The program that held is gone, and never released.
        let gone = Instant::now();
        drop(hold);
        for writer in writers {
            assert!(!writer.join().unwrap().unwrap().duplicate);
        }
        gone.elapsed()
    });
    assert!(took < Duration::from_secs(2), "the writes went on {took:?} after the hold's connection ended");
    assert_eq!(names(&a, ROOT_INO), ["a's", "a's during", "b's", "b's during"]);
    // Nothing holds the branch any more: once it has rested, another hold is given.
    std::thread::sleep(Duration::from_millis(1100));
    let again = hold_still(&host, 3, &["mch_2"], 20_000);
    assert_eq!(again.cut.at, 4);
    assert_eq!(again.release(), (true, Vec::new()));
}

/// The service is started again between the captures and the copies' first hellos: it holds nothing any
/// more, and what the copies say is all it takes to put them together. Started once more, it finds who is in
/// the universe by the record alone: a daemon started anew in a member is put there, and a second start of a
/// point whose memory has a copy in the universe already begins a universe of its own.
#[test]
fn the_copies_go_on_together_also_when_the_service_was_started_again_after_the_captures() {
    let mut host = Host::start("fleet-again");
    let (a, b) = (host.client(2), host.client(3));
    a.commit(create("a's")).unwrap();
    b.commit(create("b's")).unwrap();
    let hold = hold_still(&host, 2, &["mch_2", "mch_3"], 20_000);
    let cut = hold.cut;
    for client in [&a, &b] {
        assert_eq!(before_capture(client), Some(cut));
    }
    // Captured; a's point is to be started twice, in machines 5 and 7.
    let (a5, b6, a7) = (fork(&a, host.at, 5, 1), fork(&b, host.at, 6, 1), fork(&a, host.at, 7, 1));
    // The service ends with the hold in force, and is started again.
    host.stop();
    drop(hold);
    host.resume();
    let after = a.commit(create("a's after")).unwrap();
    assert_eq!((after.seq, after.duplicate), (cut.at + 1, false));

    a5.commit(create("of a5")).unwrap();
    b6.commit(create("of b6")).unwrap();
    let universe = attached(&a5).branch;
    assert_eq!((attached(&b6).branch, attached(&a5).origin, attached(&b6).origin), (universe, at(MAIN, cut.at), at(MAIN, cut.at)));
    assert_ne!(universe, MAIN);
    assert_eq!(names(&b6, ROOT_INO), ["a's", "b's", "of a5", "of b6"]);

    host.stop();
    host.resume();
    let anew = host.client(6);
    assert_eq!(names(&anew, ROOT_INO), ["a's", "b's", "of a5", "of b6"]);
    assert_eq!((attached(&anew).branch, attached(&anew).origin), (universe, at(MAIN, cut.at)));
    a7.commit(create("of a7")).unwrap();
    let second = attached(&a7);
    assert!(second.branch != universe && second.branch != MAIN, "{second:?}");
    assert_eq!(second.origin, at(MAIN, cut.at));
    assert_eq!(names(&a7, ROOT_INO), ["a's", "b's", "of a7"]);
    assert_eq!(names(&a, ROOT_INO), ["a's", "a's after", "b's"]);
    let marks = [member_key(cut, 0, "mch_2", "mch_5"), member_key(cut, 0, "mch_3", "mch_6"), member_key(cut, 1, "mch_2", "mch_7")];
    assert_eq!(keys(&host), sorted([None, fleet_key(cut, 0), fleet_key(cut, 1)].into_iter().chain(marks).collect()));
    host.recount();
}
