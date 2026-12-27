//! Asks the worker, on the socket it names with `--worker=`, which of its
//! machines has an address. Nothing is kept: a fork's address or an address
//! given out again must never be answered from memory.

use fools_proto::cluster::hosted_client::HostedClient;
use fools_proto::cluster::WhoIsRequest;
use fools_proto::wire::Who;
use hyper_util::rt::TokioIo;
use std::net::IpAddr;
use std::path::PathBuf;
use tokio::net::UnixStream;
use tonic::transport::{Channel, Endpoint, Uri};

#[derive(Clone)]
pub struct Worker(HostedClient<Channel>);

impl Worker {
    /// A client that connects when first asked, and again whenever the worker restarted.
    pub fn at(socket: PathBuf) -> Self {
        let channel = Endpoint::from_static("http://worker").connect_with_connector_lazy(tower::service_fn(move |_: Uri| {
            let socket = socket.clone();
            async move { UnixStream::connect(socket).await.map(TokioIo::new) }
        }));
        Self(HostedClient::new(channel))
    }

    pub async fn who_is(&self, address: IpAddr) -> Result<Who, String> {
        let request = WhoIsRequest { address: address.to_canonical().to_string() };
        match self.0.clone().who_is(request).await {
            Ok(placed) => {
                let placed = placed.into_inner();
                Ok(Who { id: placed.id, name: placed.name, from: placed.from })
            }
            Err(status) => Err(format!("{:?}: {}", status.code(), status.message())),
        }
    }
}
