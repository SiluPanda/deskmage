//! Runs a local model server (llama.cpp's `llama-server`) for as long as
//! it is needed: on a free loopback port, ready when its output says so,
//! and stopped, with everything it started, when dropped.
//!
//! Nothing here waits by the clock: output lines and the exit arrive as
//! events, and the only timeout is the bound on how long loading may take.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use regex::Regex;

/// How to start a model server.
#[derive(Clone, Debug)]
pub struct ServerSpec {
    pub program: PathBuf,
    /// Its arguments; `{port}` becomes the port chosen for it.
    pub args: Vec<String>,
    /// Its environment, besides PATH, HOME, TMPDIR and LANG (nothing else
    /// is passed on: no keys, no settings meant for another server).
    /// `{port}` is replaced here too.
    pub env: Vec<(String, String)>,
    /// A line of its output that says it is ready to answer.
    pub ready: Regex,
    /// The longest loading may take.
    pub start_timeout: Duration,
    /// Its OpenAI-compatible root after the host and port, e.g. `/v1`.
    pub api_path: String,
}

impl ServerSpec {
    /// llama.cpp's server, for a vision model and its projector, on this
    /// machine only.
    pub fn llama_server(program: PathBuf, model: &Path, projector: &Path) -> Self {
        let path = |p: &Path| p.to_string_lossy().into_owned();
        let args = [
            "--model".to_string(),
            path(model),
            "--mmproj".into(),
            path(projector),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            "{port}".into(),
            // A screenshot is about a thousand tokens: room for it, without
            // the model's whole (huge) context in memory.
            "--ctx-size".into(),
            "8192".into(),
            "--parallel".into(),
            "1".into(),
            "--no-webui".into(),
        ];
        ServerSpec {
            program,
            args: args.into(),
            env: Vec::new(),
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
    #[error("the model server stopped while starting ({status}); its last output:\n{output}")]
    Exited { status: String, output: String },
    #[error("the model server was not ready after {secs} s; its last output:\n{output}")]
    Timeout { secs: u64, output: String },
}

/// The most lines of a server's output kept, for errors.
const KEEP_LINES: usize = 40;

enum Event {
    Line(String),
    /// One of its output streams ended.
    Closed,
    Exited(String),
}

/// A running model server. Dropping it stops the server and anything the
/// server started (its process group).
pub struct ModelServer {
    pid: u32,
    port: u16,
    url: String,
    output: Arc<Mutex<VecDeque<String>>>,
    waiter: Option<JoinHandle<()>>,
}

impl ModelServer {
    /// Start the server and wait until it says it is ready. Blocking: call
    /// it before the async runtime, or from `spawn_blocking`.
    pub fn start(spec: &ServerSpec) -> Result<Self, ServerError> {
        let port = free_port()?;
        let fill = |s: &str| s.replace("{port}", &port.to_string());
        let mut cmd = Command::new(&spec.program);
        cmd.args(spec.args.iter().map(|a| fill(a)))
            .env_clear()
            .envs(passed_env())
            .envs(spec.env.iter().map(|(k, v)| (k.clone(), fill(v))))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Its own group: the terminal's Ctrl-C does not reach it (it is
            // stopped in order, by this handle), and stopping the group
            // stops whatever it started.
            .process_group(0);
        let mut child = cmd.spawn().map_err(|e| ServerError::Spawn {
            program: spec.program.display().to_string(),
            error: e.to_string(),
        })?;
        let pid = child.id();
        let output = Arc::new(Mutex::new(VecDeque::new()));
        let (tx, rx) = mpsc::channel();
        let streams: [Option<Box<dyn Read + Send>>; 2] = [
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        ];
        for stream in streams.into_iter().flatten() {
            let (tx, output) = (tx.clone(), output.clone());
            // Read to the end, ready or not: a server whose output nobody
            // reads stalls once the pipe is full.
            std::thread::spawn(move || {
                for line in BufReader::new(stream).split(b'\n') {
                    let Ok(line) = line else { break };
                    let line = String::from_utf8_lossy(&line).trim_end().to_string();
                    keep(&output, line.clone());
                    let _ = tx.send(Event::Line(line));
                }
                let _ = tx.send(Event::Closed);
            });
        }
        let waiter = std::thread::spawn(move || {
            let status = match child.wait() {
                Ok(s) => s.to_string(),
                Err(e) => e.to_string(),
            };
            let _ = tx.send(Event::Exited(status));
        });
        let server = ModelServer {
            pid,
            port,
            url: format!("http://127.0.0.1:{port}{}", spec.api_path),
            output,
            waiter: Some(waiter),
        };
        let deadline = Instant::now() + spec.start_timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(Event::Line(l)) if spec.ready.is_match(&l) => return Ok(server),
                Ok(Event::Line(_) | Event::Closed) => {}
                Ok(Event::Exited(status)) => {
                    // What it printed last, then everything it left behind.
                    server.kill();
                    let mut closed = 0;
                    let until = Instant::now() + Duration::from_secs(2);
                    while closed < 2 {
                        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                            Ok(Event::Closed) => closed += 1,
                            Ok(_) => {}
                            Err(_) => break,
                        }
                    }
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

    fn kill(&self) {
        if let Some(pgid) = i32::try_from(self.pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
        }
    }
}

impl Drop for ModelServer {
    fn drop(&mut self) {
        self.kill();
        // Reaped: no zombie is left behind.
        if let Some(w) = self.waiter.take() {
            let _ = w.join();
        }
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

/// The environment a server gets from ours.
fn passed_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = ["HOME", "TMPDIR", "LANG"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    env.push((
        "PATH".into(),
        std::env::var("PATH")
            .unwrap_or_else(|_| "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin".into()),
    ));
    env
}

/// `name` on PATH (or the usual Homebrew places), if it is there.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from))
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}
