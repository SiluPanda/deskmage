//! Synthetic input on X11 through the XTEST extension.
//!
//! A letter is typed as a person would: with the key that has it in the
//! layout in use, and with Shift or AltGr held if the layout wants that
//! ([`Layouts::stroke`]). One without a key there (`ü` on a US keyboard, `a`
//! while a Russian layout is on) is put on a spare key, one that has nothing
//! on it. An app gets the number of a key, and looks up what is on it only
//! when it comes to that press. So a spare key keeps its letter until the app
//! has said that it has read everything ([`X11::ask`]); a letter that is
//! taken off at once is lost. When all of them wait for that, the next letter
//! is refused with [`PlatformError::Behind`], for the caller to wait.
//!
//! X11 delivers keys to the focused window. Keys for a process go out
//! only while that process owns the active window (`_NET_ACTIVE_WINDOW`'s
//! `_NET_WM_PID`), or holds the keyboard with an open menu; otherwise they
//! are refused, never typed elsewhere ([`super::keys_allowed`]).

use std::os::fd::AsRawFd as _;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use deskmage_core::action::MouseButton;
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::keys::{Key, Modifiers};
use deskmage_core::platform::{
    KeyDest, MouseEvent, MouseEventKind, PlatformError, PlatformFuture, PlatformInput,
    PlatformResult, RawEventHandler, StreamHandle, TooltipHere, on_a_screen,
};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xkb::{ConnectionExt as _, EventType, ID, MapPart, SelectEventsAux};
use x11rb::protocol::xproto::{
    self, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, ModMask, PropMode,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::capture::{connect_display, x11_displays};
use crate::keys::{char_keysym, key_keysym, wheel_clicks};
use crate::layout::{self, Layouts, Stroke};
use crate::windows::{apps_scale, coord};

/// How long an app has to say that it has read what was typed, while more
/// waits to be typed: GNOME takes one for dead after as long.
const READ_WITHIN: Duration = Duration::from_secs(5);

/// The same, when only the spare keys wait to be emptied.
const EMPTIED_WITHIN: Duration = Duration::from_secs(1);

/// How long one gets that cannot say so.
const READ_UNTOLD: Duration = Duration::from_millis(100);

/// On the root window: the spare keys that were given a letter, each with
/// what it types. A run that ends before some app has read them leaves them
/// there, and the next one knows them by this: those that are still so.
const LENT: &str = "_DESKMAGE_KEYS";

/// What an app says wakes the wait for it, unless a thread that waits for a
/// reply of the server has taken it in. So the wait looks this often.
const LOOK_AGAIN: Duration = Duration::from_millis(20);

/// How long a button is down. Of a double-click whose four events have the
/// same time, down to the millisecond, KDE's Dolphin mostly makes nothing.
/// (2 ms do.)
const PRESS_LASTS: Duration = Duration::from_millis(15);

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

/// A spare key that has a letter for now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Lent {
    keycode: u8,
    /// What it types by itself.
    plain: u32,
}

/// The last press of a spare key in a window that has yet to come to it.
#[derive(Clone, Copy, Debug)]
struct Unread {
    window: xproto::Window,
    keycode: u8,
    /// The last question that was asked before.
    after: u32,
    /// Nobody waits for it any more.
    late: bool,
}

/// A window was asked whether it is alive. When it answers, it has read all
/// that was typed before.
#[derive(Clone, Copy, Debug)]
struct Question {
    window: xproto::Window,
    number: u32,
    /// It does not know the question. By then it has read everything.
    until: Option<Instant>,
}

/// What a spare key gets for `key`: a small letter and its capital, as the
/// layouts do it, or the same with Shift as without.
fn pair(key: Key) -> PlatformResult<[u32; 2]> {
    let one = |mut all: Vec<char>| all.pop().filter(|_| all.is_empty());
    if let Key::Char(c) = key
        && let Some(small) = one(c.to_lowercase().collect())
        && let Some(capital) = one(c.to_uppercase().collect())
    {
        return Ok([char_keysym(small), char_keysym(capital)]);
    }
    Ok([sym_of(key)?; 2])
}

/// `key` in an error.
fn called(key: Key) -> String {
    match key {
        Key::Char(c) => format!("“{c}”"),
        other => format!("{other:?}"),
    }
}

/// How the keyboard is at the moment.
#[derive(Clone, Copy, Debug, Default)]
struct Now {
    /// Which of its layouts is in use.
    layout: usize,
    /// The modifiers that are on, and those of them that stay on by
    /// themselves (Caps Lock).
    held: u16,
    locked: u16,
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
/// many clicks each in an app that goes so far for a `click`.
pub fn wheel(dx: i32, dy: i32, click: Option<f64>) -> Vec<(u8, u32)> {
    let mut v = Vec::new();
    if dy != 0 {
        v.push((if dy > 0 { 5 } else { 4 }, wheel_clicks(dy, click)));
    }
    if dx != 0 {
        v.push((if dx > 0 { 7 } else { 6 }, wheel_clicks(dx, click)));
    }
    v
}

fn x_err(e: impl std::fmt::Display) -> PlatformError {
    PlatformError::Backend(format!("X11: {e}"))
}

struct X11 {
    conn: RustConnection,
    /// Its number, and its root window.
    screen: usize,
    root: xproto::Window,
    xkb: bool,
    layouts: Layouts,
    /// They have changed since they were read.
    changed: bool,
    /// The keys that are down, each with the keysym it was pressed for.
    down: Vec<(u32, Stroke)>,
    /// From the one that was not used for the longest time.
    lent: Vec<Lent>,
    unread: Vec<Unread>,
    /// Those without an answer, and the number of the last one.
    questions: Vec<Question>,
    asked: u32,
    /// How many wait for answers.
    waiting: usize,
}

impl X11 {
    fn connect() -> PlatformResult<X11> {
        let (conn, screen) = connect_display()?;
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
        if xkb {
            // From here on, the server says that the keyboard has changed
            // only to who asks for it in this way.
            let changes = EventType::MAP_NOTIFY | EventType::NEW_KEYBOARD_NOTIFY;
            let keys = MapPart::KEY_TYPES | MapPart::KEY_SYMS | MapPart::MODIFIER_MAP;
            let (core, none) = (ID::USE_CORE_KBD.into(), EventType::from(0u16));
            conn.xkb_select_events(core, none, changes, keys, keys, &SelectEventsAux::new())
                .map_err(x_err)?
                .check()
                .map_err(x_err)?;
        }
        let root = conn.setup().roots[screen].root;
        // No other client of the server counts from here.
        let asked = conn.setup().resource_id_base;
        let mut x = X11 {
            conn,
            screen,
            root,
            xkb,
            layouts: Layouts::default(),
            changed: true,
            down: Vec::new(),
            lent: Vec::new(),
            unread: Vec::new(),
            questions: Vec::new(),
            asked,
            waiting: 0,
        };
        x.lent = x.left_behind()?;
        x.refresh()?;
        Ok(x)
    }

    /// The letters that an earlier run has left on spare keys.
    fn left_behind(&self) -> PlatformResult<Vec<Lent>> {
        let list = self
            .conn
            .get_property(
                false,
                self.root,
                self.atom(LENT)?,
                AtomEnum::CARDINAL,
                0,
                512,
            )
            .map_err(x_err)?
            .reply()
            .map_err(x_err)?;
        let list: Vec<u32> = list.value32().into_iter().flatten().collect();
        let (left, _) = list.as_chunks::<2>();
        let lent = |[keycode, plain]: &[u32; 2]| {
            let keycode = u8::try_from(*keycode).ok()?;
            Some(Lent {
                keycode,
                plain: *plain,
            })
        };
        Ok(left.iter().filter_map(lent).collect())
    }

    /// For the next run, should this one end too early.
    fn write_down(&self) -> PlatformResult<()> {
        let list = self.lent.iter();
        let list: Vec<_> = list.flat_map(|l| [u32::from(l.keycode), l.plain]).collect();
        let (name, kind) = (self.atom(LENT)?, AtomEnum::CARDINAL);
        self.conn
            .change_property32(PropMode::REPLACE, self.root, name, kind, &list)
            .map_err(x_err)?;
        Ok(())
    }

    fn read_layouts(&self) -> PlatformResult<Layouts> {
        if self.xkb
            && let Some(there) = Layouts::of(&self.conn)
        {
            return Ok(there);
        }
        let (min, max) = (self.conn.setup().min_keycode, self.conn.setup().max_keycode);
        let count = keycode_count(min, max)?;
        let map = self.conn.get_keyboard_mapping(min, count);
        let map = map.map_err(x_err)?.reply().map_err(x_err)?;
        Ok(Layouts::plain(min, map.keysyms_per_keycode, &map.keysyms))
    }

    /// Take in what the server has to say.
    fn listen(&mut self) -> PlatformResult<()> {
        while let Some(e) = self.conn.poll_for_event().map_err(x_err)? {
            match e {
                Event::MappingNotify(m) if m.request == xproto::Mapping::KEYBOARD => {
                    self.changed = true;
                }
                Event::XkbMapNotify(_) | Event::XkbNewKeyboardNotify(_) => self.changed = true,
                Event::ClientMessage(m) if m.window == self.root => {
                    let [_, number, ..] = m.data.as_data32();
                    self.answered(|q| q.number == number);
                }
                _ => {}
            }
        }
        let now = Instant::now();
        self.answered(|q| q.until.is_some_and(|t| t <= now));
        Ok(())
    }

    fn answered(&mut self, is: impl Fn(&Question) -> bool) {
        let read = |u: &Unread, q: &Question| u.window == q.window && u.after < q.number;
        let answered = self.questions.extract_if(.., |q| is(q));
        for q in answered {
            self.unread.retain(|u| !read(u, &q));
        }
    }

    /// Read the layouts again if the server says that they changed.
    fn refresh(&mut self) -> PlatformResult<()> {
        self.listen()?;
        if self.changed {
            self.layouts = self.read_layouts()?;
            self.changed = false;
            // Another keyboard may have come, with keys of its own.
            let there = |l: &Lent| self.layouts.plainly(l.keycode) == Some(l.plain);
            self.lent.retain(there);
        }
        Ok(())
    }

    fn now(&self) -> Now {
        let state = self.xkb.then(|| {
            let asked = self.conn.xkb_get_state(ID::USE_CORE_KBD.into()).ok()?;
            asked.reply().ok()
        });
        state.flatten().map_or(Now::default(), |s| Now {
            layout: usize::from(u8::from(s.group)),
            held: s.mods.into(),
            locked: s.locked_mods.into(),
        })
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

    fn press(&self, stroke: &Stroke) -> PlatformResult<()> {
        for key in stroke.with.iter().chain([&stroke.keycode]) {
            self.fake(xproto::KEY_PRESS_EVENT, *key, 0, 0)?;
        }
        Ok(())
    }

    fn release(&self, stroke: &Stroke) -> PlatformResult<()> {
        for key in [&stroke.keycode]
            .into_iter()
            .chain(stroke.with.iter().rev())
        {
            self.fake(xproto::KEY_RELEASE_EVENT, *key, 0, 0)?;
        }
        Ok(())
    }

    /// The key of `layout` for what goes by `syms`: one that is lent, or one
    /// of the layout's own.
    fn key(&self, syms: &[u32], layout: usize, locked: u16, lent: bool) -> Option<Stroke> {
        let is_lent = |k: u8| self.lent.iter().any(|l| l.keycode == k);
        let meant = |k: u8| is_lent(k) == lent;
        let there = |sym: &u32| self.layouts.stroke(layout, *sym, locked, meant);
        syms.iter().find_map(there)
    }

    /// Type `c`, whatever layout is in use and whether Caps Lock is on (sent
    /// with the next round trip).
    fn type_char(&mut self, c: char, now: Now) -> PlatformResult<()> {
        let syms: Vec<u32> = layout::keysyms(c).collect();
        let stroke = match self.key(&syms, now.layout, now.locked, false) {
            Some(own) => own,
            None => self.lend(Key::Char(c), now)?,
        };
        self.press(&stroke)?;
        self.release(&stroke)
    }

    /// Press `key`, until [`Self::up`]. With Control or Alt held it is the one
    /// that a person would press for a shortcut: while a Russian layout is on,
    /// that is still the key with the Latin letter. With Shift as well, GTK 4
    /// does not find the shortcut in this way, but on a spare key it does.
    /// The desktop's own (with Super) are only on the ordinary keys.
    fn down(&mut self, key: Key) -> PlatformResult<()> {
        let name = sym_of(key)?;
        let syms = match key {
            Key::Char(c) => layout::keysyms(c).collect(),
            _ => vec![name],
        };
        // Caps Lock does to a single key what it does to a person's.
        let now = Now {
            locked: 0,
            ..self.now()
        };
        let held = |mods: ModMask| now.held & u16::from(mods) != 0;
        let of_app = held(ModMask::CONTROL | ModMask::M1) && !held(ModMask::SHIFT);
        let others = 0..match of_app || held(ModMask::M4) {
            true => self.layouts.count(),
            false => 0,
        };
        let mut layouts = std::iter::once(now.layout).chain(others);
        let own = layouts.find_map(|l| self.key(&syms, l, 0, false));
        let stroke = match own {
            Some(own) => own,
            None => self.lend(key, now)?,
        };
        self.press(&stroke)?;
        self.down.push((name, stroke));
        Ok(())
    }

    /// Release what was pressed for `key`: that very one, whatever has become
    /// of the layout.
    fn up(&mut self, key: Key) -> PlatformResult<()> {
        let name = sym_of(key)?;
        if let Some(i) = self.down.iter().rposition(|(s, _)| *s == name) {
            self.release(&self.down[i].1)?;
            self.down.remove(i);
        }
        Ok(())
    }

    /// The spare key for a letter that has none: the one that it is on
    /// already, or one with nothing on it, or the one whose letter was not
    /// used for the longest time.
    ///
    /// An app looks up what is on a key when it comes to the press. A letter
    /// that is still to be read stays where it is.
    fn lend(&mut self, key: Key, now: Now) -> PlatformResult<Stroke> {
        let sym = [sym_of(key)?];
        let mut stroke = self.key(&sym, now.layout, now.locked, true);
        if stroke.is_none() {
            let taken = |k: &u8| self.lent.iter().any(|l| l.keycode == *k);
            let free = self.layouts.spare().find(|k| !taken(k));
            let keycode = free.map_or_else(|| self.take_back(key), Ok)?;
            let letters = pair(key)?;
            let plain = letters[0];
            self.lent.push(Lent { keycode, plain });
            self.write_down()?;
            self.put(letters, keycode)?;
            // The server says what is on it now, and what gives which.
            self.refresh()?;
            stroke = self.key(&sym, now.layout, now.locked, true);
        }
        let of = |s: &Stroke| self.lent.iter().position(|l| l.keycode == s.keycode);
        let Some((stroke, i)) = stroke.and_then(|s| of(&s).map(|i| (s, i))) else {
            return Err(PlatformError::Backend(format!(
                "X11: {} has no key, and none would take it",
                called(key)
            )));
        };
        let last = self.lent.remove(i);
        self.lent.push(last);
        let press = Unread {
            window: self.active_window()?.unwrap_or(x11rb::NONE),
            keycode: stroke.keycode,
            after: self.asked,
            late: false,
        };
        let same = |u: &Unread| (u.window, u.keycode) == (press.window, press.keycode);
        self.unread.retain(|u| !same(u));
        self.unread.push(press);
        Ok(stroke)
    }

    fn is_down(&self, l: &Lent) -> bool {
        self.down.iter().any(|(_, s)| s.keycode == l.keycode)
    }

    /// Neither down nor still to be read by some app.
    fn is_done(&self, l: &Lent) -> bool {
        !self.is_down(l) && self.unread.iter().all(|u| u.keycode != l.keycode)
    }

    fn has_done_one(&self) -> bool {
        self.lent.is_empty() || self.lent.iter().any(|l| self.is_done(l))
    }

    /// Take the letter off a spare key, for `key`: there is no other left.
    fn take_back(&mut self, key: Key) -> PlatformResult<u8> {
        if self.lent.iter().all(|l| self.is_down(l)) {
            return Err(PlatformError::Unsupported(format!(
                "the keyboard has no key for {}, and no spare one",
                called(key)
            )));
        }
        let oldest = self.lent.iter().position(|l| self.is_done(l));
        let oldest = oldest.ok_or(PlatformError::Behind)?;
        Ok(self.lent.remove(oldest).keycode)
    }

    /// Put these on a key, without and with Shift, in each layout.
    fn put(&mut self, [plain, shifted]: [u32; 2], keycode: u8) -> PlatformResult<()> {
        self.conn
            .change_keyboard_mapping(1, keycode, 4, &[plain, shifted, plain, shifted])
            .map_err(x_err)?;
        self.changed = true;
        self.sync()
    }

    /// Ask each window that has something to read whether it is alive, as
    /// window managers do to find apps that hang (`_NET_WM_PING`). Toolkits
    /// come to that after the keys before it. Only one that says it knows the
    /// question is asked: xterm takes it for "close".
    fn ask(&mut self) -> PlatformResult<()> {
        let mut windows: Vec<_> = self.unread.iter().map(|u| u.window).collect();
        windows.retain(|w| self.questions.iter().all(|q| q.window != *w));
        if windows.is_empty() {
            return Ok(());
        }
        windows.sort_unstable();
        windows.dedup();
        let (protocols, ping) = (self.atom("WM_PROTOCOLS")?, self.atom("_NET_WM_PING")?);
        for window in windows {
            let knows = self
                .conn
                .get_property(false, window, protocols, AtomEnum::ATOM, 0, 64)
                .map_err(x_err)?
                .reply()
                .is_ok_and(|p| p.value32().is_some_and(|mut v| v.any(|a| a == ping)));
            self.asked = self.asked.wrapping_add(1);
            let number = self.asked;
            if knows {
                let question = [ping, number, window, 0, 0];
                let ask = xproto::ClientMessageEvent::new(32, window, protocols, question);
                self.conn
                    .send_event(false, window, EventMask::NO_EVENT, ask)
                    .map_err(x_err)?;
            }
            let until = (!knows).then(|| Instant::now() + READ_UNTOLD);
            self.questions.push(Question {
                window,
                number,
                until,
            });
        }
        self.sync()
    }

    /// Answers go to the root window, and are heard while someone waits. Most
    /// apps send them to those who hear of its children, Qt to those who hear
    /// of the window itself.
    fn hear_answers(&mut self, waits: bool) -> PlatformResult<()> {
        let before = self.waiting;
        self.waiting = if waits { before + 1 } else { before - 1 };
        let events = match (before, self.waiting) {
            (0, _) => {
                // Nobody heard the answers to older ones.
                self.questions.clear();
                EventMask::SUBSTRUCTURE_NOTIFY | EventMask::STRUCTURE_NOTIFY
            }
            (_, 0) => EventMask::NO_EVENT,
            _ => return Ok(()),
        };
        let events = ChangeWindowAttributesAux::new().event_mask(events);
        self.conn
            .change_window_attributes(self.root, &events)
            .map_err(x_err)?;
        Ok(())
    }

    /// Take the letters off the spare keys that are done with.
    fn empty_spare(&mut self) -> PlatformResult<()> {
        let (go, stay): (Vec<Lent>, Vec<Lent>) = self.lent.iter().partition(|l| self.is_done(l));
        self.lent = stay;
        for l in go {
            self.put([0, 0], l.keycode)?;
        }
        Ok(())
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

    /// The active window (EWMH).
    fn active_window(&self) -> PlatformResult<Option<u32>> {
        let active = self.atom("_NET_ACTIVE_WINDOW")?;
        let window = self
            .conn
            .get_property(false, self.root, active, AtomEnum::WINDOW, 0, 1)
            .map_err(x_err)?
            .reply()
            .map_err(x_err)?
            .value32()
            .and_then(|mut v| v.next());
        Ok(window.filter(|w| *w != x11rb::NONE))
    }

    /// The process owning it.
    fn active_pid(&self) -> PlatformResult<Option<i32>> {
        self.active_window()?.map_or(Ok(None), |w| self.owner(w))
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

/// The keysym that `key` goes by.
fn sym_of(key: Key) -> PlatformResult<u32> {
    let none = || PlatformError::unsupported(format!("{key:?} has no X11 key"));
    key_keysym(key).ok_or_else(none)
}

fn lock(x: &Mutex<X11>) -> MutexGuard<'_, X11> {
    x.lock().unwrap_or_else(|e| e.into_inner())
}

/// Wait until the apps have read `enough` of what was typed with spare keys.
/// The keyboard is free meanwhile: the kill switch lets go of keys at once.
/// False: not within that time.
fn wait_read(
    x: &Mutex<X11>,
    within: Duration,
    enough: impl Fn(&X11) -> bool,
) -> PlatformResult<bool> {
    let end = Instant::now() + within;
    let io = |e: std::io::Error| x_err(e);
    let mut poll = mio::Poll::new().map_err(io)?;
    let mut ready = mio::Events::with_capacity(4);
    let fd = lock(x).conn.stream().as_raw_fd();
    let mut stream = mio::unix::SourceFd(&fd);
    let reads = mio::Interest::READABLE;
    let registered = poll.registry().register(&mut stream, mio::Token(0), reads);
    registered.map_err(io)?;
    lock(x).hear_answers(true)?;
    let mut wait = || {
        loop {
            let next = {
                let mut x = lock(x);
                x.ask()?;
                x.listen()?;
                if enough(&x) {
                    return Ok(true);
                }
                x.questions.iter().filter_map(|q| q.until).min()
            };
            let now = Instant::now();
            if now >= end {
                return Ok(false);
            }
            let until = next.map_or(end, |t| t.min(end));
            let wait = until.saturating_duration_since(now).min(LOOK_AGAIN);
            match poll.poll(&mut ready, Some(wait)) {
                Err(e) if e.kind() != std::io::ErrorKind::Interrupted => return Err(io(e)),
                _ => {}
            }
        }
    };
    let read = wait();
    lock(x).hear_answers(false)?;
    read
}

/// Empty the spare keys, once they are read. Those of an app that does not
/// come to them in time keep their letters, until it does or the next run.
fn give_back(x: &Mutex<X11>) -> PlatformResult<()> {
    let waits = lock(x).unread.iter().any(|u| !u.late);
    if waits && !wait_read(x, EMPTIED_WITHIN, |x| x.unread.is_empty())? {
        lock(x).unread.iter_mut().for_each(|u| u.late = true);
    }
    lock(x).empty_spare()
}

/// Synthetic keyboard and pointer input on an X11 display.
pub struct X11Input {
    x: Arc<Mutex<X11>>,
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

impl Drop for X11Input {
    fn drop(&mut self) {
        let _ = give_back(&self.x);
    }
}

impl X11Input {
    pub fn new(scope: Option<i32>) -> PlatformResult<Self> {
        Ok(X11Input {
            x: Arc::new(Mutex::new(X11::connect()?)),
            scope,
        })
    }

    /// Over a connection already made (tests: the fake display).
    pub fn over(conn: RustConnection, screen: usize, scope: Option<i32>) -> PlatformResult<Self> {
        Ok(X11Input {
            x: Arc::new(Mutex::new(X11::over(conn, screen)?)),
            scope,
        })
    }

    fn x(&self) -> MutexGuard<'_, X11> {
        lock(&self.x)
    }

    fn check_keys(&self, x: &X11, dest: KeyDest) -> PlatformResult<()> {
        super::keys_allowed(dest, self.scope, |p| x.goes_to(p))
    }

    fn turn(&self, at: Point, dx: i32, dy: i32, click: Option<f64>) -> PlatformResult<()> {
        super::pointer_allowed(self.scope)?;
        let x = self.x();
        let (px, py) = (coord(at.x), coord(at.y));
        x.fake(xproto::MOTION_NOTIFY_EVENT, 0, px, py)?;
        for (b, clicks) in wheel(dx, dy, click) {
            for _ in 0..clicks.min(100) {
                x.fake(xproto::BUTTON_PRESS_EVENT, b, px, py)?;
                x.fake(xproto::BUTTON_RELEASE_EVENT, b, px, py)?;
            }
        }
        x.sync()
    }

    fn modifiers(&self, x: &mut X11, mods: Modifiers, down: bool) -> PlatformResult<()> {
        let keys = || {
            mods.iter()
                .map(Key::Modifier)
                .filter(|k| sym_of(*k).is_ok())
        };
        match down {
            true => keys().try_for_each(|k| x.down(k)),
            false => keys().rev().try_for_each(|k| x.up(k)),
        }
    }
}

impl PlatformInput for X11Input {
    fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
        let mut x = self.x();
        super::key_event_allowed(down, dest, self.scope, |p| x.goes_to(p))?;
        if down {
            x.refresh()?;
            x.down(key)?;
        } else {
            x.up(key)?;
        }
        x.sync()
    }

    fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
        let mut x = self.x();
        self.check_keys(&x, dest)?;
        x.refresh()?;
        let now = x.now();
        for c in text.chars() {
            x.type_char(c, now)?;
        }
        x.sync()
    }

    fn put_back(&self) -> PlatformFuture<'_, ()> {
        let x = Arc::clone(&self.x);
        Box::pin(async move {
            if lock(&x).lent.is_empty() {
                return Ok(());
            }
            let task = tokio::task::spawn_blocking(move || give_back(&x));
            task.await.map_err(x_err)?
        })
    }

    fn caught_up(&self) -> PlatformFuture<'_, ()> {
        let x = Arc::clone(&self.x);
        Box::pin(async move {
            let wait = move || wait_read(&x, READ_WITHIN, X11::has_done_one);
            match tokio::task::spawn_blocking(wait).await.map_err(x_err)?? {
                true => Ok(()),
                false => Err(PlatformError::Behind),
            }
        })
    }

    fn post_mouse(&self, ev: MouseEvent) -> PlatformResult<()> {
        super::pointer_allowed(self.scope)?;
        let mut x = self.x();
        x.refresh()?;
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
        self.turn(at, dx, dy, None)
    }

    /// The places on the screen are in its own pixels. An app that draws larger
    /// goes farther, too.
    fn post_wheel(&self, at: Point, dx: i32, dy: i32, click: f64) -> PlatformResult<()> {
        let larger = {
            let x = self.x();
            apps_scale(&x.conn, x.root)
        };
        self.turn(at, dx, dy, Some(click * larger))
    }

    fn press_lasts(&self) -> Duration {
        PRESS_LASTS
    }

    /// The server takes the pointer to the nearest edge for any other place.
    fn reaches(&self, at: Point) -> PlatformResult<()> {
        let screens = {
            let x = self.x();
            x11_displays(&x.conn, x.screen)?
        };
        let screens: Vec<Rect> = screens.into_iter().map(|d| d.frame).collect();
        on_a_screen(&screens, at)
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
    use crate::x11fake::{CAPS_LOCK, FakeX, MAX_KEYCODE, MIN_KEYCODE, ROOT, State};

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

    /// Type `text` as the runner does: letter by letter, with time for an app
    /// that is behind.
    fn type_out(input: &X11Input, text: &str) -> PlatformResult<()> {
        for c in text.chars().map(String::from) {
            while let Err(e) = input.post_text(&c, KeyDest::Hid) {
                if e != PlatformError::Behind {
                    return Err(e);
                }
                assert!(wait_read(&input.x, READ_WITHIN, X11::has_done_one)?);
            }
        }
        Ok(())
    }

    /// What the app in front has read, once it has come to it.
    fn read(fake: &FakeX) -> String {
        let mut st = fake.state.lock().unwrap();
        st.reads();
        std::mem::take(&mut st.read)
    }

    /// A display with these keys from keycode 10 on ([`State::map_letters`]),
    /// and only `spare` more that have nothing on them.
    fn keyboard(keys: &[&[&str]], spare: u8, set: impl FnOnce(&mut State)) -> (FakeX, X11Input) {
        let mut st = State::default();
        for kc in MIN_KEYCODE..=MAX_KEYCODE - spare {
            st.map_key(kc, [0x0100_f000 + u32::from(kc), 0]);
        }
        for (kc, key) in (10..).zip(keys) {
            st.map_letters(kc, key);
        }
        let (window, atom) = (0x50_0001, u32::from(AtomEnum::ATOM));
        let ping = st.atom("_NET_WM_PING");
        st.set_prop(ROOT, "_NET_ACTIVE_WINDOW", 33, vec![window]);
        st.set_prop(window, "_NET_WM_PID", 6, vec![4242]);
        st.set_prop(window, "WM_PROTOCOLS", atom, vec![7, ping]);
        set(&mut st);
        let (fake, conn) = FakeX::start(st);
        (fake, X11Input::over(conn, 0, None).unwrap())
    }

    const US: &[&[&str]] = &[&["⇧"], &["⌃"], &["aA"], &["cC"], &["1!"], &[" "], &["\n"]];

    fn changes(fake: &FakeX) -> Vec<String> {
        let mut log = fake.take_log();
        log.retain(|l| l.starts_with("Change") || l.starts_with("Ping"));
        log
    }

    #[test]
    fn text_is_typed_with_shift_and_a_spare_key_for_the_rest() {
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
                "KeyPress 36",
                "KeyRelease 36",
            ]
        );
        assert_eq!(read(&fake), "aA!€\n");
    }

    #[tokio::test]
    async fn a_spare_key_keeps_its_letter_until_the_app_has_read_it() {
        let (fake, input) = keyboard(US, 3, |_| {});
        let safe = SafeInput::new(Arc::new(input));
        safe.type_text("a ü Ü A €!", KeyDest::Hid).unwrap();
        // The app is busy, and comes to its keys only now.
        assert_eq!(
            changes(&fake),
            [
                "ChangeKeyboardMapping 255 0xfc",
                "ChangeKeyboardMapping 254 0x10020ac",
            ]
        );
        safe.backend().put_back().await.unwrap();
        assert_eq!(fake.state.lock().unwrap().read, "a ü Ü A €!");
        assert_eq!(
            changes(&fake),
            [
                "Ping 0x500001",
                "ChangeKeyboardMapping 255 0x0",
                "ChangeKeyboardMapping 254 0x0",
            ]
        );
        // Nothing is lent, and nobody is asked.
        safe.type_text("a1", KeyDest::Hid).unwrap();
        safe.backend().put_back().await.unwrap();
        assert!(changes(&fake).is_empty());
    }

    #[test]
    fn letters_take_turns_on_the_spare_keys() {
        let (fake, input) = keyboard(US, 3, |_| {});
        type_out(&input, "äöüßÄéè ñ").unwrap();
        assert_eq!(
            changes(&fake),
            [
                "ChangeKeyboardMapping 255 0xe4",
                "ChangeKeyboardMapping 254 0xf6",
                "ChangeKeyboardMapping 253 0xfc",
                // It is asked once for all three.
                "Ping 0x500001",
                "ChangeKeyboardMapping 255 0xdf",
                "ChangeKeyboardMapping 254 0xe4",
                "ChangeKeyboardMapping 253 0xe9",
                "Ping 0x500001",
                "ChangeKeyboardMapping 255 0xe8",
                "ChangeKeyboardMapping 254 0xf1",
            ]
        );
        assert_eq!(read(&fake), "äöüßÄéè ñ");
        // At the end of the program they are given back.
        drop(input);
        fake.wait_for("the keys", |st| {
            let last = usize::from(MAX_KEYCODE - MIN_KEYCODE);
            st.keys[last - 2..].iter().all(Vec::is_empty)
        });
    }

    #[test]
    fn a_letter_that_was_read_once_has_to_be_read_again() {
        let (fake, input) = keyboard(US, 1, |_| {});
        type_out(&input, "ä").unwrap();
        assert!(wait_read(&input.x, READ_WITHIN, X11::has_done_one).unwrap());
        type_out(&input, "äö").unwrap();
        assert_eq!(
            changes(&fake),
            [
                "ChangeKeyboardMapping 255 0xe4",
                "Ping 0x500001",
                "Ping 0x500001",
                "ChangeKeyboardMapping 255 0xf6",
            ]
        );
        assert_eq!(read(&fake), "ääö");
    }

    #[tokio::test]
    async fn an_app_that_hangs_loses_no_letter() {
        // It is asked, and says nothing.
        let (fake, input) = keyboard(US, 1, |st| st.hangs = vec![0x50_0001]);
        // So far there is nothing to wait for.
        input.caught_up().await.unwrap();
        input.post_text("ä", KeyDest::Hid).unwrap();
        let more = input.post_text("ö", KeyDest::Hid);
        assert_eq!(more, Err(PlatformError::Behind));
        let waiter = Arc::clone(&input.x);
        let waits = std::thread::spawn(move || {
            let in_time = wait_read(&waiter, READ_WITHIN * 2, X11::has_done_one);
            (in_time, Instant::now())
        });
        fake.wait_for("the question", |st| {
            st.log.iter().any(|l| l.starts_with("Ping"))
        });
        // Other keys go on meanwhile, and one who waits for less long does
        // not take the answer from the other.
        input.post_text("a", KeyDest::Hid).unwrap();
        let soon = Duration::from_millis(50);
        assert!(!wait_read(&input.x, soon, X11::has_done_one).unwrap());
        input.x().sync().unwrap();
        // The answer is about what was typed before the question.
        input.post_text("ä", KeyDest::Hid).unwrap();
        fake.take_log();
        let round = Instant::now();
        fake.comes_round();
        let (in_time, end) = waits.join().unwrap();
        assert!(in_time.unwrap() && end - round < READ_WITHIN);
        assert_eq!(changes(&fake), ["Ping 0x500001"]);
        input.caught_up().await.unwrap();
        input.post_text("ö", KeyDest::Hid).unwrap();
        assert_eq!(read(&fake), "äaäö");
    }

    /// Qt sends its answer to other listeners than the rest.
    #[test]
    fn the_answer_of_a_qt_app_is_heard() {
        let (fake, input) = keyboard(US, 1, |st| st.answers_as_qt = true);
        input.post_text("ä", KeyDest::Hid).unwrap();
        assert!(wait_read(&input.x, READ_WITHIN, X11::has_done_one).unwrap());
        assert_eq!(read(&fake), "ä");
    }

    /// Its letters stay on the keys, and nobody waits for it a second time.
    #[test]
    fn the_keys_of_an_app_that_hangs_are_left_to_it() {
        let (fake, input) = keyboard(US, 3, |st| st.hangs = vec![0x50_0001]);
        input.post_text("äö", KeyDest::Hid).unwrap();
        give_back(&input.x).unwrap();
        let asked = Instant::now();
        give_back(&input.x).unwrap();
        assert!(asked.elapsed() < EMPTIED_WITHIN);
        input.post_text("ü", KeyDest::Hid).unwrap();
        fake.comes_round();
        // It is asked for the new one, and has read the others too.
        assert_eq!(read(&fake), "äöü");
        fake.take_log();
        give_back(&input.x).unwrap();
        assert_eq!(changes(&fake).len(), 1 + 3);
    }

    /// A run that ends before an app has read its letters leaves them on the
    /// keys. The next one takes them off, but not what someone has put on a
    /// key since.
    #[test]
    fn the_next_run_tidies_up() {
        let (fake, input) = keyboard(US, 3, |st| st.hangs = vec![0x50_0001]);
        input.post_text("äöü", KeyDest::Hid).unwrap();
        drop(input);
        fake.comes_round();
        assert_eq!(read(&fake), "äöü");
        fake.state.lock().unwrap().map_letters(255, &["zZ"]);
        let next = X11Input::over(fake.connect(), 0, None).unwrap();
        type_out(&next, "éñç").unwrap();
        assert_eq!(read(&fake), "éñç");
        fake.take_log();
        drop(next);
        let empty = |k: u8| format!("ChangeKeyboardMapping {k} 0x0");
        assert_eq!(
            changes(&fake),
            ["Ping 0x500001".into(), empty(253), empty(254)]
        );
    }

    /// It knows no such question (xterm: only how to close), or no window is
    /// known to have the keys.
    #[test]
    fn an_app_that_cannot_tell_gets_a_moment() {
        for window in [0x50_0002, 0] {
            let (fake, input) = keyboard(US, 1, |st| {
                let (atom, close) = (u32::from(AtomEnum::ATOM), st.atom("WM_DELETE_WINDOW"));
                st.set_prop(0x50_0002, "WM_PROTOCOLS", atom, vec![close]);
                st.set_prop(ROOT, "_NET_ACTIVE_WINDOW", 33, vec![window]);
            });
            input.post_text("ä", KeyDest::Hid).unwrap();
            let asked = Instant::now();
            give_back(&input.x).unwrap();
            assert!(asked.elapsed() >= READ_UNTOLD, "{window:#x}");
            let log = changes(&fake);
            let back = "ChangeKeyboardMapping 255 0x0";
            assert_eq!(log.last().map(String::as_str), Some(back), "{window:#x}");
            assert!(!log.iter().any(|l| l.starts_with("Ping")), "{log:?}");
        }
    }

    /// Two windows have yet to read the same key. An answer counts for the
    /// one that gave it.
    #[test]
    fn each_window_is_asked_for_its_own_keys() {
        let (fake, input) = keyboard(US, 1, |st| {
            let (atom, ping) = (u32::from(AtomEnum::ATOM), st.atom("_NET_WM_PING"));
            st.set_prop(0x50_0002, "WM_PROTOCOLS", atom, vec![ping]);
        });
        let goes_to = |window: u32| {
            let mut st = fake.state.lock().unwrap();
            st.set_prop(ROOT, "_NET_ACTIVE_WINDOW", 33, vec![window]);
        };
        input.post_text("ä", KeyDest::Hid).unwrap();
        goes_to(0x50_0002);
        input.post_text("ä", KeyDest::Hid).unwrap();
        fake.state.lock().unwrap().hangs.push(0x50_0001);
        let soon = Duration::from_millis(50);
        assert!(!wait_read(&input.x, soon, X11::has_done_one).unwrap());
        assert_eq!(
            changes(&fake),
            [
                "ChangeKeyboardMapping 255 0xe4",
                "Ping 0x500001",
                "Ping 0x500002"
            ]
        );
        // Nobody hears it now, so it is asked again.
        input.x().sync().unwrap();
        fake.comes_round();
        type_out(&input, "ö").unwrap();
        assert_eq!(
            changes(&fake),
            ["Ping 0x500001", "ChangeKeyboardMapping 255 0xf6"]
        );
        assert_eq!(read(&fake), "ääö");
    }

    #[test]
    fn altgr_is_held_for_the_letters_that_want_it() {
        let german: &[&[&str]] = &[
            &["⇧"],
            &["⇮"],
            &["qQ@Ω"],
            &["eE€€"],
            &["7/{÷"],
            &["üÜ"],
            &["0=}"],
        ];
        let (fake, input) = keyboard(german, 1, |_| {});
        input.post_text("Eq@7 {€}/üÜ", KeyDest::Hid).unwrap();
        assert_eq!(read(&fake), "Eq@7 {€}/üÜ");
        // Only the space is on no key here.
        assert_eq!(changes(&fake), ["ChangeKeyboardMapping 255 0x20"]);
    }

    #[test]
    fn letters_are_typed_whatever_layout_and_whether_caps_lock_is_on() {
        let both: &[&[&str]] = &[&["⇧"], &["aA", "фФ"], &["bB", "иИ"], &["1!"]];
        for group in [0, 1] {
            for locked in [0, CAPS_LOCK] {
                let (fake, input) = keyboard(both, 9, |st| {
                    (st.group, st.locked) = (group, locked);
                });
                input.post_text("aBфИ1!Ab", KeyDest::Hid).unwrap();
                let typed = read(&fake);
                assert_eq!(typed, "aBфИ1!Ab", "layout {group}, locked {locked}");
                // Each time the two letters of the other layout.
                assert_eq!(changes(&fake).len(), 2);
            }
        }
    }

    #[test]
    fn a_shortcut_is_pressed_where_a_person_would_press_it() {
        let both: &[&[&str]] = &[&["⇧"], &["⌃"], &["cC", "сС"], &["1!"], &["⌘"]];
        let (fake, input) = keyboard(both, 9, |st| st.group = 1);
        let input = Arc::new(input);
        let safe = SafeInput::new(input.clone());
        safe.tap(&"ctrl+c".parse().unwrap(), KeyDest::Hid).unwrap();
        assert_eq!(
            fake.take_log(),
            [
                "KeyPress 11",
                "KeyPress 12",
                "KeyRelease 12",
                "KeyRelease 11"
            ]
        );
        safe.tap(&"cmd+shift+c".parse().unwrap(), KeyDest::Hid)
            .unwrap();
        assert!(changes(&fake).is_empty());
        // By itself it is a letter, and this layout does not have it. With
        // Shift, some apps do not find the shortcut.
        safe.tap(&"c".parse().unwrap(), KeyDest::Hid).unwrap();
        assert_eq!(changes(&fake), ["ChangeKeyboardMapping 255 0x63"]);
        safe.tap(&"ctrl+shift+c".parse().unwrap(), KeyDest::Hid)
            .unwrap();
        let log = fake.take_log();
        assert!(log.contains(&"KeyPress 255".into()), "{log:?}");
        // Nor does any have these.
        safe.tap(&"ctrl+q".parse().unwrap(), KeyDest::Hid).unwrap();
        safe.tap(&"f13".parse().unwrap(), KeyDest::Hid).unwrap();
        assert_eq!(
            changes(&fake),
            [
                "ChangeKeyboardMapping 254 0x71",
                "ChangeKeyboardMapping 253 0xffca"
            ]
        );
    }

    /// The layout is another one when the key comes up.
    #[test]
    fn the_key_that_was_pressed_is_released() {
        let (fake, input) = keyboard(&[&["⇧"], &["aA", "фФ"], &["bB", "aA"]], 9, |_| {});
        let a = Key::Char('a');
        input.post_key(a, true, KeyDest::Hid).unwrap();
        fake.state.lock().unwrap().group = 1;
        fake.mapping_changed();
        input.post_key(a, false, KeyDest::Hid).unwrap();
        assert_eq!(fake.take_log(), ["KeyPress 11", "KeyRelease 11"]);
        // Nothing is left to release.
        input.post_key(a, false, KeyDest::Hid).unwrap();
        assert!(fake.take_log().is_empty());
    }

    /// The keyboard was replaced, and a key that was spare is one of its own.
    #[test]
    fn a_new_keyboard_keeps_its_keys() {
        let (fake, input) = keyboard(US, 2, |_| {});
        input.post_text("üä", KeyDest::Hid).unwrap();
        assert_eq!(read(&fake), "üä");
        {
            let mut st = fake.state.lock().unwrap();
            st.map_letters(255, &["xX"]);
            st.map_letters(254, &["äÄ"]);
        }
        fake.mapping_changed();
        input.post_text("xä", KeyDest::Hid).unwrap();
        assert_eq!(read(&fake), "xä");
        give_back(&input.x).unwrap();
        let on = |kc: u8| fake.state.lock().unwrap().keys[usize::from(kc - MIN_KEYCODE)].clone();
        assert_eq!(on(255), [[0x78, 0x58]]);
        assert!(on(254).is_empty());
        // One that a key has now needs no spare one.
        fake.state.lock().unwrap().map_letters(254, &["üÜ"]);
        fake.mapping_changed();
        fake.take_log();
        input.post_text("ü", KeyDest::Hid).unwrap();
        assert_eq!(fake.take_log(), ["KeyPress 254", "KeyRelease 254"]);
    }

    /// Two letters without a key, held at once, are on two spare ones, which
    /// they keep for as long.
    #[test]
    fn spare_keys_that_are_held_stay_with_their_letters() {
        let (fake, input) = keyboard(US, 2, |_| {});
        let (euro, yen) = (Key::Char('€'), Key::Char('¥'));
        input.post_key(euro, true, KeyDest::Hid).unwrap();
        input.post_key(yen, true, KeyDest::Hid).unwrap();
        // There is no other key for this one.
        let third = input.post_text("ä", KeyDest::Hid);
        assert!(matches!(third, Err(PlatformError::Unsupported(_))));
        give_back(&input.x).unwrap();
        input.post_key(euro, false, KeyDest::Hid).unwrap();
        input.post_text("ä", KeyDest::Hid).unwrap();
        input.post_key(yen, false, KeyDest::Hid).unwrap();
        give_back(&input.x).unwrap();
        let mut log = fake.take_log();
        log.retain(|l| !l.starts_with("Ping"));
        assert_eq!(
            log,
            [
                "ChangeKeyboardMapping 255 0x10020ac",
                "KeyPress 255",
                "ChangeKeyboardMapping 254 0xa5",
                "KeyPress 254",
                "KeyRelease 255",
                "ChangeKeyboardMapping 255 0xe4",
                "KeyPress 255",
                "KeyRelease 255",
                "KeyRelease 254",
                "ChangeKeyboardMapping 254 0x0",
                "ChangeKeyboardMapping 255 0x0",
            ]
        );
    }

    #[test]
    fn a_server_without_xkb_types_as_well() {
        let (fake, input) = keyboard(US, 2, |st| st.xkb = false);
        input.post_text("aC1!ü", KeyDest::Hid).unwrap();
        assert_eq!(read(&fake), "aC1!ü");
    }

    #[test]
    fn a_server_that_does_not_say_what_it_did_types_as_well() {
        let (fake, input) = keyboard(US, 2, |_| {});
        fake.state.lock().unwrap().hears_keys = false;
        input.post_text("aC1!ü", KeyDest::Hid).unwrap();
        assert_eq!(read(&fake), "aC1!ü");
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
        input
            .post_wheel(Point::new(10.0, 10.0), 0, 130, 120.0)
            .unwrap();
        let once = ["Motion 10 10", "ButtonPress 5", "ButtonRelease 5"];
        assert_eq!(fake.take_log(), once);
    }

    /// A server takes the pointer to the nearest edge for a place that none of
    /// its monitors shows, and whatever is there would get the click.
    #[test]
    fn the_pointer_goes_to_no_place_that_no_monitor_shows() {
        let (fake, input) = display(0);
        fake.state.lock().unwrap().monitors = vec![(0, 0, 1280, 1024), (1280, 0, 640, 480)];
        let safe = SafeInput::new(Arc::new(input));
        for (x, y, shown) in [
            (1279.0, 1023.0, true),
            (1900.0, 300.0, true),
            (1900.0, 600.0, false),
            (600.0, 1049.0, false),
            (-5.0, 300.0, false),
        ] {
            let at = Point::new(x, y);
            let moved = safe.mouse_move(at);
            let pressed = safe.mouse_down(MouseButton::Left, at, 1, Modifiers::NONE);
            safe.release_held();
            assert_eq!((moved.is_ok(), pressed.is_ok()), (shown, shown), "{at:?}");
            let sent = fake.take_log();
            assert_eq!(!sent.is_empty(), shown, "{at:?}: {sent:?}");
        }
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
    fn buttons_and_wheels_are_x11s() {
        assert_eq!(button(MouseButton::Left), 1);
        assert_eq!(button(MouseButton::Middle), 2);
        assert_eq!(button(MouseButton::Right), 3);
        assert_eq!(wheel(0, 120, None), [(5, 2)]);
        assert_eq!(wheel(0, -50, None), [(4, 1)]);
        assert_eq!(wheel(-10, 0, None), [(6, 1)]);
        assert_eq!(wheel(100, -100, None), [(4, 2), (7, 2)]);
        assert_eq!(wheel(0, 360, Some(120.0)), [(5, 3)]);
        assert!(wheel(0, 0, None).is_empty());
        assert_eq!(coord(70000.0), i16::MAX);
        assert_eq!(coord(-3.6), -4);
    }
}
