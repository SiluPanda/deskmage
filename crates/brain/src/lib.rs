//! # opendive-brain
//!
//! The planner side of opendive:
//!
//! * [`stream::PlanParser`] turns a model's streamed text into validated
//!   [`Action`](opendive_core::action::Action)s and releases each one the
//!   instant its closing brace arrives, so the runner starts step 1 while
//!   the model is still writing step 2.
//! * [`instant`] is Tier 0: a closed command grammar that answers "scroll
//!   down", "next tab", "go to github.com", "undo" or "again" in
//!   microseconds, without a model. It also tells a streaming recognizer
//!   when a partial transcript can no longer become a command.
//! * [`skills`] loads `SKILL.md` playbooks with progressive disclosure:
//!   names and descriptions for the prompt, instructions and files on
//!   demand, never anything outside a skill's directory.
//!
//! Everything here proposes actions; none of it decides whether they are
//! allowed. That is the engine's firewall, for every tier alike.
//!
//! Not here yet (later phases, per PLAN.md): the model router, live
//! streaming clients and local decider runners.

#![forbid(unsafe_code)]

pub mod instant;
pub mod skills;
pub mod stream;
