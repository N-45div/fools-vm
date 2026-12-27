//! Prints commit throughput, branch cost by volume size, memory per branch, and
//! what a long chain of branches costs. Run it with `cargo run --release --example bench [folder]`; the
//! folder is where the logs go, and its disk decides the synced numbers.

use fools_store::*;
use std::hint::black_box;
use std::path::Path;
use std::time::{Duration, Instant};

const MIB: usize = 1 << 20;
/// Set to a size in MiB to measure only branching on a volume of that size.
const BRANCHES_ONLY: &str = "FOOLS_STORE_BENCH_BRANCHES";
/// Set to a number of branches to measure only a chain that deep.
const DEPTH_ONLY: &str = "FOOLS_STORE_BENCH_DEPTH";
/// Pages in the file that the chains work on, all written on the main branch.
const CHAIN_PAGES: u64 = 1_000;
/// One-page writes spread evenly over the branches of a chain.
const CHAIN_OPS: u64 = 10_000;

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    // Memory is measured in a process of its own: here it would be hidden by
    // the reuse of memory that earlier measurements freed.
    if let Some(mib) = std::env::var_os(BRANCHES_ONLY) {
        let mib = mib.to_string_lossy().parse()?;
        let mut store = MemStore::new();
        fill(&mut store, mib)?;
        return Ok(branches(&format!("{mib} MiB"), &mut store)?);
    }
    let base = std::env::args_os().nth(1).map_or_else(std::env::temp_dir, Into::into);
    let dir = base.join(format!("fools-store-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let done = match std::env::var_os(DEPTH_ONLY) {
        Some(depth) => chain(&dir.join("chain"), depth.to_string_lossy().parse()?),
        None => run(&dir),
    };
    std::fs::remove_dir_all(&dir)?;
    Ok(done?)
}

fn run(dir: &Path) -> Result<()> {
    println!("commit throughput, 4 KiB writes at random pages of a 64 MiB file");
    throughput("memory", &mut MemStore::new(), 100_000, 1)?;
    let open = |name: &str, sync| LogStore::open_with(dir.join(name), Options { sync, ..Options::default() });
    throughput("log, no fsync", &mut open("a", false)?, 50_000, 1)?;
    throughput("log, fsync each", &mut open("b", true)?, 2_000, 1)?;
    throughput("log, fsync per 16", &mut open("c", true)?, 16_000, 16)?;
    throughput("log, fsync per 64", &mut open("d", true)?, 32_000, 64)?;

    println!("\nbranching in memory: per call, 1,000 calls, by volume content");
    for mib in [1, 100, 1024] {
        std::process::Command::new(std::env::current_exe()?).env(BRANCHES_ONLY, mib.to_string()).status()?;
    }

    println!("\nbranching with a log (each branch is one synced record)");
    let path = dir.join("e");
    let mut store = LogStore::open(&path)?;
    fill(&mut store, 100)?;
    branches("100 MiB", &mut store)?;
    drop(store);
    let start = Instant::now();
    let store = LogStore::open(&path)?;
    println!("  reopen of that log: {:?}, {:?}", start.elapsed(), store.recovery());
    drop(store);

    println!("\nchains of branches: {CHAIN_PAGES} pages written on main, then {CHAIN_OPS} one-page writes shared evenly by the branches");
    println!("times are median (10th to 90th percentile); log without fsync");
    for depth in [1, 10, 100, 1000] {
        std::process::Command::new(std::env::current_exe()?).arg(dir).env(DEPTH_ONLY, depth.to_string()).status()?;
    }
    Ok(())
}

/// Measure at the end of a chain of `depth` branches, each made at the tip of
/// the one before. The operations, the versions they get and the file they
/// leave are the same for every depth; only where the branch points lie differs.
fn chain(path: &Path, depth: u64) -> Result<()> {
    if depth == 0 || !CHAIN_OPS.is_multiple_of(depth) {
        return Err(Error::InvalidArgument("the depth must divide the number of operations"));
    }
    let open = || LogStore::open_with(path, Options { sync: false, ..Options::default() });
    // Every write has other bytes, and none of them depend on the depth.
    let write = |ino, n: u64| {
        let data = n.to_le_bytes().repeat(PAGE_SIZE / 8).into();
        Op::Write { ino, offset: n % CHAIN_PAGES * PAGE_SIZE as u64, data }
    };

    let empty = resident();
    let mut store = open()?;
    let ino = create(&mut store)?;
    let mut tip = BranchId::MAIN;
    for n in 1..=CHAIN_PAGES + CHAIN_OPS {
        let done = n.saturating_sub(CHAIN_PAGES + 1);
        if n > CHAIN_PAGES && done.is_multiple_of(CHAIN_OPS / depth) {
            tip = store.branch(tip, store.tip(tip)?, &format!("link-{n}"))?;
        }
        store.commit(request(tip, n, write(ino, n)))?;
    }
    let built = resident().saturating_sub(empty);
    let newest = Version { branch: tip, seq: store.tip(tip)? };
    println!("  depth {depth}: {} branches, tip at version {}, log of {} bytes", store.branches().len(), newest.seq, std::fs::metadata(path)?.len());

    // Version 1 made the file and version 2 wrote page 1, both on main.
    let oldest = Version { seq: 2, ..newest };
    let page = PAGE_SIZE as u64;
    calls("read 4 KiB, tip", || store.read(black_box(newest), ino, page, PAGE_SIZE).map(|d| d.len() == PAGE_SIZE))?;
    calls("lookup, tip", || store.lookup(black_box(newest), ROOT_INO, b"f").map(|a| a.ino == ino))?;
    calls("read 4 KiB, oldest", || store.read(black_box(oldest), ino, page, PAGE_SIZE).map(|d| d.len() == PAGE_SIZE))?;
    for (name, n) in [("duplicate, newest", CHAIN_PAGES + CHAIN_OPS), ("duplicate, oldest", 1)] {
        let again = request(tip, n, write(ino, n));
        calls(name, || store.commit(again.clone()).map(|done| done.duplicate && done.seq == n + 1))?;
    }

    // Before the commits below, which would add to the history.
    drop(store);
    let mut times = Vec::new();
    for _ in 0..15 {
        let start = Instant::now();
        let store = open()?;
        times.push(start.elapsed());
        drop(black_box(store));
    }
    spread("reopen the log", times);

    let mut store = open()?;
    let more: Vec<Request> = (1..=5_000).map(|n| request(tip, CHAIN_PAGES + CHAIN_OPS + n, write(ino, n))).collect();
    let mut times = Vec::with_capacity(more.len());
    for r in more {
        let start = Instant::now();
        store.commit(r)?;
        times.push(start.elapsed());
    }
    spread("commit 4 KiB, tip", times);
    println!("    {:<20} {:>10.1} MiB", "resident memory", built as f64 / MIB as f64);
    Ok(())
}

/// Time a call that changes nothing: 1,000 samples of 100 calls each, since one
/// call is too short for the clock.
fn calls(name: &str, mut call: impl FnMut() -> Result<bool>) -> Result<()> {
    let mut times = Vec::new();
    for _ in 0..1_000 {
        let start = Instant::now();
        for _ in 0..100 {
            if !black_box(call()?) {
                return Err(Error::InvalidArgument("a measured call gave a wrong answer"));
            }
        }
        times.push(start.elapsed() / 100);
    }
    spread(name, times);
    Ok(())
}

fn spread(name: &str, mut times: Vec<Duration>) {
    times.sort();
    let us = |part: usize| times[(times.len() - 1) * part / 10].as_secs_f64() * 1e6;
    println!("    {name:<20} {:>10.3} us ({:.3} to {:.3}, n={})", us(5), us(1), us(9), times.len());
}

fn request(branch: BranchId, counter: u64, op: Op) -> Request {
    Request { branch, id: OpId { session: 1, counter }, time_ns: 0, op }
}

fn create(store: &mut dyn Store) -> Result<Ino> {
    let op = Op::Create { parent: ROOT_INO, name: "f".into(), mode: 0o644 };
    match store.commit(request(BranchId::MAIN, 0, op))?.result {
        OpResult::Created(ino) => Ok(ino),
        _ => Err(Error::InvalidArgument("create made no inode")),
    }
}

/// One file of `mib` MiB, written 1 MiB at a time.
fn fill(store: &mut dyn Store, mib: usize) -> Result<Ino> {
    let ino = create(store)?;
    for n in 0..mib {
        let data = vec![n as u8 | 1; MIB].into();
        let op = Op::Write { ino, offset: (n * MIB) as u64, data };
        store.commit(request(BranchId::MAIN, n as u64 + 1, op))?;
    }
    Ok(ino)
}

fn throughput(name: &str, store: &mut dyn Store, ops: u64, batch: u64) -> Result<()> {
    let ino = create(store)?;
    let start = Instant::now();
    for first in (1..=ops).step_by(batch as usize) {
        let requests = (first..first + batch)
            .map(|n| {
                let page = n.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 50;
                let data = vec![n as u8; PAGE_SIZE].into();
                let op = Op::Write { ino, offset: page * PAGE_SIZE as u64, data };
                request(BranchId::MAIN, n, op)
            })
            .collect();
        for done in store.commit_batch(requests)? {
            done?;
        }
    }
    let took = start.elapsed().as_secs_f64();
    let each = took * 1e6 / ops as f64;
    println!("  {name:<18} {:>9.0} commits/s  {each:>8.1} us each", ops as f64 / took);
    Ok(())
}

fn branches(name: &str, store: &mut dyn Store) -> Result<()> {
    let at = store.tip(BranchId::MAIN)?;
    let mut times = Vec::new();
    let mut ids = Vec::new();
    let before = resident();
    for n in 0..1000 {
        let key = format!("machine-{n}");
        let start = Instant::now();
        ids.push(store.branch(BranchId::MAIN, at, &key)?);
        times.push(start.elapsed());
    }
    let made = resident();
    for (n, id) in ids.into_iter().enumerate() {
        let data = vec![n as u8; PAGE_SIZE].into();
        store.commit(request(id, 1 << 32, Op::Write { ino: 2, offset: 0, data }))?;
    }
    let written = resident();
    times.sort();
    let total: Duration = times.iter().sum();
    let (median, max) = (times[times.len() / 2], times[times.len() - 1]);
    println!("  {name:<9} median {median:?}, max {max:?}, all 1,000 {total:?}");
    if std::env::var_os(BRANCHES_ONLY).is_some() {
        println!(
            "            bytes per branch: {} empty, {} after one {PAGE_SIZE}-byte write",
            made.saturating_sub(before) / 1000,
            written.saturating_sub(before) / 1000,
        );
    }
    Ok(())
}

/// Resident memory of this process in bytes, from `/proc`; 0 where there is
/// none. Page-granular, so only differences over many branches mean anything.
fn resident() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find_map(|l| l.strip_prefix("VmRSS:")).unwrap_or("0 kB");
    line.trim().trim_end_matches(" kB").parse::<u64>().unwrap_or(0) * 1024
}
