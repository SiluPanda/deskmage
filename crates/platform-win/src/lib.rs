//! # deskmage-platform-win
//!
//! The Windows backend, behind the same core traits as macOS and Linux:
//!
//! | trait | Windows |
//! |---|---|
//! | `PlatformAccessibility` | UI Automation: a snapshot is one cached round trip; Invoke, Toggle, Value, Scroll and the rest act in the background |
//! | `PlatformInput` | `SendInput`, every event tagged ([`hook::SYNTHETIC_TAG`]) |
//! | physical input (yield, Esc×2) | low-level keyboard and mouse hooks |
//! | `PlatformCapture` | Desktop Duplication frames, reduced on the GPU, with dirty rectangles as hints; screenshots with password fields and password managers blacked out; Windows OCR |
//! | `PlatformAudio` | WASAPI communications streams: the device's echo cancellation, where it has one |
//! | `PlatformOverlay` | a layered click-through window, kept out of screen capture |
//! | `SecretStore` | Credential Manager, read only ([`cred`]) |
//! | the daemon's socket | a named pipe only the user may open |
//!
//! deskmage runs per-monitor DPI aware, so every coordinate is in physical
//! pixels of the virtual desktop ([`screen`]).
//!
//! `unsafe` code lives only in the `ffi` modules, each use with the reason
//! it is sound; this root denies it everywhere else.
//!
//! The logic the Windows code rests on ([`keys`], [`hook`], [`uia`],
//! [`screen`], [`wave`], [`cred`], [`apps`], [`doctor`]) is tested on every
//! OS. The Windows API code has run live on Windows 11 and Windows Server
//! 2025. `PLATFORMS.md` lists what that showed, and what still waits for a
//! machine.

#![deny(unsafe_code)]

pub mod apps;
pub mod clock;
pub mod cred;
pub mod doctor;
pub mod hook;
pub mod keys;
pub mod screen;
pub mod stop;
pub mod uia;
pub mod wave;

#[cfg(windows)]
mod ffi;
#[cfg(windows)]
pub use ffi::a11y::WinAccessibility;
#[cfg(windows)]
pub use ffi::audio::WasapiAudio;
#[cfg(windows)]
pub use ffi::capture::{WinCapture, displays};
#[cfg(windows)]
pub use ffi::cred::CredentialManager;
/// What `deskmage doctor` checks, read from this machine.
#[cfg(windows)]
pub use ffi::gather;
#[cfg(windows)]
pub use ffi::input::WinInput;
#[cfg(windows)]
pub use ffi::overlay::WinOverlay;
/// The daemon's named pipe, private to the user.
#[cfg(windows)]
pub use ffi::pipe;
/// How much memory this computer has, in bytes.
#[cfg(windows)]
pub use ffi::system::memory;

/// Platform name used in error messages.
pub const PLATFORM: &str = "Windows";
