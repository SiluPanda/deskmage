//! A stop signal a worker thread waits on between its steps: its waits
//! end the moment the stream is stopped, never on a blind timer.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Clone, Debug, Default)]
pub struct Stop(Arc<(Mutex<bool>, Condvar)>);

impl Stop {
    pub fn set(&self) {
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.0.1.notify_all();
    }

    /// Wait at most `timeout` for the stop: has it come?
    pub fn wait(&self, timeout: Duration) -> bool {
        let stopped = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        let (stopped, _) = self
            .0
            .1
            .wait_timeout_while(stopped, timeout, |s| !*s)
            .unwrap_or_else(|e| e.into_inner());
        *stopped
    }

    pub fn is_set(&self) -> bool {
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_ends_when_the_stop_comes() {
        let stop = Stop::default();
        assert!(!stop.wait(Duration::ZERO));
        let other = stop.clone();
        let t = std::thread::spawn(move || other.wait(Duration::from_secs(60)));
        stop.set();
        assert!(t.join().unwrap());
        assert!(stop.is_set() && stop.wait(Duration::from_secs(60)));
    }
}
