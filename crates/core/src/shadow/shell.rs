//! Shell commands in the workspace, under the operating system's sandbox.
//!
//! * **macOS**: a seatbelt profile (`sandbox-exec`).
//! * **Linux**: bubblewrap (`bwrap`, user namespaces), when it is installed
//!   and works on this kernel. The doctor also reports whether the kernel
//!   has Landlock.
//! * **Windows**: no sandbox yet (AppContainer is future work): the result
//!   says `"sandboxed": false`.
//!
//! Sandboxed, a command gets:
//!
//! * no network, unless the call asked for it;
//! * no writes outside the workspace (and `/dev/null` and the like);
//! * nothing under the home folder can be read, except the workspace.
//!
//! Every shell command is Red in the firewall either way, so the user
//! confirms each one. It gets a clean environment (no API keys from
//! opendive's own), the workspace as its home and current folder, and a
//! temporary folder inside the reserved `.opendive/` one. It runs as a
//! process tree (a process group on Unix, a Job Object on Windows): a
//! command that outlives its time limit, or whose step is cancelled, is
//! stopped with everything it started.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};

use super::{MAX_SHELL_OUTPUT, ToolError};
use crate::firewall::redact_secrets;

/// How shell commands are confined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sandbox {
    /// macOS seatbelt, through this `sandbox-exec`.
    Seatbelt(PathBuf),
    /// Linux bubblewrap, through this `bwrap`.
    Bubblewrap(PathBuf),
    /// No sandbox on this system.
    Unsandboxed,
}

impl Sandbox {
    /// The best this system offers.
    pub fn detect() -> Sandbox {
        #[cfg(target_os = "macos")]
        {
            let exe = Path::new("/usr/bin/sandbox-exec");
            if exe.is_file() {
                return Sandbox::Seatbelt(exe.to_path_buf());
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(exe) = ["/usr/bin/bwrap", "/usr/local/bin/bwrap", "/bin/bwrap"]
            .iter()
            .map(Path::new)
            .find(|p| p.is_file())
            && bwrap_works(exe)
        {
            return Sandbox::Bubblewrap(exe.to_path_buf());
        }
        Sandbox::Unsandboxed
    }

    pub fn is_sandboxed(&self) -> bool {
        !matches!(self, Sandbox::Unsandboxed)
    }

    /// What confines commands, for messages.
    pub fn describe(&self) -> &'static str {
        match self {
            Sandbox::Seatbelt(_) => "the macOS sandbox",
            Sandbox::Bubblewrap(_) => "bubblewrap",
            Sandbox::Unsandboxed => "nothing",
        }
    }
}

/// Whether `bwrap` can make its namespaces here: some kernels and
/// distributions restrict unprivileged user namespaces, and a sandbox that
/// cannot start is no sandbox.
#[cfg(target_os = "linux")]
fn bwrap_works(exe: &Path) -> bool {
    std::process::Command::new(exe)
        .args([
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--unshare-net",
            "/bin/true",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Whether the kernel's security modules include Landlock, from
/// `/sys/kernel/security/lsm` (a comma-separated list).
pub fn lsm_has_landlock(lsm: &str) -> bool {
    lsm.trim().split(',').any(|m| m.trim() == "landlock")
}

/// Whether this Linux kernel has Landlock enabled (`None` elsewhere, or
/// when the list cannot be read).
pub fn landlock_available() -> Option<bool> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    std::fs::read_to_string("/sys/kernel/security/lsm")
        .ok()
        .map(|s| lsm_has_landlock(&s))
}

/// Bubblewrap's arguments for a command in `root`. Later mounts cover
/// earlier ones: the whole system read-only, a private `/tmp` and `/dev`, an
/// empty home (when one is given and the workspace is inside it, not the
/// other way round), then the workspace, writable; then the empty home is
/// made read-only, so a write there fails as it does on macOS instead of
/// vanishing with the sandbox.
pub(crate) fn bwrap_args(root: &Path, home: Option<&Path>, network: bool) -> Vec<OsString> {
    let mut a: Vec<OsString> = [
        "--die-with-parent",
        "--new-session",
        "--unshare-pid",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--tmpfs",
        "/tmp",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    let hidden = home.filter(|h| !h.starts_with(root));
    if let Some(home) = hidden {
        a.push("--tmpfs".into());
        a.push(home.into());
    }
    a.push("--bind".into());
    a.push(root.into());
    a.push(root.into());
    if let Some(home) = hidden {
        a.push("--remount-ro".into());
        a.push(home.into());
    }
    if !network {
        a.push("--unshare-net".into());
    }
    a.push("--chdir".into());
    a.push(root.into());
    a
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

/// The command as this OS's shell runs it, outside any sandbox.
#[cfg(not(windows))]
fn bare_shell(command: &str) -> tokio::process::Command {
    let mut c = tokio::process::Command::new("/bin/sh");
    c.arg("-c").arg(command);
    c
}

/// The command as `cmd.exe` runs it: `/S /C "…"` keeps the text exactly as
/// written (cmd strips only the outer quotes).
#[cfg(windows)]
fn bare_shell(command: &str) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(system_root().join("System32").join("cmd.exe"));
    c.args(["/D", "/S", "/C"]).raw_arg(format!("\"{command}\""));
    c
}

#[cfg(windows)]
fn system_root() -> PathBuf {
    std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
}

/// The clean environment a command gets: the system's programs, the
/// workspace as home, and its own temporary folder.
fn clean_env(root: &Path, tmp: &Path) -> Vec<(OsString, OsString)> {
    #[cfg(not(windows))]
    {
        vec![
            (
                "PATH".into(),
                "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin".into(),
            ),
            ("HOME".into(), root.into()),
            ("TMPDIR".into(), tmp.into()),
            ("LANG".into(), "en_US.UTF-8".into()),
        ]
    }
    #[cfg(windows)]
    {
        let sys = system_root();
        let path = [
            sys.join("System32"),
            sys.clone(),
            sys.join("System32").join("Wbem"),
            sys.join("System32").join("WindowsPowerShell").join("v1.0"),
        ];
        let path = std::env::join_paths(path).unwrap_or_default();
        vec![
            ("PATH".into(), path),
            ("SystemRoot".into(), sys.clone().into()),
            ("windir".into(), sys.clone().into()),
            (
                "ComSpec".into(),
                sys.join("System32").join("cmd.exe").into(),
            ),
            (
                "PATHEXT".into(),
                ".COM;.EXE;.BAT;.CMD;.VBS;.VBE;.JS;.JSE;.WSF;.WSH;.MSC".into(),
            ),
            ("USERPROFILE".into(), root.into()),
            ("HOME".into(), root.into()),
            ("TEMP".into(), tmp.into()),
            ("TMP".into(), tmp.into()),
        ]
    }
}

/// A running command's process tree: stopped (all of it) if it is dropped
/// before it ends, as when its step is cancelled.
struct Tree {
    child: Box<dyn ChildWrapper>,
    ended: bool,
}

impl Drop for Tree {
    fn drop(&mut self) {
        if !self.ended {
            let _ = self.child.start_kill();
        }
    }
}

/// Run `command` with this OS's shell in `root`.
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
                .args(["/bin/sh", "-c"])
                .arg(command);
            c
        }
        Sandbox::Bubblewrap(exe) => {
            let mut c = tokio::process::Command::new(exe);
            c.args(bwrap_args(root, home, network))
                .args(["/bin/sh", "-c"])
                .arg(command);
            c
        }
        Sandbox::Unsandboxed => bare_shell(command),
    };
    cmd.current_dir(root)
        .env_clear()
        .envs(clean_env(root, &tmp))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut wrap = CommandWrap::from(cmd);
    wrap.wrap(KillOnDrop);
    #[cfg(unix)]
    wrap.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(windows)]
    wrap.wrap(process_wrap::tokio::JobObject);
    let started = Instant::now();
    let mut tree = Tree {
        child: wrap
            .spawn()
            .map_err(|e| ToolError::Shell(format!("could not start the shell: {e}")))?,
        ended: false,
    };
    let out = tokio::spawn(drain(
        tree.child.stdout().take().expect("stdout is piped"),
        MAX_SHELL_OUTPUT,
    ));
    let err = tokio::spawn(drain(
        tree.child.stderr().take().expect("stderr is piped"),
        MAX_SHELL_OUTPUT,
    ));
    let waited = tokio::time::timeout(limit, tree.child.wait()).await;
    let (status, timed_out) = match waited {
        Ok(s) => (
            s.map_err(|e| ToolError::Shell(format!("waiting for the shell: {e}")))?,
            false,
        ),
        Err(_) => {
            // The command and everything it started.
            let _ = tree.child.start_kill();
            let s = tree
                .child
                .wait()
                .await
                .map_err(|e| ToolError::Shell(format!("waiting for the shell: {e}")))?;
            (s, true)
        }
    };
    // Nothing it started outlives it: a background process would also keep
    // its output open, and the reads below would wait for it.
    let _ = tree.child.start_kill();
    tree.ended = true;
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

    #[test]
    fn bubblewrap_hides_home_then_shows_the_workspace_and_cuts_the_network() {
        let a: Vec<String> = bwrap_args(
            Path::new("/home/me/work"),
            Some(Path::new("/home/me")),
            false,
        )
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
        let at = |w: &[&str]| {
            a.windows(w.len())
                .position(|x| x == w)
                .unwrap_or_else(|| panic!("{w:?} in {a:?}"))
        };
        let system = at(&["--ro-bind", "/", "/"]);
        let home = at(&["--tmpfs", "/home/me"]);
        let work = at(&["--bind", "/home/me/work", "/home/me/work"]);
        let sealed = at(&["--remount-ro", "/home/me"]);
        // Later mounts cover earlier ones; the home is sealed last.
        assert!(system < home && home < work && work < sealed, "{a:?}");
        at(&["--unshare-net"]);
        at(&["--die-with-parent"]);
        at(&["--new-session"]);
        assert_eq!(&a[a.len() - 2..], ["--chdir", "/home/me/work"]);
        let open = bwrap_args(Path::new("/w"), None, true);
        assert!(!open.iter().any(|s| s == "--unshare-net"));
        assert_eq!(
            open.iter().filter(|s| *s == "--tmpfs").count(),
            1,
            "only /tmp"
        );
        // A workspace that holds the home folder is not hidden by it.
        let wide = bwrap_args(Path::new("/home"), Some(Path::new("/home/me")), false);
        assert!(!wide.iter().any(|s| s == "/home/me"), "{wide:?}");
    }

    #[test]
    fn landlock_is_read_from_the_kernels_module_list() {
        assert!(lsm_has_landlock(
            "lockdown,capability,landlock,yama,apparmor\n"
        ));
        assert!(!lsm_has_landlock("capability,yama,apparmor"));
        assert!(!lsm_has_landlock("landlockx"));
        assert!(!lsm_has_landlock(""));
    }
}
