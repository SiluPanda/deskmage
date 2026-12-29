//! Runs a local model server (llama.cpp's `llama-server`) for as long as
//! it is needed: on a free loopback port, ready when its output says so,
//! and stopped, with everything it started, when dropped.
//!
//! Nothing here waits by the clock: output lines and the end of output
//! arrive as events, and the only timeout is the bound on how long loading
//! may take.
//!
//! What a server is asked says what is on the user's screen, so it answers
//! only to a key made up for this one run: loopback alone would leave it
//! open to every web page and every user of the machine.
//!
//! The server runs as a process tree: its own process group on Unix, a Job
//! Object on Windows (which also stops it if deskmage itself dies). Only
//! this handle reaps it, and only after stopping it, so what it stops can
//! never be another process that has taken its number since. On Unix a
//! process that must end at once stops the groups first ([`stop_all`]):
//! the terminal's Ctrl-C does not reach them.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deskmage_core::secret::Secret;
use process_wrap::std::{ChildWrapper, CommandWrap};
use regex::Regex;

/// How to start a model server.
#[derive(Clone, Debug)]
pub struct ServerSpec {
    pub program: PathBuf,
    /// Its arguments; `{port}` becomes the port chosen for it.
    pub args: Vec<String>,
    /// Its environment, besides PATH, HOME, TMPDIR and LANG (nothing else
    /// is passed on: no keys, no settings meant for another server).
    /// `{port}` is replaced here too, and `{key}` with the key made up for
    /// this run ([`ModelServer::key`]). Unlike its arguments, other users
    /// of the machine cannot read it.
    pub env: Vec<(String, String)>,
    /// A line of its output that says it is ready to answer.
    pub ready: Regex,
    /// The longest loading may take.
    pub start_timeout: Duration,
    /// Its OpenAI-compatible root after the host and port, e.g. `/v1`.
    pub api_path: String,
}

/// A computer sold with 8 GB has less than this, and one with 16 GB has more,
/// whatever its graphics chip keeps for itself.
const LITTLE_MEMORY: u64 = 12 << 30;

impl ServerSpec {
    /// llama.cpp's server for a vision model and its projector, on this
    /// machine only.
    pub fn llama_vision(program: PathBuf, model: &Path, projector: &Path) -> Self {
        // A screenshot is about a thousand tokens: room for it, without the
        // model's whole (huge) context in memory.
        let mut s = Self::llama(program, model, 8192);
        s.args
            .extend(["--mmproj".into(), projector.to_string_lossy().into_owned()]);
        s
    }

    /// llama.cpp's server for a text model that is sent `context` tokens
    /// at most (its answer included), on this machine only.
    pub fn llama_text(program: PathBuf, model: &Path, context: u32) -> Self {
        let mut s = Self::llama(program, model, context);
        // The model's own chat template, which is what turns thinking off.
        // The default in current builds; older ones need the flag.
        s.args.push("--jinja".into());
        s
    }

    /// What the server calls its model: without a name of its own, reports
    /// would show the file's path.
    pub fn named(mut self, name: &str) -> Self {
        self.args.extend(["--alias".into(), name.into()]);
        self
    }

    /// The model with what more training added to it, from a file made for
    /// exactly these weights.
    pub fn with_adapter(mut self, adapter: &Path) -> Self {
        self.args
            .extend(["--lora".into(), adapter.to_string_lossy().into_owned()]);
        self
    }

    /// The same, on a computer with this many bytes of memory, if that is
    /// known. By default the server keeps much of the model twice: as it is
    /// in the file, and once more in the order that the processor reads
    /// fastest. For our planner that is 1 GB. Without it, the processor reads
    /// about a quarter slower, which is still better than a computer that
    /// runs out of memory.
    pub fn for_memory(mut self, bytes: Option<u64>) -> Self {
        if bytes.is_some_and(|b| b < LITTLE_MEMORY) {
            // As a setting, not an argument: builds that don't know it start.
            self.env.push(("LLAMA_ARG_REPACK".into(), "0".into()));
        }
        self
    }

    /// Whether it has one ([`Self::with_adapter`]).
    pub(crate) fn has_add_on(&self) -> bool {
        self.args.iter().any(|a| a == "--lora")
    }

    fn llama(program: PathBuf, model: &Path, context: u32) -> Self {
        let args = [
            "--model",
            &model.to_string_lossy(),
            "--host",
            "127.0.0.1",
            "--port",
            "{port}",
            "--ctx-size",
            &context.to_string(),
            "--parallel",
            "1",
            "--no-webui",
        ];
        ServerSpec {
            program,
            args: args.map(String::from).into(),
            env: [
                ("LLAMA_API_KEY", "{key}"),
                // By default it keeps up to 8 GB of earlier prompts. Set
                // here, builds older than the setting ignore it.
                ("LLAMA_ARG_CACHE_RAM", "0"),
            ]
            .map(|(k, v)| (k.into(), v.into()))
            .into(),
            // Printed once the model is loaded (not "HTTP server is
            // listening", which comes before it).
            ready: Regex::new(r"model loaded|starting the main loop").expect("valid pattern"),
            start_timeout: Duration::from_secs(180),
            api_path: "/v1".into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("could not start {program}: {error}")]
    Spawn { program: String, error: String },
    #[error("no free port on this machine: {0}")]
    Port(String),
    #[error("no key for the model server: {0}")]
    Key(String),
    #[error("the model server stopped while starting ({status}); its last output:\n{output}")]
    Exited { status: String, output: String },
    #[error("the model server was not ready after {secs} s; its last output:\n{output}")]
    Timeout { secs: u64, output: String },
}

/// The most lines of a server's output kept, for errors.
const KEEP_LINES: usize = 40;
/// The longest line of its output kept: the rest of a longer one (a
/// progress bar redrawn without a line break, say) is skipped.
const MAX_LINE: usize = 4096;

/// The lines of `stream`, broken at LF or CR (blank ones skipped), each cut
/// to `max` bytes, to its end.
fn lines(stream: impl Read, max: usize, mut each: impl FnMut(String)) {
    let mut r = BufReader::new(stream);
    let mut line = Vec::new();
    let mut end = |line: &mut Vec<u8>| {
        let text = String::from_utf8_lossy(line).trim_end().to_string();
        line.clear();
        if !text.is_empty() {
            each(text);
        }
    };
    loop {
        let buf = match r.fill_buf() {
            Ok([]) => break,
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let n = buf.len();
        for &b in buf {
            match b {
                b'\n' | b'\r' => end(&mut line),
                _ if line.len() < max => line.push(b),
                _ => {}
            }
        }
        r.consume(n);
    }
    end(&mut line);
}

enum Event {
    Line(String),
    /// One of its output streams ended.
    Closed,
}

/// A running model server. Dropping it stops the server and anything the
/// server started (its process group, or its Job Object).
pub struct ModelServer {
    pid: u32,
    port: u16,
    url: String,
    key: Secret,
    output: Arc<Mutex<VecDeque<String>>>,
    child: Box<dyn ChildWrapper>,
}

/// The servers running: each one's process group (led by the server),
/// from its start until it is stopped, unreaped all that time, so a number
/// here is never another process's. Closed by [`stop_all`].
static RUNNING: Mutex<Running> = Mutex::new(Running {
    groups: Vec::new(),
    closed: false,
});

struct Running {
    groups: Vec<u32>,
    /// The process is ending: no server starts.
    closed: bool,
}

/// Stop every model server this process has running, and all they
/// started, now, without waiting, and start no more: for a process about
/// to exit without dropping them (a second Ctrl-C). On Windows their Job
/// Objects do it as the process exits.
pub fn stop_all() {
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    running.closed = true;
    #[cfg(unix)]
    for &pid in &running.groups {
        if let Some(group) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
    }
}

/// Whether `program`, a llama-server, finds a graphics card that it can use.
/// Blocking, for a moment.
pub fn has_card(program: &Path) -> bool {
    let mut cmd = Command::new(program);
    cmd.arg("--list-devices")
        .env_clear()
        .envs(passed_env())
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW
        cmd.creation_flags(0x0800_0000);
    }
    cmd.output()
        .is_ok_and(|out| lists_a_card(&String::from_utf8_lossy(&out.stdout)))
}

/// Of "Available devices:" and a line for each, or "(none)".
fn lists_a_card(said: &str) -> bool {
    let mut lines = said
        .lines()
        .skip_while(|l| !l.starts_with("Available devices"));
    let devices = lines.by_ref().skip(1).map(str::trim);
    devices.filter(|l| !l.is_empty()).any(|l| l != "(none)")
}

impl ModelServer {
    /// Start the server and wait until it says it is ready. Blocking: call
    /// it before the async runtime, or from `spawn_blocking`.
    pub fn start(spec: &ServerSpec) -> Result<Self, ServerError> {
        let port = free_port()?;
        let key = fresh_key()?;
        let fill = |s: &str| s.replace("{port}", &port.to_string());
        let mut cmd = Command::new(&spec.program);
        cmd.args(spec.args.iter().map(|a| fill(a)))
            .env_clear()
            .envs(passed_env())
            .envs(
                spec.env
                    .iter()
                    .map(|(k, v)| (k.clone(), fill(v).replace("{key}", key.expose()))),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Its own group (or job): the terminal's Ctrl-C does not reach it
        // (it is stopped in order, by this handle), and stopping the group
        // stops whatever it started.
        let mut wrap = CommandWrap::from(cmd);
        #[cfg(unix)]
        wrap.wrap(process_wrap::std::ProcessGroup::leader());
        #[cfg(windows)]
        {
            // CREATE_NEW_PROCESS_GROUP (no console Ctrl-C) | CREATE_NO_WINDOW.
            const FLAGS: u32 = 0x0000_0200 | 0x0800_0000;
            wrap.wrap(process_wrap::std::CreationFlags(FLAGS))
                // The job is closed, killing all of it, even if we crash.
                .wrap(process_wrap::std::KillOnDrop)
                .wrap(process_wrap::std::JobObject);
        }
        // Started and listed under the lock `stop_all` takes: a process
        // that ends at any moment stops it.
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        let spawned = if running.closed {
            Err("this process is ending".to_string())
        } else {
            wrap.spawn().map_err(|e| e.to_string())
        };
        let mut child = spawned.map_err(|error| ServerError::Spawn {
            program: spec.program.display().to_string(),
            error,
        })?;
        let pid = child.id();
        running.groups.push(pid);
        drop(running);
        let output = Arc::new(Mutex::new(VecDeque::new()));
        let (tx, rx) = mpsc::channel();
        let streams: [Option<Box<dyn Read + Send>>; 2] = [
            child
                .stdout()
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
            child
                .stderr()
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        ];
        for stream in streams.into_iter().flatten() {
            let (tx, output) = (tx.clone(), output.clone());
            // Read to the end, ready or not: a server whose output nobody
            // reads stalls once the pipe is full.
            std::thread::spawn(move || {
                lines(stream, MAX_LINE, |line| {
                    keep(&output, line.clone());
                    let _ = tx.send(Event::Line(line));
                });
                let _ = tx.send(Event::Closed);
            });
        }
        drop(tx);
        let mut server = ModelServer {
            pid,
            port,
            url: format!("http://127.0.0.1:{port}{}", spec.api_path),
            key,
            output,
            child,
        };
        let deadline = Instant::now() + spec.start_timeout;
        let mut closed = 0;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Event::Line(l)) if spec.ready.is_match(&l) => return Ok(server),
                Ok(Event::Line(_)) => {}
                Ok(Event::Closed) => {
                    closed += 1;
                    if closed < 2 {
                        continue;
                    }
                    // All its output has ended, so it can never say it is
                    // ready: it has exited, or is exiting (a process that
                    // has begun to exit keeps its exit status, stopped or
                    // not). Stopped, and its status read.
                    let status = server.stop();
                    return Err(ServerError::Exited {
                        status,
                        output: server.recent_output().join("\n"),
                    });
                }
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                    return Err(ServerError::Timeout {
                        secs: spec.start_timeout.as_secs(),
                        output: server.recent_output().join("\n"),
                    });
                }
            }
        }
    }

    /// The OpenAI-compatible root, e.g. `http://127.0.0.1:52011/v1`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// What it was given for `{key}`: to be sent with every request.
    pub fn key(&self) -> &Secret {
        &self.key
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Its last lines of output, oldest first.
    pub fn recent_output(&self) -> Vec<String> {
        self.output
            .lock()
            .map(|o| o.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Stop it and everything it started, then reap it (no zombie is left
    /// behind), and say how it ended.
    fn stop(&mut self) -> String {
        // Out of the list before it is reaped (and its number freed).
        RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .groups
            .retain(|&p| p != self.pid);
        let _ = self.child.start_kill();
        match self.child.wait() {
            Ok(s) => s.to_string(),
            Err(e) => e.to_string(),
        }
    }
}

impl Drop for ModelServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn keep(output: &Mutex<VecDeque<String>>, line: String) {
    if let Ok(mut o) = output.lock() {
        if o.len() == KEEP_LINES {
            o.pop_front();
        }
        o.push_back(line);
    }
}

/// A port nothing listens on now. (Another program could take it before
/// the server does; the server then fails to start, and says why.)
fn free_port() -> Result<u16, ServerError> {
    let l = std::net::TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| ServerError::Port(e.to_string()))?;
    l.local_addr()
        .map(|a| a.port())
        .map_err(|e| ServerError::Port(e.to_string()))
}

/// A key nobody can guess.
fn fresh_key() -> Result<Secret, ServerError> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| ServerError::Key(e.to_string()))?;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    Secret::new(hex).ok_or_else(|| ServerError::Key("it is empty".into()))
}

/// The environment a server gets from ours.
fn passed_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = PASSED_ENV
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    env.push((
        "PATH".into(),
        std::env::var("PATH").unwrap_or_else(|_| DEFAULT_PATH.into()),
    ));
    env
}

/// What a server is given from our environment, besides PATH: its home
/// and temporary folders and the language (and on Windows `SystemRoot`,
/// without which its network stack does not start).
pub const PASSED_ENV: &[&str] = if cfg!(windows) {
    &["SystemRoot", "USERPROFILE", "TEMP", "TMP", "LANG"]
} else {
    &["HOME", "TMPDIR", "LANG"]
};

const DEFAULT_PATH: &str = if cfg!(windows) {
    r"C:\Windows\System32;C:\Windows"
} else {
    "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin"
};

/// `name` (`name.exe` on Windows) on PATH, or in the usual Homebrew
/// places, if it is there.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let extra: &[&str] = if cfg!(windows) {
        &[]
    } else {
        &["/opt/homebrew/bin", "/usr/local/bin"]
    };
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&path)
        .chain(extra.iter().map(PathBuf::from))
        .map(|d| d.join(&file))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8], max: usize) -> Vec<String> {
        let mut out = Vec::new();
        lines(bytes, max, |l| out.push(l));
        out
    }

    #[test]
    fn a_card_is_listed_or_there_is_none() {
        let card = "Available devices:\n  Vulkan0: Tesla T4 (15606 MiB, 11550 MiB free)\n";
        assert!(lists_a_card(card));
        assert!(lists_a_card(&format!("load: a line before\n{card}")));
        for none in [
            "Available devices:\n  (none)\n",
            "Available devices:\n",
            "",
            "error",
        ] {
            assert!(!lists_a_card(none), "{none}");
        }
        assert!(!has_card(Path::new("/no/such/llama-server")));
    }

    #[test]
    fn only_a_computer_with_little_memory_keeps_the_model_once() {
        let setting = |bytes| {
            ServerSpec::llama_text("llama-server".into(), Path::new("m.gguf"), 16_384)
                .for_memory(bytes)
                .env
                .into_iter()
                .find(|(k, _)| k == "LLAMA_ARG_REPACK")
                .map(|(_, v)| v)
        };
        // 8 GB, of which Linux and Windows show a little less.
        assert_eq!(setting(Some(8_201_000_000)).as_deref(), Some("0"));
        assert_eq!(setting(Some(LITTLE_MEMORY - 1)).as_deref(), Some("0"));
        assert_eq!(setting(Some(LITTLE_MEMORY)), None);
        // 16 GB, of which a graphics chip has 2.
        assert_eq!(setting(Some(14_900_000_000)), None);
        assert_eq!(setting(None), None);
    }

    #[test]
    fn output_lines_end_at_any_break_and_never_grow_past_the_cap() {
        assert_eq!(read(b"a\nb\r\nc\rd", 100), ["a", "b", "c", "d"]);
        assert_eq!(read(b"\n\n  \nready  \n", 100), ["ready"]);
        // A progress bar redrawn without a line break, then the line the
        // start waits for.
        let mut out = "#".repeat(10 * MAX_LINE).into_bytes();
        out.extend_from_slice(b"\rmodel loaded\n");
        let got = read(&out, MAX_LINE);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].len(), MAX_LINE);
        assert_eq!(got[1], "model loaded");
        // Split anywhere by the reader's buffer: the same lines.
        let mut long = vec![b'z'; 20_000];
        long.push(b'\n');
        long.extend_from_slice(b"tail");
        assert_eq!(read(&long, 100), ["z".repeat(100), "tail".into()]);
    }
}
