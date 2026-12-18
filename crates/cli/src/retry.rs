//! Trying again after a failure that would only repeat at once: a daemon
//! out of file descriptors, or unable to make its next pipe instance.

use std::time::Duration;

/// The longest wait between tries.
const MAX_WAIT: Duration = Duration::from_secs(1);

/// Failures in a row.
#[derive(Debug, Default)]
pub(crate) struct Retry {
    failures: u32,
}

impl Retry {
    /// One more failure: how long to wait before the next try (10 ms,
    /// doubling, up to a second), and whether to say so (at the first and
    /// then at each power of two: a lasting failure logs a few lines, not a
    /// flood).
    pub(crate) fn failed(&mut self) -> (Duration, bool) {
        self.failures = self.failures.saturating_add(1);
        let wait = Duration::from_millis(10u64 << (self.failures - 1).min(7)).min(MAX_WAIT);
        (wait, self.failures.is_power_of_two())
    }

    pub(crate) fn failures(&self) -> u32 {
        self.failures
    }

    pub(crate) fn succeeded(&mut self) {
        self.failures = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_double_to_a_second_and_only_some_failures_are_told() {
        let mut r = Retry::default();
        let tries: Vec<(u64, bool)> = (0..10)
            .map(|_| {
                let (wait, say) = r.failed();
                (wait.as_millis() as u64, say)
            })
            .collect();
        assert_eq!(
            tries,
            [
                (10, true),
                (20, true),
                (40, false),
                (80, true),
                (160, false),
                (320, false),
                (640, false),
                (1000, true),
                (1000, false),
                (1000, false),
            ]
        );
        r.succeeded();
        assert_eq!(r.failed(), (Duration::from_millis(10), true));
    }
}
