//! OpenAI models as planners, through the Responses API (streamed
//! server-sent events). Nothing is stored server-side (`store: false`);
//! the conversation is sent each turn, and the API caches its prefix.

use std::sync::Arc;
use std::time::Instant;

use opendive_core::secret::Secret;
use serde_json::{Value, json};

use super::http::{self, Http, Timeouts};
use super::sse::Sse;
use super::{
    Part, PlanFuture, PlanRequest, Planner, PlannerError, StopReason, Turn, Usage, conversation,
    joined_text, spawn_reply,
};
use crate::live::b64;

pub const NAME: &str = "openai";
pub const DEFAULT_URL: &str = "https://api.openai.com/v1";

#[derive(Clone, Debug)]
pub struct OpenAiPlannerConfig {
    pub url: String,
    pub model: String,
    pub key: Secret,
    /// `reasoning.effort` for reasoning models (`None`: the model's
    /// default; other models reject the field).
    pub reasoning_effort: Option<String>,
    pub timeouts: Timeouts,
}

impl OpenAiPlannerConfig {
    pub fn new(model: impl Into<String>, key: Secret) -> Self {
        OpenAiPlannerConfig {
            url: DEFAULT_URL.into(),
            model: model.into(),
            key,
            reasoning_effort: None,
            timeouts: Timeouts::CLOUD,
        }
    }
}

pub struct OpenAiPlanner {
    cfg: Arc<OpenAiPlannerConfig>,
    http: Http,
}

impl OpenAiPlanner {
    pub fn new(cfg: OpenAiPlannerConfig) -> Result<Self, PlannerError> {
        let http = Http::new(
            &cfg.url,
            Some(("authorization", "Bearer ", &cfg.key)),
            cfg.timeouts,
        )?;
        Ok(OpenAiPlanner {
            cfg: Arc::new(cfg),
            http,
        })
    }

    pub(crate) fn body(&self, req: &PlanRequest) -> Result<Value, PlannerError> {
        let input: Vec<Value> = conversation(req)?
            .into_iter()
            .map(|t| match t {
                Turn::User(parts) if parts.iter().all(|p| matches!(p, Part::Text(_))) => {
                    json!({ "role": "user", "content": joined_text(&parts) })
                }
                Turn::User(parts) => json!({
                    "role": "user",
                    "content": parts.iter().map(|p| match p {
                        Part::Text(t) => json!({ "type": "input_text", "text": t }),
                        Part::Image(a) => json!({
                            "type": "input_image",
                            "image_url": format!("data:{};base64,{}", a.mime, b64(&a.data)),
                            "detail": "auto",
                        }),
                    }).collect::<Vec<_>>(),
                }),
                Turn::Assistant(r) => json!({ "role": "assistant", "content": r.text }),
            })
            .collect();
        let mut body = json!({
            "model": self.cfg.model,
            "instructions": req.system,
            "input": input,
            "max_output_tokens": req.max_tokens,
            "stream": true,
            "store": false,
        });
        if let Some(e) = &self.cfg.reasoning_effort {
            body["reasoning"] = json!({ "effort": e });
        }
        Ok(body)
    }
}

fn usage(u: &Value) -> Usage {
    let n = |x: &Value| x.as_u64().unwrap_or(0);
    Usage {
        input_tokens: n(&u["input_tokens"]),
        output_tokens: n(&u["output_tokens"]),
        cached_tokens: n(&u["input_tokens_details"]["cached_tokens"]),
        total_tokens: n(&u["total_tokens"]),
    }
}

/// What a stream event means for the reply.
enum Step {
    Text(String),
    Refusal,
    End(StopReason, Usage, String),
    Fail(PlannerError),
    Nothing,
}

fn step(data: &str) -> Step {
    let Ok(v) = serde_json::from_str::<Value>(data) else {
        return Step::Fail(PlannerError::Protocol("an event is not JSON".into()));
    };
    let r = &v["response"];
    let model = r["model"].as_str().unwrap_or_default().to_string();
    match v["type"].as_str().unwrap_or_default() {
        "response.output_text.delta" => Step::Text(v["delta"].as_str().unwrap_or_default().into()),
        "response.refusal.delta" => Step::Refusal,
        "response.completed" => Step::End(StopReason::Done, usage(&r["usage"]), model),
        "response.incomplete" => {
            let stop = match r["incomplete_details"]["reason"].as_str() {
                Some("max_output_tokens") => StopReason::MaxTokens,
                Some("content_filter") => StopReason::Refused {
                    category: Some("content_filter".into()),
                },
                Some(other) => StopReason::Other(other.into()),
                None => StopReason::Other("incomplete".into()),
            };
            Step::End(stop, usage(&r["usage"]), model)
        }
        "response.failed" => Step::Fail(PlannerError::Stream(
            r["error"]["message"]
                .as_str()
                .unwrap_or("the response failed")
                .into(),
        )),
        "error" => Step::Fail(PlannerError::Stream(
            v["message"]
                .as_str()
                .or(v["error"]["message"].as_str())
                .unwrap_or("error")
                .into(),
        )),
        _ => Step::Nothing,
    }
}

impl Planner for OpenAiPlanner {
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
            let mut resp = self.http.post("/responses", &body).await?;
            let asked = self.cfg.model.clone();
            Ok(spawn_reply(
                started,
                self.http.redact(),
                move |mut sink| async move {
                    let mut sse = Sse::default();
                    let mut events = Vec::new();
                    let mut refused = false;
                    loop {
                        let chunk = http::chunk(&mut resp).await?;
                        match &chunk {
                            Some(c) => sse.push(c, &mut events)?,
                            None => sse.finish(&mut events)?,
                        }
                        for e in events.drain(..) {
                            match step(&e.data) {
                                Step::Text(t) => {
                                    if !sink.push(&t).await {
                                        return Ok(sink.outcome(
                                            StopReason::Abandoned,
                                            Usage::default(),
                                            asked,
                                            None,
                                        ));
                                    }
                                }
                                Step::Refusal => refused = true,
                                Step::End(mut stop, usage, model) => {
                                    if refused && stop == StopReason::Done {
                                        stop = StopReason::Refused { category: None };
                                    }
                                    let model = if model.is_empty() { asked } else { model };
                                    return Ok(sink.outcome(stop, usage, model, None));
                                }
                                Step::Fail(e) => return Err(e),
                                Step::Nothing => {}
                            }
                        }
                        if chunk.is_none() {
                            return Err(PlannerError::Stream("the reply ended early".into()));
                        }
                    }
                },
            ))
        })
    }
}
