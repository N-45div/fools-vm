//! Polls every sign that the machine came back from a point, in one loop, and
//! logs each as it changes: the comeback page, the sysfs file, the wall clock
//! against the monotonic one, and the net device's address. Each event names how
//! long before it the last look was, which bounds how late it is.

use crate::clock;
use crate::comeback::{Restored, Told};
use crate::config::Config;
use crate::state::State;
use std::net::Ipv4Addr;
use std::time::Duration;

/// A jump of the wall clock against the monotonic one worth an event.
const JUMP: i64 = 1_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Look {
    told: Option<Told>,
    restored: Option<String>,
    address: Option<Ipv4Addr>,
}

pub fn run(state: &State, config: &Config) {
    let restored = Restored::open().inspect_err(|error| state.events.add("sysfs-unavailable", error.to_string())).ok();
    let device = Device::open(&config.net);
    let look = || Look {
        told: state.page.as_ref().and_then(|page| page.told()),
        restored: restored.as_ref().map(Restored::read),
        address: device.address(),
    };
    let mut before = look();
    let mut at = clock::mono();
    let mut offset = clock::wall() as i64 - at as i64;
    state.events.add("watching", format!("{before:?}"));
    loop {
        let now = look();
        let mono = clock::mono();
        let wall = clock::wall();
        // Read over a pause of this thread, the two clocks say nothing of each other.
        let paused = clock::mono() - mono > JUMP as u64 / 2;
        let since = |what: String| format!("{what} (last look {} us before)", (mono - at) / 1000);
        if now.told != before.told {
            state.events.add_at(mono, wall, "page", since(format!("{:?} -> {:?}", before.told, now.told)));
        }
        if now.restored != before.restored {
            state.events.add_at(mono, wall, "sysfs", since(format!("{:?} -> {:?}", before.restored, now.restored)));
        }
        if now.address != before.address {
            state.events.add_at(mono, wall, "address", since(format!("{:?} -> {:?}", before.address, now.address)));
        }
        let moved = wall as i64 - mono as i64;
        if !paused && (moved - offset).abs() > JUMP {
            state.events.add_at(mono, wall, "wall-clock", since(format!("moved by {} us", (moved - offset) / 1000)));
            offset = moved;
        }
        (before, at) = (now, mono);
        if config.poll_us > 0 {
            std::thread::sleep(Duration::from_micros(config.poll_us));
        }
    }
}

/// A net device's first IPv4 address, asked with one ioctl.
struct Device {
    socket: libc::c_int,
    request: libc::ifreq,
}

impl Device {
    fn open(name: &str) -> Self {
        // SAFETY: a new socket; -1 when there is none, and then every ioctl on it fails.
        let socket = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
        // SAFETY: ifreq is plain data, all zero is valid.
        let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
        let room = request.ifr_name.len() - 1;
        for (to, from) in request.ifr_name[..room].iter_mut().zip(name.bytes()) {
            *to = from as libc::c_char;
        }
        Self { socket, request }
    }

    fn address(&self) -> Option<Ipv4Addr> {
        let mut request = self.request;
        // SAFETY: SIOCGIFADDR reads the name and writes a sockaddr into the ifreq, which lives here.
        let done = unsafe { libc::ioctl(self.socket, libc::SIOCGIFADDR as _, &mut request) };
        if done != 0 {
            return None;
        }
        // SAFETY: on success the union holds the AF_INET address the kernel wrote.
        let address = unsafe { request.ifr_ifru.ifru_addr };
        let [a, b, c, d] = [2, 3, 4, 5].map(|at| address.sa_data[at] as u8);
        Some(Ipv4Addr::new(a, b, c, d))
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: the socket opened in `open`, closed once.
        unsafe { libc::close(self.socket) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_devices_address() {
        assert_eq!(Device::open("lo").address(), Some(Ipv4Addr::LOCALHOST));
        assert_eq!(Device::open("nosuch0").address(), None);
    }
}
