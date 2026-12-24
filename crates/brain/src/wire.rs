//! One JSON request to a model server, and its JSON reply: the plumbing
//! the grounder and the deciders share.
//!
//! The rules are the planners': `https`, or `http` to this machine only; a
//! server on another machine only when the caller allows it (it is sent
//! what is on the screen); no redirects; the key in a header flagged
//! sensitive, and taken out of any error text; errors never quote the
//! request.

use std::time::Duration;

use deskmage_core::secret::Secret;
use reqwest::Client;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;

use crate::planner::http::{Redact, checked_base, error_message, is_loopback, secret_value};

/// The most of a reply that is read.
const MAX_REPLY: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PostError {
    /// The server could not be reached, or failed.
    Unavailable(String),
    /// It answered, but not with what a reply should be.
    Bad(String),
}

pub(crate) struct JsonPost {
    client: Client,
    endpoint: String,
    redact: Redact,
}

impl JsonPost {
    /// A client for `{url}/{path}`. `what` says what the server is sent,
    /// for the error that refuses another machine.
    pub(crate) fn new(
        url: &str,
        path: &str,
        key: Option<&Secret>,
        allow_remote: bool,
        timeout: Duration,
        what: &str,
    ) -> Result<Self, String> {
        let base = checked_base(url).map_err(|e| e.to_string())?;
        let local = base.host_str().is_some_and(is_loopback);
        if !local && !allow_remote {
            return Err(format!(
                "{} is another machine, and it would be sent {what}: allow it explicitly to use it",
                base.host_str().unwrap_or_default()
            ));
        }
        let mut headers = HeaderMap::new();
        if let Some(k) = key {
            headers.insert(
                AUTHORIZATION,
                secret_value("Bearer ", k.expose()).map_err(|e| e.to_string())?,
            );
        }
        let mut b = Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(timeout)
            .tcp_nodelay(true);
        if local {
            b = b.no_proxy();
        }
        let client = b.build().map_err(|e| format!("HTTP client: {e}"))?;
        Ok(JsonPost {
            client,
            endpoint: format!("{}/{path}", base.as_str().trim_end_matches('/')),
            redact: Redact::new(key),
        })
    }

    /// POST `body`, with any `headers` besides; the reply's JSON.
    pub(crate) async fn post(
        &self,
        body: &Value,
        headers: &[(&'static str, &'static str)],
    ) -> Result<Value, PostError> {
        let unavailable = |m: String| PostError::Unavailable(self.redact.text(m));
        let body = serde_json::to_vec(body).map_err(|e| unavailable(e.to_string()))?;
        let mut req = self
            .client
            .post(&self.endpoint)
            .header(CONTENT_TYPE, "application/json")
            .body(body);
        for (name, value) in headers {
            req = req.header(
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        let mut resp = req.send().await.map_err(|e| unavailable(sent(&e)))?;
        let status = resp.status();
        let mut reply = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| unavailable(sent(&e)))? {
            reply.extend_from_slice(&chunk);
            if reply.len() > MAX_REPLY {
                return Err(PostError::Bad("the reply is too long".into()));
            }
        }
        if !status.is_success() {
            return Err(unavailable(format!(
                "the server answered {}: {}",
                status.as_u16(),
                error_message(&reply)
            )));
        }
        serde_json::from_slice(&reply)
            .map_err(|e| PostError::Bad(format!("the reply is not JSON: {e}")))
    }
}

/// A send error, without the request (which holds the screen).
fn sent(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "no answer in time".into()
    } else if e.is_connect() {
        "could not connect to the server".into()
    } else {
        e.to_string()
    }
}

/// `s` quoted and cut to 200 characters, for an error.
pub(crate) fn clip(s: &str) -> String {
    const MAX: usize = 200;
    match s.char_indices().nth(MAX) {
        Some((i, _)) => format!("{:?}…", &s[..i]),
        None => format!("{s:?}"),
    }
}
