//! What the native sessions (macOS, Linux, Windows) share: the browser
//! deskmage may attach to, what a single Esc silences, and how the user
//! gives the mouse back.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use deskmage_cdp::browser::Browser;
use deskmage_cdp::discovery;
use deskmage_cdp::tabs::BrowserTabs;
use deskmage_core::runner::Engine;
use deskmage_core::snapshot::AppContext;

/// Which browser to attach to over DevTools.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowserChoice {
    /// The first of the usual Chromium browsers found with remote
    /// debugging on.
    Auto,
    /// The browser running on this user-data directory.
    Profile(PathBuf),
}

type HushFn = Box<dyn Fn() + Send>;

/// What a single Esc silences. It is called on the input watch's thread
/// the moment the Esc is seen, before any task hears of it, so it must be
/// quick and must not block (a voice session's flush is an atomic store).
#[derive(Clone, Default)]
pub struct HushSlot(Arc<Mutex<Option<HushFn>>>);

impl HushSlot {
    pub fn set(&self, hush: impl Fn() + Send + 'static) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(hush));
    }

    pub fn clear(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    pub fn hush(&self) {
        if let Some(f) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            f();
        }
    }
}

pub type WorkFuture<T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send>>;

/// What the pill says while the user has the mouse.
pub const PAUSED: &str = "You took the mouse, so I let go. Click here to go on.";

/// What the pill says after Esc Esc. A session that does not stay for more
/// than one run ends then.
pub fn stopped_text(stays: bool) -> &'static str {
    match stays {
        true => "Stopped by Esc Esc. Click here to go on.",
        false => "Stopped by Esc Esc.",
    }
}

/// The user clicked the pill, or chose Resume: the agent goes on. Esc Esc is
/// taken back too, unless the session ends with it (see [`stopped_text`]).
/// Whether the agent may act again.
pub fn go_on(engine: &Engine, stays: bool) -> bool {
    if engine.kill_switch().is_latched() {
        if !stays {
            return false;
        }
        engine.kill_switch().rearm();
    }
    engine.yield_control().resume();
    true
}

/// Attach to the browser `choice` names (`--cdp`): its DevTools endpoint,
/// found from its user-data directory, or the first of `profiles(home)`
/// with remote debugging on. `app` names the browser's app from its pid.
pub async fn attach_browser(
    choice: &BrowserChoice,
    profiles: fn(&Path) -> Vec<PathBuf>,
    app: impl AsyncFnOnce(i32) -> Result<AppContext, String>,
) -> Result<BrowserTabs, String> {
    const TIMEOUT: Duration = Duration::from_secs(2);
    let endpoint = match choice {
        BrowserChoice::Profile(dir) => discovery::discover(dir, TIMEOUT)
            .await
            .map_err(|e| format!("--cdp {}: {e}", dir.display()))?,
        BrowserChoice::Auto => {
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .ok_or("neither HOME nor USERPROFILE is set")?;
            let mut found = None;
            for dir in profiles(&home) {
                if let Ok(ep) = discovery::discover(&dir, TIMEOUT).await {
                    found = Some(ep);
                    break;
                }
            }
            found.ok_or(
                "--cdp auto: no Chromium browser has remote debugging on. Turn it on for the \
                 browser you want deskmage to use, or name its user-data directory with --cdp",
            )?
        }
    };
    let browser = Browser::connect(&endpoint)
        .await
        .map_err(|e| format!("DevTools: {e}"))?;
    let pid = browser.pid().await.map_err(|e| format!("DevTools: {e}"))?;
    let pid = i32::try_from(pid).map_err(|_| format!("browser pid {pid} is out of range"))?;
    let app = app(pid)
        .await
        .map_err(|e| format!("the browser's app (pid {pid}): {e}"))?;
    eprintln!(
        "deskmage: attached to {} (pid {pid}) at {}",
        app.name, endpoint.addr
    );
    Ok(BrowserTabs::new(browser, endpoint, app))
}

#[cfg(test)]
mod tests {
    use deskmage_bench::rig::Rig;
    use deskmage_bench::sim::SimConfig;
    use deskmage_core::sovereignty::AbortCause;

    use super::*;

    /// Who took the mouse can give it back, in a one-off run (`deskmage
    /// task`) too. After Esc Esc that one has ended.
    #[tokio::test]
    async fn the_mouse_can_be_given_back_in_every_session() {
        let rig = Rig::basic(SimConfig::default());
        let engine = &rig.engine;
        for stays in [false, true] {
            engine.yield_control().request_yield();
            assert!(go_on(engine, stays));
            assert!(!engine.yield_control().is_yielded());

            engine.kill_switch().panic(AbortCause::DoubleEscape);
            assert_eq!(go_on(engine, stays), stays);
            assert_eq!(engine.kill_switch().is_latched(), !stays);
            assert_eq!(stopped_text(stays).contains("Click here"), stays);
        }
    }
}
