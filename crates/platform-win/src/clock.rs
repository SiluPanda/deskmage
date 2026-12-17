//! One monotonic clock for the process. Input events and audio
//! presentation times are compared (an Esc's own time starts a playback
//! flush), so both read it.

use std::sync::OnceLock;
use std::time::Instant;

static EPOCH: OnceLock<Instant> = OnceLock::new();

/// Nanoseconds since the process first asked.
pub fn now_ns() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_clock_only_goes_forward() {
        let a = super::now_ns();
        let b = super::now_ns();
        assert!(b >= a);
    }
}
