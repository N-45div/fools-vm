//! A team of agents run in one process, to be copied at any moment and held to the law by the
//! handoff check. The agents are the ones that run in the machines
//! (`fools_proto::handoff::Agent`), the volume is a `MemStore`, and this does what the daemon, the
//! service and virtax do between them. A capture copies an agent's memory between any two steps:
//! before it makes a call, while the call is on its way, or once it is done and not yet answered.
//! Dice decide whose step is next, where the captures come and how far a held team reads on.

// Each test file uses some of it.
#![allow(dead_code)]

use fools_host::fleet::{Member as Mark, Universe};
use fools_host::handoffs::{check, Member, Report};
use fools_proto::handoff::{outbox, Agent, Call, Entry, Plan};
use fools_store::{BranchId, Ino, MemStore, Op, OpId, OpResult, Request, Seq, Store, Version, ROOT_INO};

pub const MAIN: BranchId = BranchId::MAIN;
pub const PLAN: Plan = Plan { team: 3, tasks: 60, hops: 7 };
const PATIENCE: u32 = 8;
const TOKEN: u128 = 0x0123_4567_89ab_cdef_0123_4567_89ab_cdef;

/// A small generator of repeatable random numbers (xorshift).
pub struct Dice(u64);

impl Dice {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    pub fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 8) % sides
    }
}

/// A machine with an agent in it.
#[derive(Clone)]
pub struct Machine {
    pub id: String,
    pub parent: Option<String>,
    pub world: String,
    pub me: u8,
    pub branch: BranchId,
    agent: Agent,
    /// The call it is in, and the answer if the volume has given one that it has not yet heard.
    call: Option<(Call, Option<Vec<u8>>)>,
    /// Its appends so far, and the session they are numbered in: an append on its way when the
    /// machine was copied keeps both.
    counter: u64,
    session: u128,
    /// The tag it draws as it next looks, if it was carried on since it last did.
    pub carried: Option<u64>,
    pub journal: Vec<Entry>,
}

impl Machine {
    /// It looks whether its memory was carried on, and says so in its journal if it was.
    fn carried_on(&mut self, sessions: &mut u128) {
        if let Some(tag) = self.carried.take() {
            self.journal.push(self.agent.carried(tag));
            // What it begins from here on is in a session of its own.
            *sessions += 1;
            (self.session, self.counter) = (*sessions, 0);
        }
    }
}

pub struct Run {
    pub store: MemStore,
    pub outboxes: Vec<Ino>,
    pub machines: Vec<Machine>,
    sessions: u128,
    /// The team and the task whose last line the volume answers for, and does not have.
    pub swallowed: Option<(&'static str, u32)>,
}

impl Run {
    /// A volume with the team's empty outboxes, and a machine for each agent.
    pub fn new() -> Self {
        let mut store = MemStore::new();
        let mut counter = 0;
        let mut make = |op: Op| {
            counter += 1;
            let made = store.commit(Request { branch: MAIN, id: OpId { session: 1, counter }, time_ns: 0, op }).unwrap();
            let OpResult::Created(ino) = made.result else { panic!("{made:?}") };
            ino
        };
        let parent = make(Op::Mkdir { parent: ROOT_INO, name: "team".into(), mode: 0o755 });
        let outboxes = (1..=PLAN.team).map(|me| make(Op::Create { parent, name: outbox(me).into(), mode: 0o644 })).collect();
        let machines = (1..=PLAN.team)
            .map(|me| {
                let (agent, begin) = Agent::new(me, PLAN, 0xa0 + u64::from(me), PATIENCE);
                let id = format!("mch_{me}");
                Machine {
                    id,
                    parent: None,
                    world: "first".into(),
                    me,
                    branch: MAIN,
                    agent,
                    call: None,
                    counter: 0,
                    session: 10 + u128::from(me),
                    carried: None,
                    journal: vec![begin],
                }
            })
            .collect();
        Self { store, outboxes, machines, sessions: 100, swallowed: None }
    }

    /// One step of a machine: it makes a call, the volume does it, or it takes the answer. False
    /// if it has stopped, or if it waits for an append and its branch is `held`.
    pub fn step(&mut self, at: usize, held: bool, dice: &mut Dice) -> bool {
        let machine = &mut self.machines[at];
        if let Some(Entry::End { .. }) = machine.journal.last() {
            return false;
        }
        match machine.call.take() {
            None => {
                machine.carried_on(&mut self.sessions);
                machine.call = machine.agent.next_call().map(|call| (call, None));
                machine.counter += u64::from(matches!(machine.call, Some((Call::Append(_), _))));
                machine.call.is_some()
            }
            Some((call @ Call::Append(_), None)) if held => {
                machine.call = Some((call, None));
                false
            }
            Some((call, None)) => {
                let answer = match call {
                    Call::Append(line) if line.is_done() && self.swallowed == Some((machine.world.as_str(), line.task)) => Vec::new(),
                    Call::Append(line) => {
                        let ino = self.outboxes[usize::from(machine.me) - 1];
                        let tip = self.store.tip(machine.branch).unwrap();
                        let offset = self.store.getattr(Version { branch: machine.branch, seq: tip }, ino).unwrap().size;
                        let id = OpId { session: machine.session, counter: machine.counter };
                        let op = Op::Write { ino, offset, data: line.bytes().to_vec().into() };
                        self.store.commit(Request { branch: machine.branch, id, time_ns: 0, op }).unwrap();
                        Vec::new()
                    }
                    Call::Look { of, offset } => {
                        let at = Version { branch: machine.branch, seq: self.store.tip(machine.branch).unwrap() };
                        let length = [34, 200, 4096][dice.roll(3) as usize];
                        self.store.read(at, self.outboxes[usize::from(of) - 1], offset, length).unwrap()
                    }
                };
                machine.call = Some((call, Some(answer)));
                true
            }
            Some((call, Some(answer))) => {
                machine.carried_on(&mut self.sessions);
                let entries = match call {
                    Call::Append(_) => machine.agent.appended(Ok(())),
                    Call::Look { .. } => machine.agent.looked(&answer, answer.len() >= 34),
                };
                machine.journal.extend(entries);
                true
            }
        }
    }

    /// So many steps of the machines of `world`, whose turn it is decided by dice.
    pub fn steps(&mut self, world: &str, count: u64, dice: &mut Dice) {
        let team: Vec<usize> = (0..self.machines.len()).filter(|&at| self.machines[at].world == world).collect();
        for _ in 0..count {
            self.step(team[dice.roll(team.len() as u64) as usize], false, dice);
        }
    }

    /// Until everybody has stopped.
    pub fn finish(&mut self, dice: &mut Dice) {
        while (0..self.machines.len()).filter(|&at| self.step(at, false, dice)).count() > 0 {}
    }

    /// A copy of the machine at `at` as it is now, on `branch`.
    pub fn copy(&mut self, at: usize, world: &str, branch: BranchId) {
        let from = &self.machines[at];
        let (id, tag) = (format!("{}-{world}", from.id), 0xc000 + self.machines.len() as u64);
        let copy = Machine { id, parent: Some(from.id.clone()), world: world.into(), branch, carried: Some(tag), ..from.clone() };
        // An answer that the volume had given and the memory had not heard is lost: it asks again.
        let copy = Machine { call: copy.call.clone().map(|(call, _)| (call, None)), ..copy };
        self.machines.push(copy);
    }

    /// The team is held at one version and captured one after the other, each reading on for a
    /// while before its turn; then started `starts` times. Gives the version.
    pub fn fleet(&mut self, starts: u32, dice: &mut Dice) -> Seq {
        self.captured(starts, true, dice)
    }

    /// As [`Run::fleet`], and if the team is not `held` it works on between the captures, while
    /// the copies are put on a branch cut as the first was made.
    pub fn captured(&mut self, starts: u32, held: bool, dice: &mut Dice) -> Seq {
        let cut = self.store.tip(MAIN).unwrap();
        let worlds: Vec<BranchId> = (0..starts).map(|n| self.store.branch(MAIN, cut, &Universe { token: TOKEN, n }.key()).unwrap()).collect();
        for at in 0..usize::from(PLAN.team) {
            match held {
                true => while dice.roll(8) > 0 && self.step(at, true, dice) {},
                false => self.steps("first", if at == 0 { 0 } else { 60 }, dice),
            }
            for (n, &branch) in worlds.iter().enumerate() {
                self.copy(at, &format!("world{n}"), branch);
                let machine = &self.machines[self.machines.len() - 1];
                let mark =
                    Mark { universe: Universe { token: TOKEN, n: n as u32 }, parent: machine.parent.clone().unwrap(), machine: machine.id.clone() };
                self.store.branch(MAIN, 0, &mark.key()).unwrap();
            }
        }
        cut
    }

    /// The team is captured one after the other with no hold, and goes on meanwhile: each copy
    /// has a branch of its own, cut where the volume was at its capture.
    pub fn one_by_one(&mut self, dice: &mut Dice) {
        for at in 0..usize::from(PLAN.team) {
            let cut = self.store.tip(MAIN).unwrap();
            let id = format!("{}-apart", self.machines[at].id);
            let branch = self.store.branch(MAIN, cut, &id).unwrap();
            self.copy(at, "apart", branch);
            self.steps("first", 60, dice);
        }
    }

    pub fn members(&self) -> Vec<Member> {
        let member = |machine: &Machine| Member {
            id: machine.id.clone(),
            parent: machine.parent.clone(),
            world: machine.world.clone(),
            agent: machine.me,
            dir: "team".into(),
            journal: Some(machine.journal.iter().map(Entry::text).collect()),
        };
        self.machines.iter().map(member).collect()
    }

    pub fn report(&self) -> Report {
        check(&self.store, &self.members())
    }

    /// Does `op` on `branch`, which no agent asked for.
    pub fn plant(&mut self, branch: BranchId, op: Op) {
        self.sessions += 1;
        let id = OpId { session: self.sessions, counter: 1 };
        self.store.commit(Request { branch, id, time_ns: 0, op }).unwrap();
    }

    /// The machine with this id.
    pub fn of(&mut self, id: &str) -> &mut Machine {
        self.machines.iter_mut().find(|machine| machine.id == id).expect("there is such a machine")
    }
}

pub fn faults(report: &Report) -> Vec<&'static str> {
    report.faults.keys().copied().collect()
}

/// A team that was copied twice at one cut while it worked, and all three then finished.
pub fn good(seed: u64) -> Run {
    let mut dice = Dice::new(seed);
    let mut run = Run::new();
    run.steps("first", 300 + seed % 500, &mut dice);
    run.fleet(2, &mut dice);
    run.finish(&mut dice);
    run
}
