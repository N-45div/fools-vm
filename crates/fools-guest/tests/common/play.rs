//! What tests play the machines with: single questions, and random operations.
#![allow(dead_code)] // each test program uses a part of it

use crate::common::{address, Host};
use fools_guest::client::{Client, Fault};
use fools_guest::link::Link;
use fools_proto::wire::{Answer, Ask, Attached, Fill, Question, Refusal, Reply, Was};
use fools_store::{BranchId, Bytes, Op, Seq, ROOT_INO};
use socket2::{Domain, Socket, Type};
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

pub const LONG: Duration = Duration::from_secs(10);

/// The errno a call failed with.
pub fn errno<T: std::fmt::Debug>(result: Result<T, Fault>) -> i32 {
    match result.unwrap_err() {
        Fault::Volume { errno, .. } => errno,
        other => panic!("not the volume's word: {other:?}"),
    }
}

pub fn names(client: &Client, dir: u64) -> Vec<String> {
    client.readdir(dir).unwrap().iter().map(|entry| String::from_utf8_lossy(&entry.name).into_owned()).collect()
}

/// A connection the test itself speaks on, question by question.
pub struct Raw {
    link: Link,
    /// The name of the volume it calls.
    pub volume: u128,
}

impl Raw {
    pub fn open(host: &Host, n: u8) -> Self {
        Self { link: Link::open(host.at, Some(address(n)), LONG).unwrap(), volume: host.volume().id() }
    }

    pub fn ask(&mut self, mark: u64, question: Question) -> io::Result<Answer> {
        self.link.ask(mark, question, LONG, || true)
    }

    /// Knocks, and gives the word the host answers with.
    pub fn knock(&mut self, mark: u64) -> Result<u128, Refusal> {
        match self.ask(mark, Question::Knock).unwrap().body {
            Ok(Reply::Word(word)) => Ok(word),
            Ok(other) => panic!("{other:?}"),
            Err(refusal) => Err(refusal),
        }
    }

    /// Knocks and says hello with the word it was given.
    pub fn say(&mut self, mark: u64, session: Option<u128>, seen: Seq, was: Option<Was>) -> Result<Reply, Refusal> {
        let word = self.knock(mark)?;
        self.ask(mark, Question::Hello { word, session, seen, was, held: None }).unwrap().body
    }

    /// As a daemon that was never told anything but its session.
    pub fn hello(&mut self, mark: u64, session: u128) -> Result<Reply, Refusal> {
        self.say(mark, Some(session), 0, None)
    }

    /// As one that was told under mark 0 that it is `machine` on `branch`, has `seen` that much of it,
    /// and says so under mark 1.
    pub fn hello_as(&mut self, session: u128, machine: &str, branch: BranchId, seen: Seq) -> Result<Attached, Refusal> {
        let was = Some(Was { volume: self.volume, machine: machine.into(), branch, mark: 0 });
        match self.say(1, Some(session), seen, was) {
            Ok(Reply::Hello(attached)) => Ok(attached),
            Ok(other) => panic!("{other:?}"),
            Err(refusal) => Err(refusal),
        }
    }

    pub fn commit(&mut self, mark: u64, counter: u64, op: Op) -> Result<Reply, Refusal> {
        self.ask(mark, Question::Commit { counter, op, fill: Fill::default() }).unwrap().body
    }

    /// Whether the host has closed it.
    pub fn closed(&mut self) -> bool {
        self.ask(0, Question::Getattr { ino: ROOT_INO }).is_err()
    }
}

/// What a machine leaves behind that sends its questions without waiting for an answer and is
/// then gone: all of `asks` are on their way to the host, from machine `n`'s address, and
/// nobody reads what comes back. The connection stays until the stream is dropped.
pub fn left_behind(host: &Host, n: u8, asks: &[Ask]) -> TcpStream {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
    socket.bind(&SocketAddr::new(address(n), 0).into()).unwrap();
    socket.connect(&host.at.into()).unwrap();
    let mut stream = TcpStream::from(socket);
    for ask in asks {
        stream.write_all(&ask.encode().unwrap()).unwrap();
    }
    stream
}

pub fn create(name: &str) -> Op {
    Op::Create { parent: ROOT_INO, name: name.to_owned().into(), mode: 0o644 }
}

pub fn unlink(name: &str) -> Op {
    Op::Unlink { parent: ROOT_INO, name: name.to_owned().into() }
}

/// A small generator of repeatable random numbers (xorshift).
pub struct Dice(pub u64);

impl Dice {
    pub fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }
}

/// A random operation on few names in two directories, so that machines get in each other's way.
pub fn any_op(client: &Client, dice: &mut Dice) -> Op {
    let mut place = || {
        let parent = match dice.roll(2) {
            0 => ROOT_INO,
            _ => client.lookup(ROOT_INO, b"d").map_or(ROOT_INO, |dir| dir.ino),
        };
        (parent, Bytes::from(["a", "b", "c", "d"][dice.roll(4) as usize]))
    };
    let ((parent, name), (new_parent, new_name)) = (place(), place());
    let ino = client.lookup(parent, &name).map_or(ROOT_INO, |attr| attr.ino);
    match dice.roll(8) {
        0 | 1 => Op::Create { parent, name, mode: 0o644 },
        2 => Op::Mkdir { parent, name, mode: 0o755 },
        3 => Op::Write { ino, offset: dice.roll(9000), data: vec![dice.roll(256) as u8; dice.roll(6000) as usize].into() },
        4 => Op::Truncate { ino, size: dice.roll(9000) },
        5 => Op::Unlink { parent, name },
        6 => Op::Rmdir { parent, name },
        _ => Op::Rename { parent, name, new_parent, new_name },
    }
}
