//! One connection to the host service: a question out, its answer in. An answer
//! that is not to the question asked is an error. A wait looks up often, so that
//! a machine that turns out to be a fork leaves its parent's connection at its
//! next look: what it was writing at the capture it may still write to the end.

use fools_proto::codec::{length, PREFIX};
use fools_proto::wire::{Answer, Ask, Question};
use fools_store::Bytes;
use socket2::{Domain, Protocol, Socket, Type};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// How often a wait looks up.
const LOOK: Duration = Duration::from_millis(20);

pub struct Link {
    stream: TcpStream,
    asked: u64,
    /// Read and not yet used.
    ahead: Vec<u8>,
}

impl Link {
    /// Connects to `host`, from the address `local` if one is given.
    pub fn open(host: SocketAddr, local: Option<IpAddr>, within: Duration) -> io::Result<Self> {
        // std cannot bind a socket before it connects.
        let socket = Socket::new(Domain::for_address(host), Type::STREAM, Some(Protocol::TCP))?;
        if let Some(local) = local {
            socket.bind(&SocketAddr::new(local, 0).into())?;
        }
        socket.connect_timeout(&host.into(), within)?;
        let stream = TcpStream::from(socket);
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(LOOK))?;
        stream.set_write_timeout(Some(LOOK))?;
        Ok(Self { stream, asked: 0, ahead: Vec::new() })
    }

    /// Asks and waits `within` for the answer. `go_on` is asked about every 20 ms
    /// of waiting and once the answer is there; `false` gives up at once. After an
    /// error the link is of no more use.
    pub fn ask(&mut self, mark: u64, body: Question, within: Duration, go_on: impl Fn() -> bool) -> io::Result<Answer> {
        self.asked += 1;
        let wait = Wait { until: Instant::now() + within, go_on };
        let frame = Ask { n: self.asked, mark, body }.encode()?;
        let mut left = &frame[..];
        while !left.is_empty() {
            let wrote = wait.through(|| self.stream.write(left))?;
            left = &left[wrote..];
        }
        self.read_to(PREFIX, &wait)?;
        let mut prefix = [0; PREFIX];
        prefix.copy_from_slice(&self.ahead[..PREFIX]);
        let end = PREFIX + length(prefix)?;
        self.read_to(end, &wait)?;
        // An answer that lay here already when the machine was captured is read without
        // a wait. It was given to the memory this one is a copy of, not to this one.
        if !(wait.go_on)() {
            return Err(came_back());
        }
        let rest = self.ahead.split_off(end);
        let payload = Bytes::from(std::mem::replace(&mut self.ahead, rest)).slice(PREFIX..);
        let answer = Answer::decode(payload)?;
        // A refusal of what the host could not even read has no number. It is the host's answer
        // all the same, and asking again would not make the host read it: so it is given, not
        // made an error of the connection that the next try would get over.
        let unread = answer.n == 0 && answer.body.is_err();
        if answer.n != self.asked && !unread {
            return Err(io::Error::other(format!("an answer to question {}, not to {}", answer.n, self.asked)));
        }
        Ok(answer)
    }

    /// Reads until `size` bytes are there, taking room only for what has come.
    fn read_to(&mut self, size: usize, wait: &Wait<impl Fn() -> bool>) -> io::Result<()> {
        let mut bytes = [0; 64 * 1024];
        while self.ahead.len() < size {
            let got = wait.through(|| self.stream.read(&mut bytes))?;
            self.ahead.extend_from_slice(&bytes[..got]);
        }
        Ok(())
    }
}

fn came_back() -> io::Error {
    io::Error::new(ErrorKind::ConnectionAborted, "given up: the machine came back from a point")
}

struct Wait<F> {
    until: Instant,
    go_on: F,
}

impl<F: Fn() -> bool> Wait<F> {
    /// Tries `io` until it moves some bytes, the time is up, or it is told to give up.
    fn through(&self, mut io: impl FnMut() -> io::Result<usize>) -> io::Result<usize> {
        loop {
            match io() {
                Ok(0) => return Err(io::Error::new(ErrorKind::UnexpectedEof, "the host closed the connection")),
                Ok(moved) => return Ok(moved),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    if !(self.go_on)() {
                        return Err(came_back());
                    }
                    if Instant::now() >= self.until {
                        return Err(io::Error::new(ErrorKind::TimedOut, "no answer in time"));
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fools_proto::wire::{Refusal, Reply};
    use std::net::TcpListener;

    const LONG: Duration = Duration::from_secs(5);

    fn question() -> Question {
        Question::Getattr { ino: 1 }
    }

    fn answer(n: u64, data: Vec<u8>) -> Vec<u8> {
        Answer { n, seq: 3, body: Ok(Reply::Data(data.into())) }.encode().unwrap()
    }

    /// A host that sends `answers` to whoever connects, reads what it is sent and stays silent.
    fn host(answers: Vec<Vec<u8>>) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap().0;
            for answer in answers {
                stream.write_all(&answer).unwrap();
            }
            let _ = io::copy(&mut stream, &mut io::sink());
        });
        at
    }

    fn open(answers: Vec<Vec<u8>>) -> Link {
        Link::open(host(answers), None, LONG).unwrap()
    }

    #[test]
    fn gives_each_answer_whole_also_when_they_come_together() {
        let big = vec![7; 300_000];
        let mut link = open(vec![[answer(1, big.clone()), answer(2, b"b".to_vec())].concat()]);
        assert_eq!(link.ask(0, question(), LONG, || true).unwrap().body, Ok(Reply::Data(big.into())));
        assert_eq!(link.ask(0, question(), LONG, || true).unwrap().body, Ok(Reply::Data(b"b"[..].into())));
    }

    #[test]
    fn an_answer_to_another_question_or_an_endless_one_is_an_error() {
        let error = |answer| open(vec![answer]).ask(0, question(), LONG, || true).unwrap_err();
        assert!(error(answer(5, Vec::new())).to_string().contains("not to 1"));
        assert_eq!(error(vec![0xff; 8]).kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn a_refusal_without_a_number_is_the_answer() {
        let refusal = Refusal::Protocol("the caller speaks version 9, this is version 3".into());
        let unread = Answer { n: 0, seq: 0, body: Err(refusal.clone()) }.encode().unwrap();
        assert_eq!(open(vec![unread]).ask(0, question(), LONG, || true).unwrap().body, Err(refusal));
        // Only a refusal: anything else without the question's number is not an answer to it.
        assert!(open(vec![answer(0, Vec::new())]).ask(0, question(), LONG, || true).is_err());
    }

    #[test]
    fn an_answer_that_was_there_before_the_machine_came_back_is_not_taken() {
        let mut link = open(vec![answer(1, b"the parent's".to_vec())]);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(link.ask(0, question(), LONG, || false).unwrap_err().kind(), ErrorKind::ConnectionAborted);
    }

    #[test]
    fn silence_ends_in_time_or_as_soon_as_told() {
        assert_eq!(open(vec![]).ask(0, question(), Duration::from_millis(50), || true).unwrap_err().kind(), ErrorKind::TimedOut);
        let begun = Instant::now();
        assert_eq!(open(vec![]).ask(0, question(), Duration::from_secs(60), || false).unwrap_err().kind(), ErrorKind::ConnectionAborted);
        assert!(begun.elapsed() < LONG);
    }
}
