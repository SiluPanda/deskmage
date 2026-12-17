//! Runs a local model server (llama.cpp's `llama-server`) for as long as
//! it is needed: on a free loopback port, ready when its output says so,
//! and stopped, with everything it started, when dropped.
//!
//! Nothing here waits by the clock: output lines and the end of output
//! arrive as events, and the only timeout is the bound on how long loading
//! may take.
//!
//! The server runs as a process tree: its own process group on Unix, a Job
//! Object on Windows (which also stops it if opendive itself dies). Only
//! this handle reaps it, and only after stopping it, so what it stops can
//! never be another process that has taken its number since.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
}

/// A running model server. Dropping it stops the server and anything the
/// server started (its process group, or its Job Object).
pub struct ModelServer {
    pid: u32,
    port: u16,
    url: String,
    output: Arc<Mutex<VecDeque<String>>>,
    child: Box<dyn ChildWrapper>,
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
        let mut child = wrap.spawn().map_err(|e| ServerError::Spawn {
            program: spec.program.display().to_string(),
            error: e.to_string(),
        })?;
        let pid = child.id();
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
                for line in BufReader::new(stream).split(b'\n') {
                    let Ok(line) = line else { break };
                    let line = String::from_utf8_lossy(&line).trim_end().to_string();
                    keep(&output, line.clone());
                    let _ = tx.send(Event::Line(line));
                }
                let _ = tx.send(Event::Closed);
            });
        }
        drop(tx);
        let mut server = ModelServer {
            pid,
            port,
            url: format!("http://127.0.0.1:{port}{}", spec.api_path),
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
