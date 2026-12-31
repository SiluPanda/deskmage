//! # deskmage-brain
//!
//! The planner side of deskmage:
//!
//! * [`stream::PlanParser`] turns a model's streamed text into validated
//!   [`Action`](deskmage_core::action::Action)s and releases each one the
//!   instant its closing brace arrives, so the runner starts step 1 while
//!   the model is still writing step 2.
//! * [`instant`] is Tier 0: a closed command grammar that answers "scroll
//!   down", "next tab", "go to github.com", "undo" or "again" in
//!   microseconds, without a model. It also tells a streaming recognizer
//!   when a partial transcript can no longer become a command.
//! * [`skills`] loads `SKILL.md` playbooks with progressive disclosure:
//!   names and descriptions for the prompt, instructions and files on
//!   demand, never anything outside a skill's directory.
//! * [`live`] is Tier 4's voice brain: `gemini-4-live` and
//!   `gpt-realtime-2.1` sessions behind one [`live::LiveBackend`] trait,
//!   with tool results carrying masked screenshots, barge-in, and Gemini
//!   session resumption.
//! * [`planner`] is the turn-based planners behind one
//!   [`planner::Planner`] trait: Claude (through the official Anthropic
//!   SDK), OpenAI, Gemini, Ollama and any OpenAI-compatible server. Each
//!   streams its plan into the parser, so actions start before the reply
//!   ends, and dropping a reply cancels it at the provider.
//! * [`decider`] is Tier 3's decision gate models: a bounded question
//!   answered in one forward pass, every answer's probability read off one
//!   token's log-probabilities (any instruct model behind llama.cpp,
//!   Ollama, LM Studio or vLLM), or from the System One API (TypeSafe's
//!   Jev, llama.cpp's native decision models) or OpenAI's Decisions API.
//! * [`advisor`] wakes a frontier model only when a task is stuck (a
//!   target failed twice, nothing changed twice, a "done" the check did
//!   not bear out), within a strict per-task budget.
//! * [`grounder`] is Tier 2's local grounding models: a described
//!   target found on the masked screen by a small vision model (Deixis,
//!   Holo) behind llama.cpp's server.
//! * [`models`] is the local models themselves: a catalog of pinned files,
//!   downloaded only on request, and the llama.cpp server that runs them,
//!   for the grounder and for the local planner ([`planner::local`]).
//! * [`task`] carries out a request in words down the cascade: a
//!   playbook that matches replays with no model; otherwise (or where it
//!   drifted) a planner streams micro-batches turn by turn, its "done" is
//!   checked by the decision gate, the advisor is asked when it is stuck,
//!   and a clean run heals or becomes a playbook.
//! * [`unsent`] reads whether a request says not to send something. The
//!   engine then asks before it does, whichever tier carries it out.
//! * [`voice`] is the voice session: microphone and speaker, barge-in that
//!   flushes speech on the capture thread and stops the agent's batch,
//!   the live model's `act` and `observe` calls run through the engine,
//!   and instant commands matched on the transcript as it streams.
//!
//! Everything here proposes actions; none of it decides whether they are
//! allowed. That is the engine's firewall, for every tier alike.
//!
//! Not here yet (later phases, per PLAN.md): the model router, local
//! decider runners, and the zero-key Codex and Claude Code CLI planners.

#![forbid(unsafe_code)]

pub mod advisor;
pub mod decider;
pub mod grounder;
pub mod instant;
pub mod live;
pub mod models;
pub mod planner;
pub mod skills;
pub mod stream;
pub mod task;
pub mod unsent;
pub mod voice;
pub(crate) mod wire;
