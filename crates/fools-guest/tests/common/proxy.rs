//! Stands between a daemon and its host and breaks connections at chosen
//! moments. It calls the host from the address it was called from, so the host
//! sees the same machine.

use fools_proto::codec::{length, PREFIX};
use fools_proto::wire::{Answer, Ask, Reply};
use fools_store::Bytes;
use socket2::{Domain, Socket, Type};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// What becomes of a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    Pass,
    /// The connection ends before the host gets it.
    LoseQuestion,
    /// The connection ends after the host has answered and before the answer is passed on.
    LoseAnswer,
}

/// A proxy that takes no more connections once this is dropped.
pub struct Door {
    pub at: SocketAddr,
    ended: Arc<AtomicBool>,
}

impl Drop for Door {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::SeqCst);
        // So that it looks.
        let _ = TcpStream::connect(self.at);
    }
}

/// Starts one that stays; gives the address to call.
pub fn start(host: SocketAddr, fate: impl Fn(&Ask) -> Fate + Send + Sync + 'static) -> SocketAddr {
    let door = start_with(host, fate, |_, _| {});
    let at = door.at;
    std::mem::forget(door);
    at
}

/// The same, and `answered` is called when the host has answered and before the daemon
/// is told: until it returns, the operation is done and its caller does not know.
pub fn start_with(
    host: SocketAddr,
    fate: impl Fn(&Ask) -> Fate + Send + Sync + 'static,
    answered: impl Fn(&Ask, &Answer) + Send + Sync + 'static,
) -> Door {
    start_knowing(host, move |ask, _| fate(ask), move |ask, answer, _, _| answered(ask, answer))
}

/// The same, and both are told the session of the question's connection: the one its hello
/// was answered with, which a question itself does not name. `answered` is told the question's
/// fate as well: whether the daemon will get the answer.
pub fn start_knowing(
    host: SocketAddr,
    fate: impl Fn(&Ask, Option<u128>) -> Fate + Send + Sync + 'static,
    answered: impl Fn(&Ask, &Answer, Option<u128>, Fate) + Send + Sync + 'static,
) -> Door {
    // Not where the hosts are: a host that was stopped takes its port again, and no proxy may have it by then.
    let listener = TcpListener::bind("127.0.0.251:0").unwrap();
    let at = listener.local_addr().unwrap();
    let (fate, answered) = (Arc::new(fate), Arc::new(answered));
    let ended = Arc::new(AtomicBool::new(false));
    let has_ended = Arc::clone(&ended);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if has_ended.load(Ordering::SeqCst) {
                return;
            }
            let (fate, answered) = (Arc::clone(&fate), Arc::clone(&answered));
            // An error on either side ends both, which is what a broken connection is.
            std::thread::spawn(move || pass(stream?, host, &*fate, &*answered));
        }
    });
    Door { at, ended }
}

type Fated = dyn Fn(&Ask, Option<u128>) -> Fate;
type Answered = dyn Fn(&Ask, &Answer, Option<u128>, Fate);

fn pass(mut daemon: TcpStream, to: SocketAddr, fate: &Fated, answered: &Answered) -> io::Result<()> {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    socket.bind(&SocketAddr::new(daemon.peer_addr()?.ip(), 0).into())?;
    socket.connect(&to.into())?;
    let mut host = TcpStream::from(socket);
    daemon.set_nodelay(true)?;
    host.set_nodelay(true)?;
    let mut session = None;
    loop {
        let question = frame(&mut daemon)?;
        let ask = Ask::decode(Bytes::copy_from_slice(&question[PREFIX..]))?;
        let fate = fate(&ask, session);
        if fate == Fate::LoseQuestion {
            return Ok(());
        }
        host.write_all(&question)?;
        let answer = frame(&mut host)?;
        let said = Answer::decode(Bytes::copy_from_slice(&answer[PREFIX..]))?;
        if let Ok(Reply::Hello(attached)) = &said.body {
            session = Some(attached.session);
        }
        answered(&ask, &said, session, fate);
        if fate == Fate::LoseAnswer {
            return Ok(());
        }
        daemon.write_all(&answer)?;
    }
}

fn frame(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut frame = vec![0; PREFIX];
    stream.read_exact(&mut frame)?;
    let size = length(frame[..].try_into().unwrap())?;
    frame.resize(PREFIX + size, 0);
    stream.read_exact(&mut frame[PREFIX..])?;
    Ok(frame)
}
