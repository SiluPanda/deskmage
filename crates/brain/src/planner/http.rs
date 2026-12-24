//! HTTP for the planners that are not served by an SDK.

use std::time::Duration;

use deskmage_core::secret::Secret;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use reqwest::{Client, Response, Url};
use serde_json::Value;

use super::PlannerError;

/// The most of an error body that is read.
const MAX_ERROR_BODY: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    pub connect: Duration,
    /// Until the response headers arrive (the provider accepted the
    /// request). Local servers loading a model can take a while.
    pub headers: Duration,
    /// The longest pause inside a streamed reply.
    pub read: Duration,
}

impl Timeouts {
    pub const CLOUD: Timeouts = Timeouts {
        connect: Duration::from_secs(10),
        headers: Duration::from_secs(60),
        read: Duration::from_secs(60),
    };
    pub const LOCAL: Timeouts = Timeouts {
        connect: Duration::from_secs(5),
        headers: Duration::from_secs(300),
        read: Duration::from_secs(120),
    };
}

pub(crate) fn is_loopback(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// A base URL the planners may use: `https`, or `http` to this machine
/// only (a key or a screenshot never crosses the network unencrypted).
/// It holds no credentials, query or fragment: a key in it would be shown
/// wherever the URL is (an error names it), and a path is added to it.
pub(crate) fn checked_base(url: &str) -> Result<Url, PlannerError> {
    let u = Url::parse(url.trim_end_matches('/'))
        .map_err(|e| PlannerError::Config(format!("bad planner URL: {e}")))?;
    if !u.username().is_empty() || u.password().is_some() {
        return Err(PlannerError::Config(
            "put credentials in the key, not the URL".into(),
        ));
    }
    if u.query().is_some() || u.fragment().is_some() {
        return Err(PlannerError::Config(
            "the planner URL takes no query or fragment (a key goes in the key, not the URL)"
                .into(),
        ));
    }
    match u.scheme() {
        "https" => Ok(u),
        "http" if u.host_str().is_some_and(is_loopback) => Ok(u),
        "http" => Err(PlannerError::Config(format!(
            "plain http is only for this machine; use https for {}",
            u.host_str().unwrap_or_default()
        ))),
        s => Err(PlannerError::Config(format!("unsupported URL scheme {s}"))),
    }
}

/// A header value holding a secret: flagged so it is never logged.
pub(crate) fn secret_value(prefix: &str, secret: &str) -> Result<HeaderValue, PlannerError> {
    let mut v = HeaderValue::from_str(&format!("{prefix}{secret}"))
        .map_err(|_| PlannerError::Config("the key has characters a header cannot carry".into()))?;
    v.set_sensitive(true);
    Ok(v)
}

/// Takes keys out of text a server sent back (an error message may quote
/// one), so a key never reaches a log.
#[derive(Clone, Default)]
pub(crate) struct Redact(Vec<Secret>);

impl Redact {
    pub(crate) fn new(key: Option<&Secret>) -> Self {
        Redact(key.cloned().into_iter().collect())
    }

    /// Takes `key` out too.
    pub(crate) fn and(mut self, key: Secret) -> Self {
        self.0.push(key);
        self
    }

    pub(crate) fn scrub(&self, s: &mut String) {
        for k in &self.0 {
            if !k.expose().is_empty() && s.contains(k.expose()) {
                *s = s.replace(k.expose(), "[key]");
            }
        }
    }

    /// `s`, with the key taken out.
    pub(crate) fn text(&self, mut s: String) -> String {
        self.scrub(&mut s);
        s
    }

    /// The error, with the key taken out of its message.
    pub(crate) fn error(&self, mut e: PlannerError) -> PlannerError {
        match &mut e {
            PlannerError::Config(m)
            | PlannerError::Connect(m)
            | PlannerError::Stream(m)
            | PlannerError::Protocol(m)
            | PlannerError::Status { message: m, .. } => self.scrub(m),
            PlannerError::Timeout(_) => {}
        }
        e
    }
}

/// The header that carries a key: its name, the value's prefix, the key.
pub(crate) type KeyHeader<'a> = (&'static str, &'static str, &'a Secret);

pub(crate) struct Http {
    client: Client,
    base: Url,
    timeouts: Timeouts,
    redact: Redact,
}

impl Http {
    pub(crate) fn new(
        base: &str,
        key: Option<KeyHeader<'_>>,
        timeouts: Timeouts,
    ) -> Result<Self, PlannerError> {
        let base = checked_base(base)?;
        let mut map = HeaderMap::new();
        if let Some((name, prefix, k)) = key {
            map.insert(
                HeaderName::from_static(name),
                secret_value(prefix, k.expose())?,
            );
        }
        let mut b = Client::builder()
            .default_headers(map)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(timeouts.connect)
            .read_timeout(timeouts.read)
            .tcp_nodelay(true)
            // Compression would hold back a streamed reply.
            .no_gzip();
        if base.host_str().is_some_and(is_loopback) {
            b = b.no_proxy();
        }
        let client = b
            .build()
            .map_err(|e| PlannerError::Config(format!("HTTP client: {e}")))?;
        Ok(Http {
            client,
            base,
            timeouts,
            redact: Redact::new(key.map(|(_, _, k)| k)),
        })
    }

    /// For the errors of a reply being streamed.
    pub(crate) fn redact(&self) -> Redact {
        self.redact.clone()
    }

    pub(crate) fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base.as_str().trim_end_matches('/'))
    }

    /// POST JSON; the response once the provider has accepted it.
    pub(crate) async fn post(&self, path: &str, body: &Value) -> Result<Response, PlannerError> {
        let body = serde_json::to_vec(body).map_err(|e| PlannerError::Config(e.to_string()))?;
        let send = self
            .client
            .post(self.url(path))
            .header(CONTENT_TYPE, "application/json")
            .body(body)
            .send();
        let resp = tokio::time::timeout(self.timeouts.headers, send)
            .await
            .map_err(|_| PlannerError::Timeout("before answering"))?
            .map_err(|e| self.redact.error(send_error(&e)))?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        Err(self.redact.error(status_error(resp).await))
    }
}

fn send_error(e: &reqwest::Error) -> PlannerError {
    // The URL never carries a key ([`checked_base`]), so it may be shown.
    if e.is_timeout() {
        PlannerError::Timeout("connecting")
    } else {
        PlannerError::Connect(e.to_string())
    }
}

async fn status_error(mut resp: Response) -> PlannerError {
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(Duration::from_secs_f64);
    let mut body = Vec::new();
    let read = async {
        while let Ok(Some(chunk)) = resp.chunk().await {
            body.extend_from_slice(&chunk);
            if body.len() >= MAX_ERROR_BODY {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), read).await;
    PlannerError::Status {
        status,
        message: error_message(&body),
        retry_after,
    }
}

/// The message in a provider's error body, which comes in several shapes.
pub(crate) fn error_message(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    if let Ok(v) = serde_json::from_str::<Value>(&text) {
        let found = [
            &v["error"]["message"],
            &v["error"],
            &v["message"],
            &v["detail"],
        ]
        .into_iter()
        .find_map(|m| m.as_str().map(str::to_string));
        if let Some(m) = found {
            return clip(&m);
        }
    }
    clip(text.trim())
}

fn clip(s: &str) -> String {
    const MAX: usize = 500;
    match s.char_indices().nth(MAX) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// The next piece of a streamed body; `None` at its end.
pub(crate) async fn chunk(resp: &mut Response) -> Result<Option<Vec<u8>>, PlannerError> {
    match resp.chunk().await {
        Ok(c) => Ok(c.map(|b| b.to_vec())),
        Err(e) if e.is_timeout() => Err(PlannerError::Timeout("in the middle of the reply")),
        Err(e) => Err(PlannerError::Stream(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_screens_never_cross_the_network_in_the_clear() {
        assert!(checked_base("https://api.openai.com/v1").is_ok());
        assert!(checked_base("http://127.0.0.1:11434").is_ok());
        assert!(checked_base("http://localhost:8000/v1/").is_ok());
        assert!(checked_base("http://[::1]:8000").is_ok());
        for bad in [
            "http://192.168.1.20:11434",
            "http://ollama.lan",
            "ftp://example.com",
            "https://user:pw@example.com",
            "not a url",
            // A key in a query would be shown in errors, and a path added
            // after it would land in the query.
            "https://gateway.example/v1?api_key=SECRET",
            "http://127.0.0.1:8000/v1#frag",
        ] {
            assert!(
                matches!(checked_base(bad), Err(PlannerError::Config(_))),
                "{bad}"
            );
        }
        let e = checked_base("https://gateway.example/v1?api_key=SECRET").unwrap_err();
        assert!(!e.to_string().contains("SECRET"), "{e}");
    }

    #[test]
    fn every_key_is_taken_out_of_what_a_server_says() {
        let r = Redact::new(Secret::new("sk-one").as_ref()).and(Secret::new("tok-two").unwrap());
        assert_eq!(
            r.text("sk-one and tok-two, then sk-one".into()),
            "[key] and [key], then [key]"
        );
        assert_eq!(Redact::default().text("sk-one".into()), "sk-one");
    }

    #[test]
    fn error_bodies_of_every_provider_give_their_message() {
        assert_eq!(
            error_message(
                br#"{"error":{"message":"Incorrect API key","type":"invalid_request_error"}}"#
            ),
            "Incorrect API key"
        );
        assert_eq!(
            error_message(br#"{"error":"model 'x' not found"}"#),
            "model 'x' not found"
        );
        assert_eq!(
            error_message(br#"{"error":{"code":400,"message":"API key not valid","status":"INVALID_ARGUMENT"}}"#),
            "API key not valid"
        );
        assert_eq!(error_message(b"  Bad Gateway \n"), "Bad Gateway");
        assert_eq!(error_message(&[b'x'; 600]).chars().count(), 501);
    }

    #[test]
    fn a_key_a_server_quotes_back_is_taken_out_of_every_error() {
        let key = Secret::new("sk-quoted-0123456789").unwrap();
        let r = Redact::new(Some(&key));
        let quoted =
            |m: &str| format!("bad key {m} (sk-quoted-0123456789 again: sk-quoted-0123456789)");
        for e in [
            PlannerError::Config(quoted("a")),
            PlannerError::Connect(quoted("b")),
            PlannerError::Stream(quoted("c")),
            PlannerError::Protocol(quoted("d")),
            PlannerError::Status {
                status: 401,
                message: quoted("e"),
                retry_after: None,
            },
        ] {
            let shown = r.error(e).to_string();
            assert!(!shown.contains(key.expose()), "{shown}");
            assert!(
                shown.contains("bad key") && shown.contains("[key] again: [key]"),
                "{shown}"
            );
        }
        let plain = PlannerError::Stream("no key here".into());
        assert_eq!(Redact::default().error(plain.clone()), plain);
        assert_eq!(
            r.error(PlannerError::Timeout("x")),
            PlannerError::Timeout("x")
        );
    }

    #[test]
    fn key_headers_are_flagged_sensitive() {
        let v = secret_value("Bearer ", "sk-1").unwrap();
        assert!(v.is_sensitive());
        assert!(secret_value("", "a\nb").is_err());
    }
}
