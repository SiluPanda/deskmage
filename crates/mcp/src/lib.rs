//! # opendive-mcp
//!
//! Model Context Protocol support. Phase 0 ships the transport-level codec,
//! [`jsonrpc`]. The MCP server (exposing observe / run_batch / guide behind
//! the same firewall) and the MCP client land in Phase 1.

#![forbid(unsafe_code)]

pub mod jsonrpc;
