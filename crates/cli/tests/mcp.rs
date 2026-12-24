//! End-to-end: an MCP client drives the `deskmage mcp` binary, which
//! forwards to a daemon (simulated desktop) over its socket: a Unix
//! socket, or a named pipe on Windows.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use deskmage_bench::rig::Rig;
use deskmage_bench::sim::SimConfig;
use deskmage_cli::daemon;
use deskmage_mcp::client::{Client, ClientOptions, Era};
use deskmage_mcp::types::CallResult;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

struct Daemon {
    path: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
    _rig: Rig,
}

/// A fresh place for a test daemon's socket.
#[cfg(unix)]
fn socket_path(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("odm-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir.join("d.sock")
}

#[cfg(windows)]
fn socket_path(tag: &str) -> PathBuf {
    PathBuf::from(format!(
        r"\\.\pipe\deskmage-test-{tag}-{}",
        std::process::id()
    ))
}

impl Daemon {
    async fn start(tag: &str) -> Self {
        let path = socket_path(tag);
        let (listener, owner) = daemon::bind(&path).await.unwrap();
        let mut rig = Rig::basic(SimConfig::default());
        rig.start_frames();
        let (stop, stopped) = oneshot::channel::<()>();
        let server = tokio::spawn(daemon::serve(listener, owner, rig.engine.clone(), async {
            let _ = stopped.await;
        }));
        Daemon {
            path,
            stop: Some(stop),
            server,
            _rig: rig,
        }
    }

    async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        (&mut self.server).await.unwrap().unwrap();
    }
}

impl Drop for Daemon {
    /// Also on a failed test: no socket directory is left behind. (A pipe
    /// goes with its last handle.)
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn mcp(socket: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_deskmage"));
    c.arg("mcp").arg("--socket").arg(socket);
    c
}

fn status(r: &CallResult) -> &str {
    r.structured_content
        .as_ref()
        .and_then(|s| s["status"].as_str())
        .unwrap_or("")
}

/// The ref of the element labelled `label` in an observe result.
fn ref_of(observed: &CallResult, label: &str) -> String {
    let snap = observed
        .structured_content
        .as_ref()
        .expect("structured snapshot");
    snap["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["label"] == label)
        .unwrap_or_else(|| panic!("no {label:?} in {snap}"))["ref"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_observes_acts_and_is_stopped_at_red() {
    let d = Daemon::start("agent").await;
    let c = Client::spawn(mcp(&d.path), ClientOptions::default())
        .await
        .unwrap();
    assert_eq!(c.era(), &Era::Modern);
    assert_eq!(c.server_info().unwrap().name, "deskmage");
    assert!(c.instructions().unwrap().contains("cannot approve"));
    let names: Vec<String> = c
        .list_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(names, ["observe", "run_batch", "guide_highlight"]);

    // Observe: compact text for the model, the snapshot for programs.
    let seen = c.call_tool("observe", json!({})).await.unwrap();
    assert!(!seen.is_error, "{}", seen.text_content());
    assert!(
        seen.text_content().contains("Search"),
        "{}",
        seen.text_content()
    );
    let elements = seen.structured_content.as_ref().unwrap()["elements"].clone();
    let vault = elements
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["label"] == "Vault password")
        .unwrap();
    assert!(vault.get("value").is_none(), "secure fields carry no value");
    let search = ref_of(&seen, "Search");

    // A batch, with a progress report per step.
    let (tx, mut progress) = mpsc::unbounded_channel();
    let typed = c
        .call_tool_with_progress(
            "run_batch",
            json!({"actions": [
                {"op": "focus_or_click", "target": {"ref": search, "label": "Search"}},
                {"op": "type", "text": "groceries", "clear_first": true}
            ]}),
            tx,
        )
        .await
        .unwrap();
    assert!(!typed.is_error, "{}", typed.text_content());
    assert_eq!(status(&typed), "completed");
    let mut steps = Vec::new();
    while let Ok(p) = progress.try_recv() {
        assert_eq!(p.total, Some(2.0));
        steps.push(p.progress);
    }
    assert_eq!(steps, [1.0, 2.0]);

    // Red stops for a human; this daemon has none, so it is denied, and
    // the agent has no way to approve it.
    let red = c
        .call_tool(
            "run_batch",
            json!({"actions": [
                {"op": "press", "target": {"label": "Share"}},
                {"op": "wait_for", "any": [{"element_exists": {"label": "Send"}}], "timeout_ms": 2000},
                {"op": "press", "target": {"label": "Send"}}
            ]}),
        )
        .await
        .unwrap();
    assert!(red.is_error, "{}", red.text_content());
    assert_eq!(status(&red), "denied", "{}", red.text_content());
    assert!(
        red.text_content().contains("[red]"),
        "{}",
        red.text_content()
    );

    // A ref from an older observe is refused, not clicked.
    c.call_tool("observe", json!({})).await.unwrap();
    let stale = c
        .call_tool(
            "run_batch",
            json!({"actions": [{"op": "press", "target": {"ref": search}}]}),
        )
        .await
        .unwrap();
    assert!(stale.is_error, "{}", stale.text_content());
    assert!(
        stale.text_content().contains("stale"),
        "{}",
        stale.text_content()
    );

    // Bad arguments come back as results the model can read and fix.
    let empty = c
        .call_tool("run_batch", json!({"actions": []}))
        .await
        .unwrap();
    assert!(empty.is_error && empty.text_content().contains("1 to 64"));
    let unknown = c
        .call_tool("run_batch", json!({"actions": [{"op": "approve"}]}))
        .await
        .unwrap();
    assert!(unknown.is_error, "{}", unknown.text_content());
    assert!(
        unknown.text_content().contains("bad_request"),
        "{}",
        unknown.text_content()
    );

    // Giving up on a call aborts its batch on the daemon: the next batch
    // runs at once instead of finding the desktop busy.
    let t = Instant::now();
    let gave_up = tokio::time::timeout(
        Duration::from_millis(200),
        c.call_tool(
            "run_batch",
            json!({"actions": [{"op": "wait_for", "any": [{"title_contains": "never"}], "timeout_ms": 30000}]}),
        ),
    )
    .await;
    assert!(gave_up.is_err());
    let next = c
        .call_tool("run_batch", json!({"actions": [{"op": "observe"}]}))
        .await
        .unwrap();
    assert!(!next.is_error, "{}", next.text_content());
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());

    let guide = c
        .call_tool(
            "guide_highlight",
            json!({"target": {"label": "Search"}, "label": "type here"}),
        )
        .await
        .unwrap();
    assert!(!guide.is_error, "{}", guide.text_content());

    let exit = c.shutdown().await.expect("exit status");
    assert!(exit.success(), "{exit:?}");
    d.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_daemon_the_tools_say_how_to_start_one() {
    let c = Client::spawn(mcp(&socket_path("none")), ClientOptions::default())
        .await
        .unwrap();
    assert_eq!(c.list_tools().await.unwrap().len(), 3);
    let r = c.call_tool("observe", json!({})).await.unwrap();
    assert!(r.is_error);
    assert!(
        r.text_content().contains("deskmage daemon"),
        "{}",
        r.text_content()
    );
    c.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_2025_client_drives_it_too() {
    let d = Daemon::start("legacy").await;
    let mut child = mcp(&d.path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut w = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut ask = async |msg: Value| -> Value {
        w.write_all(format!("{msg}\n").as_bytes()).await.unwrap();
        let line = lines.next_line().await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let init = ask(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "old", "version": "1"}}}))
    .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "deskmage");
    let list = ask(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).await;
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 3);
    assert!(list["result"].get("resultType").is_none());
    let seen = ask(
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "observe"}}),
    )
    .await;
    assert_eq!(seen["result"]["isError"], false, "{seen}");
    drop(w);
    assert!(child.wait().await.unwrap().success());
    d.stop().await;
}
