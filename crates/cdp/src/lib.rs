//! # opendive-cdp
//!
//! Browser fast path over the Chromium DevTools Protocol. opendive attaches
//! only to a debugging endpoint the user opted into, and only on this
//! machine.
//!
//! Phase 0 ships the parts the client is built on:
//!
//! * [`endpoint`] — loopback-only endpoint validation, `DevToolsActivePort`
//!   discovery and `/json/version` parsing. Validation yields a socket
//!   address, which is the only thing a connection may use.
//! * [`wire`] — CDP command encoding and strict decoding of responses and
//!   events.
//!
//! The WebSocket client, target/session management and the DOM/a11y
//! `PlatformAccessibility` backend land in Phase 1.

#![forbid(unsafe_code)]

pub mod endpoint;
pub mod wire;
