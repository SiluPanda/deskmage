//! Gemini as a planner: `streamGenerateContent` with server-sent events,
//! the key in the `x-goog-api-key` header.
//!
//! A reply's thought signature is kept and sent back with its text when
//! the next turn goes to the same model, so the model keeps its
//! reasoning across turns.

use std::sync::Arc;
use std::time::Instant;

use opendive_core::secret::Secret;
use serde_json::{Value, json};

use super::http::{self, Http, Timeouts};
use super::sse::Sse;
use super::{
    Native, Part, PlanFuture, PlanRequest, Planner, PlannerError, StopReason, Turn, Usage,
    conversation, spawn_reply,
};
use crate::live::b64;

pub const NAME: &str = "gemini";
pub const DEFAULT_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

#[derive(Clone, Debug)]
pub struct GeminiPlannerConfig {
    pub url: String,
    /// With or without the `models/` prefix.
    pub model: String,
    pub key: Secret,
    /// `thinkingConfig.thinkingLevel` (`MINIMAL`, `LOW`, `MEDIUM`, `HIGH`);
    /// `None` leaves it to the model.
    pub thinking_level: Option<String>,
    pub timeouts: Timeouts,
}

impl GeminiPlannerConfig {
    pub fn new(model: impl Into<String>, key: Secret) -> Self {
        GeminiPlannerConfig {
            url: DEFAULT_URL.into(),
            model: model.into(),
            key,
            thinking_level: None,
            timeouts: Timeouts::CLOUD,
        }
    }
}

pub struct GeminiPlanner {
    cfg: Arc<GeminiPlannerConfig>,
    model: String,
    http: Http,
}

impl GeminiPlanner {
    pub fn new(cfg: GeminiPlannerConfig) -> Result<Self, PlannerError> {
        let model = cfg.model.trim_start_matches("models/").to_string();
        if model.is_empty()
            || !model
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
        {
            return Err(PlannerError::Config(format!(
                "bad Gemini model name {:?}",
                cfg.model
            )));
        }
        let http = Http::new(
            &cfg.url,
            Some(("x-goog-api-key", "", &cfg.key)),
            cfg.timeouts,
        )?;
        Ok(GeminiPlanner {
            cfg: Arc::new(cfg),
            model,
            http,
        })
    }

    pub(crate) fn body(&self, req: &PlanRequest) -> Result<Value, PlannerError> {
        let contents: Vec<Value> = conversation(req)?
            .into_iter()
            .map(|t| match t {
                Turn::User(parts) => json!({
                    "role": "user",
                    "parts": parts.iter().map(|p| match p {
                        Part::Text(t) => json!({ "text": t }),
                        Part::Image(a) => json!({ "inlineData": { "mimeType": a.mime, "data": b64(&a.data) } }),
                    }).collect::<Vec<_>>(),
                }),
                Turn::Assistant(r) => match r.native {
                    Some(n) if n.provider == NAME && n.model == self.model => {
                        json!({ "role": "model", "parts": n.content })
                    }
                    _ => json!({ "role": "model", "parts": [{ "text": r.text }] }),
                },
            })
            .collect();
        let mut config = json!({ "maxOutputTokens": req.max_tokens });
        if let Some(level) = &self.cfg.thinking_level {
            config["thinkingConfig"] = json!({ "thinkingLevel": level });
        }
        Ok(json!({
            "systemInstruction": { "parts": [{ "text": req.system }] },
            "contents": contents,
            "generationConfig": config,
        }))
    }
}

fn finish_reason(r: &str) -> StopReason {
    match r {
        "STOP" => StopReason::Done,
        "MAX_TOKENS" => StopReason::MaxTokens,
        "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII" | "IMAGE_SAFETY"
        | "LANGUAGE" => StopReason::Refused {
            category: Some(r.to_ascii_lowercase()),
        },
        other => StopReason::Other(other.into()),
    }
}

fn usage(u: &Value) -> Usage {
    let n = |x: &Value| x.as_u64().unwrap_or(0);
    let output = n(&u["candidatesTokenCount"]) + n(&u["thoughtsTokenCount"]);
    Usage {
        input_tokens: n(&u["promptTokenCount"]),
        output_tokens: output,
        cached_tokens: n(&u["cachedContentTokenCount"]),
        total_tokens: n(&u["totalTokenCount"]),
    }
}

impl Planner for GeminiPlanner {
    fn name(&self) -> &'static str {
        NAME
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn plan<'a>(&'a self, req: &'a PlanRequest) -> PlanFuture<'a> {
        Box::pin(async move {
            let body = self.body(req)?;
            let started = Instant::now();
            let path = format!("/models/{}:streamGenerateContent?alt=sse", self.model);
            let mut resp = self.http.post(&path, &body).await?;
            let asked = self.model.clone();
            Ok(spawn_reply(
                started,
                self.http.redact(),
                move |mut sink| async move {
                    let mut sse = Sse::default();
                    let mut events = Vec::new();
                    let (mut stop, mut used, mut signature) =
                        (None, Usage::default(), None::<String>);
                    loop {
                        let chunk = http::chunk(&mut resp).await?;
                        match &chunk {
                            Some(c) => sse.push(c, &mut events)?,
                            None => sse.finish(&mut events)?,
                        }
                        for e in events.drain(..) {
                            let v: Value = serde_json::from_str(&e.data).map_err(|_| {
                                PlannerError::Protocol("an event is not JSON".into())
                            })?;
                            if let Some(err) = v.get("error") {
                                let msg = err["message"].as_str().unwrap_or("error");
                                return Err(PlannerError::Stream(msg.into()));
                            }
                            if let Some(block) = v["promptFeedback"]["blockReason"].as_str() {
                                stop = Some(StopReason::Refused {
                                    category: Some(block.to_ascii_lowercase()),
                                });
                            }
                            if v["usageMetadata"].is_object() {
                                used = usage(&v["usageMetadata"]);
                            }
                            let cand = &v["candidates"][0];
                            for p in cand["content"]["parts"].as_array().into_iter().flatten() {
                                if let Some(s) = p["thoughtSignature"].as_str() {
                                    signature = Some(s.to_string());
                                }
                                if p["thought"] == true {
                                    continue;
                                }
                                if let Some(t) = p["text"].as_str()
                                    && !sink.push(t).await
                                {
                                    return Ok(sink.outcome(
                                        StopReason::Abandoned,
                                        Usage::default(),
                                        asked,
                                        None,
                                    ));
                                }
                            }
                            if let Some(r) = cand["finishReason"].as_str() {
                                stop = Some(finish_reason(r));
                            }
                        }
                        if chunk.is_none() {
                            let Some(stop) = stop else {
                                return Err(PlannerError::Stream("the reply ended early".into()));
                            };
                            let native = (stop == StopReason::Done).then(|| {
                                let mut part = json!({ "text": sink.text() });
                                if let Some(s) = &signature {
                                    part["thoughtSignature"] = json!(s);
                                }
                                Native {
                                    provider: NAME,
                                    model: asked.clone(),
                                    content: json!([part]),
                                }
                            });
                            return Ok(sink.outcome(stop, used, asked, native));
                        }
                    }
                },
            ))
        })
    }
}
