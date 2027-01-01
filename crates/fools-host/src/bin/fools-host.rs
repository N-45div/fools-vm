//! fools-host: the process a virtax worker runs for `[[cluster.host_services]]`.
//! `fools-host check LOG` instead reads a copy of a volume's log and says whether it is sound,
//! `fools-host tree LOG` shows its branches as a tree, and `fools-host history LOG DIR` holds
//! the journals of the witnesses in DIR to it, and `fools-host handoffs LOG DIR [FILE]` those of
//! teams of agents. `fools-host diff LOG WORLD WORLD`, `fools-host bisect LOG VERSION WORLD
//! COMMAND...` and `fools-host export LOG WORLD DIR` compare worlds, find where one went wrong, and
//! write one out.

use anyhow::{Context, Result};
use fools_host::flags::{Config, Flags};
use fools_host::{server, volume::Volume, worker::Worker};
use tokio::net::TcpListener;

/// What each tool is asked with.
const USAGE: &str = "the tools read a copy of a volume's log:
  fools-host check LOG
  fools-host tree LOG
  fools-host history LOG DIR
  fools-host handoffs LOG DIR [FILE]
  fools-host diff LOG WORLD WORLD
  fools-host bisect LOG VERSION WORLD COMMAND...
  fools-host export LOG WORLD DIR
A WORLD is BRANCH or BRANCH@VERSION. VERSION is one at which COMMAND does not fail.";

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    // `fools-host check LOG` reads a copy of a volume log and says whether it is sound.
    if let [word, log] = arguments.as_slice() {
        if word == "check" {
            let sound = fools_host::check::run(std::path::Path::new(log))?;
            std::process::exit(i32::from(!sound));
        }
        if word == "tree" {
            return fools_host::tree::run(std::path::Path::new(log));
        }
    }
    if let [word, log, dir] = arguments.as_slice() {
        if word == "history" {
            let sound = fools_host::history::run(std::path::Path::new(log), std::path::Path::new(dir))?;
            std::process::exit(i32::from(!sound));
        }
    }
    if let [word, log, dir, rest @ ..] = arguments.as_slice() {
        if word == "handoffs" && rest.len() <= 1 {
            let sound = fools_host::handoffs::run(std::path::Path::new(log), std::path::Path::new(dir), rest.first().map(std::path::Path::new))?;
            std::process::exit(i32::from(!sound));
        }
    }
    match arguments.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["diff", log, a, b] => {
            let apart = !fools_host::worlds::diff(std::path::Path::new(log), a, b)?;
            std::process::exit(i32::from(apart));
        }
        ["bisect", log, from, to, _, ..] => {
            let found = fools_host::worlds::bisect(std::path::Path::new(log), from, to, &arguments[4..])?;
            std::process::exit(i32::from(!found));
        }
        ["export", log, world, dir] => return fools_host::worlds::export_to(std::path::Path::new(log), world, std::path::Path::new(dir)),
        ["check" | "tree" | "history" | "handoffs" | "diff" | "bisect" | "export", ..] => anyhow::bail!("{USAGE}"),
        _ => {}
    }
    let flags = Flags::parse(arguments.into_iter())?;
    let text = std::fs::read_to_string(&flags.config).with_context(|| format!("cannot read {}", flags.config.display()))?;
    let config = Config::parse(&text)?;
    let path = config.store_beside(&flags.config);
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory).with_context(|| format!("cannot make {}", directory.display()))?;
    }
    let volume = Volume::open_as(&path, config.plain).with_context(|| format!("cannot open the volume at {}", path.display()))?;
    let found = volume.recovery();
    println!("fools-host serves {}: {} commits, {} bytes of a torn end cut off", path.display(), found.commits, found.truncated_bytes);
    if config.plain {
        println!("fools-host gives every machine the main branch: a fork shares it with the machine it is a copy of (plain)");
    }
    let listener =
        TcpListener::bind((flags.listen, config.port)).await.with_context(|| format!("cannot listen on {}:{}", flags.listen, config.port))?;
    println!("fools-host {} listens on {}", env!("CARGO_PKG_VERSION"), listener.local_addr()?);
    server::serve(listener, Worker::at(flags.worker), volume).await;
    Ok(())
}
