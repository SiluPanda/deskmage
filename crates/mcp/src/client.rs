//! The MCP client. It talks to a server it spawns over stdio, or over any
//! byte stream, in whichever era of the protocol the server speaks.
//!
//! Era detection follows the 2026-07-28 revision's advice:
//! 1. Probe with `server/discover`.
//! 2. A discovery result means a 2026-07-28 server. So does an
//!    "unsupported protocol version" error, but then there is no version
//!    in common.
//! 3. Any other error, or silence until the probe times out, means a 2025
//!    server, so fall back to the `initialize` handshake.
//!
//! Dropping a request's future cancels it: the server gets
//! `notifications/cancelled`, so wrapping a call in
//! `tokio::time::timeout` really stops the work.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

use crate::jsonrpc::{self, ErrorObject, Id, METHOD_NOT_FOUND, Message};
use crate::lines::{self, Line};
use crate::types::{
    CallResult, Implementation, LATEST, LEGACY_VERSIONS, META_CLIENT_CAPABILITIES,
    META_CLIENT_INFO, META_PROTOCOL_VERSION, META_SERVER_INFO, Tool, UNSUPPORTED_PROTOCOL_VERSION,
};

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("could not start the server: {0}")]
    Spawn(std::io::Error),
    #[error("the server closed the connection{0}")]
    Closed(String),
    #[error("{0}")]
    Rpc(ErrorObject),
    #[error("timed out waiting for {0}")]
    Timeout(String),
    #[error("the server broke the protocol: {0}")]
    Protocol(String),
    #[error("no protocol version in common: {0}")]
    Incompatible(String),
}

#[derive(Clone, Debug)]
pub struct ClientOptions {
    pub info: Implementation,
    /// How long `server/discover` may go unanswered before the server is
    /// taken for a 2025 one.
    pub probe_timeout: Duration,
    /// The limit for requests other than tool calls. Tool calls have none:
    /// they may wait on a human. Bound them by dropping the future.
    pub request_timeout: Duration,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            info: Implementation::new("deskmage", env!("CARGO_PKG_VERSION")),
            probe_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(30),
        }
    }
}

/// Which protocol era the server speaks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Era {
    /// 2026-07-28: the version rides in every request; no handshake.
    Modern,
    /// The `initialize` handshake, at this version.
    Legacy(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProgressUpdate {
    pub progress: f64,
    pub total: Option<f64>,
    pub message: Option<String>,
}

type Reply = Result<Value, ErrorObject>;

struct Inner {
    /// `None` once the client shuts down: closes the server's input.
    out: Mutex<Option<mpsc::UnboundedSender<String>>>,
    /// `None` once the connection is closed.
    pending: Mutex<Option<HashMap<Id, oneshot::Sender<Reply>>>>,
    progress: Mutex<HashMap<String, mpsc::UnboundedSender<ProgressUpdate>>>,
    next_id: AtomicI64,
    stderr: Arc<Mutex<VecDeque<String>>>,
    /// Why the connection was given up while the server was still talking:
    /// after a message that could not be read, a reply may be lost and the
    /// stream is no longer to be trusted.
    broken: Mutex<Option<String>>,
}

impl Inner {
    fn send(&self, m: &Message) -> bool {
        match &*self.out.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(tx) => tx.send(jsonrpc::encode(m)).is_ok(),
            None => false,
        }
    }

    fn closed_error(&self) -> ClientError {
        if let Some(why) = &*self.broken.lock().unwrap_or_else(|e| e.into_inner()) {
            return ClientError::Protocol(why.clone());
        }
        let tail = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
        if tail.is_empty() {
            ClientError::Closed(String::new())
        } else {
            let lines: Vec<&str> = tail.iter().map(String::as_str).collect();
            ClientError::Closed(format!("; its stderr ended with:\n{}", lines.join("\n")))
        }
    }

    fn resolve(&self, id: &Id, reply: Reply) {
        let tx = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .and_then(|p| p.remove(id));
        if let Some(tx) = tx {
            let _ = tx.send(reply);
        }
    }
}

/// Removes an abandoned request, and tells the server unless asked not to.
struct Outstanding<'a> {
    inner: &'a Inner,
    id: Id,
    cancel_on_drop: bool,
    progress_token: Option<String>,
    done: bool,
}

impl Drop for Outstanding<'_> {
    fn drop(&mut self) {
        if let Some(t) = &self.progress_token {
            self.inner
                .progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(t);
        }
        if self.done {
            return;
        }
        let removed = self
            .inner
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .and_then(|p| p.remove(&self.id))
            .is_some();
        if removed && self.cancel_on_drop {
            let mut params = Map::new();
            params.insert("requestId".into(), json!(self.id));
            params.insert("reason".into(), json!("the client stopped waiting"));
            self.inner.send(&Message::Notification {
                method: "notifications/cancelled".into(),
                params: Some(params),
            });
        }
    }
}

async fn request(
    inner: &Inner,
    method: &str,
    params: Map<String, Value>,
    timeout: Option<Duration>,
    cancel_on_drop: bool,
    progress: Option<mpsc::UnboundedSender<ProgressUpdate>>,
) -> Result<Value, ClientError> {
    let n = inner.next_id.fetch_add(1, Ordering::Relaxed);
    let id = Id::Num(n);
    let (tx, rx) = oneshot::channel();
    match inner
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
    {
        Some(p) => {
            p.insert(id.clone(), tx);
        }
        None => return Err(inner.closed_error()),
    }
    let mut params = params;
    let progress_token = progress.map(|sink| {
        let token = format!("p{n}");
        inner
            .progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token.clone(), sink);
        if let Value::Object(meta) = params.entry("_meta").or_insert_with(|| json!({})) {
            meta.insert("progressToken".into(), json!(token));
        }
        token
    });
    let mut guard = Outstanding {
        inner,
        id: id.clone(),
        cancel_on_drop,
        progress_token,
        done: false,
    };
    if !inner.send(&Message::Request {
        id,
        method: method.into(),
        params: Some(params),
    }) {
        return Err(inner.closed_error());
    }
    let reply = match timeout {
        Some(d) => tokio::time::timeout(d, rx)
            .await
            .map_err(|_| ClientError::Timeout(method.to_string()))?,
        None => rx.await,
    };
    guard.done = true;
    match reply {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(ClientError::Rpc(e)),
        Err(_) => Err(inner.closed_error()),
    }
}

async fn read_loop<R: AsyncRead + Unpin>(inner: Arc<Inner>, reader: R) {
    let mut r = BufReader::new(reader);
    loop {
        let line = match lines::read_line(&mut r, lines::MAX_LINE).await {
            Ok(Some(Line::Text(t))) => t,
            // It could have been the reply to a call that would then wait
            // forever (tool calls have no time limit): give up on the
            // connection, and every waiting call learns why.
            Ok(Some(Line::TooLong)) => {
                *inner.broken.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!(
                    "it sent a message over {} MiB",
                    lines::MAX_LINE >> 20
                ));
                // Closing its input asks it to exit.
                inner.out.lock().unwrap_or_else(|e| e.into_inner()).take();
                break;
            }
            Ok(None) | Err(_) => break,
        };
        match jsonrpc::decode(&line) {
            Ok(Message::Response { id, result }) => inner.resolve(&id, Ok(result)),
            Ok(Message::Error {
                id: Some(id),
                error,
            }) => inner.resolve(&id, Err(error)),
            Ok(Message::Notification { method, params }) if method == "notifications/progress" => {
                let Some(p) = params else { continue };
                let token = match p.get("progressToken") {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                    None => continue,
                };
                let Some(progress) = p.get("progress").and_then(Value::as_f64) else {
                    continue;
                };
                let update = ProgressUpdate {
                    progress,
                    total: p.get("total").and_then(Value::as_f64),
                    message: p.get("message").and_then(Value::as_str).map(str::to_string),
                };
                if let Some(sink) = inner
                    .progress
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&token)
                {
                    let _ = sink.send(update);
                }
            }
            // Servers of the 2025 revisions may ask things of a client. This
            // one declares no capabilities, so it answers only pings.
            Ok(Message::Request { id, method, .. }) => {
                let reply = if method == "ping" {
                    Message::Response {
                        id,
                        result: json!({}),
                    }
                } else {
                    Message::Error {
                        id: Some(id),
                        error: ErrorObject::new(
                            METHOD_NOT_FOUND,
                            "this client offers no capabilities",
                        ),
                    }
                };
                inner.send(&reply);
            }
            _ => {}
        }
    }
    // Every waiting request now sees the connection closed.
    inner
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    inner
        .progress
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// The longest stderr line kept, and how many are kept.
const STDERR_LINE: usize = 4096;
const STDERR_LINES: usize = 20;

/// Read a server's stderr to its end, keeping its last lines, each bounded:
/// a server that writes without newlines cannot make this hold more than
/// [`STDERR_LINES`] × [`STDERR_LINE`] bytes, and bytes that are not UTF-8
/// do not stop the draining (a full pipe would block the server).
async fn drain_stderr<R: AsyncRead + Unpin>(stderr: R, tail: Arc<Mutex<VecDeque<String>>>) {
    let mut r = BufReader::new(stderr);
    while let Ok(Some(line)) = lines::read_line(&mut r, STDERR_LINE).await {
        let line = match line {
            Line::Text(t) => t,
            Line::TooLong => format!("(a line over {STDERR_LINE} bytes, not kept)"),
        };
        let mut t = tail.lock().unwrap_or_else(|e| e.into_inner());
        if t.len() == STDERR_LINES {
            t.pop_front();
        }
        t.push_back(line);
    }
}

pub struct Client {
    inner: Arc<Inner>,
    /// This client, as it introduces itself.
    info: Implementation,
    era: Era,
    server_info: Option<Implementation>,
    instructions: Option<String>,
    request_timeout: Duration,
    child: Option<Child>,
}

impl Client {
    /// Start a server process and connect to it over its stdin and stdout.
    /// Its stderr is drained, and its last lines are kept for errors.
    pub async fn spawn(mut cmd: Command, opts: ClientOptions) -> Result<Client, ClientError> {
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(ClientError::Spawn)?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(ClientError::Spawn(std::io::Error::other("no stdio pipes")));
        };
        let tail: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let drained = tokio::spawn(drain_stderr(stderr, tail.clone()));
        match Self::start(stdout, stdin, opts, tail.clone()).await {
            Ok(mut client) => {
                client.child = Some(child);
                Ok(client)
            }
            Err(ClientError::Closed(_)) => {
                // It died: let its last words arrive before reporting.
                let _ = tokio::time::timeout(Duration::from_secs(1), drained).await;
                let lines: Vec<String> = tail
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .cloned()
                    .collect();
                Err(ClientError::Closed(if lines.is_empty() {
                    String::new()
                } else {
                    format!("; its stderr ended with:\n{}", lines.join("\n"))
                }))
            }
            Err(e) => Err(e),
        }
    }

    /// Connect over a byte stream.
    pub async fn connect<R, W>(
        reader: R,
        writer: W,
        opts: ClientOptions,
    ) -> Result<Client, ClientError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::start(reader, writer, opts, Arc::default()).await
    }

    async fn start<R, W>(
        reader: R,
        writer: W,
        opts: ClientOptions,
        stderr: Arc<Mutex<VecDeque<String>>>,
    ) -> Result<Client, ClientError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out, mut out_rx) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            let mut w = writer;
            while let Some(line) = out_rx.recv().await {
                let ok = w.write_all(line.as_bytes()).await.is_ok()
                    && w.write_all(b"\n").await.is_ok()
                    && w.flush().await.is_ok();
                if !ok {
                    break;
                }
            }
            // Closing the server's input asks it to exit.
            let _ = w.shutdown().await;
        });
        let inner = Arc::new(Inner {
            out: Mutex::new(Some(out)),
            pending: Mutex::new(Some(HashMap::new())),
            progress: Mutex::default(),
            next_id: AtomicI64::new(1),
            stderr,
            broken: Mutex::default(),
        });
        tokio::spawn(read_loop(inner.clone(), reader));
        let mut client = Client {
            inner,
            info: opts.info.clone(),
            era: Era::Modern,
            server_info: None,
            instructions: None,
            request_timeout: opts.request_timeout,
            child: None,
        };
        client.handshake(&opts).await?;
        Ok(client)
    }

    fn modern_meta(info: &Implementation) -> Value {
        json!({
            META_PROTOCOL_VERSION: LATEST,
            META_CLIENT_CAPABILITIES: {},
            META_CLIENT_INFO: info,
        })
    }

    async fn handshake(&mut self, opts: &ClientOptions) -> Result<(), ClientError> {
        let mut probe = Map::new();
        probe.insert("_meta".into(), Self::modern_meta(&opts.info));
        let discovered = request(
            &self.inner,
            "server/discover",
            probe,
            Some(opts.probe_timeout),
            false,
            None,
        )
        .await;
        match discovered {
            Ok(d) => {
                let versions: Vec<&str> = d["supportedVersions"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if !versions.contains(&LATEST) {
                    return Err(ClientError::Incompatible(format!(
                        "the server speaks {versions:?}, this client {LATEST}"
                    )));
                }
                self.era = Era::Modern;
                self.server_info =
                    serde_json::from_value(d["_meta"][META_SERVER_INFO].clone()).ok();
                self.instructions = d["instructions"].as_str().map(str::to_string);
                Ok(())
            }
            // A 2026 server, but not our version: falling back to
            // `initialize` would be wrong, so stop here.
            Err(ClientError::Rpc(e)) if e.code == UNSUPPORTED_PROTOCOL_VERSION => {
                Err(ClientError::Incompatible(format!(
                    "the server supports {}",
                    e.data
                        .map_or_else(|| "other versions".into(), |d| d["supported"].to_string())
                )))
            }
            Err(ClientError::Rpc(_) | ClientError::Timeout(_)) => self.initialize(opts).await,
            Err(e) => Err(e),
        }
    }

    async fn initialize(&mut self, opts: &ClientOptions) -> Result<(), ClientError> {
        let mut params = Map::new();
        params.insert("protocolVersion".into(), json!(LEGACY_VERSIONS[0]));
        params.insert("capabilities".into(), json!({}));
        params.insert("clientInfo".into(), json!(opts.info));
        // `initialize` must never be cancelled.
        let r = request(
            &self.inner,
            "initialize",
            params,
            Some(opts.request_timeout),
            false,
            None,
        )
        .await?;
        let version = r["protocolVersion"].as_str().unwrap_or_default();
        let Some(v) = LEGACY_VERSIONS.iter().find(|v| **v == version) else {
            return Err(ClientError::Incompatible(format!(
                "the server answered initialize with {version:?}"
            )));
        };
        self.era = Era::Legacy(v.to_string());
        self.server_info = serde_json::from_value(r["serverInfo"].clone()).ok();
        self.instructions = r["instructions"].as_str().map(str::to_string);
        self.inner.send(&Message::Notification {
            method: "notifications/initialized".into(),
            params: None,
        });
        Ok(())
    }

    pub fn era(&self) -> &Era {
        &self.era
    }

    pub fn server_info(&self) -> Option<&Implementation> {
        self.server_info.as_ref()
    }

    pub fn instructions(&self) -> Option<&str> {
        self.instructions.as_deref()
    }

    /// The server's last stderr lines (spawned servers only).
    pub fn stderr_tail(&self) -> Vec<String> {
        self.inner
            .stderr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// The era's `_meta` keys added to the caller's own (a progress token,
    /// a trace id): the protocol keys are this client's to state, the rest
    /// are kept.
    fn with_meta(&self, mut params: Map<String, Value>) -> Map<String, Value> {
        if self.era == Era::Modern {
            let Value::Object(ours) = Self::modern_meta(&self.info) else {
                unreachable!("modern_meta is an object")
            };
            match params.get_mut("_meta") {
                Some(Value::Object(theirs)) => theirs.extend(ours),
                // `_meta` must be an object: one that is not is replaced.
                _ => {
                    params.insert("_meta".into(), Value::Object(ours));
                }
            }
        }
        params
    }

    /// Any request, with the era's `_meta` added.
    pub async fn request(
        &self,
        method: &str,
        params: Map<String, Value>,
    ) -> Result<Value, ClientError> {
        let params = self.with_meta(params);
        request(
            &self.inner,
            method,
            params,
            Some(self.request_timeout),
            true,
            None,
        )
        .await
    }

    /// Every tool, following pagination.
    pub async fn list_tools(&self) -> Result<Vec<Tool>, ClientError> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..100 {
            let mut params = Map::new();
            if let Some(c) = &cursor {
                params.insert("cursor".into(), json!(c));
            }
            let r = self.request("tools/list", params).await?;
            let page: Vec<Tool> = serde_json::from_value(r["tools"].clone())
                .map_err(|e| ClientError::Protocol(format!("tools/list: {e}")))?;
            tools.extend(page);
            match r["nextCursor"].as_str() {
                Some(c) if !c.is_empty() => cursor = Some(c.to_string()),
                _ => return Ok(tools),
            }
        }
        Err(ClientError::Protocol(
            "tools/list never stops paging".into(),
        ))
    }

    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<CallResult, ClientError> {
        self.call(name, arguments, None).await
    }

    /// [`call_tool`](Self::call_tool), with the server's progress reports
    /// sent to `progress` while it runs.
    pub async fn call_tool_with_progress(
        &self,
        name: &str,
        arguments: Value,
        progress: mpsc::UnboundedSender<ProgressUpdate>,
    ) -> Result<CallResult, ClientError> {
        self.call(name, arguments, Some(progress)).await
    }

    async fn call(
        &self,
        name: &str,
        arguments: Value,
        progress: Option<mpsc::UnboundedSender<ProgressUpdate>>,
    ) -> Result<CallResult, ClientError> {
        let mut params = Map::new();
        params.insert("name".into(), json!(name));
        params.insert("arguments".into(), arguments);
        let params = self.with_meta(params);
        let r = request(&self.inner, "tools/call", params, None, true, progress).await?;
        if r["resultType"] == "input_required" {
            return Err(ClientError::Protocol(
                "the server asked for input this client does not provide".into(),
            ));
        }
        serde_json::from_value(r).map_err(|e| ClientError::Protocol(format!("tools/call: {e}")))
    }

    /// Close the server's input and wait for it to exit: two seconds, then
    /// it is killed. Returns its exit status (spawned servers only).
    pub async fn shutdown(mut self) -> Option<std::process::ExitStatus> {
        self.inner
            .out
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let mut child = self.child.take()?;
        match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
            Ok(Ok(status)) => Some(status),
            _ => {
                let _ = child.start_kill();
                child.wait().await.ok()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{CallContext, ServerConfig, ToolFuture, ToolHost, serve};
    use tokio::io::AsyncBufReadExt;
    use tokio::io::DuplexStream;

    struct Host {
        cancelled: mpsc::UnboundedSender<()>,
    }

    impl ToolHost for Host {
        fn tools(&self) -> Vec<Tool> {
            ["echo", "wait", "count"]
                .iter()
                .map(|n| Tool {
                    name: n.to_string(),
                    title: None,
                    description: None,
                    input_schema: json!({"type": "object"}),
                    output_schema: None,
                    annotations: None,
                })
                .collect()
        }

        fn call(&self, name: &str, args: Map<String, Value>, cx: CallContext) -> ToolFuture {
            let (name, cancelled) = (name.to_string(), self.cancelled.clone());
            Box::pin(async move {
                match name.as_str() {
                    "echo" => CallResult::text("ok").with_structured(Value::Object(args)),
                    "wait" => {
                        cx.cancel.cancelled().await;
                        let _ = cancelled.send(());
                        CallResult::text("cancelled")
                    }
                    _ => {
                        for i in 1..=3 {
                            cx.progress(f64::from(i), Some(3.0), Some("counting"));
                        }
                        CallResult::text("counted")
                    }
                }
            })
        }
    }

    fn opts() -> ClientOptions {
        ClientOptions {
            probe_timeout: Duration::from_millis(300),
            ..ClientOptions::default()
        }
    }

    async fn against_our_server() -> (Client, mpsc::UnboundedReceiver<()>) {
        let (a, b) = tokio::io::duplex(1 << 16);
        let (sr, sw) = tokio::io::split(b);
        let (tx, rx) = mpsc::unbounded_channel();
        let config = ServerConfig {
            info: Implementation::new("ours", "9.9"),
            instructions: Some("Observe first.".into()),
            ttl_ms: 1000,
        };
        tokio::spawn(serve(Arc::new(Host { cancelled: tx }), config, sr, sw));
        let (cr, cw) = tokio::io::split(a);
        (Client::connect(cr, cw, opts()).await.unwrap(), rx)
    }

    /// A scripted server: `answer` maps each request to its reply (or
    /// none). Requests it saw are sent to the returned channel.
    fn scripted(
        answer: impl Fn(&str, &Value) -> Option<Value> + Send + 'static,
    ) -> (DuplexStream, mpsc::UnboundedReceiver<Value>) {
        let (a, b) = tokio::io::duplex(1 << 16);
        let (seen_tx, seen) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(b);
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let v: Value = serde_json::from_str(&l).unwrap();
                let _ = seen_tx.send(v.clone());
                let Some(method) = v["method"].as_str() else {
                    continue;
                };
                if v.get("id").is_none() {
                    continue;
                }
                if let Some(reply) = answer(method, &v["params"]) {
                    let mut msg = json!({"jsonrpc": "2.0", "id": v["id"]});
                    if reply.get("code").is_some() {
                        msg["error"] = reply;
                    } else {
                        msg["result"] = reply;
                    }
                    w.write_all(format!("{msg}\n").as_bytes()).await.unwrap();
                }
            }
        });
        (a, seen)
    }

    fn legacy_answers(method: &str, params: &Value) -> Option<Value> {
        match method {
            "initialize" => Some(json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "old-server", "version": "1"},
            })),
            "tools/list" => {
                assert!(
                    params.get("_meta").is_none(),
                    "no 2026 _meta for a 2025 server"
                );
                Some(json!({"tools": [{"name": "t", "inputSchema": {"type": "object"}}]}))
            }
            "tools/call" => Some(json!({"content": [{"type": "text", "text": "done"}]})),
            _ => Some(json!({"code": -32601, "message": "Method not found"})),
        }
    }

    #[tokio::test]
    async fn speaks_the_current_revision_to_a_current_server() {
        let (c, mut cancelled) = against_our_server().await;
        assert_eq!(c.era(), &Era::Modern);
        assert_eq!(c.server_info().unwrap().name, "ours");
        assert_eq!(c.instructions(), Some("Observe first."));
        let names: Vec<String> = c
            .list_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(names, ["echo", "wait", "count"]);
        let r = c.call_tool("echo", json!({"x": [1, 2]})).await.unwrap();
        assert!(!r.is_error);
        assert_eq!(r.text_content(), "ok");
        assert_eq!(r.structured_content, Some(json!({"x": [1, 2]})));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let r = c
            .call_tool_with_progress("count", json!({}), tx)
            .await
            .unwrap();
        assert_eq!(r.text_content(), "counted");
        let mut seen = Vec::new();
        while let Ok(p) = rx.try_recv() {
            seen.push(p.progress);
        }
        assert_eq!(seen, [1.0, 2.0, 3.0]);
        match c.call_tool("missing", json!({})).await {
            Err(ClientError::Rpc(e)) => assert_eq!(e.code, crate::jsonrpc::INVALID_PARAMS),
            other => panic!("{other:?}"),
        }
        // Giving up on a call cancels it on the server.
        let gave_up =
            tokio::time::timeout(Duration::from_millis(50), c.call_tool("wait", json!({}))).await;
        assert!(gave_up.is_err());
        cancelled
            .recv()
            .await
            .expect("the server cancelled the call");
        assert!(c.call_tool("echo", json!({})).await.is_ok(), "still usable");
    }

    #[tokio::test]
    async fn falls_back_to_initialize_for_a_2025_server() {
        let (io, mut seen) = scripted(legacy_answers);
        let (r, w) = tokio::io::split(io);
        let c = Client::connect(r, w, opts()).await.unwrap();
        assert_eq!(c.era(), &Era::Legacy("2025-11-25".into()));
        assert_eq!(c.server_info().unwrap().name, "old-server");
        assert_eq!(c.list_tools().await.unwrap()[0].name, "t");
        assert_eq!(
            c.call_tool("t", json!({})).await.unwrap().text_content(),
            "done"
        );
        let methods: Vec<String> = std::iter::from_fn(|| seen.try_recv().ok())
            .map(|v| v["method"].as_str().unwrap_or("").to_string())
            .collect();
        assert_eq!(
            methods,
            [
                "server/discover",
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/call"
            ]
        );
    }

    #[tokio::test]
    async fn a_silent_probe_also_means_a_2025_server() {
        let (io, _seen) = scripted(|m, p| {
            (m != "server/discover")
                .then(|| legacy_answers(m, p))
                .flatten()
        });
        let (r, w) = tokio::io::split(io);
        let t = std::time::Instant::now();
        let c = Client::connect(r, w, opts()).await.unwrap();
        assert_eq!(c.era(), &Era::Legacy("2025-11-25".into()));
        assert!(
            t.elapsed() >= Duration::from_millis(300),
            "waited for the probe"
        );
    }

    #[tokio::test]
    async fn a_callers_meta_is_kept_beside_the_protocol_keys() {
        let (io, mut seen) = scripted(|m, _| match m {
            "server/discover" => Some(json!({"supportedVersions": [LATEST]})),
            _ => Some(json!({})),
        });
        let (r, w) = tokio::io::split(io);
        let c = Client::connect(r, w, opts()).await.unwrap();
        assert_eq!(c.era(), &Era::Modern);
        let mut params = Map::new();
        params.insert(
            "_meta".into(),
            json!({"trace": "t-1", META_PROTOCOL_VERSION: "1999-01-01"}),
        );
        c.request("custom/ping", params).await.unwrap();
        let sent = loop {
            let v = seen.recv().await.unwrap();
            if v["method"] == "custom/ping" {
                break v;
            }
        };
        let meta = &sent["params"]["_meta"];
        assert_eq!(meta["trace"], "t-1", "{meta}");
        assert_eq!(meta[META_PROTOCOL_VERSION], LATEST, "{meta}");
        assert!(meta.get(META_CLIENT_INFO).is_some(), "{meta}");
    }

    #[tokio::test]
    async fn a_reply_too_long_to_read_fails_the_call_instead_of_hanging_it() {
        let (io, _seen) = scripted(|m, _| match m {
            "server/discover" => Some(json!({"supportedVersions": [LATEST]})),
            "tools/call" => Some(json!({"content": "x".repeat(lines::MAX_LINE)})),
            _ => Some(json!({})),
        });
        let (r, w) = tokio::io::split(io);
        let c = Client::connect(r, w, opts()).await.unwrap();
        // The server stays connected: before, the unread reply left the
        // call (which has no time limit) waiting forever.
        let call = tokio::time::timeout(Duration::from_secs(60), c.call_tool("big", json!({})))
            .await
            .expect("the call ended");
        match call {
            Err(ClientError::Protocol(why)) => assert!(why.contains("MiB"), "{why}"),
            other => panic!("{other:?}"),
        }
        // The connection is given up for good, and says why.
        assert!(matches!(
            c.call_tool("echo", json!({})).await,
            Err(ClientError::Protocol(_))
        ));
    }

    #[tokio::test]
    async fn stderr_lines_are_kept_bounded_and_draining_survives_bad_bytes() {
        let tail: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let mut input = b"first\n".to_vec();
        input.extend(std::iter::repeat_n(b'x', 1 << 20));
        input.extend(b"\nnot utf-8: \xff\xfe\n");
        for i in 0..30 {
            input.extend(format!("line {i}\n").as_bytes());
        }
        drain_stderr(&input[..], tail.clone()).await;
        let kept: Vec<String> = tail.lock().unwrap().iter().cloned().collect();
        assert_eq!(kept.len(), STDERR_LINES);
        assert!(kept.iter().all(|l| l.len() <= STDERR_LINE));
        assert_eq!(kept.last().unwrap(), "line 29");
        // A shorter stream keeps the marker and the bytes that were not
        // UTF-8, and goes on past them.
        let tail: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let mut input = std::iter::repeat_n(b'x', 1 << 20).collect::<Vec<u8>>();
        input.extend(b"\n\xffbad\nafter\n");
        drain_stderr(&input[..], tail.clone()).await;
        let kept: Vec<String> = tail.lock().unwrap().iter().cloned().collect();
        assert_eq!(kept.len(), 3, "{kept:?}");
        assert!(kept[0].contains("not kept"), "{kept:?}");
        assert!(kept[1].ends_with("bad"), "{kept:?}");
        assert_eq!(kept[2], "after");
    }

    #[tokio::test]
    async fn a_2026_server_without_our_version_is_not_retried_as_2025() {
        let (io, mut seen) = scripted(|m, _| match m {
            "server/discover" => Some(
                json!({"code": UNSUPPORTED_PROTOCOL_VERSION, "message": "Unsupported protocol version", "data": {"supported": ["2027-01-01"], "requested": LATEST}}),
            ),
            _ => panic!("must not fall back"),
        });
        let (r, w) = tokio::io::split(io);
        match Client::connect(r, w, opts()).await {
            Err(ClientError::Incompatible(why)) => assert!(why.contains("2027-01-01"), "{why}"),
            Err(e) => panic!("{e}"),
            Ok(_) => panic!("connected"),
        }
        assert_eq!(seen.recv().await.unwrap()["method"], "server/discover");
    }

    #[tokio::test]
    async fn a_server_that_dies_is_reported_with_its_stderr() {
        #[cfg(unix)]
        let cmd = {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", "echo 'fatal: no config' >&2; exit 3"]);
            cmd
        };
        #[cfg(windows)]
        let cmd = {
            let mut cmd = Command::new("cmd");
            cmd.arg("/C").raw_arg("echo fatal: no config 1>&2 & exit 3");
            cmd
        };
        match Client::spawn(cmd, opts()).await {
            Err(ClientError::Closed(detail)) => {
                assert!(detail.contains("fatal: no config"), "{detail}")
            }
            Err(e) => panic!("{e}"),
            Ok(_) => panic!("connected"),
        }
    }

    #[tokio::test]
    async fn the_client_answers_a_servers_ping() {
        let (a, b) = tokio::io::duplex(1 << 16);
        let (cr, cw) = tokio::io::split(a);
        let server = tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(b);
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let v: Value = serde_json::from_str(&l).unwrap();
                match v["method"].as_str() {
                    Some("server/discover") => {
                        let reply = json!({"jsonrpc": "2.0", "id": v["id"], "error": {"code": -32601, "message": "no"}});
                        w.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                    }
                    Some("initialize") => {
                        // Ask the client something before answering.
                        w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":\"s1\",\"method\":\"ping\"}\n")
                            .await
                            .unwrap();
                        w.write_all(
                            b"{\"jsonrpc\":\"2.0\",\"id\":\"s2\",\"method\":\"roots/list\"}\n",
                        )
                        .await
                        .unwrap();
                        let reply = json!({"jsonrpc": "2.0", "id": v["id"], "result": {"protocolVersion": "2025-06-18", "capabilities": {}, "serverInfo": {"name": "asker", "version": "1"}}});
                        w.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                    }
                    _ if v["id"] == "s1" => {
                        return (v.clone(), lines.next_line().await.unwrap().unwrap());
                    }
                    _ => {}
                }
            }
            panic!("no answer to the ping");
        });
        let c = Client::connect(cr, cw, opts()).await.unwrap();
        assert_eq!(c.era(), &Era::Legacy("2025-06-18".into()));
        let (ping_reply, roots_reply) = server.await.unwrap();
        assert_eq!(ping_reply["result"], json!({}));
        let roots: Value = serde_json::from_str(&roots_reply).unwrap();
        assert_eq!(roots["id"], "s2");
        assert_eq!(roots["error"]["code"], METHOD_NOT_FOUND);
    }
}
