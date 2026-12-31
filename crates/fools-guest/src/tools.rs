//! Programs the experiments run inside a machine, where busybox has nothing that
//! would do: `hold` keeps a file open and in use, `bench` times reads. And one that
//! is no experiment's alone: `cut` holds the machine's branch of the volume still
//! while a fleet of machines is captured. `witness` writes and reads on the volume
//! and keeps a journal of what it was answered, for `fools-host history`; `agent` is one
//! of a team that hands tasks on over the volume, for `fools-host handoffs`; `appends`
//! times appends.

use crate::clock;
use crate::comeback::Memory;
use crate::link::Link;
use anyhow::{Context, Result};
use fools_proto::handoff::{self, Agent, Call, Plan};
use fools_proto::wire::{Question, Reply, MAX_HOLD_MS};
use fools_proto::witness::{self, Entry, LINE};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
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

/// After how many appends the witness reads the other file.
const EVERY: u64 = 4;

/// Appends numbered lines to `file` on the volume through one handle, reads `other` to its end
/// after every fourth, and writes what each call returned to `journal`, which is on the
/// machine's own disk: see `fools_proto::witness`. It rests `rest` after a line. When `stop`
/// is there it reads its own file whole, says so in the journal, and ends.
///
/// The tag of its lines is drawn anew when the machine's memory was carried on, see
/// [`Memory`]; where nothing tells of that it has one tag.
pub fn witness(file: &Path, journal: &Path, other: &Path, stop: &Path, rest: Duration) -> Result<()> {
    let mut journal = OpenOptions::new().create(true).append(true).open(journal).with_context(|| format!("cannot open {}", journal.display()))?;
    let mut note = move |entry: Entry| journal.write_all(entry.text().as_bytes()).context("cannot write the journal");
    let lines = OpenOptions::new().create(true).append(true).open(file).with_context(|| format!("cannot open {}", file.display()))?;
    let mut memory = Memory::open();
    println!("{} tells whether this memory was carried on", memory.who());
    let mut tag = draw(&memory)?;
    note(Entry::Tag(tag))?;
    // The other file as far as it was read: its end, its last line, and the hash of it all.
    let (mut theirs, mut end, mut last, mut hash) = (None::<File>, 0u64, [0u8; LINE], witness::HASH_OF_NOTHING);
    let mut n = 0u64;
    while !stop.exists() {
        if memory.was_carried_on() {
            tag = draw(&memory)?;
            note(Entry::Tag(tag))?;
        }
        n += 1;
        let line = witness::line(n, tag);
        match (&lines).write(&line) {
            Ok(wrote) if wrote == LINE => note(Entry::Wrote(n))?,
            Ok(_) => note(Entry::Failed(n, 0))?,
            Err(error) => note(Entry::Failed(n, error.raw_os_error().unwrap_or(0)))?,
        }
        if n.is_multiple_of(EVERY) {
            if theirs.is_none() {
                theirs = File::open(other).ok();
            }
            if let Some(theirs) = &theirs {
                // Whole lines only: the file grows by one line in one operation, so a read ends on one.
                let mut bytes = vec![0; 64 * LINE];
                let reached = loop {
                    match theirs.read_at(&mut bytes, end) {
                        Ok(got) if got >= LINE => {
                            let whole = got - got % LINE;
                            last.copy_from_slice(&bytes[whole - LINE..whole]);
                            hash = witness::hash_on(hash, &bytes[..whole]);
                            end += whole as u64;
                        }
                        Ok(_) => break true,
                        // A read that failed found no end: nothing is said of it.
                        Err(_) => break false,
                    }
                };
                if reached && end > 0 {
                    let (count, theirs) = witness::read(&last).unwrap_or((0, 0));
                    note(Entry::Read(end, count, theirs, hash))?;
                }
            }
        }
        if !rest.is_zero() {
            std::thread::sleep(rest);
        }
    }
    // Its own file, whole, through the mount; again for a while if the host service is away.
    let mut tries = 0;
    let whole = loop {
        let mut whole = Vec::new();
        match File::open(file).and_then(|mut file| file.read_to_end(&mut whole)) {
            Ok(_) => break whole,
            Err(error) if tries == 60 => return Err(error).with_context(|| format!("cannot read {} again", file.display())),
            Err(_) => std::thread::sleep(Duration::from_secs(1)),
        }
        tries += 1;
    };
    note(Entry::End { n, length: whole.len() as u64, hash: witness::hash(&whole) })?;
    Ok(())
}

/// A tag of this memory alone: what the kernel gives, which a copy of the memory might give
/// its sibling too, with the clock and what the machine says of its memory.
fn draw(memory: &Memory) -> Result<u64> {
    let mut bytes = [0; 8];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    let mixed = witness::hash_on(u64::from_le_bytes(bytes), &clock::wall().to_le_bytes());
    Ok(witness::hash_on(mixed, memory.told().as_bytes()))
}

/// Runs agent `me` of a team over the outboxes in `dir` until it stops: see
/// `fools_proto::handoff`. What it has and knows is in its memory alone; what it was answered
/// goes to `journal`, which is on the machine's own disk and which it never reads. It rests
/// `rest` after each call.
pub fn agent(dir: &Path, journal: &Path, me: u8, plan: Plan, patience: u32, rest: Duration) -> Result<()> {
    let memory = Memory::open();
    println!("{} tells whether this memory was carried on", memory.who());
    agent_in(memory, dir, journal, me, plan, patience, rest)
}

fn agent_in(mut memory: Memory, dir: &Path, journal: &Path, me: u8, plan: Plan, patience: u32, rest: Duration) -> Result<()> {
    anyhow::ensure!(plan.sane() && (1..=plan.team).contains(&me), "agent {me} of {plan:?}");
    let mut journal = OpenOptions::new().create(true).append(true).open(journal).with_context(|| format!("cannot open {}", journal.display()))?;
    let mut note = move |entry: &handoff::Entry| journal.write_all(entry.text().as_bytes()).context("cannot write the journal");
    let outbox = |of: u8| dir.join(handoff::outbox(of));
    let mine = OpenOptions::new().create(true).append(true).open(outbox(me)).with_context(|| format!("cannot open {}", outbox(me).display()))?;
    let mut theirs: Vec<Option<File>> = (1..=plan.team).map(|_| None).collect();
    let (mut agent, begin) = Agent::new(me, plan, draw(&memory)?, patience);
    note(&begin)?;
    let mut bytes = vec![0; 64 * handoff::LINE];
    loop {
        // Between two calls: it is in none.
        if memory.was_carried_on() {
            note(&agent.carried(draw(&memory)?))?;
        }
        let Some(call) = agent.next_call() else { return Ok(()) };
        let answer = match call {
            Call::Append(line) => match (&mine).write(&line.bytes()) {
                Ok(wrote) if wrote == handoff::LINE => Ok(0),
                Ok(_) => Err(0),
                Err(error) => Err(error.raw_os_error().unwrap_or(0)),
            },
            Call::Look { of, offset } => {
                let file = &mut theirs[usize::from(of) - 1];
                let got = match file.take().map_or_else(|| File::open(outbox(of)), Ok) {
                    Ok(open) => open.read_at(&mut bytes, offset).inspect(|_| *file = Some(open)),
                    Err(error) => Err(error),
                };
                match got {
                    Ok(got) => Ok(got),
                    // Its agent has not made it yet.
                    Err(error) if error.kind() == ErrorKind::NotFound => Ok(0),
                    Err(error) => Err(error.raw_os_error().unwrap_or(0)),
                }
            }
        };
        // And before it does anything with the answer. So what it noted up to here came of calls
        // that returned before it was captured, and what it notes from here on did not.
        if memory.was_carried_on() {
            note(&agent.carried(draw(&memory)?))?;
        }
        let entries = match (call, answer) {
            (Call::Append(_), answer) => agent.appended(answer.map(|_| ())),
            (Call::Look { .. }, Ok(got)) => agent.looked(&bytes[..got], got == bytes.len()),
            (Call::Look { .. }, Err(errno)) => agent.missed(errno),
        };
        for entry in &entries {
            note(entry)?;
        }
        if !rest.is_zero() {
            std::thread::sleep(rest);
        }
    }
}

/// Times `count` appends of one line to `path`, each made safe with `fsync` if `sync`: on the
/// volume an append is safe when it returns, on a machine's own disk only after that call.
pub fn appends(path: &Path, count: usize, sync: bool) -> Result<String> {
    let file = OpenOptions::new().create(true).append(true).open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut n = 0;
    let times = time(count, || {
        n += 1;
        (&file).write_all(&witness::line(n, 0))?;
        if sync {
            file.sync_data()?;
        }
        Ok(())
    })?;
    Ok(format!("{} {}{}", path.display(), summary(times), if sync { " fsync" } else { "" }))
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
    use crate::comeback::tests::{tell, told_by};

    #[test]
    fn a_summary_picks_the_middle_and_the_tail() {
        let text = summary((1..=1000).rev().map(|n| n * 1000).collect());
        assert_eq!(text, "n=1000 min=1.0us p50=501.0us p90=901.0us p99=991.0us max=1000.0us");
        assert!(summary(Vec::new()).starts_with("n=0"));
    }

    /// Three agents, each in a thread with a memory of its own, on a directory of this machine's disk.
    /// The first is told in the middle that its memory was carried on. Nothing was copied, so it must
    /// go on as it was: all it did before and after makes one whole, and only its tag is another.
    #[test]
    fn a_team_of_programs_does_every_task_once_and_one_says_when_it_was_carried_on() {
        use fools_proto::handoff::{Entry, Line, LINE};
        let dir = std::env::temp_dir().join(format!("fools-team-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plan = Plan { team: 3, tasks: 60, hops: 6 };
        let page = File::options().read(true).write(true).create(true).truncate(true).open(dir.join("page")).unwrap();
        tell(&page, 1);
        std::thread::scope(|scope| {
            for me in 1..=3 {
                let (dir, memory) = (&dir, if me == 1 { told_by(&page) } else { Memory::default() });
                scope.spawn(move || agent_in(memory, dir, &dir.join(format!("journal-{me}")), me, plan, 20_000, Duration::from_micros(200)).unwrap());
            }
            while std::fs::metadata(dir.join("out-1")).map_or(0, |outbox| outbox.len()) < 20 * LINE as u64 {
                std::thread::sleep(Duration::from_millis(1));
            }
            tell(&page, 2);
        });
        let lines = |me: u8| -> Vec<Line> {
            let bytes = std::fs::read(dir.join(handoff::outbox(me))).unwrap();
            bytes.chunks(LINE).map(|line| Line::of(line).expect("whole lines")).collect()
        };
        let mut done = vec![0; 60];
        (1..=3).flat_map(lines).filter(Line::is_done).for_each(|line| done[line.task as usize - 1] += 1);
        assert_eq!(done, vec![1; 60]);
        for me in 1..=3 {
            let text = std::fs::read_to_string(dir.join(format!("journal-{me}"))).unwrap();
            let entries: Vec<Entry> = text.lines().map(|line| Entry::of(line).expect("an entry")).collect();
            assert_eq!(entries.last(), Some(&Entry::End { done: 60, hands: 0 }));
            let again: Vec<usize> = (0..entries.len()).filter(|&at| matches!(entries[at], Entry::Again { .. })).collect();
            assert_eq!(again.len(), usize::from(me == 1), "agent {me}");
            let Some(&at) = again.first() else { continue };
            let (Entry::Begin { tag: before, .. }, Entry::Again { tag: after, call, .. }) = (&entries[0], &entries[at]) else { panic!() };
            assert_ne!(before, after);
            // The append it was in was made with the tag from before, and is the next it is answered.
            let mine = |entry: &&Entry| matches!(entry, Entry::Gave { .. } | Entry::Did { .. });
            let appended = entries[..at].iter().filter(mine).count();
            let old = appended + usize::from(call.is_some());
            let tags: Vec<u64> = lines(1).iter().map(|line| line.tag).collect();
            assert!(tags[..old].iter().all(|tag| tag == before) && tags[old..].iter().all(|tag| tag == after));
            if let Some(line) = call {
                assert_eq!(lines(1)[appended], *line);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
