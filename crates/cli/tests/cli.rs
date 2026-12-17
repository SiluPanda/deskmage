//! End-to-end: the `opendive` binary and the daemon over a real socket.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use opendive_bench::rig::Rig;
use opendive_bench::sim::SimConfig;
use opendive_cli::daemon;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

const PLAN: &str = r#"[
  {"op": "focus_or_click", "target": {"label": "Search"}},
  {"op": "type", "text": "groceries", "clear_first": true},
  {"op": "wait_for", "any": [{"ax_changed": true}, {"frame_diff_pct": 1.5}], "timeout_ms": 1500}
]"#;

/// Tests never drive the real desktop: `daemon`, `run` and `voice` must
/// be simulated (`--sim`) or confined to a test app (`--scope-pid`).
fn assert_contained(args: &[&str]) {
    if matches!(args.first(), Some(&"daemon" | &"run" | &"voice")) {
        assert!(
            args.iter().any(|a| *a == "--sim" || *a == "--scope-pid"),
            "a test must not start opendive on the real desktop: {args:?}"
        );
    }
}

fn opendive(args: &[&str], stdin: &str) -> Output {
    if cfg!(target_os = "macos") {
        assert_contained(args);
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_opendive"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[test]
fn check_validates_plans_and_fails_with_a_location() {
    let ok = opendive(&["check"], PLAN);
    assert!(ok.status.success(), "{}", text(&ok.stderr));
    assert!(
        text(&ok.stdout).ends_with("ok: 3 action(s), background mode\n"),
        "{}",
        text(&ok.stdout)
    );

    let bad = opendive(
        &["check", "-"],
        "{\"op\":\"observe\"}\n{\"op\":\"observe\"} rm -rf ~\n",
    );
    assert_eq!(bad.status.code(), Some(1));
    assert!(
        text(&bad.stdout).contains("line 2"),
        "{}",
        text(&bad.stdout)
    );

    let guide = opendive(&["check", "--mode", "guide"], PLAN);
    assert_eq!(guide.status.code(), Some(1));
}

#[test]
fn firewall_shows_the_tier_and_why() {
    let out = opendive(
        &[
            "firewall",
            r#"{"op":"key","combo":"Return"}"#,
            "--app",
            "com.apple.Terminal",
            "--terminal-line",
            "% rm -rf ~",
        ],
        "",
    );
    assert!(out.status.success());
    assert!(
        text(&out.stdout).starts_with("RED\n"),
        "{}",
        text(&out.stdout)
    );
    let json = opendive(&["firewall", r#"{"op":"observe"}"#, "--json"], "");
    let v: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(v["tier"], "green");
}

#[test]
fn run_sim_executes_and_reports_six_clocks() {
    let out = opendive(&["run", "--sim"], PLAN);
    assert!(
        out.status.success(),
        "{}\n{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["status"], "completed", "{result}");
    let clocks: Value = serde_json::from_str(text(&out.stderr).lines().last().unwrap()).unwrap();
    for c in [
        "endpoint",
        "feedback",
        "pointer",
        "action",
        "ui_settled",
        "done",
    ] {
        assert!(
            clocks[format!("{c}_us")].is_number(),
            "{c} missing: {clocks}"
        );
    }
    assert!(clocks["done_us"].as_i64() >= clocks["action_us"].as_i64());
}

#[test]
fn run_sim_uses_the_workspace_tools_and_red_ones_wait_for_a_human() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("sales.csv"),
        "region,amount\nwest,900\neast,1200\nwest,80\n",
    )
    .unwrap();
    let ws = dir.path().to_str().unwrap();
    let plan = r#"[
      {"op": "tool", "tool": {"name": "csv_query", "path": "sales.csv",
        "filter": [{"column": "region", "op": "eq", "value": "west"}], "output": "west.json"}},
      {"op": "tool", "tool": {"name": "json_query", "path": "west.json", "pointer": "/0/amount"}}
    ]"#;
    let out = opendive(&["run", "--sim", "--workspace", ws], plan);
    assert!(
        out.status.success(),
        "{}\n{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["status"], "completed", "{result}");
    assert_eq!(result["steps"][0]["tier"], "yellow");
    assert_eq!(result["steps"][1]["output"]["value"], 900);
    let west: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("west.json")).unwrap())
            .unwrap();
    assert_eq!(west.as_array().unwrap().len(), 2);
    assert!(text(&out.stderr).contains("opendive: workspace"));
    // A Red tool is refused by the sim's gate, which denies them all.
    let del = r#"[{"op": "tool", "tool": {"name": "delete", "path": "sales.csv"}}]"#;
    let out = opendive(&["run", "--sim", "--workspace", ws], del);
    assert!(!out.status.success());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (&result["status"], &result["step"]),
        (&json!("denied"), &json!(0)),
        "{result}"
    );
    assert!(dir.path().join("sales.csv").exists());
    // Without a workspace there are no tools.
    let out = opendive(&["run", "--sim"], del);
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        result.to_string().contains("no workspace folder"),
        "{result}"
    );
}

#[test]
fn doctor_reports_the_real_machine() {
    let out = opendive(&["doctor", "--json"], "");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["version"], env!("CARGO_PKG_VERSION"));
    assert!(r["machine"].as_str().is_some_and(|m| !m.is_empty()));
    if cfg!(target_os = "macos") {
        assert_eq!(r["permissions"].as_array().map(Vec::len), Some(5));
        assert!(r["displays"].as_array().is_some_and(|d| !d.is_empty()));
    }
    let human = opendive(&["doctor"], "");
    assert!(text(&human.stdout).contains("permissions") || !cfg!(target_os = "macos"));

    // A key is named by where it is, and never shown.
    let keyed = Command::new(env!("CARGO_BIN_EXE_opendive"))
        .args(["doctor", "--json"])
        .env("GEMINI_API_KEY", "doctor-test-key-5150")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let shown = format!("{}{}", text(&keyed.stdout), text(&keyed.stderr));
    assert!(!shown.contains("doctor-test-key-5150"), "{shown}");
    let r: Value = serde_json::from_slice(&keyed.stdout).unwrap();
    assert_eq!(
        r["keys"][0],
        json!({ "provider": "gemini", "found": { "from": "env", "name": "GEMINI_API_KEY" } })
    );
}

/// Where there is no native backend, none is pretended. (On macOS the
/// real daemon is tested in `tests/native.rs`, confined to a test app.)
#[cfg(not(target_os = "macos"))]
#[test]
fn native_backend_is_not_pretended() {
    for args in [&["daemon"][..], &["run"][..]] {
        let out = opendive(args, PLAN);
        assert_eq!(out.status.code(), Some(2));
        assert!(
            text(&out.stderr).contains("no native backend"),
            "{}",
            text(&out.stderr)
        );
    }
}

#[test]
fn tests_cannot_start_opendive_on_the_real_desktop() {
    let refused = std::panic::catch_unwind(|| assert_contained(&["daemon"]));
    assert!(refused.is_err());
    assert!(std::panic::catch_unwind(|| assert_contained(&["run", "--no-capture"])).is_err());
    assert_contained(&["daemon", "--sim", "--socket", "/x"]);
    assert_contained(&["run", "--scope-pid", "42"]);
    assert_contained(&["doctor"]);
}

struct Conn {
    lines: Lines<BufReader<OwnedReadHalf>>,
    w: OwnedWriteHalf,
}

impl Conn {
    async fn open(path: &Path) -> Self {
        let (r, w) = UnixStream::connect(path).await.unwrap().into_split();
        Self {
            lines: BufReader::new(r).lines(),
            w,
        }
    }
    async fn send(&mut self, v: Value) {
        self.w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
    }
    async fn next(&mut self) -> Option<Value> {
        self.lines
            .next_line()
            .await
            .unwrap()
            .map(|l| serde_json::from_str(&l).unwrap())
    }
    async fn reply(&mut self, id: u64, kind: &str) -> Value {
        loop {
            let m = self.next().await.expect("connection closed");
            if m["id"] == id && m["type"] == kind {
                return m;
            }
        }
    }
    async fn hello(&mut self) -> u64 {
        self.send(json!({"v":1,"id":1,"type":"hello","client":"cli-test","protocol":{"major":1,"minor":0}})).await;
        self.reply(1, "welcome").await["session"].as_u64().unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_serves_concurrent_sessions_and_shuts_down_cleanly() {
    let dir = std::env::temp_dir().join(format!("odd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("d.sock");
    let (listener, owner) = daemon::bind(&path).await.unwrap();
    let mut rig = Rig::basic(SimConfig::default());
    rig.start_frames();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(daemon::serve(listener, owner, rig.engine.clone(), async {
        let _ = stopped.await;
    }));

    let mut a = Conn::open(&path).await;
    a.send(json!({"v":1,"id":9,"type":"observe"})).await;
    assert_eq!(a.reply(9, "error").await["code"], "hello_required");
    let mut b = Conn::open(&path).await;
    let (sa, sb) = (a.hello().await, b.hello().await);
    assert_ne!(sa, sb, "each connection is its own session");

    let batch: Value = serde_json::from_str(PLAN).unwrap();
    a.send(json!({"v":1,"id":2,"type":"run_batch","batch":{"mode":"background","actions":batch}}))
        .await;
    b.send(json!({"v":1,"id":3,"type":"observe"})).await;
    let snap = b.reply(3, "snapshot").await;
    assert!(
        snap["snapshot"]["elements"]
            .as_array()
            .is_some_and(|e| e.iter().any(|x| x["label"] == "Search")),
        "{snap}"
    );
    let res = a.reply(2, "batch_result").await;
    assert_eq!(res["result"]["status"], "completed", "{res}");
    assert!(
        rig.sim
            .log()
            .iter()
            .any(|l| format!("{l:?}").contains("groceries"))
    );

    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    assert_eq!(a.next().await, None, "sessions are closed on shutdown");
    assert_eq!(b.next().await, None);
    std::fs::remove_dir_all(&dir).unwrap();
}
