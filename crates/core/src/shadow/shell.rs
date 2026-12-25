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
//! * nothing under the home folder can be read, except the workspace;
//! * nothing of deskmage's own in the workspace (`.deskmage/`: undo
//!   copies, the trash) can be read or changed, but for the command's own
//!   temporary folder there;
//! * no service outside the sandbox that would act for it. On macOS the
//!   profile is closed by default: of the system's services only the
//!   directory (user and group names) answers, so not LaunchServices
//!   (`open`), Apple events (`osascript`), the preferences daemon
//!   (`defaults write`), the keychain, the pasteboard, the screen, audio
//!   or Spotlight, which would otherwise act with deskmage's own
//!   permissions. On Linux the session's runtime folder (D-Bus, the
//!   systemd user manager, keyring and agent sockets) and the system bus
//!   are hidden.
//!
//! Every shell command is Red in the firewall either way, so the user
//! confirms each one. It gets a clean environment (no API keys from
//! deskmage's own), the workspace as its home and current folder, and a
//! temporary folder inside the reserved `.deskmage/` one. It runs as a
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
use tokio_util::sync::CancellationToken;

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
        if let Some(exe) = bwrap()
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

/// Linux's `bwrap`, if it is installed, whether it works here or not.
pub fn bwrap() -> Option<&'static Path> {
    ["/usr/bin/bwrap", "/usr/local/bin/bwrap", "/bin/bwrap"]
        .into_iter()
        .map(Path::new)
        .find(|p| p.is_file())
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
/// earlier ones; a mount's source is always the real folder, not what an
/// earlier mount put there, so a workspace under `/tmp` is found under
/// the private `/tmp`. In order: the whole system read-only, a private
/// `/tmp` and `/dev`, an empty home (when one is given and the workspace
/// is inside it, not the other way round), then the workspace, writable;
/// deskmage's own folder in it emptied but for the command's temporary
/// folder; each of `private` (the session's runtime folder, the system
/// bus) emptied; then the empty folders are made read-only, so a write
/// there fails as it does on macOS instead of vanishing with the sandbox.
pub(crate) fn bwrap_args(
    root: &Path,
    home: Option<&Path>,
    network: bool,
    private: &[PathBuf],
) -> Vec<OsString> {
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
    let mut sealed: Vec<PathBuf> = Vec::new();
    let hidden = home.filter(|h| !h.starts_with(root));
    if let Some(home) = hidden {
        a.push("--tmpfs".into());
        a.push(home.into());
        sealed.push(home.to_path_buf());
    }
    a.push("--bind".into());
    a.push(root.into());
    a.push(root.into());
    let own = root.join(super::paths::RESERVED);
    let tmp = own.join("tmp");
    a.push("--tmpfs".into());
    a.push(own.clone().into());
    a.push("--bind".into());
    a.push(tmp.clone().into());
    a.push(tmp.into());
    sealed.push(own);
    for p in private {
        a.push("--tmpfs".into());
        a.push(p.into());
        sealed.push(p.clone());
    }
    for p in sealed {
        a.push("--remount-ro".into());
        a.push(p.into());
    }
    if !network {
        a.push("--unshare-net".into());
    }
    a.push("--chdir".into());
    a.push(root.into());
    a
}

/// The folders of this system that a sandboxed command must not reach
/// through the files in them (sockets to services that would act for
/// it): the session's runtime folder (`/run/user/<uid>`, or
/// `XDG_RUNTIME_DIR`), and the system bus's (`/run/dbus`). Only those
/// that exist: bubblewrap cannot make a folder in the read-only system.
#[cfg(target_os = "linux")]
pub(crate) fn private_runtime_dirs(root: &Path) -> Vec<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(me) = std::fs::metadata("/proc/self") {
        dirs.push(PathBuf::from(format!("/run/user/{}", me.uid())));
    }
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR") {
        dirs.push(PathBuf::from(d));
    }
    dirs.push(PathBuf::from("/run/dbus"));
    let mut out: Vec<PathBuf> = Vec::new();
    for d in dirs {
        // Never one that holds the workspace (it would be hidden).
        if d.is_absolute() && d.is_dir() && !root.starts_with(&d) && !out.contains(&d) {
            out.push(d);
        }
    }
    out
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

/// The system services a command may look up: user and group names
/// (`id`, `whoami`, `git`). Every other service acts outside the sandbox
/// for whoever asks, with deskmage's own permissions.
const MACH_SERVICES: &[&str] = &[
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.system.opendirectoryd.membership",
];

/// With the network: name lookups (mDNSResponder) and certificate checks
/// (trustd, which reads no keychain).
const NETWORK_MACH_SERVICES: &[&str] = &["com.apple.dnssd.service", "com.apple.trustd.agent"];

/// The seatbelt profile for a command in `root`. It denies by default and
/// allows what a shell's tools need; later rules win.
pub(crate) fn seatbelt_profile(
    root: &Path,
    home: Option<&Path>,
    network: bool,
) -> Result<String, ToolError> {
    let own = root.join(super::paths::RESERVED);
    let tmp = literal(&own.join("tmp"))?;
    let own = literal(&own)?;
    let root = literal(root)?;
    let services = |names: &[&str]| {
        names
            .iter()
            .map(|n| format!(" (global-name \"{n}\")"))
            .collect::<String>()
    };
    let mut p = String::from(
        "(version 1)\n\
         (deny default)\n\
         ; The shell and what it starts: they signal and inspect only each other.\n\
         (allow process-fork)\n\
         (allow process-exec*)\n\
         (allow signal (target same-sandbox))\n\
         (allow process-info* (target same-sandbox))\n\
         (allow sysctl-read)\n\
         (allow ipc-posix*)\n",
    );
    p.push_str(&format!("(allow mach-lookup{})\n", services(MACH_SERVICES)));
    p.push_str("; The system can be read.\n(allow file-read* file-map-executable)\n");
    if let Some(home) = home {
        let home = literal(home)?;
        p.push_str(&format!(
            "; The home folder cannot, but for its folders' names and sizes.\n\
             (deny file-read* file-map-executable (subpath {home}))\n\
             (allow file-read-metadata (subpath {home}))\n"
        ));
    }
    p.push_str(&format!(
        "; The workspace is the command's, sockets included.\n\
         (allow file-read* file-map-executable file-write* file-ioctl \
         network-bind network-outbound network-inbound (subpath {root}))\n\
         ; But deskmage's own records in it (undo copies, the trash) are not.\n\
         (deny file-read* file-map-executable file-write* file-ioctl \
         network-bind network-outbound network-inbound (subpath {own}))\n\
         (allow file-read-metadata (subpath {own}))\n\
         ; Its temporary folder there is.\n\
         (allow file-read* file-map-executable file-write* file-ioctl \
         network-bind network-outbound network-inbound (subpath {tmp}))\n\
         (allow file-read* file-write-data file-ioctl (literal \"/dev/null\") \
         (literal \"/dev/zero\") (literal \"/dev/stdout\") (literal \"/dev/stderr\") \
         (subpath \"/dev/fd\"))\n"
    ));
    if network {
        p.push_str(&format!(
            "; The network: addresses, and names looked up; no other local socket.\n\
             (allow network-outbound (remote ip))\n\
             (allow network-inbound network-bind (local ip))\n\
             (allow system-socket)\n\
             (allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\n\
             (allow mach-lookup{})\n",
            services(NETWORK_MACH_SERVICES)
        ));
    }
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

/// Run `command` with this OS's shell in `root`, for at most `limit`, or
/// until `stop` is cancelled.
pub(crate) async fn run(
    sandbox: &Sandbox,
    root: &Path,
    home: Option<&Path>,
    command: &str,
    network: bool,
    limit: Duration,
    stop: &CancellationToken,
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
            #[cfg(target_os = "linux")]
            let private = private_runtime_dirs(root);
            #[cfg(not(target_os = "linux"))]
            let private: Vec<PathBuf> = Vec::new();
            let mut c = tokio::process::Command::new(exe);
            c.args(bwrap_args(root, home, network, &private))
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
    let waited = tokio::select! {
        biased;
        () = stop.cancelled() => None,
        w = tokio::time::timeout(limit, tree.child.wait()) => Some(w),
    };
    let Some(waited) = waited else {
        // Stopped: the command and everything it started are killed, and
        // the command reaped, before the step reports. Its output is not
        // waited for (a process that left the group could hold it open).
        let _ = tree.child.start_kill();
        let _ = tree.child.wait().await;
        tree.ended = true;
        out.abort();
        err.abort();
        return Err(ToolError::Cancelled);
    };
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

    /// (Unix paths: the sandboxes are Unix's.)
    #[cfg(unix)]
    #[test]
    fn the_profile_is_closed_by_default_and_quotes_paths() {
        let p = seatbelt_profile(
            Path::new("/Users/me/work \"q\""),
            Some(Path::new("/Users/me")),
            false,
        )
        .unwrap();
        // Nothing is allowed that is not named.
        assert!(p.starts_with("(version 1)\n(deny default)\n"), "{p}");
        assert!(!p.contains("(allow default)"));
        let at = |rule: &str| p.find(rule).unwrap_or_else(|| panic!("{rule} in\n{p}"));
        // The home folder cannot be read; the workspace in it can, and is
        // the only place written; deskmage's own folder in it is neither,
        // but for its temporary folder. Later rules win.
        let home = at(r#"(deny file-read* file-map-executable (subpath "/Users/me"))"#);
        let work = at(r#"network-inbound (subpath "/Users/me/work \"q\""))"#);
        let own = at(r#"network-inbound (subpath "/Users/me/work \"q\"/.deskmage"))"#);
        let tmp = at(r#"network-inbound (subpath "/Users/me/work \"q\"/.deskmage/tmp"))"#);
        assert!(home < work && work < own && own < tmp, "{p}");
        assert!(p[own..].starts_with("network-inbound"));
        assert!(p[..own].ends_with("(deny file-read* file-map-executable file-write* file-ioctl network-bind network-outbound "));
        // No network; of the system's services, only the directory.
        assert!(!p.contains("(remote ip)") && !p.contains("system-socket"));
        let looked_up: Vec<&str> = p
            .match_indices("(global-name \"")
            .map(|(i, m)| {
                let rest = &p[i + m.len()..];
                &rest[..rest.find('"').unwrap()]
            })
            .collect();
        assert_eq!(looked_up, MACH_SERVICES);
        let open = seatbelt_profile(Path::new("/w"), None, true).unwrap();
        assert!(open.contains("(allow network-outbound (remote ip))"));
        assert!(open.contains("(global-name \"com.apple.dnssd.service\")"));
        assert!(
            !open.contains("(allow network-outbound)\n"),
            "only addresses"
        );
        assert!(seatbelt_profile(Path::new("/w\nx"), None, false).is_err());
    }

    /// The profile compiles, and confines, under this Mac's own sandbox.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_profile_compiles_here() {
        for network in [false, true] {
            let p = seatbelt_profile(
                Path::new("/private/tmp/w"),
                Some(Path::new("/Users/x")),
                network,
            )
            .unwrap();
            let out = std::process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", &p, "/usr/bin/true"])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}\n{p}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn bubblewrap_hides_home_then_shows_the_workspace_and_cuts_the_network() {
        let runtime = PathBuf::from("/run/user/1000");
        let a: Vec<String> = bwrap_args(
            Path::new("/home/me/work"),
            Some(Path::new("/home/me")),
            false,
            std::slice::from_ref(&runtime),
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
        let tmp = at(&["--tmpfs", "/tmp"]);
        let home = at(&["--tmpfs", "/home/me"]);
        let work = at(&["--bind", "/home/me/work", "/home/me/work"]);
        let own = at(&["--tmpfs", "/home/me/work/.deskmage"]);
        let scratch = at(&[
            "--bind",
            "/home/me/work/.deskmage/tmp",
            "/home/me/work/.deskmage/tmp",
        ]);
        let run = at(&["--tmpfs", "/run/user/1000"]);
        let sealed = [
            at(&["--remount-ro", "/home/me"]),
            at(&["--remount-ro", "/home/me/work/.deskmage"]),
            at(&["--remount-ro", "/run/user/1000"]),
        ];
        // Later mounts cover earlier ones (a bind's source is always the
        // real folder: the private /tmp does not hide a workspace in
        // /tmp); the emptied folders are sealed last.
        assert!(
            system < tmp && tmp < home && home < work && work < own && own < scratch,
            "{a:?}"
        );
        assert!(scratch < run && sealed.iter().all(|s| *s > run), "{a:?}");
        at(&["--unshare-net"]);
        at(&["--die-with-parent"]);
        at(&["--new-session"]);
        assert_eq!(&a[a.len() - 2..], ["--chdir", "/home/me/work"]);
        let open = bwrap_args(Path::new("/w"), None, true, &[]);
        assert!(!open.iter().any(|s| s == "--unshare-net"));
        assert_eq!(
            open.iter().filter(|s| *s == "--tmpfs").count(),
            2,
            "only /tmp and /w/.deskmage"
        );
        // A workspace that holds the home folder is not hidden by it.
        let wide = bwrap_args(Path::new("/home"), Some(Path::new("/home/me")), false, &[]);
        assert!(!wide.iter().any(|s| s == "/home/me"), "{wide:?}");
    }

    /// The runtime folders hidden are those that exist, and never one
    /// that holds the workspace.
    #[cfg(target_os = "linux")]
    #[test]
    fn runtime_folders_are_hidden_when_they_exist() {
        let dirs = private_runtime_dirs(Path::new("/srv/work"));
        assert!(dirs.iter().all(|d| d.is_dir()), "{dirs:?}");
        if Path::new("/run/dbus").is_dir() {
            assert!(dirs.contains(&PathBuf::from("/run/dbus")), "{dirs:?}");
            assert!(
                !private_runtime_dirs(Path::new("/run/dbus/work"))
                    .contains(&PathBuf::from("/run/dbus"))
            );
        }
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
