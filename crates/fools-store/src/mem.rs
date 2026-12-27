//! `MemStore`: the whole volume in memory, one `State` per version.
//!
//! This is the reference for what a store means. A branch owns the records and
//! states after its branch point; anything older is found by walking to its
//! parent, so a read of an inherited version costs O(branch depth).
//!
//! Every version keeps its state. To bound memory, keep a state only every K
//! versions in `Branch::log` and rebuild the ones between by applying records
//! to the nearest older state in `state_at`; nothing else would change.

use crate::error::{Error, Result};
use crate::state::State;
use crate::types::*;
use crate::Store;
use std::collections::BTreeMap;

struct Branch {
    parent: Option<Version>,
    key: Option<String>,
    /// Version branched at; 0 for the main branch.
    base: Seq,
    /// State at `base`, so that a fresh child need not walk to its parent.
    root: State,
    /// `log[i]` is the record of version `base + 1 + i` and the state after it.
    log: Vec<(Record, State)>,
}

impl Branch {
    fn tip(&self) -> Seq {
        self.base + self.log.len() as u64
    }

    fn tip_state(&self) -> &State {
        self.log.last().map_or(&self.root, |(_, state)| state)
    }

    /// Index into `log` of a version after `base`.
    fn index(&self, seq: Seq) -> usize {
        (seq - self.base - 1) as usize
    }
}

/// A store that keeps everything in memory and nothing on disk.
pub struct MemStore {
    branches: Vec<Branch>,
    keys: BTreeMap<String, BranchId>,
}

impl Default for MemStore {
    fn default() -> Self {
        Self::new()
    }
}

/// Refuse a batch that could not be one log frame, whatever the store.
pub(crate) fn check_batch(requests: &[Request]) -> Result<()> {
    let mut total = 0usize;
    for r in requests {
        let data = match &r.op {
            Op::Write { data, .. } => data.len(),
            _ => 0,
        };
        total = total.saturating_add(data).saturating_add(1024);
    }
    if total > MAX_BATCH_BYTES {
        Err(Error::TooLarge)
    } else {
        Ok(())
    }
}

impl MemStore {
    /// A volume holding only an empty root directory, at version 0.
    pub fn new() -> Self {
        let main = Branch { parent: None, key: None, base: 0, root: State::empty(), log: Vec::new() };
        MemStore { branches: vec![main], keys: BTreeMap::new() }
    }

    fn get(&self, id: BranchId) -> Result<&Branch> {
        usize::try_from(id.0).ok().and_then(|i| self.branches.get(i)).ok_or(Error::NoSuchBranch(id))
    }

    fn get_mut(&mut self, id: BranchId) -> Result<&mut Branch> {
        usize::try_from(id.0).ok().and_then(|i| self.branches.get_mut(i)).ok_or(Error::NoSuchBranch(id))
    }

    fn check_seq(&self, branch: BranchId, seq: Seq) -> Result<()> {
        let tip = self.get(branch)?.tip();
        if seq > tip {
            return Err(Error::BeyondTip { branch, requested: seq, tip });
        }
        Ok(())
    }

    /// The branch whose own part of the log holds `seq`, or whose root it is.
    fn owner(&self, at: Version) -> Result<&Branch> {
        self.check_seq(at.branch, at.seq)?;
        let mut b = self.get(at.branch)?;
        while at.seq < b.base {
            match b.parent {
                Some(up) => b = self.get(up.branch)?,
                None => break,
            }
        }
        Ok(b)
    }

    fn state_at(&self, at: Version) -> Result<&State> {
        let b = self.owner(at)?;
        Ok(if at.seq == b.base { &b.root } else { &b.log[b.index(at.seq)].1 })
    }

    pub(crate) fn commit_one(&mut self, r: Request) -> Result<Committed> {
        let b = self.get(r.branch)?;
        if let Some(seq) = b.tip_state().applied(r.id) {
            let first = self.tail(r.branch, seq - 1, 1)?;
            let result = first.first().map_or(OpResult::Done, |rec| rec.result);
            return Ok(Committed { seq, result, duplicate: true });
        }
        let seq = b.tip() + 1;
        let (state, result) = b.tip_state().apply(seq, r.id, r.time_ns, &r.op)?;
        let record = Record { seq, id: r.id, time_ns: r.time_ns, op: r.op, result };
        self.get_mut(r.branch)?.log.push((record, state));
        Ok(Committed { seq, result, duplicate: false })
    }

    pub(crate) fn branch_count(&self) -> usize {
        self.branches.len()
    }

    /// The newest record a branch owns.
    pub(crate) fn last_record(&self, branch: BranchId) -> Option<&Record> {
        self.get(branch).ok()?.log.last().map(|(record, _)| record)
    }

    /// Take back the newest commit of a branch, for a log that failed to write
    /// it. Only valid before anyone could have seen it.
    pub(crate) fn undo_commit(&mut self, branch: BranchId) {
        if let Ok(b) = self.get_mut(branch) {
            b.log.pop();
        }
    }

    /// Take back the newest branch, under the same condition.
    pub(crate) fn undo_branch(&mut self) {
        if let Some(key) = self.branches.pop().and_then(|b| b.key) {
            self.keys.remove(&key);
        }
    }
}

impl Store for MemStore {
    fn commit_batch(&mut self, requests: Vec<Request>) -> Result<Vec<Result<Committed>>> {
        check_batch(&requests)?;
        Ok(requests.into_iter().map(|r| self.commit_one(r)).collect())
    }

    fn branch(&mut self, parent: BranchId, at: Seq, key: &str) -> Result<BranchId> {
        let origin = Version { branch: parent, seq: at };
        if let Some(existing) = self.keys.get(key).copied() {
            return if self.get(existing)?.parent == Some(origin) { Ok(existing) } else { Err(Error::KeyConflict { existing }) };
        }
        if key.is_empty() || key.len() > MAX_KEY {
            return Err(Error::InvalidArgument("branch key must be 1..=1024 bytes"));
        }
        let root = self.state_at(origin)?.clone();
        let id = BranchId(self.branches.len() as u64);
        self.branches.push(Branch { parent: Some(origin), key: Some(key.to_owned()), base: at, root, log: Vec::new() });
        self.keys.insert(key.to_owned(), id);
        Ok(id)
    }

    fn branches(&self) -> Vec<BranchInfo> {
        self.branches
            .iter()
            .enumerate()
            .map(|(i, b)| BranchInfo { id: BranchId(i as u64), parent: b.parent, key: b.key.clone(), tip: b.tip() })
            .collect()
    }

    fn tip(&self, branch: BranchId) -> Result<Seq> {
        Ok(self.get(branch)?.tip())
    }

    fn lookup(&self, at: Version, parent: Ino, name: &[u8]) -> Result<Attr> {
        self.state_at(at)?.lookup(parent, name)
    }

    fn getattr(&self, at: Version, ino: Ino) -> Result<Attr> {
        self.state_at(at)?.getattr(ino)
    }

    fn readdir(&self, at: Version, ino: Ino) -> Result<Vec<DirEntry>> {
        self.state_at(at)?.readdir(ino)
    }

    fn read(&self, at: Version, ino: Ino, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.state_at(at)?.read(ino, offset, len)
    }

    fn tail(&self, branch: BranchId, after: Seq, limit: usize) -> Result<Vec<Record>> {
        self.check_seq(branch, after)?;
        let mut b = self.get(branch)?;
        let mut hi = b.tip().min(after.saturating_add(limit as u64));
        // Newest part first: each branch contributes what it owns of
        // `after + 1..=hi`, then its parent goes on below the branch point.
        let mut parts: Vec<&[(Record, State)]> = Vec::new();
        while hi > after {
            if hi > b.base {
                let lo = after.max(b.base);
                parts.push(&b.log[b.index(lo + 1)..=b.index(hi)]);
                hi = lo;
            }
            match b.parent {
                Some(up) => b = self.get(up.branch)?,
                None => break,
            }
        }
        Ok(parts.into_iter().rev().flatten().map(|(record, _)| record.clone()).collect())
    }
}
