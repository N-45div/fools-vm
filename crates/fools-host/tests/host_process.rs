//! The `fools-host` binary as a child process, with a stand-in worker on its
//! socket: it asks who calls, keeps what it acknowledged when it is killed (a
//! simulated crash), survives nonsense and refuses bad arguments.

use fools_proto::cluster::hosted_server::{Hosted, HostedServer};
use fools_proto::cluster::{HostedCallRequest, HostedChunk, Placed, WhoIsRequest};
use fools_proto::codec::{length, PREFIX};
use fools_proto::wire::{Answer, Ask, Fill, Question, Refusal, Reply, Who};
use fools_store::{BranchId, Bytes, Op, OpResult, ROOT_INO};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use tokio::net::UnixListener;
use tokio_stream::wrappers::UnixListenerStream;
use tonic::{Request, Response, Status, Streaming};

/// Says that the loopback address is a machine.
struct StandIn;

#[tonic::async_trait]
impl Hosted for StandIn {
    type CallStream = tokio_stream::Empty<Result<HostedChunk, Status>>;

    async fn who_is(&self, request: Request<WhoIsRequest>) -> Result<Response<Placed>, Status> {
        assert_eq!(request.into_inner().address, "127.0.0.1");
        Ok(Response::new(Placed { id: "mch_1".into(), name: "one".into(), from: Some("pnt_1".into()), ..Placed::default() }))
    }

    async fn call(&self, _: Request<Streaming<HostedCallRequest>>) -> Result<Response<Self::CallStream>, Status> {
        Err(Status::unimplemented("not in this test"))
    }
}

struct Running {
    child: Child,
    at: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("fools-host-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config"), r#"{"port":0}"#).unwrap();
        Self(dir)
    }

    fn start(&self) -> Running {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fools-host"))
            .arg("--listen=127.0.0.1")
            .arg(format!("--config={}", self.0.join("config").display()))
            .arg(format!("--worker={}", self.0.join("worker.sock").display()))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = BufReader::new(child.stdout.take().unwrap()).lines();
        let at = said.find_map(|line| line.unwrap().split_once(" listens on ").map(|(_, at)| at.to_owned())).unwrap();
        // The rest of what it says goes nowhere, which must not end it.
        Running { child, at }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn answer(stream: &mut TcpStream) -> Answer {
    let mut prefix = [0; PREFIX];
    stream.read_exact(&mut prefix).unwrap();
    let mut payload = vec![0; length(prefix).unwrap()];
    stream.read_exact(&mut payload).unwrap();
    Answer::decode(Bytes::from(payload)).unwrap()
}

fn ask(stream: &mut TcpStream, n: u64, body: Question) -> Answer {
    stream.write_all(&Ask { n, mark: 0, body }.encode().unwrap()).unwrap();
    answer(stream)
}

/// Knocks as question 1 and says hello as question 2, with the word the knock was answered with.
fn hello(stream: &mut TcpStream, session: Option<u128>) -> Answer {
    let Answer { n: 1, seq: 0, body: Ok(Reply::Word(word)) } = ask(stream, 1, Question::Knock) else { panic!("the knock was not answered") };
    ask(stream, 2, Question::Hello { word, session, seen: 0, was: None, held: None })
}

#[tokio::test(flavor = "multi_thread")]
async fn it_says_who_calls_and_keeps_what_it_acknowledged_when_killed() {
    let dir = Scratch::new("keep");
    let listener = UnixListener::bind(dir.0.join("worker.sock")).unwrap();
    let worker = tonic::transport::Server::builder().add_service(HostedServer::new(StandIn));
    tokio::spawn(worker.serve_with_incoming(UnixListenerStream::new(listener)));

    let host = dir.start();
    let mut stream = TcpStream::connect(&host.at).unwrap();
    let who = Who { id: "mch_1".into(), name: "one".into(), from: Some("pnt_1".into()) };
    // The first hello is given a session and told the volume's name; whoever has them says them from then on.
    let Answer { n: 2, seq: 0, body: Ok(Reply::Hello(attached)) } = hello(&mut stream, None) else { panic!("the hello was not answered") };
    assert_eq!((&attached.who, attached.branch, attached.origin), (&who, BranchId::MAIN, None));
    let (volume, session) = (attached.volume, attached.session);
    let commit = || {
        let op = Op::Create { parent: ROOT_INO, name: Bytes::from_static(b"\xff not text"), mode: 0o644 };
        Question::Commit { counter: 1, op, fill: Fill::default() }
    };
    let made = ask(&mut stream, 3, commit());
    assert!(matches!(made.body, Ok(Reply::Committed { result: OpResult::Created(2), duplicate: false, .. })), "{made:?}");
    drop(host); // SIGKILL
    assert!(dir.0.join("store/volume.log").exists());

    let host = dir.start();
    let mut stream = TcpStream::connect(&host.at).unwrap();
    // The same volume after the kill, and the session still names its operation.
    let after = hello(&mut stream, Some(session));
    assert!(matches!(&after.body, Ok(Reply::Hello(attached)) if (attached.volume, attached.session) == (volume, session)), "{after:?}");
    assert_eq!(after.seq, 1);
    let again = ask(&mut stream, 3, commit());
    assert!(matches!(again.body, Ok(Reply::Committed { result: OpResult::Created(2), duplicate: true, .. })), "{again:?}");
}

#[test]
fn it_refuses_nonsense_and_lives_on() {
    let dir = Scratch::new("nonsense");
    let host = dir.start();
    for nonsense in [&b"{\"op\":\"who\"}\n"[..], &[0xff; 64], &[3, 0, 0, 0, 1, 2, 3]] {
        let mut stream = TcpStream::connect(&host.at).unwrap();
        stream.write_all(nonsense).unwrap();
        assert!(matches!(answer(&mut stream).body, Err(Refusal::Protocol(_))), "{nonsense:?}");
        assert_eq!(stream.read(&mut [0]).unwrap_or(0), 0, "closed");
    }
    // Nobody is on the worker's socket here.
    let mut stream = TcpStream::connect(&host.at).unwrap();
    assert!(matches!(ask(&mut stream, 1, Question::Knock).body, Err(Refusal::Unplaced(_))));
}

#[test]
fn it_refuses_to_start_without_what_a_worker_gives() {
    let ended = Command::new(env!("CARGO_BIN_EXE_fools-host")).arg("--listen=127.0.0.1").output().unwrap();
    assert!(!ended.status.success());
    assert!(String::from_utf8_lossy(&ended.stderr).contains("no --config="));
}

/// `fools-host check LOG`: the recount of a copy of a log, by the binary a worker has anyway.
#[test]
fn it_recounts_a_copy_of_a_log_and_says_whether_it_is_sound() {
    use fools_store::{LogStore, OpId, Request, Store};
    let dir = Scratch::new("check");
    // How it ended, and what it said on stdout and on stderr.
    let check = |path: &std::path::Path| {
        let done = Command::new(env!("CARGO_BIN_EXE_fools-host")).arg("check").arg(path).output().unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (done.status.code(), text(&done.stdout), text(&done.stderr))
    };
    let send = |store: &mut LogStore, branch, session, counter, name: &str| {
        let op = Op::Create { parent: ROOT_INO, name: name.to_owned().into(), mode: 0o644 };
        store.commit(Request { branch, id: OpId { session, counter }, time_ns: 0, op }).unwrap().seq
    };
    let log = dir.0.join("copy.log");
    {
        let mut store = LogStore::open(&log).unwrap();
        let cut = send(&mut store, BranchId::MAIN, 7, 1, "before");
        // Under way at the capture: done by the parent, and by the fork on its own branch.
        send(&mut store, BranchId::MAIN, 7, 2, "under way");
        send(&mut store, BranchId::MAIN, 7, 3, "the parent's");
        let fork = store.branch(BranchId::MAIN, cut, "mch_fork").unwrap();
        send(&mut store, fork, 7, 2, "under way");
        // What the fork begins itself, it begins in a session of its own.
        send(&mut store, fork, 8, 1, "the fork's");
    }
    let (code, said, _) = check(&log);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("branch 0 (main): tip 3, 3 of its own, 1 sessions"), "{said}");
    let fork = "branch 1 \"mch_fork\" from branch 0 at version 1: tip 3, 2 of its own, 2 sessions; \
                1 of its own in sessions from before the cut, 1 of them also on its parent's side";
    assert!(said.contains(fork), "{said}");
    let sound = "\nsound: 2 branches, 5 commits: the copy replays, the recount agrees with the store, \
                 and one question could have given all the records of each operation id in the volume\n";
    assert!(said.ends_with(sound), "{said}");

    // Two forks of one point that each wrote under one number to their file, at two places that
    // were not its end: no one question could have given both.
    let apart = dir.0.join("apart.log");
    {
        let mut store = LogStore::open(&apart).unwrap();
        let write = |branch, session, counter, offset, data: &str| {
            let op = Op::Write { ino: 2, offset, data: data.to_owned().into() };
            Request { branch, id: OpId { session, counter }, time_ns: 0, op }
        };
        send(&mut store, BranchId::MAIN, 7, 1, "lines");
        let cut = store.commit(write(BranchId::MAIN, 7, 2, 0, "0123456789")).unwrap().seq;
        let one = store.branch(BranchId::MAIN, cut, "mch_one").unwrap();
        let two = store.branch(BranchId::MAIN, cut, "mch_two").unwrap();
        store.commit(write(one, 8, 1, 3, "x")).unwrap();
        store.commit(write(two, 8, 1, 7, "x")).unwrap();
    }
    let (code, said, _) = check(&apart);
    assert_eq!(code, Some(1), "{said}");
    let fault = format!(
        "\nFAULT branch 2 \"mch_two\": operation 1 of session {:032x} is at version 3 here and first at version 3 on branch 1, \
         and no one question could have given all its records up to this one",
        8
    );
    assert!(said.contains(&fault), "{said}");
    assert!(said.ends_with("\nNOT SOUND: 1 faults\n"), "{said}");

    // Two memories that used the same numbers, each for operations of its own: ten faults on the
    // fork's branch, of which eight are told and the rest counted.
    let collided = dir.0.join("collided.log");
    {
        let mut store = LogStore::open(&collided).unwrap();
        let cut = send(&mut store, BranchId::MAIN, 7, 1, "before");
        let fork = store.branch(BranchId::MAIN, cut, "mch_fork").unwrap();
        for counter in 2..12 {
            send(&mut store, BranchId::MAIN, 7, counter, &format!("the parent's {counter}"));
            send(&mut store, fork, 7, counter, &format!("the fork's {counter}"));
        }
    }
    let (code, said, _) = check(&collided);
    assert_eq!(code, Some(1), "{said}");
    let fault = format!("\nFAULT branch 1 \"mch_fork\": operation 2 of session {:032x} is at version 2 here and first at version 2 on branch 0", 7);
    assert!(said.contains(&fault), "{said}");
    assert_eq!(said.matches("\nFAULT ").count(), 8, "{said}");
    assert!(said.contains("\nand 2 faults more, not told"), "{said}");
    assert!(said.ends_with("\nNOT SOUND: 10 faults\n"), "{said}");

    // What is not a whole log is refused, with nothing on stdout, and left as it is.
    for (name, bytes, why) in [
        ("empty", &b""[..], "is not a whole log: it has 0 bytes"),
        ("five", &b"FOOLS"[..], "is not a whole log: it has 5 bytes"),
        ("other", &b"not a log at all"[..], "not a fools-store log"),
    ] {
        let path = dir.0.join(name);
        std::fs::write(&path, bytes).unwrap();
        let (code, said, refused) = check(&path);
        assert_eq!((code, said.as_str()), (Some(1), ""), "{name}: {refused}");
        assert!(refused.contains(why), "{name}: {refused}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "{name}");
    }
    // A log that is not there is not made.
    let (code, said, refused) = check(&dir.0.join("missing"));
    assert_eq!((code, said.as_str()), (Some(1), ""), "{refused}");
    assert!(refused.contains("there is no log at"), "{refused}");
    assert!(!dir.0.join("missing").exists());
}
