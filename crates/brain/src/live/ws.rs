//! WebSocket connections to model services.
//!
//! * `wss://`: TLS by rustls on aws-lc, post-quantum key exchange first
//!   (X25519MLKEM768), certificates checked against the OS trust store.
//! * `ws://`: only to this machine (the local mock servers). A key is
//!   never sent anywhere in the clear.
//!
//! Credentials go in headers flagged sensitive, never in the URL, and are
//! taken out of what a refusing server sends back.

use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::StreamExt;
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use rustls_platform_verifier::BuilderVerifierExt;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use crate::planner::http::Redact;
use tokio_rustls::client::TlsStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};

use super::LiveError;
use deskmage_core::secret::Secret;

/// A TCP or TLS stream.
pub(crate) enum Stream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Stream::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Stream::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_flush(cx),
            Stream::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Stream::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

pub(crate) type Ws = WebSocketStream<Stream>;

/// A header carrying a secret: flagged sensitive, so `http` never prints
/// it.
pub(crate) fn secret_header(prefix: &str, key: &Secret) -> Result<HeaderValue, LiveError> {
    let mut v = HeaderValue::from_str(&format!("{prefix}{}", key.expose())).map_err(|_| {
        LiveError::Config("the API key has characters a header cannot carry".into())
    })?;
    v.set_sensitive(true);
    Ok(v)
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn tls_config() -> Result<Arc<ClientConfig>, LiveError> {
    static CONFIG: OnceLock<Result<Arc<ClientConfig>, String>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let mut c = ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| e.to_string())?
                .with_platform_verifier()
                .map_err(|e| e.to_string())?
                .with_no_client_auth();
            c.alpn_protocols = vec![b"http/1.1".to_vec()];
            Ok(Arc::new(c))
        })
        .clone()
        .map_err(|e| LiveError::Config(format!("TLS: {e}")))
}

/// Where `url` points: host, port, and whether it is TLS. Plain
/// connections are only for this machine.
pub(crate) fn target(url: &str) -> Result<(String, u16, bool), LiveError> {
    let req = url
        .into_client_request()
        .map_err(|e| LiveError::Config(format!("bad URL: {e}")))?;
    let uri = req.uri();
    let tls = match uri.scheme_str() {
        Some("wss") => true,
        Some("ws") => false,
        _ => {
            return Err(LiveError::Config(
                "the URL must be wss:// (or ws:// to this machine)".into(),
            ));
        }
    };
    let host = uri
        .host()
        .ok_or_else(|| LiveError::Config("the URL has no host".into()))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    if !tls && !is_loopback(&host) {
        return Err(LiveError::Config(format!(
            "plain ws:// is only allowed to this machine, not {host}: use wss://"
        )));
    }
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    Ok((host, port, tls))
}

/// A live service's URL as configured: TLS, or this machine ([`target`]),
/// with no credentials, query or fragment in it. The key goes in a header,
/// never in a URL that an error or a log would show.
pub(crate) fn checked_url(url: &str) -> Result<(), LiveError> {
    let u = reqwest::Url::parse(url).map_err(|e| LiveError::Config(format!("bad URL: {e}")))?;
    if !u.username().is_empty() || u.password().is_some() {
        return Err(LiveError::Config(
            "put credentials in the key, not the URL".into(),
        ));
    }
    if u.query().is_some() || u.fragment().is_some() {
        return Err(LiveError::Config(
            "the URL takes no query or fragment (the key goes in the key, not the URL)".into(),
        ));
    }
    target(url).map(|_| ())
}

/// Open a WebSocket to `url` with `headers`, within `timeout`. What a
/// refusal says goes through `redact`.
pub(crate) async fn connect(
    url: &str,
    headers: Vec<(&'static str, HeaderValue)>,
    timeout: Duration,
    redact: &Redact,
) -> Result<Ws, LiveError> {
    let (host, port, tls) = target(url)?;
    let mut req = url
        .into_client_request()
        .map_err(|e| LiveError::Config(format!("bad URL: {e}")))?;
    for (k, v) in headers {
        req.headers_mut().insert(HeaderName::from_static(k), v);
    }
    let dial = async {
        let tcp = TcpStream::connect((host.as_str(), port))
            .await
            .map_err(|e| LiveError::Connect(format!("{host}:{port}: {e}")))?;
        let _ = tcp.set_nodelay(true);
        let stream = if tls {
            let name = ServerName::try_from(host.clone())
                .map_err(|_| LiveError::Config(format!("{host} is not a valid server name")))?;
            let s = TlsConnector::from(tls_config()?)
                .connect(name, tcp)
                .await
                .map_err(|e| LiveError::Connect(format!("TLS with {host}: {e}")))?;
            Stream::Tls(Box::new(s))
        } else {
            Stream::Plain(tcp)
        };
        let cfg = WebSocketConfig::default()
            .max_message_size(Some(64 << 20))
            .max_frame_size(Some(16 << 20));
        let (ws, _) = tokio_tungstenite::client_async_with_config(req, stream, Some(cfg))
            .await
            .map_err(|e| handshake_error(e, redact))?;
        Ok(ws)
    };
    tokio::time::timeout(timeout, dial)
        .await
        .map_err(|_| LiveError::Timeout("connecting to the model service"))?
}

/// A message from the service, as JSON (in a text or binary frame).
pub(crate) fn json_of(m: &Message) -> Option<Result<Value, LiveError>> {
    let parsed = match m {
        Message::Text(t) => serde_json::from_str(t.as_str()),
        Message::Binary(b) => serde_json::from_slice(b),
        _ => return None,
    };
    Some(parsed.map_err(|e| LiveError::Protocol(format!("not JSON: {e}"))))
}

/// A close frame's code and reason (1005: none given).
pub(crate) fn close_of(f: Option<CloseFrame>) -> (u16, String) {
    f.map_or((1005, String::new()), |f| {
        (u16::from(f.code), f.reason.to_string())
    })
}

pub(crate) enum Incoming {
    Msg(Value),
    /// A message that is not JSON.
    Bad(LiveError),
    Closed(u16, String),
}

/// The next message, skipping pings and pongs.
pub(crate) async fn recv(ws: &mut Ws) -> Incoming {
    loop {
        match ws.next().await {
            Some(Ok(Message::Close(f))) => {
                let (code, reason) = close_of(f);
                return Incoming::Closed(code, reason);
            }
            Some(Ok(m)) => match json_of(&m) {
                Some(Ok(v)) => return Incoming::Msg(v),
                Some(Err(e)) => return Incoming::Bad(e),
                None => continue,
            },
            Some(Err(e)) => return Incoming::Closed(1006, e.to_string()),
            None => return Incoming::Closed(1006, "the connection dropped".into()),
        }
    }
}

/// Close cleanly (bounded; the peer's answer is not awaited).
pub(crate) async fn close_ws(ws: &mut Ws, reason: &str) {
    let frame = CloseFrame {
        code: CloseCode::Normal,
        reason: reason.into(),
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.close(Some(frame))).await;
}

/// A refused handshake: its status, and the start of its body. The key is
/// taken out before the body is cut, so no part of a key is left at the
/// cut.
fn handshake_error(e: tungstenite::Error, redact: &Redact) -> LiveError {
    match e {
        tungstenite::Error::Http(resp) => {
            let body = resp
                .body()
                .as_deref()
                .map(String::from_utf8_lossy)
                .unwrap_or_default()
                .into_owned();
            LiveError::Rejected {
                status: resp.status().as_u16(),
                body: redact.text(body).chars().take(400).collect(),
            }
        }
        other => LiveError::Connect(redact.text(other.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_websockets_reach_only_this_machine() {
        assert_eq!(
            target("ws://127.0.0.1:9/x").unwrap(),
            ("127.0.0.1".into(), 9, false)
        );
        assert_eq!(target("ws://[::1]:9/").unwrap().0, "::1");
        assert!(target("ws://localhost/").is_ok());
        for remote in [
            "ws://example.com/",
            "ws://10.0.0.2:80/",
            "ws://generativelanguage.googleapis.com/",
        ] {
            assert!(
                matches!(target(remote), Err(LiveError::Config(_))),
                "{remote}"
            );
        }
        assert_eq!(
            target("wss://api.openai.com/v1/realtime?model=m").unwrap(),
            ("api.openai.com".into(), 443, true)
        );
        assert!(target("https://api.openai.com/").is_err());
    }

    #[test]
    fn a_configured_url_carries_no_key() {
        assert!(checked_url("wss://api.openai.com/v1/realtime").is_ok());
        assert!(checked_url("ws://127.0.0.1:9/live").is_ok());
        for bad in [
            "wss://generativelanguage.googleapis.com/ws?key=AIzaSECRET",
            "wss://user:pw@api.openai.com/v1/realtime",
            "ws://127.0.0.1:9/live#frag",
            "ws://example.com/",
        ] {
            let e = checked_url(bad).unwrap_err();
            assert!(matches!(e, LiveError::Config(_)), "{bad}: {e}");
            assert!(!e.to_string().contains("SECRET"), "{e}");
        }
    }

    #[test]
    fn key_headers_are_flagged_sensitive() {
        let key = Secret::new("sk-test-123").unwrap();
        let h = secret_header("Bearer ", &key).unwrap();
        assert!(h.is_sensitive());
        assert_eq!(h.to_str().unwrap(), "Bearer sk-test-123");
        assert!(!format!("{h:?}").contains("sk-test"), "{h:?}");
    }

    #[test]
    fn tls_prefers_post_quantum_key_exchange() {
        let c = tls_config().unwrap();
        assert_eq!(c.alpn_protocols, [b"http/1.1".to_vec()]);
        let first = c.crypto_provider().kx_groups[0].name();
        assert_eq!(format!("{first:?}"), "X25519MLKEM768");
    }
}
