//! No signal leaves a model server running (each runs in its own process
//! group, out of reach of the terminal's Ctrl-C). While a model loads, a
//! signal ends the process at once, its model server too; in a session,
//! the first signal asks for a clean stop, and a second ends the process
//! at once, input made safe first.
//!
//! This test binary plays every part, run again with a role: the process
//! that catches the signals (with `opendive_cli::signals`, as `main` does)
//! and the model server it starts. A model server checks in on a socket
//! the test holds; the socket closing is how the test knows it is gone (no
//! waiting by the clock).

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use opendive_brain::grounder::{ModelServer, ServerSpec};

/// Runs only the role, and lets it print.
const ROLE_ARGS: [&str; 3] = ["role", "--exact", "--nocapture"];

/// Long past anything the test waits for.
const WAIT: Duration = Duration::from_secs(30);

/// Not a test: a role, when this binary is run as one.
#[test]
fn role() {
    match std::env::var("OPENDIVE_SIGNALS_ROLE").as_deref() {
        Ok("loading") => loading(),
        Ok("session") => session(),
        Ok("server") => server(),
        _ => {}
    }
}

/// A model server: it checks in, says it is ready if it is to be, and runs
/// until it is stopped (or the test lets go of it).
fn server() {
    let watch = std::env::var("OPENDIVE_SIGNALS_WATCH").expect("a watch address");
    let mut checked_in = TcpStream::connect(&watch).expect("the test listens");
    if std::env::var("OPENDIVE_SIGNALS_READY").as_deref() == Ok("1") {
        println!("main: model loaded");
    }
    let _ = checked_in.read(&mut [0u8; 1]);
}

/// llama-server's spec, with this binary as the server.
fn spec(ready: bool) -> ServerSpec {
    let watch = std::env::var("OPENDIVE_SIGNALS_WATCH").expect("a watch address");
    let mut s = ServerSpec::llama_server(
        std::env::current_exe().unwrap(),
        Path::new("model.gguf"),
        Path::new("projector.gguf"),
    );
    s.args = ROLE_ARGS.map(String::from).into();
    s.env = vec![
        ("OPENDIVE_SIGNALS_ROLE".into(), "server".into()),
        ("OPENDIVE_SIGNALS_WATCH".into(), watch),
        (
            "OPENDIVE_SIGNALS_READY".into(),
            if ready { "1" } else { "0" }.into(),
        ),
    ];
    s
}

/// Signals caught as `main` catches them; then a model server that never
/// gets ready, so the signal comes while it loads.
fn loading() {
    opendive_cli::signals::install().unwrap();
    let r = ModelServer::start(&spec(false));
    println!("the start returned: {:?}", r.err());
}

/// A session with a model server, whose clean stop never finishes (a call
/// that hangs).
fn session() {
    opendive_cli::signals::install().unwrap();
    let _hook = opendive_cli::signals::on_force(|| println!("input made safe"));
    let _server = ModelServer::start(&spec(true)).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let stop = opendive_cli::signals::interrupted();
        println!("listening");
        stop.await;
        println!("stopping");
        std::future::pending::<()>().await;
    });
}

/// Where the model servers check in.
struct Watch {
    addr: String,
    arrivals: mpsc::Receiver<TcpStream>,
    conns: Vec<TcpStream>,
}

impl Watch {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (tx, arrivals) = mpsc::channel();
        std::thread::spawn(move || {
            for c in listener.incoming().flatten() {
                if tx.send(c).is_err() {
                    break;
                }
            }
        });
        Watch {
            addr,
            arrivals,
            conns: Vec::new(),
        }
    }

    /// A model server has checked in.
    fn arrived(&mut self) {
        let c = self
            .arrivals
            .recv_timeout(WAIT)
            .expect("the model server checked in");
        self.conns.push(c);
    }

    /// Every model server that checked in has exited (its socket closed).
    fn all_gone(&mut self) -> bool {
        self.conns.iter_mut().all(|c| {
            c.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
            match c.read(&mut [0u8; 1]) {
                Ok(0) => true,
                Ok(_) => false,
                Err(e) => e.kind() == std::io::ErrorKind::ConnectionReset,
            }
        })
    }
}

/// This binary, as `role`, and its output line by line.
fn spawn(role: &str, watch: &Watch) -> (Child, mpsc::Receiver<String>) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(ROLE_ARGS)
        .env("OPENDIVE_SIGNALS_ROLE", role)
        .env("OPENDIVE_SIGNALS_WATCH", &watch.addr)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for l in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    (child, lines)
}

/// Wait for `line` in the output.
fn expect(lines: &mpsc::Receiver<String>, line: &str) {
    loop {
        match lines.recv_timeout(WAIT) {
            Ok(l) if l == line => return,
            Ok(_) => {}
            Err(e) => panic!("no {line:?} in the output: {e}"),
        }
    }
}

fn kill(pid: u32, signal: &str) {
    let sent = Command::new("/bin/kill")
        .args([format!("-{signal}"), pid.to_string()])
        .status()
        .unwrap();
    assert!(sent.success(), "kill -{signal} {pid}");
}

/// How it exited (as a code: a signal's death has none).
fn exit_code(mut child: Child) -> Option<i32> {
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait());
    });
    match rx.recv_timeout(WAIT) {
        Ok(status) => status.unwrap().code(),
        Err(_) => {
            kill(pid, "KILL");
            panic!("it did not exit");
        }
    }
}

#[test]
fn a_signal_while_a_model_loads_ends_the_process_and_its_model_server() {
    for (signal, code) in [("INT", 130), ("TERM", 143), ("HUP", 129)] {
        let mut watch = Watch::new();
        let (child, _lines) = spawn("loading", &watch);
        watch.arrived();
        kill(child.id(), signal);
        assert_eq!(exit_code(child), Some(code), "SIG{signal}");
        assert!(
            watch.all_gone(),
            "SIG{signal} left the model server running"
        );
    }
}

#[test]
fn in_a_session_a_first_signal_stops_cleanly_and_a_second_at_once() {
    let mut watch = Watch::new();
    let (child, lines) = spawn("session", &watch);
    watch.arrived();
    expect(&lines, "listening");
    kill(child.id(), "TERM");
    expect(&lines, "stopping");
    kill(child.id(), "INT");
    expect(&lines, "input made safe");
    assert_eq!(exit_code(child), Some(130));
    assert!(watch.all_gone(), "the model server was left running");
}
