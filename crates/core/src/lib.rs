//! # deskmage-core
//!
//! The platform-independent heart of deskmage:
//!
//! * [`token`] / [`snapshot`] — snapshot-bound element tokens (`s<gen>:<idx>`)
//!   with explicit staleness and invalidation;
//! * [`aim`] — aim verification: named targets snap to real controls, and
//!   each screen's landmarks correct a model's bare points;
//! * [`ground`] — visual grounding of described targets by a local vision
//!   model, which only ever sees masked frames;
//! * [`action`] — the strict micro-batch schema;
//! * [`firewall`] — the deterministic Green/Yellow/Red risk firewall;
//! * [`gate`] — human confirmation bound to exact action fingerprints;
//! * [`input`] / [`sovereignty`] — fusible tracked input, Esc×2 kill switch
//!   and physical-mouse yield;
//! * [`privacy`] — type-enforced secure-field masking;
//! * [`secret`] — API keys from the environment or keychain, redacted in
//!   every debug output and wiped from memory on drop;
//! * [`frame`] / [`events`] — dirty-tile diffing, busy-region suppression and
//!   the event bus that drives `wait_for` / `expect`;
//! * [`endpoint`] — noise-robust voice endpointing behind a pluggable
//!   speech detector;
//! * [`audio`] — real-time-safe playback and capture rings (instant
//!   barge-in flush), PCM16 and resampling;
//! * [`runner`] — the micro-batch runner;
//! * [`places`] — where things are in a browser's page, which tells of that in
//!   its own time;
//! * [`menus`] — which commands of closed menus a planner is told of;
//! * [`shadow`] — workspace-confined file and data tools, judged by the
//!   firewall on what the file system says;
//! * [`protocol`] — the versioned NDJSON client protocol;
//! * [`telemetry`] — 6-clock JSONL telemetry;
//! * [`platform`] — the cross-OS traits backends implement.

#![forbid(unsafe_code)]

pub mod action;
pub mod aim;
pub mod apps;
pub mod audio;
pub mod decide;
pub mod dirs;
pub mod endpoint;
pub mod events;
pub mod firewall;
pub mod frame;
pub mod gate;
pub mod geometry;
pub mod ground;
pub mod input;
pub mod keys;
pub mod menus;
pub mod offers;
#[cfg(feature = "overlay")]
pub mod overlay;
pub mod places;
pub mod platform;
pub mod playbook;
pub mod privacy;
pub mod protocol;
pub mod rows;
pub mod runner;
pub mod secret;
pub mod shadow;
pub mod snapshot;
pub mod sovereignty;
pub mod telemetry;
pub mod texts;
pub mod token;
pub mod under;

/// Crate version (also reported in the protocol `welcome`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
