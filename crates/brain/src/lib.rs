//! # opendive-brain
//!
//! The planner side of opendive. Phase 0 ships the piece every planner
//! needs first: [`stream::PlanParser`], which turns a model's streamed text
//! into validated [`Action`](opendive_core::action::Action)s and releases
//! each one the instant its closing brace arrives, so the runner starts
//! step 1 while the model is still writing step 2.
//!
//! Not here yet (later phases, per PLAN.md): the model router, live
//! streaming clients, the Tier 0 command grammar, `SKILL.md` loading and
//! local decider runners.

#![forbid(unsafe_code)]

pub mod stream;
