//! A team that hands tasks on, and what the handoff check reads.
//!
//! A team is a few programs, one in each machine (`fools-guest agent`), that share a
//! directory of the volume and have a number of tasks to do between them. There is no
//! model in them: an agent here is a program that takes a task, hands it on or does it,
//! and looks for more. What matters is where a task *is*:
//!
//! * **in an agent's memory**, and nowhere else: no file says who has it;
//! * **on the volume**: handed on by one agent, and not yet read by the other;
//! * **in a call**: gone from an agent's memory into a `write` that has not returned;
//! * **done**: a line on the volume says so.
//!
//! A task is in exactly one of these at any moment, and is done once. A copy of the team
//! must keep that, whenever it is made, and it can only if the memories and the volume are
//! copied as they were at one moment. `fools-host handoffs` holds a run to it.
//!
//! Each agent appends to a file of its own, `out-N`, its **outbox**, and reads the others'.
//! A **line** is [`LINE`] bytes: the task, which handoff of it this is, from whom, to whom
//! (0: it is done), and a tag that is drawn anew whenever the machine's memory was carried on.
//!
//! The tasks are dealt out round the team, and how often each is handed on before it is
//! done follows from its number, so that some are done early and some late.
//!
//! The **journal** is on the machine's own disk, and the agent never reads it. One entry on a
//! line, each written once the call it tells of has returned:
//!
//! | Entry | Written |
//! |---|---|
//! | `begin TAG ME TEAM TASKS HOPS` | at the start |
//! | `again TAG CALL HANDS READ` | when the memory finds that it was carried on, before it begins a call or takes the answer of the one it was in: the append it was in, or `-`, every task in its memory, and how many lines it had read of each outbox |
//! | `gave TASK HOP TO` | the append that handed the task on returned |
//! | `did TASK HOP` | the append that says it is done returned |
//! | `took TASK HOP FROM` | it read a line with a task for it |
//! | `failed TASK HOP ERRNO` | an append returned an error; the agent then stops |
//! | `missed FROM ERRNO` | a look at an outbox returned an error: it found nothing there, and does not know what it missed |
//! | `end DONE HANDS` | when it stops: how many tasks it knows are done, how many it still has |

use crate::witness::hash_on;
use std::collections::VecDeque;

/// Bytes of one line of an outbox.
pub const LINE: usize = 34;

/// How many lines an agent appends at most before it looks at the others' outboxes. So
/// some of what was handed to it lies on the volume, unread, whenever it is captured.
pub const BURST: u32 = 6;

/// A task, and how often it was handed on so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Task {
    pub number: u32,
    pub hop: u32,
}

/// One line of an outbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Line {
    pub task: u32,
    /// Which handoff of the task this is, from 1; for a task that is done, the last one's.
    pub hop: u32,
    pub from: u8,
    /// 0 if the line says that the task is done.
    pub to: u8,
    /// Of the memory that made the line.
    pub tag: u64,
}

impl Line {
    fn text(&self) -> String {
        format!("{:06} {:03} {:02} {:02} {:016x}\n", self.task, self.hop, self.from, self.to, self.tag)
    }

    pub fn bytes(&self) -> [u8; LINE] {
        self.text().as_bytes().try_into().expect("no team has numbers of more digits: see Plan::sane")
    }

    pub fn of(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let words: Vec<&str> = text.strip_suffix('\n')?.split(' ').collect();
        let [task, hop, from, to, tag] = words[..] else { return None };
        let line = Self {
            task: task.parse().ok()?,
            hop: hop.parse().ok()?,
            from: from.parse().ok()?,
            to: to.parse().ok()?,
            tag: u64::from_str_radix(tag, 16).ok()?,
        };
        // By its text: what others wrote can have numbers that no line has room for.
        (bytes.len() == LINE && line.text().as_bytes() == bytes).then_some(line)
    }

    pub fn is_done(&self) -> bool {
        self.to == 0
    }
}

/// What a team has to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// How many agents there are, numbered from 1.
    pub team: u8,
    /// How many tasks, numbered from 1.
    pub tasks: u32,
    /// No task is handed on more often than this.
    pub hops: u32,
}

impl Plan {
    /// Whether its numbers fit a line, and there is somebody to hand a task to.
    pub fn sane(&self) -> bool {
        (2..=99).contains(&self.team) && (1..=999_999).contains(&self.tasks) && (1..=999).contains(&self.hops)
    }

    /// Who has a task at the beginning.
    pub fn dealt(&self, task: u32) -> u8 {
        ((task - 1) % u32::from(self.team)) as u8 + 1
    }

    /// How often a task is handed on before whoever has it does it: 1 to `hops`.
    pub fn handed(&self, task: u32) -> u32 {
        1 + (mix(task, 0) % u64::from(self.hops)) as u32
    }

    /// Whom `from` hands a task to: one of the others.
    pub fn next(&self, from: u8, task: Task) -> u8 {
        let step = 1 + (mix(task.number, task.hop + 1) % (u64::from(self.team) - 1)) as u8;
        (from - 1 + step) % self.team + 1
    }
}

fn mix(task: u32, hop: u32) -> u64 {
    let mixed = hash_on(hash_on(crate::witness::HASH_OF_NOTHING, &task.to_le_bytes()), &hop.to_le_bytes());
    mixed ^ (mixed >> 29)
}

/// One entry of a journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Begin { tag: u64, me: u8, plan: Plan },
    Again { tag: u64, call: Option<Line>, hands: Vec<Task>, read: Vec<u64> },
    Gave { task: Task, to: u8 },
    Did { task: Task },
    Took { task: Task, from: u8 },
    Failed { task: Task, errno: i32 },
    Missed { from: u8, errno: i32 },
    End { done: u32, hands: u32 },
}

impl Entry {
    /// The entry as its line in the journal, with the newline.
    pub fn text(&self) -> String {
        match self {
            Self::Begin { tag, me, plan } => format!("begin {tag:016x} {me} {} {} {}\n", plan.team, plan.tasks, plan.hops),
            Self::Again { tag, call, hands, read } => {
                let call = call.map_or("-".into(), |line| format!("{}.{}.{}.{}.{:016x}", line.task, line.hop, line.from, line.to, line.tag));
                let hands: Vec<String> = hands.iter().map(|task| format!("{}.{}", task.number, task.hop)).collect();
                let hands = if hands.is_empty() { "-".into() } else { hands.join(",") };
                let read: Vec<String> = read.iter().map(u64::to_string).collect();
                format!("again {tag:016x} {call} {hands} {}\n", read.join(","))
            }
            Self::Gave { task, to } => format!("gave {} {} {to}\n", task.number, task.hop),
            Self::Did { task } => format!("did {} {}\n", task.number, task.hop),
            Self::Took { task, from } => format!("took {} {} {from}\n", task.number, task.hop),
            Self::Failed { task, errno } => format!("failed {} {} {errno}\n", task.number, task.hop),
            Self::Missed { from, errno } => format!("missed {from} {errno}\n"),
            Self::End { done, hands } => format!("end {done} {hands}\n"),
        }
    }

    /// The entry a line of a journal is, without its newline.
    pub fn of(line: &str) -> Option<Self> {
        let words: Vec<&str> = line.split(' ').collect();
        let hex = |word: &str| u64::from_str_radix(word, 16).ok().filter(|_| word.len() == 16);
        let task = |number: &str, hop: &str| Some(Task { number: number.parse().ok()?, hop: hop.parse().ok()? });
        Some(match words[..] {
            ["begin", tag, me, team, tasks, hops] => Self::Begin {
                tag: hex(tag)?,
                me: me.parse().ok()?,
                plan: Plan { team: team.parse().ok()?, tasks: tasks.parse().ok()?, hops: hops.parse().ok()? },
            },
            ["again", tag, call, hands, read] => {
                let call = match call.split('.').collect::<Vec<_>>()[..] {
                    ["-"] => None,
                    [number, hop, from, to, made] => Some(Line {
                        task: number.parse().ok()?,
                        hop: hop.parse().ok()?,
                        from: from.parse().ok()?,
                        to: to.parse().ok()?,
                        tag: hex(made)?,
                    }),
                    _ => return None,
                };
                let hands = match hands {
                    "-" => Vec::new(),
                    hands => hands.split(',').map(|one| one.split_once('.').and_then(|(number, hop)| task(number, hop))).collect::<Option<_>>()?,
                };
                let read = read.split(',').map(|one| one.parse().ok()).collect::<Option<_>>()?;
                Self::Again { tag: hex(tag)?, call, hands, read }
            }
            ["gave", number, hop, to] => Self::Gave { task: task(number, hop)?, to: to.parse().ok()? },
            ["did", number, hop] => Self::Did { task: task(number, hop)? },
            ["took", number, hop, from] => Self::Took { task: task(number, hop)?, from: from.parse().ok()? },
            ["failed", number, hop, errno] => Self::Failed { task: task(number, hop)?, errno: errno.parse().ok()? },
            ["missed", from, errno] => Self::Missed { from: from.parse().ok()?, errno: errno.parse().ok()? },
            ["end", done, hands] => Self::End { done: done.parse().ok()?, hands: hands.parse().ok()? },
            _ => return None,
        })
    }
}

/// The one call an agent makes next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    /// Append the line to its own outbox.
    Append(Line),
    /// Read the outbox of `of` from `offset` on.
    Look { of: u8, offset: u64 },
}

/// An agent's memory: all it knows, and the call it is in. It does nothing itself: whoever runs
/// it makes the call [`Agent::next_call`] names and brings back the answer. So a test can copy it
/// between any two steps, as a capture does.
#[derive(Clone, Debug)]
pub struct Agent {
    me: u8,
    plan: Plan,
    tag: u64,
    /// The tasks it has, the one it had longest first.
    hands: VecDeque<Task>,
    /// How far it has read each outbox, by the agent's number less one.
    read: Vec<u64>,
    /// Which tasks it knows are done, by their number less one, and how many.
    done: Vec<bool>,
    known: u32,
    call: Option<Call>,
    /// Whose outbox it looks at next, if it is looking.
    looking: Option<u8>,
    /// Lines appended since it last looked, and whether this look found any.
    wrote: u32,
    found: bool,
    /// Looks at all the others in a row that found nothing, and how many it bears.
    idle: u32,
    patience: u32,
    ended: bool,
}

impl Agent {
    /// Agent `me` of the team at the beginning. It stops when all tasks are done, or when it
    /// looked at the others' outboxes `patience` times in a row and found nothing new.
    pub fn new(me: u8, plan: Plan, tag: u64, patience: u32) -> (Self, Entry) {
        assert!(plan.sane() && (1..=plan.team).contains(&me), "agent {me} of {plan:?}");
        let agent = Self {
            me,
            plan,
            tag,
            hands: (1..=plan.tasks).filter(|&task| plan.dealt(task) == me).map(|number| Task { number, hop: 0 }).collect(),
            read: vec![0; plan.team.into()],
            done: vec![false; plan.tasks as usize],
            known: 0,
            call: None,
            looking: None,
            wrote: 0,
            found: false,
            idle: 0,
            patience,
            ended: false,
        };
        (agent, Entry::Begin { tag, me, plan })
    }

    /// The agent after `of`, but for itself.
    fn after(&self, of: u8) -> Option<u8> {
        (of + 1..=self.plan.team).find(|&other| other != self.me)
    }

    /// The call to make now; `None` once it has stopped.
    pub fn next_call(&mut self) -> Option<Call> {
        if self.ended {
            return None;
        }
        if self.looking.is_none() && (self.hands.is_empty() || self.wrote >= BURST) {
            (self.looking, self.wrote, self.found) = (self.after(0), 0, false);
        }
        let call = match (self.looking, self.hands.front()) {
            (Some(of), _) => Call::Look { of, offset: self.read[usize::from(of) - 1] },
            (None, None) => unreachable!("with nothing in hand it looks"),
            (None, Some(&task)) => {
                // From here on the task is in the call, and not in its memory.
                self.hands.pop_front();
                let last = task.hop == self.plan.handed(task.number);
                let (hop, to) = if last { (task.hop, 0) } else { (task.hop + 1, self.plan.next(self.me, task)) };
                Call::Append(Line { task: task.number, hop, from: self.me, to, tag: self.tag })
            }
        };
        self.call = Some(call);
        Some(call)
    }

    /// The memory was carried on: between two calls, or in one whose answer it has not yet taken.
    pub fn carried(&mut self, tag: u64) -> Entry {
        self.tag = tag;
        let call = match self.call {
            Some(Call::Append(line)) => Some(line),
            _ => None,
        };
        let read = self.read.iter().map(|bytes| bytes / LINE as u64).collect();
        Entry::Again { tag, call, hands: self.hands.iter().copied().collect(), read }
    }

    /// The append returned.
    pub fn appended(&mut self, answer: Result<(), i32>) -> Vec<Entry> {
        let Some(Call::Append(line)) = self.call.take() else { panic!("no append was asked for") };
        let task = Task { number: line.task, hop: line.hop };
        if let Err(errno) = answer {
            // Whether the line is there is not known, so nor is where the task is.
            self.ended = true;
            return vec![Entry::Failed { task, errno }, self.end()];
        }
        self.wrote += 1;
        if !line.is_done() {
            return vec![Entry::Gave { task, to: line.to }];
        }
        self.learn(line.task);
        let mut entries = vec![Entry::Did { task }];
        entries.extend(self.finished());
        entries
    }

    /// The read returned `bytes`, of which only whole lines count. `more` if there may be more after them.
    pub fn looked(&mut self, bytes: &[u8], more: bool) -> Vec<Entry> {
        let Some(Call::Look { of, .. }) = self.call.take() else { panic!("no look was asked for") };
        let mut entries = Vec::new();
        let lines = bytes.as_chunks::<LINE>().0;
        for line in lines.iter().filter_map(|line| Line::of(line)) {
            if line.is_done() {
                self.learn(line.task);
            } else if line.to == self.me {
                let task = Task { number: line.task, hop: line.hop };
                self.hands.push_back(task);
                entries.push(Entry::Took { task, from: of });
            }
        }
        self.read[usize::from(of) - 1] += (lines.len() * LINE) as u64;
        self.found |= !lines.is_empty();
        if !more {
            self.looking = self.after(of);
            if self.looking.is_none() {
                self.idle = if self.found { 0 } else { self.idle + 1 };
            }
        }
        entries.extend(self.finished());
        entries
    }

    /// The read returned an error. It looks there again another time.
    pub fn missed(&mut self, errno: i32) -> Vec<Entry> {
        let Some(Call::Look { of, .. }) = self.call else { panic!("no look was asked for") };
        let mut entries = vec![Entry::Missed { from: of, errno }];
        entries.extend(self.looked(&[], false));
        entries
    }

    fn learn(&mut self, task: u32) {
        if let Some(done) = self.done.get_mut(task as usize - 1).filter(|done| !**done) {
            *done = true;
            self.known += 1;
        }
    }

    /// Stops it if nothing is left to do, or nothing came for too long.
    fn finished(&mut self) -> Option<Entry> {
        let nothing_left = self.hands.is_empty() && self.known == self.plan.tasks;
        self.ended = nothing_left || (self.hands.is_empty() && self.idle >= self.patience);
        self.ended.then(|| self.end())
    }

    fn end(&self) -> Entry {
        Entry::End { done: self.known, hands: self.hands.len() as u32 }
    }
}

/// The name of an agent's outbox in the team's directory.
pub fn outbox(agent: u8) -> String {
    format!("out-{agent}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: Plan = Plan { team: 3, tasks: 40, hops: 5 };

    #[test]
    fn a_line_and_an_entry_read_back_as_what_was_written() {
        for line in [Line { task: 1, hop: 1, from: 1, to: 2, tag: 0 }, Line { task: 999_999, hop: 999, from: 99, to: 0, tag: u64::MAX }] {
            assert_eq!(Line::of(&line.bytes()), Some(line));
            let mut bytes = line.bytes();
            bytes[LINE - 1] = b' ';
            assert_eq!(Line::of(&bytes), None);
        }
        let line = Line { task: 7, hop: 2, from: 1, to: 3, tag: 0xabc };
        assert_eq!(Line::of(&line.bytes()[1..]), None);
        assert_eq!(Line::of(b"+00007 002 01 03 0000000000000abc\n"), None, "written otherwise than a line is");
        for wider in [b"1000000 01 01 02 0000000000000abc\n", b"0000001 1000 01 02 000000000000ab\n", b"000001 001 255 02 00000000000abcd\n"] {
            assert_eq!(Line::of(wider), None, "as long as a line, with a number no line has room for");
        }
        let (task, other) = (Task { number: 7, hop: 2 }, Task { number: 40, hop: 0 });
        for entry in [
            Entry::Begin { tag: 9, me: 2, plan: PLAN },
            Entry::Again { tag: 9, call: None, hands: vec![], read: vec![0, 0, 0] },
            Entry::Again { tag: 9, call: Some(line), hands: vec![task, other], read: vec![0, 12, 7] },
            Entry::Gave { task, to: 3 },
            Entry::Did { task },
            Entry::Took { task, from: 1 },
            Entry::Failed { task, errno: 5 },
            Entry::Missed { from: 3, errno: 5 },
            Entry::End { done: 40, hands: 0 },
        ] {
            let text = entry.text();
            assert_eq!(Entry::of(text.trim_end_matches('\n')), Some(entry), "{text}");
        }
        for text in [
            "",
            "gave 1 2",
            "again 0000000000000009 - -",
            "again 0000000000000009 1.2 - 0,0,0",
            "again 0000000000000009 - 1 0,0,0",
            "again 0000000000000009 - - 0,,0",
            "end 1",
            "begin 9 1 3 40 5",
        ] {
            assert_eq!(Entry::of(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_plan_deals_every_task_and_hands_none_to_whom_it_is_from() {
        let mut dealt = [0; 3];
        for number in 1..=PLAN.tasks {
            dealt[usize::from(PLAN.dealt(number)) - 1] += 1;
            assert!((1..=PLAN.hops).contains(&PLAN.handed(number)));
            for (from, hop) in (1..=3).flat_map(|from| (0..5).map(move |hop| (from, hop))) {
                let to = PLAN.next(from, Task { number, hop });
                assert!(to != from && (1..=3).contains(&to), "{from} hands {number} to {to}");
            }
        }
        assert_eq!(dealt, [14, 13, 13]);
        for plan in [
            Plan { team: 1, ..PLAN },
            Plan { team: 100, ..PLAN },
            Plan { tasks: 0, ..PLAN },
            Plan { tasks: 1_000_000, ..PLAN },
            Plan { hops: 0, ..PLAN },
        ] {
            assert!(!plan.sane(), "{plan:?}");
        }
    }

    /// Runs a team on outboxes in memory, one step at a time in turn.
    fn play(mut team: Vec<Agent>, outboxes: &mut [Vec<u8>]) -> Vec<Vec<Entry>> {
        let mut journals = vec![Vec::new(); team.len()];
        for _ in 0..100_000 {
            let mut going = false;
            for (at, agent) in team.iter_mut().enumerate() {
                let Some(call) = agent.next_call() else { continue };
                going = true;
                journals[at].extend(match call {
                    Call::Append(line) => {
                        outboxes[at].extend(line.bytes());
                        agent.appended(Ok(()))
                    }
                    Call::Look { of, offset } => {
                        let rest = &outboxes[usize::from(of) - 1][offset as usize..];
                        let some = &rest[..rest.len().min(2 * LINE + 5)];
                        agent.looked(some, some.len() < rest.len())
                    }
                });
            }
            if !going {
                return journals;
            }
        }
        panic!("the team never stops");
    }

    #[test]
    fn a_team_does_every_task_once_and_stops() {
        let team = (1..=3).map(|me| Agent::new(me, PLAN, me.into(), 5).0).collect();
        let mut outboxes = vec![Vec::new(); 3];
        let journals = play(team, &mut outboxes);
        let mut done = vec![0; 40];
        let mut lines = 0;
        for line in outboxes.iter().flat_map(|outbox| outbox.chunks(LINE)).map(|line| Line::of(line).unwrap()) {
            lines += 1;
            if line.is_done() {
                assert_eq!(line.hop, PLAN.handed(line.task));
                done[line.task as usize - 1] += 1;
            }
        }
        assert_eq!(done, vec![1; 40]);
        assert_eq!(lines, (1..=40).map(|task| PLAN.handed(task) + 1).sum::<u32>());
        for journal in journals {
            assert_eq!(journal.last(), Some(&Entry::End { done: 40, hands: 0 }));
        }
    }

    #[test]
    fn an_agent_that_hears_nothing_stops_after_its_patience_and_one_that_failed_at_once() {
        let (mut agent, _) = Agent::new(1, PLAN, 1, 5);
        let mut looks = 0;
        let last = loop {
            let entries = match agent.next_call().expect("it has not said that it ends") {
                Call::Append(_) => agent.appended(Ok(())),
                Call::Look { .. } => {
                    looks += 1;
                    agent.looked(&[], false)
                }
            };
            if let Some(Entry::End { done, hands }) = entries.last() {
                break (*done, *hands);
            }
        };
        assert_eq!(last, (0, 0));
        // Two looks each time: two in a row after every sixth line while it had tasks, then until it gave up.
        assert!(looks >= 10, "{looks}");
        assert_eq!(agent.next_call(), None);

        let (mut agent, _) = Agent::new(1, PLAN, 1, 5);
        let Some(Call::Append(line)) = agent.next_call() else { panic!("it has tasks") };
        let entries = agent.appended(Err(5));
        assert_eq!(entries, [Entry::Failed { task: Task { number: line.task, hop: line.hop }, errno: 5 }, Entry::End { done: 0, hands: 13 }]);
        assert_eq!(agent.next_call(), None);
    }

    #[test]
    fn a_memory_that_was_carried_on_says_what_it_has_and_what_it_was_calling() {
        let (mut agent, _) = Agent::new(1, PLAN, 1, 5);
        let Some(Call::Append(line)) = agent.next_call() else { panic!("it has tasks") };
        let Entry::Again { tag: 2, call, hands, read } = agent.carried(2) else { panic!() };
        assert_eq!((call, hands.len(), read), (Some(line), 13, vec![0, 0, 0]));
        assert!(hands.iter().all(|task| task.number != line.task), "the task in the call is not in its memory too");
        assert_eq!(line.tag, 1, "the line was made before");
        agent.appended(Ok(()));
        let Entry::Again { call: None, hands, .. } = agent.carried(3) else { panic!("it is in no call") };
        assert_eq!(hands.len(), 13);
        let Some(Call::Append(next)) = agent.next_call() else { panic!("it has tasks") };
        assert_eq!(next.tag, 3);
    }
}
