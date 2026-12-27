//! Helpers shared by the test files: temporary folders, request builders, and
//! `dump`, everything observable through the `Store` trait as plain data.
#![allow(dead_code)]

use fools_store::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const MAIN: BranchId = BranchId::MAIN;

/// A fresh folder under the system temp dir, removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("fools-store-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
    pub fn log(&self) -> PathBuf {
        self.0.join("volume.log")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Open without syncing, for tests about bytes rather than about disks.
pub fn open_fast(path: &Path) -> Result<LogStore> {
    LogStore::open_with(path, Options { sync: false, ..Options::default() })
}

pub fn at(branch: BranchId, seq: Seq) -> Version {
    Version { branch, seq }
}

pub fn req(branch: BranchId, counter: u64, op: Op) -> Request {
    Request { branch, id: OpId { session: 1, counter }, time_ns: counter as i64 * 10, op }
}

pub fn create(parent: Ino, name: &str) -> Op {
    Op::Create { parent, name: name.to_owned().into(), mode: 0o644 }
}

pub fn mkdir(parent: Ino, name: &str) -> Op {
    Op::Mkdir { parent, name: name.to_owned().into(), mode: 0o755 }
}

pub fn write(ino: Ino, offset: u64, data: impl Into<Vec<u8>>) -> Op {
    Op::Write { ino, offset, data: Bytes::from(data.into()) }
}

pub fn unlink(parent: Ino, name: &str) -> Op {
    Op::Unlink { parent, name: name.to_owned().into() }
}

pub fn rmdir(parent: Ino, name: &str) -> Op {
    Op::Rmdir { parent, name: name.to_owned().into() }
}

pub fn rename(parent: Ino, name: &str, new_parent: Ino, new_name: &str) -> Op {
    Op::Rename { parent, name: name.to_owned().into(), new_parent, new_name: new_name.to_owned().into() }
}

/// An inode as plain data.
#[derive(Debug, PartialEq, Clone)]
pub struct Node {
    pub attr: Attr,
    pub data: Vec<u8>,
    pub entries: Vec<(Vec<u8>, Ino, FileKind)>,
}

/// Every inode of one version, unlinked ones included, by number from 1.
pub type View = Vec<Node>;

pub fn view(store: &dyn Store, v: Version) -> View {
    let mut out = Vec::new();
    for ino in 1.. {
        let attr = match store.getattr(v, ino) {
            Ok(attr) => attr,
            Err(Error::NoSuchInode(_)) => break,
            Err(e) => panic!("getattr {ino} at {v:?}: {e}"),
        };
        let mut node = Node { attr, data: Vec::new(), entries: Vec::new() };
        match node.attr.kind {
            FileKind::File => node.data = store.read(v, ino, 0, MAX_IO).unwrap(),
            FileKind::Dir => {
                for e in store.readdir(v, ino).unwrap() {
                    let found = store.lookup(v, ino, &e.name).unwrap();
                    assert_eq!((found.ino, found.kind), (e.ino, e.kind));
                    node.entries.push((e.name.to_vec(), e.ino, e.kind));
                }
            }
        }
        out.push(node);
    }
    out
}

/// Every branch, its whole history, and its content at every version.
#[derive(Debug, PartialEq, Clone)]
pub struct Dump {
    pub branches: Vec<BranchInfo>,
    pub logs: Vec<Vec<Record>>,
    pub views: Vec<Vec<View>>,
}

pub fn dump(store: &dyn Store) -> Dump {
    let branches = store.branches();
    let logs = branches.iter().map(|b| store.tail(b.id, 0, usize::MAX).unwrap()).collect();
    let views = branches.iter().map(|b| (0..=b.tip).map(|s| view(store, at(b.id, s))).collect()).collect();
    Dump { branches, logs, views }
}
