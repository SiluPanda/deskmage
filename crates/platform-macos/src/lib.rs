//! # opendive-platform-macos
//!
//! The macOS backend: a thin Swift 6 bridge, compiled by `build.rs` into a
//! static library of plain C functions and wrapped here in safe Rust.
//! `unsafe` is confined to the [`ffi`] module.
//!
//! * [`system`] — TCC permission preflight and display enumeration.
//! * [`audio`] — [`opendive_core::platform::PlatformAudio`] over
//!   AVAudioEngine with voice processing (echo cancellation), output mute.
//! * [`ax`] — [`opendive_core::platform::PlatformAccessibility`] over
//!   AXUIElement: snapshots, live reads, semantic actions, notifications.
//! * [`input`] — [`opendive_core::platform::PlatformInput`] over CGEvent,
//!   and the CGEventTap physical-input watchdog tap.
//! * [`keychain`] — read-only, never-prompting API key lookups
//!   ([`opendive_core::secret::SecretStore`]).
//! * [`capture`] — [`opendive_core::platform::PlatformCapture`] over
//!   ScreenCaptureKit (luma stream, masked screenshots) and Vision OCR.
//! * [`overlay`] — [`opendive_core::platform::PlatformOverlay`]: pill,
//!   companion pointer, Guide-mode drawing, review card, menu-bar item and
//!   command bar.
//! * [`fixture`] — the `OpenDiveFixture` app that tests and benchmarks act
//!   on instead of the user's own apps.

#![deny(unsafe_code)]

pub mod keymap;

#[cfg(target_os = "macos")]
pub mod audio;
#[cfg(target_os = "macos")]
pub mod ax;
#[cfg(target_os = "macos")]
pub mod capture;
#[cfg(target_os = "macos")]
mod ffi;
#[cfg(target_os = "macos")]
pub mod fixture;
#[cfg(target_os = "macos")]
pub mod input;
#[cfg(target_os = "macos")]
pub mod keychain;
#[cfg(target_os = "macos")]
pub mod overlay;
#[cfg(target_os = "macos")]
pub mod system;
