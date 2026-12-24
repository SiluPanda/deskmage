//! One monotonic clock for the process. Input events and audio
//! presentation times are compared (an Esc's own time starts a playback
//! flush), so both read it. And the date in words.

use std::sync::OnceLock;
use std::time::Instant;

static EPOCH: OnceLock<Instant> = OnceLock::new();

/// Nanoseconds since the process first asked.
pub fn now_ns() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// A date in words: `Thursday, December 24, 2026`. Months count from 1,
/// days of the week from 0, a Sunday.
pub fn written_out(year: u16, month: u16, day: u16, weekday: u16) -> String {
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let name = |names: &[&'static str], i: usize| names.get(i).copied().unwrap_or_default();
    format!(
        "{}, {} {day}, {year}",
        name(&DAYS, usize::from(weekday)),
        name(&MONTHS, usize::from(month).wrapping_sub(1)),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_date_is_written_out() {
        assert_eq!(
            super::written_out(2026, 12, 24, 4),
            "Thursday, December 24, 2026"
        );
        assert_eq!(super::written_out(2028, 1, 2, 0), "Sunday, January 2, 2028");
    }

    #[test]
    fn the_clock_only_goes_forward() {
        let a = super::now_ns();
        let b = super::now_ns();
        assert!(b >= a);
    }
}
