//! Speaks the protocol of `fools_proto::wire` with machines. A connection is
//! known by its own peer address: at its knock the worker is asked which machine
//! has it, and that answer holds until the connection ends. Every connection is
//! logged, and why it ended.
//!
//! The worker is asked before the caller is given its word, and a hello counts
//! only with that word in it. The word goes to the caller's address after the
//! worker has named its machine, and an address is not given out again while its
//! machine is there: so only that machine's memory hears the word. A hello that
//! gives it back was worded by that memory. Said by the machine, or by a copy of
//! its memory made after it took the word, it is the same hello, byte for byte:
//! the daemon words it without another look at its comeback page. While it sends
//! it looks again only if a write does not go through, and a copy then stops with
//! a part of that hello sent, which is none. And a copy drops the answer at its
//! next look (`hello` in `fools-guest`'s `client.rs`). So it is the named
//! machine's hello, and is placed as that. A knock or a hello that
//! a machine left behind as it was removed makes nothing, whoever has its address
//! by the time the host reads it: nobody heard the word it would need.
//!
//! A connection may ask for a hold in its hello's place, see `Question::Hold`. It
//! is no daemon's connection: it has no session, replaces none and commits nothing.
//! The word shows as much as it does for a hello: that the caller is the machine
//! the worker named, or a copy of its memory. A copy that asks for a hold gets one
//! on whatever branch its own machine's daemon is on, or none if that has not
//! said hello; and a hold harms no one, it only makes operations wait.

use crate::committer::Greeting;
use crate::log::log;
use crate::volume::{random, Volume};
use crate::worker::Worker;
use fools_proto::codec::{length, PREFIX};
use fools_proto::wire::{Answer, Ask, Question, Refusal, Reply, MAX_HOLD_MS, MAX_TEXT};
use fools_store::Bytes;
use std::io::{self, ErrorKind};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::timeout;

/// How long a new connection may take to knock and to say hello, and an answer to be taken.
const PROMPT: Duration = Duration::from_secs(10);
/// How long the worker may take to say who calls. Within a daemon's patience for one answer.
const WHO: Duration = Duration::from_secs(2);
/// How long a connection may be silent. One whose machine moved away in a fork
/// never ends by itself; a daemon whose connection is closed just opens another.
const IDLE: Duration = Duration::from_secs(3600);

/// Serves for as long as it is polled. Dropped, it ends every connection.
pub async fn serve(listener: TcpListener, worker: Worker, volume: Volume) {
    let mut connections = JoinSet::new();
    for conn in 1.. {
        let (stream, peer) = loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok(accepted) => break accepted,
                    // A caller that left before it was accepted, or no descriptors for now: neither ends the service.
                    Err(error) => {
                        log!("accept: {error}");
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                },
                Some(_) = connections.join_next() => {}
            }
        };
        let (worker, volume) = (worker.clone(), volume.clone());
        connections.spawn(async move {
            match speak(stream, peer, conn, &worker, &volume).await {
                Ok(end) => log!("conn {conn} {peer} {end}"),
                Err(error) => log!("conn {conn} {peer} failed: {error}"),
            }
            volume.gone(conn).await;
        });
    }
}

/// One connection, until its caller closes it or is refused. Returns how it ended.
async fn speak(mut stream: TcpStream, peer: SocketAddr, conn: u64, worker: &Worker, volume: &Volume) -> io::Result<String> {
    stream.set_nodelay(true)?;
    let knock = match next(&mut stream, PROMPT).await? {
        None => return Ok("closed without a word".into()),
        Some(Ok(ask)) => ask,
        Some(Err(why)) => return refuse(&mut stream, 0, Refusal::Protocol(why)).await,
    };
    if knock.body != Question::Knock {
        return refuse(&mut stream, knock.n, Refusal::Protocol("the first question is not a knock".into())).await;
    }
    // First the worker, then the word: see the top of this file.
    let who = match timeout(WHO, worker.who_is(peer.ip())).await {
        Ok(Ok(who)) => who,
        Ok(Err(why)) => return refuse(&mut stream, knock.n, Refusal::Unplaced(why.chars().take(MAX_TEXT / 4).collect())).await,
        Err(_) => return refuse(&mut stream, knock.n, Refusal::Unplaced("the worker does not answer".into())).await,
    };
    let word = random()?;
    send(&mut stream, Answer { n: knock.n, seq: 0, body: Ok(Reply::Word(word)) }).await?;
    let hello = match next(&mut stream, PROMPT).await? {
        // Also what a machine that was removed leaves: the word went to nobody.
        None => return Ok(format!("closed after its knock; its address is {}'s", who.id)),
        Some(Ok(ask)) => ask,
        Some(Err(why)) => return refuse(&mut stream, 0, Refusal::Protocol(why)).await,
    };
    if let Question::Hold { word: given, machines, for_ms } = hello.body {
        if given != word || hello.mark != knock.mark {
            return refuse(&mut stream, hello.n, Refusal::Protocol("the hold does not give back the word its knock was answered with".into())).await;
        }
        return hold(&mut stream, hello.n, conn, who.id.clone(), volume.hold(conn, who, machines, for_ms).await, volume).await;
    }
    let Question::Hello { word: given, session, seen, was, held } = hello.body else {
        return refuse(&mut stream, hello.n, Refusal::Protocol("the second question is neither a hello nor a hold".into())).await;
    };
    if given != word {
        return refuse(&mut stream, hello.n, Refusal::Protocol("the hello does not give back the word its knock was answered with".into())).await;
    }
    // A memory that found another mark between its knock and its hello is not the one the word was
    // for, and starts again. This daemon never comes here: it says its hello under the mark it
    // knocked under, and a copy made in between says that same hello, see the top of this file.
    if hello.mark != knock.mark {
        return refuse(&mut stream, hello.n, Refusal::MarkChanged).await;
    }
    let (tip, said) = volume.hello(Greeting { conn, mark: hello.mark, who, session, seen, was, held }).await;
    let branch = match said {
        Ok(Reply::Hello(attached)) => {
            let (who, branch) = (&attached.who, attached.branch);
            // A session it was given just now is marked: its memory had none, or one of before it was carried on.
            log!(
                "conn {conn} {peer} is {} {:?} from={:?} session={:032x}{} mark={} seen={seen} branch={} tip={tip}{}",
                who.id,
                who.name,
                who.from,
                attached.session,
                if session.is_none() { " (new)" } else { "" },
                hello.mark,
                branch.0,
                attached.held.map_or_else(String::new, |cut| format!(" held={:032x}", cut.token))
            );
            send(&mut stream, Answer { n: hello.n, seq: tip, body: Ok(Reply::Hello(attached)) }).await?;
            branch
        }
        Ok(_) => return Err(io::Error::other("a hello was answered with something else")),
        Err(refusal) => return refuse(&mut stream, hello.n, refusal).await,
    };

    let mut answered = 0u64;
    loop {
        let ask = match next(&mut stream, IDLE).await? {
            None => return Ok(format!("closed after {answered} answers")),
            Some(Ok(ask)) => ask,
            Some(Err(why)) => return refuse(&mut stream, 0, Refusal::Protocol(why)).await,
        };
        let (seq, body) = match ask.body {
            // Another memory speaks: a fork that was given its parent's address and with it this connection.
            _ if ask.mark != hello.mark => (0, Err(Refusal::MarkChanged)),
            Question::Knock | Question::Hello { .. } => (0, Err(Refusal::Protocol("a second knock or hello on one connection".into()))),
            Question::Hold { .. } | Question::Release => (0, Err(Refusal::Protocol("a hold is asked for in the hello's place".into()))),
            Question::Commit { counter, op, fill } => volume.commit(conn, counter, op, fill).await,
            read => volume.read(branch, read).await,
        };
        match body {
            // What the volume says, yes or no, is an answer, and so is that its branch is held
            // still for now. Any other refusal ends the connection.
            Ok(_) | Err(Refusal::Volume { .. } | Refusal::Held) => send(&mut stream, Answer { n: ask.n, seq, body }).await?,
            Err(refusal) => return refuse(&mut stream, ask.n, refusal).await,
        }
        answered += 1;
    }
}

/// A connection that asked for a hold, after the volume has said `said` to that: until it
/// releases the hold, closes, or says anything else. The hold ends with the connection
/// whatever way that ends, see `Job::Gone`.
async fn hold(
    stream: &mut TcpStream,
    n: u64,
    conn: u64,
    machine: String,
    said: (u64, Result<Reply, Refusal>),
    volume: &Volume,
) -> io::Result<String> {
    let (seq, body) = said;
    let Ok(Reply::Held { token, branch }) = &body else {
        let end = format!("asked for a hold as {machine}, and was told {body:?}");
        send(stream, Answer { n, seq, body }).await?;
        return Ok(end);
    };
    let held = format!("held branch {} at {seq} as {machine}, token {token:032x}", branch.0);
    send(stream, Answer { n, seq, body }).await?;
    // No longer than a hold lasts, and a moment for the release to come.
    let ask = match next(stream, Duration::from_millis(MAX_HOLD_MS.into()) + PROMPT).await? {
        None => return Ok(format!("{held}, and closed without a release")),
        Some(Ok(ask)) => ask,
        Some(Err(why)) => return refuse(stream, 0, Refusal::Protocol(why)).await,
    };
    if ask.body != Question::Release {
        return refuse(stream, ask.n, Refusal::Protocol("after a hold comes its release and nothing else".into())).await;
    }
    let (seq, body) = volume.release(conn).await;
    let end = format!("{held}, and released it: {body:?}");
    send(stream, Answer { n: ask.n, seq, body }).await?;
    Ok(end)
}

/// The next question, `None` if the caller closed the connection instead, or
/// what is wrong with what it sent.
async fn next(stream: &mut TcpStream, within: Duration) -> io::Result<Option<Result<Ask, String>>> {
    let read = async {
        let mut prefix = [0; PREFIX];
        if stream.read(&mut prefix[..1]).await? == 0 {
            return Ok(None);
        }
        stream.read_exact(&mut prefix[1..]).await?;
        let length = match length(prefix) {
            Ok(length) => length,
            Err(error) => return Ok(Some(Err(error.to_string()))),
        };
        // A buffer of its own and of just this size: the store keeps a write's data in it.
        let mut payload = vec![0; length];
        stream.read_exact(&mut payload).await?;
        Ok(Some(Ask::decode(Bytes::from(payload)).map_err(|error| error.to_string())))
    };
    timeout(within, read).await.unwrap_or_else(|_| Err(ErrorKind::TimedOut.into()))
}

async fn send(stream: &mut TcpStream, answer: Answer) -> io::Result<()> {
    let bytes = answer.encode()?;
    timeout(PROMPT, stream.write_all(&bytes)).await.unwrap_or_else(|_| Err(ErrorKind::TimedOut.into()))
}

/// Says why and ends the connection.
async fn refuse(stream: &mut TcpStream, n: u64, refusal: Refusal) -> io::Result<String> {
    let end = format!("REFUSED: {refusal:?}");
    send(stream, Answer { n, seq: 0, body: Err(refusal) }).await?;
    Ok(end)
}
