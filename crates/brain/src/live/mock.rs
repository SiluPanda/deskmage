//! Local WebSocket servers that stand in for the model services in tests:
//! each accepted connection is handed to the test, which plays the
//! provider's side message by message. Loopback only; no key or network
//! is involved.

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

/// How long a test waits for the client before failing.
pub const WAIT: Duration = Duration::from_secs(5);

/// A mock model service on 127.0.0.1.
pub struct MockServer {
    addr: SocketAddr,
    conns: mpsc::UnboundedReceiver<MockConn>,
    task: JoinHandle<()>,
}

/// One client connection, as the server sees it.
pub struct MockConn {
    /// Path and query the client asked for.
    pub path: String,
    /// Request headers, names lowercased.
    pub headers: Vec<(String, String)>,
    ws: WebSocketStream<TcpStream>,
}

impl MockServer {
    /// Accepts every WebSocket handshake.
    pub async fn start() -> MockServer {
        Self::serve(None).await
    }

    /// Refuses every handshake with this HTTP status and body.
    pub async fn refusing(status: u16, body: &str) -> MockServer {
        Self::serve(Some((status, body.to_string()))).await
    }

    async fn serve(refuse: Option<(u16, String)>) -> MockServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let (tx, conns) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let tx = tx.clone();
                let refuse = refuse.clone();
                tokio::spawn(async move {
                    let mut seen = (String::new(), Vec::new());
                    let seen_ref = &mut seen;
                    let cb = |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
                        seen_ref.0 = req
                            .uri()
                            .path_and_query()
                            .map(|p| p.as_str().to_string())
                            .unwrap_or_default();
                        seen_ref.1 = req
                            .headers()
                            .iter()
                            .map(|(k, v)| {
                                (
                                    k.as_str().to_ascii_lowercase(),
                                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                                )
                            })
                            .collect();
                        match refuse {
                            Some((status, body)) => Err(http::Response::builder()
                                .status(status)
                                .body(Some(body))
                                .expect("response")),
                            None => Ok(resp),
                        }
                    };
                    if let Ok(ws) = tokio_tungstenite::accept_hdr_async(tcp, cb).await {
                        let _ = tx.send(MockConn {
                            path: seen.0,
                            headers: seen.1,
                            ws,
                        });
                    }
                });
            }
        });
        MockServer { addr, conns, task }
    }

    /// `ws://127.0.0.1:<port><path>`.
    pub fn url(&self, path: &str) -> String {
        format!("ws://{}{}", self.addr, path)
    }

    /// The next client connection.
    pub async fn accept(&mut self) -> MockConn {
        tokio::time::timeout(WAIT, self.conns.recv())
            .await
            .expect("the client connects")
            .expect("server running")
    }

    /// Whether a client connects within `d`.
    pub async fn connects_within(&mut self, d: Duration) -> bool {
        matches!(
            tokio::time::timeout(d, self.conns.recv()).await,
            Ok(Some(_))
        )
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What the client sent next.
#[derive(Debug)]
pub enum Received {
    Json(Value),
    Close(Option<(u16, String)>),
}

impl MockConn {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The next message or close (pings and pongs are skipped).
    pub async fn next(&mut self) -> Received {
        loop {
            let m = tokio::time::timeout(WAIT, self.ws.next())
                .await
                .expect("the client sends something");
            match m {
                Some(Ok(Message::Text(t))) => {
                    return Received::Json(serde_json::from_str(t.as_str()).expect("JSON"));
                }
                Some(Ok(Message::Binary(b))) => {
                    return Received::Json(serde_json::from_slice(&b).expect("JSON"));
                }
                Some(Ok(Message::Close(f))) => {
                    return Received::Close(f.map(|f| (u16::from(f.code), f.reason.to_string())));
                }
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return Received::Close(None),
            }
        }
    }

    /// The next JSON message; panics on a close.
    pub async fn recv(&mut self) -> Value {
        match self.next().await {
            Received::Json(v) => v,
            Received::Close(c) => panic!("the client closed ({c:?}) instead of sending"),
        }
    }

    /// The next JSON message with `key` at the top, skipping others.
    pub async fn recv_with(&mut self, key: &str) -> Value {
        loop {
            let v = self.recv().await;
            if v.get(key).is_some() {
                return v;
            }
        }
    }

    /// Whether the client sends anything within `d`.
    pub async fn silent_for(&mut self, d: Duration) -> bool {
        tokio::time::timeout(d, self.ws.next()).await.is_err()
    }

    pub async fn send(&mut self, v: Value) {
        self.ws
            .send(Message::text(v.to_string()))
            .await
            .expect("send");
    }

    /// JSON in a binary frame (as Gemini sends it).
    pub async fn send_binary(&mut self, v: Value) {
        self.ws
            .send(Message::binary(v.to_string().into_bytes()))
            .await
            .expect("send");
    }

    pub async fn close(&mut self, code: u16, reason: &str) {
        let _ = self
            .ws
            .send(Message::Close(Some(CloseFrame {
                code: CloseCode::from(code),
                reason: reason.into(),
            })))
            .await;
        // Drain until the client answers the close.
        let _ = tokio::time::timeout(WAIT, async {
            while let Some(Ok(m)) = self.ws.next().await {
                if m.is_close() {
                    break;
                }
            }
        })
        .await;
    }

    /// Wait for the client to close; its code and reason.
    pub async fn closed_by_client(&mut self) -> Option<(u16, String)> {
        loop {
            match self.next().await {
                Received::Close(c) => return c,
                Received::Json(_) => continue,
            }
        }
    }
}

/// A live backend the test plays itself, without a protocol: each
/// connection hands the test a [`FakeModel`], which reads what the client
/// sends and speaks for the model. For testing what sits on top of a
/// session (the voice session); the provider clients are tested against
/// [`MockServer`].
pub struct FakeBackend {
    models: mpsc::UnboundedSender<(super::LiveSetup, FakeModel)>,
}

/// The model's side of a [`FakeBackend`] session.
pub struct FakeModel {
    /// What the client sent, in order.
    pub cmds: mpsc::Receiver<super::ClientMsg>,
    events: mpsc::Sender<super::LiveEvent>,
}

impl FakeBackend {
    /// The backend, and where its connections arrive with their setup.
    pub fn new() -> (
        FakeBackend,
        mpsc::UnboundedReceiver<(super::LiveSetup, FakeModel)>,
    ) {
        let (models, rx) = mpsc::unbounded_channel();
        (FakeBackend { models }, rx)
    }
}

impl super::LiveBackend for FakeBackend {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn connect<'a>(
        &'a self,
        setup: &'a super::LiveSetup,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<super::LiveSession, super::LiveError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            // Room for minutes of microphone audio: a test reads it when
            // it likes.
            let (tx, cmds) = mpsc::channel(1 << 14);
            let (ev, events) = mpsc::channel(1024);
            self.models
                .send((setup.clone(), FakeModel { cmds, events: ev }))
                .map_err(|_| super::LiveError::Connect("nobody plays the model".into()))?;
            Ok(super::LiveSession {
                tx: super::LiveSender(tx),
                events,
                task: tokio::spawn(async {}),
            })
        })
    }
}

impl FakeModel {
    /// Say something to the client (as the model or the service).
    pub async fn send(&self, e: super::LiveEvent) {
        self.events.send(e).await.expect("the session is listening");
    }

    /// The next message the client sends (failing the test after
    /// [`WAIT`]).
    pub async fn next(&mut self) -> super::ClientMsg {
        tokio::time::timeout(WAIT, self.cmds.recv())
            .await
            .expect("the client sent nothing")
            .expect("the session ended")
    }

    /// The next message `pick` accepts, skipping the others (microphone
    /// audio, mostly).
    pub async fn next_where<T>(
        &mut self,
        mut pick: impl FnMut(super::ClientMsg) -> Option<T>,
    ) -> T {
        loop {
            if let Some(t) = pick(self.next().await) {
                return t;
            }
        }
    }
}
