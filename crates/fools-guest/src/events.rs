//! What the daemon saw happen, in order, each with the monotonic and the wall
//! clock. Kept in memory, so a fork carries its parent's log on; printed too.

use crate::clock;
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::sync::{Mutex, PoisonError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub mono: u64,
    pub wall: u64,
    pub what: &'static str,
    pub detail: String,
}

/// The most events kept: past it only the last ones are.
const MOST: usize = 5000;

#[derive(Default)]
pub struct Events(Mutex<Vec<Event>>);

impl Events {
    pub fn add(&self, what: &'static str, detail: impl Into<String>) {
        self.add_at(clock::mono(), clock::wall(), what, detail);
    }

    pub fn add_at(&self, mono: u64, wall: u64, what: &'static str, detail: impl Into<String>) {
        let event = Event { mono, wall, what, detail: detail.into() };
        // Not println!, which panics when nobody reads: the log must never end the daemon.
        let _ = writeln!(io::stdout(), "fools-guest: {}", line(&event));
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if kept.len() == MOST {
            kept.drain(..MOST / 2);
        }
        kept.push(event);
    }

    pub fn text(&self) -> String {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.iter().fold(String::new(), |mut text, event| {
            let _ = writeln!(text, "{}", line(event));
            text
        })
    }
}

/// `mono-seconds wall-seconds what detail`, to the microsecond.
fn line(event: &Event) -> String {
    let seconds = |ns: u64| format!("{}.{:06}", ns / 1_000_000_000, ns / 1000 % 1_000_000);
    format!("{} {} {} {}", seconds(event.mono), seconds(event.wall), event.what, event.detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_has_both_clocks_to_the_microsecond() {
        let events = Events::default();
        events.add_at(1_000_002_999, 5_000_000_000, "hook", "after-wake");
        assert_eq!(events.text(), "1.000002 5.000000 hook after-wake\n");
    }

    #[test]
    fn the_log_does_not_grow_without_end() {
        let events = Events::default();
        for n in 0..=MOST {
            events.add_at(n as u64, 0, "n", n.to_string());
        }
        let text = events.text();
        assert_eq!(text.lines().count(), MOST / 2 + 1);
        assert!(text.ends_with(&format!("n {MOST}\n")));
    }
}
