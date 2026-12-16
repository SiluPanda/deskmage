//! # opendive-platform-linux
//!
//! The Linux backend. **Not implemented yet: it lands in Phase 4** (PLAN.md),
//! behind the same core traits as macOS:
//!
//! * `PlatformCapture` — the PipeWire ScreenCast portal (X11 fallback);
//! * `PlatformAccessibility` — AT-SPI2 over D-Bus;
//! * `PlatformInput` — libei / the RemoteDesktop portal (uinput fallback)
//!   with physical-input monitoring for yield and the Esc×2 kill switch;
//! * `PlatformAudio` — PipeWire with the echo-cancel module;
//! * `PlatformOverlay` — a wlr-layer-shell / X11 shaped click-through
//!   surface.
//!
//! Until then [`backend()`] reports every capability as
//! [`PlatformError::Unsupported`](opendive_core::platform::PlatformError),
//! naming the platform. Nothing is faked, so a build on this platform fails
//! loudly at the first use rather than appearing to act.

#![forbid(unsafe_code)]

use opendive_core::platform::UnsupportedPlatform;

/// Platform name used in error messages.
pub const PLATFORM: &str = "Linux";

/// The Linux backend (every capability unsupported until Phase 4).
pub fn backend() -> UnsupportedPlatform {
    UnsupportedPlatform { platform: PLATFORM }
}

#[cfg(test)]
mod tests {
    use opendive_core::platform::{KeyDest, OverlayCommand};
    use opendive_core::platform::{
        PlatformAccessibility, PlatformCapture, PlatformError, PlatformInput, PlatformOverlay,
    };

    use super::*;

    #[test]
    fn every_capability_is_reported_unsupported_not_faked() {
        let b = backend();
        assert_eq!(PlatformAccessibility::name(&b), PLATFORM);
        for r in [
            b.post_text("x", KeyDest::Hid),
            b.displays().map(drop),
            b.cursor_position().map(drop),
            b.apply(OverlayCommand::ClearHighlights),
        ] {
            match r {
                Err(PlatformError::Unsupported(m)) => assert!(m.contains(PLATFORM), "{m}"),
                other => panic!("{other:?}"),
            }
        }
    }
}
