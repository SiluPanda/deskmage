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
//! `_NET_WM_PID`), or holds the keyboard with an open menu; otherwise they
//! are refused, never typed elsewhere ([`super::keys_allowed`]).

use std::sync::Mutex;

use deskmage_core::action::MouseButton;
use deskmage_core::geometry::Point;
use deskmage_core::keys::{Key, Modifiers};
use deskmage_core::platform::{
    KeyDest, MouseEvent, MouseEventKind, PlatformError, PlatformInput, PlatformResult,
    RawEventHandler, StreamHandle, TooltipHere,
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
/// (the highest, which no layout uses), other than those in `taken`.
pub fn spare_keycode(map: &[u32], per: u8, min: u8, taken: &[u8]) -> Option<u8> {
    let per = usize::from(per.max(1));
    map.chunks(per)
        .enumerate()
        .rev()
        .filter(|(_, syms)| syms.iter().all(|s| *s == 0))
        .filter_map(|(i, _)| u8::try_from(usize::from(min) + i).ok())
        .find(|kc| !taken.contains(kc))
}

/// How many keycodes a server's range holds. The core protocol keeps
/// keycodes within 8..=255, so the count fits the request's byte; a server
/// that says otherwise is refused rather than misread.
pub fn keycode_count(min: u8, max: u8) -> PlatformResult<u8> {
    if min < 8 || max < min {
        return Err(PlatformError::Backend(format!(
            "X11: the server's keycodes run from {min} to {max}, outside 8..=255"
        )));
    }
    Ok(max - min + 1)
}

/// A spare keycode lent to a keysym while its key is down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Borrowed {
    sym: u32,
    keycode: u8,
    /// Presses not yet released.
    held: u32,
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
    /// Keys borrowed for keysyms the map lacks, until released. Kept
    /// apart from the map: borrowing changes it, and the server's notice
    /// of that makes it be read again.
    borrowed: Vec<Borrowed>,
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
            borrowed: Vec::new(),
            xkb,
        };
        x.reload()?;
        Ok(x)
    }

    fn reload(&mut self) -> PlatformResult<()> {
        let (min, max) = (self.conn.setup().min_keycode, self.conn.setup().max_keycode);
        let count = keycode_count(min, max)?;
        let reply = self
            .conn
            .get_keyboard_mapping(min, count)
            .map_err(x_err)?
            .reply()
            .map_err(x_err)?;
        self.min = min;
        self.per = reply.keysyms_per_keycode;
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

    /// Lend a spare key to `sym`.
    fn borrow(&mut self, sym: u32) -> PlatformResult<u8> {
        let taken: Vec<u8> = self.borrowed.iter().map(|b| b.keycode).collect();
        let spare = spare_keycode(&self.map, self.per, self.min, &taken).ok_or_else(|| {
            PlatformError::Unsupported(format!(
                "the keyboard map has no key for keysym {sym:#x} and no spare key to borrow"
            ))
        })?;
        let syms = vec![sym; usize::from(self.per)];
        self.conn
            .change_keyboard_mapping(1, spare, self.per, &syms)
            .map_err(x_err)?;
        self.sync()?;
        self.borrowed.push(Borrowed {
            sym,
            keycode: spare,
            held: 1,
        });
        Ok(spare)
    }

    /// Release `sym`'s borrowed key, giving it back once no press of it
    /// is left; false if `sym` has none.
    fn release_borrowed(&mut self, sym: u32) -> PlatformResult<bool> {
        let Some(i) = self.borrowed.iter().position(|b| b.sym == sym) else {
            return Ok(false);
        };
        let b = &mut self.borrowed[i];
        b.held = b.held.saturating_sub(1);
        let (keycode, done) = (b.keycode, b.held == 0);
        self.fake(xproto::KEY_RELEASE_EVENT, keycode, 0, 0)?;
        if done {
            self.borrowed.remove(i);
            self.sync()?;
            let syms = vec![0u32; usize::from(self.per)];
            self.conn
                .change_keyboard_mapping(1, keycode, self.per, &syms)
                .map_err(x_err)?;
            self.sync()?;
        }
        Ok(true)
    }

    /// Press or release the key for `sym` in layout `group` (sent with
    /// the next round trip).
    fn key(&mut self, sym: u32, down: bool, group: u8) -> PlatformResult<()> {
        let kind = if down {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        // A borrowed key first: once lent, the map (read again after the
        // server's notice) shows `sym` on it as if it were the layout's.
        if !down && self.release_borrowed(sym)? {
            return Ok(());
        }
        if down && let Some(b) = self.borrowed.iter_mut().find(|b| b.sym == sym) {
            b.held += 1;
            let keycode = b.keycode;
            return self.fake(kind, keycode, 0, 0);
        }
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
                // Pressed now, released (and given back) by the matching up.
                let spare = self.borrow(sym)?;
                self.fake(kind, spare, 0, 0)
            }
            // Not down: nothing to release.
            None => Ok(()),
        }
    }

    fn type_char(&mut self, c: char, group: u8) -> PlatformResult<()> {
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

    /// Whether process `pid` gets the keys. A menu of its holds the
    /// keyboard for as long as it is open, also once another window was made
    /// the active one.
    fn goes_to(&self, pid: i32) -> PlatformResult<bool> {
        Ok(self.active_pid()? == Some(pid) || (self.has_popup(pid)? && self.keyboard_is_held()?))
    }

    /// Whether `pid` shows a menu, a tooltip or the like.
    fn has_popup(&self, pid: i32) -> PlatformResult<bool> {
        let tree = self.conn.query_tree(self.root).map_err(x_err)?;
        for w in tree.reply().map_err(x_err)?.children.into_iter().rev() {
            // One that went away meanwhile shows nothing.
            let Ok(a) = self.conn.get_window_attributes(w).map_err(x_err)?.reply() else {
                continue;
            };
            if a.override_redirect
                && a.map_state == xproto::MapState::VIEWABLE
                && self.owner(w)? == Some(pid)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether some app keeps the keyboard to itself. X tells it only by
    /// giving it to nobody else; if it is given, it goes back at once.
    fn keyboard_is_held(&self) -> PlatformResult<bool> {
        let mode = xproto::GrabMode::ASYNC;
        let status = self
            .conn
            .grab_keyboard(true, self.root, x11rb::CURRENT_TIME, mode, mode)
            .map_err(x_err)?
            .reply()
            .map_err(x_err)?
            .status;
        if status == xproto::GrabStatus::SUCCESS {
            self.conn
                .ungrab_keyboard(x11rb::CURRENT_TIME)
                .map_err(x_err)?
                .check()
                .map_err(x_err)?;
        }
        Ok(matches!(
            status,
            xproto::GrabStatus::ALREADY_GRABBED | xproto::GrabStatus::FROZEN
        ))
    }

    /// The process owning the active window (EWMH).
    fn active_pid(&self) -> PlatformResult<Option<i32>> {
        let active = self.atom("_NET_ACTIVE_WINDOW")?;
        let window = self
            .conn
            .get_property(false, self.root, active, AtomEnum::WINDOW, 0, 1)
            .map_err(x_err)?
            .reply()
            .map_err(x_err)?
            .value32()
            .and_then(|mut v| v.next());
        match window.filter(|w| *w != 0) {
            Some(window) => self.owner(window),
            None => Ok(None),
        }
    }

    /// The process that says it owns `window`.
    fn owner(&self, window: u32) -> PlatformResult<Option<i32>> {
        let pid = self.atom("_NET_WM_PID")?;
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

    /// What kind of window the pointer is over. A tooltip is one that the
    /// window manager leaves alone. GTK 4 says of all its pop-ups that they
    /// are menus; some toolkits say nothing.
    fn tooltip_here(&self) -> PlatformResult<TooltipHere> {
        let under = self.conn.query_pointer(self.root).map_err(x_err)?;
        let window = under.reply().map_err(x_err)?.child;
        if window == x11rb::NONE {
            return Ok(TooltipHere::No);
        }
        let about = self.conn.get_window_attributes(window).map_err(x_err)?;
        // One that went away meanwhile is not there.
        let Ok(about) = about.reply() else {
            return Ok(TooltipHere::No);
        };
        let ours = i32::try_from(std::process::id()).ok();
        if !about.override_redirect || self.owner(window)? == ours {
            return Ok(TooltipHere::No);
        }
        let kind = self.atom("_NET_WM_WINDOW_TYPE")?;
        let kinds = self
            .conn
            .get_property(false, window, kind, AtomEnum::ATOM, 0, 8)
            .map_err(x_err)?
            .reply()
            .map_err(x_err)?;
        let kinds: Vec<u32> = kinds.value32().map_or(Vec::new(), Iterator::collect);
        let is = |name: &str| Ok::<_, PlatformError>(kinds.contains(&self.atom(name)?));
        Ok(if is("_NET_WM_WINDOW_TYPE_TOOLTIP")? {
            TooltipHere::Yes
        } else if kinds.is_empty() || is("_NET_WM_WINDOW_TYPE_MENU")? {
            TooltipHere::Perhaps
        } else {
            TooltipHere::No
        })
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
        super::keys_allowed(dest, self.scope, |p| x.goes_to(p))
    }

    fn modifiers(&self, x: &mut X11, mods: Modifiers, down: bool) -> PlatformResult<()> {
        for sym in super::modifier_keysyms(mods, down) {
            x.key(sym, down, 0)?;
        }
        Ok(())
    }
}

impl PlatformInput for X11Input {
    fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
        let mut x = self.x();
        super::key_event_allowed(down, dest, self.scope, |p| x.goes_to(p))?;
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
        let mut x = self.x();
        let (px, py) = (coord(ev.at.x), coord(ev.at.y));
        x.fake(xproto::MOTION_NOTIFY_EVENT, 0, px, py)?;
        match ev.kind {
            MouseEventKind::Move | MouseEventKind::Drag(_) => {}
            MouseEventKind::Down(b) => {
                self.modifiers(&mut x, ev.modifiers, true)?;
                x.fake(xproto::BUTTON_PRESS_EVENT, button(b), px, py)?;
            }
            MouseEventKind::Up(b) => {
                x.fake(xproto::BUTTON_RELEASE_EVENT, button(b), px, py)?;
                self.modifiers(&mut x, ev.modifiers, false)?;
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

    fn tooltip_here(&self) -> PlatformResult<TooltipHere> {
        self.x().tooltip_here()
    }

    fn watch_physical_input(&self, handler: RawEventHandler) -> PlatformResult<StreamHandle> {
        super::watch::watch_x11(handler)
    }
}

#[cfg(test)]
mod tests {
    use deskmage_core::input::SafeInput;
    use deskmage_core::keys::{Modifier, NamedKey};

    use super::*;
    use crate::x11fake::{FakeX, MAX_KEYCODE, MIN_KEYCODE, PER, ROOT, State};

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

    /// A key the layout lacks, pressed and released in two calls: in
    /// between, the server's notice of the borrowing makes the map be read
    /// again, and the borrowed key must still be released and given back.
    #[test]
    fn a_borrowed_key_held_across_calls_is_released_and_given_back() {
        let euro = Key::Char('€');
        for group in [0, 1] {
            let (fake, input) = display(group);
            input.post_key(euro, true, KeyDest::Hid).unwrap();
            input.post_key(euro, false, KeyDest::Hid).unwrap();
            assert_eq!(
                fake.take_log(),
                [
                    "ChangeKeyboardMapping 255 0x10020ac",
                    "KeyPress 255",
                    "KeyRelease 255",
                    "ChangeKeyboardMapping 255 0x0",
                ],
                "group {group}"
            );
            // Nothing is left mapped.
            let st = fake.state.lock().unwrap();
            let at = usize::from(255 - MIN_KEYCODE) * usize::from(PER);
            assert_eq!(st.keymap[at..at + usize::from(PER)], [0, 0]);
        }
    }

    /// In another layout every character borrows; with one spare key, the
    /// held one is still released (the map read again has no spare left).
    #[test]
    fn the_last_spare_key_is_released_too() {
        let (fake, input) = display(1);
        {
            let mut st = fake.state.lock().unwrap();
            for kc in MIN_KEYCODE..MAX_KEYCODE {
                let at = usize::from(kc - MIN_KEYCODE) * usize::from(PER);
                if st.keymap[at] == 0 {
                    st.map_key(kc, [0x1000 + u32::from(kc), 0]);
                }
            }
        }
        let a = Key::Char('a');
        let safe = SafeInput::new(std::sync::Arc::new(input));
        safe.key_down(a, KeyDest::Hid).unwrap();
        let report = safe.emergency_release();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(
            fake.take_log(),
            [
                "ChangeKeyboardMapping 255 0x61",
                "KeyPress 255",
                "KeyRelease 255",
                "ChangeKeyboardMapping 255 0x0",
            ]
        );
    }

    /// Two missing keys held at once borrow two keys, each given back by
    /// its own release.
    #[test]
    fn keys_held_together_borrow_keys_of_their_own() {
        let (fake, input) = display(0);
        let (euro, yen) = (Key::Char('€'), Key::Char('¥'));
        input.post_key(euro, true, KeyDest::Hid).unwrap();
        input.post_key(yen, true, KeyDest::Hid).unwrap();
        input.post_key(euro, false, KeyDest::Hid).unwrap();
        input.post_key(yen, false, KeyDest::Hid).unwrap();
        assert_eq!(
            fake.take_log(),
            [
                "ChangeKeyboardMapping 255 0x10020ac",
                "KeyPress 255",
                "ChangeKeyboardMapping 254 0xa5",
                "KeyPress 254",
                "KeyRelease 255",
                "ChangeKeyboardMapping 255 0x0",
                "KeyRelease 254",
                "ChangeKeyboardMapping 254 0x0",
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
            input.post_key(esc, true, KeyDest::Pid(1)),
            Err(PlatformError::Unsupported(_))
        ));
        assert!(input.post_text("a", KeyDest::Pid(1)).is_err());
        // A release types nothing, and a held key must not stick: it always
        // goes out.
        input.post_key(esc, false, KeyDest::Pid(1)).unwrap();
        assert_eq!(fake.take_log(), ["KeyPress 9", "KeyRelease 9"]);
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
    fn a_tooltip_under_the_pointer_is_told_from_windows_and_menus() {
        const ATOM: u32 = 4;
        let (fake, input) = display(0);
        let window = (0x50_0001, 0, 0, 800, 600, true);
        let above = |shown: bool, bare: bool, pid: u32, kinds: &[&str]| {
            let mut st = fake.state.lock().unwrap();
            st.windows = vec![window, (0x60_0003, 252, 326, 323, 31, shown)];
            st.override_redirect = if bare { vec![0x60_0003] } else { Vec::new() };
            st.set_prop(0x60_0003, "_NET_WM_PID", 6, vec![pid]);
            let kinds = kinds
                .iter()
                .map(|k| st.atom(&format!("_NET_WM_WINDOW_TYPE_{k}")))
                .collect();
            st.set_prop(0x60_0003, "_NET_WM_WINDOW_TYPE", ATOM, kinds);
        };
        let at = |x: f64, y: f64| {
            input
                .post_mouse(MouseEvent {
                    kind: MouseEventKind::Move,
                    at: Point::new(x, y),
                    click_count: 1,
                    modifiers: Modifiers::NONE,
                })
                .unwrap();
            input.tooltip_here().unwrap()
        };
        use TooltipHere::{No, Perhaps, Yes};
        for (kinds, want) in [
            (&["TOOLTIP"][..], Yes),
            (&["TOOLTIP", "NORMAL"], Yes),
            (&["MENU"], Perhaps),
            (&[], Perhaps),
            (&["POPUP_MENU"], No),
            (&["COMBO"], No),
        ] {
            above(true, true, 4242, kinds);
            assert_eq!(at(413.0, 342.0), want, "{kinds:?}");
            // Beside it, over the window or over nothing.
            assert_eq!(at(413.0, 304.0), No, "{kinds:?}");
            assert_eq!(at(1000.0, 342.0), No, "{kinds:?}");
        }
        let tooltip = &["TOOLTIP"][..];
        above(false, true, 4242, tooltip);
        assert_eq!(at(413.0, 342.0), No, "it is gone");
        above(true, false, 4242, tooltip);
        assert_eq!(at(413.0, 342.0), No, "it is a window like others");
        above(true, true, std::process::id(), tooltip);
        assert_eq!(at(413.0, 342.0), No, "it is ours");
    }

    /// An app was brought to the front while another one had a menu open:
    /// the menu still gets the keys, and Escape closes it.
    #[test]
    fn an_open_menu_gets_keys_and_a_tooltip_does_not() {
        let (fake, input) = display(0);
        let esc = Key::Named(NamedKey::Escape);
        let press = || input.post_key(esc, true, KeyDest::Pid(4711)).is_ok();
        let set = |shown: bool, held: bool| {
            let mut st = fake.state.lock().unwrap();
            st.windows = vec![(0x60_0003, 300, 90, 274, 418, shown)];
            st.override_redirect = vec![0x60_0003];
            st.set_prop(0x60_0003, "_NET_WM_PID", 6, vec![4711]);
            st.keyboard_held = held;
        };
        set(true, true);
        assert!(press());
        assert_eq!(fake.take_log(), ["KeyPress 9"]);
        // Nothing holds the keyboard: it is a tooltip.
        set(true, false);
        assert!(!press());
        assert_eq!(fake.take_log(), ["GrabKeyboard", "UngrabKeyboard"]);
        // Someone does, but not this app.
        set(false, true);
        assert!(!press());
        assert!(fake.take_log().is_empty());
    }

    /// The kill switch releases a held key after the user has clicked into
    /// another app: the release goes out, and nothing stays down.
    #[test]
    fn a_held_key_is_released_after_the_focus_moves_on() {
        let (fake, input) = display(0);
        let safe = SafeInput::new(std::sync::Arc::new(input));
        let esc = Key::Named(NamedKey::Escape);
        safe.key_down(esc, KeyDest::Pid(4242)).unwrap();
        {
            let mut st = fake.state.lock().unwrap();
            st.set_prop(ROOT, "_NET_ACTIVE_WINDOW", 33, vec![0x50_0002]);
            st.set_prop(0x50_0002, "_NET_WM_PID", 6, vec![999]);
        }
        assert!(safe.key_down(esc, KeyDest::Pid(4242)).is_err());
        let report = safe.emergency_release();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.keys, [esc]);
        assert_eq!(fake.take_log(), ["KeyPress 9", "KeyRelease 9"]);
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
    fn a_keycode_range_outside_the_protocol_is_refused() {
        assert_eq!(keycode_count(8, 255).unwrap(), 248);
        assert_eq!(keycode_count(8, 8).unwrap(), 1);
        for (min, max) in [(0, 255), (0, 7), (9, 8), (255, 8)] {
            assert!(keycode_count(min, max).is_err(), "{min}..={max}");
        }
    }

    #[test]
    fn the_spare_keycode_is_one_no_layout_uses() {
        let (map, per, min) = us_map();
        assert_eq!(spare_keycode(&map, per, min, &[]), Some(255));
        let full: Vec<u32> = (1..=10).collect();
        assert_eq!(spare_keycode(&full, 2, 8, &[]), None);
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
