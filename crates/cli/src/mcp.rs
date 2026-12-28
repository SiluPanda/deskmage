//! `deskmage mcp`: deskmage as an MCP server for other agents.
//!
//! An MCP client (an IDE agent, a desktop assistant) launches this over
//! stdio. It is a thin front end that forwards tool calls to the daemon's
//! socket, because the daemon owns the engine, the overlay and the kill
//! switch. An agent's batch therefore meets:
//! * the same risk firewall as the user's own;
//! * the same review card for Red actions, which only a human can approve;
//! * the same Esc×2.
//!
//! macOS also keeps its Accessibility and Screen Recording grants with
//! Deskmage, not with whichever app launched this process.
//!
//! Tools:
//! * `observe`: a fresh snapshot, refs and all;
//! * `run_batch`: 1–64 actions, with per-step progress;
//! * `guide_highlight`: point at something without touching it.
//!
//! Cancelling a call aborts its batch on the daemon.

use std::collections::HashMap;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use deskmage_brain::planner::compact::OS;
use deskmage_core::snapshot::Snapshot;
use deskmage_mcp::lines::{self, Line};
use deskmage_mcp::server::{CallContext, ServerConfig, ToolFuture, ToolHost};
use deskmage_mcp::types::{CallResult, Implementation, Tool, ToolAnnotations};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use crate::daemon;

pub const OBSERVE: &str = "observe";
pub const RUN_BATCH: &str = "run_batch";
pub const GUIDE_HIGHLIGHT: &str = "guide_highlight";

const DISCONNECTED: &str = "the deskmage daemon closed the connection";

/// The longest tool output quoted in a result's text.
const MAX_OUTPUT_CHARS: usize = 4000;

pub const INSTRUCTIONS: &str = "deskmage operates this computer's apps and Chrome pages, fast and \
safely. Call observe to see the screen as elements with refs like s12:4, then run_batch with \
several actions at once, targeting those refs. A ref expires at the next observe: refs are \
checked against the live UI, never guessed. Red actions (send, delete, pay, …) wait for a human \
to approve them on screen, and you cannot approve them. guide_highlight shows the user \
something without acting.";

const OBSERVE_DESCRIPTION: &str = "Take a fresh snapshot of the frontmost app (and of the \
attached Chrome page, if any): one element per line with its ref (s<gen>:<idx>), role, label, \
value and frame. Secure fields never show their value. Each observe starts a new generation, and \
refs from an older one are refused rather than guessed, so observe again once the UI has changed.";

const RUN_BATCH_DESCRIPTION: &str = "Run 1-64 UI actions in order, each as soon as the UI is \
ready. Target elements by ref from the latest observe (best), or by label plus role. On macOS, \
press also finds a command in the app's closed menus by its whole name, such as \"Export as \
PDF…\", with no menu opened. Every action passes deskmage's risk firewall. Red actions (sending, deleting, paying, …) stop for a human to \
approve them on screen; this tool cannot approve them. Modes: background (default) uses semantic \
actions and never moves the pointer; auto does too, but uses the real pointer for a step that an \
app offers no other way for; drive uses the real pointer and keyboard; dry_run only \
classifies. Ops: click, focus_or_click, press, focus, set_value (a field's text; also 1 or 0 for a check \
box, the name of an entry for a list, 2027-01-31 for a date and 14:30 for a time), type, key (combo like \
\"ctrl+shift+t\"; the shortcuts of apps take cmd on macOS and ctrl on Linux and Windows, where cmd \
is the Super or Windows key), scroll (dy > 0 is down), drag, wait_for / expect (any/all conditions such as \
{\"title_contains\": \"Inbox\"}, {\"element_exists\": {\"label\": \"Save\"}}, {\"ax_changed\": true}), \
navigate, open_app, mute (muted: true/false, the sound output), observe, highlight, and tool: \
one call to a file or data tool in the daemon's workspace folder, if it has one (read_file, \
list_dir, search, write_file, append_file, make_dir, copy, move, delete, replace_text, \
rename_batch, csv_query, convert, json_query, shell, undo; e.g. {\"op\": \"tool\", \"tool\": \
{\"name\": \"csv_query\", \"path\": \"sales.csv\", \"filter\": [{\"column\": \"region\", \"op\": \
\"eq\", \"value\": \"west\"}]}}; deleting, paths outside the folder and shell commands are Red). \
Example: {\"actions\": [{\"op\": \"set_value\", \
\"target\": {\"ref\": \"s3:7\", \"label\": \"Email\"}, \"value\": \"ada@example.com\"}, {\"op\": \
\"press\", \"target\": {\"label\": \"Next\", \"role\": \"button\"}}, {\"op\": \"expect\", \"any\": \
[{\"title_contains\": \"Step 2\"}]}]}. The result gives each step's risk tier and outcome. If the \
batch stops early, it says why and shows the screen as it is now.";

const GUIDE_DESCRIPTION: &str = "Point at something on screen without touching it: draws a \
ring over the target, with an optional label, for the user to see. Never clicks or types.";

fn target_schema() -> Value {
    json!({
        "type": "object",
        "description": "Which element: ref (from observe), else label (+ role), else point.",
        "properties": {
            "ref": {"type": "string", "pattern": "^s[0-9]+:[0-9]+$"},
            "label": {"type": "string"},
            "role": {"type": "string"},
            "point": {
                "type": "object",
                "description": "{\"norm\": {\"x\", \"y\"}} in 0-1000 of the main display, or {\"global\": {\"x\", \"y\"}} in screen points"
            }
        }
    })
}

fn run_batch_schema() -> Value {
    let target = target_schema();
    let conditions = json!({"type": "array", "items": {"type": "object"}});
    json!({
        "type": "object",
        "properties": {
            "actions": {
                "type": "array",
                "minItems": 1,
                "maxItems": 64,
                "items": {
                    "type": "object",
                    "required": ["op"],
                    "properties": {
                        "op": {"type": "string", "enum": [
                            "click", "focus_or_click", "press", "focus", "set_value", "type",
                            "key", "scroll", "drag", "wait_for", "expect", "navigate",
                            "open_app", "mute", "observe", "highlight", "tool"
                        ]},
                        "target": target,
                        "value": {"type": "string"},
                        "text": {"type": "string"},
                        "clear_first": {"type": "boolean"},
                        "combo": {"type": "string"},
                        "button": {"type": "string", "enum": ["left", "right", "middle"]},
                        "count": {"type": "integer", "minimum": 1},
                        "modifiers": {"type": "array", "items": {"type": "string"}},
                        "dx": {"type": "integer"},
                        "dy": {"type": "integer"},
                        "from": target,
                        "to": target,
                        "duration_ms": {"type": "integer"},
                        "any": conditions,
                        "all": conditions,
                        "timeout_ms": {"type": "integer", "maximum": 60000},
                        "url": {"type": "string"},
                        "name": {"type": "string"},
                        "muted": {"type": "boolean"},
                        "label": {"type": "string"},
                        "tool": {
                            "type": "object",
                            "required": ["name"],
                            "description": "For op tool: the call, with its `name` and fields; paths are relative to the workspace folder.",
                            "properties": {"name": {"type": "string", "enum": deskmage_core::shadow::TOOLS}}
                        }
                    }
                }
            },
            "mode": {"type": "string", "enum": ["background", "auto", "drive", "guide", "dry_run"]},
            "id": {"type": "string", "description": "Echoed in the result."}
        },
        "required": ["actions"],
        "additionalProperties": false
    })
}

pub fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: OBSERVE.into(),
            title: Some("Observe the screen".into()),
            description: Some(OBSERVE_DESCRIPTION.into()),
            input_schema: json!({"type": "object", "additionalProperties": false}),
            output_schema: None,
            annotations: Some(ToolAnnotations {
                read_only_hint: Some(true),
                idempotent_hint: Some(false),
                open_world_hint: Some(false),
                ..Default::default()
            }),
        },
        Tool {
            name: RUN_BATCH.into(),
            title: Some("Run UI actions".into()),
            description: Some(RUN_BATCH_DESCRIPTION.into()),
            input_schema: run_batch_schema(),
            output_schema: None,
            annotations: Some(ToolAnnotations {
                read_only_hint: Some(false),
                destructive_hint: Some(true),
                idempotent_hint: Some(false),
                open_world_hint: Some(true),
                ..Default::default()
            }),
        },
        Tool {
            name: GUIDE_HIGHLIGHT.into(),
            title: Some("Highlight for the user".into()),
            description: Some(GUIDE_DESCRIPTION.into()),
            input_schema: json!({
                "type": "object",
                "properties": {"target": target_schema(), "label": {"type": "string"}},
                "required": ["target"],
                "additionalProperties": false
            }),
            output_schema: None,
            annotations: Some(ToolAnnotations {
                read_only_hint: Some(true),
                open_world_hint: Some(false),
                ..Default::default()
            }),
        },
    ]
}

/// Refuse a socket that is not this user's own, as the daemon does.
#[cfg(unix)]
fn check_socket(path: &Path, owner: u32) -> Result<(), String> {
    let not_running = |e: std::io::Error| {
        format!(
            "cannot reach the deskmage daemon at {} ({e}); start it with `deskmage daemon`",
            path.display()
        )
    };
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .ok_or_else(|| format!("{}: needs a parent directory", path.display()))?;
    let md = std::fs::symlink_metadata(dir).map_err(not_running)?;
    if !md.file_type().is_dir() {
        return Err(format!(
            "{}: not a directory (symlinks are refused)",
            dir.display()
        ));
    }
    if md.uid() != owner || md.mode() & 0o077 != 0 {
        return Err(format!(
            "{}: must be owned by uid {owner} with mode 700",
            dir.display()
        ));
    }
    let sock = std::fs::symlink_metadata(path).map_err(not_running)?;
    if !sock.file_type().is_socket() || sock.uid() != owner {
        return Err(format!(
            "{}: not a socket owned by uid {owner}",
            path.display()
        ));
    }
    Ok(())
}

/// The daemon's two halves, once it is known to run as this user.
type Halves = (
    Box<dyn AsyncRead + Send + Unpin>,
    Box<dyn AsyncWrite + Send + Unpin>,
);

fn unreachable_daemon(path: &Path, e: impl std::fmt::Display) -> String {
    format!(
        "cannot reach the deskmage daemon at {} ({e}); start it with `deskmage daemon`",
        path.display()
    )
}

/// Connect to the daemon's socket: a private one, served by this user.
#[cfg(unix)]
async fn connect(path: &Path) -> Result<Halves, String> {
    let owner = daemon::own_uid().map_err(|e| e.to_string())?;
    check_socket(path, owner)?;
    let stream = UnixStream::connect(path)
        .await
        .map_err(|e| unreachable_daemon(path, e))?;
    let peer = stream.peer_cred().map_err(|e| e.to_string())?.uid();
    if peer != owner {
        return Err(format!(
            "{} is served by uid {peer}, not {owner}: refusing it",
            path.display()
        ));
    }
    let (r, w) = stream.into_split();
    Ok((Box::new(r), Box::new(w)))
}

/// Connect to the daemon's pipe, and only if this user's process serves
/// it (anyone may make a pipe of any name).
#[cfg(windows)]
async fn connect(path: &Path) -> Result<Halves, String> {
    use deskmage_platform_win::pipe;
    let name = path
        .to_str()
        .ok_or_else(|| format!("{}: not a pipe name", path.display()))?;
    let owner = pipe::user_sid().map_err(|e| e.to_string())?;
    let client = pipe::open(name)
        .await
        .map_err(|e| unreachable_daemon(path, e))?;
    let peer = pipe::server_sid(&client).map_err(|e| e.to_string())?;
    if !daemon::peer_allowed(&peer, &owner) {
        return Err(format!(
            "{name} is served by {peer}, not {owner}: refusing it"
        ));
    }
    let (r, w) = tokio::io::split(client);
    Ok((Box::new(r), Box::new(w)))
}

/// How long a cancelled batch has to report its result before its
/// session is closed instead.
const ABORT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Where each request's replies go, by request id; `None` once the
/// daemon has gone.
type Waiters = Arc<Mutex<Option<HashMap<u64, mpsc::UnboundedSender<Value>>>>>;

/// One session with the daemon. Replies are routed by request id.
struct DaemonConn {
    out: mpsc::UnboundedSender<String>,
    waiters: Waiters,
    next: AtomicU64,
    /// Ends the session: the writer shuts the socket's write side.
    closer: tokio_util::sync::CancellationToken,
}

impl DaemonConn {
    async fn open(path: &Path) -> Result<Arc<Self>, String> {
        let (r, mut w) = connect(path).await?;
        let (out, mut out_rx) = mpsc::unbounded_channel::<String>();
        let closer = tokio_util::sync::CancellationToken::new();
        let closed = closer.clone();
        tokio::spawn(async move {
            loop {
                let line = tokio::select! {
                    l = out_rx.recv() => l,
                    () = closed.cancelled() => None,
                };
                let Some(line) = line else { break };
                let ok = w.write_all(line.as_bytes()).await.is_ok()
                    && w.write_all(b"\n").await.is_ok()
                    && w.flush().await.is_ok();
                if !ok {
                    break;
                }
            }
            let _ = w.shutdown().await;
        });
        let waiters: Waiters = Arc::new(Mutex::new(Some(HashMap::new())));
        let routes = waiters.clone();
        tokio::spawn(async move {
            let mut r = BufReader::new(r);
            while let Ok(Some(line)) = lines::read_line(&mut r, lines::MAX_LINE).await {
                let Line::Text(line) = line else { continue };
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let Some(id) = v["id"].as_u64() else { continue };
                let routes = routes.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(tx) = routes.as_ref().and_then(|m| m.get(&id)) {
                    let _ = tx.send(v);
                }
            }
            routes.lock().unwrap_or_else(|e| e.into_inner()).take();
        });
        let conn = Arc::new(DaemonConn {
            out,
            waiters,
            next: AtomicU64::new(1),
            closer,
        });
        let (id, mut rx) = conn.request(json!({
            "type": "hello",
            "client": "deskmage-mcp",
            "protocol": deskmage_core::protocol::ProtocolVersion::CURRENT,
        }))?;
        let welcome = rx.recv().await;
        conn.forget(id);
        match welcome {
            Some(m) if m["type"] == "welcome" => Ok(conn),
            Some(m) => Err(format!(
                "the daemon refused the session: {}",
                m["message"].as_str().unwrap_or("no reason given")
            )),
            None => Err(DISCONNECTED.into()),
        }
    }

    fn close(&self) {
        self.closer.cancel();
        self.waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    /// Whether the session still works both ways: replies are routed, and
    /// the writer still takes requests (it stops when a write fails).
    fn alive(&self) -> bool {
        !self.out.is_closed()
            && self
                .waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
    }

    fn request(&self, mut body: Value) -> Result<(u64, mpsc::UnboundedReceiver<Value>), String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        body["v"] = json!(1);
        body["id"] = json!(id);
        let (tx, rx) = mpsc::unbounded_channel();
        match self
            .waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            Some(w) => {
                w.insert(id, tx);
            }
            None => return Err(DISCONNECTED.into()),
        }
        if self.out.send(body.to_string()).is_err() {
            self.forget(id);
            return Err(DISCONNECTED.into());
        }
        Ok((id, rx))
    }

    /// Send without waiting for a reply.
    fn tell(&self, mut body: Value) {
        body["v"] = json!(1);
        body["id"] = json!(self.next.fetch_add(1, Ordering::Relaxed));
        let _ = self.out.send(body.to_string());
    }

    fn forget(&self, id: u64) {
        if let Some(w) = self
            .waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            w.remove(&id);
        }
    }
}

fn daemon_error(m: &Value) -> String {
    format!(
        "the daemon refused it ({}): {}",
        m["code"].as_str().unwrap_or("error"),
        m["message"].as_str().unwrap_or("no reason given")
    )
}

/// The model-facing account of a batch result.
pub fn summarize(r: &Value) -> CallResult {
    let status = r["status"].as_str().unwrap_or("unknown");
    let mut text = format!("batch {} {status}", r["id"].as_str().unwrap_or("?"));
    match status {
        "failed" | "diverged" => text.push_str(&format!(
            " at step {}: {}",
            r["step"],
            r["error"]["message"].as_str().unwrap_or("no detail")
        )),
        "denied" => text.push_str(&format!(
            " at step {}: it needs a human's approval, and it was declined or not given in time",
            r["step"]
        )),
        "rejected" => text.push_str(&format!(": {}", r["reason"].as_str().unwrap_or("?"))),
        "aborted" => text.push_str(&format!(" ({})", r["cause"].as_str().unwrap_or("stopped"))),
        _ => {}
    }
    text.push_str(&format!(" (snapshot generation {})", r["generation"]));
    for s in r["steps"].as_array().into_iter().flatten() {
        text.push_str(&format!(
            "\n  {} {} [{}] {} {:.1} ms",
            s["index"],
            s["op"].as_str().unwrap_or("?"),
            s["tier"].as_str().unwrap_or("-"),
            s["outcome"].as_str().unwrap_or("?"),
            s["elapsed_us"].as_f64().unwrap_or(0.0) / 1000.0
        ));
        if let Some(reason) = s["reason"].as_str() {
            text.push_str(&format!(": {reason}"));
        }
        if let Some(e) = s["error"]["message"].as_str() {
            text.push_str(&format!(" ({e})"));
        }
        // What a tool returned (secrets already redacted by the daemon).
        if let Some(out) = s.get("output") {
            let shown = serde_json::to_string(out).unwrap_or_default();
            let cut: String = shown.chars().take(MAX_OUTPUT_CHARS).collect();
            text.push_str(&format!("\n    → {cut}"));
            if cut.len() < shown.len() {
                text.push_str(" … (the whole output is in the structured result)");
            }
        }
    }
    if let Some(obs) = r.get("observation")
        && let Ok(snap) = serde_json::from_value::<Snapshot>(obs.clone())
    {
        text.push_str("\nThe screen now:\n");
        text.push_str(&snap.to_compact_text());
    }
    let result = if status == "completed" {
        CallResult::text(text)
    } else {
        CallResult::error(text)
    };
    result.with_structured(r.clone())
}

/// Step events as MCP progress: step `i` done is `i + 1` of the batch, a
/// pending human approval at step `i` is `i + 0.5`.
fn report(cx: &CallContext, m: &Value, total: usize) {
    let total = Some(total as f64);
    match m["event"].as_str() {
        Some("step") => {
            let i = m["index"].as_f64().unwrap_or(0.0);
            cx.progress(
                i + 1.0,
                total,
                Some(&format!(
                    "step {i}: {} [{}] {}",
                    m["op"].as_str().unwrap_or("?"),
                    m["tier"].as_str().unwrap_or("-"),
                    m["outcome"].as_str().unwrap_or("?")
                )),
            );
        }
        Some("confirm_pending") => {
            let i = m["step"].as_f64().unwrap_or(0.0);
            cx.progress(
                i + 0.5,
                total,
                Some(&format!(
                    "waiting for a human to approve on screen: {}",
                    m["summary"].as_str().unwrap_or("a Red action")
                )),
            );
        }
        _ => {}
    }
}

/// The tools, served by the daemon.
pub struct DaemonHost(Arc<State>);

struct State {
    socket: PathBuf,
    conn: tokio::sync::Mutex<Option<Arc<DaemonConn>>>,
    /// The daemon runs one batch per session at a time, and refuses to
    /// observe while one runs: calls queue here, a cancelled batch's
    /// included until it has stopped.
    turn: tokio::sync::Mutex<()>,
}

impl DaemonHost {
    pub fn new(socket: PathBuf) -> Self {
        Self(Arc::new(State {
            socket,
            conn: tokio::sync::Mutex::new(None),
            turn: tokio::sync::Mutex::new(()),
        }))
    }
}

impl State {
    /// The live session, (re)connecting if the daemon restarted.
    async fn conn(&self) -> Result<Arc<DaemonConn>, String> {
        let mut g = self.conn.lock().await;
        if let Some(c) = g.as_ref().filter(|c| c.alive()) {
            return Ok(c.clone());
        }
        let c = DaemonConn::open(&self.socket).await?;
        *g = Some(c.clone());
        Ok(c)
    }

    /// [`Self::conn`], unless the call is cancelled first.
    async fn conn_for(&self, cx: &CallContext) -> Result<Arc<DaemonConn>, String> {
        tokio::select! {
            c = self.conn() => c,
            () = cx.cancel.cancelled() => Err("cancelled while connecting to the daemon".into()),
        }
    }

    /// The call's turn, unless it is cancelled while it waits.
    async fn turn(&self, cx: &CallContext) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        tokio::select! {
            t = self.turn.lock() => Some(t),
            () = cx.cancel.cancelled() => None,
        }
    }

    async fn observe(self: Arc<Self>, cx: CallContext) -> CallResult {
        // After any batch of ours, a cancelled one too until it has
        // stopped: the daemon refuses to observe while a batch runs.
        let Some(_turn) = self.turn(&cx).await else {
            return CallResult::error("cancelled before it started");
        };
        let conn = match self.conn_for(&cx).await {
            Ok(c) => c,
            Err(e) => return CallResult::error(e),
        };
        let (id, mut rx) = match conn.request(json!({"type": "observe"})) {
            Ok(r) => r,
            Err(e) => return CallResult::error(e),
        };
        // A cancelled observe is not waited for: the daemon answers a
        // session's requests in order, so the next call still comes after
        // it.
        let reply = tokio::select! {
            r = rx.recv() => r,
            () = cx.cancel.cancelled() => {
                conn.forget(id);
                return CallResult::error("cancelled");
            }
        };
        conn.forget(id);
        match reply {
            Some(m) if m["type"] == "snapshot" => {
                CallResult::text(m["text"].as_str().unwrap_or_default())
                    .with_structured(m["snapshot"].clone())
            }
            Some(m) => CallResult::error(daemon_error(&m)),
            None => CallResult::error(DISCONNECTED),
        }
    }

    async fn batch(self: Arc<Self>, batch: Value, cx: CallContext) -> CallResult {
        let total = batch["actions"].as_array().map_or(1, Vec::len);
        let Some(_turn) = self.turn(&cx).await else {
            return CallResult::error("cancelled before it started");
        };
        let conn = match self.conn_for(&cx).await {
            Ok(c) => c,
            Err(e) => return CallResult::error(e),
        };
        let (id, mut rx) = match conn.request(json!({"type": "run_batch", "batch": batch})) {
            Ok(r) => r,
            Err(e) => return CallResult::error(e),
        };
        // Set once the call is cancelled: by then the batch must have
        // answered the abort with its result.
        let mut deadline: Option<tokio::time::Instant> = None;
        let result = loop {
            let overdue = async {
                match deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = cx.cancel.cancelled(), if deadline.is_none() => {
                    deadline = Some(tokio::time::Instant::now() + ABORT_GRACE);
                    conn.tell(json!({"type": "abort"}));
                }
                m = rx.recv() => match m {
                    Some(m) if m["type"] == "event" => report(&cx, &m, total),
                    Some(m) if m["type"] == "batch_result" => break summarize(&m["result"]),
                    Some(m) if m["type"] == "error" => break CallResult::error(daemon_error(&m)),
                    Some(_) => {}
                    None => break CallResult::error(DISCONNECTED),
                },
                // Ending the session stops its batch on the daemon.
                () = overdue => {
                    self.drop_conn(&conn).await;
                    break CallResult::error("the daemon did not stop the batch in time; its session was closed, which stops it");
                }
            }
        };
        conn.forget(id);
        result
    }

    /// Close this session (if it is still the current one): the daemon
    /// aborts a batch whose session ends.
    async fn drop_conn(&self, conn: &Arc<DaemonConn>) {
        let mut g = self.conn.lock().await;
        if g.as_ref().is_some_and(|c| Arc::ptr_eq(c, conn)) {
            *g = None;
        }
        conn.close();
    }
}

impl ToolHost for DaemonHost {
    fn tools(&self) -> Vec<Tool> {
        tools()
    }

    fn call(&self, name: &str, args: Map<String, Value>, cx: CallContext) -> ToolFuture {
        let host = self.0.clone();
        match name {
            OBSERVE => Box::pin(host.observe(cx)),
            RUN_BATCH => match args.get("actions") {
                Some(Value::Array(a)) if (1..=64).contains(&a.len()) => {
                    Box::pin(host.batch(Value::Object(args), cx))
                }
                _ => Box::pin(async {
                    CallResult::error(
                        "run_batch needs `actions`: an array of 1 to 64 actions (see the tool's description)",
                    )
                }),
            },
            GUIDE_HIGHLIGHT => {
                let Some(target) = args.get("target").filter(|t| t.is_object()).cloned() else {
                    return Box::pin(async {
                        CallResult::error("guide_highlight needs a `target` object")
                    });
                };
                let mut action = json!({"op": "highlight", "target": target});
                if let Some(label) = args.get("label") {
                    action["label"] = label.clone();
                }
                Box::pin(host.batch(json!({"mode": "guide", "actions": [action]}), cx))
            }
            other => {
                let other = other.to_string();
                Box::pin(async move { CallResult::error(format!("no tool named {other}")) })
            }
        }
    }
}

pub fn server_config() -> ServerConfig {
    ServerConfig {
        info: Implementation {
            name: "deskmage".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            title: Some("Deskmage".into()),
        },
        instructions: Some(format!("{INSTRUCTIONS} This computer runs {OS}.")),
        ttl_ms: 3_600_000,
    }
}

/// Serve MCP on this process's stdin and stdout until stdin closes.
pub async fn serve_stdio(socket: PathBuf) -> std::io::Result<()> {
    deskmage_mcp::server::serve(
        Arc::new(DaemonHost::new(socket)),
        server_config(),
        tokio::io::stdin(),
        tokio::io::stdout(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use tokio::io::AsyncBufReadExt;
    #[cfg(unix)]
    use tokio::sync::oneshot;

    /// A daemon that starts batches but ignores `abort`. It says when
    /// the session's socket closes.
    #[cfg(unix)]
    async fn stubborn_daemon(path: &Path) -> (oneshot::Receiver<()>, oneshot::Receiver<()>) {
        let (listener, _) = daemon::bind(path).await.unwrap();
        let (started_tx, started) = oneshot::channel();
        let (closed_tx, closed) = oneshot::channel();
        tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let (r, mut w) = s.into_split();
            let mut lines = tokio::io::BufReader::new(r).lines();
            let mut started_tx = Some(started_tx);
            while let Ok(Some(l)) = lines.next_line().await {
                let m: Value = serde_json::from_str(&l).unwrap();
                match m["type"].as_str() {
                    Some("hello") => {
                        let welcome = json!({"v": 1, "id": m["id"], "type": "welcome",
                            "server": "stub", "version": "0", "session": 1,
                            "protocol": {"major": 1, "minor": 0}});
                        w.write_all(format!("{welcome}\n").as_bytes())
                            .await
                            .unwrap();
                    }
                    Some("run_batch") => {
                        let _ = started_tx.take().map(|t| t.send(()));
                    }
                    _ => {}
                }
            }
            let _ = closed_tx.send(());
        });
        (started, closed)
    }

    /// A daemon that keeps the real one's rules: a session runs one batch
    /// at a time, and `observe` is refused as busy while it runs. A batch
    /// runs until the test finishes it; the daemon says when one starts,
    /// when it is asked to abort, and how it answered each observe.
    #[cfg(unix)]
    struct FakeDaemon {
        started: mpsc::UnboundedReceiver<()>,
        aborting: mpsc::UnboundedReceiver<()>,
        finish: mpsc::UnboundedSender<()>,
        observed: mpsc::UnboundedReceiver<&'static str>,
    }

    #[cfg(unix)]
    async fn fake_daemon(path: &Path) -> FakeDaemon {
        let (listener, _) = daemon::bind(path).await.unwrap();
        let (started_tx, started) = mpsc::unbounded_channel();
        let (aborting_tx, aborting) = mpsc::unbounded_channel();
        let (finish, mut finish_rx) = mpsc::unbounded_channel::<()>();
        let (observed_tx, observed) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((s, _)) = listener.accept().await {
                let (r, mut w) = s.into_split();
                let mut lines = tokio::io::BufReader::new(r).lines();
                let mut running: Option<Value> = None;
                loop {
                    let reply = tokio::select! {
                        l = lines.next_line() => {
                            let Ok(Some(l)) = l else { break };
                            let m: Value = serde_json::from_str(&l).unwrap();
                            let id = m["id"].clone();
                            match m["type"].as_str() {
                                Some("hello") => Some(json!({"v": 1, "id": id, "type": "welcome",
                                    "server": "fake", "version": "0", "session": 1,
                                    "protocol": {"major": 1, "minor": 0}})),
                                Some("run_batch") => {
                                    running = Some(id);
                                    let _ = started_tx.send(());
                                    None
                                }
                                Some("abort") => {
                                    let _ = aborting_tx.send(());
                                    None
                                }
                                Some("observe") if running.is_some() => {
                                    let _ = observed_tx.send("busy");
                                    Some(json!({"v": 1, "id": id, "type": "error", "code": "busy",
                                        "message": "another batch is already running"}))
                                }
                                Some("observe") => {
                                    let _ = observed_tx.send("snapshot");
                                    Some(json!({"v": 1, "id": id, "type": "snapshot",
                                        "text": "the screen", "snapshot": {"generation": 2}}))
                                }
                                _ => None,
                            }
                        }
                        Some(()) = finish_rx.recv(), if running.is_some() => {
                            Some(json!({"v": 1, "id": running.take(), "type": "batch_result",
                                "result": {"id": "b1", "status": "aborted", "cause": "client",
                                    "generation": 1, "steps": []}}))
                        }
                    };
                    if let Some(r) = reply {
                        w.write_all(format!("{r}\n").as_bytes()).await.unwrap();
                    }
                }
            }
        });
        FakeDaemon {
            started,
            aborting,
            finish,
            observed,
        }
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn observe_waits_for_a_cancelled_batch_to_stop_and_can_be_cancelled() {
        let dir = std::env::temp_dir().join(format!("odm-turn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut d = fake_daemon(&dir.join("d.sock")).await;
        let host = DaemonHost::new(dir.join("d.sock"));
        let actions = json!({"actions": [{"op": "wait_for", "target": {"label": "Done"}}]});
        let actions = actions.as_object().unwrap();

        // A batch is cancelled; while it stops, the agent observes.
        let cx = CallContext::detached();
        let cancel = cx.cancel.clone();
        let batch = tokio::spawn(host.call(RUN_BATCH, actions.clone(), cx));
        d.started.recv().await.unwrap();
        cancel.cancel();
        d.aborting.recv().await.unwrap();
        let mut observe = tokio::spawn(host.call(OBSERVE, Map::new(), CallContext::detached()));
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), &mut observe)
                .await
                .is_err(),
            "observe went to the daemon beside the stopping batch"
        );
        d.finish.send(()).unwrap();
        let b = batch.await.unwrap();
        assert!(b.text_content().contains("aborted"), "{}", b.text_content());
        let o = observe.await.unwrap();
        assert!(!o.is_error, "{}", o.text_content());
        assert_eq!(o.text_content(), "the screen");
        assert_eq!(d.observed.recv().await, Some("snapshot"));

        // An observe queued behind a batch stops waiting when cancelled,
        // and never reaches the daemon.
        let batch = tokio::spawn(host.call(RUN_BATCH, actions.clone(), CallContext::detached()));
        d.started.recv().await.unwrap();
        let cx = CallContext::detached();
        let cancel = cx.cancel.clone();
        let observe = tokio::spawn(host.call(OBSERVE, Map::new(), cx));
        cancel.cancel();
        let o = tokio::time::timeout(std::time::Duration::from_secs(1), observe)
            .await
            .expect("a cancelled observe stops waiting")
            .unwrap();
        assert!(o.is_error);
        assert!(
            o.text_content().contains("cancelled"),
            "{}",
            o.text_content()
        );
        d.finish.send(()).unwrap();
        batch.await.unwrap();
        let o = host
            .call(OBSERVE, Map::new(), CallContext::detached())
            .await;
        assert!(!o.is_error, "{}", o.text_content());
        assert_eq!(d.observed.recv().await, Some("snapshot"));
        assert!(
            d.observed.try_recv().is_err(),
            "the cancelled observe was sent"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_session_that_can_no_longer_send_is_replaced_and_keeps_no_waiter() {
        let dir = std::env::temp_dir().join(format!("odm-dead-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut d = fake_daemon(&dir.join("d.sock")).await;
        let host = DaemonHost::new(dir.join("d.sock"));
        // Its writer has stopped (a write failed), its reader has not.
        let (out, out_rx) = mpsc::unbounded_channel();
        drop(out_rx);
        let broken = Arc::new(DaemonConn {
            out,
            waiters: Arc::new(Mutex::new(Some(HashMap::new()))),
            next: AtomicU64::new(1),
            closer: tokio_util::sync::CancellationToken::new(),
        });
        assert!(!broken.alive());
        assert_eq!(
            broken.request(json!({"type": "observe"})).unwrap_err(),
            DISCONNECTED
        );
        assert!(broken.waiters.lock().unwrap().as_ref().unwrap().is_empty());
        *host.0.conn.lock().await = Some(broken.clone());
        let o = host
            .call(OBSERVE, Map::new(), CallContext::detached())
            .await;
        assert!(!o.is_error, "{}", o.text_content());
        assert_eq!(d.observed.recv().await, Some("snapshot"));
        let current = host.0.conn.lock().await.clone().unwrap();
        assert!(
            !Arc::ptr_eq(&current, &broken),
            "the broken session was reused"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_batch_that_ignores_its_abort_loses_its_session() {
        let dir = std::env::temp_dir().join(format!("odm-stub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("d.sock");
        let (started, closed) = stubborn_daemon(&path).await;
        let host = DaemonHost::new(path);
        let cx = CallContext::detached();
        let cancel = cx.cancel.clone();
        let args = json!({"actions": [{"op": "observe"}]});
        let call = tokio::spawn(host.call(RUN_BATCH, args.as_object().unwrap().clone(), cx));
        started.await.unwrap();
        let t = tokio::time::Instant::now();
        cancel.cancel();
        let r = call.await.unwrap();
        assert!(r.is_error);
        assert!(
            r.text_content().contains("session was closed"),
            "{}",
            r.text_content()
        );
        assert_eq!(t.elapsed(), ABORT_GRACE);
        closed.await.expect("the daemon saw the session end");
        // The next call opens a fresh session rather than reusing it.
        assert!(host.0.conn.lock().await.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_result_reads_well_and_errs_unless_completed() {
        let done = summarize(&json!({
            "id": "b1", "status": "completed", "generation": 4,
            "steps": [{"index": 0, "op": "press", "tier": "green", "outcome": "done",
                       "elapsed_us": 1500, "reason": "ui_click: button \"New Note\""}]
        }));
        assert!(!done.is_error);
        assert_eq!(
            done.text_content(),
            "batch b1 completed (snapshot generation 4)\n  0 press [green] done 1.5 ms: ui_click: button \"New Note\""
        );
        let stopped = summarize(&json!({
            "id": "b2", "status": "aborted", "cause": "double_escape", "generation": 4, "steps": []
        }));
        assert!(stopped.is_error);
        assert_eq!(
            stopped.text_content(),
            "batch b2 aborted (double_escape) (snapshot generation 4)"
        );
    }

    #[test]
    fn the_schema_offers_every_op_and_tool_and_results_show_tool_output() {
        let schema = run_batch_schema();
        let ops = &schema["properties"]["actions"]["items"]["properties"]["op"]["enum"];
        assert_eq!(ops, &json!(deskmage_core::action::OPS));
        let tools = &schema["properties"]["actions"]["items"]["properties"]["tool"];
        assert_eq!(
            tools["properties"]["name"]["enum"],
            json!(deskmage_core::shadow::TOOLS)
        );
        let r = summarize(&json!({
            "id": "b3", "status": "completed", "generation": 1,
            "steps": [{"index": 0, "op": "tool", "tier": "green", "outcome": "done",
                       "elapsed_us": 300, "reason": "read: a.txt",
                       "output": {"text": "hello", "truncated": false}}]
        }));
        assert!(
            r.text_content()
                .ends_with(r#"→ {"text":"hello","truncated":false}"#),
            "{}",
            r.text_content()
        );
    }

    // `own_uid` asks a socket pair, which needs the runtime.
    #[cfg(unix)]
    #[tokio::test]
    async fn sockets_that_are_not_ours_are_refused() {
        let owner = daemon::own_uid().unwrap();
        let dir = std::env::temp_dir().join(format!("odm-perm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = check_socket(&dir.join("d.sock"), owner).unwrap_err();
        assert!(e.contains("mode 700"), "{e}");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(dir.join("d.sock"), b"").unwrap();
        let e = check_socket(&dir.join("d.sock"), owner).unwrap_err();
        assert!(e.contains("not a socket"), "{e}");
        let e = check_socket(&dir.join("absent.sock"), owner).unwrap_err();
        assert!(e.contains("deskmage daemon"), "{e}");
        let link = std::env::temp_dir().join(format!("odm-link-{}", std::process::id()));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        let e = check_socket(&link.join("d.sock"), owner).unwrap_err();
        assert!(e.contains("symlinks"), "{e}");
        let e = check_socket(&dir.join("d.sock"), owner + 1).unwrap_err();
        assert!(e.contains("owned by uid"), "{e}");
        let _ = std::fs::remove_file(&link);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
