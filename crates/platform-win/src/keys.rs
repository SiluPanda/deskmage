//! Keys on Windows: virtual-key codes (what `SendInput` presses and the
//! low-level keyboard hook reports) and UTF-16 units (what text is typed
//! as, layout-independently).
//!
//! The modifier deskmage calls Command is the Windows key here; Fn never
//! reaches the OS. Letters and digits have the same virtual-key codes in
//! every layout (their ASCII capitals); anything else is looked up in the
//! foreground window's layout, or typed as a Unicode character.

use std::time::{Duration, Instant};

use deskmage_core::keys::{Key, Modifier, NamedKey};
use deskmage_core::platform::{KeyDest, PlatformError, PlatformResult};

/// Virtual-key codes (`winuser.h`) this backend names.
pub mod vk {
    pub const BACK: u16 = 0x08;
    pub const TAB: u16 = 0x09;
    pub const RETURN: u16 = 0x0D;
    pub const SHIFT: u16 = 0x10;
    pub const CONTROL: u16 = 0x11;
    pub const MENU: u16 = 0x12;
    pub const ESCAPE: u16 = 0x1B;
    pub const SPACE: u16 = 0x20;
    pub const PRIOR: u16 = 0x21;
    pub const NEXT: u16 = 0x22;
    pub const END: u16 = 0x23;
    pub const HOME: u16 = 0x24;
    pub const LEFT: u16 = 0x25;
    pub const UP: u16 = 0x26;
    pub const RIGHT: u16 = 0x27;
    pub const DOWN: u16 = 0x28;
    pub const INSERT: u16 = 0x2D;
    pub const DELETE: u16 = 0x2E;
    pub const LWIN: u16 = 0x5B;
    pub const RWIN: u16 = 0x5C;
    pub const APPS: u16 = 0x5D;
    pub const DIVIDE: u16 = 0x6F;
    pub const F1: u16 = 0x70;
    pub const F24: u16 = 0x87;
    pub const NUMLOCK: u16 = 0x90;
    pub const LSHIFT: u16 = 0xA0;
    pub const RSHIFT: u16 = 0xA1;
    pub const LCONTROL: u16 = 0xA2;
    pub const RCONTROL: u16 = 0xA3;
    pub const LMENU: u16 = 0xA4;
    pub const RMENU: u16 = 0xA5;
}

/// The virtual key of a named key or modifier (`None`: a character, which
/// is looked up in the layout, or Fn and F25+, which Windows lacks).
pub fn key_vk(key: Key) -> Option<u16> {
    Some(match key {
        // A code the hook reported without a name of its own.
        Key::Char(c @ '\u{E000}'..='\u{E0FF}') => (c as u32 - 0xE000) as u16,
        Key::Char(c) => return ascii_vk(c),
        Key::Named(n) => match n {
            NamedKey::Return => vk::RETURN,
            NamedKey::Tab => vk::TAB,
            NamedKey::Space => vk::SPACE,
            NamedKey::Escape => vk::ESCAPE,
            // The Mac "delete" is backspace; forward delete is Delete.
            NamedKey::Delete => vk::BACK,
            NamedKey::ForwardDelete => vk::DELETE,
            NamedKey::Up => vk::UP,
            NamedKey::Down => vk::DOWN,
            NamedKey::Left => vk::LEFT,
            NamedKey::Right => vk::RIGHT,
            NamedKey::Home => vk::HOME,
            NamedKey::End => vk::END,
            NamedKey::PageUp => vk::PRIOR,
            NamedKey::PageDown => vk::NEXT,
            NamedKey::F(n @ 1..=24) => vk::F1 + u16::from(n - 1),
            NamedKey::F(_) => return None,
        },
        Key::Modifier(m) => match m {
            Modifier::Command => vk::LWIN,
            Modifier::Control => vk::LCONTROL,
            Modifier::Alt => vk::LMENU,
            Modifier::Shift => vk::LSHIFT,
            Modifier::Function => return None,
        },
    })
}

/// Letters and digits: their virtual key in every layout.
pub fn ascii_vk(c: char) -> Option<u16> {
    match c {
        'a'..='z' => Some(c.to_ascii_uppercase() as u16),
        'A'..='Z' | '0'..='9' => Some(c as u16),
        _ => None,
    }
}

/// Keys whose scan codes carry the E0 prefix: `SendInput` must say so, or
/// the arrows arrive as the number pad's.
pub fn is_extended(vk: u16) -> bool {
    matches!(
        vk,
        vk::PRIOR
            ..=vk::DOWN
                | vk::INSERT
                | vk::DELETE
                | vk::LWIN
                | vk::RWIN
                | vk::APPS
                | vk::DIVIDE
                | vk::NUMLOCK
                | vk::RCONTROL
                | vk::RMENU
    )
}

/// What one piece of typed text is sent as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextUnit {
    /// A key the text means (Return for a line break, Tab, Backspace):
    /// apps act on these, not on the characters.
    Key(u16),
    /// A UTF-16 code unit (`KEYEVENTF_UNICODE`): any character in any
    /// layout. Outside the Basic Multilingual Plane, a surrogate pair.
    Unicode(u16),
}

/// The units that type `text`. A CR LF pair is one Return.
pub fn text_units(text: &str) -> Vec<TextUnit> {
    let mut out = Vec::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(TextUnit::Key(vk::RETURN));
            }
            '\n' => out.push(TextUnit::Key(vk::RETURN)),
            '\t' => out.push(TextUnit::Key(vk::TAB)),
            '\u{8}' => out.push(TextUnit::Key(vk::BACK)),
            c => {
                let mut buf = [0u16; 2];
                out.extend(
                    c.encode_utf16(&mut buf)
                        .iter()
                        .map(|u| TextUnit::Unicode(*u)),
                );
            }
        }
    }
    out
}

/// Is a window of this class a text box that comes to its keys late? The one
/// of Windows 11's Notepad puts each key aside at first. Some milliseconds
/// later it asks Windows which letter was typed, and whether Ctrl and Shift
/// are down, and is told what is so by then. Of letters that are typed at
/// once, all but the first few come out as the last one, and a quick Ctrl+A
/// types an “a”. Text that the box puts in itself is right.
pub fn comes_late(class: &str) -> bool {
    class == "RichEditD2DPT"
}

/// How long such a box gets for a key. It took 6 ms on a slow computer.
pub const COMES_WITHIN: Duration = Duration::from_millis(50);

/// By when such a box has come to the last key it got.
#[derive(Clone, Copy, Debug, Default)]
pub struct Late(Option<Instant>);

impl Late {
    /// `key` goes down now (`None`: a letter is typed), unless the box has
    /// yet to come to the one before.
    pub fn press(&mut self, key: Option<Key>, now: Instant) -> PlatformResult<()> {
        if self.0.is_some_and(|by| now < by) {
            return Err(PlatformError::Behind);
        }
        // It asks for a modifier only with the key that it is held for.
        if !matches!(key, Some(Key::Modifier(_))) {
            self.0 = Some(now + COMES_WITHIN);
        }
        Ok(())
    }

    pub fn by(&self) -> Option<Instant> {
        self.0
    }
}

/// `text` with CR LF at the end of each line. An edit window shows a text
/// with other line ends as one line; the rest takes these too.
pub fn with_line_ends(text: &str) -> String {
    let lines = text.replace("\r\n", "\n").replace('\r', "\n");
    lines.replace('\n', "\r\n")
}

/// `text` as an edit window takes it, with NUL at the end of the whole.
pub fn edit_text(text: &str) -> Vec<u16> {
    let whole = with_line_ends(text).replace('\0', "");
    whole.encode_utf16().chain([0]).collect()
}

/// The key a virtual-key code is, for the kill switch (letters and digits
/// as themselves; only Esc and the modifiers matter, and any other key
/// just breaks an Esc pair). Unknown codes are distinct private-use chars.
pub fn vk_key(code: u16) -> Key {
    match code {
        vk::ESCAPE => Key::Named(NamedKey::Escape),
        vk::RETURN => Key::Named(NamedKey::Return),
        vk::TAB => Key::Named(NamedKey::Tab),
        vk::SPACE => Key::Named(NamedKey::Space),
        vk::BACK => Key::Named(NamedKey::Delete),
        vk::DELETE => Key::Named(NamedKey::ForwardDelete),
        vk::UP => Key::Named(NamedKey::Up),
        vk::DOWN => Key::Named(NamedKey::Down),
        vk::LEFT => Key::Named(NamedKey::Left),
        vk::RIGHT => Key::Named(NamedKey::Right),
        vk::HOME => Key::Named(NamedKey::Home),
        vk::END => Key::Named(NamedKey::End),
        vk::PRIOR => Key::Named(NamedKey::PageUp),
        vk::NEXT => Key::Named(NamedKey::PageDown),
        vk::F1..=vk::F24 => Key::Named(NamedKey::F((code - vk::F1 + 1) as u8)),
        vk::SHIFT | vk::LSHIFT | vk::RSHIFT => Key::Modifier(Modifier::Shift),
        vk::CONTROL | vk::LCONTROL | vk::RCONTROL => Key::Modifier(Modifier::Control),
        vk::MENU | vk::LMENU | vk::RMENU => Key::Modifier(Modifier::Alt),
        vk::LWIN | vk::RWIN => Key::Modifier(Modifier::Command),
        0x41..=0x5A => Key::Char((code as u8).to_ascii_lowercase() as char),
        0x30..=0x39 => Key::Char(code as u8 as char),
        _ => Key::Char(char::from_u32(0xE000 + u32::from(code)).unwrap_or('\u{E000}')),
    }
}

/// Keys for `dest` may go out now. `SendInput` types into the foreground
/// window, so a process gets keys only while it owns that window; `Hid`
/// goes to whatever is focused unless the backend is scoped to one
/// process. Nothing is typed into another app.
pub fn keys_allowed(
    dest: KeyDest,
    scope: Option<i32>,
    foreground: impl FnOnce() -> Option<i32>,
) -> PlatformResult<()> {
    let want = match (dest, scope) {
        (KeyDest::Pid(p), _) => p,
        (KeyDest::Hid, Some(s)) => s,
        (KeyDest::Hid, None) => return Ok(()),
    };
    match foreground() {
        Some(p) if p == want => Ok(()),
        _ => Err(PlatformError::Unsupported(format!(
            "Windows sends keys to the foreground window, and process {want} does not own it; \
             deskmage types only into the app it means to"
        ))),
    }
}

/// A key event: a press goes only where [`keys_allowed`] says, but a
/// release always goes out. A key deskmage holds is held for whatever app
/// is in front now, so the kill switch's releases are never refused.
pub fn key_event_allowed(
    down: bool,
    dest: KeyDest,
    scope: Option<i32>,
    foreground: impl FnOnce() -> Option<i32>,
) -> PlatformResult<()> {
    if down {
        keys_allowed(dest, scope, foreground)
    } else {
        Ok(())
    }
}

/// Clicks move the user's pointer: refused in a backend scoped to one app.
pub fn pointer_allowed(scope: Option<i32>) -> PlatformResult<()> {
    match scope {
        Some(pid) => Err(PlatformError::Unsupported(format!(
            "Windows cannot click inside one app (pid {pid}) without moving your pointer"
        ))),
        None => Ok(()),
    }
}

pub const WHEEL_DELTA: f64 = 120.0;

/// So many lines go by for one notch of the wheel (120 units), unless a person
/// has chosen another number in Windows' settings, or a screen at a time.
pub const LINES: u32 = 3;
pub const A_SCREEN: u32 = u32::MAX;

/// What an app takes for a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turns {
    /// A third of 100 pixels.
    Chromium,
    /// A share of what is scrolled.
    Edge,
    /// A line of text, and two of them unless a person has chosen a number.
    Firefox,
    Other,
}

impl Turns {
    /// Those of an app made with `framework` (UI Automation's name for it), whose
    /// program is `exe`.
    pub fn of(framework: &str, exe: &str) -> Self {
        let edge = exe.to_ascii_lowercase().starts_with("msedge");
        match framework {
            "Chrome" if edge => Self::Edge,
            "Chrome" => Self::Chromium,
            "Gecko" => Self::Firefox,
            _ => Self::Other,
        }
    }

    /// Does it matter how high that is which is scrolled?
    pub fn by_its_height(self, lines: u32) -> bool {
        self == Self::Edge || lines == A_SCREEN
    }
}

/// How far one wheel notch scrolls, in pixels, for converting deskmage's pixel
/// scrolls (as on macOS), on a screen of this `scale`, in something that is so
/// `high`, if that is known.
pub fn notch_goes(app: Turns, lines: u32, scale: f64, high: Option<f64>) -> f64 {
    /// About as high as the page in a window.
    const HIGH: f64 = 600.0;
    let high = high.filter(|h| *h > 0.0).unwrap_or(HIGH * scale);
    // Of 0 lines nothing would move, whatever is sent.
    let n = f64::from(if lines == 0 { LINES } else { lines });
    match app {
        _ if lines == A_SCREEN => high,
        Turns::Edge => high * 0.05 * n,
        Turns::Chromium => 100.0 / 3.0 * n * scale,
        Turns::Firefox if lines == LINES => 2.0 * 19.0 * n * scale,
        Turns::Firefox => 19.0 * n * scale,
        Turns::Other => 50.0 / 3.0 * n * scale,
    }
}

/// Wheel units for a scroll of `pixels` (same sign; never zero for a
/// nonzero scroll) where one notch goes so far. Apps that scroll smoothly
/// honour partial notches.
pub fn wheel_units(pixels: i32, notch: f64) -> i32 {
    // (A cast ends at the far ends of an `i32`.)
    let units = (f64::from(pixels) * WHEEL_DELTA / notch.max(1.0)).round() as i32;
    if units == 0 { pixels.signum() } else { units }
}

/// Wheel units for a vertical scroll of `dy` pixels: the wheel turns
/// away from the user (positive) to scroll up, the other way from
/// deskmage's `dy`; at the far end (`i32::MIN`) the sign flips without
/// overflowing.
pub fn vertical_wheel_units(dy: i32, notch: f64) -> i32 {
    wheel_units(dy, notch).saturating_neg()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_keys_and_modifiers_have_their_virtual_keys() {
        assert_eq!(key_vk(Key::Named(NamedKey::Escape)), Some(0x1B));
        // The Mac "delete" is backspace; forward delete is Delete.
        assert_eq!(key_vk(Key::Named(NamedKey::Delete)), Some(vk::BACK));
        assert_eq!(
            key_vk(Key::Named(NamedKey::ForwardDelete)),
            Some(vk::DELETE)
        );
        assert_eq!(key_vk(Key::Named(NamedKey::F(1))), Some(0x70));
        assert_eq!(key_vk(Key::Named(NamedKey::F(24))), Some(0x87));
        assert_eq!(key_vk(Key::Named(NamedKey::F(25))), None);
        assert_eq!(key_vk(Key::Modifier(Modifier::Command)), Some(vk::LWIN));
        assert_eq!(key_vk(Key::Modifier(Modifier::Control)), Some(vk::LCONTROL));
        assert_eq!(key_vk(Key::Modifier(Modifier::Function)), None);
        // Letters and digits are layout-independent; other characters are
        // looked up in the layout.
        assert_eq!(key_vk(Key::Char('t')), Some(0x54));
        assert_eq!(key_vk(Key::Char('T')), Some(0x54));
        assert_eq!(key_vk(Key::Char('7')), Some(0x37));
        assert_eq!(key_vk(Key::Char('/')), None);
        assert_eq!(key_vk(Key::Char('é')), None);
    }

    #[test]
    fn a_box_that_comes_late_gets_its_time_for_each_key() {
        assert!(comes_late("RichEditD2DPT"));
        for class in [
            "Edit",
            "RichEdit20W",
            "RICHEDIT50W",
            "InputSiteWindowClass",
            "",
        ] {
            assert!(!comes_late(class), "{class}");
        }
        let (ctrl, a) = (Key::Modifier(Modifier::Control), Key::Char('a'));
        let start = Instant::now();
        let mut late = Late::default();
        assert_eq!(late.by(), None);
        // The keys of a shortcut go down together.
        assert_eq!(late.press(Some(ctrl), start), Ok(()));
        assert_eq!(late.press(Some(a), start), Ok(()));
        assert_eq!(late.by(), Some(start + COMES_WITHIN));
        // Whatever is next waits until then.
        let early = start + COMES_WITHIN / 2;
        for key in [Some(ctrl), Some(a), None] {
            assert_eq!(late.press(key, early), Err(PlatformError::Behind));
        }
        assert_eq!(late.by(), Some(start + COMES_WITHIN));
        let next = start + COMES_WITHIN;
        assert_eq!(late.press(None, next), Ok(()));
        assert_eq!(late.press(None, next), Err(PlatformError::Behind));
        assert_eq!(late.by(), Some(next + COMES_WITHIN));
    }

    #[test]
    fn an_edit_window_gets_whole_lines() {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
        assert_eq!(edit_text("Milk\nEggs"), wide("Milk\r\nEggs"));
        assert_eq!(edit_text("a\r\nb\rc\n"), wide("a\r\nb\r\nc\r\n"));
        assert_eq!(with_line_ends("a\nb\r\nc"), "a\r\nb\r\nc");
        // Nothing after a NUL would arrive.
        assert_eq!(edit_text("1\0 € 😀"), wide("1 € 😀"));
    }

    #[test]
    fn navigation_keys_are_extended_and_letters_are_not() {
        for k in [
            vk::LEFT,
            vk::UP,
            vk::HOME,
            vk::END,
            vk::PRIOR,
            vk::NEXT,
            vk::DELETE,
        ] {
            assert!(is_extended(k), "{k:#x}");
        }
        assert!(is_extended(vk::RCONTROL) && is_extended(vk::RMENU) && is_extended(vk::LWIN));
        for k in [
            0x41,
            vk::RETURN,
            vk::ESCAPE,
            vk::LSHIFT,
            vk::LCONTROL,
            vk::BACK,
        ] {
            assert!(!is_extended(k), "{k:#x}");
        }
    }

    #[test]
    fn text_is_unicode_units_except_the_keys_it_means() {
        use TextUnit::*;
        assert_eq!(text_units("hé"), [Unicode(0x68), Unicode(0xE9)]);
        assert_eq!(
            text_units("a\r\nb\nc\td"),
            [
                Unicode(0x61),
                Key(vk::RETURN),
                Unicode(0x62),
                Key(vk::RETURN),
                Unicode(0x63),
                Key(vk::TAB),
                Unicode(0x64)
            ]
        );
        // Outside the BMP: a surrogate pair, high then low.
        assert_eq!(text_units("😀"), [Unicode(0xD83D), Unicode(0xDE00)]);
        assert_eq!(text_units("日"), [Unicode(0x65E5)]);
        assert!(text_units("").is_empty());
    }

    #[test]
    fn hook_codes_are_keys_and_round_trip() {
        assert_eq!(vk_key(vk::ESCAPE), Key::Named(NamedKey::Escape));
        for code in [vk::LSHIFT, vk::RSHIFT, vk::SHIFT] {
            assert_eq!(vk_key(code), Key::Modifier(Modifier::Shift));
        }
        assert_eq!(vk_key(vk::RWIN), Key::Modifier(Modifier::Command));
        assert_eq!(vk_key(vk::RMENU), Key::Modifier(Modifier::Alt));
        assert_eq!(vk_key(0x41), Key::Char('a'));
        assert_eq!(vk_key(0x39), Key::Char('9'));
        assert_eq!(vk_key(vk::F1 + 11), Key::Named(NamedKey::F(12)));
        // Unknown codes stay distinct from each other and from Esc, and
        // are pressed as themselves.
        assert_ne!(vk_key(0xBA), vk_key(0xBB));
        assert_ne!(vk_key(0xBA), Key::Named(NamedKey::Escape));
        assert_eq!(key_vk(vk_key(0xBA)), Some(0xBA));
        for key in [
            Key::Named(NamedKey::Return),
            Key::Named(NamedKey::PageDown),
            Key::Named(NamedKey::F(7)),
            Key::Modifier(Modifier::Control),
            Key::Char('q'),
        ] {
            assert_eq!(vk_key(key_vk(key).unwrap()), key, "{key:?}");
        }
    }

    #[test]
    fn keys_go_only_to_the_process_that_owns_the_foreground_window() {
        assert!(keys_allowed(KeyDest::Hid, None, || None).is_ok());
        assert!(keys_allowed(KeyDest::Pid(7), None, || Some(7)).is_ok());
        assert!(keys_allowed(KeyDest::Hid, Some(7), || Some(7)).is_ok());
        for (dest, scope, fg) in [
            (KeyDest::Pid(7), None, Some(8)),
            (KeyDest::Pid(7), None, None),
            (KeyDest::Hid, Some(7), Some(8)),
            (KeyDest::Pid(7), Some(8), Some(8)),
        ] {
            assert!(
                matches!(
                    keys_allowed(dest, scope, || fg),
                    Err(PlatformError::Unsupported(_))
                ),
                "{dest:?} {scope:?} {fg:?}"
            );
        }
        assert!(pointer_allowed(None).is_ok());
        assert!(pointer_allowed(Some(3)).is_err());
    }

    #[test]
    fn a_release_goes_out_whatever_app_is_in_front() {
        // Another app came to the front while deskmage held a modifier:
        // the press would be refused, the release never is.
        assert!(key_event_allowed(true, KeyDest::Pid(7), None, || Some(8)).is_err());
        assert!(key_event_allowed(false, KeyDest::Pid(7), None, || Some(8)).is_ok());
        assert!(key_event_allowed(false, KeyDest::Hid, Some(7), || None).is_ok());
        let mut asked = false;
        assert!(
            key_event_allowed(false, KeyDest::Pid(7), Some(7), || {
                asked = true;
                None
            })
            .is_ok()
        );
        assert!(!asked, "a release does not wait on the foreground window");
        assert!(key_event_allowed(true, KeyDest::Pid(7), None, || Some(7)).is_ok());
    }

    #[test]
    fn scrolls_become_wheel_units_never_zero() {
        let units = |pixels| wheel_units(pixels, 50.0);
        assert_eq!(units(0), 0);
        assert_eq!(units(50), 120);
        assert_eq!(units(-50), -120);
        assert_eq!(units(100), 240);
        assert_eq!(units(1), 2);
        assert_eq!(units(-1), -2);
        assert_eq!(units(25), 60);
        assert_eq!(wheel_units(1, 400.0), 1, "any scroll moves");
        assert!(units(i32::MAX) > 0 && units(i32::MIN) < 0);
    }

    /// A browser goes for a notch twice as far as most apps, and every app
    /// further on a screen where everything is larger. Nobody would see what
    /// a scroll passes over.
    #[test]
    fn a_scroll_goes_as_far_as_it_is_to_in_each_app() {
        for (framework, exe, lines, scale, high, notch) in [
            ("Win32", "notepad.exe", 3, 1.0, None, 50.0),
            ("Win32", "notepad.exe", 3, 1.5, None, 75.0),
            ("Win32", "notepad.exe", 6, 1.0, Some(900.0), 100.0),
            ("Chrome", "chrome.exe", 3, 1.0, None, 100.0),
            ("Chrome", "Code.exe", 1, 1.5, None, 50.0),
            ("Chrome", "msedge.exe", 3, 1.0, Some(900.0), 135.0),
            ("Chrome", "msedgewebview2.exe", 3, 1.5, Some(900.0), 135.0),
            ("Chrome", "MSEDGE.EXE", 3, 1.5, None, 135.0),
            ("Gecko", "firefox.exe", 3, 1.0, None, 114.0),
            ("Gecko", "firefox.exe", 3, 1.25, None, 142.5),
            ("Gecko", "firefox.exe", 5, 1.0, None, 95.0),
            // A screen at a time.
            ("Chrome", "chrome.exe", A_SCREEN, 1.0, Some(900.0), 900.0),
            ("Chrome", "msedge.exe", A_SCREEN, 1.0, Some(900.0), 900.0),
            ("Win32", "notepad.exe", A_SCREEN, 1.5, Some(0.0), 900.0),
            // Nothing at all.
            ("Chrome", "chrome.exe", 0, 1.0, None, 100.0),
        ] {
            let app = Turns::of(framework, exe);
            let goes = notch_goes(app, lines, scale, high);
            assert!((goes - notch).abs() < 1e-9, "{exe}, {lines}: {goes}");
            let notches = f64::from(wheel_units(630, goes)) / WHEEL_DELTA;
            assert!((notches * notch - 630.0).abs() < 8.0, "{notches}");
        }
    }

    #[test]
    fn a_vertical_scroll_turns_the_wheel_the_other_way_even_at_the_far_end() {
        let units = |dy| vertical_wheel_units(dy, 50.0);
        assert_eq!(units(50), -120);
        assert_eq!(units(-50), 120);
        assert_eq!(units(0), 0);
        assert_eq!(units(i32::MIN), i32::MAX);
        assert_eq!(units(i32::MAX), -i32::MAX);
    }
}
