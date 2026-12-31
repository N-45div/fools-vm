//! fools-guest: the program virtax's init runs in a machine for
//! `[[cluster.guest_services]]`, as `fools-guest serve SOCKET`. Its other words
//! are tools for the experiments in `scripts/`.

use anyhow::{Context, Result};
use fools_guest::{service, tools};
use fools_proto::handoff::Plan;
use std::path::Path;

const USAGE: &str = "usage: fools-guest serve SOCKET
       fools-guest hold FILE LOG
       fools-guest bench FILE COUNT
       fools-guest cut HOST:PORT SECONDS FILE MACHINE...
       fools-guest witness FILE JOURNAL OTHER STOP REST_US
       fools-guest agent DIR JOURNAL ME TEAM TASKS HOPS PATIENCE REST_US
       fools-guest appends FILE COUNT sync|plain";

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
        ["cut", host, seconds, file, ref machines @ ..] if !machines.is_empty() => {
            let machines = machines.iter().map(|machine| machine.to_string()).collect();
            tools::cut(host.parse().context(USAGE)?, seconds.parse().context(USAGE)?, Path::new(file), machines)
        }
        ["witness", file, journal, other, stop, rest] => {
            let rest = std::time::Duration::from_micros(rest.parse().context(USAGE)?);
            tools::witness(Path::new(file), Path::new(journal), Path::new(other), Path::new(stop), rest)
        }
        ["agent", dir, journal, me, team, tasks, hops, patience, rest] => {
            let plan = Plan { team: team.parse().context(USAGE)?, tasks: tasks.parse().context(USAGE)?, hops: hops.parse().context(USAGE)? };
            let rest = std::time::Duration::from_micros(rest.parse().context(USAGE)?);
            tools::agent(Path::new(dir), Path::new(journal), me.parse().context(USAGE)?, plan, patience.parse().context(USAGE)?, rest)
        }
        ["appends", file, count, how @ ("sync" | "plain")] => {
            println!("{}", tools::appends(Path::new(file), count.parse().context(USAGE)?, how == "sync")?);
            Ok(())
        }
        _ => anyhow::bail!(USAGE),
    }
}
