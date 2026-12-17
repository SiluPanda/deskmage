//! Synthetic input on X11 through the XTEST extension.
//!
//! Keys are found in the server's keyboard map by keysym (shifted keysyms
//! with Shift around them). A character no key produces (`€` on a US
//! map) is typed by mapping it onto a spare keycode for the one press,
//! then mapping that keycode back to nothing, as xdotool does. The map is
//! read again when the server says it changed. While a layout other than
//! the first is active (an XKB group), the map's character columns are
//! not that layout's, so every character goes through the spare keycode:
//! what is typed is what was meant, whatever the layout.
//!
//! X11 delivers keys to the focused window. Keys for a process go out
//! only while that process owns the active window (`_NET_ACTIVE_WINDOW`'s
//! `_NET_WM_PID`); otherwise they are refused, never typed elsewhere
//! ([`super::keys_allowed`]).

use std::sync::Mutex;

use opendive_core::action::MouseButton;
use opendive_core::geometry::Point;
use opendive_core::keys::{Key, Modifiers};
use opendive_core::platform::{
    KeyDest, MouseEvent, MouseEventKind, PlatformError, PlatformInput, PlatformResult,
    RawEventHandler, StreamHandle,
};
use x11rb::connection::Connection as _;
use x11rb::protocol::xkb::ConnectionExt as _;
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use crate::keys::{char_keysym, key_keysym, keysym, wheel_clicks};

/// The keycode producing `keysym` in a keyboard map (`per` keysyms a
/// keycode, from `min`), and whether Shift is needed. Unshifted wins.
pub fn keycode_for(map: &[u32], per: u8, min: u8, sym: u32) -> Option<(u8, bool)> {
    let per = usize::from(per.max(1));
    for (col, shift) in [(0, false), (1, true)] {
        for (i, syms) in map.chunks(per).enumerate() {
            if syms.get(col) == Some(&sym) {
                return u8::try_from(usize::from(min) + i).ok().map(|k| (k, shift));
            }
        }
    }
    None
}

/// A keycode with no keysyms at all, to borrow for unmapped characters
/// (the highest, which no layout uses).
pub fn spare_keycode(map: &[u32], per: u8, min: u8) -> Option<u8> {
    let per = usize::from(per.max(1));
    map.chunks(per)
        .enumerate()
        .rev()
        .find(|(_, syms)| syms.iter().all(|s| *s == 0))
        .and_then(|(i, _)| u8::try_from(usize::from(min) + i).ok())
}

/// The X11 button of a mouse button.
pub fn button(b: MouseButton) -> u8 {
    match b {
        MouseButton::Left => 1,
        MouseButton::Middle => 2,
        MouseButton::Right => 3,
    }
}

/// Wheel buttons for a scroll (`dy > 0` down, `dx > 0` right), with how
/// many clicks each.
pub fn wheel(dx: i32, dy: i32) -> Vec<(u8, u32)> {
    let mut v = Vec::new();
    if dy != 0 {
        v.push((if dy > 0 { 5 } else { 4 }, wheel_clicks(dy)));
    }
    if dx != 0 {
        v.push((if dx > 0 { 7 } else { 6 }, wheel_clicks(dx)));
    }
    v
}

fn x_err(e: impl std::fmt::Display) -> PlatformError {
    PlatformError::Backend(format!("X11: {e}"))
}

/// A character keysym, whose key depends on the layout (function keys and
/// modifiers, `0xff00..=0xffff`, are the same in every layout).
pub fn is_char_keysym(sym: u32) -> bool {
    !(0xff00..=0xffff).contains(&sym)
}

struct X11 {
    conn: RustConnection,
    root: xproto::Window,
    min: u8,
    per: u8,
    map: Vec<u32>,
    spare: Option<u8>,
    xkb: bool,
}

impl X11 {
    fn connect() -> PlatformResult<X11> {
        let (conn, screen) = x11rb::connect(None)
            .map_err(|e| PlatformError::Unsupported(format!("no X11 display: {e}")))?;
        X11::over(conn, screen)
    }

    fn over(conn: RustConnection, screen: usize) -> PlatformResult<X11> {
        conn.xtest_get_version(2, 2)
            .map_err(x_err)?
            .reply()
            .map_err(|_| {
                PlatformError::Unsupported("the X server has no XTEST extension".into())
            })?;
        let xkb = conn
            .xkb_use_extension(1, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.supported);
        let root = conn.setup().roots[screen].root;
        let mut x = X11 {
            conn,
            root,
            min: 0,
            per: 1,
            map: Vec::new(),
            spare: None,
            xkb,
        };
        x.reload()?;
        Ok(x)
    }

    fn reload(&mut self) -> PlatformResult<()> {
        let (min, max) = (self.conn.setup().min_keycode, self.conn.setup().max_keycode);
        let reply = self
            .conn
            .get_keyboard_mapping(min, max - min + 1)
            .map_err(x_err)?
            .reply()
            .map_err(x_err)?;
        self.min = min;
        self.per = reply.keysyms_per_keycode;
        self.spare = spare_keycode(&reply.keysyms, reply.keysyms_per_keycode, min);
        self.map = reply.keysyms;
        Ok(())
    }

    /// Read the keyboard map again if the server says it changed.
    fn refresh(&mut self) -> PlatformResult<()> {
        let mut changed = false;
        while let Some(e) = self.conn.poll_for_event().map_err(x_err)? {
            if let x11rb::protocol::Event::MappingNotify(m) = e
                && m.request == xproto::Mapping::KEYBOARD
            {
                changed = true;
            }
        }
        if changed {
            self.reload()?;
        }
        Ok(())
    }

    /// The active layout (XKB group); 0, the first, without XKB.
    fn group(&self) -> u8 {
        if !self.xkb {
            return 0;
        }
        self.conn
            .xkb_get_state(x11rb::protocol::xkb::ID::USE_CORE_KBD.into())
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or(0, |r| u8::from(r.group))
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> PlatformResult<()> {
        self.conn
            .xtest_fake_input(kind, detail, x11rb::CURRENT_TIME, self.root, x, y, 0)
            .map_err(x_err)?;
        Ok(())
    }

    /// A round trip: everything sent so far has been handled.
    fn sync(&self) -> PlatformResult<()> {
        self.conn
            .get_input_focus()
            .map_err(x_err)?
            .reply()
            .map(drop)
            .map_err(x_err)
    }

    /// The key for `sym` in layout `group`: the map's columns are the
    /// first layout's, so characters in another have no key there.
    fn keycode(&self, sym: u32, group: u8) -> Option<(u8, bool)> {
        if group != 0 && is_char_keysym(sym) {
            return None;
        }
        keycode_for(&self.map, self.per, self.min, sym)
    }

    fn remap_spare(&self, sym: u32) -> PlatformResult<u8> {
        let spare = self.spare.ok_or_else(|| {
            PlatformError::Unsupported(format!(
                "the keyboard map has no key for keysym {sym:#x} and no spare key to borrow"
            ))
        })?;
        let syms = vec![sym; usize::from(self.per)];
        self.conn
            .change_keyboard_mapping(1, spare, self.per, &syms)
            .map_err(x_err)?;
        self.sync()?;
        Ok(spare)
    }

    fn unmap_spare(&self, spare: u8) -> PlatformResult<()> {
        let syms = vec![0u32; usize::from(self.per)];
        self.conn
            .change_keyboard_mapping(1, spare, self.per, &syms)
            .map_err(x_err)?;
        self.sync()
    }

    /// Press or release the key for `sym` in layout `group` (sent with
    /// the next round trip).
    fn key(&self, sym: u32, down: bool, group: u8) -> PlatformResult<()> {
        let kind = if down {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        match self.keycode(sym, group) {
            Some((kc, shift)) => {
                let shift_kc = if shift {
                    self.keycode(keysym::SHIFT_L, group).map(|s| s.0)
                } else {
                    None
                };
                if down {
                    if let Some(s) = shift_kc {
                        self.fake(xproto::KEY_PRESS_EVENT, s, 0, 0)?;
                    }
                    self.fake(kind, kc, 0, 0)?;
                } else {
                    self.fake(kind, kc, 0, 0)?;
                    if let Some(s) = shift_kc {
                        self.fake(xproto::KEY_RELEASE_EVENT, s, 0, 0)?;
                    }
                }
                Ok(())
            }
            None if down => {
                // Pressed now, released (and unmapped) by the matching up.
                let spare = self.remap_spare(sym)?;
                self.fake(kind, spare, 0, 0)
            }
            None => match self.spare {
                Some(spare) => {
                    self.fake(kind, spare, 0, 0)?;
                    self.sync()?;
                    self.unmap_spare(spare)
                }
                None => Ok(()),
            },
        }
    }

    fn type_char(&self, c: char, group: u8) -> PlatformResult<()> {
        let sym = char_keysym(c);
        self.key(sym, true, group)?;
        self.key(sym, false, group)
    }

    fn atom(&self, name: &str) -> PlatformResult<u32> {
        Ok(self
            .conn
            .intern_atom(false, name.as_bytes())
            .map_err(x_err)?
            .reply()
            .map_err(x_err)?
            .atom)
    }

    /// The process owning the active window (EWMH).
    fn active_pid(&self) -> PlatformResult<Option<i32>> {
        let active = self.atom("_NET_ACTIVE_WINDOW")?;
        let pid = self.atom("_NET_WM_PID")?;
        let window = self
            .conn
            .get_property(false, self.root, active, AtomEnum::WINDOW, 0, 1)
            .map_err(x_err)?
            .reply()
            .map_err(x_err)?
            .value32()
            .and_then(|mut v| v.next());
        let Some(window) = window.filter(|w| *w != 0) else {
            return Ok(None);
        };
        Ok(self
            .conn
            .get_property(false, window, pid, AtomEnum::CARDINAL, 0, 1)
            .map_err(x_err)?
            .reply()
            .map_err(x_err)?
            .value32()
            .and_then(|mut v| v.next())
            .and_then(|p| i32::try_from(p).ok()))
    }

    fn pointer(&self) -> PlatformResult<Point> {
        let r = self
            .conn
            .query_pointer(self.root)
            .map_err(x_err)?
            .reply()
            .map_err(x_err)?;
        Ok(Point::new(f64::from(r.root_x), f64::from(r.root_y)))
    }
}

fn coord(v: f64) -> i16 {
    v.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

/// Synthetic keyboard and pointer input on an X11 display.
pub struct X11Input {
    x: Mutex<X11>,
    /// Only ever this process (tests, "work in this app").
    scope: Option<i32>,
}

impl std::fmt::Debug for X11Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("X11Input")
            .field("scope", &self.scope)
            .finish()
    }
}

impl X11Input {
    pub fn new(scope: Option<i32>) -> PlatformResult<Self> {
        Ok(X11Input {
            x: Mutex::new(X11::connect()?),
            scope,
        })
    }

    /// Over a connection already made (tests: the fake display).
    pub fn over(conn: RustConnection, screen: usize, scope: Option<i32>) -> PlatformResult<Self> {
        Ok(X11Input {
            x: Mutex::new(X11::over(conn, screen)?),
            scope,
        })
    }

    fn x(&self) -> std::sync::MutexGuard<'_, X11> {
        self.x.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn check_keys(&self, x: &X11, dest: KeyDest) -> PlatformResult<()> {
        super::keys_allowed(dest, self.scope, || x.active_pid())
    }

    fn modifiers(&self, x: &X11, mods: Modifiers, down: bool) -> PlatformResult<()> {
        for sym in super::modifier_keysyms(mods, down) {
            x.key(sym, down, 0)?;
        }
        Ok(())
    }
}

impl PlatformInput for X11Input {
    fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
        let mut x = self.x();
        self.check_keys(&x, dest)?;
        let sym = key_keysym(key)
            .ok_or_else(|| PlatformError::unsupported(format!("{key:?} has no X11 key")))?;
        x.refresh()?;
        let group = x.group();
        x.key(sym, down, group)?;
        x.sync()
    }

    fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
        let mut x = self.x();
        self.check_keys(&x, dest)?;
        x.refresh()?;
        let group = x.group();
        for c in text.chars() {
            x.type_char(c, group)?;
        }
        x.sync()
    }

    fn post_mouse(&self, ev: MouseEvent) -> PlatformResult<()> {
        super::pointer_allowed(self.scope)?;
        let x = self.x();
        let (px, py) = (coord(ev.at.x), coord(ev.at.y));
        x.fake(xproto::MOTION_NOTIFY_EVENT, 0, px, py)?;
        match ev.kind {
            MouseEventKind::Move | MouseEventKind::Drag(_) => {}
            MouseEventKind::Down(b) => {
                self.modifiers(&x, ev.modifiers, true)?;
                x.fake(xproto::BUTTON_PRESS_EVENT, button(b), px, py)?;
            }
            MouseEventKind::Up(b) => {
                x.fake(xproto::BUTTON_RELEASE_EVENT, button(b), px, py)?;
                self.modifiers(&x, ev.modifiers, false)?;
            }
        }
        x.sync()
    }

    fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()> {
        super::pointer_allowed(self.scope)?;
        let x = self.x();
        let (px, py) = (coord(at.x), coord(at.y));
        x.fake(xproto::MOTION_NOTIFY_EVENT, 0, px, py)?;
        for (b, clicks) in wheel(dx, dy) {
            for _ in 0..clicks.min(100) {
                x.fake(xproto::BUTTON_PRESS_EVENT, b, px, py)?;
                x.fake(xproto::BUTTON_RELEASE_EVENT, b, px, py)?;
            }
        }
        x.sync()
    }

    fn cursor_position(&self) -> PlatformResult<Point> {
        self.x().pointer()
    }

    fn watch_physical_input(&self, handler: RawEventHandler) -> PlatformResult<StreamHandle> {
        super::watch::watch_x11(handler)
    }
}

#[cfg(test)]
mod tests {
    use opendive_core::keys::{Modifier, NamedKey};

    use super::*;
    use crate::x11fake::{FakeX, ROOT, State};

    /// A US layout on the fake display.
    fn display(group: u8) -> (FakeX, X11Input) {
        let mut st = State::default();
        st.group = group;
        st.map_key(9, [0xff1b, 0]);
        st.map_key(10, ['1' as u32, '!' as u32]);
        st.map_key(36, [0xff0d, 0]);
        st.map_key(37, [0xffe3, 0]);
        st.map_key(38, ['a' as u32, 'A' as u32]);
        st.map_key(50, [0xffe1, 0]);
        st.set_prop(ROOT, "_NET_ACTIVE_WINDOW", 33, vec![0x50_0001]);
        st.set_prop(0x50_0001, "_NET_WM_PID", 6, vec![4242]);
        let (fake, conn) = FakeX::start(st);
        let input = X11Input::over(conn, 0, None).unwrap();
        fake.take_log();
        (fake, input)
    }

    #[test]
    fn text_is_typed_with_shift_and_a_borrowed_key_for_the_rest() {
        let (fake, input) = display(0);
        input.post_text("aA!€\n", KeyDest::Hid).unwrap();
        assert_eq!(
            fake.take_log(),
            [
                "KeyPress 38",
                "KeyRelease 38",
                "KeyPress 50",
                "KeyPress 38",
                "KeyRelease 38",
                "KeyRelease 50",
                "KeyPress 50",
                "KeyPress 10",
                "KeyRelease 10",
                "KeyRelease 50",
                "ChangeKeyboardMapping 255 0x10020ac",
                "KeyPress 255",
                "KeyRelease 255",
                "ChangeKeyboardMapping 255 0x0",
                "KeyPress 36",
                "KeyRelease 36",
            ]
        );
    }

    #[test]
    fn in_another_layout_characters_use_the_borrowed_key_and_named_keys_do_not() {
        let (fake, input) = display(1);
        input.post_text("a", KeyDest::Hid).unwrap();
        input
            .post_key(Key::Named(NamedKey::Return), true, KeyDest::Hid)
            .unwrap();
        assert_eq!(
            fake.take_log(),
            [
                "ChangeKeyboardMapping 255 0x61",
                "KeyPress 255",
                "KeyRelease 255",
                "ChangeKeyboardMapping 255 0x0",
                "KeyPress 36",
            ]
        );
    }

    #[test]
    fn a_changed_keyboard_map_is_read_again() {
        let (fake, input) = display(0);
        // The layout moves `a` to keycode 40.
        {
            let mut st = fake.state.lock().unwrap();
            st.map_key(38, [0, 0]);
            st.map_key(40, ['a' as u32, 'A' as u32]);
        }
        fake.mapping_changed();
        input.post_text("a", KeyDest::Hid).unwrap();
        assert_eq!(fake.take_log(), ["KeyPress 40", "KeyRelease 40"]);
    }

    #[test]
    fn keys_for_a_process_go_only_while_it_owns_the_active_window() {
        let (fake, input) = display(0);
        let esc = Key::Named(NamedKey::Escape);
        input.post_key(esc, true, KeyDest::Pid(4242)).unwrap();
        assert!(matches!(
            input.post_key(esc, false, KeyDest::Pid(1)),
            Err(PlatformError::Unsupported(_))
        ));
        assert!(input.post_text("a", KeyDest::Pid(1)).is_err());
        assert_eq!(fake.take_log(), ["KeyPress 9"]);
        // A scoped backend types only into its app, and never clicks.
        let (fake, conn) = FakeX::start({
            let mut st = State::default();
            st.map_key(38, ['a' as u32, 'A' as u32]);
            st.set_prop(ROOT, "_NET_ACTIVE_WINDOW", 33, vec![0x50_0001]);
            st.set_prop(0x50_0001, "_NET_WM_PID", 6, vec![4242]);
            st
        });
        let scoped = X11Input::over(conn, 0, Some(4243)).unwrap();
        assert!(scoped.post_text("a", KeyDest::Hid).is_err());
        assert!(scoped.post_scroll(Point::new(1.0, 1.0), 0, 50).is_err());
        assert!(!fake.take_log().iter().any(|l| l.starts_with("Key")));
    }

    #[test]
    fn clicks_move_first_and_wrap_their_modifiers() {
        let (fake, input) = display(0);
        let mods = Modifiers::NONE.with(Modifier::Control);
        let at = Point::new(100.4, 200.6);
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            input
                .post_mouse(MouseEvent {
                    kind,
                    at,
                    click_count: 1,
                    modifiers: mods,
                })
                .unwrap();
        }
        input.post_scroll(Point::new(10.0, 10.0), 0, 120).unwrap();
        assert_eq!(
            fake.take_log(),
            [
                "Motion 100 201",
                "KeyPress 37",
                "ButtonPress 1",
                "Motion 100 201",
                "ButtonRelease 1",
                "KeyRelease 37",
                "Motion 10 10",
                "ButtonPress 5",
                "ButtonRelease 5",
                "ButtonPress 5",
                "ButtonRelease 5",
            ]
        );
        assert_eq!(input.cursor_position().unwrap(), Point::new(10.0, 10.0));
    }

    /// A US map, 2 keysyms a keycode from 8: Escape at 9, `1`/`!` at 10,
    /// `a`/`A` at 38, Shift_L at 50, and an empty keycode at 255.
    fn us_map() -> (Vec<u32>, u8, u8) {
        let mut map = vec![0u32; (255 - 8 + 1) * 2];
        let mut set = |kc: usize, a: u32, b: u32| {
            map[(kc - 8) * 2] = a;
            map[(kc - 8) * 2 + 1] = b;
        };
        set(9, 0xff1b, 0);
        set(10, '1' as u32, '!' as u32);
        set(38, 'a' as u32, 'A' as u32);
        set(50, 0xffe1, 0);
        for kc in 51..255 {
            set(kc, 0x1000 + kc as u32, 0);
        }
        (map, 2, 8)
    }

    #[test]
    fn keysyms_are_found_unshifted_first_then_with_shift() {
        let (map, per, min) = us_map();
        assert_eq!(keycode_for(&map, per, min, 0xff1b), Some((9, false)));
        assert_eq!(keycode_for(&map, per, min, 'a' as u32), Some((38, false)));
        assert_eq!(keycode_for(&map, per, min, 'A' as u32), Some((38, true)));
        assert_eq!(keycode_for(&map, per, min, '!' as u32), Some((10, true)));
        assert_eq!(keycode_for(&map, per, min, char_keysym('€')), None);
        assert!(is_char_keysym('a' as u32) && is_char_keysym(char_keysym('€')));
        assert!(!is_char_keysym(keysym::RETURN) && !is_char_keysym(keysym::SHIFT_L));
    }

    #[test]
    fn the_spare_keycode_is_one_no_layout_uses() {
        let (map, per, min) = us_map();
        assert_eq!(spare_keycode(&map, per, min), Some(255));
        let full: Vec<u32> = (1..=10).collect();
        assert_eq!(spare_keycode(&full, 2, 8), None);
    }

    #[test]
    fn buttons_and_wheels_are_x11s() {
        assert_eq!(button(MouseButton::Left), 1);
        assert_eq!(button(MouseButton::Middle), 2);
        assert_eq!(button(MouseButton::Right), 3);
        assert_eq!(wheel(0, 120), [(5, 2)]);
        assert_eq!(wheel(0, -50), [(4, 1)]);
        assert_eq!(wheel(-10, 0), [(6, 1)]);
        assert_eq!(wheel(100, -100), [(4, 2), (7, 2)]);
        assert!(wheel(0, 0).is_empty());
        assert_eq!(coord(70000.0), i16::MAX);
        assert_eq!(coord(-3.6), -4);
    }
}
