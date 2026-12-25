//! The decision gate's models: [`deskmage_core::decide::Decider`]s over the wire.
//!
//! - [`LogprobDecider`]: any instruct model behind an OpenAI-compatible
//!   chat server that returns log-probabilities: llama.cpp's
//!   `llama-server`, Ollama 0.12.11 or newer, LM Studio, vLLM. The answers
//!   are lettered, the model writes one token, and every answer's
//!   probability is read off that token: one forward pass. Decision models
//!   trained to answer that way (localdive's Deem-4B, CUA-S1's
//!   one-letter-per-option readout) are asked the same way.
//! - [`SystemOneDecider`]: the System One API, TypeSafe's Jev models in the
//!   cloud, or a native decision model under llama.cpp's `/v1/systemone`.
//! - [`OpenAiDecisions`]: OpenAI's Decisions API.
//!
//! A decider on another machine is used only when the caller allows it:
//! it is sent the question's context, and the masked screen when it looks.

mod decisions;
mod logprob;
mod systemone;

use deskmage_core::decide::{Choice, DecideError};
use deskmage_core::privacy::MaskedFrame;

pub use decisions::{DecisionsConfig, OpenAiDecisions};
pub use logprob::{LogprobConfig, LogprobDecider, letter_of, prompt};
pub use systemone::{SystemOneConfig, SystemOneDecider, SystemOneFlavor};

use crate::wire::PostError;

/// What a remote decider would be sent, for the error that refuses it.
const SENT: &str = "the question's context and, if it looks, the (masked) screen";

fn jpeg(frame: &MaskedFrame, max_side: u32, quality: u8) -> Result<Vec<u8>, DecideError> {
    frame
        .to_jpeg(max_side, quality)
        .map_err(|e| DecideError::Unavailable(format!("encoding the screenshot: {e}")))
}

fn failed(e: PostError) -> DecideError {
    match e {
        PostError::Unavailable(m) => DecideError::Unavailable(m),
        PostError::Bad(m) => DecideError::BadAnswer(m),
    }
}

/// What a choice says to a model: its description, or its name.
fn said(c: &Choice) -> &str {
    if c.description.trim().is_empty() {
        &c.id
    } else {
        c.description.trim()
    }
}

/// How far over 1 the probabilities a service gives may sum and still be
/// read as a distribution (rounding); more is a malformed answer.
const SUM_SLACK: f64 = 0.05;

/// Probabilities a service gave by answer name, in the question's order
/// and summing to 1. When the service may list only some answers (not
/// `strict`), one it left out shares what the others leave. An answer
/// that gives none of the choices a probability, or probabilities summing
/// to clearly more than 1, is an error: never a made-up distribution.
fn by_name(
    choices: &[Choice],
    given: impl Fn(&str) -> Option<f64>,
    strict: bool,
) -> Result<Vec<f64>, DecideError> {
    let mut probs: Vec<Option<f64>> = Vec::with_capacity(choices.len());
    for c in choices {
        let p = given(&c.id);
        if p.is_none() && strict {
            return Err(DecideError::BadAnswer(format!(
                "the answer gives {:?} no probability",
                c.id
            )));
        }
        if p.is_some_and(|p| !p.is_finite() || !(0.0..=1.0 + 1e-6).contains(&p)) {
            return Err(DecideError::BadAnswer(format!(
                "{:?} has a probability that is not one",
                c.id
            )));
        }
        probs.push(p);
    }
    if probs.iter().all(Option::is_none) {
        return Err(DecideError::BadAnswer(
            "the answer gives none of the choices a probability".into(),
        ));
    }
    let listed: f64 = probs.iter().flatten().sum();
    if listed > 1.0 + SUM_SLACK {
        return Err(DecideError::BadAnswer(format!(
            "the probabilities sum to {listed:.3}, not 1"
        )));
    }
    let missing = probs.iter().filter(|p| p.is_none()).count();
    let rest = if missing == 0 {
        0.0
    } else {
        (1.0 - listed).max(0.0) / missing as f64
    };
    let probs: Vec<f64> = probs.into_iter().map(|p| p.unwrap_or(rest)).collect();
    let sum: f64 = probs.iter().sum();
    if sum.is_nan() || sum <= 0.0 {
        return Err(DecideError::BadAnswer(
            "the answers have no probability".into(),
        ));
    }
    Ok(probs.into_iter().map(|p| p / sum).collect())
}

#[cfg(test)]
mod tests;
