//! [`PlatformInput`] over CGEvent, and the physical-input tap.
//!
//! Every event posted here carries deskmage's synthetic tag. The tap hands
//! every raw event to the watchdog on the tap's own thread, synchronously,
//! marking whether it carried that tag, so the Esc×2 kill switch and the
//! pointer yield react to the human only.

use deskmage_core::action::MouseButton;
use deskmage_core::geometry::Point;
use deskmage_core::keys::{Key, KeyCombo, Modifier, Modifiers, NamedKey};
use deskmage_core::platform::{
    KeyDest, MouseEvent, MouseEventKind, PlatformError, PlatformInput, PlatformResult,
    RawEventHandler, StreamHandle,
};
use deskmage_core::sovereignty::{RawInputEvent, RawInputKind};

use crate::ffi;
use crate::keymap;

/// Synthetic input for macOS.
#[derive(Clone, Copy, Debug, Default)]
pub struct MacInput {
    /// Confine all input to one process (tests, benchmarks): every event
    /// is delivered to it alone and the tap only sees its events. `None`
    /// drives the real HID stream (the visible pointer, the key window).
    scope: Option<i32>,
}

impl MacInput {
    pub fn new() -> Self {
        Self { scope: None }
    }

    /// Post only to `pid` and tap only `pid`'s events: the real pointer
    /// never moves and no other app sees anything. With
    /// [`post_untagged_key`] standing in for the human, tests exercise the
    /// real tap and the kill switch without touching the user's apps.
    pub fn scoped_to(pid: i32) -> Self {
        Self { scope: Some(pid) }
    }

    pub fn scope(&self) -> Option<i32> {
        self.scope
    }

    fn dest_pid(&self, dest: KeyDest) -> i32 {
        match (self.scope, dest) {
            (Some(pid), _) => pid,
            (None, KeyDest::Hid) => 0,
            (None, KeyDest::Pid(p)) => p,
        }
    }

    fn pointer_pid(&self) -> i32 {
        self.scope.unwrap_or(0)
    }
}

fn post_error(what: &str, code: i32) -> PlatformError {
    match code {
        -2 => PlatformError::Backend(format!("{what}: text contains a NUL byte")),
        // Never post it unaddressed: it would land on the window's corner.
        -3 => PlatformError::Backend(format!(
            "{what}: the target app has no window under the point"
        )),
        -4 => PlatformError::Unsupported(
            "pointer events for a single app: this macOS cannot address them to a window".into(),
        ),
        _ => PlatformError::Backend(format!("{what}: CGEvent could not be created ({code})")),
    }
}

fn button_code(b: MouseButton) -> i32 {
    match b {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
    }
}

impl PlatformInput for MacInput {
    fn select_all(&self) -> KeyCombo {
        KeyCombo::new(Modifiers::from_list(&[Modifier::Command]), Key::Char('a'))
    }

    fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
        let code = keymap::keycode(key)
            .ok_or_else(|| PlatformError::Unsupported(format!("no macOS key code for {key}")))?;
        ffi::post_key(code, down, self.dest_pid(dest)).map_err(|c| post_error("key", c))
    }

    fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
        ffi::post_text(text, self.dest_pid(dest)).map_err(|c| post_error("text", c))
    }

    fn post_mouse(&self, ev: MouseEvent) -> PlatformResult<()> {
        let (kind, button) = match ev.kind {
            MouseEventKind::Move => (0, 0),
            MouseEventKind::Down(b) => (1, button_code(b)),
            MouseEventKind::Up(b) => (2, button_code(b)),
            MouseEventKind::Drag(b) => (3, button_code(b)),
        };
        ffi::post_mouse(
            kind,
            button,
            ev.at.x,
            ev.at.y,
            i32::from(ev.click_count),
            ev.modifiers.bits(),
            self.pointer_pid(),
        )
        .map_err(|c| post_error("mouse", c))
    }

    fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()> {
        ffi::post_scroll(at.x, at.y, dx, dy, self.pointer_pid())
            .map_err(|c| post_error("scroll", c))
    }

    /// What goes to one app alone does not move the pointer.
    fn reaches(&self, at: Point) -> PlatformResult<()> {
        match self.scope.is_some() || ffi::on_a_display(at.x, at.y) {
            true => Ok(()),
            false => Err(PlatformError::off_screen(at)),
        }
    }

    fn cursor_position(&self) -> PlatformResult<Point> {
        ffi::cursor()
            .map(|(x, y)| Point::new(x, y))
            .ok_or_else(|| PlatformError::Backend("could not read the pointer position".into()))
    }

    fn watch_physical_input(&self, mut handler: RawEventHandler) -> PlatformResult<StreamHandle> {
        let tap = ffi::tap_start(
            self.scope.unwrap_or(0),
            Box::new(move |ev| {
                if let Some(raw) = raw_event(ev) {
                    handler(&raw);
                }
            }),
        )
        .ok_or_else(|| PlatformError::PermissionDenied("Input Monitoring".into()))?;
        Ok(StreamHandle::new(move || drop(tap)))
    }
}

/// A tap event in the core's terms. Keys without a mapping become
/// U+FFFD (they still break an Esc×2 sequence, as any key should).
fn raw_event(ev: ffi::TapEvent) -> Option<RawInputEvent> {
    let key = || {
        u16::try_from(ev.keycode)
            .ok()
            .and_then(keymap::key_for_code)
            .unwrap_or(Key::Char(char::REPLACEMENT_CHARACTER))
    };
    let at = Point::new(ev.x, ev.y);
    let kind = match ev.kind {
        0 => RawInputKind::KeyDown {
            key: key(),
            autorepeat: ev.autorepeat,
        },
        1 => RawInputKind::KeyUp { key: key() },
        2 => RawInputKind::FlagsChanged,
        3 => RawInputKind::MouseMoved { at },
        4 => RawInputKind::MouseDown { at },
        5 => RawInputKind::MouseUp { at },
        6 => RawInputKind::Scroll,
        _ => return None,
    };
    Some(RawInputEvent {
        kind,
        at_ns: ev.at_ns,
        synthetic: ev.synthetic,
    })
}

/// Test support: post `key` to `pid` *without* deskmage's synthetic tag,
/// as the hardware or another process would.
#[doc(hidden)]
pub fn post_untagged_key(key: Key, down: bool, pid: i32) -> PlatformResult<()> {
    let code = keymap::keycode(key)
        .ok_or_else(|| PlatformError::Unsupported(format!("no macOS key code for {key}")))?;
    ffi::post_untagged_key(code, down, pid).map_err(|c| post_error("untagged key", c))
}

/// `Escape`, for tests of the kill switch.
pub const ESCAPE: Key = Key::Named(NamedKey::Escape);

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kind: i32, keycode: i32) -> ffi::TapEvent {
        ffi::TapEvent {
            kind,
            keycode,
            autorepeat: false,
            x: 10.0,
            y: 20.0,
            at_ns: 7,
            synthetic: false,
        }
    }

    #[test]
    fn a_mac_selects_all_with_command() {
        let keys = MacInput::scoped_to(1).select_all();
        assert_eq!(keys.to_string(), "cmd+a");
    }

    #[test]
    fn tap_events_map_to_core_events() {
        let esc = raw_event(ev(0, i32::from(keymap::ESCAPE))).unwrap();
        assert_eq!(
            esc.kind,
            RawInputKind::KeyDown {
                key: ESCAPE,
                autorepeat: false
            }
        );
        assert_eq!(esc.at_ns, 7);
        assert!(!esc.synthetic);
        assert_eq!(
            raw_event(ev(3, 0)).unwrap().kind,
            RawInputKind::MouseMoved {
                at: Point::new(10.0, 20.0)
            }
        );
        // An unmapped key still counts as a key press.
        assert_eq!(
            raw_event(ev(0, 999)).unwrap().kind,
            RawInputKind::KeyDown {
                key: Key::Char(char::REPLACEMENT_CHARACTER),
                autorepeat: false
            }
        );
        // "Tap re-enabled" is bookkeeping, not input.
        assert!(raw_event(ev(7, 0)).is_none());
    }
}
