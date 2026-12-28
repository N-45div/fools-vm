//! Stands between a daemon and its host and breaks connections at chosen
//! moments. It calls the host from the address it was called from, so the host
//! sees the same machine.

use fools_proto::codec::{length, PREFIX};
use fools_proto::wire::{Answer, Ask};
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
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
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

fn pass(mut daemon: TcpStream, to: SocketAddr, fate: &dyn Fn(&Ask) -> Fate, answered: &dyn Fn(&Ask, &Answer)) -> io::Result<()> {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    socket.bind(&SocketAddr::new(daemon.peer_addr()?.ip(), 0).into())?;
    socket.connect(&to.into())?;
    let mut host = TcpStream::from(socket);
    daemon.set_nodelay(true)?;
    host.set_nodelay(true)?;
    loop {
        let question = frame(&mut daemon)?;
        let ask = Ask::decode(Bytes::copy_from_slice(&question[PREFIX..]))?;
        let fate = fate(&ask);
        if fate == Fate::LoseQuestion {
            return Ok(());
        }
        host.write_all(&question)?;
        let answer = frame(&mut host)?;
        answered(&ask, &Answer::decode(Bytes::copy_from_slice(&answer[PREFIX..]))?);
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
