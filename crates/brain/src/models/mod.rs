//! Local models: the ones deskmage knows, their files on this machine, and
//! the server that runs them.
//!
//! * [`catalog`] lists them, every file pinned by size and SHA-256: models
//!   that find a described control on the screen ([`crate::grounder`]), and
//!   models that plan a task's steps ([`crate::planner::local`]).
//! * [`store::ModelStore`] downloads (only when asked: `deskmage models
//!   pull`), verifies and removes them.
//! * [`ModelServer`] runs one in llama.cpp's `llama-server`, on a free
//!   loopback port, until it is dropped.

pub mod catalog;
mod server;
pub mod store;
#[cfg(test)]
mod tests;

pub use server::{ModelServer, PASSED_ENV, ServerError, ServerSpec, find_program, stop_all};
