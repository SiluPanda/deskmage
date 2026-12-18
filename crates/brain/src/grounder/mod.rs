//! Tier 2, System 1: local grounding models that find a described target
//! ("the gear icon at the top right") on a screenshot, for controls that
//! have no name to find them by (canvases, games, unlabeled icons).
//!
//! * [`HttpGrounder`] asks an OpenAI-compatible vision server (llama.cpp's
//!   `llama-server`, LM Studio, vLLM, `mlx_vlm.server`) with the prompt
//!   its model was trained on ([`PromptStyle`]), and reads the answer on
//!   the model's 0–1000 grid. It only ever gets a
//!   [`MaskedFrame`](opendive_core::privacy::MaskedFrame): secure fields
//!   are black before a model sees a pixel.
//! * [`ModelServer`] runs such a server for a model on disk, on a free
//!   loopback port, until it is dropped.
//! * [`catalog`] lists the models opendive knows, every file pinned by
//!   size and SHA-256; [`store::ModelStore`] downloads (only when asked:
//!   `opendive models pull`), verifies and removes them.
//!
//! The engine verifies what a model says ([`opendive_core::ground`]): a
//! control under the point is acted on at its centre, and the firewall
//! judges the description as it judges a label.

mod answer;
pub mod catalog;
mod http;
mod server;
pub mod store;
#[cfg(test)]
mod tests;

pub use answer::{Answer, PromptStyle, parse_answer};
pub use http::{HttpGrounder, HttpGrounderConfig};
pub use server::{ModelServer, PASSED_ENV, ServerError, ServerSpec, find_program, stop_all};
