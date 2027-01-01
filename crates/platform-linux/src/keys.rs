//! Keys on Linux: X11 keysyms (what is typed, for XTEST and the
//! RemoteDesktop portal) and evdev codes (what a physical key is, for the
//! kill switch).
//!
//! Keysyms are layout-independent: Latin-1 characters are their own code
//! point, every other character is `0x0100_0000 + code point`. Many have an
//! older keysym too, and layouts use that one ([`crate::layout::keysyms`]).
//! The modifier deskmage calls Command is Super (the Windows key) here; Fn
//! never reaches the OS.

use deskmage_core::keys::{Key, Modifier, NamedKey};

pub mod keysym {
    pub const BACKSPACE: u32 = 0xff08;
    pub const TAB: u32 = 0xff09;
    pub const RETURN: u32 = 0xff0d;
    pub const ESCAPE: u32 = 0xff1b;
    pub const DELETE: u32 = 0xffff;
    pub const HOME: u32 = 0xff50;
    pub const LEFT: u32 = 0xff51;
    pub const UP: u32 = 0xff52;
    pub const RIGHT: u32 = 0xff53;
    pub const DOWN: u32 = 0xff54;
    pub const PAGE_UP: u32 = 0xff55;
    pub const PAGE_DOWN: u32 = 0xff56;
    pub const END: u32 = 0xff57;
    pub const F1: u32 = 0xffbe;
    /// AltGr, where a layout has one.
    pub const LEVEL3_SHIFT: u32 = 0xfe03;
    pub const SHIFT_L: u32 = 0xffe1;
    pub const CONTROL_L: u32 = 0xffe3;
    pub const ALT_L: u32 = 0xffe9;
    pub const SUPER_L: u32 = 0xffeb;
    pub const SPACE: u32 = 0x0020;
}

/// The keysym typing `c` produces.
pub fn char_keysym(c: char) -> u32 {
    match c {
        '\n' | '\r' => keysym::RETURN,
        '\t' => keysym::TAB,
        '\u{8}' => keysym::BACKSPACE,
        '\u{1b}' => keysym::ESCAPE,
        '\u{7f}' => keysym::DELETE,
        c if (' '..='~').contains(&c) || ('\u{a0}'..='\u{ff}').contains(&c) => c as u32,
        c => 0x0100_0000 + c as u32,
    }
}

/// The keysym of a key (`None`: Fn, which the OS never sees).
pub fn key_keysym(key: Key) -> Option<u32> {
    Some(match key {
        Key::Char(c) => char_keysym(c),
        Key::Named(n) => match n {
            NamedKey::Return => keysym::RETURN,
            NamedKey::Tab => keysym::TAB,
            NamedKey::Space => keysym::SPACE,
            NamedKey::Escape => keysym::ESCAPE,
            NamedKey::Delete => keysym::BACKSPACE,
            NamedKey::ForwardDelete => keysym::DELETE,
            NamedKey::Up => keysym::UP,
            NamedKey::Down => keysym::DOWN,
            NamedKey::Left => keysym::LEFT,
            NamedKey::Right => keysym::RIGHT,
            NamedKey::Home => keysym::HOME,
            NamedKey::End => keysym::END,
            NamedKey::PageUp => keysym::PAGE_UP,
            NamedKey::PageDown => keysym::PAGE_DOWN,
            NamedKey::F(n @ 1..=20) => keysym::F1 + u32::from(n - 1),
            NamedKey::F(_) => return None,
        },
        Key::Modifier(m) => match m {
            Modifier::Command => keysym::SUPER_L,
            Modifier::Control => keysym::CONTROL_L,
            Modifier::Alt => keysym::ALT_L,
            Modifier::Shift => keysym::SHIFT_L,
            Modifier::Function => return None,
        },
    })
}

/// Evdev key codes (`linux/input-event-codes.h`) this backend names.
pub mod evdev {
    pub const KEY_ESC: u16 = 1;
    pub const KEY_BACKSPACE: u16 = 14;
    pub const KEY_TAB: u16 = 15;
    pub const KEY_ENTER: u16 = 28;
    pub const KEY_LEFTCTRL: u16 = 29;
    pub const KEY_LEFTSHIFT: u16 = 42;
    pub const KEY_RIGHTSHIFT: u16 = 54;
    pub const KEY_LEFTALT: u16 = 56;
    pub const KEY_SPACE: u16 = 57;
    pub const KEY_F1: u16 = 59;
    pub const KEY_F10: u16 = 68;
    pub const KEY_F11: u16 = 87;
    pub const KEY_F12: u16 = 88;
    pub const KEY_KPENTER: u16 = 96;
    pub const KEY_RIGHTCTRL: u16 = 97;
    pub const KEY_RIGHTALT: u16 = 100;
    pub const KEY_HOME: u16 = 102;
    pub const KEY_UP: u16 = 103;
    pub const KEY_PAGEUP: u16 = 104;
    pub const KEY_LEFT: u16 = 105;
    pub const KEY_RIGHT: u16 = 106;
    pub const KEY_END: u16 = 107;
    pub const KEY_DOWN: u16 = 108;
    pub const KEY_PAGEDOWN: u16 = 109;
    pub const KEY_DELETE: u16 = 111;
    pub const KEY_LEFTMETA: u16 = 125;
    pub const KEY_RIGHTMETA: u16 = 126;
    pub const KEY_F13: u16 = 183;
    pub const KEY_F20: u16 = 190;
    pub const BTN_LEFT: u16 = 0x110;
    pub const BTN_RIGHT: u16 = 0x111;
    pub const BTN_MIDDLE: u16 = 0x112;
    pub const BTN_TOUCH: u16 = 0x14a;
}

/// The key an evdev code is (US positions for letters and digits: only
/// Esc and the modifiers matter to the kill switch; any other key just
/// breaks an Esc pair). Unknown codes are distinct private-use chars.
pub fn evdev_key(code: u16) -> Key {
    use evdev::*;
    const ROWS: [(u16, &str); 4] = [
        (2, "1234567890"),
        (16, "qwertyuiop"),
        (30, "asdfghjkl"),
        (44, "zxcvbnm"),
    ];
    match code {
        KEY_ESC => Key::Named(NamedKey::Escape),
        KEY_ENTER | KEY_KPENTER => Key::Named(NamedKey::Return),
        KEY_TAB => Key::Named(NamedKey::Tab),
        KEY_SPACE => Key::Named(NamedKey::Space),
        KEY_BACKSPACE => Key::Named(NamedKey::Delete),
        KEY_DELETE => Key::Named(NamedKey::ForwardDelete),
        KEY_UP => Key::Named(NamedKey::Up),
        KEY_DOWN => Key::Named(NamedKey::Down),
        KEY_LEFT => Key::Named(NamedKey::Left),
        KEY_RIGHT => Key::Named(NamedKey::Right),
        KEY_HOME => Key::Named(NamedKey::Home),
        KEY_END => Key::Named(NamedKey::End),
        KEY_PAGEUP => Key::Named(NamedKey::PageUp),
        KEY_PAGEDOWN => Key::Named(NamedKey::PageDown),
        KEY_F1..=KEY_F10 => Key::Named(NamedKey::F((code - KEY_F1 + 1) as u8)),
        KEY_F11 => Key::Named(NamedKey::F(11)),
        KEY_F12 => Key::Named(NamedKey::F(12)),
        KEY_F13..=KEY_F20 => Key::Named(NamedKey::F((code - KEY_F13 + 13) as u8)),
        KEY_LEFTCTRL | KEY_RIGHTCTRL => Key::Modifier(Modifier::Control),
        KEY_LEFTSHIFT | KEY_RIGHTSHIFT => Key::Modifier(Modifier::Shift),
        KEY_LEFTALT | KEY_RIGHTALT => Key::Modifier(Modifier::Alt),
        KEY_LEFTMETA | KEY_RIGHTMETA => Key::Modifier(Modifier::Command),
        _ => ROWS
            .iter()
            .find_map(|(start, row)| {
                let i = code.checked_sub(*start)? as usize;
                row.chars().nth(i)
            })
            .map(Key::Char)
            .unwrap_or_else(|| {
                Key::Char(char::from_u32(0xE000 + u32::from(code)).unwrap_or('\u{E000}'))
            }),
    }
}

/// X11 keycodes are evdev codes plus 8 (the evdev and libinput drivers).
pub fn x11_key(keycode: u8) -> Key {
    evdev_key(u16::from(keycode).saturating_sub(8))
}

/// How far a click of the wheel scrolls at least, about: in Qt, and in a small
/// view of GTK.
const PIXELS_PER_CLICK: f64 = 50.0;
/// How much of the view a long scroll is for, mostly.
const OF_A_PAGE: f64 = 0.7;

/// How far Chromium goes for a click of the wheel, however small its window.
pub const CHROMIUM_CLICK: f64 = 120.0;
/// The same for Firefox. In a box in a page it goes by the size of its letters:
/// as far as this where they are as large as most.
pub const FIREFOX_CLICK: f64 = 114.0;

/// Wheel clicks for a scroll of `pixels` (deskmage scrolls in pixels, as on
/// macOS) in an app that goes so far for a `click`. If that is not known, it
/// may be GTK 3 or 4, which scroll by the height of the view to the power of
/// 2/3 for each. A long scroll tells how high the view is, and must not be
/// longer than that: nobody would see what it passes over.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn wheel_clicks(pixels: i32, click: Option<f64>) -> u32 {
    if pixels == 0 {
        return 0;
    }
    let far = f64::from(pixels.unsigned_abs());
    let gtk = || (far / OF_A_PAGE).powf(2.0 / 3.0).max(PIXELS_PER_CLICK);
    let click = click.unwrap_or_else(gtk).max(1.0);
    (far / click).round().max(1.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin1_is_its_code_point_and_the_rest_is_unicode_keysyms() {
        assert_eq!(char_keysym('a'), 0x61);
        assert_eq!(char_keysym('Z'), 0x5a);
        assert_eq!(char_keysym(' '), keysym::SPACE);
        assert_eq!(char_keysym('é'), 0xe9);
        assert_eq!(char_keysym('€'), 0x0100_20ac);
        assert_eq!(char_keysym('日'), 0x0100_65e5);
        assert_eq!(char_keysym('\n'), keysym::RETURN);
        assert_eq!(char_keysym('\t'), keysym::TAB);
    }

    #[test]
    fn named_keys_and_modifiers_have_their_x11_keysyms() {
        assert_eq!(key_keysym(Key::Named(NamedKey::Escape)), Some(0xff1b));
        // The Mac "delete" is backspace; forward delete is Delete.
        assert_eq!(key_keysym(Key::Named(NamedKey::Delete)), Some(0xff08));
        assert_eq!(
            key_keysym(Key::Named(NamedKey::ForwardDelete)),
            Some(0xffff)
        );
        assert_eq!(key_keysym(Key::Named(NamedKey::F(1))), Some(0xffbe));
        assert_eq!(key_keysym(Key::Named(NamedKey::F(12))), Some(0xffc9));
        assert_eq!(key_keysym(Key::Named(NamedKey::F(20))), Some(0xffd1));
        assert_eq!(key_keysym(Key::Named(NamedKey::F(21))), None);
        assert_eq!(key_keysym(Key::Modifier(Modifier::Command)), Some(0xffeb));
        assert_eq!(key_keysym(Key::Modifier(Modifier::Control)), Some(0xffe3));
        assert_eq!(key_keysym(Key::Modifier(Modifier::Alt)), Some(0xffe9));
        assert_eq!(key_keysym(Key::Modifier(Modifier::Shift)), Some(0xffe1));
        assert_eq!(key_keysym(Key::Modifier(Modifier::Function)), None);
    }

    #[test]
    fn evdev_codes_name_escape_the_modifiers_and_the_letters() {
        assert_eq!(evdev_key(1), Key::Named(NamedKey::Escape));
        assert_eq!(x11_key(9), Key::Named(NamedKey::Escape), "X11 Escape is 9");
        assert_eq!(evdev_key(29), Key::Modifier(Modifier::Control));
        assert_eq!(evdev_key(97), Key::Modifier(Modifier::Control));
        assert_eq!(evdev_key(42), Key::Modifier(Modifier::Shift));
        assert_eq!(evdev_key(100), Key::Modifier(Modifier::Alt));
        assert_eq!(evdev_key(125), Key::Modifier(Modifier::Command));
        assert_eq!(evdev_key(16), Key::Char('q'));
        assert_eq!(evdev_key(30), Key::Char('a'));
        assert_eq!(evdev_key(50), Key::Char('m'));
        assert_eq!(evdev_key(11), Key::Char('0'));
        assert_eq!(evdev_key(59), Key::Named(NamedKey::F(1)));
        assert_eq!(evdev_key(88), Key::Named(NamedKey::F(12)));
        assert_eq!(evdev_key(190), Key::Named(NamedKey::F(20)));
        // Unknown keys are not Escape, and differ from each other.
        assert_ne!(evdev_key(240), evdev_key(241));
        assert!(!matches!(evdev_key(240), Key::Named(_) | Key::Modifier(_)));
    }

    #[test]
    fn scrolls_in_pixels_become_whole_wheel_clicks() {
        assert_eq!(wheel_clicks(0, None), 0);
        assert_eq!(wheel_clicks(10, None), 1, "any scroll moves");
        assert_eq!(wheel_clicks(-50, None), 1);
        assert_eq!(wheel_clicks(120, None), 2);
        assert_eq!(wheel_clicks(-300, None), 5);
    }

    #[test]
    fn a_long_scroll_stays_within_a_page_of_a_browser() {
        for click in [CHROMIUM_CLICK, FIREFOX_CLICK] {
            assert_eq!(wheel_clicks(0, Some(click)), 0);
            assert_eq!(wheel_clicks(-10, Some(click)), 1);
            for page in [250.0, 513.0, 681.0, 893.0, 1600.0] {
                let clicks = wheel_clicks((page * OF_A_PAGE) as i32, Some(click));
                let scrolled = f64::from(clicks) * click / page;
                assert!((0.45..0.97).contains(&scrolled), "{page}: {scrolled}");
            }
        }
    }

    #[test]
    fn a_long_scroll_stays_within_a_page_of_gtk() {
        for page in [200.0, 400.0, 900.0, 1600.0, 2800.0] {
            let clicks = f64::from(wheel_clicks((page * OF_A_PAGE) as i32, None));
            let scrolled = clicks * f64::powf(page, 2.0 / 3.0) / page;
            assert!((0.5..0.85).contains(&scrolled), "{page}: {scrolled}");
        }
    }
}
