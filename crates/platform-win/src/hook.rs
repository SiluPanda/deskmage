//! What the low-level keyboard and mouse hooks see, as the core's raw
//! input events: the kill switch's and the mouse yield's view of the
//! user's own hands.
//!
//! Every event deskmage sends through `SendInput` carries
//! [`SYNTHETIC_TAG`] in `dwExtraInfo`, which the hooks get back with the
//! injected flag. That pair, and only that, marks an event as deskmage's:
//! input other software injects (an on-screen keyboard, a remote-desktop
//! client) is the user's.
//!
//! The hooks report no key repeat, so a key's down state is tracked here:
//! a second down without an up is a repeat.

use std::collections::HashSet;

use deskmage_core::geometry::Point;
use deskmage_core::sovereignty::{RawInputEvent, RawInputKind};

use crate::keys::vk_key;

/// `dwExtraInfo` of every event deskmage sends: "mage" in ASCII. It has 32
/// bits because a hook gets no more of it, on 64-bit Windows too.
pub const SYNTHETIC_TAG: usize = 0x6D61_6765;

/// Hook messages (`winuser.h`).
pub mod msg {
    pub const WM_KEYDOWN: u32 = 0x0100;
    pub const WM_KEYUP: u32 = 0x0101;
    pub const WM_SYSKEYDOWN: u32 = 0x0104;
    pub const WM_SYSKEYUP: u32 = 0x0105;
    pub const WM_MOUSEMOVE: u32 = 0x0200;
    pub const WM_LBUTTONDOWN: u32 = 0x0201;
    pub const WM_LBUTTONUP: u32 = 0x0202;
    pub const WM_RBUTTONDOWN: u32 = 0x0204;
    pub const WM_RBUTTONUP: u32 = 0x0205;
    pub const WM_MBUTTONDOWN: u32 = 0x0207;
    pub const WM_MBUTTONUP: u32 = 0x0208;
    pub const WM_MOUSEWHEEL: u32 = 0x020A;
    pub const WM_XBUTTONDOWN: u32 = 0x020B;
    pub const WM_XBUTTONUP: u32 = 0x020C;
    pub const WM_MOUSEHWHEEL: u32 = 0x020E;
}

/// `KBDLLHOOKSTRUCT.flags`: the event was injected.
pub const LLKHF_INJECTED: u32 = 0x10;
/// `MSLLHOOKSTRUCT.flags`: the event was injected.
pub const LLMHF_INJECTED: u32 = 0x01;

/// Is this event deskmage's own?
pub fn is_ours(injected: bool, extra_info: usize) -> bool {
    injected && extra_info as u32 == SYNTHETIC_TAG as u32
}

/// The keyboard hook's state: which keys are down.
#[derive(Debug, Default)]
pub struct KeyWatch {
    down: HashSet<u16>,
}

impl KeyWatch {
    /// The raw event for a keyboard hook call (`None`: not a key message).
    pub fn event(
        &mut self,
        message: u32,
        vk: u16,
        flags: u32,
        extra_info: usize,
        at_ns: u64,
    ) -> Option<RawInputEvent> {
        let key = vk_key(vk);
        let kind = match message {
            msg::WM_KEYDOWN | msg::WM_SYSKEYDOWN => RawInputKind::KeyDown {
                key,
                autorepeat: !self.down.insert(vk),
            },
            msg::WM_KEYUP | msg::WM_SYSKEYUP => {
                self.down.remove(&vk);
                RawInputKind::KeyUp { key }
            }
            _ => return None,
        };
        Some(RawInputEvent {
            kind,
            at_ns,
            synthetic: is_ours(flags & LLKHF_INJECTED != 0, extra_info),
        })
    }
}

/// The raw event for a mouse hook call at `(x, y)` (physical pixels, the
/// coordinates deskmage uses on Windows). `None`: not a pointer message.
pub fn mouse_event(
    message: u32,
    x: i32,
    y: i32,
    flags: u32,
    extra_info: usize,
    at_ns: u64,
) -> Option<RawInputEvent> {
    let at = Point::new(f64::from(x), f64::from(y));
    let kind = match message {
        msg::WM_MOUSEMOVE => RawInputKind::MouseMoved { at },
        msg::WM_LBUTTONDOWN | msg::WM_RBUTTONDOWN | msg::WM_MBUTTONDOWN | msg::WM_XBUTTONDOWN => {
            RawInputKind::MouseDown { at }
        }
        msg::WM_LBUTTONUP | msg::WM_RBUTTONUP | msg::WM_MBUTTONUP | msg::WM_XBUTTONUP => {
            RawInputKind::MouseUp { at }
        }
        msg::WM_MOUSEWHEEL | msg::WM_MOUSEHWHEEL => RawInputKind::Scroll,
        _ => return None,
    };
    Some(RawInputEvent {
        kind,
        at_ns,
        synthetic: is_ours(flags & LLMHF_INJECTED != 0, extra_info),
    })
}

#[cfg(test)]
mod tests {
    use deskmage_core::keys::{Key, Modifier, NamedKey};

    use super::*;
    use crate::keys::vk;

    #[test]
    fn the_tag_is_known_by_the_half_that_a_hook_gets() {
        assert_eq!(&(SYNTHETIC_TAG as u32).to_be_bytes(), b"mage");
        assert!(is_ours(true, SYNTHETIC_TAG));
        // Whatever the other half says.
        assert!(is_ours(true, SYNTHETIC_TAG | usize::MAX << 16 << 16));
        // Injected by someone else (an on-screen keyboard): the user's.
        assert!(!is_ours(true, 0));
        // Not injected: hardware, whatever the extra info says.
        assert!(!is_ours(false, SYNTHETIC_TAG));
    }

    #[test]
    fn keys_go_down_repeat_and_come_up() {
        let mut w = KeyWatch::default();
        let down = w.event(msg::WM_KEYDOWN, vk::ESCAPE, 0, 0, 5).unwrap();
        assert_eq!(
            down,
            RawInputEvent {
                kind: RawInputKind::KeyDown {
                    key: Key::Named(NamedKey::Escape),
                    autorepeat: false
                },
                at_ns: 5,
                synthetic: false
            }
        );
        // Held: the next down is a repeat.
        let again = w.event(msg::WM_KEYDOWN, vk::ESCAPE, 0, 0, 6).unwrap();
        assert_eq!(
            again.kind,
            RawInputKind::KeyDown {
                key: Key::Named(NamedKey::Escape),
                autorepeat: true
            }
        );
        let up = w.event(msg::WM_KEYUP, vk::ESCAPE, 0, 0, 7).unwrap();
        assert_eq!(
            up.kind,
            RawInputKind::KeyUp {
                key: Key::Named(NamedKey::Escape)
            }
        );
        // Released: a fresh press.
        let fresh = w.event(msg::WM_KEYDOWN, vk::ESCAPE, 0, 0, 8).unwrap();
        assert!(matches!(
            fresh.kind,
            RawInputKind::KeyDown {
                autorepeat: false,
                ..
            }
        ));
    }

    #[test]
    fn alt_combinations_arrive_as_system_keys_and_count_the_same() {
        let mut w = KeyWatch::default();
        let alt = w.event(msg::WM_SYSKEYDOWN, vk::LMENU, 0, 0, 1).unwrap();
        assert_eq!(
            alt.kind,
            RawInputKind::KeyDown {
                key: Key::Modifier(Modifier::Alt),
                autorepeat: false
            }
        );
        let up = w.event(msg::WM_SYSKEYUP, vk::LMENU, 0, 0, 2).unwrap();
        assert!(matches!(up.kind, RawInputKind::KeyUp { .. }));
        assert!(w.event(msg::WM_MOUSEMOVE, vk::LMENU, 0, 0, 3).is_none());
    }

    #[test]
    fn only_deskmages_own_injected_events_are_synthetic() {
        let mut w = KeyWatch::default();
        let ours = w
            .event(msg::WM_KEYDOWN, 0x41, LLKHF_INJECTED, SYNTHETIC_TAG, 1)
            .unwrap();
        assert!(ours.synthetic);
        let osk = w.event(msg::WM_KEYUP, 0x41, LLKHF_INJECTED, 0, 2).unwrap();
        assert!(!osk.synthetic);
        let moved =
            mouse_event(msg::WM_MOUSEMOVE, 10, -20, LLMHF_INJECTED, SYNTHETIC_TAG, 3).unwrap();
        assert!(moved.synthetic);
        assert_eq!(
            moved.kind,
            RawInputKind::MouseMoved {
                at: Point::new(10.0, -20.0)
            }
        );
        let hand = mouse_event(msg::WM_LBUTTONDOWN, 1, 2, 0, SYNTHETIC_TAG, 4).unwrap();
        assert!(!hand.synthetic);
    }

    #[test]
    fn every_button_and_wheel_is_reported() {
        for (m, down) in [
            (msg::WM_LBUTTONDOWN, true),
            (msg::WM_RBUTTONDOWN, true),
            (msg::WM_MBUTTONDOWN, true),
            (msg::WM_XBUTTONDOWN, true),
            (msg::WM_LBUTTONUP, false),
            (msg::WM_RBUTTONUP, false),
            (msg::WM_MBUTTONUP, false),
            (msg::WM_XBUTTONUP, false),
        ] {
            let e = mouse_event(m, 3, 4, 0, 0, 0).unwrap();
            let at = Point::new(3.0, 4.0);
            let want = if down {
                RawInputKind::MouseDown { at }
            } else {
                RawInputKind::MouseUp { at }
            };
            assert_eq!(e.kind, want, "{m:#x}");
        }
        for m in [msg::WM_MOUSEWHEEL, msg::WM_MOUSEHWHEEL] {
            assert_eq!(
                mouse_event(m, 0, 0, 0, 0, 0).unwrap().kind,
                RawInputKind::Scroll
            );
        }
        assert!(mouse_event(msg::WM_KEYDOWN, 0, 0, 0, 0, 0).is_none());
    }
}
