//! A host service in this process, for tests that speak to it over loopback: the
//! real server on a real log, asking a stand-in for the worker, on a real unix
//! socket, which machine has an address. Machines are told apart as they are on
//! a worker, by the address they call from: here 127.0.0.2, 127.0.0.3 and so on.
#![allow(dead_code)] // each test program uses a part of it

use fools_guest::client::{Client, Options};
use fools_guest::events::Events;
use fools_host::volume::Volume;
use fools_host::{server, worker::Worker};
use fools_proto::cluster::hosted_server::{Hosted, HostedServer};
use fools_proto::cluster::{HostedCallRequest, HostedChunk, Placed, WhoIsRequest};
use fools_store::{BranchId, BranchInfo, LogStore, Record, Store};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::{TcpListener, UnixListener};
use tokio::runtime::Runtime;
use tokio_stream::wrappers::UnixListenerStream;
use tonic::{Request, Response, Status, Streaming};

/// A directory of a test's own, gone when dropped.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(tag: &str) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("fools-{tag}-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The machines a worker has, by address, and how long it takes to say so.
#[derive(Clone, Default)]
pub struct Machines {
    placed: Arc<Mutex<HashMap<String, Placed>>>,
    /// Taken by the next question only.
    slow: Arc<Mutex<Duration>>,
    /// How often it was asked.
    asked: Arc<AtomicU64>,
}

impl Machines {
    pub fn place(&self, address: IpAddr, id: &str, from: Option<&str>) {
        let placed = Placed { id: id.into(), name: format!("name-of-{id}"), from: from.map(Into::into), ..Placed::default() };
        self.placed.lock().unwrap().insert(address.to_string(), placed);
    }

    pub fn slow_once(&self, by: Duration) {
        *self.slow.lock().unwrap() = by;
    }

    /// How often the host has asked who has an address.
    pub fn asked(&self) -> u64 {
        self.asked.load(Ordering::SeqCst)
    }
}

#[tonic::async_trait]
impl Hosted for Machines {
    type CallStream = tokio_stream::Empty<Result<HostedChunk, Status>>;

    async fn who_is(&self, request: Request<WhoIsRequest>) -> Result<Response<Placed>, Status> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let slow = std::mem::take(&mut *self.slow.lock().unwrap());
        tokio::time::sleep(slow).await;
        let placed = self.placed.lock().unwrap().get(&request.into_inner().address).cloned();
        placed.map(Response::new).ok_or_else(|| Status::not_found("no machine on this worker has this address"))
    }

    async fn call(&self, _: Request<Streaming<HostedCallRequest>>) -> Result<Response<Self::CallStream>, Status> {
        Err(Status::unimplemented("not in these tests"))
    }
}

struct Running {
    runtime: Runtime,
    volume: Volume,
}

pub struct Host {
    pub at: SocketAddr,
    pub machines: Machines,
    dir: Scratch,
    running: Option<Running>,
}

/// The address of the `n`th machine, 2 or more.
pub fn address(n: u8) -> IpAddr {
    IpAddr::from([127, 0, 0, n])
}

/// An address for a host that no other host of this process has. A host that is stopped keeps its port for
/// when it serves again, and at an address of its own no other host is given that port meanwhile.
fn own_address() -> IpAddr {
    static HOSTS: AtomicU16 = AtomicU16::new(1);
    let [high, low] = HOSTS.fetch_add(1, Ordering::Relaxed).to_be_bytes();
    IpAddr::from([127, 1, high, low])
}

impl Host {
    /// A new volume, and machines `mch_2` to `mch_250` at their addresses.
    pub fn start(tag: &str) -> Self {
        let machines = Machines::default();
        for n in 2..=250 {
            machines.place(address(n), &format!("mch_{n}"), None);
        }
        let mut host = Self { at: SocketAddr::new(own_address(), 0), machines, dir: Scratch::new(tag), running: None };
        host.resume();
        host
    }

    /// Opens the log and serves, at the address it had before if it had one.
    pub fn resume(&mut self) {
        let path = self.dir.0.join("volume.log");
        let volume = loop {
            match Volume::open(&path) {
                Ok(volume) => break volume,
                // The committer of the host before is about to end.
                Err(fools_store::Error::Locked) => std::thread::sleep(Duration::from_millis(5)),
                Err(error) => panic!("{error}"),
            }
        };
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let socket = self.dir.0.join("worker.sock");
        let _ = std::fs::remove_file(&socket);
        let (at, machines, served) = (self.at, self.machines.clone(), volume.clone());
        self.at = runtime.block_on(async move {
            let worker = UnixListener::bind(&socket).unwrap();
            let hosted = tonic::transport::Server::builder().add_service(HostedServer::new(machines));
            tokio::spawn(hosted.serve_with_incoming(UnixListenerStream::new(worker)));
            let listener = TcpListener::bind(at).await.unwrap();
            let at = listener.local_addr().unwrap();
            tokio::spawn(server::serve(listener, Worker::at(socket), served));
            at
        });
        self.running = Some(Running { runtime, volume });
    }

    /// Ends every connection at once, as the end of the process does.
    pub fn stop(&mut self) {
        let Running { runtime, volume } = self.running.take().unwrap();
        runtime.shutdown_timeout(Duration::from_secs(5));
        drop(volume);
    }

    pub fn volume(&self) -> &Volume {
        &self.running.as_ref().unwrap().volume
    }

    /// Everything committed on the main branch.
    pub fn history(&self) -> Vec<Record> {
        self.history_of(BranchId::MAIN)
    }

    /// Everything in a branch's history, what it has from its parent included.
    pub fn history_of(&self, branch: BranchId) -> Vec<Record> {
        self.look(|store| store.tail(branch, 0, usize::MAX).unwrap())
    }

    /// The main branch and the machines' branches. Not the one that holds the volume's name, which is nobody's.
    pub fn branches(&self) -> Vec<BranchInfo> {
        let named = |branch: &BranchInfo| fools_host::volume::named(branch.key.as_deref()).is_some();
        self.look(|store| store.branches()).into_iter().filter(|branch| !named(branch)).collect()
    }

    /// The whole log read again as `fools-host check` reads a copy of one; panics if it is not sound.
    pub fn recount(&self) -> fools_host::check::Report {
        let report = self.look(|store| fools_host::check::check(store).unwrap());
        assert!(report.sound(), "the recount finds {} faults: {:#?}", report.found(), report.faults);
        report
    }

    pub fn look<T>(&self, at: impl FnOnce(&LogStore) -> T) -> T {
        let running = self.running.as_ref().unwrap();
        running.runtime.block_on(async { at(&*running.volume.store().await) })
    }

    /// The daemon's part that speaks to the host, in machine `n`.
    pub fn client(&self, n: u8) -> Client {
        client(self.at, n, Duration::from_secs(20), Arc::default())
    }
}

/// `mark` stands for the comeback page's `sequence`.
pub fn client(host: SocketAddr, n: u8, patience: Duration, mark: Arc<AtomicU64>) -> Client {
    let options = Options { host, local: Some(address(n)), patience };
    Client::new(options, move || mark.load(Ordering::SeqCst), Arc::new(Events::default()))
}

/// The daemon in machine `n`, started from a point of `parent` taken now: its memory, with another `sequence`.
pub fn fork(parent: &Client, host: SocketAddr, n: u8, sequence: u64) -> Client {
    let options = Options { host, local: Some(address(n)), patience: Duration::from_secs(20) };
    parent.carried_on(options, move || sequence, Arc::new(Events::default()))
}
