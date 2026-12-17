//! Launch and drive `OpenDiveFixture.app`, the app the macOS tests and
//! real-device benchmarks act on instead of the user's own apps.
//!
//! The fixture reports what happens to it on stdout (`event …` lines) and
//! takes commands on stdin. It exits when stdin closes, so a fixture can
//! never outlive the test that launched it.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use opendive_core::geometry::Rect;

/// Path of the fixture bundle built by `build.rs`.
pub const APP_PATH: &str = env!("OPENDIVE_FIXTURE_APP");

/// The variable that turns the desktop tests off, set to the reason.
pub const SKIP_DESKTOP_TESTS: &str = "OPENDIVE_SKIP_DESKTOP_TESTS";

/// Whether a desktop test should end here, untested; if so, it says why.
///
/// The desktop tests drive the fixture's window through Accessibility,
/// posted events and Screen Recording, play through the speaker, and hold
/// latency budgets set on a real Mac. A hosted CI runner is a shared virtual
/// Mac with no speaker, and its privacy grants are not this project's to
/// make. CI sets `OPENDIVE_SKIP_DESKTOP_TESTS` to that reason, and each
/// desktop test then prints `skipped: <reason>` and ends. Unset or empty (a
/// Mac of one's own), every desktop test runs.
pub fn skip_desktop_test() -> bool {
    match skip_reason(std::env::var(SKIP_DESKTOP_TESTS).ok()) {
        Some(why) => {
            eprintln!("skipped: {why}");
            true
        }
        None => false,
    }
}

fn skip_reason(var: Option<String>) -> Option<String> {
    var.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// A running fixture.
pub struct Fixture {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    pub pid: i32,
    /// CGWindowID of its window.
    pub window_id: u32,
    /// Window frame, global points.
    pub frame: Rect,
    /// The animated banner.
    pub banner: Rect,
    /// The secure (password) field.
    pub secure: Rect,
    /// The large caption ("Quarterly Report 2026") for OCR.
    pub caption: Rect,
}

fn rect(field: &str) -> Option<Rect> {
    let v: Vec<f64> = field
        .split(',')
        .map(|n| n.parse().ok())
        .collect::<Option<_>>()?;
    (v.len() == 4).then(|| Rect::new(v[0], v[1], v[2], v[3]))
}

impl Fixture {
    /// Launch with the window's top-left at (`x`, `y`) and any extra
    /// fixture options (`--no-banner`, `--regular`).
    pub fn launch(x: f64, y: f64, extra: &[&str]) -> std::io::Result<Fixture> {
        let bin = format!("{APP_PATH}/Contents/MacOS/OpenDiveFixture");
        let mut child = Command::new(bin)
            .args(["--x", &x.to_string(), "--y", &y.to_string()])
            .args(extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, lines) = channel();
        std::thread::Builder::new()
            .name("fixture-stdout".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            })?;
        let stdin = child.stdin.take();
        let mut f = Fixture {
            child,
            stdin,
            lines,
            pid: 0,
            window_id: 0,
            frame: Rect::default(),
            banner: Rect::default(),
            secure: Rect::default(),
            caption: Rect::default(),
        };
        let ready = f
            .expect(|l| l.starts_with("ready "), Duration::from_secs(20))
            .ok_or_else(|| std::io::Error::other("the fixture did not report ready"))?;
        for part in ready.split(' ').skip(1) {
            let Some((k, v)) = part.split_once('=') else {
                continue;
            };
            match k {
                "pid" => f.pid = v.parse().unwrap_or(0),
                "window" => f.window_id = v.parse().unwrap_or(0),
                "frame" => f.frame = rect(v).unwrap_or_default(),
                "banner" => f.banner = rect(v).unwrap_or_default(),
                "secure" => f.secure = rect(v).unwrap_or_default(),
                "caption" => f.caption = rect(v).unwrap_or_default(),
                _ => {}
            }
        }
        if f.pid <= 0 {
            return Err(std::io::Error::other(format!("bad ready line: {ready}")));
        }
        Ok(f)
    }

    /// Send one command line.
    pub fn send(&mut self, command: &str) {
        if let Some(stdin) = self.stdin.as_mut() {
            let _ = writeln!(stdin, "{command}");
            let _ = stdin.flush();
        }
    }

    /// Wait (on the fixture's output, not a timer) for a line matching
    /// `pred`; lines before it are consumed. `None` on timeout.
    pub fn expect(&self, pred: impl Fn(&str) -> bool, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(l) if pred(&l) => return Some(l),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// Every line received so far, without waiting.
    pub fn drain(&self) -> Vec<String> {
        self.lines.try_iter().collect()
    }

    /// Round trip through the fixture's main thread: every event it emitted
    /// before handling this command has been received afterwards.
    pub fn sync(&mut self) -> Vec<String> {
        self.send("ping");
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while let Ok(l) = self
            .lines
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if l == "pong" {
                break;
            }
            seen.push(l);
        }
        seen
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Closing stdin makes the fixture exit; kill it in case it hangs.
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::skip_reason;

    #[test]
    fn only_a_stated_reason_skips_the_desktop_tests() {
        assert_eq!(skip_reason(None), None);
        assert_eq!(skip_reason(Some(String::new())), None);
        assert_eq!(skip_reason(Some("  \n".into())), None);
        assert_eq!(
            skip_reason(Some(" a hosted runner has no speaker ".into())).as_deref(),
            Some("a hosted runner has no speaker")
        );
    }
}
