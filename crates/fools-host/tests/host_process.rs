//! The `fools-host` binary as a child process, with a stand-in worker on its
//! socket: it asks who calls, keeps what it acknowledged when it is killed (a
//! simulated crash), survives nonsense and refuses bad arguments.

use fools_proto::cluster::hosted_server::{Hosted, HostedServer};
use fools_proto::cluster::{HostedCallRequest, HostedChunk, Placed, WhoIsRequest};
use fools_proto::codec::{length, PREFIX};
use fools_proto::wire::{Answer, Ask, Attached, Fill, Question, Refusal, Reply, Who};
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

#[tokio::test(flavor = "multi_thread")]
async fn it_says_who_calls_and_keeps_what_it_acknowledged_when_killed() {
    let dir = Scratch::new("keep");
    let listener = UnixListener::bind(dir.0.join("worker.sock")).unwrap();
    let worker = tonic::transport::Server::builder().add_service(HostedServer::new(StandIn));
    tokio::spawn(worker.serve_with_incoming(UnixListenerStream::new(listener)));

    let host = dir.start();
    let mut stream = TcpStream::connect(&host.at).unwrap();
    let who = Who { id: "mch_1".into(), name: "one".into(), from: Some("pnt_1".into()) };
    let hello = || Question::Hello { session: 9, seen: 0, was: None };
    let expected = Answer { n: 1, seq: 0, body: Ok(Reply::Hello(Attached { who, branch: BranchId::MAIN, origin: None })) };
    assert_eq!(ask(&mut stream, 1, hello()), expected);
    let commit = || {
        let op = Op::Create { parent: ROOT_INO, name: Bytes::from_static(b"\xff not text"), mode: 0o644 };
        Question::Commit { counter: 1, op, fill: Fill::default() }
    };
    let made = ask(&mut stream, 2, commit());
    assert!(matches!(made.body, Ok(Reply::Committed { result: OpResult::Created(2), duplicate: false, .. })), "{made:?}");
    drop(host); // SIGKILL
    assert!(dir.0.join("store/volume.log").exists());

    let host = dir.start();
    let mut stream = TcpStream::connect(&host.at).unwrap();
    assert_eq!(ask(&mut stream, 1, hello()).seq, 1);
    let again = ask(&mut stream, 2, commit());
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
    assert!(matches!(ask(&mut stream, 1, Question::Hello { session: 9, seen: 0, was: None }).body, Err(Refusal::Unplaced(_))));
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
    let log = dir.0.join("copy.log");
    let check = |path: &std::path::Path| {
        let done = Command::new(env!("CARGO_BIN_EXE_fools-host")).arg("check").arg(path).output().unwrap();
        (done.status.code(), String::from_utf8_lossy(&done.stdout).into_owned())
    };
    {
        let mut store = LogStore::open(&log).unwrap();
        let mut send = |branch, counter, name: &str| {
            let op = Op::Create { parent: ROOT_INO, name: name.to_owned().into(), mode: 0o644 };
            store.commit(Request { branch, id: OpId { session: 7, counter }, time_ns: 0, op }).unwrap().seq
        };
        let cut = send(BranchId::MAIN, 1, "before");
        // Under way at the capture: done by the parent, and by the fork on its own branch.
        send(BranchId::MAIN, 2, "under way");
        send(BranchId::MAIN, 3, "the parent's");
        drop(send);
        let fork = store.branch(BranchId::MAIN, cut, "mch_fork").unwrap();
        let mut send = |counter, name: &str| {
            let op = Op::Create { parent: ROOT_INO, name: name.to_owned().into(), mode: 0o644 };
            store.commit(Request { branch: fork, id: OpId { session: 7, counter }, time_ns: 0, op }).unwrap();
        };
        send(2, "under way");
        send(3, "the fork's");
    }
    let (code, said) = check(&log);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("branch 0 (main): tip 3, 3 of its own, 1 sessions"), "{said}");
    let fork = "branch 1 \"mch_fork\" from branch 0 at version 1: tip 3, 2 of its own, 1 sessions; \
                2 operation ids on both sides of the cut, 1 of them the same operation, under way at the capture";
    assert!(said.contains(fork), "{said}");
    assert!(said.contains("sound: 2 branches, 5 commits"), "{said}");

    // A log that is not one, and one that is not there: no verdict, and nothing made.
    std::fs::write(dir.0.join("other"), b"not a log at all").unwrap();
    assert_eq!(check(&dir.0.join("other")).0, Some(1));
    assert_eq!(check(&dir.0.join("missing")).0, Some(1));
    assert!(!dir.0.join("missing").exists());
}
