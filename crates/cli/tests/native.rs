//! The real daemon on this Mac, end to end. It drives `DeskmageFixture`
//! only: `--scope-pid` confines observation and input to the fixture's
//! process, so the user's own apps are never read or touched, and
//! `--no-capture` keeps the screen out of it. The fixture reports what
//! happened to it on its own stdout, so effects are checked independently
//! of the accessibility API that caused them.

#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use deskmage_mcp::client::{Client, ClientOptions};
use deskmage_platform_macos::fixture::{Fixture, skip_desktop_test};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

const WAIT: Duration = Duration::from_secs(20);

struct Daemon {
    child: Child,
    socket: PathBuf,
    dir: PathBuf,
    /// The rest of its stderr, for failure messages.
    log: tokio::task::JoinHandle<Vec<String>>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Start `deskmage daemon` scoped to `pid`; returns once it listens.
async fn daemon(pid: i32) -> Daemon {
    let dir = std::env::temp_dir().join(format!("odn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let socket = dir.join("d.sock");
    let mut child = Command::new(env!("CARGO_BIN_EXE_deskmage"))
        .args([
            "daemon",
            "--no-capture",
            "--scope-pid",
            &pid.to_string(),
            "--socket",
        ])
        .arg(&socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let ready = tokio::time::timeout(WAIT, async {
        let mut seen = Vec::new();
        while let Ok(Some(l)) = lines.next_line().await {
            if l.contains("listening on") {
                return Ok(());
            }
            seen.push(l);
        }
        Err(seen)
    })
    .await;
    match ready {
        Ok(Ok(())) => {}
        Ok(Err(seen)) => panic!("the daemon exited: {}", seen.join("\n")),
        Err(_) => panic!("the daemon did not start in {WAIT:?}"),
    }
    let log = tokio::spawn(async move {
        let mut rest = Vec::new();
        while let Ok(Some(l)) = lines.next_line().await {
            rest.push(l);
        }
        rest
    });
    Daemon {
        child,
        socket,
        dir,
        log,
    }
}

/// A protocol client: requests out, replies and events in.
struct Session {
    w: tokio::net::unix::OwnedWriteHalf,
    r: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    next: u64,
}

impl Session {
    async fn open(socket: &Path) -> Self {
        let (r, w) = UnixStream::connect(socket).await.unwrap().into_split();
        let mut s = Session {
            w,
            r: BufReader::new(r).lines(),
            next: 1,
        };
        let welcome = s
            .ask(json!({"type": "hello", "client": "native-test", "protocol": {"major": 1, "minor": 0}}))
            .await;
        assert_eq!(welcome["type"], "welcome", "{welcome}");
        s
    }

    async fn send(&mut self, mut m: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        m["v"] = json!(1);
        m["id"] = json!(id);
        self.w.write_all(format!("{m}\n").as_bytes()).await.unwrap();
        id
    }

    async fn recv(&mut self) -> Value {
        let line = tokio::time::timeout(WAIT, self.r.next_line())
            .await
            .expect("a reply in time")
            .unwrap()
            .expect("the daemon is still there");
        serde_json::from_str(&line).unwrap()
    }

    async fn ask(&mut self, m: Value) -> Value {
        self.send(m).await;
        self.recv().await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemon_drives_a_real_app_and_waits_for_a_human_at_red() {
    if skip_desktop_test() {
        return;
    }
    let mut f = Fixture::launch(140.0, 180.0, &["--no-banner"]).unwrap();
    let mut d = daemon(f.pid).await;
    let mut s = Session::open(&d.socket).await;

    // What the daemon sees is the fixture, through real accessibility.
    let seen = s.ask(json!({"type": "observe"})).await;
    assert_eq!(seen["type"], "snapshot", "{seen}");
    let text = seen["text"].as_str().unwrap();
    for label in ["Name", "Password", "Save", "Delete"] {
        assert!(text.contains(label), "{label} in:\n{text}");
    }
    // Only the fixture's process was observed: `apps` is [[source, app]…].
    let apps = seen["snapshot"]["apps"].as_array().unwrap();
    assert!(!apps.is_empty());
    assert!(apps.iter().all(|a| a[1]["pid"] == f.pid), "{apps:?}");

    // A Green batch runs in the background; the fixture confirms it.
    s.send(json!({"type": "run_batch", "batch": {"actions": [
        {"op": "set_value", "target": {"label": "Name", "role": "text_field"}, "value": "Ada Lovelace"},
        {"op": "press", "target": {"label": "Save", "role": "button"}}
    ]}}))
    .await;
    let result = loop {
        let m = s.recv().await;
        if m["type"] == "batch_result" {
            break m["result"].clone();
        }
    };
    assert_eq!(result["status"], "completed", "{result}");
    assert!(
        f.expect(|l| l == "event value Name=Ada Lovelace", WAIT)
            .is_some()
    );
    assert!(f.expect(|l| l == "event pressed Save", WAIT).is_some());

    // Red waits for a human on the review card; a client cannot approve
    // it, only stop it.
    s.send(json!({"type": "run_batch", "batch": {"actions": [
        {"op": "press", "target": {"label": "Delete", "role": "button"}}
    ]}}))
    .await;
    loop {
        let m = s.recv().await;
        if m["type"] == "event" && m["event"] == "confirm_pending" {
            break;
        }
        assert_ne!(m["type"], "batch_result", "{m}");
    }
    s.send(json!({"type": "abort"})).await;
    let stopped = loop {
        let m = s.recv().await;
        if m["type"] == "batch_result" {
            break m["result"].clone();
        }
    };
    assert_eq!(stopped["status"], "aborted", "{stopped}");
    assert!(
        !f.sync().iter().any(|l| l == "event pressed Delete"),
        "Delete was never pressed"
    );

    // An MCP client reaches the same engine.
    let mut mcp = Command::new(env!("CARGO_BIN_EXE_deskmage"));
    mcp.arg("mcp").arg("--socket").arg(&d.socket);
    let c = Client::spawn(mcp, ClientOptions::default()).await.unwrap();
    let r = c.call_tool("observe", json!({})).await.unwrap();
    assert!(!r.is_error, "{}", r.text_content());
    assert!(r.text_content().contains("Delete"), "{}", r.text_content());
    c.shutdown().await;

    // SIGTERM (as Ctrl-C): a clean exit that removes its socket.
    drop(s);
    let pid = d.child.id().unwrap().to_string();
    let _ = std::process::Command::new("/bin/kill")
        .args(["-TERM", &pid])
        .status();
    let status = tokio::time::timeout(WAIT, d.child.wait())
        .await
        .expect("it exits")
        .unwrap();
    let log = (&mut d.log).await.unwrap();
    assert!(status.success(), "{status:?}: {}", log.join("\n"));
    assert!(!d.socket.exists());
    f.send("quit");
}
