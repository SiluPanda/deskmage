//! # opendive-platform-win
//!
//! The Windows backend. **Not implemented yet: it lands in Phase 4** (PLAN.md),
//! behind the same core traits as macOS:
//!
//! * `PlatformCapture` — DXGI Desktop Duplication with dirty rects;
//! * `PlatformAccessibility` — UI Automation (incremental, background
//!   `Invoke` / `Value` patterns);
//! * `PlatformInput` — `SendInput` plus `WH_KEYBOARD_LL` / `WH_MOUSE_LL`
//!   hooks for physical-input yield and the Esc×2 kill switch;
//! * `PlatformAudio` — WASAPI with the voice-capture DSP echo canceller;
//! * `PlatformOverlay` — a layered `WS_EX_TRANSPARENT` click-through window.
//!
//! Until then [`backend()`] reports every capability as
//! [`PlatformError::Unsupported`](opendive_core::platform::PlatformError),
//! naming the platform. Nothing is faked, so a build on this platform fails
//! loudly at the first use rather than appearing to act.

#![forbid(unsafe_code)]

use opendive_core::platform::UnsupportedPlatform;

/// Platform name used in error messages.
pub const PLATFORM: &str = "Windows";

/// The Windows backend (every capability unsupported until Phase 4).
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
