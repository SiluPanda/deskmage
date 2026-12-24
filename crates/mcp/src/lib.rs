//! # deskmage-mcp
//!
//! Model Context Protocol support, over line-delimited JSON-RPC (stdio):
//!
//! * [`jsonrpc`]: a strict JSON-RPC 2.0 codec.
//! * [`server`]: an MCP server for any [`server::ToolHost`]. It serves
//!   clients of the current 2026-07-28 revision (stateless, versioned per
//!   request) and of 2025-11-25 / 2025-06-18 (the `initialize` handshake)
//!   on the same connection. `deskmage mcp` uses it to put deskmage's
//!   engine in front of other agents.
//! * [`client`]: an MCP client that spawns a stdio server, detects its
//!   era the way the specification advises, and calls its tools, with
//!   progress and cancellation.
//!
//! This crate is transport and protocol only. What a tool may do on the
//! desktop is decided by the engine behind it: its risk firewall, and a
//! human for Red actions.

#![forbid(unsafe_code)]

pub mod client;
pub mod jsonrpc;
pub mod lines;
pub mod server;
pub mod types;
