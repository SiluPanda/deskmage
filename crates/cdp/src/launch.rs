//! A disposable headless Chrome for tests and benchmarks.
//!
//! Every launch gets a fresh profile directory, created under the system
//! temp directory and deleted when the [`HeadlessChrome`] is dropped. The
//! user's own browser profiles are never read or written. Chrome picks the
//! DevTools port (`--remote-debugging-port=0`) and prints it on stderr
//! ("DevTools listening on ws://…"); that URL is validated like any other
//! endpoint before anything connects to it.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use thiserror::Error;

use crate::endpoint::{EndpointError, LocalEndpoint, validate_local_endpoint};

#[derive(Debug, Error)]
pub enum LaunchError {
    #[error("no Chrome or Chromium found (set DESKMAGE_CHROME to its executable)")]
    NotFound,
    #[error("creating the temporary profile: {0}")]
    Profile(std::io::Error),
    #[error("starting {path}: {source}")]
    Spawn {
        path: String,
        source: std::io::Error,
    },
    #[error("Chrome exited before its DevTools endpoint was ready:\n{tail}")]
    Exited { tail: String },
    #[error("Chrome did not report a DevTools endpoint within {ms} ms")]
    Timeout { ms: u128 },
    #[error("Chrome reported an endpoint deskmage does not accept: {0}")]
    Endpoint(#[from] EndpointError),
}

#[derive(Clone, Debug)]
pub struct LaunchOptions {
    /// Chrome's executable; `None` searches the usual places.
    pub executable: Option<PathBuf>,
    /// Window (and so viewport) size in CSS pixels.
    pub window: (u32, u32),
    /// How long to wait for the DevTools endpoint.
    pub timeout: Duration,
    pub extra_args: Vec<String>,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            executable: None,
            window: (1280, 800),
            timeout: Duration::from_secs(30),
            extra_args: Vec::new(),
        }
    }
}

/// `DESKMAGE_CHROME`, else the first installed Chrome / Chromium found.
pub fn find_chrome() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("DESKMAGE_CHROME") {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    const CANDIDATES: &[&str] = &[
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
    ];
    // Windows: installed for the machine (64- or 32-bit), or for the user.
    let windows = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|dir| PathBuf::from(dir).join(r"Google\Chrome\Application\chrome.exe"));
    CANDIDATES
        .iter()
        .map(PathBuf::from)
        .chain(windows)
        .find(|p| p.is_file())
}

/// Prefix of every profile directory a launch creates.
const PROFILE_PREFIX: &str = "deskmage-chrome-";
/// Lines of Chrome's stderr kept for error reports.
const TAIL_LINES: usize = 40;

/// A headless Chrome on a throwaway profile; killed and deleted on drop.
#[derive(Debug)]
pub struct HeadlessChrome {
    child: Child,
    profile: PathBuf,
    endpoint: LocalEndpoint,
    tail: Arc<Mutex<VecDeque<String>>>,
}

impl HeadlessChrome {
    /// Start Chrome and wait (event-driven, on its stderr) for its
    /// DevTools endpoint.
    pub fn launch(opts: &LaunchOptions) -> Result<Self, LaunchError> {
        let exe = match &opts.executable {
            Some(p) => p.clone(),
            None => find_chrome().ok_or(LaunchError::NotFound)?,
        };
        let profile = fresh_profile_dir().map_err(LaunchError::Profile)?;
        let mut cmd = Command::new(&exe);
        cmd.args([
            "--headless=new",
            "--remote-debugging-port=0",
            "--no-first-run",
            "--no-default-browser-check",
            // No traffic to Google, no Keychain, no local-network prompt.
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-default-apps",
            "--disable-extensions",
            "--disable-sync",
            "--disable-breakpad",
            "--disable-features=Translate,MediaRouter,DialMediaRouteProvider,OptimizationHints",
            "--metrics-recording-only",
            "--use-mock-keychain",
            "--password-store=basic",
            // macOS gives a tab behind another one next to no time while the
            // Mac is busy, and every call to it timed out.
            "--disable-renderer-backgrounding",
        ])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg(format!("--window-size={},{}", opts.window.0, opts.window.1))
        .args(&opts.extra_args)
        .arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(source) => {
                remove_profile(&profile);
                return Err(LaunchError::Spawn {
                    path: exe.display().to_string(),
                    source,
                });
            }
        };
        let stderr = child.stderr.take().expect("stderr is piped");
        let tail = Arc::new(Mutex::new(VecDeque::with_capacity(TAIL_LINES)));
        let (tx, rx) = channel();
        let keep = tail.clone();
        // Drain stderr for Chrome's whole life (a full pipe would stall it).
        std::thread::Builder::new()
            .name("deskmage-chrome-stderr".into())
            .spawn(move || {
                let mut tx = Some(tx);
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if let Some(url) = line.strip_prefix("DevTools listening on ")
                        && let Some(tx) = tx.take()
                    {
                        let _ = tx.send(url.trim().to_string());
                    }
                    let mut t = keep.lock().unwrap_or_else(|e| e.into_inner());
                    if t.len() == TAIL_LINES {
                        t.pop_front();
                    }
                    t.push_back(line);
                }
            })
            .map_err(|source| LaunchError::Spawn {
                path: "stderr reader".into(),
                source,
            })?;
        let mut chrome = HeadlessChrome {
            child,
            profile,
            endpoint: LocalEndpoint {
                addr: ([127, 0, 0, 1], 0).into(),
                path: String::new(),
            },
            tail,
        };
        let url = match rx.recv_timeout(opts.timeout) {
            Ok(url) => url,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(LaunchError::Exited {
                    tail: chrome.stderr_tail(),
                });
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(LaunchError::Timeout {
                    ms: opts.timeout.as_millis(),
                });
            }
        };
        chrome.endpoint = validate_local_endpoint(&url)?;
        Ok(chrome)
    }

    /// The browser-level DevTools endpoint (loopback).
    pub fn endpoint(&self) -> &LocalEndpoint {
        &self.endpoint
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The throwaway profile directory (deleted on drop).
    pub fn profile_dir(&self) -> &Path {
        &self.profile
    }

    /// The last lines Chrome printed on stderr.
    pub fn stderr_tail(&self) -> String {
        let t = self.tail.lock().unwrap_or_else(|e| e.into_inner());
        t.iter().cloned().collect::<Vec<_>>().join("\n")
    }
}

impl Drop for HeadlessChrome {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        remove_profile(&self.profile);
    }
}

fn fresh_profile_dir() -> std::io::Result<PathBuf> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "{PROFILE_PREFIX}{}-{}-{nanos}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    // `create`, not `recursive`: never adopt an existing directory. On Unix
    // the profile is the owner's alone from the moment it exists: the
    // temporary folder may be shared (Linux `/tmp`), and Chrome keeps
    // cookies and the DevTools port file in it.
    let builder = &mut std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(builder, 0o700);
    builder.create(&dir)?;
    Ok(dir)
}

/// Delete a profile this module created (and nothing else).
fn remove_profile(dir: &Path) {
    let ours = dir.parent() == Some(std::env::temp_dir().as_path())
        && dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(PROFILE_PREFIX));
    if !ours {
        return;
    }
    // Chrome's helpers may still be writing as they exit; a second pass
    // picks up files created during the first.
    for _ in 0..3 {
        if std::fs::remove_dir_all(dir).is_ok() || !dir.exists() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_are_fresh_and_only_ours_are_removed() {
        let a = fresh_profile_dir().unwrap();
        let b = fresh_profile_dir().unwrap();
        assert_ne!(a, b);
        std::fs::write(a.join("Local State"), "{}").unwrap();
        remove_profile(&a);
        assert!(!a.exists());
        remove_profile(&b);
        assert!(!b.exists());
        // A directory that is not one of ours is left alone.
        let other = std::env::temp_dir().join(format!("not-deskmage-{}", std::process::id()));
        std::fs::create_dir(&other).unwrap();
        remove_profile(&other);
        assert!(other.exists());
        std::fs::remove_dir(&other).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_profile_is_private_to_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = fresh_profile_dir().unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        remove_profile(&dir);
        // No group or other bits, whatever the umask.
        assert_eq!(mode & 0o777, 0o700, "{mode:o}");
    }
}
