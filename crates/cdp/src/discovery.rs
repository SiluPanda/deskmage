//! Finding a debugging endpoint the user opted into.
//!
//! Chromium writes `DevToolsActivePort` into its profile directory when
//! remote debugging is on. [`discover`] reads that file from a profile the
//! caller names, then asks the endpoint itself (`GET /json/version`) and
//! accepts it only if both agree. Only the validated loopback socket
//! address is ever dialled.

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::endpoint::{
    EndpointError, LocalEndpoint, VersionInfo, parse_devtools_active_port, parse_version_info,
};

#[derive(Debug, Error)]
pub enum DiscoveryError {
    #[error("no DevToolsActivePort in {0}: remote debugging is off for that profile")]
    NotEnabled(String),
    #[error(transparent)]
    Endpoint(#[from] EndpointError),
    #[error("{0} is not a loopback address")]
    NotLoopback(SocketAddr),
    #[error("the endpoint did not answer: {0}")]
    Io(#[from] std::io::Error),
    #[error("the endpoint did not answer within {0} ms")]
    Timeout(u128),
    #[error("unexpected HTTP response: {0}")]
    Http(String),
    #[error("DevToolsActivePort names {file}, but the browser reports {live}")]
    Mismatch { file: String, live: String },
}

/// The most a `/json/version` response may be.
const MAX_RESPONSE: usize = 64 * 1024;
/// The most a `/json/list` response may be (hundreds of tabs).
const MAX_LIST_RESPONSE: usize = 8 * 1024 * 1024;

/// One target as `/json/list` reports it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
pub struct ListedTarget {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
}

/// `GET /json/list`: the browser's targets, most recently active first
/// (Chromium sorts them by last activity, which a tab gains when it is
/// shown).
pub async fn fetch_list(
    addr: SocketAddr,
    timeout: Duration,
) -> Result<Vec<ListedTarget>, DiscoveryError> {
    if !addr.ip().is_loopback() {
        return Err(DiscoveryError::NotLoopback(addr));
    }
    let body = tokio::time::timeout(timeout, get_bounded(addr, "/json/list", MAX_LIST_RESPONSE))
        .await
        .map_err(|_| DiscoveryError::Timeout(timeout.as_millis()))??;
    serde_json::from_str(&body).map_err(|e| DiscoveryError::Http(format!("/json/list: {e}")))
}

/// `GET /json/version` from a loopback debugging port.
pub async fn fetch_version(
    addr: SocketAddr,
    timeout: Duration,
) -> Result<(VersionInfo, LocalEndpoint), DiscoveryError> {
    if !addr.ip().is_loopback() {
        return Err(DiscoveryError::NotLoopback(addr));
    }
    let body = tokio::time::timeout(timeout, get(addr, "/json/version"))
        .await
        .map_err(|_| DiscoveryError::Timeout(timeout.as_millis()))??;
    Ok(parse_version_info(&body, addr)?)
}

/// The endpoint of the browser running on `profile_dir`, if its remote
/// debugging is on and the live browser confirms it.
pub async fn discover(
    profile_dir: &Path,
    timeout: Duration,
) -> Result<LocalEndpoint, DiscoveryError> {
    let file = profile_dir.join("DevToolsActivePort");
    let contents = tokio::task::spawn_blocking(move || std::fs::read_to_string(file))
        .await
        .map_err(|e| DiscoveryError::Http(e.to_string()))?
        .map_err(|_| DiscoveryError::NotEnabled(profile_dir.display().to_string()))?;
    let from_file = parse_devtools_active_port(&contents)?;
    let (_, live) = fetch_version(from_file.addr, timeout).await?;
    if live.path != from_file.path {
        return Err(DiscoveryError::Mismatch {
            file: from_file.path,
            live: live.path,
        });
    }
    Ok(live)
}

/// A minimal HTTP/1.1 GET: status 200 and a Content-Length body.
async fn get(addr: SocketAddr, path: &str) -> Result<String, DiscoveryError> {
    get_bounded(addr, path, MAX_RESPONSE).await
}

async fn get_bounded(addr: SocketAddr, path: &str, max: usize) -> Result<String, DiscoveryError> {
    let mut stream = TcpStream::connect(addr).await?;
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await?;
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let (head_len, body_len) = loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(DiscoveryError::Http(
                "connection closed before the headers".into(),
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > max {
            return Err(DiscoveryError::Http("response too large".into()));
        }
        if let Some(end) = find(&buf, b"\r\n\r\n") {
            let head = std::str::from_utf8(&buf[..end])
                .map_err(|_| DiscoveryError::Http("headers are not UTF-8".into()))?;
            break (end + 4, parse_head(head)?);
        }
    };
    if body_len > max {
        return Err(DiscoveryError::Http("response too large".into()));
    }
    while buf.len() < head_len + body_len {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(DiscoveryError::Http("connection closed mid-body".into()));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8(buf[head_len..head_len + body_len].to_vec())
        .map_err(|_| DiscoveryError::Http("body is not UTF-8".into()))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Status must be 200; returns the Content-Length.
fn parse_head(head: &str) -> Result<usize, DiscoveryError> {
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap_or_default();
    let mut parts = status.split(' ');
    match (parts.next(), parts.next()) {
        (Some(v), Some("200")) if v.starts_with("HTTP/1.") => {}
        _ => return Err(DiscoveryError::Http(format!("status line {status:?}"))),
    }
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            return v
                .trim()
                .parse()
                .map_err(|_| DiscoveryError::Http(format!("Content-Length {v:?}")));
        }
    }
    Err(DiscoveryError::Http("no Content-Length".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn http_once(response: String) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let n = s.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req.starts_with("GET /json/version HTTP/1.1\r\n"), "{req}");
            assert!(
                req.contains(&format!("Host: {}", s.local_addr().unwrap())),
                "{req}"
            );
            // Answer in two writes: the body arrives after the headers.
            let (head, body) = response.split_at(response.find("\r\n\r\n").unwrap() + 4);
            s.write_all(head.as_bytes()).await.unwrap();
            s.write_all(body.as_bytes()).await.unwrap();
        });
        addr
    }

    fn version_body(port: u16) -> String {
        format!(
            r#"{{"Browser":"Chrome/159.0.0.0","Protocol-Version":"1.3","webSocketDebuggerUrl":"ws://127.0.0.1:{port}/devtools/browser/abc-123"}}"#
        )
    }

    #[tokio::test]
    async fn version_is_fetched_from_the_loopback_port_and_cross_checked() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        // A server on another port whose answer names `port`: rejected.
        let body = version_body(port);
        let wrong = http_once(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ))
        .await;
        assert!(matches!(
            fetch_version(wrong, Duration::from_secs(2)).await,
            Err(DiscoveryError::Endpoint(EndpointError::PortMismatch { .. }))
        ));
        // The right port: accepted.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body = version_body(addr.port());
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await.unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            s.write_all(resp.as_bytes()).await.unwrap();
        });
        let (info, ep) = fetch_version(addr, Duration::from_secs(2)).await.unwrap();
        assert_eq!(info.browser, "Chrome/159.0.0.0");
        assert_eq!(ep.addr, addr);
        assert_eq!(ep.path, "/devtools/browser/abc-123");
    }

    #[tokio::test]
    async fn non_loopback_and_bad_responses_are_refused() {
        let lan: SocketAddr = "192.168.1.10:9222".parse().unwrap();
        assert!(matches!(
            fetch_version(lan, Duration::from_secs(1)).await,
            Err(DiscoveryError::NotLoopback(_))
        ));
        let not_found =
            http_once("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into()).await;
        assert!(matches!(
            fetch_version(not_found, Duration::from_secs(2)).await,
            Err(DiscoveryError::Http(_))
        ));
        assert_eq!(
            parse_head("HTTP/1.1 200 OK\r\ncontent-length: 12").unwrap(),
            12
        );
        assert!(parse_head("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked").is_err());
    }

    #[tokio::test]
    async fn a_profile_without_remote_debugging_is_reported_as_such() {
        let dir = std::env::temp_dir().join(format!(
            "opendive-discovery-test-{}-{}",
            std::process::id(),
            line!()
        ));
        std::fs::create_dir(&dir).unwrap();
        let r = discover(&dir, Duration::from_secs(1)).await;
        std::fs::remove_dir(&dir).unwrap();
        assert!(matches!(r, Err(DiscoveryError::NotEnabled(_))), "{r:?}");
    }
}
