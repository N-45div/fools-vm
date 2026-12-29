//! The gRPC side: what init calls (`virtax.init.Guest`) and Foolscap's own calls
//! (`fools.guest.Daemon`), on the socket init names. The first `Configure`
//! mounts the volume and starts the watch.

use crate::client::{told, Client, Options};
use crate::config::Config;
use crate::files::Files;
use crate::state::State;
use crate::{mount, watch};
use anyhow::{Context, Result};
use fools_proto::daemon::daemon_server::{Daemon, DaemonServer};
use fools_proto::daemon::{TextAnswer, TextRequest};
use fools_proto::init::guest_server::{Guest, GuestServer};
use fools_proto::init::{ConfigureAnswer, ConfigureRequest, Hook, HookAnswer, HookRequest};
use fuser::BackgroundSession;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::net::UnixListener;
use tokio::signal::unix::{signal, SignalKind};
use tokio_stream::wrappers::UnixListenerStream;
use tonic::{Request, Response, Status};

/// How long the host service is asked for within a hook, of the 5 s init waits.
const IN_A_HOOK: Duration = Duration::from_secs(2);

#[derive(Clone)]
struct Service {
    state: Arc<State>,
    /// The mount, for as long as the daemon runs.
    session: Arc<Mutex<Option<BackgroundSession>>>,
}

impl Service {
    fn begin(&self, config: &Config) -> Result<()> {
        // Without the page a fork would go on as its parent, on its parent's branch and in its
        // parent's session, and nothing here could notice. Why there is none is in the events.
        anyhow::ensure!(self.state.page.is_some(), "no comeback page: a fork could not be told from its parent, so the volume is not mounted");
        let options = Options { host: config.host, local: config.local, patience: Duration::from_millis(config.wait_ms) };
        let client = Arc::new(Client::new(options, self.state.sequence(), Arc::clone(&self.state.events)));
        self.state.connect(Arc::clone(&client));
        let session = mount::mount(Files::new(client)?, config)?;
        *self.session.lock().unwrap_or_else(PoisonError::into_inner) = Some(session);
        self.state.events.add("mounted", config.path.display().to_string());
        let (state, config) = (Arc::clone(&self.state), config.clone());
        std::thread::Builder::new().name("watch".into()).spawn(move || watch::run(&state, &config))?;
        Ok(())
    }
}

/// Who the host says this is, asked with a hello on a new connection.
fn who_now(client: &Client) -> String {
    let begun = Instant::now();
    let (greeted, tries) = client.greet(IN_A_HOOK);
    let said = greeted.map_or_else(|fault| format!("failed: {fault:?}"), |attached| told(&attached));
    format!("{said} after {} us, {tries} tries, seen={}", begun.elapsed().as_micros(), client.seen())
}

#[tonic::async_trait]
impl Guest for Service {
    async fn configure(&self, request: Request<ConfigureRequest>) -> Result<Response<ConfigureAnswer>, Status> {
        let request = request.into_inner();
        let why = request.why().as_str_name();
        self.state.events.add("configure", format!("machine={} why={why} config={}", request.machine, request.config));
        let config = Config::parse(&request.config).map_err(|error| Status::invalid_argument(format!("{error:#}")))?;
        if self.state.configured(&request.machine, config.clone()) {
            let service = self.clone();
            let begun = tokio::task::spawn_blocking(move || service.begin(&config)).await.map_err(|error| Status::internal(error.to_string()))?;
            begun.map_err(|error| {
                self.state.events.add("mount-failed", format!("{error:#}"));
                Status::internal(format!("{error:#}"))
            })?;
        }
        Ok(Response::new(ConfigureAnswer { configured: true }))
    }

    async fn hook(&self, request: Request<HookRequest>) -> Result<Response<HookAnswer>, Status> {
        let moment = request.into_inner().moment();
        self.state.events.add("hook", moment.as_str_name());
        self.state.hooked(moment.as_str_name());
        // Asked before the hook is answered. Before a capture, so that forks are cut at the
        // volume's present and not at the last thing this machine happened to ask. If that fails
        // the capture goes on: the cut is then older, and still one. After it, because only until
        // the answer does the cluster know the point a machine came from.
        let what = if moment == Hook::BeforeCapture { "who-before-capture" } else { "who-in-hook" };
        let state = Arc::clone(&self.state);
        let asked = tokio::task::spawn_blocking(move || {
            // Before a capture: a copy says a cut only if this hook's hello, or a later one, was
            // told it. Not in the hooks after a start: there the copy's first hello is still to
            // come, and it is that hello which says the cut.
            if let Some(client) = state.client().filter(|_| moment == Hook::BeforeCapture) {
                client.forget_held();
            }
            let said = state.client().map_or_else(|| "not configured".into(), |client| who_now(client));
            state.events.add(what, said);
        });
        asked.await.map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(HookAnswer { done: true }))
    }
}

#[tonic::async_trait]
impl Daemon for Service {
    async fn status(&self, _: Request<TextRequest>) -> Result<Response<TextAnswer>, Status> {
        Ok(Response::new(TextAnswer { text: self.state.status() }))
    }

    async fn events(&self, _: Request<TextRequest>) -> Result<Response<TextAnswer>, Status> {
        Ok(Response::new(TextAnswer { text: self.state.events.text() }))
    }

    async fn crash(&self, _: Request<TextRequest>) -> Result<Response<TextAnswer>, Status> {
        std::process::abort()
    }
}

/// Serves on `socket` until SIGTERM, then takes the mount off.
pub async fn serve(socket: &Path) -> Result<()> {
    match std::fs::remove_file(socket) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("cannot replace {}", socket.display()));
        }
        _ => {}
    }
    let mut ended = signal(SignalKind::terminate())?;
    let listener = UnixListener::bind(socket).with_context(|| format!("cannot listen on {}", socket.display()))?;
    let service = Service { state: Arc::new(State::new()), session: Arc::default() };
    service.state.events.add("listening", socket.display().to_string());
    let server = tonic::transport::Server::builder()
        .add_service(GuestServer::new(service.clone()))
        .add_service(DaemonServer::new(service.clone()))
        .serve_with_incoming(UnixListenerStream::new(listener));
    // Not a graceful end: init keeps its connection open and would hold it up.
    tokio::select! {
        served = server => served?,
        _ = ended.recv() => {}
    }
    // Detached, not joined: a file still open on the mount must not hold the machine's stop up.
    let mounted = service.session.lock().unwrap_or_else(PoisonError::into_inner).is_some();
    if let Some(config) = service.state.config().filter(|_| mounted) {
        mount::detach(&config.path).with_context(|| format!("cannot unmount {}", config.path.display()))?;
    }
    std::process::exit(0)
}
