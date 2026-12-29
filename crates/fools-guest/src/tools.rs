//! Programs the experiments run inside a machine, where busybox has nothing that
//! would do: `hold` keeps a file open and in use, `bench` times reads. And one that
//! is no experiment's alone: `cut` holds the machine's branch of the volume still
//! while a fleet of machines is captured.

use crate::clock;
use crate::link::Link;
use anyhow::{Context, Result};
use fools_proto::wire::{Question, Reply, MAX_HOLD_MS};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::net::SocketAddr;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::Duration;
use std::time::Instant;

/// A pause between two rounds worth a line.
const GAP: u64 = 5_000_000;

/// Opens `path` once, made if missing, and for ever writes a count to it and reads it back
/// through that one handle, about 1000 times a second. Appends errors, pauses
/// and jumps of the wall clock to `log`, and keeps its last count in `log` with
/// the extension `state`.
pub fn hold(path: &Path, log: &Path) -> Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    let mut log_file = OpenOptions::new().create(true).append(true).open(log)?;
    let state = log.with_extension("state");
    let mut say = move |mono: u64, text: String| -> Result<()> {
        let line = format!("{}.{:06} {text}\n", mono / 1_000_000_000, mono / 1000 % 1_000_000);
        print!("hold: {line}");
        log_file.write_all(line.as_bytes()).context("cannot write the log")
    };
    say(clock::mono(), format!("pid {} holds {}", std::process::id(), path.display()))?;
    let mut before = clock::mono();
    let mut offset = clock::wall() as i64 - before as i64;
    let (mut errors, mut last_error) = (0u64, None);
    for count in 1u64.. {
        let error = once(&file, count).err().map(|error| error.to_string());
        let mono = clock::mono();
        if mono - before > GAP {
            say(mono, format!("count {count}: {} us since the round before", (mono - before) / 1000))?;
        }
        let moved = clock::wall() as i64 - clock::mono() as i64;
        if (moved - offset).abs() > GAP as i64 {
            say(mono, format!("count {count}: the wall clock moved by {} us", (moved - offset) / 1000))?;
            offset = moved;
        }
        errors += u64::from(error.is_some());
        if error != last_error {
            say(mono, format!("count {count}: {}", error.as_deref().unwrap_or("works again")))?;
            last_error = error;
        }
        if count % 100 == 0 {
            std::fs::write(&state, format!("count={count} errors={errors}\n"))?;
        }
        before = mono;
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

/// Holds still the branch this machine is on, for the captures of `machines`, until `file`
/// is there or `seconds` have passed, then releases it. Says what the host said to each: first
/// `held token=T branch=B at=V`, then `released intact=I told=M,M,...`. The captures are
/// one cut if the hold was intact and every machine was told; whoever starts the points
/// looks at that first, and captures again if not.
///
/// Speaks to the host itself, on a connection of its own beside the daemon's: so the hold
/// ends with this process, whatever ends it.
pub fn cut(host: SocketAddr, seconds: f64, file: &Path, machines: Vec<String>) -> Result<()> {
    const ANSWER: Duration = Duration::from_secs(5);
    // The host holds no longer than that, and waits for the release only a little longer.
    let for_ms = (seconds * 1000.0).clamp(0.0, f64::from(MAX_HOLD_MS)) as u32;
    anyhow::ensure!(for_ms > 0, "a hold of no time holds nothing: {seconds} seconds");
    anyhow::ensure!(!file.exists(), "{} is there already, and would end the hold at once", file.display());
    let mut link = Link::open(host, None, ANSWER).with_context(|| format!("cannot reach the volume's host at {host}"))?;
    let word = match link.ask(0, Question::Knock, ANSWER, || true)?.body {
        Ok(Reply::Word(word)) => word,
        other => anyhow::bail!("the knock was answered {other:?}"),
    };
    let begun = Instant::now();
    let answer = link.ask(0, Question::Hold { word, machines, for_ms }, ANSWER, || true)?;
    let Ok(Reply::Held { token, branch }) = answer.body else { anyhow::bail!("the hold was answered {:?}", answer.body) };
    println!("held token={token:032x} branch={} at={}", branch.0, answer.seq);
    std::io::stdout().flush()?;
    while !file.exists() && begun.elapsed() < Duration::from_millis(for_ms.into()) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let answer = link.ask(0, Question::Release, ANSWER, || true)?;
    let Ok(Reply::Released { intact, told }) = answer.body else { anyhow::bail!("the release was answered {:?}", answer.body) };
    println!("released intact={intact} told={} after={}ms", told.join(","), begun.elapsed().as_millis());
    Ok(())
}

fn once(file: &File, count: u64) -> std::io::Result<()> {
    let wrote = format!("{count:020}");
    file.write_all_at(wrote.as_bytes(), 0)?;
    let mut read = [0; 20];
    file.read_exact_at(&mut read, 0)?;
    if read != wrote.as_bytes() {
        return Err(std::io::Error::other(format!("wrote {wrote}, read {}", String::from_utf8_lossy(&read))));
    }
    Ok(())
}

/// Times `count` reads of 4 KiB at the start of `path`.
pub fn bench(path: &Path, count: usize) -> Result<String> {
    let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut bytes = [0; 4096];
    let times = time(count, || {
        let got = file.read_at(&mut bytes, 0)?;
        anyhow::ensure!(got == bytes.len(), "a read of {got} bytes");
        Ok(())
    })?;
    Ok(format!("{} {}", path.display(), summary(times)))
}

fn time(count: usize, mut once: impl FnMut() -> Result<()>) -> Result<Vec<u64>> {
    for _ in 0..count / 10 {
        once()?;
    }
    (0..count)
        .map(|_| {
            let begun = clock::mono();
            once()?;
            Ok(clock::mono() - begun)
        })
        .collect()
}

fn summary(mut times: Vec<u64>) -> String {
    times.sort_unstable();
    let last = times.len().saturating_sub(1);
    let at = |per_mille: usize| times.get((times.len() * per_mille / 1000).min(last)).copied().unwrap_or(0) as f64 / 1000.0;
    let (min, p50, p90, p99, max) = (at(0), at(500), at(900), at(990), at(1000));
    format!("n={} min={min:.1}us p50={p50:.1}us p90={p90:.1}us p99={p99:.1}us max={max:.1}us", times.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_picks_the_middle_and_the_tail() {
        let text = summary((1..=1000).rev().map(|n| n * 1000).collect());
        assert_eq!(text, "n=1000 min=1.0us p50=501.0us p90=901.0us p99=991.0us max=1000.0us");
        assert!(summary(Vec::new()).starts_with("n=0"));
    }
}
