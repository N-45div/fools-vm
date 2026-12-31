//! Every kind of fault the handoff check tells, planted by itself in a run that is sound but for
//! it: in a journal, in the manifest, in the volume's log, in what an agent is answered, or in
//! when it is captured. The check must tell it, and tell nothing that does not follow from it.

mod team;

use fools_host::handoffs::{check, members, Member, Report};
use fools_proto::handoff::{outbox, Entry, Line, Plan, Task, LINE};
use fools_store::{MemStore, Op, OpId, OpResult, Request, Store, Version, ROOT_INO};
use team::{faults, good, Dice, Machine, Run, MAIN, PLAN};

const NOTHING: [&str; 0] = [];

/// What is planted, and how: in the text of a journal, `None` being no journal, or in a run.
type InText = (&'static str, fn(&str) -> Option<String>);
type InRun = (&'static str, fn(&mut Run));

/// A team that was copied twice at one cut, with tasks on their way: nothing is wrong with it.
fn sound() -> Run {
    let run = good(7);
    assert_eq!(faults(&run.report()), NOTHING);
    run
}

/// Where the memory found that it was carried on.
fn again(machine: &Machine) -> usize {
    machine.journal.iter().position(|entry| matches!(entry, Entry::Again { .. })).expect("it is a copy")
}

/// The number of the last entry that `is` one.
fn last(machine: &Machine, is: fn(&Entry) -> bool) -> usize {
    machine.journal.iter().rposition(is).expect("there is one")
}

fn is_took(entry: &Entry) -> bool {
    matches!(entry, Entry::Took { .. })
}

fn is_append(entry: &Entry) -> bool {
    matches!(entry, Entry::Gave { .. } | Entry::Did { .. })
}

fn tells(report: &Report, words: &str) -> bool {
    report.told.iter().any(|told| told.contains(words))
}

// ---- journals ----

#[test]
fn a_journal_that_is_not_there_or_does_not_read_is_found() {
    let run = sound();
    let edits: [InText; 11] = [
        ("none", |_| None),
        ("empty", |_| Some(String::new())),
        ("no beginning", |text| Some(text.split_once('\n')?.1.into())),
        ("no end", |text| Some(text.trim_end().rsplit_once('\n')?.0.into())),
        ("two beginnings", |text| Some(format!("{}\n{text}", text.split_once('\n')?.0))),
        ("something after the end, and an end again", |text| Some(format!("{text}{}\n", text.lines().last()?))),
        ("no entry", |text| Some(text.replacen('\n', &format!("\n{}\n", "é".repeat(100)), 1))),
        ("another agent's", |text| Some(text.replacen(" 1 3 60 7\n", " 2 3 60 7\n", 1))),
        ("a plan that no line has room for", |text| Some(text.replacen(" 1 3 60 7\n", " 1 3 60 7000\n", 1))),
        ("carried on twice", |text| {
            let line = text.lines().find(|line| line.starts_with("again"))?;
            Some(text.replacen(line, &format!("{line}\n{line}"), 1))
        }),
        ("the reading of two outboxes for a team of three", |text| {
            let line = text.lines().find(|line| line.starts_with("again"))?;
            Some(text.replacen(line, line.rsplit_once(',')?.0, 1))
        }),
    ];
    for (what, edit) in edits {
        let mut members = run.members();
        let member = members.iter_mut().find(|member| member.id == "mch_1-world0").unwrap();
        let before = member.journal.clone().unwrap();
        member.journal = edit(&before);
        assert_ne!(member.journal.as_ref(), Some(&before), "{what}: nothing was edited");
        let report = check(&run.store, &members);
        // Of the machine; and its team is no whole team without it.
        assert_eq!((faults(&report), report.faults["journal"]), (vec!["journal"], 2), "{what}: {:?}", report.told);
        // That it differs from its parent's and its teammates' would be told of such a plan too.
        assert!(what != "a plan that no line has room for" || tells(&report, "hops: 7000 }, and the machine has agent 1"), "{:?}", report.told);
    }
}

#[test]
fn bytes_that_are_no_text_and_a_manifest_that_does_not_read_are_told() {
    let run = sound();
    let dir = std::env::temp_dir().join(format!("fools-handoffs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut manifest = String::new();
    for member in run.members() {
        let mut journal = member.journal.unwrap().into_bytes();
        if member.id == "mch_2" {
            journal[0] = 0xff;
        }
        std::fs::write(dir.join(format!("{}.journal", member.id)), journal).unwrap();
        manifest += &format!("{} {} {} {} {}\n", member.id, member.parent.as_deref().unwrap_or("-"), member.world, member.agent, member.dir);
    }
    std::fs::write(dir.join("manifest"), &manifest).unwrap();
    let read = members(&dir).unwrap();
    assert_eq!(read.len(), 9);
    let expected: Vec<Member> = run.members().into_iter().filter(|member| member.id != "mch_2").collect();
    assert_eq!(read.iter().filter(|member| member.id != "mch_2").cloned().collect::<Vec<_>>(), expected);
    let report = check(&run.store, &read);
    // Its own, its team's, and of its two copies: they begin as nothing that reads.
    assert_eq!((faults(&report), report.faults["journal"]), (vec!["journal"], 4), "{:?}", report.told);

    std::fs::write(dir.join("manifest"), format!("{manifest}mch_9 - first\n")).unwrap();
    assert!(members(&dir).unwrap_err().to_string().contains("mch_9 - first"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_copy_that_does_not_begin_as_its_parent_is_found() {
    let mut run = sound();
    let copy = run.of("mch_1-world0");
    let at = copy.journal.windows(2).position(|two| two.iter().all(is_append)).unwrap();
    assert!(at + 1 < again(copy));
    copy.journal.swap(at, at + 1);
    assert_eq!(faults(&run.report()), ["journal", "order"]);
}

#[test]
fn a_machine_that_is_told_twice_or_was_created_and_carried_on_is_found() {
    let run = sound();
    let mut members = run.members();
    members.push(members[0].clone());
    let report = check(&run.store, &members);
    assert!(tells(&report, "it is in the manifest twice"), "{:?}", report.told);

    let mut members = run.members();
    members[3].parent = None;
    let report = check(&run.store, &members);
    assert!(tells(&report, "it was created, and its memory was carried on"), "{:?}", report.told);

    let mut members = run.members();
    members.remove(4);
    let report = check(&run.store, &members);
    assert_eq!(faults(&report), ["journal"]);
    assert!(tells(&report, "it is no whole team: it has the agents [2, 3]"), "{:?}", report.told);
}

#[test]
fn a_team_of_another_size_in_the_same_directory_is_held_to_its_own_plan() {
    let run = sound();
    let mut members = run.members();
    for (me, tag) in [(1, 0xe1), (2, 0xe2)] {
        let entries = [Entry::Begin { tag, me, plan: Plan { team: 2, ..PLAN } }, Entry::End { done: 60, hands: 0 }];
        members.push(Member {
            id: format!("mch_other_{me}"),
            parent: None,
            world: "other".into(),
            agent: me,
            dir: "team".into(),
            journal: Some(entries.iter().map(Entry::text).collect()),
        });
    }
    let report = check(&run.store, &members);
    // The lines are of the first team, and neither of these two wrote one.
    assert!(report.faults.contains_key("unheard"), "{:?}", report.told);
    assert!(report.told.iter().all(|told| told.contains("other")), "{:?}", report.told);
    assert_eq!((report.worlds[0].once, report.worlds[1].once, report.worlds[2].once), (60, 60, 60));
}

#[test]
fn two_machines_that_drew_one_tag_are_found() {
    let mut dice = Dice::new(7);
    let mut run = Run::new();
    run.steps("first", 307, &mut dice);
    run.fleet(2, &mut dice);
    run.of("mch_1-world1").carried = run.of("mch_1-world0").carried;
    run.finish(&mut dice);
    assert_eq!(faults(&run.report()), ["tag"]);
}

// ---- what a memory had ----

#[test]
fn a_memory_that_lacks_a_task_or_has_one_too_many_as_it_is_carried_on_is_found() {
    let mut run = sound();
    let copy = run.of("mch_1-world0");
    let at = again(copy);
    let Entry::Again { hands, .. } = &mut copy.journal[at] else { unreachable!() };
    let task = hands.pop().expect("it had tasks");
    let report = run.report();
    assert_eq!(faults(&report), ["cut-lost", "memory"], "{:?}", report.told);
    assert_eq!(report.worlds[1].cut.unwrap().lost, 1);

    // The task it had, in a teammate's memory too.
    let mut run = sound();
    let copy = run.of("mch_2-world0");
    let at = again(copy);
    let Entry::Again { hands, .. } = &mut copy.journal[at] else { unreachable!() };
    hands.push(task);
    let report = run.report();
    assert_eq!(faults(&report), ["cut-twice", "memory"], "{:?}", report.told);
    assert_eq!(report.worlds[1].cut.unwrap().twice, 1);
}

#[test]
fn a_memory_that_was_in_another_append_than_it_is_answered_for_is_found() {
    let mut found = 0;
    for seed in 0..40 {
        let mut run = good(seed);
        for at in 3..run.machines.len() {
            let copy = &mut run.machines[at];
            let place = again(copy);
            let Entry::Again { call: Some(line), .. } = &mut copy.journal[place] else { continue };
            line.hop += 1;
            found += 1;
            let report = run.report();
            assert!(tells(&report, "and was then answered for"), "seed {seed}: {:?}", report.told);
            break;
        }
    }
    assert!(found > 20, "{found} runs had a copy that was in an append");
}

#[test]
fn a_task_it_hands_on_and_never_had_is_found() {
    let mut run = sound();
    let first = run.of("mch_1");
    let at = last(first, is_took);
    first.journal.remove(at);
    let report = run.report();
    assert_eq!(faults(&report), ["memory", "untaken"], "{:?}", report.told);
}

#[test]
fn an_end_with_tasks_in_hand_or_more_done_than_there_are_is_found() {
    for end in [Entry::End { done: 60, hands: 1 }, Entry::End { done: 61, hands: 0 }] {
        let mut run = sound();
        *run.of("mch_1").journal.last_mut().unwrap() = end;
        assert_eq!(faults(&run.report()), ["memory"]);
    }
}

#[test]
fn a_task_it_took_that_is_not_the_next_one_for_it_is_found() {
    let mut run = sound();
    let first = run.of("mch_1");
    let at = last(first, is_took);
    let Entry::Took { task, .. } = &mut first.journal[at] else { unreachable!() };
    task.number = task.number % PLAN.tasks + 1;
    let report = run.report();
    // It hands on what it was handed, and by its journal it never had that.
    assert_eq!(faults(&report), ["memory", "took"], "{:?}", report.told);

    let mut run = sound();
    let first = run.of("mch_1");
    let Entry::Took { from, .. } = &mut first.journal[at] else { unreachable!() };
    *from = 9;
    let report = run.report();
    assert_eq!(faults(&report), ["took", "untaken"], "{:?}", report.told);

    // From itself: then it has a task that no line gave it, and the end agrees.
    let mut run = sound();
    let first = run.of("mch_1");
    let Some(Entry::End { done, hands: 0 }) = first.journal.pop() else { panic!("it ended with tasks") };
    first.journal.extend([Entry::Took { task: Task { number: 1, hop: 0 }, from: 1 }, Entry::End { done, hands: 1 }]);
    let report = run.report();
    assert_eq!(faults(&report), ["took"], "{:?}", report.told);
}

// ---- how far a memory had read ----

#[test]
fn a_memory_that_had_read_past_its_cut_is_found() {
    let mut found = 0;
    for seed in 0..60 {
        let mut run = good(seed);
        if !run.report().sound() {
            continue;
        }
        // A copy that had read all of an outbox up to the cut, and the next line is not for it.
        let worlds = run.report().worlds;
        for at in 3..run.machines.len() {
            let copy = &mut run.machines[at];
            let world = worlds.iter().find(|world| world.name == copy.world).unwrap();
            let (me, cut, place) = (copy.me, world.branches[0].1.unwrap(), again(copy));
            let Entry::Again { read, .. } = &mut copy.journal[place] else { unreachable!() };
            for from in (1..=PLAN.team).filter(|&from| from != me) {
                let lines: Vec<_> = world.lines.iter().filter(|(_, line)| line.from == from).collect();
                let known = lines.iter().filter(|(seq, _)| *seq <= cut).count();
                if read[usize::from(from) - 1] == known as u64 && lines.get(known).is_some_and(|(_, line)| line.to != me) {
                    read[usize::from(from) - 1] += 1;
                    found += 1;
                    let report = run.report();
                    assert_eq!((faults(&report), report.faults["ahead"]), (vec!["ahead"], 1), "seed {seed}: {:?}", report.told);
                    break;
                }
            }
            if found > 0 {
                return;
            }
        }
    }
    panic!("no run had a copy that had read all of an outbox");
}

#[test]
fn a_memory_that_had_read_a_task_and_does_not_have_it_is_found() {
    let mut run = sound();
    let copy = run.of("mch_1-world0");
    let place = again(copy);
    let took = copy.journal[..place].iter().find_map(|entry| match entry {
        Entry::Took { from, .. } => Some(*from),
        _ => None,
    });
    let Entry::Again { read, .. } = &mut copy.journal[place] else { unreachable!() };
    read[usize::from(took.expect("it took a task")) - 1] = 0;
    let report = run.report();
    assert_eq!(faults(&report), ["took"], "{:?}", report.told);
}

#[test]
fn an_append_that_returned_before_the_copy_and_is_above_its_cut_is_found() {
    for seed in 0..60 {
        let mut run = good(seed);
        let copy = run.of("mch_1-world0");
        let place = again(copy);
        // One that was in no call, and appended first thing: as if it had been copied after that.
        let (Entry::Again { call: None, .. }, Entry::Gave { task, .. }) = (&copy.journal[place], copy.journal[place + 1].clone()) else { continue };
        let Entry::Again { hands, .. } = &mut copy.journal[place] else { unreachable!() };
        hands.retain(|other| other.number != task.number);
        copy.journal.swap(place, place + 1);
        let report = run.report();
        assert!(tells(&report, "had returned, which is at version"), "seed {seed}: {:?}", report.told);
        // And so the task was in no place as the team was copied.
        assert!(report.faults.contains_key("cut-lost"), "seed {seed}: {:?}", report.told);
        return;
    }
    panic!("no copy appended first thing");
}

#[test]
fn a_team_that_works_on_between_its_captures_is_found_each_time() {
    let (mut lost, mut twice) = (0, 0);
    for seed in 0..100 {
        let mut dice = Dice::new(seed);
        let mut run = Run::new();
        run.steps("first", 200 + seed, &mut dice);
        // The copies share one branch, as with a hold: only their memories are of three moments.
        run.captured(1, false, &mut dice);
        run.finish(&mut dice);
        let report = run.report();
        assert!(report.faults.contains_key("ahead"), "seed {seed}: {:?}", report.told);
        let cut = report.worlds[1].cut.expect("it was copied");
        assert!(cut.lost + cut.twice > 0, "seed {seed}: {cut:?}");
        lost += u32::from(cut.lost > 0);
        twice += u32::from(cut.twice > 0);
        // What it does to the team it was copied from: nothing.
        assert_eq!((report.worlds[0].once, report.worlds[0].lost, report.worlds[0].twice), (60, 0, 0), "seed {seed}");
    }
    assert!(lost > 50 && twice > 50, "{lost} runs lost a task at the cut, {twice} had one twice");
}

// ---- what was not answered well ----

#[test]
fn an_error_or_an_agent_that_gave_up_is_no_pass() {
    let task = Task { number: 1, hop: 1 };
    for entry in [Entry::Failed { task, errno: 5 }, Entry::Missed { from: 2, errno: 5 }] {
        let mut run = sound();
        let first = run.of("mch_1");
        first.journal.insert(first.journal.len() - 1, entry);
        assert_eq!(faults(&run.report()), ["failed"]);
    }
    let mut run = sound();
    *run.of("mch_1").journal.last_mut().unwrap() = Entry::End { done: 59, hands: 0 };
    assert_eq!(faults(&run.report()), ["gave-up"]);
}

#[test]
fn a_task_whose_last_line_was_answered_and_is_not_there_is_lost() {
    let mut dice = Dice::new(7);
    let mut run = Run::new();
    // A task that is handed on as often as any is done after the cut.
    let late = (1..=PLAN.tasks).max_by_key(|&task| PLAN.handed(task)).unwrap();
    run.swallowed = Some(("world0", late));
    run.steps("first", 307, &mut dice);
    run.fleet(2, &mut dice);
    run.finish(&mut dice);
    let report = run.report();
    // Its agent knew more done than the log has, and the others waited for it in vain.
    assert_eq!(faults(&report), ["gave-up", "gone", "lost", "memory"], "{:?}", report.told);
    assert_eq!((report.worlds[1].once, report.worlds[1].lost), (59, 1));
    assert_eq!((report.worlds[2].once, report.worlds[2].lost), (60, 0));
}

// ---- the log ----

/// The last line in the first team's outboxes that says a task is done.
fn last_done(run: &Run) -> Line {
    run.report().worlds[0].lines.iter().rev().find(|(_, line)| line.is_done()).unwrap().1
}

fn append(run: &mut Run, agent: u8, data: Vec<u8>) {
    let ino = run.outboxes[usize::from(agent) - 1];
    let offset = run.store.getattr(Version { branch: MAIN, seq: run.store.tip(MAIN).unwrap() }, ino).unwrap().size;
    run.plant(MAIN, Op::Write { ino, offset, data: data.into() });
}

#[test]
fn a_task_that_is_done_again_is_found() {
    let mut run = sound();
    let line = last_done(&run);
    append(&mut run, line.from, line.bytes().into());
    let report = run.report();
    assert_eq!(faults(&report), ["chain", "twice", "unheard"], "{:?}", report.told);
    assert_eq!((report.worlds[0].once, report.worlds[0].twice), (59, 1));
}

#[test]
fn a_line_of_a_task_that_is_none_is_found() {
    let mut run = sound();
    append(&mut run, 1, Line { task: PLAN.tasks + 1, hop: 1, from: 1, to: 0, tag: 1 }.bytes().into());
    let report = run.report();
    assert_eq!(faults(&report), ["chain", "unheard"], "{:?}", report.told);
}

#[test]
fn a_task_that_is_done_before_it_was_handed_on_as_often_as_it_must_is_found() {
    // By hand: agent 1 does the only task at once, and tells no lie about it.
    let plan = Plan { team: 2, tasks: 1, hops: 3 };
    let task = Task { number: 1, hop: 0 };
    let mut store = MemStore::new();
    let mut counter = 0;
    let mut commit = |op: Op| {
        counter += 1;
        store.commit(Request { branch: MAIN, id: OpId { session: 1, counter }, time_ns: 0, op }).unwrap().result
    };
    let OpResult::Created(home) = commit(Op::Mkdir { parent: ROOT_INO, name: "team".into(), mode: 0o755 }) else { panic!() };
    commit(Op::Create { parent: home, name: outbox(2).into(), mode: 0o644 });
    let OpResult::Created(ino) = commit(Op::Create { parent: home, name: outbox(1).into(), mode: 0o644 }) else { panic!() };
    let line = Line { task: 1, hop: 0, from: 1, to: 0, tag: 1 };
    commit(Op::Write { ino, offset: 0, data: line.bytes().to_vec().into() });
    let member = |me: u8, entries: Vec<Entry>| Member {
        id: format!("mch_{me}"),
        parent: None,
        world: "first".into(),
        agent: me,
        dir: "team".into(),
        journal: Some(entries.iter().map(Entry::text).collect()),
    };
    let end = Entry::End { done: 1, hands: 0 };
    let members = [
        member(1, vec![Entry::Begin { tag: 1, me: 1, plan }, Entry::Did { task }, end.clone()]),
        member(2, vec![Entry::Begin { tag: 2, me: 2, plan }, end]),
    ];
    let report = check(&store, &members);
    // No team was copied, and agent 2 had nothing to do.
    assert_eq!(faults(&report), ["chain", "nothing-tested"], "{:?}", report.told);
}

#[test]
fn anything_but_the_append_of_one_whole_line_is_found() {
    let edits: [InRun; 5] = [
        ("half a line", |run| append(run, 1, vec![b'0'; LINE / 2])),
        ("a line of agent 2 in the outbox of agent 1", |run| {
            let line = Line { from: 2, ..last_done(run) };
            append(run, 1, line.bytes().into());
        }),
        ("its first line written again where it is", |run| {
            let ino = run.outboxes[0];
            let line = run.report().worlds[0].lines.iter().find(|(_, line)| line.from == 1).unwrap().1;
            run.plant(MAIN, Op::Write { ino, offset: 0, data: line.bytes().to_vec().into() });
        }),
        ("cut to the length it has", |run| {
            let ino = run.outboxes[0];
            let size = run.store.getattr(Version { branch: MAIN, seq: run.store.tip(MAIN).unwrap() }, ino).unwrap().size;
            run.plant(MAIN, Op::Truncate { ino, size });
        }),
        ("renamed, and named back", |run| {
            let at = Version { branch: MAIN, seq: run.store.tip(MAIN).unwrap() };
            let home = run.store.lookup(at, ROOT_INO, b"team").unwrap().ino;
            run.plant(MAIN, Op::Rename { parent: home, name: outbox(1).into(), new_parent: home, new_name: "aside".into() });
            run.plant(MAIN, Op::Rename { parent: home, name: "aside".into(), new_parent: home, new_name: outbox(1).into() });
        }),
    ];
    for (what, edit) in edits {
        let mut run = sound();
        edit(&mut run);
        let report = run.report();
        assert_eq!(faults(&report), ["record"], "{what}: {:?}", report.told);
    }
}

#[test]
fn lines_in_another_order_than_an_agent_was_told_are_found() {
    let mut run = sound();
    let first = run.of("mch_1");
    let at = first.journal.windows(2).rposition(|two| two.iter().all(is_append)).unwrap();
    first.journal.swap(at, at + 1);
    let report = run.report();
    assert_eq!(faults(&report), ["order"], "{:?}", report.told);
}

// ---- where the copies are ----

#[test]
fn a_copy_with_no_branch_or_in_another_world_is_found() {
    let run = sound();
    let mut members = run.members();
    members[3].id = "mch_other".into();
    let report = check(&run.store, &members);
    assert!(report.faults.contains_key("no-branch"), "{:?}", report.told);
    assert!(tells(&report, "where its tasks were then cannot be told"), "{:?}", report.told);

    // Agent 1 of each world said to be of the other.
    let mut members = run.members();
    (members[3].world, members[4].world) = (members[4].world.clone(), members[3].world.clone());
    let report = check(&run.store, &members);
    assert!(report.faults.contains_key("placement"), "{:?}", report.told);
}

// ---- runs that show nothing ----

#[test]
fn a_run_that_shows_nothing_is_no_pass() {
    // Nobody was copied.
    let mut dice = Dice::new(7);
    let mut run = Run::new();
    run.finish(&mut dice);
    let report = run.report();
    assert_eq!(faults(&report), ["nothing-tested"]);
    assert_eq!(report.told, ["the run nothing-tested: no team was copied"]);

    // A team was copied once all was done.
    run.fleet(1, &mut dice);
    run.finish(&mut dice);
    let report = run.report();
    assert!(tells(&report, "no task was on the volume or in a call"), "{:?}", report.told);
    assert!(tells(&report, "it appended nothing of its own"), "{:?}", report.told);

    // A copy that never found that it is one.
    let mut dice = Dice::new(7);
    let mut run = Run::new();
    run.steps("first", 307, &mut dice);
    run.fleet(1, &mut dice);
    run.of("mch_1-world0").carried = None;
    run.finish(&mut dice);
    let report = run.report();
    assert!(tells(&report, "never found that its memory was carried on"), "{:?}", report.told);
}
