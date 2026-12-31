//! `fools-host handoffs LOG DIR [FILE]`: holds teams of agents to one law.
//!
//! A team (`fools-guest agent`, see `fools_proto::handoff`) has a number of tasks. At any
//! moment each task is in exactly one place: in one agent's memory, on the volume and not yet
//! read by whom it was handed to, in a call that has not returned, or done. And each is done
//! once. Nothing on the volume says what is in a memory, so a copy of the team keeps the law
//! only if the memories and the volume were copied as they were at one moment.
//!
//! DIR holds the agents' journals, `MACHINE.journal`, and a `manifest` that the run wrote
//! from what it did, a line for each machine:
//!
//! ```text
//! MACHINE PARENT WORLD AGENT DIRECTORY
//! ```
//!
//! PARENT is `-` for a machine that was created. The machines with one WORLD are one team:
//! those created together, or the copies of one start. AGENT is the number of its agent in
//! the team, DIRECTORY the team's in the volume.
//!
//! # What is held
//!
//! The law is held twice:
//!
//! - **cut-lost**, **cut-twice**: as the copies of a team began, each task was in no place, or in
//!   more than one. This has two sources that know nothing of each other. A copy says what its
//!   memory has before it begins a call or does anything with the answer to the one it was in;
//!   the log says what was done, and what lay unread, at the version the copy's branch was cut at.
//! - **lost**, **twice**: at the end, no line says that the task is done, or more than one. This
//!   is the log's word alone.
//!
//! And everything on the way:
//!
//! - **placement**, **no-branch**: the log has the copies of a team in one world of their own,
//!   cut from the branch of the machines they are copies of. As the history check has it.
//! - **chain**: the lines of all agents, in the log's order, hand each task from whoever has it
//!   to another, count its handoffs up by one, and end when it was handed on as often as it had
//!   to be. So nobody hands on a task that is not with it. Held only where the team is on one
//!   branch, whose log has one order.
//! - **unheard**: a line is in an outbox that its agent was never told of. **gone**: a line it was
//!   told of is not there. **order**: they are there in another order.
//! - **took**: what an agent read of its teammates' lines for it is not what the log has, one by
//!   one from the first. **untaken**: it never read one of them.
//! - **memory**: what a memory said it has is not what follows from its own journal, or it handed
//!   on what it did not have.
//! - **ahead**: a memory had read further in an outbox than the cut has it, or knew of an append
//!   of its own that is above the cut: its copy is on a branch that does not have what it saw.
//! - **record**: something other than an append of one whole line was done to an outbox, or it was
//!   made twice, removed or renamed. The log is read record by record, and what comes of it
//!   compared with the file as it is read at the end.
//! - **failed**: an append or a look was answered with an error. The run is then no test of the law.
//!   **gave-up**: an agent stopped because it heard nothing new for too long.
//! - **tag**: two machines drew one tag. **journal**: a journal is not there or does not read, or
//!   a copy's does not begin as its parent's. **nothing-tested**: a copy did nothing of its own, no
//!   team was copied, one was copied and no cut can be told, or no task was on the volume or in a
//!   call at any cut.
//!
//! A team that was copied without a common cut has its copies on a branch each. The law can
//! still be asked of it, each agent's outbox being the one on its own branch, and that is
//! what the controls of the experiment do.
//!
//! # What this is not
//!
//! A machine of the run is captured, or started from a point, and not hibernated: a memory that was
//! carried on twice is told as a fault of its journal. The check reads the log through the store that
//! served the machines. It holds one law on one kind of work; it is no general check of what programs
//! share. The tasks and the agents are made up: no model is asked anything.

use crate::history::{self, find, place_of, placed, two_worlds, whole, Faults, Kind, Machine, Place};
use fools_proto::handoff::{outbox, Entry, Line, Plan, Task};
use fools_store::{BranchId, Error, Ino, LogStore, Op, Seq, Store, Version};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// One machine of the run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub id: String,
    /// The machine it was started from a point of.
    pub parent: Option<String>,
    /// The team it is of: one word for those that go on together.
    pub world: String,
    pub agent: u8,
    /// The team's directory in the volume.
    pub dir: String,
    /// Its journal, if one was collected.
    pub journal: Option<String>,
}

/// Where the tasks of a team were as its copies began.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cut {
    pub done: u32,
    /// In the memory of one agent.
    pub memory: u32,
    /// Handed on, and not yet read.
    pub volume: u32,
    /// In an append that had not returned, and that the volume did not have.
    pub call: u32,
    pub lost: u32,
    pub twice: u32,
}

/// Where a task was as a team was copied, told with the agent it was with, or was handed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    Done,
    Memory,
    Volume,
    Call,
}

/// One team, from its first line to its last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct World {
    pub name: String,
    pub copied: bool,
    pub tasks: u32,
    /// The branch of each agent, and the version it was cut at.
    pub branches: Vec<(BranchId, Option<Seq>)>,
    /// Where the tasks were as it was copied; not told of a team that was created, or if a copy
    /// has no branch or never found that it was carried on.
    pub cut: Option<Cut>,
    /// Every place each task was in as it was copied: what `cut` counts.
    pub places: Vec<Vec<(At, u8)>>,
    /// How many tasks were done once, never, and more than once, at the end.
    pub once: u32,
    pub lost: u32,
    pub twice: u32,
    /// The lines of its outboxes, each from the branch of the agent it is of, by version.
    pub lines: Vec<(Seq, Line)>,
    /// How often each task was done.
    pub done: Vec<u32>,
}

/// What was found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub worlds: Vec<World>,
    pub faults: BTreeMap<&'static str, u64>,
    pub told: Vec<String>,
}

impl Report {
    pub fn sound(&self) -> bool {
        self.faults.is_empty()
    }
}

/// Reads the manifest and the journals in `dir`.
pub fn members(dir: &Path) -> anyhow::Result<Vec<Member>> {
    let manifest = dir.join("manifest");
    let text = std::fs::read_to_string(&manifest).map_err(|error| anyhow::anyhow!("cannot read {}: {error}", manifest.display()))?;
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let (&[id, parent, world, _, of], Some(Ok(agent))) = (&words[..], words.get(3).map(|word| word.parse())) else {
                anyhow::bail!("{}: not MACHINE PARENT WORLD AGENT DIRECTORY: {line:?}", manifest.display())
            };
            Ok(Member {
                id: id.into(),
                parent: Some(parent).filter(|&parent| parent != "-").map(Into::into),
                world: world.into(),
                agent,
                dir: of.into(),
                // Bytes that are no text make an entry that does not read.
                journal: std::fs::read(dir.join(format!("{id}.journal"))).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
            })
        })
        .collect()
}

/// A journal that reads: what it has, and where the memory found that it was carried on.
struct Journal {
    entries: Vec<Entry>,
    again: Option<usize>,
    plan: Plan,
}

/// The rules of a journal: one beginning, one end with nothing after it, carried on once at most.
fn journal(text: &str, me: u8) -> Result<Journal, String> {
    let entry = |line| Entry::of(line).ok_or_else(|| format!("{:?} is no entry", line.chars().take(80).collect::<String>()));
    let entries: Vec<Entry> = text.lines().map(entry).collect::<Result<_, _>>()?;
    let Some(&Entry::Begin { me: says, plan, .. }) = entries.first() else { return Err("it does not begin with a beginning".into()) };
    if says != me || !plan.sane() || !(1..=plan.team).contains(&me) {
        return Err(format!("it is of agent {says} of {plan:?}, and the machine has agent {me}"));
    }
    let mut again = None;
    for (at, entry) in entries.iter().enumerate().skip(1) {
        match entry {
            Entry::Begin { .. } => return Err("it begins twice".into()),
            Entry::Again { .. } if again.replace(at).is_some() => return Err("its memory was carried on more than once".into()),
            Entry::Again { read, .. } if read.len() != usize::from(plan.team) => {
                return Err(format!("it read {} outboxes of {}", read.len(), plan.team))
            }
            Entry::End { .. } if at + 1 < entries.len() => return Err("something is after its end".into()),
            _ => {}
        }
    }
    match entries.last() {
        Some(Entry::End { .. }) => Ok(Journal { entries, again, plan }),
        _ => Err("it has no end: the agent had not stopped when its journal was taken".into()),
    }
}

/// The outboxes of a team as one branch has them, read from its records.
#[derive(Default)]
struct Outboxes {
    /// The lines of each agent, with the version each was appended at.
    lines: Vec<Vec<(Seq, Line)>>,
    wrong: Vec<String>,
}

impl Outboxes {
    fn read(store: &impl Store, branch: BranchId, dir: &str, team: u8) -> Self {
        let mut read = Self { lines: vec![Vec::new(); team.into()], wrong: Vec::new() };
        let Ok(tip) = store.tip(branch) else {
            read.wrong.push(format!("the log will not tell the tip of branch {}", branch.0));
            return read;
        };
        let at = Version { branch, seq: tip };
        let path = |agent: usize| format!("{dir}/{}", outbox(agent as u8 + 1));
        let inos: Vec<Option<Ino>> = (0..team.into()).map(|agent| find(store, at, &path(agent))).collect();
        let home = find(store, at, dir);
        let named = |parent: Ino, name: &[u8]| (1..=team).position(|agent| home == Some(parent) && outbox(agent).as_bytes() == name);
        let mut made = vec![false; team.into()];
        let mut after = 0;
        while after < tip {
            let records = store.tail(branch, after, 4096).unwrap_or_default();
            if records.last().is_none_or(|last| last.seq <= after) {
                read.wrong.push(format!("branch {} has no records after {after}, and its tip is {tip}", branch.0));
                break;
            }
            for record in records {
                after = after.max(record.seq);
                let moved = match &record.op {
                    Op::Create { parent, name, .. } => named(*parent, name).filter(|&agent| std::mem::replace(&mut made[agent], true)),
                    Op::Unlink { parent, name } => named(*parent, name),
                    Op::Rename { parent, name, new_parent, new_name } => named(*parent, name).or(named(*new_parent, new_name)),
                    _ => None,
                };
                if let Some(agent) = moved {
                    read.wrong.push(format!("version {} of branch {} makes {} again, removes it or renames it", record.seq, branch.0, path(agent)));
                }
                let (Op::Write { ino, .. } | Op::Truncate { ino, .. }) = record.op else { continue };
                let Some(agent) = inos.iter().position(|&outbox| outbox == Some(ino)) else { continue };
                let line = match &record.op {
                    Op::Write { offset, data, .. } => Line::of(data).map(|line| (*offset, line)),
                    _ => None,
                };
                let end = (read.lines[agent].len() * fools_proto::handoff::LINE) as u64;
                match line {
                    Some((offset, line)) if offset == end && usize::from(line.from) == agent + 1 => read.lines[agent].push((record.seq, line)),
                    _ => read.wrong.push(format!("version {} of branch {} is no append of one line to {}", record.seq, branch.0, path(agent))),
                }
            }
        }
        // The same by the way the machines read it.
        for (agent, ino) in inos.iter().enumerate() {
            let bytes = ino.map_or(Ok(Vec::new()), |ino| whole(store, at, ino)).unwrap_or_default();
            if !bytes.iter().eq(read.lines[agent].iter().flat_map(|(_, line)| line.bytes()).collect::<Vec<u8>>().iter()) {
                read.wrong.push(format!("{} on branch {} reads otherwise than its records say", path(agent), branch.0));
            }
        }
        read
    }

    fn of(&self, agent: u8) -> &[(Seq, Line)] {
        &self.lines[usize::from(agent) - 1]
    }

    /// The lines `from` wrote for `to`.
    fn between(&self, from: u8, to: u8) -> impl Iterator<Item = &(Seq, Line)> {
        self.of(from).iter().filter(move |(_, line)| line.to == to)
    }
}

/// One agent whose journal reads, and where the log has its machine.
struct Seat<'a> {
    member: &'a Member,
    journal: &'a Journal,
    place: &'a Place,
}

impl Seat<'_> {
    /// The version its branch was cut at, if it is a copy with a branch.
    fn cut(&self) -> Option<Seq> {
        self.place.from.filter(|_| self.place.kind != Kind::Main).map(|from| from.seq)
    }

    /// What its journal has from before its memory was carried on; all, if it was not.
    fn before(&self) -> &[Entry] {
        &self.journal.entries[..self.journal.again.unwrap_or(self.journal.entries.len())]
    }
}

/// How often something is there.
type Count = BTreeMap<Task, u32>;

fn put(count: &mut Count, task: Task) {
    *count.entry(task).or_default() += 1;
}

fn take(count: &mut Count, task: Task) -> bool {
    match count.get_mut(&task) {
        Some(1) => count.remove(&task).is_some(),
        Some(more) => {
            *more -= 1;
            true
        }
        None => false,
    }
}

/// The task as the agent had it that wrote the line.
fn held(line: &Line) -> Task {
    Task { number: line.task, hop: line.hop - u32::from(!line.is_done() && line.hop > 0) }
}

/// Holds every team to the law.
pub fn check(store: &impl Store, members: &[Member]) -> Report {
    let mut found = history::Report::default();
    let branches = store.branches();
    let machines: Vec<Machine> = members.iter().map(machine).collect();
    let places: HashMap<&str, Place> = members.iter().map(|member| (member.id.as_str(), place_of(&branches, &member.id))).collect();
    let mut journals: HashMap<&str, Journal> = HashMap::new();
    let mut worlds: HashMap<&str, BranchId> = HashMap::new();
    let mut drawn: HashMap<u64, &str> = HashMap::new();
    let mut names: Vec<&str> = Vec::new();

    // Each machine by itself: its journal, and where the log has it.
    for (member, machine) in members.iter().zip(&machines) {
        let mut faults = Faults { report: &mut found, machine: &member.id, of: HashMap::new() };
        if !names.contains(&member.world.as_str()) {
            names.push(&member.world);
        }
        let parent = member.parent.as_deref().and_then(|parent| places.get(parent));
        placed(machine, &places[member.id.as_str()], parent, &mut worlds, &mut faults);
        let read = match member.journal.as_deref().map(|text| journal(text, member.agent)) {
            Some(Ok(read)) => read,
            Some(Err(why)) => {
                faults.add("journal", || why);
                continue;
            }
            None => {
                faults.add("journal", || "no journal was collected".into());
                continue;
            }
        };
        match (&member.parent, read.again) {
            (None, Some(_)) => faults.add("journal", || "it was created, and its memory was carried on".into()),
            (Some(_), None) => faults.add("nothing-tested", || "it is a copy, and never found that its memory was carried on".into()),
            _ => {}
        }
        // The tag it drew itself: the last one.
        let tag = read.entries.iter().rev().find_map(|entry| match entry {
            Entry::Begin { tag, .. } | Entry::Again { tag, .. } => Some(*tag),
            _ => None,
        });
        if let Some(other) = tag.and_then(|tag| drawn.insert(tag, &member.id)) {
            faults.add("tag", || format!("it drew the tag {other} drew: their lines cannot be told apart"));
        }
        if journals.insert(&member.id, read).is_some() {
            faults.add("journal", || "it is in the manifest twice".into());
        }
    }
    two_worlds(worlds, &mut found);

    // A copy's journal begins as its parent's: what is before it was carried on is the parent's.
    for member in members {
        let (Some(mine), Some(parent)) = (journals.get(member.id.as_str()), member.parent.as_deref()) else { continue };
        let before = &mine.entries[..mine.again.unwrap_or(0)];
        if journals.get(parent).is_none_or(|theirs| !theirs.entries.starts_with(before)) {
            let mut faults = Faults { report: &mut found, machine: &member.id, of: HashMap::new() };
            faults.add("journal", || format!("up to where it was carried on it is not as that of {parent}, which it is a copy of"));
        }
    }

    // Each team.
    let mut read: HashMap<(BranchId, &str, u8), Outboxes> = HashMap::new();
    let mut report = Report::default();
    for name in names {
        let mut seats: Vec<Seat> = members
            .iter()
            .filter(|member| member.world == name)
            .filter_map(|member| Some(Seat { member, journal: journals.get(member.id.as_str())?, place: &places[member.id.as_str()] }))
            .collect();
        seats.sort_by_key(|seat| seat.member.agent);
        let mut faults = Faults { report: &mut found, machine: name, of: HashMap::new() };
        let Some(plan) = seats.first().map(|seat| seat.journal.plan) else { continue };
        let numbers: Vec<u8> = seats.iter().map(|seat| seat.member.agent).collect();
        if !numbers.iter().copied().eq(1..=plan.team) || seats.iter().any(|seat| seat.journal.plan != plan || seat.member.dir != seats[0].member.dir)
        {
            faults.add("journal", || format!("it is no whole team: it has the agents {numbers:?} of {plan:?}, or they differ in what they do"));
            continue;
        }
        for seat in &seats {
            let key = (seat.place.branch, seat.member.dir.as_str(), plan.team);
            read.entry(key).or_insert_with(|| {
                let outboxes = Outboxes::read(store, key.0, key.1, plan.team);
                for wrong in &outboxes.wrong {
                    faults.add("record", || wrong.clone());
                }
                outboxes
            });
        }
        let outboxes: Vec<&Outboxes> = seats.iter().map(|seat| &read[&(seat.place.branch, seat.member.dir.as_str(), plan.team)]).collect();
        for (seat, outboxes) in seats.iter().zip(&outboxes) {
            alone(seat, outboxes, &mut Faults { report: &mut found, machine: &seat.member.id, of: HashMap::new() });
        }
        let world = team(name, plan, &seats, &outboxes, &mut Faults { report: &mut found, machine: name, of: HashMap::new() });
        report.worlds.push(world);
    }

    let copied: Vec<&World> = report.worlds.iter().filter(|world| world.copied).collect();
    let moving: u32 = copied.iter().filter_map(|world| world.cut).map(|cut| cut.volume + cut.call).sum();
    let mut faults = Faults { report: &mut found, machine: "the run", of: HashMap::new() };
    if copied.is_empty() {
        faults.add("nothing-tested", || "no team was copied".into());
    } else if moving == 0 {
        faults.add("nothing-tested", || "no task was on the volume or in a call as a team was copied".into());
    }
    (report.faults, report.told) = (found.faults, found.told);
    report
}

/// The machine as the history check knows it: a copy is of the fleet its world is.
fn machine(member: &Member) -> Machine {
    Machine {
        id: member.id.clone(),
        parent: member.parent.clone(),
        file: String::new(),
        other: String::new(),
        fleet: member.parent.as_ref().map(|_| member.world.clone()),
        journal: None,
    }
}

/// One agent: its journal held to its outbox, to its teammates', and to itself.
fn alone(seat: &Seat, outboxes: &Outboxes, faults: &mut Faults) {
    let (me, plan) = (seat.member.agent, seat.journal.plan);
    let cut = seat.cut();
    let mut hands: Count = (1..=plan.tasks).filter(|&task| plan.dealt(task) == me).map(|number| (Task { number, hop: 0 }, 1)).collect();
    // What it appended by its journal; what it read of each teammate.
    let mut wrote: Vec<Line> = Vec::new();
    let mut took: Vec<Vec<Task>> = vec![Vec::new(); plan.team.into()];
    let (mut tag, mut call, mut failed, mut own) = (0, None, false, 0u32);
    for (at, entry) in seat.journal.entries.iter().enumerate() {
        let before = seat.journal.again.is_none_or(|again| at < again);
        let appended = match entry {
            Entry::Begin { tag: drawn, .. } => {
                tag = *drawn;
                None
            }
            Entry::Again { tag: drawn, call: calling, hands: says, read } => {
                (tag, call) = (*drawn, *calling);
                let mut says = says.iter().fold(Count::new(), |mut count, &task| {
                    put(&mut count, task);
                    count
                });
                if let Some(line) = calling {
                    put(&mut says, held(line));
                }
                if says != hands {
                    faults.add("memory", || {
                        let (more, less) = (apart(&says, &hands), apart(&hands, &says));
                        format!("as it was carried on it said it has {more:?} besides what its journal says, and not {less:?}")
                    });
                }
                // How far it had read: nowhere past the cut, and what was for it there it took.
                for (from, &count) in (1u8..).zip(read).filter(|&(from, _)| from != me) {
                    let there = outboxes.of(from);
                    let known = there.iter().take_while(|(seq, _)| cut.is_none_or(|cut| *seq <= cut)).count() as u64;
                    if count > known {
                        faults.add("ahead", || {
                            format!("before it was copied it had read {count} lines of agent {from}, and its branch was cut where there are {known}")
                        });
                    }
                    let handed = there.iter().take(count as usize).filter(|(_, line)| line.to == me).count();
                    if handed != took[usize::from(from) - 1].len() {
                        faults.add("took", || {
                            format!(
                                "in the {count} lines of agent {from} that it had read are {handed} tasks for it, and it took {}",
                                took[usize::from(from) - 1].len()
                            )
                        });
                    }
                }
                None
            }
            Entry::Gave { task, to } => Some(Line { task: task.number, hop: task.hop, from: me, to: *to, tag }),
            Entry::Did { task } => Some(Line { task: task.number, hop: task.hop, from: me, to: 0, tag }),
            Entry::Took { task, from } => {
                put(&mut hands, *task);
                match took.get_mut(usize::from(*from).wrapping_sub(1)).filter(|_| *from != me) {
                    Some(took) => {
                        took.push(*task);
                        // What it knew before it was carried on is not above the cut.
                        let line = outboxes.between(*from, me).nth(took.len() - 1);
                        if let (true, Some(cut), Some(&(seq, _))) = (before, cut, line) {
                            if seq > cut {
                                faults.add("ahead", || format!("before it was copied it took task {}, which was handed to it at version {seq}, and its branch was cut at {cut}", task.number));
                            }
                        }
                    }
                    None => faults.add("took", || format!("it took task {} from agent {from}, and there is none", task.number)),
                }
                None
            }
            Entry::Failed { task, errno } => {
                failed = true;
                faults.add("failed", || format!("the append for task {} was answered with the error {errno}", task.number));
                None
            }
            Entry::Missed { from, errno } => {
                faults.add("failed", || format!("a look at the outbox of agent {from} was answered with the error {errno}"));
                None
            }
            Entry::End { done, hands: says } => {
                let known = outboxes.lines.iter().flatten().filter(|(_, line)| line.is_done()).map(|(_, line)| line.task);
                let known = known.collect::<std::collections::HashSet<u32>>().len() as u32;
                if !failed && *done < plan.tasks {
                    faults.add("gave-up", || {
                        format!("it heard nothing new for too long and stopped, and knew of {done} of {} tasks that they are done", plan.tasks)
                    });
                }
                let has: u32 = hands.values().sum();
                if !failed && (*says != has || *done > known) {
                    faults.add("memory", || {
                        format!("it stopped with {says} tasks and knew of {done} done; by its journal it has {has}, and by the log {known} are done")
                    });
                }
                None
            }
        };
        let Some(mut line) = appended else { continue };
        // The append it was in when it was copied was made before, with the tag from before.
        if let Some(calling) = call.take() {
            if (calling.task, calling.hop, calling.to) != (line.task, line.hop, line.to) {
                faults.add("memory", || format!("it was in the append of {calling:?} as it was copied, and was then answered for {line:?}"));
            }
            line = calling;
        }
        if !take(&mut hands, held(&line)) {
            faults.add("memory", || format!("it handed on or did task {} at its handoff {}, which it did not have", line.task, line.hop));
        }
        if let (true, Some(cut), Some(&(seq, _))) = (before, cut, outboxes.of(me).get(wrote.len())) {
            if seq > cut {
                faults.add("ahead", || {
                    format!(
                        "before it was copied its append for task {} had returned, which is at version {seq}, and its branch was cut at {cut}",
                        line.task
                    )
                });
            }
        }
        own += u32::from(seat.member.parent.is_none() || !before);
        wrote.push(line);
    }
    if own == 0 {
        faults.add("nothing-tested", || "it appended nothing of its own".into());
    }

    // Its outbox: what it was told of is there, in that order, and nothing else.
    let there: Vec<Line> = outboxes.of(me).iter().map(|&(_, line)| line).collect();
    if there != wrote {
        let mut left: HashMap<Line, i64> = HashMap::new();
        for line in &there {
            *left.entry(*line).or_default() += 1;
        }
        for line in &wrote {
            *left.entry(*line).or_default() -= 1;
        }
        if left.values().all(|&count| count == 0) {
            faults.add("order", || "its lines are in its outbox in another order than it was told".into());
        }
        // In an order that is the same each time.
        let mut left: Vec<(Line, i64)> = left.into_iter().filter(|&(_, count)| count != 0).collect();
        left.sort_by_key(|(line, _)| (line.task, line.hop, line.tag));
        for (line, count) in left {
            let class = if count > 0 { "unheard" } else { "gone" };
            // A line whose append failed may be there or not.
            if !(failed && count > 0) {
                faults.add(class, || match count > 0 {
                    true => format!("its outbox has {line:?}, and it was never told so"),
                    false => format!("it was told that {line:?} is in its outbox, and it is not"),
                });
            }
        }
    }
    // What it read of each teammate: the lines for it, from the first on.
    for from in (1..=plan.team).filter(|&from| from != me) {
        let mut lines = outboxes.between(from, me).map(|(_, line)| Task { number: line.task, hop: line.hop });
        for task in &took[usize::from(from) - 1] {
            let line = lines.next();
            if line != Some(*task) {
                faults.add("took", || format!("it took {task:?} from agent {from}, whose next line for it was {line:?}"));
                break;
            }
        }
        for task in lines {
            faults.add("untaken", || format!("agent {from} handed it {task:?}, and it never took it"));
        }
    }
}

/// What `one` has more of than `other`, a few of them.
fn apart(one: &Count, other: &Count) -> Vec<Task> {
    one.iter().filter(|&(task, count)| other.get(task).is_none_or(|others| others < count)).map(|(&task, _)| task).take(3).collect()
}

/// The team together: the law as it was copied, every handoff, and the law at the end.
fn team(name: &str, plan: Plan, seats: &[Seat], outboxes: &[&Outboxes], faults: &mut Faults) -> World {
    let tasks = plan.tasks as usize;
    // Of each agent the lines on its own branch: the one branch they share, if they do.
    let mut lines: Vec<(Seq, Line)> = seats.iter().zip(outboxes).flat_map(|(seat, outboxes)| outboxes.of(seat.member.agent)).copied().collect();
    lines.sort_by_key(|&(seq, line)| (seq, line.from));
    let known = |line: &Line| (1..=plan.tasks).contains(&line.task);
    for (seq, line) in lines.iter().filter(|(_, line)| !known(line)) {
        faults.add("chain", || format!("version {seq} is of a task that is none: {line:?}"));
    }
    lines.retain(|(_, line)| known(line));

    // Every handoff, in the order the volume has them.
    if seats.iter().all(|seat| seat.place.branch == seats[0].place.branch) {
        let mut with: Vec<(u8, u32, bool)> = (1..=plan.tasks).map(|task| (plan.dealt(task), 0, false)).collect();
        for (seq, line) in &lines {
            let now = &mut with[line.task as usize - 1];
            let &mut (agent, hop, done) = now;
            let last = hop == plan.handed(line.task);
            let right = match line.is_done() {
                true => last && line.hop == hop,
                false => !last && line.hop == hop + 1 && line.to != line.from && line.to <= plan.team,
            };
            if done || agent != line.from || !right {
                faults.add("chain", || {
                    let was = if done { "done".into() } else { format!("with agent {agent} after {hop} of its {} handoffs", plan.handed(line.task)) };
                    format!("version {seq} is {line:?}, and the task was {was}")
                });
            }
            *now = (line.to, line.hop, line.is_done());
        }
    }

    // The end: each task is done once.
    let mut done = vec![0u32; tasks];
    for (_, line) in lines.iter().filter(|(_, line)| line.is_done()) {
        done[line.task as usize - 1] += 1;
    }
    for (task, &count) in done.iter().enumerate().filter(|&(_, &count)| count != 1) {
        match count {
            0 => faults.add("lost", || format!("task {} was never done", task + 1)),
            _ => faults.add("twice", || format!("task {} was done {count} times", task + 1)),
        }
    }

    let copied = seats.iter().any(|seat| seat.member.parent.is_some());
    let cut = seats.iter().all(|seat| seat.cut().is_some() && seat.journal.again.is_some());
    let (cut, places) = if cut { at_the_cut(plan, seats, outboxes, faults) } else { Default::default() };
    if copied && cut.is_none() {
        faults.add("nothing-tested", || {
            "it was copied, and where its tasks were then cannot be told: a copy has no branch, or never found that it is one".into()
        });
    }
    let count = |of: fn(u32) -> bool| done.iter().filter(|&&count| of(count)).count() as u32;
    World {
        name: name.into(),
        copied,
        tasks: plan.tasks,
        branches: seats.iter().map(|seat| (seat.place.branch, seat.cut())).collect(),
        cut,
        places,
        once: count(|count| count == 1),
        lost: count(|count| count == 0),
        twice: count(|count| count > 1),
        lines,
        done,
    }
}

/// Where each task was as the team's copies began: by what each memory said it has, and by what
/// the volume had at the version the agent's branch was cut at.
fn at_the_cut(plan: Plan, seats: &[Seat], outboxes: &[&Outboxes], faults: &mut Faults) -> (Option<Cut>, Vec<Vec<(At, u8)>>) {
    let mut places: Vec<Vec<(At, u8)>> = vec![Vec::new(); plan.tasks as usize];
    let mut at = |task: u32, place: At, agent: u8| {
        if let Some(places) = places.get_mut((task as usize).wrapping_sub(1)) {
            places.push((place, agent));
        }
    };
    for (seat, outboxes) in seats.iter().zip(outboxes) {
        let (me, cut) = (seat.member.agent, seat.cut().unwrap_or(0));
        let Some(Entry::Again { call, hands, .. }) = seat.journal.again.map(|again| &seat.journal.entries[again]) else { continue };
        for task in hands {
            at(task.number, At::Memory, me);
        }
        for (_, line) in outboxes.of(me).iter().filter(|(seq, line)| *seq <= cut && line.is_done()) {
            at(line.task, At::Done, me);
        }
        // The append it was in: if the volume had it at the cut, that is where the task was.
        if let Some(line) = call {
            if !outboxes.of(me).iter().any(|(seq, there)| *seq <= cut && there == line) {
                at(line.task, At::Call, me);
            }
        }
        // What the volume had for it, and its memory did not.
        for from in (1..=plan.team).filter(|&from| from != me) {
            let took = seat.before().iter().filter(|entry| matches!(entry, Entry::Took { from: of, .. } if *of == from)).count();
            for (_, line) in outboxes.between(from, me).take_while(|(seq, _)| *seq <= cut).skip(took) {
                at(line.task, At::Volume, me);
            }
        }
    }
    let mut tally = Cut::default();
    for (task, places) in places.iter().enumerate() {
        let task = task + 1;
        match places[..] {
            [] => {
                tally.lost += 1;
                faults.add("cut-lost", || format!("as the team was copied task {task} was in no memory, not on the volume and not done"));
            }
            [(At::Done, _)] => tally.done += 1,
            [(At::Memory, _)] => tally.memory += 1,
            [(At::Volume, _)] => tally.volume += 1,
            [(At::Call, _)] => tally.call += 1,
            _ => {
                tally.twice += 1;
                faults.add("cut-twice", || {
                    let all: Vec<String> = places
                        .iter()
                        .map(|(at, agent)| match at {
                            At::Done => format!("done by agent {agent}"),
                            At::Memory => format!("in agent {agent}'s memory"),
                            At::Volume => format!("on the volume for agent {agent}"),
                            At::Call => format!("in a call of agent {agent}"),
                        })
                        .collect();
                    format!("as the team was copied task {task} was {}", all.join(" and "))
                });
            }
        }
    }
    (Some(tally), places)
}

/// The worlds of a run for whoever draws them: each line of every outbox, by version.
fn drawing(report: &Report) -> serde_json::Value {
    let worlds = report.worlds.iter().map(|world| {
        let lines: Vec<_> = world.lines.iter().map(|(seq, line)| serde_json::json!([seq, line.task, line.hop, line.from, line.to])).collect();
        let branches: Vec<_> = world.branches.iter().map(|(branch, cut)| serde_json::json!([branch.0, cut])).collect();
        let cut = world.cut.map(|cut| serde_json::json!({ "done": cut.done, "memory": cut.memory, "volume": cut.volume, "call": cut.call, "lost": cut.lost, "twice": cut.twice }));
        let name = |at: &At| match at {
            At::Done => "done",
            At::Memory => "memory",
            At::Volume => "volume",
            At::Call => "call",
        };
        let places: Vec<Vec<_>> = world.places.iter().map(|places| places.iter().map(|(at, agent)| serde_json::json!([name(at), agent])).collect()).collect();
        serde_json::json!({ "name": world.name, "copied": world.copied, "tasks": world.tasks, "branches": branches, "cut": cut, "places": places, "lines": lines, "done": world.done })
    });
    serde_json::Value::Array(worlds.collect())
}

/// `fools-host handoffs LOG DIR [FILE]`: says what was found, and whether nothing was. FILE is
/// given the lines of every team, for whoever draws them.
pub fn run(log: &Path, dir: &Path, file: Option<&Path>) -> anyhow::Result<bool> {
    anyhow::ensure!(log.is_file(), "there is no log at {}", log.display());
    let store = match LogStore::open(log) {
        Err(Error::Locked) => anyhow::bail!("{} is being served: read a copy of it", log.display()),
        opened => opened.map_err(|error| anyhow::anyhow!("cannot open {}: {error}", log.display()))?,
    };
    let report = check(&store, &members(dir)?);
    for fault in &report.told {
        println!("FAULT {fault}");
    }
    for world in &report.worlds {
        let mut branches: Vec<String> = world
            .branches
            .iter()
            .map(|(branch, cut)| match cut {
                Some(cut) => format!("branch {} cut at {cut}", branch.0),
                None => format!("branch {}", branch.0),
            })
            .collect();
        branches.dedup();
        print!(
            "world {}: {} agents on {}: {} tasks, {} lines",
            world.name,
            world.branches.len(),
            branches.join(", "),
            world.tasks,
            world.lines.len()
        );
        if let Some(cut) = world.cut {
            print!("; as it was copied {} done, {} in a memory, {} on the volume, {} in a call", cut.done, cut.memory, cut.volume, cut.call);
            print!(", {} nowhere, {} in two places", cut.lost, cut.twice);
        }
        println!("; at the end {} done once, {} never, {} more than once", world.once, world.lost, world.twice);
    }
    if let Some(file) = file {
        std::fs::write(file, drawing(&report).to_string())?;
    }
    match report.sound() {
        true => println!("handoffs: in every world each task was in one place as it was copied, and was done once"),
        false => {
            let classes: Vec<String> = report.faults.iter().map(|(class, count)| format!("{class} {count}")).collect();
            println!("handoffs: NOT SOUND, {} faults: {}", report.faults.values().sum::<u64>(), classes.join(", "));
        }
    }
    Ok(report.sound())
}
