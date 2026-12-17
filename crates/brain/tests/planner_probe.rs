//! Opt-in probes of the turn-based planners against the real providers.
//! They are ignored by default, and each spends a fraction of a cent:
//!
//! ```sh
//! ANTHROPIC_API_KEY=… \
//!   cargo test -p opendive-brain --test planner_probe -- --ignored --nocapture
//! ```
//!
//! * Claude: `ANTHROPIC_API_KEY`, or `OPENDIVE_PROBE_CLAUDE=1` to let the
//!   SDK find the credential itself (an `ant auth login` sign-in). The
//!   model is `claude-opus-5-5`, or `OPENDIVE_PROBE_CLAUDE_MODEL`.
//! * OpenAI: `OPENAI_API_KEY` and `OPENDIVE_PROBE_OPENAI_MODEL`.
//! * Gemini: `GEMINI_API_KEY` (or `GOOGLE_API_KEY`) and
//!   `OPENDIVE_PROBE_GEMINI_MODEL`.
//! * Ollama, on this machine: `OPENDIVE_PROBE_OLLAMA_MODEL`.
//! * An OpenAI-compatible server: `OPENDIVE_PROBE_COMPAT_URL` and
//!   `OPENDIVE_PROBE_COMPAT_MODEL`, plus `OPENDIVE_PROBE_COMPAT_KEY` if it
//!   needs one.
//!
//! A probe without what it needs reports that it was skipped. Keys come
//! from the environment only, and never appear in output.

use opendive_brain::planner::anthropic::{AnthropicConfig, AnthropicPlanner};
use opendive_brain::planner::compat::{CompatConfig, CompatPlanner};
use opendive_brain::planner::gemini::{GeminiPlanner, GeminiPlannerConfig};
use opendive_brain::planner::ollama::{OllamaConfig, OllamaPlanner};
use opendive_brain::planner::openai::{OpenAiPlanner, OpenAiPlannerConfig};
use opendive_brain::planner::prompt::system_prompt;
use opendive_brain::planner::{PlanRequest, Planner, StopReason, Turn, stream_plan};
use opendive_core::action::MAX_BATCH_LEN;
use opendive_core::secret::{Provider, Secret, find_key, process_env};
use tokio::sync::mpsc;

/// A non-empty environment variable.
fn var(name: &str) -> Option<String> {
    process_env(name).filter(|v| !v.trim().is_empty())
}

/// Ask for a plan for a simple task, and report how fast it came.
async fn probe(planner: &dyn Planner) {
    let req = PlanRequest {
        system: system_prompt(None),
        turns: vec![Turn::user("Open the Calculator app.")],
        max_tokens: 4096,
    };
    let (tx, mut rx) = mpsc::channel(MAX_BATCH_LEN);
    let mut notes = Vec::new();
    let turn = stream_plan(planner, &req, tx, |n| notes.push(n))
        .await
        .expect("a plan");
    let mut ops = Vec::new();
    while let Some(a) = rx.recv().await {
        ops.push(a.op_name());
    }
    let o = &turn.outcome;
    println!(
        "{} ({}): first text after {:?}, done after {:?}; actions {ops:?}; notes {notes:?}; {:?}",
        planner.name(),
        o.model,
        o.first_text,
        o.total,
        o.usage,
    );
    assert_eq!(o.stop, StopReason::Done);
    assert!(turn.accepted >= 1, "at least one action");
}

#[tokio::test]
#[ignore = "talks to the Claude API; needs ANTHROPIC_API_KEY or OPENDIVE_PROBE_CLAUDE=1"]
async fn claude_plans() {
    let key = find_key(Provider::Anthropic, process_env, None)
        .unwrap()
        .map(|(k, _)| k);
    if key.is_none() && var("OPENDIVE_PROBE_CLAUDE").as_deref() != Some("1") {
        eprintln!("skipped: no ANTHROPIC_API_KEY, and OPENDIVE_PROBE_CLAUDE is not 1");
        return;
    }
    let mut cfg = AnthropicConfig {
        key,
        ..AnthropicConfig::default()
    };
    if let Some(m) = var("OPENDIVE_PROBE_CLAUDE_MODEL") {
        cfg.model = m;
    }
    probe(&AnthropicPlanner::new(cfg).unwrap()).await;
}

#[tokio::test]
#[ignore = "talks to the OpenAI API; needs OPENAI_API_KEY and OPENDIVE_PROBE_OPENAI_MODEL"]
async fn openai_plans() {
    let (Some((key, _)), Some(model)) = (
        find_key(Provider::OpenAi, process_env, None).unwrap(),
        var("OPENDIVE_PROBE_OPENAI_MODEL"),
    ) else {
        eprintln!("skipped: needs OPENAI_API_KEY and OPENDIVE_PROBE_OPENAI_MODEL");
        return;
    };
    probe(&OpenAiPlanner::new(OpenAiPlannerConfig::new(model, key)).unwrap()).await;
}

#[tokio::test]
#[ignore = "talks to the Gemini API; needs GEMINI_API_KEY and OPENDIVE_PROBE_GEMINI_MODEL"]
async fn gemini_plans() {
    let (Some((key, _)), Some(model)) = (
        find_key(Provider::Gemini, process_env, None).unwrap(),
        var("OPENDIVE_PROBE_GEMINI_MODEL"),
    ) else {
        eprintln!("skipped: needs GEMINI_API_KEY and OPENDIVE_PROBE_GEMINI_MODEL");
        return;
    };
    probe(&GeminiPlanner::new(GeminiPlannerConfig::new(model, key)).unwrap()).await;
}

#[tokio::test]
#[ignore = "talks to Ollama on this machine; needs OPENDIVE_PROBE_OLLAMA_MODEL"]
async fn ollama_plans() {
    let Some(model) = var("OPENDIVE_PROBE_OLLAMA_MODEL") else {
        eprintln!("skipped: needs OPENDIVE_PROBE_OLLAMA_MODEL");
        return;
    };
    probe(&OllamaPlanner::new(OllamaConfig::new(model)).unwrap()).await;
}

#[tokio::test]
#[ignore = "talks to an OpenAI-compatible server; needs OPENDIVE_PROBE_COMPAT_URL and _MODEL"]
async fn compatible_server_plans() {
    let (Some(url), Some(model)) = (
        var("OPENDIVE_PROBE_COMPAT_URL"),
        var("OPENDIVE_PROBE_COMPAT_MODEL"),
    ) else {
        eprintln!("skipped: needs OPENDIVE_PROBE_COMPAT_URL and OPENDIVE_PROBE_COMPAT_MODEL");
        return;
    };
    let key = var("OPENDIVE_PROBE_COMPAT_KEY").and_then(Secret::new);
    probe(&CompatPlanner::new(CompatConfig::new(url, model, key)).unwrap()).await;
}
