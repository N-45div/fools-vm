//! What the daemon's parts share.

use crate::client::Client;
use crate::clock;
use crate::comeback::Page;
use crate::config::Config;
use crate::events::Events;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// What init has said.
#[derive(Default)]
struct Said {
    machine: String,
    configured: u64,
    hooks: Vec<String>,
}

pub struct State {
    pub events: Arc<Events>,
    /// Absent where `/dev/mem` gives no comeback page; why is in the events.
    pub page: Option<Arc<Page>>,
    config: OnceLock<Config>,
    /// The volume, once the config said where its host is.
    client: OnceLock<Arc<Client>>,
    said: Mutex<Said>,
}

impl State {
    pub fn new() -> Self {
        let events = Arc::new(Events::default());
        let page = Page::open().inspect_err(|error| events.add("page-unavailable", error.to_string())).ok().map(Arc::new);
        if let Some(told) = page.as_ref().and_then(|page| page.told()) {
            events.add("page-mapped", format!("{told:?}"));
        }
        Self { events, page, config: OnceLock::new(), client: OnceLock::new(), said: Mutex::default() }
    }

    fn said(&self) -> std::sync::MutexGuard<'_, Said> {
        self.said.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes a `Configure`; says whether it is the first, the one that is acted on.
    pub fn configured(&self, machine: &str, config: Config) -> bool {
        let mut said = self.said();
        said.machine = machine.to_owned();
        said.configured += 1;
        drop(said);
        self.config.set(config).is_ok()
    }

    pub fn hooked(&self, moment: &str) {
        self.said().hooks.push(moment.to_owned());
    }

    /// The first config given.
    pub fn config(&self) -> Option<&Config> {
        self.config.get()
    }

    /// Tells the memory this daemon runs in: changes when it is carried on from a point.
    pub fn sequence(&self) -> impl Fn() -> u64 + Send + Sync + 'static {
        let page = self.page.clone();
        move || page.as_ref().map_or(0, |page| page.sequence())
    }

    pub fn connect(&self, client: Arc<Client>) {
        // Set once: only the first config is acted on.
        let _ = self.client.set(client);
    }

    pub fn client(&self) -> Option<&Arc<Client>> {
        self.client.get()
    }

    pub fn status(&self) -> String {
        let said = self.said();
        let status = json!({
            "pid": std::process::id(),
            "machine": said.machine,
            "configured": said.configured,
            "hooks": said.hooks,
            "volume": self.client().map(|client| volume(client)),
            "page": self.page.as_ref().and_then(|page| page.told()),
            "config": self.config(),
            "mono": clock::mono(),
            "wall": clock::wall(),
        });
        format!("{status:#}\n")
    }
}

/// What the host told this daemon of itself. The `machine` beside it is only what init said.
/// In a fork all of it is null until the fork's own hello is answered: what its parent was told is not shown.
fn volume(client: &Client) -> Value {
    let (attached, refused) = match client.greeted() {
        Some(Ok(attached)) => (Some(attached), None),
        Some(Err(refusal)) => (None, Some(refusal)),
        None => (None, None),
    };
    let who = attached.as_ref().map(|attached| &attached.who);
    let origin = attached.as_ref().and_then(|attached| attached.origin);
    json!({
        // The volume's own name, and the session this memory was given; null where the host has not said yet.
        "id": attached.as_ref().map(|attached| format!("{:032x}", attached.volume)),
        "session": client.session().map(|session| format!("{session:032x}")),
        "seen": client.seen(),
        "collisions": client.collisions(),
        "machine": who.map(|who| &who.id),
        "name": who.map(|who| &who.name),
        "from": who.and_then(|who| who.from.as_ref()),
        "branch": attached.as_ref().map(|attached| attached.branch.0),
        // Where a fork's branch was cut; null on the main branch.
        "origin": origin.map(|origin| json!({ "branch": origin.branch.0, "version": origin.seq })),
        "refused": refused.as_ref().map(|refusal| format!("{refusal:?}")),
        // The cut this memory would say in a hello now: its machine is one of a fleet being captured.
        "held": client.held().map(|cut| json!({ "token": format!("{:032x}", cut.token), "version": cut.at })),
    })
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}
