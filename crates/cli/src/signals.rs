//! Ctrl-C, SIGTERM and SIGHUP (on Windows: Ctrl-C, Ctrl-Break and closing
//! the console), caught from the start of the process to its end.
//!
//! A model server runs in its own process group, out of reach of the
//! terminal's Ctrl-C (it is stopped in order, by its handle), so no signal
//! may end this process before its model servers. From [`install`] on,
//! none does:
//!
//! * While something waits on [`interrupted`] (a daemon, a session), the
//!   first signal asks it to stop cleanly.
//! * Otherwise (a model loading, a prompt), and at a second signal, the
//!   process ends now: input is made safe first (the [`on_force`] hooks:
//!   held keys released, input fused), then every model server is stopped,
//!   and the process exits with 128 + the signal's number.

use std::future::Future;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use tokio_util::sync::CancellationToken;

type Hook = Box<dyn Fn() + Send + Sync>;

struct Latch {
    /// Cancelled at the first signal that someone was waiting for.
    stop: CancellationToken,
    /// How many wait on [`interrupted`] now.
    listening: AtomicUsize,
    hooks: Mutex<Vec<(u64, Hook)>>,
    next_hook: AtomicU64,
}

fn latch() -> &'static Latch {
    static LATCH: OnceLock<Latch> = OnceLock::new();
    LATCH.get_or_init(|| Latch {
        stop: CancellationToken::new(),
        listening: AtomicUsize::new(0),
        hooks: Mutex::new(Vec::new()),
        next_hook: AtomicU64::new(0),
    })
}

/// What a signal does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    /// Ask whoever waits on [`interrupted`] to stop cleanly.
    Stop,
    /// End the process now.
    Now,
}

/// The first signal stops cleanly where something waits for it; any other
/// ends the process now.
fn act(first: bool, listening: usize) -> Act {
    if first && listening > 0 {
        Act::Stop
    } else {
        Act::Now
    }
}

/// Catch the signals from now on. Called first thing, before anything is
/// started that a signal would otherwise leave running.
pub fn install() -> std::io::Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()?;
    // Registered here, before this returns: the thread below only serves
    // them.
    let mut signals = {
        let _in = rt.enter();
        Signals::new()?
    };
    std::thread::Builder::new()
        .name("deskmage-signals".into())
        .spawn(move || {
            rt.block_on(async move {
                loop {
                    let code = signals.next().await;
                    on_signal(code);
                }
            });
        })?;
    Ok(())
}

fn on_signal(code: i32) {
    let l = latch();
    let first = !l.stop.is_cancelled();
    match act(first, l.listening.load(Ordering::SeqCst)) {
        Act::Stop => {
            eprintln!("deskmage: stopping (signal again to stop at once)");
            l.stop.cancel();
        }
        Act::Now => now(code),
    }
}

/// End the process now: input made safe, then the model servers stopped.
fn now(code: i32) -> ! {
    for (_, hook) in latch()
        .hooks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
    {
        hook();
    }
    deskmage_brain::grounder::stop_all();
    std::process::exit(code)
}

/// Resolves at the first signal. From the call on, until it resolves or is
/// dropped, a first signal is this future's to handle: it does not end the
/// process.
pub fn interrupted() -> impl Future<Output = ()> + Send + 'static {
    let l = latch();
    let listening = Listening::new(l);
    async move {
        let _listening = listening;
        l.stop.cancelled().await;
    }
}

struct Listening(&'static Latch);

impl Listening {
    fn new(l: &'static Latch) -> Self {
        l.listening.fetch_add(1, Ordering::SeqCst);
        Listening(l)
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.0.listening.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Run `hook` if the process ends now (on the signal thread; it must not
/// wait), for as long as the returned guard lives.
#[must_use = "the hook is removed when the guard is dropped"]
pub fn on_force(hook: impl Fn() + Send + Sync + 'static) -> ForceHook {
    let l = latch();
    let id = l.next_hook.fetch_add(1, Ordering::Relaxed);
    l.hooks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((id, Box::new(hook)));
    ForceHook(id)
}

/// Keeps an [`on_force`] hook.
pub struct ForceHook(u64);

impl Drop for ForceHook {
    fn drop(&mut self) {
        latch()
            .hooks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(id, _)| *id != self.0);
    }
}

#[cfg(unix)]
struct Signals {
    int: tokio::signal::unix::Signal,
    term: tokio::signal::unix::Signal,
    hup: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    fn new() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Signals {
            int: signal(SignalKind::interrupt())?,
            term: signal(SignalKind::terminate())?,
            hup: signal(SignalKind::hangup())?,
        })
    }

    /// The next signal, as the code to exit with: 128 + its number.
    async fn next(&mut self) -> i32 {
        tokio::select! {
            Some(()) = self.int.recv() => 128 + 2,
            Some(()) = self.term.recv() => 128 + 15,
            Some(()) = self.hup.recv() => 128 + 1,
            else => std::future::pending().await,
        }
    }
}

#[cfg(windows)]
struct Signals {
    c: tokio::signal::windows::CtrlC,
    brk: tokio::signal::windows::CtrlBreak,
    close: tokio::signal::windows::CtrlClose,
}

#[cfg(windows)]
impl Signals {
    fn new() -> std::io::Result<Self> {
        use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};
        Ok(Signals {
            c: ctrl_c()?,
            brk: ctrl_break()?,
            close: ctrl_close()?,
        })
    }

    /// The next signal, as the code to exit with (as for SIGINT).
    async fn next(&mut self) -> i32 {
        tokio::select! {
            Some(()) = self.c.recv() => 130,
            Some(()) = self.brk.recv() => 130,
            Some(()) = self.close.recv() => 130,
            else => std::future::pending().await,
        }
    }
}

#[cfg(not(any(unix, windows)))]
struct Signals;

#[cfg(not(any(unix, windows)))]
impl Signals {
    fn new() -> std::io::Result<Self> {
        Ok(Signals)
    }

    async fn next(&mut self) -> i32 {
        std::future::pending().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_signal_is_a_listeners_and_any_other_ends_the_process() {
        assert_eq!(act(true, 1), Act::Stop);
        assert_eq!(act(true, 3), Act::Stop);
        // Nobody to stop cleanly (a model loading): now.
        assert_eq!(act(true, 0), Act::Now);
        // A second signal: now, listening or not.
        assert_eq!(act(false, 1), Act::Now);
        assert_eq!(act(false, 0), Act::Now);
    }

    #[test]
    fn a_waiter_listens_from_the_call_until_it_is_dropped() {
        let l = latch();
        let before = l.listening.load(Ordering::SeqCst);
        let waiting = interrupted();
        assert_eq!(l.listening.load(Ordering::SeqCst), before + 1);
        drop(waiting);
        assert_eq!(l.listening.load(Ordering::SeqCst), before);
        let hook = on_force(|| {});
        assert!(l.hooks.lock().unwrap().iter().any(|(id, _)| *id == hook.0));
        let id = hook.0;
        drop(hook);
        assert!(!l.hooks.lock().unwrap().iter().any(|(i, _)| *i == id));
    }
}
