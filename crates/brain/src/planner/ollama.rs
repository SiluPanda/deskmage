//! A local model served by Ollama as a planner (`/api/chat`, streamed as
//! JSON lines). Nothing leaves the machine.

use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};

use super::http::{self, Http, Timeouts};
use super::sse::JsonLines;
use super::{
    Part, PlanFuture, PlanRequest, Planner, PlannerError, StopReason, Turn, Usage, conversation,
    joined_text, spawn_reply,
};
use crate::live::b64;

pub const NAME: &str = "ollama";
pub const DEFAULT_URL: &str = "http://127.0.0.1:11434";

#[derive(Clone, Debug)]
pub struct OllamaConfig {
    pub url: String,
    pub model: String,
    /// `think` for models that reason (`None`: the model's default).
    pub think: Option<bool>,
    /// How long the model stays loaded after a turn (`None`: Ollama's
    /// default).
    pub keep_alive: Option<String>,
    /// Context window (`options.num_ctx`).
    pub num_ctx: Option<u32>,
    /// `options.temperature` (`None`: the model's default).
    pub temperature: Option<f32>,
    pub timeouts: Timeouts,
}

impl OllamaConfig {
    pub fn new(model: impl Into<String>) -> Self {
        OllamaConfig {
            url: DEFAULT_URL.into(),
            model: model.into(),
            think: None,
            keep_alive: None,
            num_ctx: None,
            temperature: None,
            timeouts: Timeouts::LOCAL,
        }
    }
}

pub struct OllamaPlanner {
    cfg: Arc<OllamaConfig>,
    http: Http,
}

impl OllamaPlanner {
    pub fn new(cfg: OllamaConfig) -> Result<Self, PlannerError> {
        let http = Http::new(&cfg.url, None, cfg.timeouts)?;
        Ok(OllamaPlanner {
            cfg: Arc::new(cfg),
            http,
        })
    }

    pub(crate) fn body(&self, req: &PlanRequest) -> Result<Value, PlannerError> {
        let mut messages = vec![json!({ "role": "system", "content": req.system })];
        for t in conversation(req)? {
            messages.push(match t {
                Turn::User(parts) => {
                    let images: Vec<String> = parts
                        .iter()
                        .filter_map(|p| match p {
                            Part::Image(a) => Some(b64(&a.data)),
                            Part::Text(_) => None,
                        })
                        .collect();
                    let mut m = json!({ "role": "user", "content": joined_text(&parts) });
                    if !images.is_empty() {
                        m["images"] = json!(images);
                    }
                    m
                }
                Turn::Assistant(r) => json!({ "role": "assistant", "content": r.text }),
            });
        }
        let mut options = json!({ "num_predict": req.max_tokens });
        if let Some(n) = self.cfg.num_ctx {
            options["num_ctx"] = json!(n);
        }
        if let Some(t) = self.cfg.temperature {
            options["temperature"] = json!(t);
        }
        let mut body = json!({
            "model": self.cfg.model,
            "messages": messages,
            "stream": true,
            "options": options,
        });
        if let Some(t) = self.cfg.think {
            body["think"] = json!(t);
        }
        if let Some(k) = &self.cfg.keep_alive {
            body["keep_alive"] = json!(k);
        }
        Ok(body)
    }
}

impl Planner for OllamaPlanner {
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
            let mut resp = self.http.post("/api/chat", &body).await?;
            let mut model = self.cfg.model.clone();
            Ok(spawn_reply(
                started,
                self.http.redact(),
                move |mut sink| async move {
                    let mut lines = JsonLines::default();
                    let mut out = Vec::new();
                    loop {
                        let chunk = http::chunk(&mut resp).await?;
                        match &chunk {
                            Some(c) => lines.push(c, &mut out)?,
                            None => lines.finish(&mut out)?,
                        }
                        for line in out.drain(..) {
                            let v: Value = serde_json::from_str(&line)
                                .map_err(|_| PlannerError::Protocol("a line is not JSON".into()))?;
                            if let Some(e) = v["error"].as_str() {
                                return Err(PlannerError::Stream(e.into()));
                            }
                            if let Some(m) = v["model"].as_str().filter(|m| !m.is_empty()) {
                                m.clone_into(&mut model);
                            }
                            if let Some(t) = v["message"]["content"].as_str()
                                && !sink.push(t).await
                            {
                                return Ok(sink.outcome(
                                    StopReason::Abandoned,
                                    Usage::default(),
                                    model,
                                    None,
                                ));
                            }
                            if v["done"] == true {
                                let stop = match v["done_reason"].as_str() {
                                    None | Some("stop") => StopReason::Done,
                                    Some("length") => StopReason::MaxTokens,
                                    Some(other) => StopReason::Other(other.into()),
                                };
                                let n = |x: &Value| x.as_u64().unwrap_or(0);
                                let (input, output) =
                                    (n(&v["prompt_eval_count"]), n(&v["eval_count"]));
                                let used = Usage {
                                    input_tokens: input,
                                    output_tokens: output,
                                    cached_tokens: 0,
                                    total_tokens: input + output,
                                };
                                return Ok(sink.outcome(stop, used, model, None));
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
