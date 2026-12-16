//! Loopback-only debugging endpoints.
//!
//! A DevTools endpoint grants full control of the browser profile behind
//! it, so opendive accepts exactly one shape:
//!
//! ```text
//! ws://<loopback IP or localhost>:<port>/devtools/{browser|page}/<id>
//! ```
//!
//! Everything else is rejected:
//!
//! * other schemes, including `wss`;
//! * credentials;
//! * query strings and fragments;
//! * backslashes, whitespace and control characters;
//! * non-canonical IP spellings;
//! * any host that is not loopback.
//!
//! The result is a [`LocalEndpoint`] holding a parsed [`SocketAddr`].
//! Connecting code uses that address, never the original string, so no
//! second parser can disagree with this one about which host is meant.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use serde::Deserialize;
use thiserror::Error;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalEndpoint {
    /// Always a loopback address.
    pub addr: SocketAddr,
    /// `/devtools/browser/<id>` or `/devtools/page/<id>`.
    pub path: String,
}

impl LocalEndpoint {
    pub fn ws_url(&self) -> String {
        format!("ws://{}{}", self.addr, self.path)
    }

    /// The HTTP origin for discovery requests (`/json/version`).
    pub fn http_origin(&self) -> String {
        format!("http://{}", self.addr)
    }
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum EndpointError {
    #[error("only ws:// debugging endpoints are accepted")]
    Scheme,
    #[error("credentials in a debugging URL are not accepted")]
    Credentials,
    #[error("query strings and fragments are not accepted")]
    QueryOrFragment,
    #[error("{0:?} is not a loopback address: opendive only attaches to a browser on this machine")]
    NotLoopback(String),
    #[error("missing or invalid port")]
    Port,
    #[error("the path must be /devtools/browser/<id> or /devtools/page/<id>")]
    Path,
    #[error("malformed endpoint: {0}")]
    Malformed(&'static str),
    #[error("the browser reported endpoint port {reported}, but it was queried on {queried}")]
    PortMismatch { queried: u16, reported: u16 },
    #[error("invalid /json/version response: {0}")]
    Version(String),
}

/// Validate a browser debugging WebSocket URL; see the module docs.
pub fn validate_local_endpoint(url: &str) -> Result<LocalEndpoint, EndpointError> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(EndpointError::Malformed("whitespace or control character"));
    }
    if url.contains('\\') {
        return Err(EndpointError::Malformed("backslash"));
    }
    let rest = match url.split_once("://") {
        Some(("ws", rest)) => rest,
        _ => return Err(EndpointError::Scheme),
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => return Err(EndpointError::Path),
    };
    if authority.contains('@') {
        return Err(EndpointError::Credentials);
    }
    if path.contains('?') || path.contains('#') {
        return Err(EndpointError::QueryOrFragment);
    }
    let (host, port) = split_host_port(authority)?;
    let ip = loopback_ip(host)?;
    check_path(path)?;
    Ok(LocalEndpoint {
        addr: SocketAddr::new(ip, port),
        path: path.to_string(),
    })
}

fn split_host_port(authority: &str) -> Result<(&str, u16), EndpointError> {
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (host, after) = v6
            .split_once(']')
            .ok_or(EndpointError::Malformed("unclosed IPv6 bracket"))?;
        (host, after.strip_prefix(':').ok_or(EndpointError::Port)?)
    } else {
        authority.rsplit_once(':').ok_or(EndpointError::Port)?
    };
    if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(EndpointError::Port);
    }
    match port.parse::<u16>() {
        Ok(p) if p != 0 => Ok((host, p)),
        _ => Err(EndpointError::Port),
    }
}

fn loopback_ip(host: &str) -> Result<IpAddr, EndpointError> {
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    // std's parser accepts only canonical dotted-quad IPv4 (no octal, hex,
    // or single-integer forms) and standard IPv6 text.
    let ip: IpAddr = host
        .parse()
        .map_err(|_| EndpointError::NotLoopback(host.to_string()))?;
    if ip.is_loopback() {
        Ok(ip)
    } else {
        Err(EndpointError::NotLoopback(host.to_string()))
    }
}

fn check_path(path: &str) -> Result<(), EndpointError> {
    let id = path
        .strip_prefix("/devtools/browser/")
        .or_else(|| path.strip_prefix("/devtools/page/"))
        .ok_or(EndpointError::Path)?;
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(EndpointError::Path);
    }
    Ok(())
}

/// Parse a profile's `DevToolsActivePort` file, which Chromium writes when
/// remote debugging is on: the port on line 1, the browser path on line 2.
pub fn parse_devtools_active_port(contents: &str) -> Result<LocalEndpoint, EndpointError> {
    let mut lines = contents.lines();
    let port = lines.next().map(str::trim).ok_or(EndpointError::Port)?;
    let path = lines.next().map(str::trim).ok_or(EndpointError::Path)?;
    validate_local_endpoint(&format!("ws://127.0.0.1:{port}{path}"))
}

/// The fields of `GET /json/version` opendive uses.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct VersionInfo {
    #[serde(rename = "Browser")]
    pub browser: String,
    #[serde(rename = "Protocol-Version")]
    pub protocol_version: String,
    #[serde(rename = "webSocketDebuggerUrl")]
    pub ws_url: String,
}

/// Parse a `/json/version` body fetched from `queried`. The advertised
/// endpoint must be loopback and on the queried port.
pub fn parse_version_info(
    body: &str,
    queried: SocketAddr,
) -> Result<(VersionInfo, LocalEndpoint), EndpointError> {
    let info: VersionInfo =
        serde_json::from_str(body).map_err(|e| EndpointError::Version(e.to_string()))?;
    let ep = validate_local_endpoint(&info.ws_url)?;
    if !ep.path.starts_with("/devtools/browser/") {
        return Err(EndpointError::Path);
    }
    if ep.addr.port() != queried.port() {
        return Err(EndpointError::PortMismatch {
            queried: queried.port(),
            reported: ep.addr.port(),
        });
    }
    Ok((info, ep))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "4b1e0c1a-2f5d-4c8e-9a6b-7d3e2f1a0b9c";

    #[test]
    fn accepts_loopback_endpoints_only() {
        for (url, addr) in [
            (
                format!("ws://127.0.0.1:9222/devtools/browser/{ID}"),
                "127.0.0.1:9222",
            ),
            (
                format!("ws://localhost:9222/devtools/browser/{ID}"),
                "127.0.0.1:9222",
            ),
            (
                format!("ws://LOCALHOST:65535/devtools/browser/{ID}"),
                "127.0.0.1:65535",
            ),
            (
                format!("ws://[::1]:9222/devtools/browser/{ID}"),
                "[::1]:9222",
            ),
            (
                format!("ws://127.8.9.10:9222/devtools/browser/{ID}"),
                "127.8.9.10:9222",
            ),
            (
                "ws://127.0.0.1:9222/devtools/page/9A3F0C2B7E1D4A5B8C6D0E1F2A3B4C5D".to_string(),
                "127.0.0.1:9222",
            ),
        ] {
            let ep = validate_local_endpoint(&url).unwrap_or_else(|e| panic!("{url}: {e}"));
            assert_eq!(ep.addr, addr.parse::<SocketAddr>().unwrap(), "{url}");
            assert!(ep.addr.ip().is_loopback());
        }
        let ep =
            validate_local_endpoint(&format!("ws://localhost:9222/devtools/browser/{ID}")).unwrap();
        assert_eq!(
            ep.ws_url(),
            format!("ws://127.0.0.1:9222/devtools/browser/{ID}")
        );
        assert_eq!(ep.http_origin(), "http://127.0.0.1:9222");
    }

    #[test]
    fn rejects_everything_else() {
        use EndpointError::*;
        let p = format!("/devtools/browser/{ID}");
        let cases: Vec<(String, EndpointError)> = vec![
            (format!("wss://127.0.0.1:9222{p}"), Scheme),
            (format!("http://127.0.0.1:9222{p}"), Scheme),
            (format!("WS://127.0.0.1:9222{p}"), Scheme),
            (format!("ws:/127.0.0.1:9222{p}"), Scheme),
            (
                format!("ws://192.168.1.20:9222{p}"),
                NotLoopback("192.168.1.20".into()),
            ),
            (
                format!("ws://0.0.0.0:9222{p}"),
                NotLoopback("0.0.0.0".into()),
            ),
            (
                format!("ws://example.com:9222{p}"),
                NotLoopback("example.com".into()),
            ),
            (
                format!("ws://127.0.0.1.nip.io:9222{p}"),
                NotLoopback("127.0.0.1.nip.io".into()),
            ),
            (
                format!("ws://localhost.:9222{p}"),
                NotLoopback("localhost.".into()),
            ),
            (
                format!("ws://2130706433:9222{p}"),
                NotLoopback("2130706433".into()),
            ),
            (
                format!("ws://0x7f000001:9222{p}"),
                NotLoopback("0x7f000001".into()),
            ),
            (
                format!("ws://0177.0.0.1:9222{p}"),
                NotLoopback("0177.0.0.1".into()),
            ),
            (format!("ws://127.1:9222{p}"), NotLoopback("127.1".into())),
            (
                format!("ws://[::ffff:127.0.0.1]:9222{p}"),
                NotLoopback("::ffff:127.0.0.1".into()),
            ),
            (format!("ws://[::]:9222{p}"), NotLoopback("::".into())),
            (format!("ws://user:pw@127.0.0.1:9222{p}"), Credentials),
            (format!("ws://evil.com@127.0.0.1:9222{p}"), Credentials),
            (format!("ws://127.0.0.1:9222@evil.com{p}"), Credentials),
            (format!("ws://127.0.0.1{p}"), Port),
            (format!("ws://127.0.0.1:{p}"), Port),
            (format!("ws://127.0.0.1:0{p}"), Port),
            (format!("ws://127.0.0.1:65536{p}"), Port),
            (format!("ws://127.0.0.1:+9222{p}"), Port),
            (format!("ws://127.0.0.1:9222{p}?x=1"), QueryOrFragment),
            (format!("ws://127.0.0.1:9222{p}#f"), QueryOrFragment),
            ("ws://127.0.0.1:9222".into(), Path),
            ("ws://127.0.0.1:9222/".into(), Path),
            ("ws://127.0.0.1:9222/json".into(), Path),
            ("ws://127.0.0.1:9222/devtools/browser/".into(), Path),
            ("ws://127.0.0.1:9222/devtools/browser/../../x".into(), Path),
            ("ws://127.0.0.1:9222/devtools/browser/a/b".into(), Path),
            (
                format!("ws://127.0.0.1:9222\\@evil.com{p}"),
                Malformed("backslash"),
            ),
            (
                format!("ws://127.0.0.1:9222{p} "),
                Malformed("whitespace or control character"),
            ),
            (
                format!("ws://127.0.0.1:9222\t{p}"),
                Malformed("whitespace or control character"),
            ),
            (
                "ws://[::1:9222/devtools/browser/x".into(),
                Malformed("unclosed IPv6 bracket"),
            ),
        ];
        for (url, want) in cases {
            assert_eq!(validate_local_endpoint(&url), Err(want), "{url}");
        }
    }

    #[test]
    fn devtools_active_port_file() {
        let ep = parse_devtools_active_port(&format!("9222\n/devtools/browser/{ID}\n")).unwrap();
        assert_eq!(ep.addr, "127.0.0.1:9222".parse::<SocketAddr>().unwrap());
        assert_eq!(ep.path, format!("/devtools/browser/{ID}"));
        assert_eq!(
            parse_devtools_active_port("9222\n"),
            Err(EndpointError::Path)
        );
        assert_eq!(parse_devtools_active_port(""), Err(EndpointError::Port));
        assert_eq!(
            parse_devtools_active_port(&format!("0\n/devtools/browser/{ID}")),
            Err(EndpointError::Port)
        );
        assert_eq!(
            parse_devtools_active_port(&format!("9222@evil.com\n/devtools/browser/{ID}")),
            Err(EndpointError::Credentials)
        );
    }

    #[test]
    fn version_info_must_advertise_the_queried_loopback_port() {
        let queried: SocketAddr = "127.0.0.1:9222".parse().unwrap();
        let body = |ws: &str| {
            format!(
                r#"{{"Browser":"Chrome/143.0.7499.40","Protocol-Version":"1.3","User-Agent":"Mozilla/5.0","V8-Version":"14.3","WebKit-Version":"537.36","webSocketDebuggerUrl":"{ws}"}}"#
            )
        };
        let (info, ep) = parse_version_info(
            &body(&format!("ws://127.0.0.1:9222/devtools/browser/{ID}")),
            queried,
        )
        .unwrap();
        assert_eq!(info.protocol_version, "1.3");
        assert!(info.browser.starts_with("Chrome/"));
        assert_eq!(ep.addr, queried);
        assert_eq!(
            parse_version_info(
                &body(&format!("ws://10.0.0.5:9222/devtools/browser/{ID}")),
                queried
            ),
            Err(EndpointError::NotLoopback("10.0.0.5".into()))
        );
        assert_eq!(
            parse_version_info(
                &body(&format!("ws://127.0.0.1:9333/devtools/browser/{ID}")),
                queried
            ),
            Err(EndpointError::PortMismatch {
                queried: 9222,
                reported: 9333
            })
        );
        assert_eq!(
            parse_version_info(&body("ws://127.0.0.1:9222/devtools/page/ABC"), queried),
            Err(EndpointError::Path)
        );
        assert!(matches!(
            parse_version_info("{}", queried),
            Err(EndpointError::Version(_))
        ));
    }
}
