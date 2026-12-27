//! Foolscap's host service, as a library the `fools-host` binary is thin over.
//!
//! * [`flags`]: the arguments and config a virtax worker starts it with.
//! * [`worker`]: asks the worker which machine has an address (`WhoIs`).
//! * [`volume`]: the store, shared; answers reads.
//! * [`committer`]: the one thread that writes to it, and decides which
//!   connection may.
//! * [`server`]: speaks the protocol of `fools_proto::wire` with machines.
//!
//! `docs/service.md` says what machines can count on.

pub mod committer;
pub mod flags;
mod log;
pub mod server;
pub mod volume;
pub mod worker;
