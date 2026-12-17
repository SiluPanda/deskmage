//! What the native sessions (macOS, Linux) share: the browser opendive
//! may attach to, and what a single Esc silences.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opendive_cdp::browser::Browser;
use opendive_cdp::discovery;
use opendive_cdp::tabs::BrowserTabs;
use opendive_core::snapshot::AppContext;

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

/// Attach to the browser `choice` names (`--cdp`): its DevTools endpoint,
/// found from its user-data directory, or the first of `profiles(home)`
/// with remote debugging on. `app` names the browser's app from its pid.
pub async fn attach_browser(
    choice: &BrowserChoice,
    profiles: fn(&Path) -> Vec<PathBuf>,
    app: impl AsyncFnOnce(i32) -> Result<AppContext, String>,
) -> Result<Arc<BrowserTabs>, String> {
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
                 browser you want opendive to use, or name its user-data directory with --cdp",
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
        "opendive: attached to {} (pid {pid}) at {}",
        app.name, endpoint.addr
    );
    Ok(Arc::new(BrowserTabs::new(browser, endpoint, app)))
}
