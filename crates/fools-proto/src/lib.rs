//! What Foolscap's services speak.
//!
//! * [`init`]: `virtax.init.Guest`, which init calls on the guest daemon.
//! * [`cluster`]: `virtax.cluster.Hosted`, which the worker answers the host service.
//! * [`daemon`]: Foolscap's own calls on the guest daemon.
//! * [`wire`]: the messages between a guest daemon and its host service.
//!   [`codec`]: their bytes. [`errno`]: what a refusal of the store is to a program.

pub mod codec;
pub mod errno;
pub mod wire;

/// Generated from virtax's `guest/init/proto` (vendored).
#[allow(clippy::all, clippy::pedantic)]
pub mod init {
    tonic::include_proto!("virtax.init");
}

/// Generated from virtax's `cluster/proto` (vendored).
#[allow(clippy::all, clippy::pedantic)]
pub mod cluster {
    tonic::include_proto!("virtax.cluster");
}

/// Generated from virtax's `machine/proto` (vendored), which `cluster` refers to.
#[allow(clippy::all, clippy::pedantic)]
pub mod machine {
    tonic::include_proto!("virtax.machine");
}

/// Generated from `proto/fools/guest.proto`.
#[allow(clippy::all, clippy::pedantic)]
pub mod daemon {
    tonic::include_proto!("fools.guest");
}
