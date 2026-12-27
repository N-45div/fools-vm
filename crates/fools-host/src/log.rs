//! The service's log: lines on its output, which the worker keeps, each with the
//! wall clock in nanoseconds since 1970.

use std::time::{SystemTime, UNIX_EPOCH};

pub fn wall() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_nanos() as u64)
}

macro_rules! log {
    // A log that cannot be written must not end a connection, as println! would.
    ($($word:tt)*) => {{
        use std::io::Write;
        let _ = writeln!(std::io::stdout(), "{} {}", $crate::log::wall(), format_args!($($word)*));
    }};
}
pub(crate) use log;
