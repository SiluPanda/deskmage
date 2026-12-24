//! # deskmage-cdp
//!
//! Browser fast path over the Chromium DevTools Protocol. deskmage attaches
//! only to a debugging endpoint the user opted into, and only on this
//! machine.
//!
//! * [`endpoint`]: loopback-only endpoint validation, `DevToolsActivePort`
//!   and `/json/version` parsing. Validation yields a socket address, the
//!   only thing a connection may use.
//! * [`discovery`]: opt-in attach. It reads a named profile's
//!   `DevToolsActivePort` and cross-checks it with the live browser.
//! * [`transport`]: the WebSocket client. Commands are pipelined,
//!   responses are matched by id, and events fan out without loss.
//! * [`browser`]: browser and flattened page sessions, and navigation
//!   that waits for its own document's `load`.
//! * [`access`]: a page's accessibility tree as a
//!   [`PlatformAccessibility`](deskmage_core::platform::PlatformAccessibility)
//!   backend. Its actions are trusted, hit-tested and run in the
//!   background, and password values are never read.
//! * [`tabs`]: a whole browser as one backend that follows the tab the
//!   user is looking at. Its handles name their tab, and a tab switch voids
//!   CDP refs.
//! * [`keys`]: key combos as a tab takes them: DevTools key events (with
//!   macOS editing commands), direct reload/back/forward, and the
//!   browser's own shortcuts refused.
//! * [`launch`]: a disposable headless Chrome on a throwaway profile, for
//!   tests and benchmarks.
//! * [`wire`]: CDP command encoding and strict decoding.

#![forbid(unsafe_code)]

pub mod access;
pub mod browser;
pub mod discovery;
pub mod endpoint;
pub mod keys;
pub mod launch;
pub mod tabs;
pub mod transport;
pub mod wire;
