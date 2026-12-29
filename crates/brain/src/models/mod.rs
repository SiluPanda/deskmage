//! Local models: the ones deskmage knows, their files on this machine, and
//! the server that runs them.
//!
//! * [`catalog`] lists them, every file pinned by size and SHA-256: models
//!   that find a described control on the screen ([`crate::grounder`]), and
//!   models that plan a task's steps ([`crate::planner::local`]).
//! * [`store::ModelStore`] downloads (only when asked: `deskmage models
//!   pull`), verifies and removes them.
//! * [`runtime`] is llama.cpp's `llama-server` for computers that have
//!   none, pinned and downloaded in the same way.
//! * [`ModelServer`] runs a model in it, on a free loopback port, until it
//!   is dropped. [`Keeper`] does so for other processes, too.

pub mod catalog;
mod kept;
pub mod runtime;
mod server;
pub mod store;
#[cfg(test)]
mod tests;

pub use kept::{Keeper, kept};
pub use server::{
    ModelServer, PASSED_ENV, ServerError, ServerSpec, find_program, has_card, stop_all,
};
