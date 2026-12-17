//! One WebSocket connection to a DevTools endpoint.
//!
//! [`Connection::connect`] dials the [`LocalEndpoint`]'s socket address
//! (always loopback) and runs the WebSocket handshake over that stream, so
//! no second URL parser ever picks the host. One task owns the socket. It
//! writes queued commands and routes what arrives:
//!
//! * a response resolves the pending command with its id;
//! * an event goes to every subscriber whose session filter matches.
//!
//! Subscribers get unbounded queues: an event is never dropped because its
//! consumer was slow (a lost navigation event would leave stale element
//! tokens looking valid). Commands may be pipelined: start several
//! [`Connection::call`]s together and they share one round trip.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use thiserror::Error;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

use crate::endpoint::LocalEndpoint;
use crate::wire::{self, CdpError, Command, Incoming};

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("connecting to {addr}: {source}")]
    Connect {
        addr: SocketAddr,
        source: std::io::Error,
    },
    #[error("WebSocket handshake failed: {0}")]
    Handshake(String),
    #[error("the DevTools connection is closed")]
    Closed,
    #[error("{what} timed out after {ms} ms")]
    Timeout { what: String, ms: u128 },
    #[error(transparent)]
    Cdp(#[from] CdpError),
    #[error("unexpected reply to {method}: {detail}")]
    Unexpected { method: String, detail: String },
}

/// One protocol event.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub method: String,
    pub params: Value,
    /// The attached target's session (`None`: the browser itself).
    pub session_id: Option<String>,
}

type Reply = Result<Value, CdpError>;
type Inspector = Arc<dyn Fn(&str) + Send + Sync>;
type Listener = Arc<dyn Fn(&Event) + Send + Sync>;

struct Subscriber {
    session: Option<String>,
    sink: Sink,
}

enum Sink {
    /// An [`EventStream`].
    Stream(mpsc::UnboundedSender<Event>),
    /// An [`Connection::on_event`] listener.
    Inline { id: u64, f: Listener },
}

impl Subscriber {
    fn wants(&self, ev: &Event) -> bool {
        self.session
            .as_ref()
            .is_none_or(|want| ev.session_id.as_ref() == Some(want))
    }
}

#[derive(Default)]
struct Shared {
    next_id: AtomicU64,
    next_listener: AtomicU64,
    pending: Mutex<HashMap<u64, oneshot::Sender<Reply>>>,
    subscribers: Mutex<Vec<Subscriber>>,
    closed: AtomicBool,
    undecodable: AtomicU64,
    inspector: Mutex<Option<Inspector>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn dispatch(&self, text: &str) {
        let inspector = lock(&self.inspector).clone();
        if let Some(f) = inspector {
            f(text);
        }
        match wire::decode(text) {
            Ok(Incoming::Response { id, result, .. }) => {
                if let Some(tx) = lock(&self.pending).remove(&id) {
                    let _ = tx.send(result);
                }
            }
            Ok(Incoming::Event {
                method,
                params,
                session_id,
            }) => {
                let ev = Event {
                    method,
                    params,
                    session_id,
                };
                // Listeners first, here on the reader: what they keep up to
                // date is current before any later message is handled, and
                // before a stream sees this event. (Called with the lock
                // released, so a listener may subscribe or drop its own.)
                let inline: Vec<Listener> = lock(&self.subscribers)
                    .iter()
                    .filter_map(|s| match &s.sink {
                        Sink::Inline { f, .. } if s.wants(&ev) => Some(f.clone()),
                        _ => None,
                    })
                    .collect();
                for f in &inline {
                    f(&ev);
                }
                lock(&self.subscribers).retain(|s| match &s.sink {
                    Sink::Stream(tx) if s.wants(&ev) => tx.send(ev.clone()).is_ok(),
                    Sink::Stream(tx) => !tx.is_closed(),
                    Sink::Inline { .. } => true,
                });
            }
            Err(_) => {
                self.undecodable.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// The socket is gone: fail every pending command, end every stream.
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        lock(&self.pending).clear();
        lock(&self.subscribers).clear();
    }
}

/// A cloneable handle to one DevTools connection. The socket closes when
/// the last clone is dropped.
#[derive(Clone)]
pub struct Connection {
    shared: Arc<Shared>,
    out: mpsc::UnboundedSender<String>,
    timeout: Duration,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

/// How long a command may take by default.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

impl Connection {
    /// Dial `endpoint` and complete the WebSocket handshake. Must be called
    /// inside a tokio runtime (the connection's task is spawned on it).
    pub async fn connect(endpoint: &LocalEndpoint) -> Result<Self, ClientError> {
        let addr = endpoint.addr;
        let stream = tokio::time::timeout(DEFAULT_TIMEOUT, TcpStream::connect(addr))
            .await
            .map_err(|_| ClientError::Timeout {
                what: format!("connecting to {addr}"),
                ms: DEFAULT_TIMEOUT.as_millis(),
            })?
            .map_err(|source| ClientError::Connect { addr, source })?;
        let _ = stream.set_nodelay(true);
        // DevTools messages (a full accessibility tree, a screenshot) can
        // be large; the defaults (64 MiB message, 16 MiB frame) are kept.
        let (ws, _) = tokio_tungstenite::client_async(endpoint.ws_url(), stream)
            .await
            .map_err(|e| ClientError::Handshake(e.to_string()))?;
        let shared = Arc::new(Shared::default());
        let (out, rx) = mpsc::unbounded_channel();
        tokio::spawn(run(ws, rx, shared.clone()));
        Ok(Self {
            shared,
            out,
            timeout: DEFAULT_TIMEOUT,
        })
    }

    /// The same connection with another per-command timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::SeqCst)
    }

    /// Messages that arrived but were not valid CDP (and were dropped).
    pub fn undecodable(&self) -> u64 {
        self.shared.undecodable.load(Ordering::Relaxed)
    }

    /// Send one command and wait for its reply.
    pub async fn call(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Result<Value, ClientError> {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        lock(&self.shared.pending).insert(id, tx);
        // Closed between the insert and here: `close` may already have
        // drained the map, so do not wait for a reply that cannot come.
        if self.is_closed() {
            lock(&self.shared.pending).remove(&id);
            return Err(ClientError::Closed);
        }
        let cmd = Command {
            id,
            method: method.to_string(),
            params,
            session_id: session.map(str::to_string),
        };
        if self.out.send(cmd.to_text()).is_err() {
            lock(&self.shared.pending).remove(&id);
            return Err(ClientError::Closed);
        }
        match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(ClientError::Cdp(e)),
            Ok(Err(_)) => Err(ClientError::Closed),
            Err(_) => {
                lock(&self.shared.pending).remove(&id);
                Err(ClientError::Timeout {
                    what: method.to_string(),
                    ms: self.timeout.as_millis(),
                })
            }
        }
    }

    /// Send one command without waiting for its reply, which is ignored
    /// when it comes. For cleanup that cannot wait (a guard being
    /// dropped): the command is queued before this returns, in order with
    /// every other.
    pub fn send(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Result<(), ClientError> {
        if self.is_closed() {
            return Err(ClientError::Closed);
        }
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let cmd = Command {
            id,
            method: method.to_string(),
            params,
            session_id: session.map(str::to_string),
        };
        self.out
            .send(cmd.to_text())
            .map_err(|_| ClientError::Closed)
    }

    /// Every event from now on: for one session (`Some`) or all (`None`).
    pub fn events(&self, session: Option<&str>) -> EventStream {
        let (tx, rx) = mpsc::unbounded_channel();
        if !self.is_closed() {
            lock(&self.shared.subscribers).push(Subscriber {
                session: session.map(str::to_string),
                sink: Sink::Stream(tx),
            });
        }
        EventStream { rx }
    }

    /// Call `f` with every event from now on, for one session (`Some`) or
    /// all (`None`), on the connection's reader: in arrival order, and
    /// before any later reply or event is handled. Whatever `f` keeps up
    /// to date is therefore current by the time a reply that came after
    /// the event is seen, which a task reading an [`EventStream`] cannot
    /// promise. `f` must be quick and must not wait on this connection.
    /// The calls stop when the returned guard is dropped.
    pub fn on_event(
        &self,
        session: Option<&str>,
        f: impl Fn(&Event) + Send + Sync + 'static,
    ) -> EventListener {
        let id = self.shared.next_listener.fetch_add(1, Ordering::Relaxed);
        if !self.is_closed() {
            lock(&self.shared.subscribers).push(Subscriber {
                session: session.map(str::to_string),
                sink: Sink::Inline { id, f: Arc::new(f) },
            });
        }
        EventListener {
            shared: Arc::downgrade(&self.shared),
            id,
        }
    }

    /// Diagnostics: see every message as it arrives, before it is decoded
    /// (tests use it to prove what never crosses the wire).
    #[doc(hidden)]
    pub fn inspect_incoming(&self, f: impl Fn(&str) + Send + Sync + 'static) {
        *lock(&self.shared.inspector) = Some(Arc::new(f));
    }
}

async fn run(
    mut ws: tokio_tungstenite::WebSocketStream<TcpStream>,
    mut out: mpsc::UnboundedReceiver<String>,
    shared: Arc<Shared>,
) {
    loop {
        tokio::select! {
            next = out.recv() => match next {
                Some(text) => {
                    if ws.send(Message::text(text)).await.is_err() {
                        break;
                    }
                }
                // Every handle is gone.
                None => {
                    let _ = ws.close(None).await;
                    break;
                }
            },
            incoming = ws.next() => match incoming {
                Some(Ok(Message::Text(text))) => shared.dispatch(text.as_str()),
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    shared.close();
}

/// Keeps an [`on_event`](Connection::on_event) listener called; dropping
/// it stops the calls. It does not keep the connection open.
#[must_use = "the listener stops when this is dropped"]
pub struct EventListener {
    shared: std::sync::Weak<Shared>,
    id: u64,
}

impl Drop for EventListener {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.upgrade() {
            lock(&shared.subscribers)
                .retain(|s| !matches!(s.sink, Sink::Inline { id, .. } if id == self.id));
        }
    }
}

impl std::fmt::Debug for EventListener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventListener")
            .field("id", &self.id)
            .finish()
    }
}

/// Events, in arrival order.
#[derive(Debug)]
pub struct EventStream {
    rx: mpsc::UnboundedReceiver<Event>,
}

impl EventStream {
    /// The next event; `None` once the connection is closed.
    pub async fn next(&mut self) -> Option<Event> {
        self.rx.recv().await
    }

    /// An event that has already arrived, without waiting.
    pub fn try_next(&mut self) -> Option<Event> {
        self.rx.try_recv().ok()
    }

    /// The next event satisfying `pred` (others are skipped).
    pub async fn wait_for(
        &mut self,
        what: &str,
        timeout: Duration,
        mut pred: impl FnMut(&Event) -> bool,
    ) -> Result<Event, ClientError> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match tokio::time::timeout_at(deadline, self.rx.recv()).await {
                Ok(Some(ev)) if pred(&ev) => return Ok(ev),
                Ok(Some(_)) => {}
                Ok(None) => return Err(ClientError::Closed),
                Err(_) => {
                    return Err(ClientError::Timeout {
                        what: what.to_string(),
                        ms: timeout.as_millis(),
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    /// A scripted DevTools server on loopback: answers commands with
    /// `respond`, and can push events.
    async fn server(
        respond: impl Fn(&Value) -> Vec<Value> + Send + Sync + 'static,
    ) -> LocalEndpoint {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            while let Some(Ok(msg)) = ws.next().await {
                let Message::Text(t) = msg else { continue };
                let cmd: Value = serde_json::from_str(t.as_str()).unwrap();
                for reply in respond(&cmd) {
                    ws.send(Message::text(reply.to_string())).await.unwrap();
                }
            }
        });
        LocalEndpoint {
            addr,
            path: "/devtools/browser/test".into(),
        }
    }

    #[tokio::test]
    async fn replies_resolve_their_own_command_even_out_of_order() {
        // The server answers each command only when the next one arrives,
        // in reverse: replies come back out of order.
        let held = Arc::new(Mutex::new(Vec::<Value>::new()));
        let h = held.clone();
        let ep = server(move |cmd| {
            let mut held = h.lock().unwrap();
            held.push(cmd.clone());
            if held.len() < 2 {
                return Vec::new();
            }
            held.drain(..)
                .rev()
                .map(|c| serde_json::json!({"id": c["id"], "result": {"echo": c["method"]}}))
                .collect()
        })
        .await;
        let conn = Connection::connect(&ep).await.unwrap();
        let (a, b) = tokio::join!(
            conn.call("A.one", Value::Null, None),
            conn.call("B.two", Value::Null, None)
        );
        assert_eq!(a.unwrap()["echo"], "A.one");
        assert_eq!(b.unwrap()["echo"], "B.two");
    }

    #[tokio::test]
    async fn errors_events_sessions_and_close() {
        let ep = server(|cmd| match cmd["method"].as_str().unwrap() {
            "Fail.now" => vec![serde_json::json!({
                "id": cmd["id"], "error": {"code": -32000, "message": "No node"}
            })],
            "Emit.events" => vec![
                serde_json::json!({"method": "Page.a", "params": {}, "sessionId": "S1"}),
                serde_json::json!({"method": "Page.b", "params": {}, "sessionId": "S2"}),
                serde_json::json!({"method": "Target.c", "params": {}}),
                serde_json::json!("not a message"),
                serde_json::json!({"id": cmd["id"], "result": {}}),
            ],
            _ => vec![serde_json::json!({"id": cmd["id"], "result": {}})],
        })
        .await;
        let conn = Connection::connect(&ep).await.unwrap();
        let mut s1 = conn.events(Some("S1"));
        let mut all = conn.events(None);
        match conn.call("Fail.now", Value::Null, Some("S1")).await {
            Err(ClientError::Cdp(e)) => {
                assert_eq!((e.code, e.message.as_str()), (-32000, "No node"))
            }
            other => panic!("{other:?}"),
        }
        conn.call("Emit.events", Value::Null, None).await.unwrap();
        assert_eq!(s1.try_next().unwrap().method, "Page.a");
        assert!(s1.try_next().is_none(), "other sessions filtered out");
        let methods: Vec<_> = std::iter::from_fn(|| all.try_next())
            .map(|e| e.method)
            .collect();
        assert_eq!(methods, ["Page.a", "Page.b", "Target.c"]);
        assert_eq!(conn.undecodable(), 1);
        // A command the server never answers times out and is forgotten.
        let quick = conn.clone().with_timeout(Duration::from_millis(50));
        let ep2 = server(|_| Vec::new()).await;
        let silent = Connection::connect(&ep2)
            .await
            .unwrap()
            .with_timeout(Duration::from_millis(50));
        assert!(matches!(
            silent.call("Never.answered", Value::Null, None).await,
            Err(ClientError::Timeout { .. })
        ));
        assert!(quick.call("Ok.fine", Value::Null, None).await.is_ok());
    }

    /// A listener runs on the reader: by the time a reply is seen, the
    /// listener has handled every event the server sent before it, on a
    /// runtime with threads to spare for a race. Other sessions' events
    /// pass it by, and dropping the guard stops it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_listener_has_handled_every_event_sent_before_a_reply() {
        let ep = server(|cmd| match cmd["method"].as_str().unwrap() {
            "Read.tree" => vec![
                serde_json::json!({"method": "DOM.documentUpdated", "params": {}, "sessionId": "S1"}),
                serde_json::json!({"method": "DOM.documentUpdated", "params": {}, "sessionId": "S2"}),
                serde_json::json!({"id": cmd["id"], "result": {}}),
            ],
            _ => vec![serde_json::json!({"id": cmd["id"], "result": {}})],
        })
        .await;
        let conn = Connection::connect(&ep).await.unwrap();
        let seen = Arc::new(AtomicU64::new(0));
        let listener = {
            let seen = seen.clone();
            conn.on_event(Some("S1"), move |ev| {
                assert_eq!(ev.method, "DOM.documentUpdated");
                seen.fetch_add(1, Ordering::SeqCst);
            })
        };
        for round in 1..=200 {
            conn.call("Read.tree", Value::Null, Some("S1"))
                .await
                .unwrap();
            assert_eq!(seen.load(Ordering::SeqCst), round, "reply {round}");
        }
        drop(listener);
        conn.call("Read.tree", Value::Null, Some("S1"))
            .await
            .unwrap();
        assert_eq!(seen.load(Ordering::SeqCst), 200, "stopped with its guard");
    }

    #[tokio::test]
    async fn a_dropped_server_fails_pending_commands_and_ends_streams() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            // Read one command, then hang up without answering.
            let _ = ws.next().await;
        });
        let ep = LocalEndpoint {
            addr,
            path: "/devtools/browser/x".into(),
        };
        let conn = Connection::connect(&ep).await.unwrap();
        let mut events = conn.events(None);
        assert!(matches!(
            conn.call("Any.thing", Value::Null, None).await,
            Err(ClientError::Closed)
        ));
        assert!(events.next().await.is_none());
        assert!(conn.is_closed());
        assert!(matches!(
            conn.call("After.close", Value::Null, None).await,
            Err(ClientError::Closed)
        ));
    }
}
