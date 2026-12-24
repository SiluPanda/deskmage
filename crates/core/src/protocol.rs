//! Versioned client ↔ daemon protocol (newline-delimited JSON).
//!
//! Every message is one JSON object on one line:
//!
//! ```text
//! → {"v":1,"id":1,"type":"hello","client":"my-agent","protocol":{"major":1,"minor":0}}
//! ← {"v":1,"id":1,"type":"welcome","server":"deskmage","version":"0.1.0","protocol":{"major":1,"minor":0},"session":7}
//! → {"v":1,"id":2,"type":"run_batch","batch":{"mode":"background","actions":[…]}}
//! ← {"v":1,"id":2,"type":"event","event":"step",…}
//! ← {"v":1,"id":2,"type":"batch_result","result":{…}}
//! ```
//!
//! * `v` is the envelope major version; `id` is chosen by the client and
//!   echoed on every reply and event belonging to that request.
//! * A session starts in `AwaitingHello`; nothing but `hello` is accepted
//!   until a compatible major version is negotiated (minor = min of both).
//! * Messages are strict: unknown types and unknown fields are rejected.
//! * There is intentionally **no** message that approves a Red-tier
//!   confirmation: approvals come only from the human-facing surfaces.
//!   `abort` stops the session's own running batch.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::action::{Action, Batch, ExecMode};
use crate::runner::{BatchCancel, BatchEvent, BatchResult, Engine, StepError};
use crate::snapshot::Snapshot;

pub const PROTOCOL_MAJOR: u16 = 1;
/// 1.1 added the `tool` op (workspace shadow tools) and step `output`;
/// 1.2 the `auto` mode and which elements are `selected`.
pub const PROTOCOL_MINOR: u16 = 2;
/// Longest accepted line (bytes, including the newline).
pub const MAX_LINE: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

impl ProtocolVersion {
    pub const CURRENT: ProtocolVersion = ProtocolVersion {
        major: PROTOCOL_MAJOR,
        minor: PROTOCOL_MINOR,
    };

    /// Negotiate with a client: majors must match; minor is the minimum.
    pub fn negotiate(self, client: ProtocolVersion) -> Option<ProtocolVersion> {
        (self.major == client.major).then_some(ProtocolVersion {
            major: self.major,
            minor: self.minor.min(client.minor),
        })
    }
}

/// Client → daemon message bodies.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientBody {
    Hello {
        client: String,
        protocol: ProtocolVersion,
    },
    Observe {},
    RunBatch {
        batch: Batch,
    },
    Abort {},
    Ping {},
}

/// Daemon → client message bodies.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerBody {
    Welcome {
        server: String,
        version: String,
        protocol: ProtocolVersion,
        session: u64,
    },
    Snapshot {
        snapshot: Arc<Snapshot>,
        text: String,
    },
    Event(BatchEvent),
    BatchResult {
        result: BatchResult,
    },
    Error {
        code: ErrorCode,
        message: String,
    },
    Pong {},
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    LineTooLong,
    UnsupportedVersion,
    HelloRequired,
    AlreadyGreeted,
    Busy,
    NoBatchRunning,
    ObserveFailed,
}

#[derive(Clone, Debug, Serialize)]
pub struct ServerEnvelope {
    pub v: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(flatten)]
    pub body: ServerBody,
}

impl ServerEnvelope {
    pub fn new(id: Option<u64>, body: ServerBody) -> Self {
        Self {
            v: PROTOCOL_MAJOR,
            id,
            body,
        }
    }

    pub fn error(id: Option<u64>, code: ErrorCode, message: impl Into<String>) -> Self {
        Self::new(
            id,
            ServerBody::Error {
                code,
                message: message.into(),
            },
        )
    }

    pub fn to_line(&self) -> String {
        let mut s = serde_json::to_string(self).expect("server messages always serialize");
        s.push('\n');
        s
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    AwaitingHello,
    Ready,
    Closed,
}

/// Work the connection driver must do for a request.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Observe { id: u64 },
    RunBatch { id: u64, batch: Batch },
    Abort { id: u64 },
}

#[derive(Clone, Debug)]
pub enum Handled {
    Reply(ServerEnvelope),
    Request(Request),
    /// Send this, then close the connection.
    Close(ServerEnvelope),
}

/// Pure protocol state machine for one connection.
#[derive(Clone, Debug)]
pub struct Session {
    state: SessionState,
    negotiated: Option<ProtocolVersion>,
    session_id: u64,
    client: Option<String>,
}

impl Session {
    pub fn new(session_id: u64) -> Self {
        Self {
            state: SessionState::AwaitingHello,
            negotiated: None,
            session_id,
            client: None,
        }
    }

    pub fn state(&self) -> SessionState {
        self.state
    }

    pub fn negotiated(&self) -> Option<ProtocolVersion> {
        self.negotiated
    }

    pub fn client_name(&self) -> Option<&str> {
        self.client.as_deref()
    }

    pub fn handle_line(&mut self, line: &str) -> Handled {
        if self.state == SessionState::Closed {
            return Handled::Close(ServerEnvelope::error(
                None,
                ErrorCode::BadRequest,
                "session closed",
            ));
        }
        if line.len() > MAX_LINE {
            self.state = SessionState::Closed;
            return Handled::Close(ServerEnvelope::error(
                None,
                ErrorCode::LineTooLong,
                format!("lines are limited to {MAX_LINE} bytes"),
            ));
        }
        let mut obj = match serde_json::from_str::<Value>(line) {
            Ok(Value::Object(o)) => o,
            Ok(_) => {
                return Handled::Reply(ServerEnvelope::error(
                    None,
                    ErrorCode::BadRequest,
                    "expected a JSON object",
                ));
            }
            Err(e) => {
                return Handled::Reply(ServerEnvelope::error(
                    None,
                    ErrorCode::BadRequest,
                    format!("invalid JSON: {e}"),
                ));
            }
        };
        let id = obj.remove("id").and_then(|v| v.as_u64());
        let Some(id) = id else {
            return Handled::Reply(ServerEnvelope::error(
                None,
                ErrorCode::BadRequest,
                "missing numeric \"id\"",
            ));
        };
        match obj.remove("v").and_then(|v| v.as_u64()) {
            Some(v) if v == u64::from(PROTOCOL_MAJOR) => {}
            Some(v) => {
                self.state = SessionState::Closed;
                return Handled::Close(ServerEnvelope::error(
                    Some(id),
                    ErrorCode::UnsupportedVersion,
                    format!("envelope v{v} is not supported; this daemon speaks v{PROTOCOL_MAJOR}"),
                ));
            }
            None => {
                return Handled::Reply(ServerEnvelope::error(
                    Some(id),
                    ErrorCode::BadRequest,
                    "missing numeric \"v\"",
                ));
            }
        }
        let body: ClientBody = match serde_json::from_value(Value::Object(obj)) {
            Ok(b) => b,
            Err(e) => {
                return Handled::Reply(ServerEnvelope::error(
                    Some(id),
                    ErrorCode::BadRequest,
                    e.to_string(),
                ));
            }
        };
        match (self.state, body) {
            (SessionState::AwaitingHello, ClientBody::Hello { client, protocol }) => {
                match ProtocolVersion::CURRENT.negotiate(protocol) {
                    Some(v) => {
                        self.state = SessionState::Ready;
                        self.negotiated = Some(v);
                        self.client = Some(client.chars().take(128).collect());
                        Handled::Reply(ServerEnvelope::new(
                            Some(id),
                            ServerBody::Welcome {
                                server: "deskmage".into(),
                                version: crate::VERSION.into(),
                                protocol: v,
                                session: self.session_id,
                            },
                        ))
                    }
                    None => {
                        self.state = SessionState::Closed;
                        Handled::Close(ServerEnvelope::error(
                            Some(id),
                            ErrorCode::UnsupportedVersion,
                            format!(
                                "protocol {}.{} is incompatible with {}.{}",
                                protocol.major, protocol.minor, PROTOCOL_MAJOR, PROTOCOL_MINOR
                            ),
                        ))
                    }
                }
            }
            (SessionState::AwaitingHello, _) => Handled::Reply(ServerEnvelope::error(
                Some(id),
                ErrorCode::HelloRequired,
                "send hello first",
            )),
            (SessionState::Ready, ClientBody::Hello { .. }) => {
                Handled::Reply(ServerEnvelope::error(
                    Some(id),
                    ErrorCode::AlreadyGreeted,
                    "hello was already accepted",
                ))
            }
            (SessionState::Ready, ClientBody::Ping {}) => {
                Handled::Reply(ServerEnvelope::new(Some(id), ServerBody::Pong {}))
            }
            (SessionState::Ready, ClientBody::Observe {}) => {
                Handled::Request(Request::Observe { id })
            }
            (SessionState::Ready, ClientBody::RunBatch { batch }) => {
                let minor = self.negotiated.map_or(0, |v| v.minor);
                if minor < 1
                    && batch
                        .actions
                        .iter()
                        .any(|a| matches!(a, Action::Tool { .. }))
                {
                    return Handled::Reply(ServerEnvelope::error(
                        Some(id),
                        ErrorCode::BadRequest,
                        "the `tool` op needs protocol 1.1; this session runs 1.0",
                    ));
                }
                if minor < 2 && batch.mode == ExecMode::Auto {
                    return Handled::Reply(ServerEnvelope::error(
                        Some(id),
                        ErrorCode::BadRequest,
                        format!("the `auto` mode needs protocol 1.2; this session runs 1.{minor}"),
                    ));
                }
                Handled::Request(Request::RunBatch { id, batch })
            }
            (SessionState::Ready, ClientBody::Abort {}) => Handled::Request(Request::Abort { id }),
            (SessionState::Closed, _) => unreachable!("checked at entry"),
        }
    }
}

/// Read one line of at most [`MAX_LINE`] bytes. `Ok(None)` at EOF;
/// `Ok(Some(Err(())))` when the line was too long.
async fn read_bounded_line<R: AsyncRead + Unpin>(
    r: &mut BufReader<R>,
    buf: &mut Vec<u8>,
) -> std::io::Result<Option<Result<(), ()>>> {
    buf.clear();
    let n = (&mut *r)
        .take(MAX_LINE as u64 + 1)
        .read_until(b'\n', buf)
        .await?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > MAX_LINE && !buf.ends_with(b"\n") {
        return Ok(Some(Err(())));
    }
    Ok(Some(Ok(())))
}

/// Drive one connection until EOF or a protocol close. If the client
/// disconnects while its batch runs, the batch is aborted.
pub async fn serve_connection<R, W>(
    engine: Arc<Engine>,
    reader: R,
    writer: W,
    session_id: u64,
) -> std::io::Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerEnvelope>();
    let writer_task = tokio::spawn(async move {
        let mut w = writer;
        while let Some(msg) = out_rx.recv().await {
            if w.write_all(msg.to_line().as_bytes()).await.is_err() || w.flush().await.is_err() {
                break;
            }
        }
        let _ = w.shutdown().await;
    });

    let mut session = Session::new(session_id);
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::with_capacity(4096);
    let mut running: Option<(u64, tokio::task::JoinHandle<()>, BatchCancel)> = None;
    loop {
        let line = match read_bounded_line(&mut reader, &mut buf).await {
            Ok(Some(Ok(()))) => String::from_utf8_lossy(&buf)
                .trim_end_matches(['\n', '\r'])
                .to_string(),
            Ok(Some(Err(()))) => {
                let _ = out_tx.send(ServerEnvelope::error(
                    None,
                    ErrorCode::LineTooLong,
                    format!("lines are limited to {MAX_LINE} bytes"),
                ));
                break;
            }
            Ok(None) | Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        if running.as_ref().is_some_and(|(_, h, _)| h.is_finished()) {
            running = None;
        }
        match session.handle_line(&line) {
            Handled::Reply(m) => {
                let _ = out_tx.send(m);
            }
            Handled::Close(m) => {
                let _ = out_tx.send(m);
                break;
            }
            Handled::Request(Request::Observe { id }) => {
                let msg = match engine.observe().await {
                    Ok(snap) => {
                        let text = snap.to_compact_text();
                        ServerEnvelope::new(
                            Some(id),
                            ServerBody::Snapshot {
                                snapshot: snap,
                                text,
                            },
                        )
                    }
                    Err(e @ StepError::Busy) => {
                        ServerEnvelope::error(Some(id), ErrorCode::Busy, e.to_string())
                    }
                    Err(e) => {
                        ServerEnvelope::error(Some(id), ErrorCode::ObserveFailed, e.to_string())
                    }
                };
                let _ = out_tx.send(msg);
            }
            Handled::Request(Request::RunBatch { id, batch }) => {
                if running.is_some() {
                    let _ = out_tx.send(ServerEnvelope::error(
                        Some(id),
                        ErrorCode::Busy,
                        "this session already has a batch running",
                    ));
                    continue;
                }
                let (etx, mut erx) = mpsc::unbounded_channel::<BatchEvent>();
                let tx = out_tx.clone();
                let eng = engine.clone();
                // Made now, so an abort that arrives before the task starts
                // still stops this batch (and only this one).
                let abort = BatchCancel::new();
                let batch_abort = abort.clone();
                let handle = tokio::spawn(async move {
                    let fwd_tx = tx.clone();
                    let forward = tokio::spawn(async move {
                        while let Some(ev) = erx.recv().await {
                            let _ =
                                fwd_tx.send(ServerEnvelope::new(Some(id), ServerBody::Event(ev)));
                        }
                    });
                    let result = eng
                        .run_batch_with(batch, None, Some(etx), batch_abort)
                        .await;
                    let _ = forward.await;
                    let _ = tx.send(ServerEnvelope::new(
                        Some(id),
                        ServerBody::BatchResult { result },
                    ));
                });
                running = Some((id, handle, abort));
            }
            Handled::Request(Request::Abort { id }) => match &running {
                Some((_, h, abort)) if !h.is_finished() => engine.abort_batch(abort),
                _ => {
                    let _ = out_tx.send(ServerEnvelope::error(
                        Some(id),
                        ErrorCode::NoBatchRunning,
                        "no batch is running in this session",
                    ));
                }
            },
        }
    }
    if let Some((_, h, abort)) = running {
        if !h.is_finished() {
            engine.abort_batch(&abort);
        }
        let _ = h.await;
    }
    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn hello() -> &'static str {
        r#"{"v":1,"id":1,"type":"hello","client":"t","protocol":{"major":1,"minor":3}}"#
    }

    fn reply_code(h: &Handled) -> Option<ErrorCode> {
        match h {
            Handled::Reply(ServerEnvelope {
                body: ServerBody::Error { code, .. },
                ..
            })
            | Handled::Close(ServerEnvelope {
                body: ServerBody::Error { code, .. },
                ..
            }) => Some(*code),
            _ => None,
        }
    }

    #[test]
    fn handshake_and_negotiation() {
        let mut s = Session::new(7);
        assert_eq!(
            reply_code(&s.handle_line(r#"{"v":1,"id":0,"type":"ping"}"#)),
            Some(ErrorCode::HelloRequired)
        );
        let h = s.handle_line(hello());
        let Handled::Reply(ServerEnvelope {
            body: ServerBody::Welcome {
                protocol, session, ..
            },
            id: Some(1),
            ..
        }) = h
        else {
            panic!("{h:?}")
        };
        assert_eq!(
            protocol,
            ProtocolVersion { major: 1, minor: 2 },
            "the lower minor"
        );
        assert_eq!(session, 7);
        assert_eq!(s.state(), SessionState::Ready);
        assert_eq!(
            reply_code(&s.handle_line(hello())),
            Some(ErrorCode::AlreadyGreeted)
        );
        assert!(matches!(
            s.handle_line(r#"{"v":1,"id":2,"type":"ping"}"#),
            Handled::Reply(ServerEnvelope {
                body: ServerBody::Pong {},
                ..
            })
        ));
    }

    #[test]
    fn incompatible_versions_close() {
        let mut s = Session::new(1);
        let h = s.handle_line(
            r#"{"v":1,"id":1,"type":"hello","client":"t","protocol":{"major":2,"minor":0}}"#,
        );
        assert!(matches!(h, Handled::Close(_)));
        assert_eq!(s.state(), SessionState::Closed);
        let mut s = Session::new(1);
        assert!(matches!(
            s.handle_line(
                r#"{"v":9,"id":1,"type":"hello","client":"t","protocol":{"major":1,"minor":0}}"#
            ),
            Handled::Close(_)
        ));
    }

    #[test]
    fn strict_parsing() {
        let mut s = Session::new(1);
        s.handle_line(hello());
        for bad in [
            r#"{"v":1,"id":2,"type":"observe","extra":1}"#,
            r#"{"v":1,"id":2,"type":"approve","request":1}"#,
            r#"{"v":1,"id":2,"type":"confirm","request_id":1,"approved":true}"#,
            r#"{"v":1,"type":"ping"}"#,
            r#"{"id":2,"type":"ping"}"#,
            r#"[1,2]"#,
            r#"{"v":1,"id":2,"type":"run_batch","batch":{"actions":[{"op":"press","target":{"label":"x"},"risk":"green"}]}}"#,
        ] {
            assert!(
                reply_code(&s.handle_line(bad)).is_some(),
                "{bad} was accepted"
            );
            assert_eq!(s.state(), SessionState::Ready);
        }
        let h = s.handle_line(r#"{"v":1,"id":3,"type":"run_batch","batch":{"mode":"dry_run","actions":[{"op":"observe"}]}}"#);
        assert!(
            matches!(h, Handled::Request(Request::RunBatch { id: 3, .. })),
            "{h:?}"
        );
    }

    #[test]
    fn the_tool_op_needs_a_1_1_session() {
        let batch = r#"{"v":1,"id":2,"type":"run_batch","batch":{"actions":[{"op":"tool","tool":{"name":"list_dir"}}]}}"#;
        let mut old = Session::new(1);
        old.handle_line(
            r#"{"v":1,"id":1,"type":"hello","client":"t","protocol":{"major":1,"minor":0}}"#,
        );
        assert_eq!(
            reply_code(&old.handle_line(batch)),
            Some(ErrorCode::BadRequest)
        );
        assert_eq!(
            old.state(),
            SessionState::Ready,
            "the connection stays open"
        );
        let mut new = Session::new(2);
        new.handle_line(
            r#"{"v":1,"id":1,"type":"hello","client":"t","protocol":{"major":1,"minor":1}}"#,
        );
        assert!(matches!(
            new.handle_line(batch),
            Handled::Request(Request::RunBatch { id: 2, .. })
        ));
    }

    #[test]
    fn the_auto_mode_needs_a_1_2_session() {
        let batch = r#"{"v":1,"id":2,"type":"run_batch","batch":{"mode":"auto","actions":[{"op":"observe"}]}}"#;
        for (minor, runs) in [(1, false), (2, true)] {
            let mut s = Session::new(1);
            s.handle_line(&format!(
                r#"{{"v":1,"id":1,"type":"hello","client":"t","protocol":{{"major":1,"minor":{minor}}}}}"#
            ));
            let h = s.handle_line(batch);
            match runs {
                true => assert!(
                    matches!(h, Handled::Request(Request::RunBatch { .. })),
                    "{h:?}"
                ),
                false => assert_eq!(reply_code(&h), Some(ErrorCode::BadRequest)),
            }
        }
    }

    #[test]
    fn oversized_lines_close() {
        let mut s = Session::new(1);
        let big = format!(
            r#"{{"v":1,"id":1,"type":"hello","client":"{}","protocol":{{"major":1,"minor":0}}}}"#,
            "x".repeat(MAX_LINE)
        );
        assert!(matches!(s.handle_line(&big), Handled::Close(_)));
    }

    proptest! {
        /// State machine: no request is ever produced before a successful
        /// hello, and any line at all never panics.
        #[test]
        fn no_requests_before_hello(lines in proptest::collection::vec(prop_oneof![
            Just(r#"{"v":1,"id":2,"type":"observe"}"#.to_string()),
            Just(r#"{"v":1,"id":3,"type":"abort"}"#.to_string()),
            Just(r#"{"v":1,"id":4,"type":"run_batch","batch":{"actions":[{"op":"observe"}]}}"#.to_string()),
            Just(r#"{"v":1,"id":5,"type":"ping"}"#.to_string()),
            "\\PC{0,64}",
        ], 0..40)) {
            let mut s = Session::new(1);
            for l in &lines {
                let h = s.handle_line(l);
                prop_assert!(!matches!(h, Handled::Request(_)), "request before hello: {}", l);
                prop_assert_eq!(s.state(), SessionState::AwaitingHello);
            }
        }
    }
}
