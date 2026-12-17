//! Shell commands in the workspace, under the operating system's sandbox.
//!
//! On macOS a command runs under a seatbelt profile (`sandbox-exec`):
//!
//! * no network, unless the call asked for it;
//! * no writes outside the workspace (and `/dev/null` and the like);
//! * nothing under the home folder can be read, except the workspace.
//!
//! It gets a clean environment (no API keys from opendive's own), the
//! workspace as its home and current folder, and a temporary folder inside
//! the reserved `.opendive/` one. A command that outlives its time limit is
//! killed with its whole process group.
//!
//! Elsewhere there is no sandbox yet (Phase 4: Landlock and Bubblewrap on
//! Linux, AppContainer on Windows): the firewall says so, and every shell
//! command is Red either way.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};

use super::{MAX_SHELL_OUTPUT, ToolError};
use crate::firewall::redact_secrets;

/// How shell commands are confined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sandbox {
    /// macOS seatbelt, through this `sandbox-exec`.
    Seatbelt(PathBuf),
    /// No sandbox on this system.
    Unsandboxed,
}

impl Sandbox {
    /// The best this system offers.
    pub fn detect() -> Sandbox {
        let exe = Path::new("/usr/bin/sandbox-exec");
        if cfg!(target_os = "macos") && exe.is_file() {
            Sandbox::Seatbelt(exe.to_path_buf())
        } else {
            Sandbox::Unsandboxed
        }
    }

    pub fn is_sandboxed(&self) -> bool {
        matches!(self, Sandbox::Seatbelt(_))
    }
}

/// A path as a seatbelt string literal.
fn literal(p: &Path) -> Result<String, ToolError> {
    let s = p
        .to_str()
        .ok_or_else(|| ToolError::Shell(format!("{} is not UTF-8", p.display())))?;
    if s.chars().any(char::is_control) {
        return Err(ToolError::Shell(format!(
            "{s:?} has control characters; it cannot go into a sandbox profile"
        )));
    }
    Ok(format!(
        "\"{}\"",
        s.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// The seatbelt profile for a command in `root`. Later rules win.
pub(crate) fn seatbelt_profile(
    root: &Path,
    home: Option<&Path>,
    network: bool,
) -> Result<String, ToolError> {
    let root = literal(root)?;
    let mut p = String::from("(version 1)\n(allow default)\n");
    if !network {
        p.push_str("(deny network*)\n");
    }
    p.push_str(&format!(
        "(deny file-write* (require-not (subpath {root})))\n\
         (allow file-write* (regex #\"^/dev/(null|zero|tty|stdout|stderr|fd/[0-9]+)$\"))\n"
    ));
    if let Some(home) = home {
        p.push_str(&format!(
            "(deny file-read-data (subpath {}))\n",
            literal(home)?
        ));
    }
    p.push_str(&format!("(allow file-read-data (subpath {root}))\n"));
    Ok(p)
}

/// Read a stream to its end, keeping the first `cap` bytes.
async fn drain(mut r: impl AsyncRead + Unpin, cap: usize) -> (Vec<u8>, usize) {
    let mut kept = Vec::new();
    let mut total = 0usize;
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                total += n;
                let room = cap.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    }
    (kept, total)
}

/// Run `command` with `/bin/sh -c` in `root`.
pub(crate) async fn run(
    sandbox: &Sandbox,
    root: &Path,
    home: Option<&Path>,
    command: &str,
    network: bool,
    limit: Duration,
) -> Result<Value, ToolError> {
    let tmp = root.join(super::paths::RESERVED).join("tmp");
    std::fs::create_dir_all(&tmp)
        .map_err(|e| ToolError::Shell(format!("could not make the shell's temp folder: {e}")))?;
    let mut cmd = match sandbox {
        Sandbox::Seatbelt(exe) => {
            let mut c = tokio::process::Command::new(exe);
            c.arg("-p")
                .arg(seatbelt_profile(root, home, network)?)
                .arg("/bin/sh");
            c
        }
        Sandbox::Unsandboxed => tokio::process::Command::new("/bin/sh"),
    };
    cmd.arg("-c")
        .arg(command)
        .current_dir(root)
        .env_clear()
        .env(
            "PATH",
            "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin",
        )
        .env("HOME", root)
        .env("TMPDIR", &tmp)
        .env("LANG", "en_US.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| ToolError::Shell(format!("could not start the shell: {e}")))?;
    let pid = child.id();
    let out = tokio::spawn(drain(
        child.stdout.take().expect("stdout is piped"),
        MAX_SHELL_OUTPUT,
    ));
    let err = tokio::spawn(drain(
        child.stderr.take().expect("stderr is piped"),
        MAX_SHELL_OUTPUT,
    ));
    let (status, timed_out) = match tokio::time::timeout(limit, child.wait()).await {
        Ok(s) => (
            s.map_err(|e| ToolError::Shell(format!("waiting for the shell: {e}")))?,
            false,
        ),
        Err(_) => {
            // The command and everything it started.
            if let Some(pgid) = pid
                .and_then(|p| i32::try_from(p).ok())
                .and_then(rustix::process::Pid::from_raw)
            {
                let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
            }
            let s = child
                .wait()
                .await
                .map_err(|e| ToolError::Shell(format!("waiting for the shell: {e}")))?;
            (s, true)
        }
    };
    let (stdout, out_total) = out.await.unwrap_or_default();
    let (stderr, err_total) = err.await.unwrap_or_default();
    let text = |b: &[u8]| redact_secrets(&String::from_utf8_lossy(b));
    let (stdout, mut redacted) = text(&stdout);
    let (stderr, more) = text(&stderr);
    redacted.extend(more);
    redacted.sort_unstable();
    redacted.dedup();
    let mut v = json!({
        "exit_code": status.code(),
        "stdout": stdout,
        "stderr": stderr,
        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "sandboxed": sandbox.is_sandboxed(),
    });
    if out_total > MAX_SHELL_OUTPUT || err_total > MAX_SHELL_OUTPUT {
        v["truncated"] = json!({ "stdout_bytes": out_total, "stderr_bytes": err_total });
    }
    if !redacted.is_empty() {
        v["redacted"] = json!(redacted);
    }
    if timed_out {
        v["timed_out_after_ms"] = json!(u64::try_from(limit.as_millis()).unwrap_or(u64::MAX));
        return Err(ToolError::Timeout(v));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_confines_writes_and_reads_and_quotes_paths() {
        let p = seatbelt_profile(
            Path::new("/Users/me/work \"q\""),
            Some(Path::new("/Users/me")),
            false,
        )
        .unwrap();
        assert!(p.contains("(deny network*)"));
        assert!(p.contains(r#"(deny file-write* (require-not (subpath "/Users/me/work \"q\"")))"#));
        assert!(p.contains(r#"(deny file-read-data (subpath "/Users/me"))"#));
        // The workspace is readable again: it comes after the home rule.
        let deny = p.find("(deny file-read-data").unwrap();
        let allow = p.find("(allow file-read-data").unwrap();
        assert!(allow > deny);
        assert!(
            !seatbelt_profile(Path::new("/w"), None, true)
                .unwrap()
                .contains("network")
        );
        assert!(seatbelt_profile(Path::new("/w\nx"), None, false).is_err());
    }
}
