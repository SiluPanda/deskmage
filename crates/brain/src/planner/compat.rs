//! Any OpenAI-compatible Chat Completions server as a planner: DeepSeek,
//! OpenRouter, vLLM, LM Studio, llama.cpp's server, MLX servers, … Local
//! servers need no key.
//!
//! Reasoning text (`reasoning_content`, as DeepSeek and others stream it)
//! is not part of the plan and is skipped.

use std::sync::Arc;
use std::time::Instant;

use deskmage_core::secret::Secret;
use serde_json::{Value, json};

use super::http::{self, Http, Timeouts, is_loopback};
use super::sse::Sse;
use super::{
    Grammar, Part, PlanFuture, PlanRequest, Planner, PlannerError, StopReason, Turn, Usage,
    conversation, joined_text, spawn_reply,
};
use crate::live::b64;

pub const NAME: &str = "openai-compatible";

#[derive(Clone, Debug)]
pub struct CompatConfig {
    /// The API root, such as `https://api.deepseek.com/v1` or
    /// `http://127.0.0.1:8000/v1`.
    pub url: String,
    pub model: String,
    pub key: Option<Secret>,
    /// Ask for token usage at the end of the stream
    /// (`stream_options.include_usage`). A few servers reject the field.
    pub include_usage: bool,
    /// `temperature` (`None`: the server's default; some models refuse it).
    pub temperature: Option<f32>,
    /// Whether the model thinks first, for servers that read it from
    /// `chat_template_kwargs` (llama.cpp, vLLM, SGLang). `None`: not sent.
    pub think: Option<bool>,
    /// Whether it is llama.cpp's server, which takes [`PlanRequest::grammar`],
    /// and whether it has an add-on (a LoRA) to leave out for an answer that
    /// is no list of steps.
    pub grammars: bool,
    pub add_on: bool,
    pub timeouts: Timeouts,
}

impl CompatConfig {
    pub fn new(url: impl Into<String>, model: impl Into<String>, key: Option<Secret>) -> Self {
        let url = url.into();
        let local = super::http::checked_base(&url)
            .ok()
            .and_then(|u| u.host_str().map(is_loopback))
            .unwrap_or(false);
        CompatConfig {
            url,
            model: model.into(),
            key,
            include_usage: true,
            temperature: None,
            think: None,
            grammars: false,
            add_on: false,
            timeouts: if local {
                Timeouts::LOCAL
            } else {
                Timeouts::CLOUD
            },
        }
    }
}

pub struct CompatPlanner {
    cfg: Arc<CompatConfig>,
    http: Http,
}

impl CompatPlanner {
    pub fn new(cfg: CompatConfig) -> Result<Self, PlannerError> {
        let key = cfg.key.as_ref().map(|k| ("authorization", "Bearer ", k));
        let http = Http::new(&cfg.url, key, cfg.timeouts)?;
        Ok(CompatPlanner {
            cfg: Arc::new(cfg),
            http,
        })
    }

    pub(crate) fn body(&self, req: &PlanRequest) -> Result<Value, PlannerError> {
        let mut messages = vec![json!({ "role": "system", "content": req.system })];
        for t in conversation(req)? {
            messages.push(match t {
                // Plain text as a string: the form every server takes.
                Turn::User(parts) if parts.iter().all(|p| matches!(p, Part::Text(_))) => {
                    json!({ "role": "user", "content": joined_text(&parts) })
                }
                Turn::User(parts) => json!({
                    "role": "user",
                    "content": parts.iter().map(|p| match p {
                        Part::Text(t) => json!({ "type": "text", "text": t }),
                        Part::Image(a) => json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:{};base64,{}", a.mime, b64(&a.data)) },
                        }),
                    }).collect::<Vec<_>>(),
                }),
                Turn::Assistant(r) => json!({ "role": "assistant", "content": r.text }),
            });
        }
        let mut body = json!({
            "model": self.cfg.model,
            "messages": messages,
            "max_tokens": req.max_tokens,
            "stream": true,
        });
        if self.cfg.include_usage {
            body["stream_options"] = json!({ "include_usage": true });
        }
        if let Some(t) = self.cfg.temperature {
            body["temperature"] = json!(t);
        }
        if let Some(t) = self.cfg.think {
            body["chat_template_kwargs"] = json!({ "enable_thinking": t });
        }
        match req.grammar.as_ref().filter(|_| self.cfg.grammars) {
            Some(Grammar::Steps(g)) => body["grammar"] = json!(g),
            Some(Grammar::Answer(g)) => {
                body["grammar"] = json!(g);
                if self.cfg.add_on {
                    body["lora"] = json!([{ "id": 0, "scale": 0.0 }]);
                }
            }
            None => {}
        }
        Ok(body)
    }
}

fn usage(u: &Value) -> Usage {
    let n = |x: &Value| x.as_u64().unwrap_or(0);
    let cached =
        n(&u["prompt_tokens_details"]["cached_tokens"]).max(n(&u["prompt_cache_hit_tokens"]));
    Usage {
        input_tokens: n(&u["prompt_tokens"]),
        output_tokens: n(&u["completion_tokens"]),
        cached_tokens: cached,
        total_tokens: n(&u["total_tokens"]),
    }
}

fn finish_reason(r: &str) -> StopReason {
    match r {
        "stop" => StopReason::Done,
        "length" => StopReason::MaxTokens,
        "content_filter" => StopReason::Refused {
            category: Some("content_filter".into()),
        },
        other => StopReason::Other(other.into()),
    }
}

impl Planner for CompatPlanner {
    fn name(&self) -> &'static str {
        NAME
    }

    fn model(&self) -> &str {
        &self.cfg.model
    }

    fn plan<'a>(&'a self, req: &'a PlanRequest) -> PlanFuture<'a> {
        Box::pin(async move {
            let body = self.body(req)?;
            let started = Instant::now();
            let mut resp = self.http.post("/chat/completions", &body).await?;
            let mut model = self.cfg.model.clone();
            Ok(spawn_reply(
                started,
                self.http.redact(),
                move |mut sink| async move {
                    let mut sse = Sse::default();
                    let mut events = Vec::new();
                    let mut stop = None;
                    let mut used = Usage::default();
                    loop {
                        let chunk = http::chunk(&mut resp).await?;
                        match &chunk {
                            Some(c) => sse.push(c, &mut events)?,
                            None => sse.finish(&mut events)?,
                        }
                        for e in events.drain(..) {
                            if e.data.trim() == "[DONE]" {
                                let stop = stop.unwrap_or(StopReason::Done);
                                return Ok(sink.outcome(stop, used, model, None));
                            }
                            let v: Value = serde_json::from_str(&e.data).map_err(|_| {
                                PlannerError::Protocol("an event is not JSON".into())
                            })?;
                            if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                                let msg =
                                    err["message"].as_str().or(err.as_str()).unwrap_or("error");
                                return Err(PlannerError::Stream(msg.into()));
                            }
                            if let Some(m) = v["model"].as_str().filter(|m| !m.is_empty()) {
                                m.clone_into(&mut model);
                            }
                            if v["usage"].is_object() {
                                used = usage(&v["usage"]);
                            }
                            let choice = &v["choices"][0];
                            if let Some(t) = choice["delta"]["content"].as_str()
                                && !sink.push(t).await
                            {
                                return Ok(sink.outcome(
                                    StopReason::Abandoned,
                                    Usage::default(),
                                    model,
                                    None,
                                ));
                            }
                            if let Some(r) = choice["finish_reason"].as_str() {
                                stop = Some(finish_reason(r));
                            }
                        }
                        if chunk.is_none() {
                            // Some servers end without `[DONE]`.
                            return match stop {
                                Some(stop) => Ok(sink.outcome(stop, used, model, None)),
                                None => Err(PlannerError::Stream("the reply ended early".into())),
                            };
                        }
                    }
                },
            ))
        })
    }
}
