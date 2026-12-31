//! `fools-host history LOG DIR`: holds what the programs in the machines were
//! answered to the volume's log.
//!
//! The recount (`check`) reads the log alone. It cannot tell whether a program was
//! told the truth: that an append which returned is there, that a read gave what
//! the file held. For that the proof run puts a *witness* in every machine
//! (`fools-guest witness`, see `fools_proto::witness`). It appends numbered, tagged
//! lines to one file, reads another machine's file, and keeps a journal of every
//! answer on the machine's own disk. DIR holds those journals, `MACHINE.journal`,
//! and a `manifest` the run wrote from what it did, a line for each machine:
//!
//! ```text
//! MACHINE PARENT FLEET FILE OTHER
//! ```
//!
//! PARENT is `-` for a machine that was created, and FLEET is `-` for one that was not
//! started from a point of a fleet's cut. The copies of one start of a fleet have one word
//! there, and those of another start another.
//!
//! FILE is the path in the volume of the file the machine's witness appends to,
//! OTHER of the one it reads. A copy has its parent's two.
//!
//! # What is held, for each machine
//!
//! Where the log has the machine is found first: on the branch with its id for a
//! key, in the fleet's world its mark names, or on the main branch. Its file is
//! read as it is at that branch's tip.
//!
//! - **placement**: the log has it where the manifest says the run put it. A
//!   machine that was created is on the main branch. A copy of no fleet has a
//!   branch of its own, cut from the branch of the machine it is a copy of. A copy
//!   of a fleet is in a world cut from that branch, the same world as the others
//!   with its word, and another than any other fleet's. **no-branch**: a copy is
//!   on the main branch.
//! - **number**: the counts of the file's lines go up, and none is left out but one
//!   the journal has an entry for: if that says the append failed the line may be
//!   missing, and if it says it returned the line is **lost**. Two machines that
//!   append to one file break this, each going on from its own count.
//! - **foreign**: every line has the tag its witness had when the journal says it
//!   wrote that count, and the lines above the last count a copy's memory had when
//!   it was carried on have a tag the copy drew itself.
//! - **unacked**: every line has an entry in the journal, `w` or `e`. A line nobody
//!   was told of was written by another machine.
//! - **lost**: every `w N` in the journal, those the copy's memory came with too,
//!   has its line.
//! - **end**: the length and hash the witness read through the mount when it
//!   stopped are those of the file in the log.
//! - **read-wrong**: the hash of all a witness had read of the other file when a
//!   read found its end, and the last line it saw, are those of the log's bytes.
//! - **read-stale**, **read-ahead**: a read lies between two of the reader's own
//!   appends, and the log orders all three. The end it found is no less than the
//!   other file's size at the version the append before it made, or at the cut if
//!   that is later, and no more than its size at the version of the append after
//!   it. In a fork that is alone the other file stands still, the two sizes are
//!   one, and the read must give exactly that: what the machine it is a copy of
//!   wrote after the cut is not in it.
//! - **read-moved**: by the journal alone, whatever branch the log put the machine
//!   on: all the reads of a copy that is of no fleet ended at one place.
//! - **tag**: no two machines drew one tag.
//! - **nothing-tested**: a machine appended, and a copy also read, at least once
//!   of its own.
//! - **journal**: the journal is there and reads: a tag first, the counts up by
//!   one, one end and nothing after it.
//!
//! Only what a machine did itself is counted for it. A copy's journal begins with
//! its parent's, up to the capture; that part is the parent's to be counted.
//!
//! A copy is counted as **captured with an append under way** if the last line its
//! memory knew of was appended on its own branch, above the cut: the copy's daemon
//! sent again what the captured memory was still waiting for.
//!
//! # What this is not
//!
//! It reads the log through the same store that served the machines, so it is
//! independent of the committer, the wire and the daemons, not of the store. It is
//! a check of this one workload, one appender to a file and readers of it, and no
//! general checker of histories. It takes the file for one that only grows by
//! whole lines, which the recount's records and the numbers and the hash at the
//! end bear out but which it does not read record for record. A read is an end
//! that was found; one that failed is not in the journal.

use crate::fleet::{Member, Universe};
use fools_proto::witness::{self, Entry, LINE};
use fools_store::{BranchId, BranchInfo, Error, Ino, LogStore, Store, Version, MAX_IO, ROOT_INO};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

/// At most so many faults of one class are told of one machine; the rest are counted.
const MOST: usize = 3;

/// One machine of the run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Machine {
    pub id: String,
    /// The machine it was started from a point of.
    pub parent: Option<String>,
    /// Its witness's file in the volume, and the one it reads.
    pub file: String,
    pub other: String,
    /// The fleet it is of, if it was started from a point of a fleet's cut: then the other
    /// file's writer may be in its world. Machines with one word here are one world.
    pub fleet: Option<String>,
    /// Its journal, if one was collected.
    pub journal: Option<String>,
}

/// What was found, of all machines together.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub machines: u64,
    /// Those started from a point.
    pub copies: u64,
    /// Appends that returned without an error, each counted for the machine that made it.
    pub appends: u64,
    /// Appends that returned an error. Such a line may be there or not.
    pub errors: u64,
    /// Reads of the other file, each counted for the machine that made it.
    pub reads: u64,
    /// Those of them that had to give one size exactly.
    pub exact: u64,
    /// Copies whose capture met an append under way: the last line their memory knew of was
    /// appended on their own branch, above the cut.
    pub under_way: u64,
    /// The lines of all machines' files as read at their tips.
    pub lines: u64,
    /// Faults by class.
    pub faults: BTreeMap<&'static str, u64>,
    /// What is told of them.
    pub told: Vec<String>,
}

impl Report {
    pub fn sound(&self) -> bool {
        self.faults.is_empty()
    }

    pub fn found(&self) -> u64 {
        self.faults.values().sum()
    }
}

/// The faults of one machine as they are found.
pub(crate) struct Faults<'a> {
    pub(crate) report: &'a mut Report,
    pub(crate) machine: &'a str,
    pub(crate) of: HashMap<&'static str, usize>,
}

impl Faults<'_> {
    pub(crate) fn add(&mut self, class: &'static str, what: impl FnOnce() -> String) {
        *self.report.faults.entry(class).or_default() += 1;
        let told = self.of.entry(class).or_default();
        *told += 1;
        if *told <= MOST {
            self.report.told.push(format!("{} {class}: {}", self.machine, what()));
        }
    }
}

/// Reads the manifest and the journals in `dir`.
pub fn machines(dir: &Path) -> anyhow::Result<Vec<Machine>> {
    let manifest = dir.join("manifest");
    let text = std::fs::read_to_string(&manifest).map_err(|error| anyhow::anyhow!("cannot read {}: {error}", manifest.display()))?;
    let mut all = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [id, parent, fleet, file, other] = words[..] else {
            anyhow::bail!("{}: not MACHINE PARENT FLEET FILE OTHER: {line:?}", manifest.display())
        };
        let journal = std::fs::read_to_string(dir.join(format!("{id}.journal"))).ok();
        all.push(Machine {
            id: id.into(),
            parent: Some(parent).filter(|&parent| parent != "-").map(Into::into),
            file: file.into(),
            other: other.into(),
            fleet: Some(fleet).filter(|&fleet| fleet != "-").map(Into::into),
            journal,
        });
    }
    Ok(all)
}

/// Where the log has a machine.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// It has no branch: it is on the main one.
    Main,
    /// A branch of its own, with its id for a key.
    Own,
    /// A fleet's world, which its mark names.
    World,
}

#[derive(Clone)]
pub(crate) struct Place {
    pub(crate) kind: Kind,
    pub(crate) branch: BranchId,
    /// What the branch was cut from, and at which version.
    pub(crate) from: Option<Version>,
    /// For a world: the machine the mark says this one is a copy of.
    of: Option<String>,
}

/// Where a machine is by the log's own record: the branch with its id for a key, or the world
/// its mark names; else the main branch.
pub(crate) fn place_of(branches: &[BranchInfo], id: &str) -> Place {
    if let Some(own) = branches.iter().find(|info| info.key.as_deref() == Some(id)) {
        return Place { kind: Kind::Own, branch: own.id, from: own.parent, of: None };
    }
    let world = branches.iter().filter_map(|info| Member::of(info.key.as_deref()?)).find(|member| member.machine == id).and_then(|member| {
        let universe: Universe = member.universe;
        let key = universe.key();
        Some((branches.iter().find(|info| info.key.as_deref() == Some(key.as_str()))?, member.parent))
    });
    match world {
        Some((world, of)) => Place { kind: Kind::World, branch: world.id, from: world.parent, of: Some(of) },
        None => Place { kind: Kind::Main, branch: BranchId::MAIN, from: None, of: None },
    }
}

/// The inode of `path` at a version, if it is there.
pub(crate) fn find(store: &impl Store, at: Version, path: &str) -> Option<Ino> {
    path.split('/')
        .filter(|part| !part.is_empty())
        .try_fold(ROOT_INO, |directory, name| store.lookup(at, directory, name.as_bytes()).ok().map(|attr| attr.ino))
}

/// The size of a file at a version; 0 where it is not there yet.
fn size(store: &impl Store, at: Version, ino: Ino) -> u64 {
    store.getattr(at, ino).map_or(0, |attr| attr.size)
}

pub(crate) fn whole(store: &impl Store, at: Version, ino: Ino) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    loop {
        let more = store.read(at, ino, bytes.len() as u64, MAX_IO)?;
        if more.is_empty() {
            return Ok(bytes);
        }
        bytes.extend_from_slice(&more);
    }
}

/// The first version of `branch` at which the file holds `bytes` bytes: the version of the
/// append that made it so long, as the file only grows. `None` if it never is.
fn made(store: &impl Store, branch: BranchId, tip: u64, ino: Ino, bytes: u64) -> Option<u64> {
    if size(store, Version { branch, seq: tip }, ino) < bytes {
        return None;
    }
    let (mut low, mut high) = (0, tip);
    while low < high {
        let middle = low + (high - low) / 2;
        if size(store, Version { branch, seq: middle }, ino) >= bytes {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    Some(low)
}

/// Holds every machine's journal to the log.
pub fn check(store: &impl Store, machines: &[Machine]) -> Report {
    let mut report = Report::default();
    let branches = store.branches();
    let mut by_id: HashMap<&str, &Machine> = HashMap::new();
    for machine in machines {
        if by_id.insert(&machine.id, machine).is_some() {
            Faults { report: &mut report, machine: &machine.id, of: HashMap::new() }.add("journal", || "it is in the manifest twice".into());
        }
    }
    let places: HashMap<&str, Place> = machines.iter().map(|machine| (machine.id.as_str(), place_of(&branches, &machine.id))).collect();
    // The tags each machine drew itself, and who drew a tag first.
    let mut drawn: HashMap<u64, &str> = HashMap::new();
    // The world each fleet of the manifest is in.
    let mut worlds: HashMap<&str, BranchId> = HashMap::new();
    for machine in machines {
        report.machines += 1;
        report.copies += u64::from(machine.parent.is_some());
        let parent = machine.parent.as_deref().and_then(|parent| by_id.get(parent).copied());
        let place = places[machine.id.as_str()].clone();
        let mut faults = Faults { report: &mut report, machine: &machine.id, of: HashMap::new() };
        placed(machine, &place, parent.map(|parent| &places[parent.id.as_str()]), &mut worlds, &mut faults);
        for tag in one(store, machine, parent, &place, &mut faults) {
            if let Some(other) = drawn.insert(tag, &machine.id).filter(|&other| other != machine.id) {
                faults.add("tag", || format!("it drew the tag {tag:016x}, which {other} drew too: their lines cannot be told apart"));
            }
        }
    }
    two_worlds(worlds, &mut report);
    report
}

/// Two fleets of the manifest are two worlds.
pub(crate) fn two_worlds(worlds: HashMap<&str, BranchId>, report: &mut Report) {
    let mut seen: HashMap<BranchId, &str> = HashMap::new();
    for (fleet, branch) in worlds {
        if let Some(other) = seen.insert(branch, fleet) {
            *report.faults.entry("placement").or_default() += 1;
            report.told.push(format!("fleet {fleet} placement: it is on branch {}, and so is fleet {other}", branch.0));
        }
    }
}

/// Whether the log has the machine where the manifest says it must be.
pub(crate) fn placed<'a>(machine: &'a Machine, place: &Place, parent: Option<&Place>, worlds: &mut HashMap<&'a str, BranchId>, faults: &mut Faults) {
    let from = place.from.map(|from| from.branch);
    let parents = parent.map(|parent| parent.branch);
    match (&machine.parent, &machine.fleet, place.kind) {
        (None, _, Kind::Main) => {}
        (None, ..) => faults.add("placement", || format!("it was created, and the log has it on branch {}", place.branch.0)),
        (Some(_), _, Kind::Main) => {
            faults.add("no-branch", || "it was started from a point, and the log has no branch for it: it is on the main branch".into());
        }
        (Some(_), None, Kind::World) => {
            faults.add("placement", || format!("it is of no fleet, and the log has it in a fleet's world, branch {}", place.branch.0))
        }
        (Some(_), Some(_), Kind::Own) => {
            faults.add("placement", || format!("it is of a fleet, and the log has it alone on branch {}", place.branch.0))
        }
        (Some(parent), ..) if parents.is_some() && from != parents => faults.add("placement", || {
            format!(
                "its branch {} was cut from branch {:?}, and {parent}, which it is a copy of, is on branch {:?}",
                place.branch.0,
                from.map(|b| b.0),
                parents.map(|b| b.0)
            )
        }),
        (Some(parent), Some(_), Kind::World) if place.of.as_deref() != Some(parent.as_str()) => {
            faults.add("placement", || format!("its mark says it is a copy of {:?}, and it was started from a point of {parent}", place.of));
        }
        (Some(_), ..) => {}
    }
    if let (Some(fleet), Kind::World) = (&machine.fleet, place.kind) {
        let first = *worlds.entry(fleet).or_insert(place.branch);
        if first != place.branch {
            faults.add("placement", || format!("it is on branch {}, and another of its fleet {fleet} is on branch {}", place.branch.0, first.0));
        }
    }
}

fn entries(journal: &str) -> Result<Vec<Entry>, String> {
    let all: Vec<Entry> = journal.lines().map(|line| Entry::of(line).ok_or_else(|| format!("{line:?} is no entry"))).collect::<Result<_, _>>()?;
    // The counts go up by one, from one; there is a tag before the first; nothing is after an end.
    if !matches!(all.first(), Some(Entry::Tag(_))) {
        return Err("it does not begin with a tag".into());
    }
    let (mut last, mut tagged, mut ended) = (0u64, false, false);
    for entry in &all {
        if ended {
            return Err(format!("{:?} is after the end", entry.text().trim_end()));
        }
        match *entry {
            Entry::Tag(_) => tagged = true,
            Entry::Wrote(n) | Entry::Failed(n, _) if !tagged || n != last + 1 || n >= 10_000_000_000 => {
                return Err(format!("{:?} is after the count {last}", entry.text().trim_end()));
            }
            Entry::Wrote(n) | Entry::Failed(n, _) => last = n,
            Entry::Read(..) => {}
            Entry::End { n, .. } if n != last => return Err(format!("it ends at {n}, and its last count is {last}")),
            Entry::End { .. } => ended = true,
        }
    }
    Ok(all)
}

/// One machine. Gives the tags it drew itself.
fn one(store: &impl Store, machine: &Machine, parent: Option<&Machine>, place: &Place, faults: &mut Faults) -> HashSet<u64> {
    let none = HashSet::new();
    let all = match machine.journal.as_deref().map(entries) {
        Some(Ok(all)) => all,
        Some(Err(why)) => {
            faults.add("journal", || why);
            return none;
        }
        None => {
            faults.add("journal", || "no journal was collected".into());
            return none;
        }
    };
    // What its journal has of the machine it is a copy of: what the two begin with alike.
    let inherited = match (&machine.parent, parent.and_then(|parent| parent.journal.as_deref()).map(entries)) {
        (None, _) => 0,
        (Some(_), Some(Ok(theirs))) => all.iter().zip(&theirs).take_while(|(mine, theirs)| mine == theirs).count(),
        (Some(parent), _) => {
            faults.add("journal", || format!("the journal of {parent}, which it is a copy of, is not there or does not read"));
            return none;
        }
    };
    let branch = place.branch;
    // What its memory had seen of the volume when it was carried on: nothing of its own is older.
    let cut = place.from.map_or(0, |from| from.seq);
    let Ok(tip) = store.tip(branch) else {
        faults.add("journal", || format!("the log will not tell the tip of branch {}", branch.0));
        return none;
    };
    let at = Version { branch, seq: tip };
    let Some(file) = find(store, at, &machine.file) else {
        faults.add("lost", || format!("{} is not on branch {}", machine.file, branch.0));
        return none;
    };
    let Ok(bytes) = whole(store, at, file) else {
        faults.add("journal", || format!("{} cannot be read on branch {}", machine.file, branch.0));
        return none;
    };

    // The journal: what was told of each count, with the tag the witness had then.
    let mut tags = HashSet::new();
    let (mut tag, mut before) = (0, None);
    let mut told: HashMap<u64, (bool, u64)> = HashMap::new();
    let (mut own, mut reads) = (0u64, Vec::new());
    let (mut last, mut ended) = (0, None);
    for (at, entry) in all.iter().enumerate() {
        let mine = at >= inherited;
        match *entry {
            Entry::Tag(drawn) => {
                tag = drawn;
                if mine {
                    before.get_or_insert(last);
                    tags.insert(drawn);
                }
            }
            Entry::Wrote(n) => {
                told.insert(n, (true, tag));
                last = n;
                own += u64::from(mine);
            }
            Entry::Failed(n, _) => {
                told.insert(n, (false, tag));
                last = n;
                faults.report.errors += u64::from(mine);
            }
            Entry::Read(end, n, theirs, hash) if mine => reads.push((at, end, n, theirs, hash)),
            Entry::Read(..) => {}
            Entry::End { n, length, hash } => ended = Some((n, length, hash)),
        }
    }
    faults.report.appends += own;
    let Some(before) = before else {
        faults.add("nothing-tested", || "its witness never drew a tag of its own: it did not see that its memory was carried on".into());
        return tags;
    };
    if own == 0 || (machine.parent.is_some() && reads.is_empty()) {
        faults.add("nothing-tested", || format!("{own} appends and {} reads of its own", reads.len()));
    }

    // The file: each line where its count is, the counts going up, and none left out but one that failed.
    let lines: Vec<Option<(u64, u64)>> = bytes.chunks(LINE).map(witness::read).collect();
    faults.report.lines += lines.len() as u64;
    let mut place_of_count: HashMap<u64, usize> = HashMap::new();
    let mut highest = 0;
    for (position, line) in lines.iter().enumerate() {
        let Some((count, written)) = *line else {
            faults.add("number", || format!("line {} of {} is no line", position + 1, machine.file));
            continue;
        };
        if count <= highest {
            faults.add("number", || format!("line {} of {} is numbered {count}, after {highest}", position + 1, machine.file));
            continue;
        }
        for left_out in highest + 1..count {
            if !told.contains_key(&left_out) {
                faults.add("number", || format!("{} has no line {left_out}, and line {count} after it", machine.file));
            }
        }
        highest = count;
        place_of_count.insert(count, position);
        // What the witness was told of this count, and with which tag it wrote it.
        match told.get(&count) {
            None => faults.add("unacked", || format!("line {count} of {} is in no entry of its journal", machine.file)),
            Some(&(_, tag)) if tag != written => {
                faults.add("foreign", || {
                    format!("line {count} of {} has the tag {written:016x}, and its witness wrote it with {tag:016x}", machine.file)
                });
            }
            Some(_) => {}
        }
        if count > before && !tags.contains(&written) {
            faults.add("foreign", || format!("line {count} of {} has the tag {written:016x}, which this machine never drew", machine.file));
        }
    }
    // Every append that returned, the inherited ones too: its line is there.
    for (&count, _) in told.iter().filter(|(_, &(returned, _))| returned) {
        if !place_of_count.contains_key(&count) {
            faults.add("lost", || format!("the append of line {count} returned, and {} has no such line", machine.file));
        }
    }
    match ended {
        Some((_, length, hash)) if length == bytes.len() as u64 && hash == witness::hash(&bytes) => {}
        Some((n, length, _)) => {
            faults.add("end", || {
                format!("it stopped at {n} and read {length} bytes of {}; the log has {} there, or others", machine.file, bytes.len())
            });
        }
        None => faults.add("journal", || "it has no end: the witness was not stopped before its journal was taken".into()),
    }

    // The version the append of a count made, on this machine's branch.
    let mut versions: HashMap<u64, Option<u64>> = HashMap::new();
    let mut version = |count: u64| {
        *versions.entry(count).or_insert_with(|| {
            let position = *place_of_count.get(&count)? as u64;
            made(store, branch, tip, file, (position + 1) * LINE as u64)
        })
    };
    // An append under way at the capture: the last line its memory knew of when it saw it was
    // carried on was appended on its own branch, above the cut, by the daemon sending it again.
    if machine.parent.is_some() && place.kind != Kind::Main && version(before).is_some_and(|made| made > cut) {
        faults.report.under_way += 1;
    }

    // A copy that is alone: the other file stands still, whatever the log says of it.
    if let (true, None, Some(&(_, first, ..))) = (machine.parent.is_some(), &machine.fleet, reads.first()) {
        for &(_, end, ..) in reads.iter().filter(|&&(_, end, ..)| end != first) {
            faults.add("read-moved", || {
                format!("its first read of {} ended at {first} and a later one at {end}: it is a copy and of no fleet", machine.other)
            });
        }
    }

    // The reads, each between the versions of two of its own appends, and none below the cut.
    let other = find(store, at, &machine.other);
    let theirs = other.and_then(|ino| whole(store, at, ino).ok()).unwrap_or_default();
    for &(at, end, n, tag, hash) in &reads {
        faults.report.reads += 1;
        let Some(other) = other else {
            faults.add("read-wrong", || format!("it read {} to {end}, which is not on branch {}", machine.other, branch.0));
            continue;
        };
        let wrote_at = |entry: &Entry| match *entry {
            Entry::Wrote(n) => Some(n),
            _ => None,
        };
        let low = all[..at].iter().rev().find_map(wrote_at).and_then(&mut version).unwrap_or(0).max(cut);
        let high = all[at..].iter().find_map(wrote_at).and_then(&mut version).unwrap_or(tip).max(low);
        let (least, most) = (size(store, Version { branch, seq: low }, other), size(store, Version { branch, seq: high }, other));
        faults.report.exact += u64::from(least == most);
        let read = usize::try_from(end).ok().and_then(|end| theirs.get(..end));
        if end < least {
            faults.add("read-stale", || {
                format!("a read of {} ended at {end}; it had {least} bytes when the append before the read was done", machine.other)
            });
        } else if end > most {
            faults.add("read-ahead", || {
                format!("a read of {} ended at {end}; it had {most} bytes when the append after the read was done", machine.other)
            });
        } else if end < LINE as u64 || read.is_none_or(|read| witness::hash(read) != hash || read[read.len() - LINE..] != witness::line(n, tag)) {
            faults.add("read-wrong", || {
                format!("a read of {} ended at {end} with line {n} {tag:016x}; the log has other bytes up to there", machine.other)
            });
        }
    }
    tags
}

/// `fools-host history LOG DIR`: says what was found, and whether nothing was.
pub fn run(log: &Path, dir: &Path) -> anyhow::Result<bool> {
    anyhow::ensure!(log.is_file(), "there is no log at {}", log.display());
    let store = match LogStore::open(log) {
        Err(Error::Locked) => anyhow::bail!("{} is being served: read a copy of it", log.display()),
        opened => opened.map_err(|error| anyhow::anyhow!("cannot open {}: {error}", log.display()))?,
    };
    let machines = machines(dir)?;
    let report = check(&store, &machines);
    for fault in &report.told {
        println!("FAULT {fault}");
    }
    println!(
        "{} machines, {} of them started from a point ({} captured with an append under way): {} appends that returned and {} that failed, \
         {} reads ({} that had to give one size exactly), {} lines read back",
        report.machines, report.copies, report.under_way, report.appends, report.errors, report.reads, report.exact, report.lines
    );
    match report.found() {
        0 => println!("history: every append that returned is there once, and every read gave what the log has between the reader's own appends"),
        found => {
            let classes: Vec<String> = report.faults.iter().map(|(class, count)| format!("{class} {count}")).collect();
            println!("history: NOT SOUND, {found} faults: {}", classes.join(", "));
        }
    }
    Ok(report.sound())
}
