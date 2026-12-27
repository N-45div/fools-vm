//! fools-host: the process a virtax worker runs for `[[cluster.host_services]]`.

use anyhow::{Context, Result};
use fools_host::flags::{Config, Flags};
use fools_host::{server, volume::Volume, worker::Worker};
use tokio::net::TcpListener;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    let flags = Flags::parse(std::env::args().skip(1))?;
    let text = std::fs::read_to_string(&flags.config).with_context(|| format!("cannot read {}", flags.config.display()))?;
    let config = Config::parse(&text)?;
    let path = config.store_beside(&flags.config);
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory).with_context(|| format!("cannot make {}", directory.display()))?;
    }
    let volume = Volume::open(&path).with_context(|| format!("cannot open the volume at {}", path.display()))?;
    let found = volume.recovery();
    println!("fools-host serves {}: {} commits, {} bytes of a torn end cut off", path.display(), found.commits, found.truncated_bytes);
    let listener =
        TcpListener::bind((flags.listen, config.port)).await.with_context(|| format!("cannot listen on {}:{}", flags.listen, config.port))?;
    println!("fools-host {} listens on {}", env!("CARGO_PKG_VERSION"), listener.local_addr()?);
    server::serve(listener, Worker::at(flags.worker), volume).await;
    Ok(())
}
