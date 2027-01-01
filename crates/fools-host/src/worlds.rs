//! Choosing between worlds, and finding where one went wrong. Three tools that read a copy of a
//! volume's log and change nothing in it:
//!
//! * `fools-host diff LOG WORLD WORLD`: what each of two worlds did to the files since the version
//!   they both come from, and which files both of them changed;
//! * `fools-host bisect LOG VERSION WORLD COMMAND...`: the operation after which COMMAND fails;
//! * `fools-host export LOG WORLD DIR`: the files of a world, in a directory.
//!
//! A world is a branch, as `fools-host tree` numbers them: `3` is branch 3 as it is now, and
//! `3@120` is what its machines saw at version 120, which may be before its cut. Nothing is rebuilt
//! for it: the store answers a read at any version.

use crate::volume::named;
use fools_store::{Attr, BranchId, BranchInfo, Error, FileKind, Ino, LogStore, Op, Record, Seq, Store, Version, ROOT_INO};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Bytes of a file looked at together.
const PIECE: usize = 1 << 20;

/// Every path of a world but its root, with what is there. A directory is before what is in it.
pub type Tree = BTreeMap<Vec<u8>, Attr>;

/// The version `word` names: `BRANCH`, at its tip, or `BRANCH@VERSION`.
pub fn world(store: &impl Store, word: &str) -> anyhow::Result<Version> {
    let (branch, seq) = match word.split_once('@') {
        Some((branch, seq)) => (branch, Some(seq)),
        None => (word, None),
    };
    let number = |text: &str| text.parse::<u64>().map_err(|_| anyhow::anyhow!("{word:?} is no world: say BRANCH or BRANCH@VERSION"));
    let branch = BranchId(number(branch)?);
    let tip = store.tip(branch)?;
    let seq = seq.map_or(Ok(tip), number)?;
    anyhow::ensure!(seq <= tip, "branch {} ends at version {tip}, before {seq}", branch.0);
    Ok(Version { branch, seq })
}

/// The branches the history of `at` runs through, its own first and the main one last, each at the
/// last version of it that is in that history.
fn line(branches: &[BranchInfo], mut at: Version) -> Vec<Version> {
    let mut line = vec![at];
    while let Some(from) = branches.iter().find(|info| info.id == at.branch).and_then(|info| info.parent) {
        at = Version { branch: from.branch, seq: from.seq.min(at.seq) };
        line.push(at);
    }
    line
}

/// The newest version that is in the history of both.
pub fn common(branches: &[BranchInfo], a: Version, b: Version) -> Version {
    let other = line(branches, b);
    let shared = |one: Version| other.iter().find(|two| two.branch == one.branch).map(|two| Version { branch: one.branch, seq: one.seq.min(two.seq) });
    line(branches, a).into_iter().find_map(shared).unwrap_or(Version { branch: BranchId::MAIN, seq: 0 })
}

/// Every path there is at `at`.
pub fn tree(store: &impl Store, at: Version) -> Result<Tree, Error> {
    let (mut tree, mut todo) = (Tree::new(), vec![(Vec::new(), ROOT_INO)]);
    while let Some((directory, ino)) = todo.pop() {
        for entry in store.readdir(at, ino)? {
            let path = join(&directory, &entry.name);
            if entry.kind == FileKind::Dir {
                todo.push((path.clone(), entry.ino));
            }
            tree.insert(path, store.getattr(at, entry.ino)?);
        }
    }
    Ok(tree)
}

fn join(directory: &[u8], name: &[u8]) -> Vec<u8> {
    if directory.is_empty() {
        name.to_vec()
    } else {
        [directory, name].join(&b'/')
    }
}

/// The bytes the files `a` and `b` have in common from their beginning.
fn agree(store: &impl Store, (at_a, a): (Version, &Attr), (at_b, b): (Version, &Attr)) -> Result<u64, Error> {
    let end = a.size.min(b.size);
    let mut done = 0;
    while done < end {
        let length = (end - done).min(PIECE as u64) as usize;
        let (one, two) = (store.read(at_a, a.ino, done, length)?, store.read(at_b, b.ino, done, length)?);
        if let Some(same) = one.iter().zip(&two).position(|(x, y)| x != y) {
            return Ok(done + same as u64);
        }
        done += length as u64;
    }
    Ok(end)
}

/// Whether the same is there on both sides: nothing, or a directory or a file with the same
/// permissions and the same bytes. Times are not compared.
fn same(store: &impl Store, (at_a, a): (Version, Option<&Attr>), (at_b, b): (Version, Option<&Attr>)) -> Result<bool, Error> {
    let (a, b) = match (a, b) {
        (None, None) => return Ok(true),
        (Some(a), Some(b)) => (a, b),
        _ => return Ok(false),
    };
    Ok((a.kind, a.mode, a.size) == (b.kind, b.mode, b.size) && (a.kind == FileKind::Dir || agree(store, (at_a, a), (at_b, b))? == a.size))
}

/// Who changed a path since the common version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Who {
    /// The first world, and not the second.
    A,
    /// The second world, and not the first.
    B,
    /// Both, and the same is there now.
    Alike,
    /// Both, and not the same is there; or one has something in a directory that the other took
    /// away. Nobody can have both worlds' work here without choosing.
    Apart,
}

/// A path that is not in both worlds as it was at the common version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: Vec<u8>,
    pub who: Who,
    /// What was there at the common version, and is there in each world.
    pub before: Option<Attr>,
    pub a: Option<Attr>,
    pub b: Option<Attr>,
    /// Where two files that are apart begin to differ.
    pub agree: Option<u64>,
}

/// What two worlds did since `base`, the version they both come from, in the order of the paths.
pub fn changes(store: &impl Store, base: Version, a: Version, b: Version) -> Result<Vec<Change>, Error> {
    let (before, in_a, in_b) = (tree(store, base)?, tree(store, a)?, tree(store, b)?);
    let mut paths: Vec<&Vec<u8>> = before.keys().chain(in_a.keys()).chain(in_b.keys()).collect();
    paths.sort();
    paths.dedup();
    let directory = |tree: &Tree, path: &[u8]| tree.get(path).is_some_and(|attr| attr.kind == FileKind::Dir);
    // Whether `path`, which one world changed, is in a directory that was there and that the other took away.
    let homeless = |path: &[u8], other: &Tree| {
        let parent = path.iter().rposition(|&byte| byte == b'/').map(|end| &path[..end]);
        parent.is_some_and(|parent| directory(&before, parent) && !directory(other, parent))
    };
    let mut changes = Vec::new();
    for path in paths {
        let (was, one, two) = (before.get(path), in_a.get(path), in_b.get(path));
        let who = match (same(store, (base, was), (a, one))?, same(store, (base, was), (b, two))?) {
            (true, true) => continue,
            (false, true) if one.is_some() && homeless(path, &in_b) => Who::Apart,
            (true, false) if two.is_some() && homeless(path, &in_a) => Who::Apart,
            (false, true) => Who::A,
            (true, false) => Who::B,
            (false, false) if same(store, (a, one), (b, two))? => Who::Alike,
            (false, false) => Who::Apart,
        };
        let agree = match (who, one, two) {
            (Who::Apart, Some(one), Some(two)) if one.kind == FileKind::File && two.kind == FileKind::File => {
                Some(agree(store, (a, one), (b, two))?)
            }
            _ => None,
        };
        changes.push(Change { path: path.clone(), who, before: was.cloned(), a: one.cloned(), b: two.cloned(), agree });
    }
    Ok(changes)
}

/// A name as it can be shown: whoever wrote it may have put a terminal's control codes in it.
fn shown(path: &[u8]) -> String {
    let text = String::from_utf8_lossy(path);
    text.chars().map(|c| if c.is_control() { c.escape_default().to_string() } else { c.to_string() }).collect()
}

fn what(attr: Option<&Attr>) -> String {
    match attr {
        None => "gone".into(),
        Some(attr) if attr.kind == FileKind::Dir => "directory".into(),
        Some(attr) => format!("{} bytes", attr.size),
    }
}

/// What a world did to a path.
fn did(before: Option<&Attr>, now: Option<&Attr>) -> String {
    match (before, now) {
        (None, Some(_)) => format!("new, {}", what(now)),
        (Some(_), None) => "removed".into(),
        (Some(was), Some(is)) if (was.kind, was.size) == (is.kind, is.size) && was.mode != is.mode => {
            format!("{}, mode {:o}, was {:o}", what(now), is.mode, was.mode)
        }
        _ => format!("{}, was {}", what(now), what(before)),
    }
}

/// `changes` as it is printed: those of each world alone, then those of both.
pub fn render(changes: &[Change]) -> Vec<String> {
    let mut lines = Vec::new();
    let heads = [(Who::A, "only A"), (Who::B, "only B"), (Who::Alike, "both, alike"), (Who::Apart, "BOTH, APART")];
    for (who, head) in heads {
        let of: Vec<&Change> = changes.iter().filter(|change| change.who == who).collect();
        if of.is_empty() {
            continue;
        }
        lines.push(format!("{head}: {}", of.len()));
        for Change { path, before, a, b, agree, .. } in of {
            let (before, a, b) = (before.as_ref(), a.as_ref(), b.as_ref());
            let told = match who {
                Who::A | Who::Alike => did(before, a),
                Who::B => did(before, b),
                Who::Apart => {
                    let from = agree.map_or(String::new(), |agree| format!("; the same up to byte {agree}"));
                    format!("A {}; B {}{from}", did(before, a), did(before, b))
                }
            };
            lines.push(format!("  {}  {told}", shown(path)));
        }
    }
    lines
}

/// Writes the files of `at` into `directory`, which must not be there. Permissions are kept but for
/// set-user-id and the like, and a directory can always be entered by who made it, so that it can
/// be removed again. Everything belongs to who runs this.
pub fn export(store: &impl Store, at: Version, directory: &Path) -> anyhow::Result<()> {
    fs::create_dir(directory).map_err(|error| anyhow::anyhow!("cannot make {}: {error}", directory.display()))?;
    for (path, attr) in tree(store, at)? {
        // The store refuses `.`, `..` and a name with a slash, so this stays below `directory`.
        let to = directory.join(std::ffi::OsStr::from_bytes(&path));
        let mode = if attr.kind == FileKind::Dir {
            fs::create_dir(&to)?;
            attr.mode & 0o777 | 0o700
        } else {
            let mut file = fs::File::create_new(&to)?;
            file.set_len(attr.size)?;
            for start in (0..attr.size).step_by(PIECE) {
                let piece = store.read(at, attr.ino, start, PIECE)?;
                // A hole stays one.
                if piece.iter().any(|&byte| byte != 0) {
                    file.seek(SeekFrom::Start(start))?;
                    file.write_all(&piece)?;
                }
            }
            attr.mode & 0o777
        };
        fs::set_permissions(&to, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

/// What a search between two versions found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Search {
    /// It fails at the first version already.
    BadFrom,
    /// It does not fail at the last.
    GoodTo,
    /// It fails at this version, and does not at the one before. Both were tried.
    First(Seq),
}

/// Looks between `from` and `to` for a version at which `good` fails and did not at the one before,
/// halving what is left. If it fails, passes and fails again in between, this is one of those places.
pub fn search(from: Seq, to: Seq, mut good: impl FnMut(Seq) -> anyhow::Result<bool>) -> anyhow::Result<Search> {
    if !good(from)? {
        return Ok(Search::BadFrom);
    }
    if from >= to || good(to)? {
        return Ok(Search::GoodTo);
    }
    let (mut passes, mut fails) = (from, to);
    while fails - passes > 1 {
        let middle = passes + (fails - passes) / 2;
        if good(middle)? {
            passes = middle;
        } else {
            fails = middle;
        }
    }
    Ok(Search::First(fails))
}

/// What the operation that made version `at` did, in words.
pub fn told(store: &impl Store, at: Version, record: &Record) -> Result<String, Error> {
    let before = Version { branch: at.branch, seq: at.seq.saturating_sub(1) };
    let (was, is) = (tree(store, before)?, tree(store, at)?);
    let name = |ino: Ino| {
        if ino == ROOT_INO {
            return Some(Vec::new());
        }
        is.iter().chain(&was).find(|(_, attr)| attr.ino == ino).map(|(path, _)| path.clone())
    };
    let file = |ino: Ino| name(ino).map_or_else(|| format!("inode {ino}, which has no name"), |path| format!("/{}", shown(&path)));
    let entry = |parent: Ino, entry: &[u8]| format!("/{}", shown(&join(&name(parent).unwrap_or_default(), entry)));
    Ok(match &record.op {
        Op::Create { parent, name, .. } => format!("made the file {}", entry(*parent, name)),
        Op::Mkdir { parent, name, .. } => format!("made the directory {}", entry(*parent, name)),
        Op::Write { ino, offset, data } => format!("wrote {} bytes at byte {offset} of {}", data.len(), file(*ino)),
        Op::Truncate { ino, size } => format!("set the size of {} to {size}", file(*ino)),
        Op::Unlink { parent, name } => format!("removed the file {}", entry(*parent, name)),
        Op::Rmdir { parent, name } => format!("removed the directory {}", entry(*parent, name)),
        Op::Rename { parent, name, new_parent, new_name } => format!("moved {} to {}", entry(*parent, name), entry(*new_parent, new_name)),
        Op::SetAttr { ino, .. } => format!("changed the attributes of {}", file(*ino)),
        Op::Noop => "changed no file".into(),
    })
}

/// The branch that was cut last from the history of `at`, before its version `bad`: the points its
/// copies were started from are from before it. The branch of `at` itself is one of them.
pub fn last_cut(branches: &[BranchInfo], at: Version, bad: Seq) -> Option<(BranchId, Seq)> {
    let line = line(branches, at);
    let of_it = |from: &Version| from.seq < bad && line.iter().any(|one| one.branch == from.branch && from.seq <= one.seq);
    let cuts = branches.iter().filter(|info| named(info.key.as_deref()).is_none());
    cuts.filter_map(|info| info.parent.filter(of_it).map(|from| (info.id, from.seq))).max_by_key(|&(branch, seq)| (seq, branch))
}

/// The log at `path`, which must not be one that is being served.
fn open(path: &Path) -> anyhow::Result<LogStore> {
    anyhow::ensure!(path.is_file(), "there is no log at {}", path.display());
    match LogStore::open(path) {
        Err(Error::Locked) => anyhow::bail!("{} is being served: give a copy of it", path.display()),
        opened => opened.map_err(|error| anyhow::anyhow!("cannot open {}: {error}", path.display())),
    }
}

/// `fools-host diff LOG WORLD WORLD`: prints what each did, and says whether no path is apart.
pub fn diff(path: &Path, a: &str, b: &str) -> anyhow::Result<bool> {
    let store = open(path)?;
    let (a, b) = (world(&store, a)?, world(&store, b)?);
    let base = common(&store.branches(), a, b);
    println!("A is branch {} at version {}, {} after the cut", a.branch.0, a.seq, a.seq - base.seq);
    println!("B is branch {} at version {}, {} after the cut", b.branch.0, b.seq, b.seq - base.seq);
    println!("both come from branch {} at version {}", base.branch.0, base.seq);
    let changes = changes(&store, base, a, b)?;
    for line in render(&changes) {
        println!("{line}");
    }
    let apart = changes.iter().filter(|change| change.who == Who::Apart).count();
    println!("{} paths changed, {apart} of them in both and not alike", changes.len());
    Ok(apart == 0)
}

/// A directory for one try, removed with everything in it when it is dropped.
struct Try(PathBuf);

impl Drop for Try {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `fools-host bisect LOG VERSION WORLD COMMAND...`: runs COMMAND in the folder as it was at one
/// version after another, and prints the operation after which it fails. Says whether it found one.
pub fn bisect(path: &Path, from: &str, to: &str, command: &[String]) -> anyhow::Result<bool> {
    let store = open(path)?;
    let to = world(&store, to)?;
    let from: Seq = from.parse().map_err(|_| anyhow::anyhow!("{from:?} is no version: say one at which the command does not fail"))?;
    anyhow::ensure!(from <= to.seq, "version {from} is after {}", to.seq);
    let (program, arguments) = command.split_first().ok_or_else(|| anyhow::anyhow!("there is no command to run"))?;
    let mut tries = 0;
    let found = search(from, to.seq, |seq| {
        tries += 1;
        let place = Try(std::env::temp_dir().join(format!("fools-bisect-{}-{tries}", std::process::id())));
        export(&store, Version { branch: to.branch, seq }, &place.0)?;
        let ran = Command::new(program).args(arguments).current_dir(&place.0).stdin(Stdio::null()).status();
        let ended = ran.map_err(|error| anyhow::anyhow!("cannot run {program:?}: {error}"))?;
        // What a shell says of a command it cannot run, and a signal, are no verdict on the files.
        let code = ended.code().filter(|code| !matches!(code, 126 | 127)).ok_or_else(|| anyhow::anyhow!("{program:?} gave no verdict: {ended}"))?;
        println!("version {seq}: {}", if code == 0 { "passes" } else { "fails" });
        Ok(code == 0)
    })?;
    let bad = match found {
        Search::BadFrom => {
            println!("it fails at version {from} already: begin at an earlier one");
            return Ok(false);
        }
        Search::GoodTo => {
            println!("it does not fail at version {}", to.seq);
            return Ok(false);
        }
        Search::First(bad) => bad,
    };
    let at = Version { branch: to.branch, seq: bad };
    let record = store.tail(to.branch, bad - 1, 1)?.pop().ok_or_else(|| anyhow::anyhow!("version {bad} has no record"))?;
    println!("version {bad} is where it goes wrong, found in {tries} tries of {} versions:", to.seq - from + 1);
    println!("  it {}", told(&store, at, &record)?);
    println!("  session {:032x}, operation {}", record.id.session, record.id.counter);
    if let Some((branch, cut)) = last_cut(&store.branches(), to, bad) {
        println!("the last cut before it is branch {}'s, at version {cut}: the points it was started from are from before the fault", branch.0);
    }
    Ok(true)
}

/// `fools-host export LOG WORLD DIR`.
pub fn export_to(path: &Path, at: &str, directory: &Path) -> anyhow::Result<()> {
    let store = open(path)?;
    let at = world(&store, at)?;
    export(&store, at, directory)?;
    println!("{} has branch {} as it was at version {}", directory.display(), at.branch.0, at.seq);
    Ok(())
}
