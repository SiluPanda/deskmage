//! Claude as a planner, through the official Anthropic Rust SDK (beta
//! messages, streaming).
//!
//! * **Thinking** is adaptive, and **effort** is set explicitly (`medium`
//!   by default, which is also `claude-opus-5-5`'s own default).
//! * **Prompt caching**: the request asks for automatic caching, so each
//!   turn reads the conversation so far from the cache.
//! * **Server-side fallbacks** are on by default (`fallbacks: "default"`):
//!   if a safety classifier declines, the API reruns the request on a
//!   fallback model inside the same stream, which continues the text.
//! * **Replay**: a reply is kept as its content blocks, thinking and
//!   signatures included, and sent back unchanged (preserved thinking).
//!   Before a `fallback` block only its text goes back, as the API
//!   requires.
//! * **Credentials**: an explicit key, or else the SDK's own lookup
//!   (`ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, an `ant auth login`
//!   profile).

use std::sync::Arc;
use std::time::{Duration, Instant};

use anthropic::types::beta::AnthropicBeta;
use anthropic::types::beta::messages::{
    BetaCacheControl, BetaEffortLevel, BetaFallbacksParam, BetaMessage, BetaMessageParam,
    BetaOutputConfig, BetaThinkingConfigAdaptive, BetaThinkingConfigParam, MessageCreateParams,
};
use anthropic::{CallError, Client};
use opendive_core::secret::Secret;
use serde_json::{Value, json};

use super::http::{Redact, checked_base, is_loopback};
use super::{
    Native, Part, PlanFuture, PlanOutcome, PlanRequest, Planner, PlannerError, StopReason,
    TextSink, Turn, Usage, conversation, spawn_reply,
};
use crate::live::b64;

pub const NAME: &str = "anthropic";
pub const DEFAULT_MODEL: &str = "claude-opus-5-5";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effort {
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

#[derive(Clone, Debug)]
pub struct AnthropicConfig {
    pub model: String,
    /// `None`: the SDK finds the credential itself.
    pub key: Option<Secret>,
    /// A gateway or a test server. `http` only to this machine.
    pub base_url: Option<String>,
    /// `None` leaves effort to the model's default.
    pub effort: Option<Effort>,
    /// Adaptive thinking (on every current model). Off for models that
    /// predate it.
    pub adaptive_thinking: bool,
    /// Server-side refusal fallbacks.
    pub fallbacks: bool,
    /// Automatic prompt caching.
    pub cache: bool,
    /// Retries of a failed request (rate limits, overload, dropped
    /// connections). Each one adds latency, so few.
    pub max_retries: u32,
    /// Until the response headers arrive.
    pub timeout: Duration,
    /// The longest pause inside the stream (the API sends pings).
    pub read_timeout: Duration,
}

impl Default for AnthropicConfig {
    fn default() -> Self {
        AnthropicConfig {
            model: DEFAULT_MODEL.into(),
            key: None,
            base_url: None,
            effort: Some(Effort::Medium),
            adaptive_thinking: true,
            fallbacks: true,
            cache: true,
            max_retries: 1,
            timeout: Duration::from_secs(60),
            read_timeout: Duration::from_secs(60),
        }
    }
}

/// What to take out of the SDK's errors: the key, or without one, the
/// credentials the SDK signs in with from the environment (`lookup` gives
/// a variable's value). A sign-in saved by `ant auth login` is the SDK's
/// own to read, and is not looked at here.
pub(super) fn redact_for(key: Option<&Secret>, lookup: impl Fn(&str) -> Option<String>) -> Redact {
    let mut redact = Redact::new(key);
    if key.is_none() {
        for var in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"] {
            if let Some(k) = lookup(var).and_then(Secret::new) {
                redact = redact.and(k);
            }
        }
    }
    redact
}

pub struct AnthropicPlanner {
    cfg: Arc<AnthropicConfig>,
    client: Client,
    redact: Redact,
}

impl AnthropicPlanner {
    pub fn new(cfg: AnthropicConfig) -> Result<Self, PlannerError> {
        let mut b = match &cfg.key {
            Some(k) => Client::builder().api_key(k.expose()),
            None => anthropic::ClientBuilder::from_env(),
        };
        if let Some(u) = &cfg.base_url {
            let parsed = checked_base(u)?;
            b = b.base_url(u.trim_end_matches('/'));
            // A server on this machine is never reached through a proxy.
            if parsed.host_str().is_some_and(is_loopback) {
                b = b.no_proxy();
            }
        }
        let client = b
            .max_retries(cfg.max_retries)
            .timeout(cfg.timeout)
            .read_timeout(cfg.read_timeout)
            .max_redirects(0)
            .build()
            .map_err(|e| PlannerError::Config(e.to_string()))?;
        Ok(AnthropicPlanner {
            redact: redact_for(cfg.key.as_ref(), |var| std::env::var(var).ok()),
            cfg: Arc::new(cfg),
            client,
        })
    }

    fn params(&self, req: &PlanRequest) -> Result<MessageCreateParams, PlannerError> {
        let mut messages = Vec::new();
        for t in conversation(req)? {
            let m = match t {
                Turn::User(parts) => json!({
                    "role": "user",
                    "content": parts.iter().map(part).collect::<Vec<_>>(),
                }),
                Turn::Assistant(r) => match r.native {
                    Some(n) if n.provider == NAME => json!({
                        "role": "assistant",
                        "content": replayable(&n.content),
                    }),
                    _ => json!({
                        "role": "assistant",
                        "content": [{ "type": "text", "text": r.text }],
                    }),
                },
            };
            messages.push(
                BetaMessageParam::try_from(m).map_err(|e| {
                    PlannerError::Config(format!("a turn of the conversation: {e}"))
                })?,
            );
        }
        let cfg = &self.cfg;
        let mut p =
            MessageCreateParams::new(cfg.model.clone(), messages, i64::from(req.max_tokens))
                .system(req.system.clone());
        if cfg.cache {
            p = p.cache_control(BetaCacheControl::ephemeral());
        }
        if cfg.adaptive_thinking {
            p = p.thinking(BetaThinkingConfigParam::Adaptive(
                BetaThinkingConfigAdaptive::new(),
            ));
        }
        if let Some(e) = cfg.effort {
            let level = match e {
                Effort::Low => BetaEffortLevel::Low,
                Effort::Medium => BetaEffortLevel::Medium,
                Effort::High => BetaEffortLevel::High,
                Effort::XHigh => BetaEffortLevel::XHigh,
                Effort::Max => BetaEffortLevel::Max,
            };
            p = p.output_config(BetaOutputConfig::new().effort(level));
        }
        if cfg.fallbacks {
            p = p
                .fallbacks(BetaFallbacksParam::Default)
                .add_beta(AnthropicBeta::ServerSideFallback2026_07_01);
        }
        Ok(p)
    }
}

fn part(p: &Part) -> Value {
    match p {
        Part::Text(t) => json!({ "type": "text", "text": t }),
        Part::Image(a) => json!({
            "type": "image",
            "source": { "type": "base64", "media_type": a.mime, "data": b64(&a.data) },
        }),
    }
}

/// A reply's blocks as they may go back: before the last `fallback`
/// block, only text and the fallback markers themselves; empty text
/// never.
fn replayable(content: &Value) -> Value {
    let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
    let boundary = blocks.iter().rposition(|b| b["type"] == "fallback");
    let kept: Vec<Value> = blocks
        .iter()
        .enumerate()
        .filter(|(i, b)| {
            let before = boundary.is_some_and(|f| *i < f);
            match b["type"].as_str() {
                Some("text") => b["text"].as_str().is_some_and(|t| !t.is_empty()),
                Some("fallback") => true,
                _ => !before,
            }
        })
        .map(|(_, b)| b.clone())
        .collect();
    Value::Array(kept)
}

fn call_error(e: CallError) -> PlannerError {
    match e {
        CallError::Api(e) => PlannerError::Status {
            status: e.status().as_u16(),
            message: e.to_string(),
            retry_after: e.retry_after(),
        },
        CallError::Timeout(_) => PlannerError::Timeout("before answering"),
        other => PlannerError::Connect(other.to_string()),
    }
}

fn outcome(sink: TextSink, m: &BetaMessage) -> PlanOutcome {
    let v = serde_json::to_value(m).unwrap_or_default();
    let stop = match v["stop_reason"].as_str() {
        Some("end_turn" | "stop_sequence") => StopReason::Done,
        Some("max_tokens") => StopReason::MaxTokens,
        Some("refusal") => StopReason::Refused {
            category: v["stop_details"]["category"].as_str().map(str::to_string),
        },
        Some(other) => StopReason::Other(other.to_string()),
        None => StopReason::Other("none".into()),
    };
    let u = &v["usage"];
    let n = |x: &Value| x.as_u64().unwrap_or(0);
    let read = n(&u["cache_read_input_tokens"]);
    let written = n(&u["cache_creation_input_tokens"]);
    let input = n(&u["input_tokens"]) + read + written;
    let output = n(&u["output_tokens"]);
    let usage = Usage {
        input_tokens: input,
        output_tokens: output,
        cached_tokens: read,
        total_tokens: input + output,
    };
    let model = v["model"].as_str().unwrap_or_default().to_string();
    // A declined reply is not replayed as the model's own words.
    let native = (!matches!(stop, StopReason::Refused { .. })).then(|| Native {
        provider: NAME,
        model: model.clone(),
        content: v["content"].clone(),
    });
    sink.outcome(stop, usage, model, native)
}

impl Planner for AnthropicPlanner {
    fn name(&self) -> &'static str {
        NAME
    }

    fn model(&self) -> &str {
        &self.cfg.model
    }

    fn plan<'a>(&'a self, req: &'a PlanRequest) -> PlanFuture<'a> {
        Box::pin(async move {
            let params = self.params(req)?;
            let started = Instant::now();
            let mut stream = self
                .client
                .beta()
                .messages()
                .create_stream(params)
                .accumulate()
                .await
                .map_err(|e| self.redact.error(call_error(e)))?;
            let asked = self.cfg.model.clone();
            Ok(spawn_reply(
                started,
                self.redact.clone(),
                move |mut sink| async move {
                    loop {
                        match stream.try_next().await {
                            Ok(Some(ev)) => {
                                if let Some(t) = ev.text_delta()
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
                            Ok(None) => break,
                            Err(e) => return Err(PlannerError::Stream(e.to_string())),
                        }
                    }
                    let m = stream
                        .final_message()
                        .await
                        .map_err(|e| PlannerError::Stream(e.to_string()))?;
                    Ok(outcome(sink, &m))
                },
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_drops_reasoning_from_before_a_fallback() {
        let content = json!([
            { "type": "thinking", "thinking": "", "signature": "s1" },
            { "type": "text", "text": "[{\"op\":\"obse" },
            { "type": "fallback", "from": { "model": "claude-opus-5-5" }, "to": { "model": "claude-opus-4-8" } },
            { "type": "thinking", "thinking": "", "signature": "s2" },
            { "type": "text", "text": "rve\"}]" },
            { "type": "text", "text": "" },
        ]);
        let kept = replayable(&content);
        let types: Vec<&str> = kept
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["type"].as_str().unwrap())
            .collect();
        assert_eq!(types, ["text", "fallback", "thinking", "text"]);
        // Without a fallback, everything (but empty text) goes back.
        let plain = json!([
            { "type": "thinking", "thinking": "", "signature": "s1" },
            { "type": "text", "text": "ok" },
        ]);
        assert_eq!(replayable(&plain), plain);
    }
}
