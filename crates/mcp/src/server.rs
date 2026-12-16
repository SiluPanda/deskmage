//! The MCP server: tools over line-delimited JSON-RPC (stdio).
//!
//! It serves both eras of the protocol on one connection:
//!
//! * **2026-07-28** (the current revision): no handshake. Every request
//!   carries its protocol version and the client's capabilities in
//!   `_meta`. `server/discover` describes the server, and every result
//!   carries `resultType`.
//! * **2025-11-25 and 2025-06-18**: the `initialize` handshake negotiates
//!   a version, and later requests omit `_meta`.
//!
//! The protocol layer validates the request's shape: method, version,
//! tool name, and that the arguments form an object. The [`ToolHost`] does
//! the work, and a tool's own failures come back as results with
//! `isError`, so a model can read and correct them. Cancelling a request
//! cancels its [`CallContext`], and no response is sent for it. Progress
//! goes out only when the client asked for it, and only increasing.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::jsonrpc::{
    self, ErrorObject, INVALID_PARAMS, INVALID_REQUEST, Id, METHOD_NOT_FOUND, Message, PARSE_ERROR,
};
use crate::lines::{self, Line};
use crate::types::{
    CallResult, Implementation, LATEST, LEGACY_VERSIONS, META_CLIENT_CAPABILITIES,
    META_PROTOCOL_VERSION, META_SERVER_INFO, Tool, UNSUPPORTED_PROTOCOL_VERSION,
};

pub type ToolFuture = Pin<Box<dyn Future<Output = CallResult> + Send + 'static>>;

/// What the server's tools do.
pub trait ToolHost: Send + Sync + 'static {
    /// The tools, in a stable order.
    fn tools(&self) -> Vec<Tool>;

    /// Run one of [`tools`](Self::tools). The arguments are an object but
    /// otherwise unchecked: report bad ones as a result with `is_error`.
    fn call(&self, name: &str, args: Map<String, Value>, cx: CallContext) -> ToolFuture;
}

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub info: Implementation,
    /// Guidance for the client's model, sent at discovery / initialization.
    pub instructions: Option<String>,
    /// How long a client may cache the server's description and tool list.
    pub ttl_ms: u64,
}

/// Given to each tool call.
pub struct CallContext {
    /// Cancelled when the client cancels the request or disconnects.
    pub cancel: CancellationToken,
    progress: Option<Progress>,
}

struct Progress {
    token: Value,
    out: mpsc::UnboundedSender<String>,
    last: Mutex<Option<f64>>,
}

impl CallContext {
    /// A context no client is watching.
    pub fn detached() -> Self {
        Self {
            cancel: CancellationToken::new(),
            progress: None,
        }
    }

    /// The client asked for progress on this call.
    pub fn wants_progress(&self) -> bool {
        self.progress.is_some()
    }

    /// Report progress if the client asked for it. A value that does not
    /// exceed the last one sent is dropped: the protocol requires progress
    /// to increase.
    pub fn progress(&self, progress: f64, total: Option<f64>, message: Option<&str>) {
        let Some(p) = &self.progress else { return };
        let mut last = p.last.lock().unwrap_or_else(|e| e.into_inner());
        if !progress.is_finite() || last.is_some_and(|l| progress <= l) {
            return;
        }
        *last = Some(progress);
        let mut params = Map::new();
        params.insert("progressToken".into(), p.token.clone());
        params.insert("progress".into(), json!(progress));
        if let Some(t) = total {
            params.insert("total".into(), json!(t));
        }
        if let Some(m) = message {
            params.insert("message".into(), json!(m));
        }
        let _ = p.out.send(jsonrpc::encode(&Message::Notification {
            method: "notifications/progress".into(),
            params: Some(params),
        }));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Era {
    Modern,
    Legacy,
}

fn invalid(msg: impl Into<String>) -> ErrorObject {
    ErrorObject::new(INVALID_PARAMS, msg)
}

/// Which era a request belongs to, from its `_meta` and the session.
fn era_of(params: Option<&Map<String, Value>>, legacy: Option<&str>) -> Result<Era, ErrorObject> {
    let meta = params
        .and_then(|p| p.get("_meta"))
        .and_then(Value::as_object);
    match meta.and_then(|m| m.get(META_PROTOCOL_VERSION)) {
        Some(Value::String(v)) if v == LATEST => {
            match meta.and_then(|m| m.get(META_CLIENT_CAPABILITIES)) {
                Some(Value::Object(_)) => Ok(Era::Modern),
                _ => Err(invalid(format!(
                    "_meta needs {META_CLIENT_CAPABILITIES} (an object; {{}} for none)"
                ))),
            }
        }
        Some(requested) => Err(ErrorObject {
            code: UNSUPPORTED_PROTOCOL_VERSION,
            message: "Unsupported protocol version".into(),
            data: Some(json!({"supported": [LATEST], "requested": requested})),
        }),
        None if legacy.is_some() => Ok(Era::Legacy),
        None => Err(invalid(format!(
            "_meta needs {META_PROTOCOL_VERSION}; clients of 2025-11-25 and \
             earlier must send initialize first"
        ))),
    }
}

/// The marks every 2026-07-28 result carries.
fn decorate(v: &mut Value, info: &Implementation) {
    if let Value::Object(m) = v {
        m.insert("resultType".into(), json!("complete"));
        let meta = m.entry("_meta").or_insert_with(|| json!({}));
        if let Value::Object(meta) = meta {
            meta.insert(META_SERVER_INFO.into(), json!(info));
        }
    }
}

fn read_id(v: &Value) -> Option<Id> {
    match v {
        Value::String(s) => Some(Id::Str(s.clone())),
        Value::Number(n) => n.as_i64().map(Id::Num),
        _ => None,
    }
}

/// Serve MCP on a byte stream until the client closes it. Calls still
/// running then are cancelled and given a moment to stop.
pub async fn serve<R, W>(
    host: Arc<dyn ToolHost>,
    config: ServerConfig,
    reader: R,
    writer: W,
) -> std::io::Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out, mut out_rx) = mpsc::unbounded_channel::<String>();
    let writer_task = tokio::spawn(async move {
        let mut w = writer;
        while let Some(line) = out_rx.recv().await {
            let ok = w.write_all(line.as_bytes()).await.is_ok()
                && w.write_all(b"\n").await.is_ok()
                && w.flush().await.is_ok();
            if !ok {
                break;
            }
        }
        let _ = w.shutdown().await;
    });
    let send = |m: Message| {
        let _ = out.send(jsonrpc::encode(&m));
    };
    let fail = |id: Id, e: ErrorObject| Message::Error {
        id: Some(id),
        error: e,
    };
    // Requests in flight; a cancelled one is removed, so its answer is
    // never sent.
    let calls: Arc<Mutex<HashMap<Id, CancellationToken>>> = Arc::default();
    let mut tasks = JoinSet::new();
    let mut legacy: Option<String> = None;
    let mut reader = BufReader::new(reader);
    let mut read_error = None;
    loop {
        while tasks.try_join_next().is_some() {}
        let line = match lines::read_line(&mut reader, lines::MAX_LINE).await {
            Ok(Some(Line::Text(t))) => t,
            Ok(Some(Line::TooLong)) => {
                send(Message::Error {
                    id: None,
                    error: ErrorObject::new(PARSE_ERROR, "message too long"),
                });
                continue;
            }
            Ok(None) => break,
            Err(e) => {
                read_error = Some(e);
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let msg = match jsonrpc::decode(&line) {
            Ok(m) => m,
            Err(e) => {
                send(e.reply());
                continue;
            }
        };
        let (id, method, params) = match msg {
            Message::Request { id, method, params } => (id, method, params),
            Message::Notification { method, params } => {
                if method == "notifications/cancelled"
                    && let Some(id) = params
                        .as_ref()
                        .and_then(|p| p.get("requestId"))
                        .and_then(read_id)
                    && let Some(token) = calls.lock().unwrap_or_else(|e| e.into_inner()).remove(&id)
                {
                    token.cancel();
                }
                // notifications/initialized and anything else: nothing to do.
                continue;
            }
            // This server sends no requests, so it expects no responses.
            Message::Response { .. } | Message::Error { .. } => continue,
        };
        match method.as_str() {
            "initialize" => {
                let Some(asked) = params
                    .as_ref()
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(Value::as_str)
                else {
                    send(fail(id, invalid("initialize needs a protocolVersion")));
                    continue;
                };
                // The client's version if we speak it, else our newest.
                let version = LEGACY_VERSIONS
                    .iter()
                    .find(|v| **v == asked)
                    .unwrap_or(&LEGACY_VERSIONS[0])
                    .to_string();
                let mut result = json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": config.info,
                });
                if let Some(i) = &config.instructions {
                    result["instructions"] = json!(i);
                }
                legacy = Some(version);
                send(Message::Response { id, result });
            }
            "ping" => send(Message::Response {
                id,
                result: json!({}),
            }),
            "server/discover" | "tools/list" | "tools/call" => {
                let era = match era_of(params.as_ref(), legacy.as_deref()) {
                    Ok(e) => e,
                    Err(e) => {
                        send(fail(id, e));
                        continue;
                    }
                };
                match method.as_str() {
                    "server/discover" => {
                        if era != Era::Modern {
                            send(fail(id, invalid("server/discover needs 2026-07-28 _meta")));
                            continue;
                        }
                        let mut result = json!({
                            "supportedVersions": [LATEST],
                            "capabilities": {"tools": {}},
                            "ttlMs": config.ttl_ms,
                            "cacheScope": "public",
                        });
                        if let Some(i) = &config.instructions {
                            result["instructions"] = json!(i);
                        }
                        decorate(&mut result, &config.info);
                        send(Message::Response { id, result });
                    }
                    "tools/list" => {
                        let mut result = json!({"tools": host.tools()});
                        if era == Era::Modern {
                            result["ttlMs"] = json!(config.ttl_ms);
                            result["cacheScope"] = json!("public");
                            decorate(&mut result, &config.info);
                        }
                        send(Message::Response { id, result });
                    }
                    _ => {
                        let p = params.unwrap_or_default();
                        let Some(name) = p.get("name").and_then(Value::as_str) else {
                            send(fail(id, invalid("tools/call needs a tool name")));
                            continue;
                        };
                        let args = match p.get("arguments") {
                            None | Some(Value::Null) => Map::new(),
                            Some(Value::Object(m)) => m.clone(),
                            Some(_) => {
                                send(fail(id, invalid("arguments must be an object")));
                                continue;
                            }
                        };
                        if !host.tools().iter().any(|t| t.name == name) {
                            send(fail(id, invalid(format!("Unknown tool: {name}"))));
                            continue;
                        }
                        let cancel = CancellationToken::new();
                        {
                            let mut c = calls.lock().unwrap_or_else(|e| e.into_inner());
                            if c.contains_key(&id) {
                                drop(c);
                                send(fail(
                                    id,
                                    ErrorObject::new(
                                        INVALID_REQUEST,
                                        "a request with this id is still running",
                                    ),
                                ));
                                continue;
                            }
                            c.insert(id.clone(), cancel.clone());
                        }
                        let progress = p
                            .get("_meta")
                            .and_then(|m| m.get("progressToken"))
                            .filter(|t| t.is_string() || t.is_i64() || t.is_u64())
                            .map(|token| Progress {
                                token: token.clone(),
                                out: out.clone(),
                                last: Mutex::new(None),
                            });
                        let fut = host.call(name, args, CallContext { cancel, progress });
                        let (calls, out, info) = (calls.clone(), out.clone(), config.info.clone());
                        let modern = era == Era::Modern;
                        tasks.spawn(async move {
                            let result = fut.await;
                            let live = calls
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .remove(&id)
                                .is_some();
                            if live {
                                let mut v = serde_json::to_value(result)
                                    .unwrap_or_else(|_| json!({"content": [], "isError": true}));
                                if modern {
                                    decorate(&mut v, &info);
                                }
                                let _ =
                                    out.send(jsonrpc::encode(&Message::Response { id, result: v }));
                            }
                        });
                    }
                }
            }
            _ => send(fail(
                id,
                ErrorObject::new(METHOD_NOT_FOUND, format!("Method not found: {method}")),
            )),
        }
    }
    // The client is gone: stop what it started.
    for (_, token) in calls.lock().unwrap_or_else(|e| e.into_inner()).drain() {
        token.cancel();
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    drop(out);
    let _ = writer_task.await;
    match read_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::text_block;
    use tokio::io::{AsyncBufReadExt, DuplexStream};

    /// `echo` returns its arguments; `wait` runs until cancelled, then
    /// reports that it was; `count` reports progress 1..=n.
    struct TestHost {
        cancelled: mpsc::UnboundedSender<()>,
    }

    impl ToolHost for TestHost {
        fn tools(&self) -> Vec<Tool> {
            ["echo", "wait", "count"]
                .iter()
                .map(|n| Tool {
                    name: n.to_string(),
                    title: None,
                    description: Some(format!("test tool {n}")),
                    input_schema: json!({"type": "object"}),
                    output_schema: None,
                    annotations: None,
                })
                .collect()
        }

        fn call(&self, name: &str, args: Map<String, Value>, cx: CallContext) -> ToolFuture {
            let cancelled = self.cancelled.clone();
            let name = name.to_string();
            Box::pin(async move {
                match name.as_str() {
                    "echo" => CallResult::text("echoed").with_structured(Value::Object(args)),
                    "wait" => {
                        cx.cancel.cancelled().await;
                        let _ = cancelled.send(());
                        CallResult::text("cancelled")
                    }
                    _ => {
                        let n = args.get("n").and_then(Value::as_u64).unwrap_or(3);
                        for i in 1..=n {
                            cx.progress(i as f64, Some(n as f64), Some(&format!("step {i}")));
                            cx.progress(i as f64, Some(n as f64), Some("repeat, dropped"));
                        }
                        CallResult {
                            content: vec![text_block("counted")],
                            ..Default::default()
                        }
                    }
                }
            })
        }
    }

    fn meta() -> Value {
        json!({META_PROTOCOL_VERSION: LATEST, META_CLIENT_CAPABILITIES: {}})
    }

    /// A raw JSON-RPC client over an in-memory pipe.
    struct Raw {
        w: tokio::io::WriteHalf<DuplexStream>,
        lines: tokio::io::Lines<BufReader<tokio::io::ReadHalf<DuplexStream>>>,
        cancelled: mpsc::UnboundedReceiver<()>,
        server: tokio::task::JoinHandle<std::io::Result<()>>,
    }

    impl Raw {
        fn start() -> Self {
            let (client, server_io) = tokio::io::duplex(1 << 16);
            let (sr, sw) = tokio::io::split(server_io);
            let (tx, cancelled) = mpsc::unbounded_channel();
            let config = ServerConfig {
                info: Implementation::new("test-server", "1.0"),
                instructions: Some("Be nice.".into()),
                ttl_ms: 60_000,
            };
            let server = tokio::spawn(serve(Arc::new(TestHost { cancelled: tx }), config, sr, sw));
            let (cr, cw) = tokio::io::split(client);
            Raw {
                w: cw,
                lines: BufReader::new(cr).lines(),
                cancelled,
                server,
            }
        }

        async fn send(&mut self, v: &str) {
            self.w.write_all(v.as_bytes()).await.unwrap();
            self.w.write_all(b"\n").await.unwrap();
        }

        async fn next(&mut self) -> Value {
            let l = self
                .lines
                .next_line()
                .await
                .unwrap()
                .expect("server closed");
            serde_json::from_str(&l).unwrap()
        }

        async fn call(&mut self, id: i64, method: &str, params: Value) -> Value {
            let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            self.send(&msg.to_string()).await;
            self.next().await
        }
    }

    #[tokio::test]
    async fn the_current_revision_needs_no_handshake() {
        let mut c = Raw::start();
        let d = c.call(1, "server/discover", json!({"_meta": meta()})).await;
        assert_eq!(d["result"]["supportedVersions"], json!([LATEST]));
        assert_eq!(d["result"]["resultType"], "complete");
        assert_eq!(d["result"]["capabilities"], json!({"tools": {}}));
        assert_eq!(d["result"]["instructions"], "Be nice.");
        assert_eq!(d["result"]["cacheScope"], "public");
        assert_eq!(
            d["result"]["_meta"][META_SERVER_INFO]["name"],
            "test-server"
        );

        let l = c.call(2, "tools/list", json!({"_meta": meta()})).await;
        assert_eq!(l["result"]["tools"].as_array().unwrap().len(), 3);
        assert_eq!(
            l["result"]["tools"][0]["inputSchema"],
            json!({"type": "object"})
        );
        assert_eq!(l["result"]["resultType"], "complete");
        assert_eq!(l["result"]["ttlMs"], 60_000);

        let r = c
            .call(
                3,
                "tools/call",
                json!({"_meta": meta(), "name": "echo", "arguments": {"a": 1}}),
            )
            .await;
        assert_eq!(r["id"], 3);
        assert_eq!(r["result"]["content"][0]["text"], "echoed");
        assert_eq!(r["result"]["structuredContent"], json!({"a": 1}));
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(r["result"]["resultType"], "complete");
    }

    #[tokio::test]
    async fn the_2025_revisions_initialize_first() {
        let mut c = Raw::start();
        let before = c.call(1, "tools/list", json!({})).await;
        assert_eq!(before["error"]["code"], INVALID_PARAMS);
        let i = c
            .call(2, "initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "old", "version": "1"}}))
            .await;
        assert_eq!(i["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(
            i["result"]["capabilities"],
            json!({"tools": {"listChanged": false}})
        );
        assert_eq!(i["result"]["serverInfo"]["name"], "test-server");
        c.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .await;
        let l = c.call(3, "tools/list", json!({})).await;
        assert_eq!(l["result"]["tools"].as_array().unwrap().len(), 3);
        assert!(
            l["result"].get("resultType").is_none(),
            "no 2026 marks for a 2025 client"
        );
        let r = c.call(4, "tools/call", json!({"name": "echo"})).await;
        assert_eq!(r["result"]["structuredContent"], json!({}));
        assert!(r["result"].get("resultType").is_none());
        assert_eq!(c.call(5, "ping", json!({})).await["result"], json!({}));
        // A version this server does not have gets its newest instead.
        let mut c = Raw::start();
        let i = c.call(1, "initialize", json!({"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "older", "version": "1"}})).await;
        assert_eq!(i["result"]["protocolVersion"], LEGACY_VERSIONS[0]);
    }

    #[tokio::test]
    async fn bad_requests_get_the_right_errors() {
        let mut c = Raw::start();
        let v = c
            .call(1, "tools/list", json!({"_meta": {META_PROTOCOL_VERSION: "2099-01-01", META_CLIENT_CAPABILITIES: {}}}))
            .await;
        assert_eq!(v["error"]["code"], UNSUPPORTED_PROTOCOL_VERSION);
        assert_eq!(
            v["error"]["data"],
            json!({"supported": [LATEST], "requested": "2099-01-01"})
        );
        let no_caps = c
            .call(
                2,
                "tools/list",
                json!({"_meta": {META_PROTOCOL_VERSION: LATEST}}),
            )
            .await;
        assert_eq!(no_caps["error"]["code"], INVALID_PARAMS);
        let unknown = c
            .call(3, "tools/call", json!({"_meta": meta(), "name": "rm"}))
            .await;
        assert_eq!(unknown["error"]["code"], INVALID_PARAMS);
        assert!(unknown["error"]["message"].as_str().unwrap().contains("rm"));
        let args = c
            .call(
                4,
                "tools/call",
                json!({"_meta": meta(), "name": "echo", "arguments": [1]}),
            )
            .await;
        assert_eq!(args["error"]["code"], INVALID_PARAMS);
        let nope = c.call(5, "resources/list", json!({"_meta": meta()})).await;
        assert_eq!(nope["error"]["code"], METHOD_NOT_FOUND);
        c.send("{not json").await;
        let parse = c.next().await;
        assert_eq!(parse["error"]["code"], PARSE_ERROR);
        assert_eq!(parse["id"], Value::Null);
        c.send(r#"[{"jsonrpc":"2.0","id":9,"method":"ping"}]"#)
            .await;
        assert_eq!(c.next().await["error"]["code"], INVALID_REQUEST);
        // Still serving after all that.
        assert_eq!(c.call(6, "ping", json!({})).await["result"], json!({}));
    }

    #[tokio::test]
    async fn cancelled_calls_stop_and_get_no_answer() {
        let mut c = Raw::start();
        c.send(&json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"_meta": meta(), "name": "wait"}}).to_string())
            .await;
        c.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7, "reason": "user"}}).to_string())
            .await;
        c.cancelled
            .recv()
            .await
            .expect("the tool saw the cancellation");
        // The next answer is for the next request: nothing came for 7.
        let p = c.call(8, "ping", json!({})).await;
        assert_eq!(p["id"], 8);
    }

    #[tokio::test]
    async fn progress_goes_out_only_when_asked_and_only_increasing() {
        let mut c = Raw::start();
        let quiet = c
            .call(
                1,
                "tools/call",
                json!({"_meta": meta(), "name": "count", "arguments": {"n": 3}}),
            )
            .await;
        assert_eq!(quiet["id"], 1, "no progress without a token");
        c.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"_meta": {META_PROTOCOL_VERSION: LATEST, META_CLIENT_CAPABILITIES: {}, "progressToken": "t1"}, "name": "count", "arguments": {"n": 3}}}).to_string())
            .await;
        for i in 1..=3 {
            let n = c.next().await;
            assert_eq!(n["method"], "notifications/progress");
            assert_eq!(n["params"]["progressToken"], "t1");
            assert_eq!(n["params"]["progress"], json!(i as f64));
            assert_eq!(n["params"]["total"], json!(3.0));
            assert_eq!(n["params"]["message"], format!("step {i}"));
        }
        assert_eq!(c.next().await["id"], 2);
    }

    #[tokio::test]
    async fn closing_input_cancels_running_calls_and_ends_the_server() {
        let mut c = Raw::start();
        c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"_meta": meta(), "name": "wait"}}).to_string())
            .await;
        // Make sure the call is running before hanging up.
        assert_eq!(c.call(2, "ping", json!({})).await["id"], 2);
        c.w.shutdown().await.unwrap();
        c.cancelled.recv().await.expect("cancelled on hang-up");
        c.server.await.unwrap().unwrap();
        assert!(
            c.lines.next_line().await.unwrap().is_none(),
            "no answer after hang-up"
        );
    }
}
