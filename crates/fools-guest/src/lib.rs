//! Foolscap's guest daemon, as a library the `fools-guest` binary is thin over.
//!
//! * [`config`]: what `vx machine create --config fools-guest=JSON` may say.
//! * [`clock`], [`events`]: every thing seen to happen, with both clocks.
//! * [`comeback`]: virtax's page in guest memory that says the machine came back.
//! * [`state`]: what the parts below share.
//! * [`watch`]: polls the signs of a fork and logs when each changes.
//! * [`link`]: one connection to the host service. [`client`]: the volume over
//!   such connections, one after the other.
//! * [`files`]: the filesystem. [`mount`]: puts it at its path.
//! * [`service`]: the gRPC calls of init (`Configure`, `Hook`) and our own.
//! * [`tools`]: `hold` and `bench`, run inside a machine by the experiments.

pub mod client;
pub mod clock;
pub mod comeback;
pub mod config;
pub mod events;
pub mod files;
pub mod link;
pub mod mount;
pub mod service;
pub mod state;
pub mod tools;
pub mod watch;
