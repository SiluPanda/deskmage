//! A grounding model behind an OpenAI-compatible chat server: llama.cpp's
//! `llama-server`, LM Studio, vLLM, `mlx_vlm.server`.

use std::time::Duration;

use deskmage_core::ground::{GroundError, GroundFuture, Grounded, Grounder};
use deskmage_core::privacy::MaskedFrame;
use deskmage_core::secret::Secret;
use serde_json::{Value, json};

use super::answer::{Answer, PromptStyle, parse_answer};
use crate::live::b64;
use crate::wire::{JsonPost, PostError, clip};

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
    post: JsonPost,
}

impl HttpGrounder {
    pub fn new(cfg: HttpGrounderConfig) -> Result<Self, GroundError> {
        let post = JsonPost::new(
            &cfg.url,
            "chat/completions",
            cfg.key.as_ref(),
            cfg.allow_remote,
            cfg.timeout,
            "the (masked) screen",
        )
        .map_err(GroundError::Unavailable)?;
        Ok(HttpGrounder { cfg, post })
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
        let jpeg = frame
            .to_jpeg(self.cfg.max_side, self.cfg.jpeg_quality)
            .map_err(|e| GroundError::Unavailable(format!("encoding the screenshot: {e}")))?;
        let v = self
            .post
            .post(&self.body(&b64(&jpeg), target), &[])
            .await
            .map_err(|e| match e {
                PostError::Unavailable(m) => GroundError::Unavailable(m),
                PostError::Bad(m) => GroundError::BadAnswer(m),
            })?;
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
