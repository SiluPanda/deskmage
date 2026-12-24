//! A decider read off one token's log-probabilities.

use std::time::{Duration, Instant};

use deskmage_core::decide::prob::Listed;
use deskmage_core::decide::{DecideError, DecideFuture, Decider, Decision, Question};
use deskmage_core::privacy::MaskedFrame;
use deskmage_core::secret::Secret;
use serde_json::{Value, json};

use super::{SENT, failed, jpeg, said};
use crate::live::b64;
use crate::wire::{JsonPost, clip};

/// What the model is told before every question.
pub const SYSTEM: &str = "You answer a question about a computer screen with the letter of one option, and nothing else.";

#[derive(Clone, Debug)]
pub struct LogprobConfig {
    /// The server's OpenAI-compatible root, such as
    /// `http://127.0.0.1:8080/v1`.
    pub url: String,
    /// The model's name on the server.
    pub model: String,
    pub key: Option<Secret>,
    /// Let a server on another machine be used (over https).
    pub allow_remote: bool,
    /// The model takes images: it is shown the (masked) screen.
    pub vision: bool,
    /// How many of the token's most likely values to ask for. An answer
    /// that is not among them is given the most it could have had.
    pub top_logprobs: u8,
    /// The least share of the token's probability the answers must have:
    /// below it, the model meant to say something else.
    pub min_coverage: f64,
    pub max_side: u32,
    pub jpeg_quality: u8,
    pub timeout: Duration,
}

impl LogprobConfig {
    pub fn new(url: impl Into<String>, model: impl Into<String>) -> Self {
        LogprobConfig {
            url: url.into(),
            model: model.into(),
            key: None,
            allow_remote: false,
            vision: false,
            top_logprobs: 20,
            min_coverage: 0.5,
            max_side: 1024,
            jpeg_quality: 80,
            timeout: Duration::from_secs(20),
        }
    }
}

/// The question as the model reads it: the context, the question, and the
/// answers lettered from A.
pub fn prompt(q: &Question) -> String {
    let mut s = String::new();
    if !q.context.trim().is_empty() {
        s.push_str(q.context.trim());
        s.push_str("\n\n");
    }
    s.push_str(q.instructions.trim());
    s.push('\n');
    for (i, c) in q.choices.iter().enumerate() {
        s.push_str(&format!("{}. {}\n", char::from(b'A' + i as u8), said(c)));
    }
    s.push_str("\nAnswer with the letter only.");
    s
}

/// The answer a token spells: `A`, ` B`, `(C)`, `D.` are answers 0 to 3.
/// Lower case is not (`a` is a word).
pub fn letter_of(token: &str) -> Option<usize> {
    let t = token
        .trim()
        .trim_start_matches(['(', '[', '*'])
        .trim_end_matches([')', ']', '.', ':', '*']);
    let mut cs = t.chars();
    match (cs.next(), cs.next()) {
        (Some(c), None) if c.is_ascii_uppercase() => Some(usize::from(c as u8 - b'A')),
        _ => None,
    }
}

pub struct LogprobDecider {
    cfg: LogprobConfig,
    post: JsonPost,
}

impl LogprobDecider {
    pub fn new(cfg: LogprobConfig) -> Result<Self, DecideError> {
        let post = JsonPost::new(
            &cfg.url,
            "chat/completions",
            cfg.key.as_ref(),
            cfg.allow_remote,
            cfg.timeout,
            SENT,
        )
        .map_err(DecideError::Unavailable)?;
        Ok(LogprobDecider { cfg, post })
    }

    pub fn config(&self) -> &LogprobConfig {
        &self.cfg
    }

    /// The request: one token, greedy, no thinking, with its most likely
    /// values and their log-probabilities.
    pub fn body(&self, q: &Question, jpeg_b64: Option<&str>) -> Value {
        let text = prompt(q);
        let content = match jpeg_b64 {
            Some(img) => json!([
                {
                    "type": "image_url",
                    "image_url": { "url": format!("data:image/jpeg;base64,{img}") }
                },
                { "type": "text", "text": text }
            ]),
            None => json!(text),
        };
        json!({
            "model": self.cfg.model,
            "messages": [
                { "role": "system", "content": SYSTEM },
                { "role": "user", "content": content }
            ],
            "max_tokens": 1,
            "temperature": 0.0,
            "logprobs": true,
            "top_logprobs": self.cfg.top_logprobs,
            "stream": false,
            "chat_template_kwargs": { "enable_thinking": false }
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
        let (probs, coverage) = read(&v, q.choices.len(), self.cfg.min_coverage)?;
        Ok(Decision {
            probs,
            coverage: Some(coverage),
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

/// The answers' probabilities and coverage from a chat reply.
fn read(v: &Value, n: usize, min_coverage: f64) -> Result<(Vec<f64>, f64), DecideError> {
    let first = v["choices"][0]["logprobs"]["content"]
        .get(0)
        .ok_or_else(|| {
            DecideError::Unavailable(
                "the server sent no log-probabilities: it must support `logprobs` (llama-server, \
             Ollama 0.12.11 or newer, LM Studio and vLLM do)"
                    .into(),
            )
        })?;
    let mut tokens: Vec<(&str, f64)> = first["top_logprobs"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|t| Some((t["token"].as_str()?, t["logprob"].as_f64()?)))
                .collect()
        })
        .unwrap_or_default();
    if tokens.is_empty()
        && let (Some(t), Some(l)) = (first["token"].as_str(), first["logprob"].as_f64())
    {
        tokens.push((t, l));
    }
    let began = first["token"]
        .as_str()
        .or_else(|| tokens.first().map(|t| t.0))
        .unwrap_or_default()
        .to_string();
    let listed = Listed::collect(tokens, n, letter_of).map_err(DecideError::BadAnswer)?;
    let (probs, coverage) = listed.choice_probs().ok_or_else(|| {
        DecideError::BadAnswer(format!(
            "the model did not answer with a letter: it began {}",
            clip(&began)
        ))
    })?;
    if coverage < min_coverage {
        return Err(DecideError::BadAnswer(format!(
            "the answers had only {:.0}% of the model's probability: it began {}",
            coverage * 100.0,
            clip(&began)
        )));
    }
    Ok((probs, coverage))
}

impl Decider for LogprobDecider {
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
