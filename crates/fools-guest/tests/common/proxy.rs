//! Stands between a daemon and its host and breaks connections at chosen
//! moments. It calls the host from the address it was called from, so the host
//! sees the same machine.

use fools_proto::codec::{length, PREFIX};
use fools_proto::wire::Ask;
use fools_store::Bytes;
use socket2::{Domain, Socket, Type};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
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

/// Starts one; gives the address to call.
pub fn start(host: SocketAddr, fate: impl Fn(&Ask) -> Fate + Send + Sync + 'static) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    let fate = Arc::new(fate);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let fate = Arc::clone(&fate);
            // An error on either side ends both, which is what a broken connection is.
            std::thread::spawn(move || pass(stream?, host, &*fate));
        }
    });
    at
}

fn pass(mut daemon: TcpStream, to: SocketAddr, fate: &dyn Fn(&Ask) -> Fate) -> io::Result<()> {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    socket.bind(&SocketAddr::new(daemon.peer_addr()?.ip(), 0).into())?;
    socket.connect(&to.into())?;
    let mut host = TcpStream::from(socket);
    daemon.set_nodelay(true)?;
    host.set_nodelay(true)?;
    loop {
        let question = frame(&mut daemon)?;
        let fate = fate(&Ask::decode(Bytes::copy_from_slice(&question[PREFIX..]))?);
        if fate == Fate::LoseQuestion {
            return Ok(());
        }
        host.write_all(&question)?;
        let answer = frame(&mut host)?;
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
