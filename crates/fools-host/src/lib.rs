//! Foolscap's host service, as a library the `fools-host` binary is thin over.
//!
//! * [`flags`]: the arguments and config a virtax worker starts it with.
//! * [`worker`]: asks the worker which machine has an address (`WhoIs`).
//! * [`volume`]: the store, shared; answers reads.
//! * [`committer`]: the one thread that writes to it, and decides which
//!   connection may.
//! * [`server`]: speaks the protocol of `fools_proto::wire` with machines.
//! * [`fleet`]: how the volume's record says which copies of a fleet go on together.
//! * [`check`]: reads a copy of the volume's log again and checks what the store
//!   promises and one promise of the service; `fools-host check LOG`.
//! * [`handoffs`]: holds a team's memories and the volume to one law, that a task is in one
//!   place and is done once; `fools-host handoffs LOG DIR`.
//! * [`tree`]: the branches of a log as a tree, with fleets; `fools-host tree LOG`.
//! * [`worlds`]: what two worlds did to the files, and the operation after which one went wrong;
//!   `fools-host diff`, `bisect` and `export`.
//!
//! `docs/service.md` says what machines can count on.

pub mod check;
pub mod committer;
pub mod flags;
pub mod fleet;
pub mod handoffs;
pub mod history;
mod log;
pub mod server;
pub mod tree;
pub mod volume;
pub mod worker;
pub mod worlds;
