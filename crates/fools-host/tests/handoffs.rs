//! The handoff check (`fools_host::handoffs`) held to teams that are run in one process: see
//! `team/mod.rs` for how. A team that is copied at one cut must be found sound each time, wherever
//! the cut falls, and one whose agents are copied one after the other must be found to have lost
//! tasks and to have some twice. The faults it must find one by one are in `handoffs_planted.rs`.

mod team;

use std::collections::BTreeMap;
use team::{faults, good, Dice, Run};

#[test]
fn a_team_copied_at_one_cut_keeps_every_task_once_wherever_the_cut_falls() {
    let (mut volume, mut call, mut parted) = (0, 0, 0);
    for seed in 0..300 {
        let report = good(seed).report();
        assert_eq!(report.worlds.len(), 3);
        // A cut so late that no task was on its way is no test of the law, and is told as that alone.
        let moving = report.worlds[1..].iter().filter_map(|world| world.cut).any(|cut| cut.volume + cut.call > 0);
        let expected = if moving { vec![] } else { vec!["nothing-tested"] };
        assert_eq!(faults(&report), expected, "seed {seed}: {:#?}", report.told);
        for world in &report.worlds {
            assert_eq!((world.once, world.lost, world.twice), (60, 0, 0), "seed {seed}");
        }
        assert_eq!(report.worlds[0].cut, None);
        for world in &report.worlds[1..] {
            let cut = world.cut.expect("it was copied");
            assert_eq!(cut.done + cut.memory + cut.volume + cut.call, 60, "seed {seed}: {cut:?}");
            volume += cut.volume;
            call += cut.call;
        }
        // The worlds have one beginning, and need not go on alike.
        parted += u32::from(report.worlds[1].lines != report.worlds[2].lines);
    }
    assert!(volume > 300 && call > 300, "the dice hit no cut with tasks on their way: {volume} on the volume, {call} in calls");
    assert!(parted > 250, "the two worlds of a cut went on alike: {parted} parted");
}

#[test]
fn a_team_copied_one_by_one_loses_tasks_and_has_some_twice() {
    let mut classes: BTreeMap<&str, u32> = BTreeMap::new();
    for seed in 0..100 {
        let mut dice = Dice::new(seed);
        let mut run = Run::new();
        run.steps("first", 300 + seed, &mut dice);
        run.one_by_one(&mut dice);
        run.finish(&mut dice);
        let report = run.report();
        for class in faults(&report) {
            *classes.entry(class).or_default() += 1;
        }
        let [first, apart] = &report.worlds[..] else { panic!("{:?}", report.worlds) };
        assert_eq!((first.once, first.lost, first.twice), (60, 0, 0), "seed {seed}: the machines they were copied from are as they should be");
        assert!(apart.lost > 0, "seed {seed}: {:?}", report.told);
    }
    // Each time the copies are apart, and a task is with two of them or with none.
    assert_eq!(classes.get("placement"), Some(&100), "{classes:?}");
    assert_eq!(classes.get("lost"), Some(&100), "{classes:?}");
    assert!(classes["cut-twice"] > 60 && classes["cut-lost"] > 60, "{classes:?}");
    // And nothing is found that did not happen: each copy by itself is right.
    for class in ["memory", "ahead", "unheard", "gone", "order", "took", "record", "failed", "tag", "journal", "nothing-tested"] {
        assert_eq!(classes.get(class), None, "{classes:?}");
    }
}
