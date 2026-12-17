//! A grounding model behind an OpenAI-compatible chat server: llama.cpp's
//! `llama-server`, LM Studio, vLLM, `mlx_vlm.server`.

use std::time::Duration;

use opendive_core::ground::{GroundError, GroundFuture, Grounded, Grounder};
use opendive_core::privacy::MaskedFrame;
use opendive_core::secret::Secret;
use reqwest::Client;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap};
use serde_json::{Value, json};

use super::answer::{Answer, PromptStyle, parse_answer};
use crate::live::b64;
use crate::planner::http::{checked_base, error_message, is_loopback, secret_value};

/// The most of a reply that is read: an answer is a few dozen bytes.
const MAX_REPLY: usize = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct HttpGrounderConfig {
    /// The server's OpenAI-compatible root, such as
    /// `http://127.0.0.1:8080/v1`.
    pub url: String,
    /// The model's name on the server (a one-model server ignores it). It
    /// also names the model in aim reports.
    pub model: String,
    pub style: PromptStyle,
    /// For a server that wants one (`Authorization: Bearer`).
    pub key: Option<Secret>,
    /// Let a server on another machine see the (masked) screen, over
    /// https. Without it only this machine's servers are used.
    pub allow_remote: bool,
    /// The longest side of the image sent, in pixels.
    pub max_side: u32,
    pub jpeg_quality: u8,
    /// The longest one answer may take.
    pub timeout: Duration,
    /// The most tokens an answer may have (a point is about 15).
    pub max_tokens: u32,
}

impl HttpGrounderConfig {
    pub fn new(url: impl Into<String>, model: impl Into<String>, style: PromptStyle) -> Self {
        HttpGrounderConfig {
            url: url.into(),
            model: model.into(),
            style,
            key: None,
            allow_remote: false,
            max_side: 1280,
            jpeg_quality: 85,
            timeout: Duration::from_secs(30),
            max_tokens: 64,
        }
    }
}

pub struct HttpGrounder {
    cfg: HttpGrounderConfig,
    client: Client,
    endpoint: String,
}

impl HttpGrounder {
    pub fn new(cfg: HttpGrounderConfig) -> Result<Self, GroundError> {
        let bad = |m: String| GroundError::Unavailable(m);
        let base = checked_base(&cfg.url).map_err(|e| bad(e.to_string()))?;
        let local = base.host_str().is_some_and(is_loopback);
        if !local && !cfg.allow_remote {
            return Err(bad(format!(
                "{} is another machine, and the grounding model sees the screen: allow it \
                 explicitly to use it",
                base.host_str().unwrap_or_default()
            )));
        }
        let mut headers = HeaderMap::new();
        if let Some(k) = &cfg.key {
            headers.insert(
                AUTHORIZATION,
                secret_value("Bearer ", k.expose()).map_err(|e| bad(e.to_string()))?,
            );
        }
        let mut b = Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(cfg.timeout)
            .tcp_nodelay(true);
        if local {
            b = b.no_proxy();
        }
        let client = b.build().map_err(|e| bad(format!("HTTP client: {e}")))?;
        let endpoint = format!("{}/chat/completions", base.as_str().trim_end_matches('/'));
        Ok(HttpGrounder {
            cfg,
            client,
            endpoint,
        })
    }

    pub fn config(&self) -> &HttpGrounderConfig {
        &self.cfg
    }

    /// The request for `target` on the image (a JPEG, base64): the image
    /// before the text, as the models were trained; greedy, no thinking.
    pub fn body(&self, jpeg_b64: &str, target: &str) -> Value {
        json!({
            "model": self.cfg.model,
            "messages": [{
                "role": "user",
                "content": [
                    {
                        "type": "image_url",
                        "image_url": { "url": format!("data:image/jpeg;base64,{jpeg_b64}") }
                    },
                    { "type": "text", "text": self.cfg.style.prompt(target) }
                ]
            }],
            "temperature": 0.0,
            "max_tokens": self.cfg.max_tokens,
            "stream": false,
            "chat_template_kwargs": { "enable_thinking": false }
        })
    }

    async fn ask(&self, frame: &MaskedFrame, target: &str) -> Result<Grounded, GroundError> {
        let unavailable = GroundError::Unavailable;
        let jpeg = frame
            .to_jpeg(self.cfg.max_side, self.cfg.jpeg_quality)
            .map_err(|e| unavailable(format!("encoding the screenshot: {e}")))?;
        let body = serde_json::to_vec(&self.body(&b64(&jpeg), target))
            .map_err(|e| unavailable(e.to_string()))?;
        let mut resp = self
            .client
            .post(&self.endpoint)
            .header(CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|e| unavailable(sent(&e)))?;
        let status = resp.status();
        let mut reply = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| unavailable(sent(&e)))? {
            reply.extend_from_slice(&chunk);
            if reply.len() > MAX_REPLY {
                return Err(GroundError::BadAnswer("the reply is too long".into()));
            }
        }
        if !status.is_success() {
            return Err(unavailable(format!(
                "the server answered {}: {}",
                status.as_u16(),
                error_message(&reply)
            )));
        }
        let v: Value = serde_json::from_slice(&reply)
            .map_err(|e| GroundError::BadAnswer(format!("the reply is not JSON: {e}")))?;
        let text = v["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| GroundError::BadAnswer("the reply has no message".into()))?;
        match parse_answer(text) {
            Some(Answer::At(at)) => Ok(Grounded {
                at,
                confidence: None,
            }),
            Some(Answer::NotFound) => Err(GroundError::NotFound),
            None => Err(GroundError::BadAnswer(clip(text))),
        }
    }
}

impl Grounder for HttpGrounder {
    fn model(&self) -> &str {
        &self.cfg.model
    }

    fn says_not_found(&self) -> bool {
        self.cfg.style.says_not_found()
    }

    fn ground<'a>(&'a self, frame: &'a MaskedFrame, hint: &'a str) -> GroundFuture<'a> {
        Box::pin(self.ask(frame, hint))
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

fn clip(s: &str) -> String {
    const MAX: usize = 200;
    match s.char_indices().nth(MAX) {
        Some((i, _)) => format!("{:?}…", &s[..i]),
        None => format!("{s:?}"),
    }
}
