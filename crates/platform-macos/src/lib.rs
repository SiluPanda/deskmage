//! # opendive-platform-macos
//!
//! The macOS backend: a thin Swift 6 bridge, compiled by `build.rs` into a
//! static library of plain C functions and wrapped here in safe Rust.
//! `unsafe` is confined to the [`ffi`] module.
//!
//! Phase 0 ships the bridge pipeline and [`system`] (TCC permission
//! preflight and display enumeration). ScreenCaptureKit capture,
//! AXUIElement, CGEvent/CGEventTap, Vision OCR, VoiceProcessingIO and the
//! overlay land in Phase 1.

#![deny(unsafe_code)]

#[cfg(target_os = "macos")]
mod ffi;
#[cfg(target_os = "macos")]
pub mod system;
