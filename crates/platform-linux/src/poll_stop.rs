//! Stopping a thread that waits in [`mio::Poll::poll`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use opendive_core::platform::StreamHandle;

/// A polling thread's stop flag and the waker that interrupts its poll,
/// shared by the thread and its [`StreamHandle`].
///
/// The thread holds a reference too, so the waker lives until the thread
/// has gone: mio delivers a wake-up only while its waker is alive. On
/// Linux the waker is an eventfd, and closing it takes a wake-up still
/// pending in epoll off the ready list. A thread woken a moment earlier
/// then finds nothing to collect and, polling without a timeout, sleeps
/// on for good.
pub(crate) struct PollStop {
    stop: AtomicBool,
    waker: mio::Waker,
}

impl PollStop {
    /// A stop for the thread that will own `poll`, woken with `token`.
    pub(crate) fn new(poll: &mio::Poll, token: mio::Token) -> std::io::Result<Arc<Self>> {
        Ok(Arc::new(PollStop {
            stop: AtomicBool::new(false),
            waker: mio::Waker::new(poll.registry(), token)?,
        }))
    }

    /// Has the thread been asked to stop?
    pub(crate) fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// The handle that, when stopped or dropped, asks the thread to stop
    /// and wakes its poll.
    pub(crate) fn into_handle(self: Arc<Self>) -> StreamHandle {
        StreamHandle::new(move || {
            self.stop.store(true, Ordering::SeqCst);
            let _ = self.waker.wake();
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::time::Duration;

    use super::*;

    #[test]
    fn dropping_the_handle_ends_a_poll_that_has_no_timeout() {
        // Stopped at once, or while the thread waits: each time it ends.
        for _ in 0..20 {
            let mut poll = mio::Poll::new().unwrap();
            let stop = PollStop::new(&poll, mio::Token(0)).unwrap();
            let stopping = Arc::clone(&stop);
            let (alive, gone) = channel::<()>();
            let (started, running) = channel();
            std::thread::spawn(move || {
                let _alive = alive;
                let mut events = mio::Events::with_capacity(4);
                started.send(()).unwrap();
                while !stopping.stopped() {
                    if poll.poll(&mut events, None).is_err() {
                        break;
                    }
                }
            });
            running.recv().unwrap();
            drop(stop.into_handle());
            assert_eq!(
                gone.recv_timeout(Duration::from_secs(10)),
                Err(RecvTimeoutError::Disconnected),
                "the thread slept through its stop"
            );
        }
    }
}
