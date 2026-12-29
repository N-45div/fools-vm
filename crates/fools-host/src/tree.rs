//! `fools-host tree LOG`: the branches of a volume as the tree they are, with
//! each fork under the branch it was cut from, where it was cut, and for a
//! fleet's universe which copies are in it. From the list of branches alone: it
//! reads no record, so it is quick on a long log. For a copy of a log, as the
//! recount is: one that is being served is locked.
//!
//! Also what the recount holds the list of branches to, for fleets: see [`faults`].

use crate::fleet::{Member, Universe, FLEET, MEMBER};
use crate::volume::{named, NAMED};
use fools_store::{BranchId, BranchInfo, Error, LogStore, Store, Version};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

/// What a branch is, by its key.
enum Kind {
    Main,
    /// Holds the volume's name.
    Name,
    /// A fork's own branch, with the machine's id.
    Fork(String),
    Universe(Universe),
    Mark(Member),
    /// A key that begins like a universe's or a mark's and is neither.
    Unknown(String),
}

fn kind(info: &BranchInfo) -> Kind {
    let Some(key) = info.key.as_deref() else { return Kind::Main };
    if key.starts_with(NAMED) {
        Kind::Name
    } else if let Some(universe) = Universe::of(key) {
        Kind::Universe(universe)
    } else if let Some(member) = Member::of(key) {
        Kind::Mark(member)
    } else if key.starts_with(FLEET) || key.starts_with(MEMBER) {
        Kind::Unknown(key.into())
    } else {
        Kind::Fork(key.into())
    }
}

/// What is wrong with the list of branches as a record of fleets, each fault with the branch
/// it is told of. The recount adds these to its own. A log the service wrote has none:
///
/// * a key that begins with `fleet:` or `member:` is a universe's or a mark's, wholly;
/// * a mark is an empty branch cut from the branch that holds the volume's name, at its
///   beginning: nothing is ever read through it;
/// * the universe a mark names is there;
/// * a universe has one copy of a machine's memory at most;
/// * a machine is in one place: it has one mark, or a branch of its own, and not both.
pub fn faults(branches: &[BranchInfo]) -> Vec<(BranchId, String)> {
    let mut faults = Vec::new();
    let name = branches.iter().find(|info| named(info.key.as_deref()).is_some()).map(|info| info.id);
    let universes: HashSet<Universe> = branches.iter().filter_map(|info| Universe::of(info.key.as_deref()?)).collect();
    let own = branches.iter().filter(|info| matches!(kind(info), Kind::Fork(_)));
    let forks: HashMap<&str, BranchId> = own.map(|info| (info.key.as_deref().unwrap_or_default(), info.id)).collect();
    let (mut copies, mut machines): (HashMap<(Universe, String), BranchId>, HashMap<String, BranchId>) = Default::default();
    for info in branches {
        match kind(info) {
            Kind::Unknown(key) => faults.push((info.id, format!("its key {key:?} names no universe and no member"))),
            Kind::Mark(Member { universe, parent, machine }) => {
                if name.is_none() || info.parent != name.map(|branch| Version { branch, seq: 0 }) || info.tip != 0 {
                    let fault = "it marks a member, and is not an empty branch cut from the one that holds the volume's name at its beginning";
                    faults.push((info.id, fault.into()));
                }
                if !universes.contains(&universe) {
                    faults.push((info.id, format!("it marks a member of {}, and there is no such universe", universe.key())));
                }
                if let Some(first) = copies.insert((universe, parent.clone()), info.id) {
                    faults.push((
                        info.id,
                        format!("{} has a copy of machine {parent} already, by the mark that is branch {}", universe.key(), first.0),
                    ));
                }
                if let Some(first) = machines.insert(machine.clone(), info.id) {
                    faults.push((info.id, format!("machine {machine} is a member already, by the mark that is branch {}", first.0)));
                }
                if let Some(own) = forks.get(machine.as_str()) {
                    faults.push((info.id, format!("machine {machine} is a member, and has branch {} of its own as well", own.0)));
                }
            }
            _ => {}
        }
    }
    faults
}

/// The tree, a line for each branch that has a history and one for each member under its universe.
pub fn render(branches: &[BranchInfo]) -> Vec<String> {
    let mut children: BTreeMap<BranchId, Vec<&BranchInfo>> = BTreeMap::new();
    let mut members: HashMap<Universe, Vec<Member>> = HashMap::new();
    let (mut lines, mut roots) = (Vec::new(), Vec::new());
    for info in branches {
        match (kind(info), info.parent) {
            (Kind::Name, _) => lines.push(format!("volume {:032x}", named(info.key.as_deref()).unwrap_or_default())),
            (Kind::Mark(member), _) => members.entry(member.universe).or_default().push(member),
            (_, Some(from)) if from.branch < info.id => children.entry(from.branch).or_default().push(info),
            _ => roots.push(info),
        }
    }
    for of in children.values_mut() {
        of.sort_by_key(|info| (info.parent.map_or(0, |from| from.seq), info.id));
    }
    for root in roots {
        branch(root, "", "", &children, &members, &mut lines);
    }
    lines
}

/// The line of `info` after `lead`, and under it, after `under`, its members and the branches cut from it.
fn branch(
    info: &BranchInfo,
    lead: &str,
    under: &str,
    children: &BTreeMap<BranchId, Vec<&BranchInfo>>,
    members: &HashMap<Universe, Vec<Member>>,
    lines: &mut Vec<String>,
) {
    let cut = info.parent.map_or(0, |from| from.seq);
    let own = format!("tip {}, {} of its own", info.tip, info.tip.saturating_sub(cut));
    let what = match kind(info) {
        Kind::Main => "main".into(),
        Kind::Fork(machine) => format!("fork {machine}, cut at {cut}"),
        Kind::Universe(universe) => format!("fleet {:08x} start {}, cut at {cut}", universe.token as u32, universe.n),
        Kind::Unknown(key) => format!("{key:?}, cut at {cut}"),
        Kind::Name | Kind::Mark(_) => String::new(),
    };
    lines.push(format!("{lead}branch {} {what}: {own}", info.id.0));
    let none = Vec::new();
    let below = children.get(&info.id).unwrap_or(&none);
    let mut copies: Vec<&Member> = match kind(info) {
        Kind::Universe(universe) => members.get(&universe).map_or_else(Vec::new, |of| of.iter().collect()),
        _ => Vec::new(),
    };
    copies.sort_by(|one, other| (&one.parent, &one.machine).cmp(&(&other.parent, &other.machine)));
    let last = copies.len() + below.len();
    let fork = |nth: usize| if nth + 1 == last { ("└─ ", "   ") } else { ("├─ ", "│  ") };
    for (nth, Member { parent, machine, .. }) in copies.iter().enumerate() {
        lines.push(format!("{under}{}member {machine}, a copy of {parent}", fork(nth).0));
    }
    for (nth, child) in below.iter().enumerate() {
        let (lead, more) = fork(copies.len() + nth);
        branch(child, &format!("{under}{lead}"), &format!("{under}{more}"), children, members, lines);
    }
}

/// `fools-host tree LOG`: prints the tree of the log at `path`.
pub fn run(path: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(path.is_file(), "there is no log at {}", path.display());
    let store = match LogStore::open(path) {
        Err(Error::Locked) => anyhow::bail!("{} is being served: show a copy of it", path.display()),
        opened => opened.map_err(|error| anyhow::anyhow!("cannot open {}: {error}", path.display()))?,
    };
    let branches = store.branches();
    for line in render(&branches) {
        println!("{line}");
    }
    for (branch, fault) in faults(&branches) {
        println!("FAULT branch {}: {fault}", branch.0);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: u64, parent: Option<(u64, u64)>, key: Option<&str>, tip: u64) -> BranchInfo {
        BranchInfo { id: BranchId(id), parent: parent.map(|(branch, seq)| Version { branch: BranchId(branch), seq }), key: key.map(Into::into), tip }
    }

    const TOKEN: &str = "000000000000000000000000deadbeef";

    /// A volume with a fork, a fleet of two started twice, and a fork of a member.
    fn volume() -> Vec<BranchInfo> {
        let fleet = |n: u32| format!("fleet:{TOKEN}:{n}");
        let mark = |n: u32, parent: &str, machine: &str| format!("member:{TOKEN}:{n}:{}:{parent}{machine}", parent.len());
        vec![
            info(0, None, None, 90),
            info(1, Some((0, 0)), Some("volume:0000000000000000000000000000002a"), 0),
            info(2, Some((0, 10)), Some("mch_solo"), 14),
            info(3, Some((0, 50)), Some(&fleet(0)), 57),
            info(4, Some((1, 0)), Some(&mark(0, "mch_a", "mch_a1")), 0),
            info(5, Some((1, 0)), Some(&mark(0, "mch_b", "mch_b1")), 0),
            info(6, Some((0, 50)), Some(&fleet(1)), 50),
            info(7, Some((1, 0)), Some(&mark(1, "mch_a", "mch_a2")), 0),
            info(8, Some((3, 55)), Some("mch_later"), 56),
        ]
    }

    #[test]
    fn the_tree_has_each_branch_under_the_one_it_was_cut_from() {
        let expected = "\
volume 0000000000000000000000000000002a
branch 0 main: tip 90, 90 of its own
├─ branch 2 fork mch_solo, cut at 10: tip 14, 4 of its own
├─ branch 3 fleet deadbeef start 0, cut at 50: tip 57, 7 of its own
│  ├─ member mch_a1, a copy of mch_a
│  ├─ member mch_b1, a copy of mch_b
│  └─ branch 8 fork mch_later, cut at 55: tip 56, 1 of its own
└─ branch 6 fleet deadbeef start 1, cut at 50: tip 50, 0 of its own
   └─ member mch_a2, a copy of mch_a";
        assert_eq!(render(&volume()).join("\n"), expected);
        assert_eq!(faults(&volume()), []);
    }

    #[test]
    fn a_record_of_fleets_that_the_service_would_not_write_is_found() {
        let said = |change: fn(&mut Vec<BranchInfo>)| {
            let mut branches = volume();
            change(&mut branches);
            faults(&branches).into_iter().map(|(branch, fault)| format!("{}: {fault}", branch.0)).collect::<Vec<_>>()
        };
        let only = |faults: Vec<String>, branch: &str, part: &str| {
            assert!(faults.len() == 1 && faults[0].starts_with(branch) && faults[0].contains(part), "{faults:?}");
        };
        only(said(|branches| branches[4].tip = 1), "4:", "not an empty branch");
        only(said(|branches| branches[4].parent = Some(Version { branch: BranchId::MAIN, seq: 0 })), "4:", "not an empty branch");
        only(said(|branches| branches[4].parent = Some(Version { branch: BranchId(1), seq: 1 })), "4:", "not an empty branch");
        only(said(|branches| branches[6].key = Some("mch_other".into())), "7:", "no such universe");
        only(said(|branches| branches[5].key = Some(format!("member:{TOKEN}:0:5:mch_amch_b1"))), "5:", "a copy of machine mch_a already");
        only(said(|branches| branches[7].key = Some(format!("member:{TOKEN}:1:5:mch_amch_a1"))), "7:", "machine mch_a1 is a member already");
        only(said(|branches| branches[2].key = Some("mch_b1".into())), "5:", "branch 2 of its own as well");
        // A key that only begins like a universe's is none, and its member has no universe.
        let said_of_6 = said(|branches| branches[6].key = Some(format!("fleet:{TOKEN}:01")));
        assert!(said_of_6.len() == 2 && said_of_6[0].starts_with("6:") && said_of_6[0].contains("names no universe"), "{said_of_6:?}");
        // Without the first universe its two members have none; the second is as it was.
        assert_eq!(said(|branches| branches[3].key = Some("mch_x".into())).len(), 2);
    }
}
