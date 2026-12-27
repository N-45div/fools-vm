//! fools-guest: the program virtax's init runs in a machine for
//! `[[cluster.guest_services]]`, as `fools-guest serve SOCKET`. Its other words
//! are tools for the experiments in `scripts/`.

use anyhow::{Context, Result};
use fools_guest::{service, tools};
use std::path::Path;

const USAGE: &str = "usage: fools-guest serve SOCKET
       fools-guest hold FILE LOG
       fools-guest bench FILE COUNT";

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match words[..] {
        ["serve", socket] => {
            let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
            runtime.block_on(service::serve(Path::new(socket)))
        }
        ["hold", file, log] => tools::hold(Path::new(file), Path::new(log)),
        ["bench", file, count] => {
            println!("{}", tools::bench(Path::new(file), count.parse().context(USAGE)?)?);
            Ok(())
        }
        _ => anyhow::bail!(USAGE),
    }
}
