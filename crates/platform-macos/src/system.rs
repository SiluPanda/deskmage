//! System facts: TCC permissions and displays.

use deskmage_core::geometry::{DisplayInfo, Rect};
use deskmage_core::platform::{PlatformError, PlatformResult};
use serde::Serialize;

use crate::ffi;

/// Where the user grants accessibility, by its older name and its new one.
pub const ACCESSIBILITY_PANE: &str =
    "Privacy & Security › Accessibility (macOS 27: Device Control and Data Access)";

/// The privacy permissions deskmage needs, from a non-prompting preflight.
/// macOS attributes them to the *responsible* process: the app that
/// launched deskmage (e.g. the terminal) when run from a shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Permissions {
    /// Read and act on other apps' UI (AXUIElement).
    pub accessibility: bool,
    /// ScreenCaptureKit frames, screenshots and OCR.
    pub screen_recording: bool,
    /// The physical-input tap (Esc×2 kill switch, mouse yield).
    pub input_monitoring: bool,
    /// Posting synthetic keyboard and mouse events.
    pub post_events: bool,
}

impl Permissions {
    pub fn current() -> Self {
        Self::from_bits(ffi::permission_bits())
    }

    /// One bit each, in the order of the fields.
    pub fn bits(&self) -> u32 {
        u32::from(self.accessibility)
            | u32::from(self.screen_recording) << 1
            | u32::from(self.input_monitoring) << 2
            | u32::from(self.post_events) << 3
    }

    fn from_bits(b: u32) -> Self {
        Self {
            accessibility: b & 1 != 0,
            screen_recording: b & 2 != 0,
            input_monitoring: b & 4 != 0,
            post_events: b & 8 != 0,
        }
    }

    /// Missing permissions with the System Settings pane that grants each.
    pub fn missing(&self) -> Vec<(&'static str, &'static str)> {
        [
            (self.accessibility, "Accessibility", ACCESSIBILITY_PANE),
            (
                self.screen_recording,
                "Screen Recording",
                "Privacy & Security › Screen & System Audio Recording",
            ),
            (
                self.input_monitoring,
                "Input Monitoring",
                "Privacy & Security › Input Monitoring",
            ),
            (self.post_events, "Synthetic input", ACCESSIBILITY_PANE),
        ]
        .into_iter()
        .filter(|(granted, ..)| !granted)
        .map(|(_, name, where_)| (name, where_))
        .collect()
    }
}

/// How [`ask_permissions`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// All is granted, and the app was started anew: this process can end.
    Restarted,
    /// All is granted. A process notices only once it is started again.
    Granted,
    /// The user quit.
    Declined,
}

/// Ask the user for the permissions in `wanted`, in a window that leads to
/// the switch of each in System Settings and ticks it off once it is on.
/// Must be called on the main thread, before the overlay runs.
pub fn ask_permissions(wanted: &Permissions) -> PlatformResult<Asked> {
    match ffi::ask_permissions(wanted.bits()) {
        1 => Ok(Asked::Restarted),
        2 => Ok(Asked::Granted),
        0 => Ok(Asked::Declined),
        _ => Err(PlatformError::Backend(
            "the window that asks for permissions must open on the main thread".into(),
        )),
    }
}

/// Active displays, the main display first (its origin is the global
/// origin; other displays are placed relative to it).
pub fn displays() -> PlatformResult<Vec<DisplayInfo>> {
    let records = ffi::display_records()
        .ok_or_else(|| PlatformError::Backend("CGGetActiveDisplayList failed".into()))?;
    let mut out: Vec<(bool, DisplayInfo)> = records
        .iter()
        .map(|r| {
            let info = DisplayInfo {
                id: r[0] as u32,
                frame: Rect::new(r[1], r[2], r[3], r[4]),
                scale: r[5],
                // Some panels report 0 Hz ("unspecified"); they run at 60.
                max_fps: if r[6] >= 1.0 { r[6].round() as u32 } else { 60 },
            };
            (r[7] != 0.0, info)
        })
        .collect();
    out.sort_by_key(|(main, d)| (!main, d.id));
    Ok(out.into_iter().map(|(_, d)| d).collect())
}

/// A modal alert with an OK button, for an app started without a
/// terminal. Must be called on the main thread; false otherwise.
pub fn alert(title: &str, text: &str) -> bool {
    ffi::alert(title, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_open_only_on_the_main_thread() {
        // Off the main thread the bridge refuses before touching AppKit, so
        // this shows nothing.
        let shown = std::thread::spawn(|| alert("deskmage test", "never shown"))
            .join()
            .unwrap();
        assert!(!shown);
        let all = Permissions::from_bits(0b1111);
        let asked = std::thread::spawn(move || ask_permissions(&all))
            .join()
            .unwrap();
        assert!(asked.is_err(), "{asked:?}");
    }

    #[test]
    fn permissions_keep_their_bits() {
        for b in 0..16 {
            assert_eq!(Permissions::from_bits(b).bits(), b);
        }
        assert_eq!(Permissions::from_bits(1).missing().len(), 3);
    }

    #[test]
    fn displays_come_from_the_window_server() {
        let ds = displays().unwrap();
        assert!(
            !ds.is_empty(),
            "a Mac always has at least one (possibly virtual) display"
        );
        let main = ds[0];
        assert_eq!(
            (main.frame.x, main.frame.y),
            (0.0, 0.0),
            "the main display defines the global origin"
        );
        for d in &ds {
            assert!(d.id != 0 && d.frame.w > 0.0 && d.frame.h > 0.0, "{d:?}");
            assert!((1.0..=4.0).contains(&d.scale), "{d:?}");
            assert!((24..=500).contains(&d.max_fps), "{d:?}");
        }
    }

    #[test]
    fn permission_preflight_is_stable_and_never_prompts() {
        // Preflight calls are side-effect free: repeated reads agree.
        let p = Permissions::current();
        assert_eq!(p, Permissions::current());
        assert_eq!(
            p.missing().len(),
            [
                p.accessibility,
                p.screen_recording,
                p.input_monitoring,
                p.post_events
            ]
            .iter()
            .filter(|g| !**g)
            .count()
        );
    }
}
