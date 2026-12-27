//! The machine's two clocks in nanoseconds. Across a fork the monotonic one goes
//! on from the capture and the wall one is set by virtax's guest module, so
//! every event keeps both.

fn read(clock: libc::clockid_t) -> u64 {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes one timespec, which lives here.
    unsafe { libc::clock_gettime(clock, &mut now) };
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

pub fn mono() -> u64 {
    read(libc::CLOCK_MONOTONIC)
}

pub fn wall() -> u64 {
    read(libc::CLOCK_REALTIME)
}
