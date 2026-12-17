//! OpenAI's Decisions API (`POST /v1/decisions`).

use std::time::{Duration, Instant};

use opendive_core::decide::{DecideError, DecideFuture, Decider, Decision, Question};
use opendive_core::privacy::MaskedFrame;
use opendive_core::secret::Secret;
use serde_json::{Value, json};

use super::{SENT, by_name, failed, jpeg, said};
use crate::live::b64;
use crate::wire::JsonPost;

#[derive(Clone, Debug)]
pub struct DecisionsConfig {
    /// `https://api.openai.com/v1`, or a compatible service.
    pub url: String,
    pub model: String,
    pub key: Option<Secret>,
    pub allow_remote: bool,
    /// Show the model the (masked) screen.
    pub vision: bool,
    pub max_side: u32,
    pub jpeg_quality: u8,
    pub timeout: Duration,
}

impl DecisionsConfig {
    pub const URL: &str = "https://api.openai.com/v1";

    pub fn new(model: impl Into<String>) -> Self {
        DecisionsConfig {
            url: Self::URL.into(),
            model: model.into(),
            key: None,
            allow_remote: false,
            vision: false,
            max_side: 1024,
            jpeg_quality: 80,
            timeout: Duration::from_secs(20),
        }
    }
}

pub struct OpenAiDecisions {
    cfg: DecisionsConfig,
    post: JsonPost,
}

impl OpenAiDecisions {
    pub fn new(cfg: DecisionsConfig) -> Result<Self, DecideError> {
        let post = JsonPost::new(
            &cfg.url,
            "decisions",
            cfg.key.as_ref(),
            cfg.allow_remote,
            cfg.timeout,
            SENT,
        )
        .map_err(DecideError::Unavailable)?;
        Ok(OpenAiDecisions { cfg, post })
    }

    pub fn body(&self, q: &Question, jpeg_b64: Option<&str>) -> Value {
        let mut content = Vec::new();
        if !q.context.trim().is_empty() {
            content.push(json!({ "type": "input_text", "text": q.context }));
        }
        if let Some(img) = jpeg_b64 {
            content.push(json!({
                "type": "input_image",
                "image_url": format!("data:image/jpeg;base64,{img}"),
                "detail": "auto"
            }));
        }
        let input = if content.is_empty() {
            json!("")
        } else {
            json!([{ "type": "message", "role": "user", "content": content }])
        };
        let choices: Vec<Value> = q
            .choices
            .iter()
            .map(|c| json!({ "value": c.id, "description": said(c) }))
            .collect();
        json!({
            "model": self.cfg.model,
            "input": input,
            "questions": [{
                "type": "choice",
                "name": "q",
                "instructions": q.instructions,
                "choices": choices
            }]
        })
    }

    async fn ask(
        &self,
        q: &Question,
        frame: Option<&MaskedFrame>,
    ) -> Result<Decision, DecideError> {
        let started = Instant::now();
        let image = match frame.filter(|_| self.cfg.vision) {
            Some(f) => Some(b64(&jpeg(f, self.cfg.max_side, self.cfg.jpeg_quality)?)),
            None => None,
        };
        let v = self
            .post
            .post(&self.body(q, image.as_deref()), &[])
            .await
            .map_err(failed)?;
        let a = &v["answers"][0];
        let probs = match a["type"].as_str() {
            Some("refusal") => return Err(DecideError::Refused),
            Some("choice") => {
                let listed = a["probabilities"].as_array().cloned().unwrap_or_default();
                let p_of = |id: &str| {
                    listed
                        .iter()
                        .find(|p| p["value"].as_str() == Some(id))
                        .and_then(|p| p["probability"].as_f64())
                };
                if listed.is_empty() {
                    // Only the choice and its confidence: the others share
                    // the rest.
                    let chosen = a["choice"].as_str();
                    let conf = a["confidence"].as_f64();
                    by_name(
                        &q.choices,
                        |id| (Some(id) == chosen).then_some(conf).flatten(),
                        false,
                    )?
                } else {
                    by_name(&q.choices, p_of, false)?
                }
            }
            _ => {
                return Err(DecideError::BadAnswer(
                    "the reply has no answer to the question".into(),
                ));
            }
        };
        Ok(Decision {
            probs,
            coverage: None,
            model: v["model"]
                .as_str()
                .filter(|m| !m.is_empty())
                .unwrap_or(&self.cfg.model)
                .to_string(),
            elapsed: started.elapsed(),
            calibrated: false,
        })
    }
}

impl Decider for OpenAiDecisions {
    fn model(&self) -> &str {
        &self.cfg.model
    }

    fn sees(&self) -> bool {
        self.cfg.vision
    }

    fn decide<'a>(&'a self, q: &'a Question, frame: Option<&'a MaskedFrame>) -> DecideFuture<'a> {
        Box::pin(self.ask(q, frame))
    }
}
