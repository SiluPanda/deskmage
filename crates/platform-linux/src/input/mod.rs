//! Synthetic input, and the watch on the user's own keyboard and pointer.
//!
//! * X11: the XTEST extension ([`X11Input`]), watched through XInput2.
//! * Wayland: a RemoteDesktop session of xdg-desktop-portal
//!   ([`PortalInput`]); the desktop asks the user once. Watched through
//!   the kernel's event devices.
//!
//! Both deliver keys to the focused window, so keys meant for one process
//! go out only while that process owns the active window.

pub mod watch;
pub mod x11;

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use deskmage_core::action::MouseButton;
use deskmage_core::geometry::Point;
use deskmage_core::keys::{Key, Modifier, Modifiers};
use deskmage_core::platform::{
    KeyDest, MouseEvent, MouseEventKind, PlatformError, PlatformInput, PlatformResult,
    RawEventHandler, StreamHandle,
};

use crate::dbus::{BusThread, from_zbus};
use crate::keys::{key_keysym, wheel_clicks};
use crate::layout::{self, Layouts};
use crate::portal::{self, Remembered, RemoteSession};

pub use x11::X11Input;

/// Which process owns the active window (`None`: no window is active).
pub type ActivePid = Arc<dyn Fn() -> PlatformResult<Option<i32>> + Send + Sync>;

/// Keys for `dest` may go out now. `Hid` goes to whatever is focused,
/// unless the backend is scoped to one process; a process gets keys only
/// while the keys go to it (`goes_to`): it owns the active window, or its
/// open menu holds the keyboard. Nothing is typed into another app.
pub fn keys_allowed(
    dest: KeyDest,
    scope: Option<i32>,
    goes_to: impl FnOnce(i32) -> PlatformResult<bool>,
) -> PlatformResult<()> {
    let want = match (dest, scope) {
        (KeyDest::Pid(p), _) => p,
        (KeyDest::Hid, Some(s)) => s,
        (KeyDest::Hid, None) => return Ok(()),
    };
    if goes_to(want)? {
        return Ok(());
    }
    Err(PlatformError::Unsupported(format!(
        "Linux sends keys to the active window, and process {want} does not own it; \
         deskmage types only into the app it means to"
    )))
}

/// [`keys_allowed`] for one key event. A release always goes out: one that
/// is refused because the focus has moved on would leave the key stuck down
/// (the kill switch's releases above all), and a release types nothing.
pub fn key_event_allowed(
    down: bool,
    dest: KeyDest,
    scope: Option<i32>,
    goes_to: impl FnOnce(i32) -> PlatformResult<bool>,
) -> PlatformResult<()> {
    if down {
        keys_allowed(dest, scope, goes_to)
    } else {
        Ok(())
    }
}

/// Clicks would move the user's pointer: refused in a scoped backend.
pub fn pointer_allowed(scope: Option<i32>) -> PlatformResult<()> {
    match scope {
        Some(pid) => Err(PlatformError::Unsupported(format!(
            "Linux cannot click inside one app (pid {pid}) without moving your pointer"
        ))),
        None => Ok(()),
    }
}

/// Modifier keysyms to press (in order) or release (reversed).
pub fn modifier_keysyms(mods: Modifiers, down: bool) -> Vec<u32> {
    let list: Vec<Modifier> = if down {
        mods.iter().collect()
    } else {
        mods.iter().rev().collect()
    };
    list.into_iter()
        .filter_map(|m| key_keysym(Key::Modifier(m)))
        .collect()
}

/// The evdev code of an X11 keycode.
fn evdev_key(keycode: u8) -> i32 {
    i32::from(keycode) - 8
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The evdev code of a mouse button (the portal's buttons).
pub fn evdev_button(b: MouseButton) -> i32 {
    match b {
        MouseButton::Left => portal::BTN_LEFT,
        MouseButton::Right => portal::BTN_RIGHT,
        MouseButton::Middle => portal::BTN_MIDDLE,
    }
}

/// How the desktop is told which key to press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    /// By what it types in the layout in use.
    Sym(u32),
    /// By its X11 keycode, whatever it types.
    Code(u8),
}

/// How long the button stays down in a click. GNOME deals once per frame
/// with what came in, and 46 to 48 count the buttons that are down as soon as
/// they change: a press that is over by its frame is none to them. The menu
/// that an app opens for it is refused then, and an app made with GTK 4
/// opens no other one after that. (20 ms do, where a frame takes 17.)
const PRESS_LASTS: Duration = Duration::from_millis(80);

/// The kernel's code for keys that nobody knows. It types nothing, and no
/// app or layout does anything with it.
const KEY_UNKNOWN: i32 = 240;

/// How long a key may take until its app has it: it goes out with the next
/// frame, which can take 33 ms.
const HEARD_WITHIN: Duration = Duration::from_millis(50);

/// Input through the desktop portal's RemoteDesktop session (Wayland).
pub struct PortalInput {
    bus: BusThread,
    session: Arc<RemoteSession>,
    scope: Option<i32>,
    active: ActivePid,
    /// Where deskmage last put the pointer: Wayland tells no app where it
    /// is.
    last: Mutex<Option<Point>>,
    /// What the keyboard's layouts have, as last read, and how to read it.
    layouts: Mutex<Option<Layouts>>,
    read_layouts: fn() -> Option<Layouts>,
    /// The keys that are down.
    down: Mutex<Vec<(Key, Way)>>,
}

impl std::fmt::Debug for PortalInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortalInput")
            .field("session", &self.session)
            .field("scope", &self.scope)
            .finish()
    }
}

impl PortalInput {
    /// Ask the desktop for keyboard and pointer control. It shows its
    /// dialog the first time (`asking` is called then), and later on if the
    /// user did not let it remember the answer.
    pub fn start(
        scope: Option<i32>,
        active: ActivePid,
        remembered: Option<Remembered>,
        asking: impl FnOnce() + Send + 'static,
    ) -> PlatformResult<Self> {
        let bus = BusThread::start("deskmage-portal")?;
        let restore = remembered.as_ref().and_then(Remembered::read);
        let mut session = bus.block(async {
            let conn = zbus::Connection::session()
                .await
                .map_err(|e| from_zbus(e, "the session bus"))?;
            RemoteSession::start(&conn, restore, asking).await
        })?;
        if let Some(r) = remembered {
            // Failing that, the desktop asks again next time.
            let _ = r.keep(session.restore.as_deref());
            session.kept = Some(r.path().into());
        }
        Ok(Self::over(bus, session, scope, active))
    }

    /// The screens the desktop shares, as the portal placed them.
    pub fn streams(&self) -> Vec<crate::portal::Stream> {
        self.session.streams.clone()
    }

    /// Over a session started on `bus`'s thread.
    fn over(bus: BusThread, session: RemoteSession, scope: Option<i32>, active: ActivePid) -> Self {
        PortalInput {
            bus,
            session: Arc::new(session),
            scope,
            active,
            last: Mutex::new(None),
            layouts: Mutex::new(None),
            read_layouts: Layouts::read,
            down: Mutex::new(Vec::new()),
        }
    }

    /// How to press `key` while `held` are down. The desktop drops a letter
    /// that the layout in use does not have, and which one that is it does not
    /// tell. So a shortcut takes the key itself then, as a person does.
    fn way(&self, key: Key, held: &[(Key, Way)]) -> PlatformResult<Way> {
        let Key::Char(c) = key else {
            let none = || PlatformError::unsupported(format!("{key:?} has no Linux key"));
            return key_keysym(key).map(Way::Sym).ok_or_else(none);
        };
        let of_shortcuts = [Modifier::Command, Modifier::Control, Modifier::Alt];
        let of_shortcuts = of_shortcuts.map(Key::Modifier);
        if held.iter().any(|(k, _)| of_shortcuts.contains(k)) {
            let there = (self.read_layouts)();
            let code = there.as_ref().and_then(|l| l.shortcut(c));
            *lock(&self.layouts) = there;
            if let Some(code) = code {
                return Ok(Way::Code(code));
            }
        }
        Ok(Way::Sym(self.keysym(c)))
    }

    /// The keysym that types `c`: the one that a layout has, or, if nothing
    /// is known of them, the one that most would.
    fn keysym(&self, c: char) -> u32 {
        match &*lock(&self.layouts) {
            Some(there) => there.keysym(c),
            None => layout::keysyms(c).last().expect("each has one"),
        }
    }

    fn keys(&self, syms: Vec<(u32, bool)>) -> PlatformResult<()> {
        let s = self.session.clone();
        self.bus.block(async move {
            for (sym, down) in syms {
                s.key(sym, down).await?;
            }
            Ok(())
        })
    }

    fn goes_to(&self, pid: i32) -> PlatformResult<bool> {
        Ok((self.active)()? == Some(pid))
    }

    fn check_keys(&self, dest: KeyDest) -> PlatformResult<()> {
        keys_allowed(dest, self.scope, |p| self.goes_to(p))
    }
}

impl PlatformInput for PortalInput {
    fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
        key_event_allowed(down, dest, self.scope, |p| self.goes_to(p))?;
        let mut held = lock(&self.down);
        let was = held.iter().position(|(k, _)| *k == key);
        // The very one that was pressed is let go.
        let way = was.map_or_else(|| self.way(key, &held), |i| Ok(held[i].1))?;
        let s = self.session.clone();
        self.bus.block(async move {
            match way {
                Way::Sym(sym) => s.key(sym, down).await,
                Way::Code(code) => s.key_code(evdev_key(code), down).await,
            }
        })?;
        match (down, was) {
            (true, None) => held.push((key, way)),
            (false, Some(i)) => drop(held.remove(i)),
            _ => {}
        }
        Ok(())
    }

    fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
        self.check_keys(dest)?;
        let syms = text
            .chars()
            .flat_map(|c| {
                let sym = self.keysym(c);
                [(sym, true), (sym, false)]
            })
            .collect();
        self.keys(syms)
    }

    /// The desktop drops a letter that the layout in use does not have. And
    /// while a pop-over is open, GNOME (up to 49) tells its app of Shift at
    /// once, but of the letters only with the next frame: some that were
    /// typed as capitals arrive as small ones.
    fn types_exactly(&self) -> bool {
        false
    }

    fn has_no_key_for(&self, text: &str) -> Option<char> {
        let there = (self.read_layouts)();
        if self.session.types_anything() {
            *lock(&self.layouts) = there;
            return None;
        }
        let lacks = there.as_ref().and_then(|l| l.lacks(text));
        *lock(&self.layouts) = there;
        lacks
    }

    fn post_mouse(&self, ev: MouseEvent) -> PlatformResult<()> {
        pointer_allowed(self.scope)?;
        let s = self.session.clone();
        self.bus.block(async move {
            let (x, y) = (ev.at.x, ev.at.y);
            match ev.kind {
                MouseEventKind::Move | MouseEventKind::Drag(_) => s.move_to(x, y).await,
                MouseEventKind::Down(b) => {
                    let press = async {
                        for sym in modifier_keysyms(ev.modifiers, true) {
                            s.key(sym, true).await?;
                        }
                        // The move comes last: a hand on the mouse may have
                        // taken the pointer elsewhere.
                        s.move_to(x, y).await?;
                        s.button(evdev_button(b), true).await
                    };
                    let pressed = press.await;
                    if pressed.is_err() {
                        // There will be no release that lets go of these.
                        for sym in modifier_keysyms(ev.modifiers, false) {
                            let _ = s.key(sym, false).await;
                        }
                    }
                    pressed
                }
                MouseEventKind::Up(b) => {
                    // The button comes up wherever the pointer is, and so do
                    // the keys, whatever fails.
                    let mut up = s.move_to(x, y).await;
                    up = up.and(s.button(evdev_button(b), false).await);
                    for sym in modifier_keysyms(ev.modifiers, false) {
                        up = up.and(s.key(sym, false).await);
                    }
                    up
                }
            }
        })?;
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(ev.at);
        Ok(())
    }

    fn press_lasts(&self) -> Duration {
        PRESS_LASTS
    }

    /// GNOME lets a window open a menu that takes the keyboard only if the
    /// app names the last key or click that it got. The one that it knows of
    /// may be long out of date: up to GNOME 49, keys are forgotten each time
    /// that a menu of the app opens or closes.
    fn knock(&self, dest: KeyDest) -> PlatformResult<Duration> {
        self.check_keys(dest)?;
        let s = self.session.clone();
        self.bus.block(async move {
            let down = s.key_code(KEY_UNKNOWN, true).await;
            down.and(s.key_code(KEY_UNKNOWN, false).await)
        })?;
        Ok(HEARD_WITHIN)
    }

    fn reaches(&self, at: Point) -> PlatformResult<()> {
        pointer_allowed(self.scope)?;
        let s = self.session.clone();
        self.bus.block(async move { s.reaches(at.x, at.y).await })
    }

    fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()> {
        self.turn(at, dx, dy, None)
    }

    fn post_wheel(&self, at: Point, dx: i32, dy: i32, click: f64) -> PlatformResult<()> {
        self.turn(at, dx, dy, Some(click))
    }

    /// KDE tells where the pointer is. Elsewhere it is where deskmage last
    /// put it: Wayland does not tell apps, so before deskmage has moved it
    /// this is unsupported.
    fn cursor_position(&self) -> PlatformResult<Point> {
        let s = self.session.clone();
        if let Some(at) = self.bus.block(async move { s.pointer_at().await })? {
            return Ok(at);
        }
        self.last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ok_or_else(|| {
                PlatformError::Unsupported(
                    "Wayland does not tell apps where the pointer is; point at something first"
                        .into(),
                )
            })
    }

    fn watch_physical_input(&self, handler: RawEventHandler) -> PlatformResult<StreamHandle> {
        watch::watch_evdev(handler)
    }
}

impl PortalInput {
    fn turn(&self, at: Point, dx: i32, dy: i32, click: Option<f64>) -> PlatformResult<()> {
        pointer_allowed(self.scope)?;
        let s = self.session.clone();
        self.bus.block(async move {
            s.move_to(at.x, at.y).await?;
            let clicks = |by: i32| wheel_clicks(by, click).cast_signed() * by.signum();
            s.scroll(clicks(dx), clicks(dy)).await
        })?;
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(at);
        Ok(())
    }
}

impl Drop for PortalInput {
    fn drop(&mut self) {
        let s = self.session.clone();
        let _ = self.bus.block(async move { s.close().await });
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicI32, Ordering};

    use deskmage_core::input::SafeInput;
    use deskmage_core::keys::NamedKey;

    use super::*;
    use crate::layout::tests::{by_number, layouts};
    use crate::portal::tests::{Log, portal};

    fn input(scope: Option<i32>, active: Option<i32>) -> (PortalInput, Log, zbus::Connection) {
        input_with(scope, Arc::new(move || Ok(active)))
    }

    fn input_with(scope: Option<i32>, active: ActivePid) -> (PortalInput, Log, zbus::Connection) {
        let bus = BusThread::start("test-portal").unwrap();
        let (client, server, log) = bus
            .block(async { Ok(portal(PathBuf::new(), 0).await) })
            .unwrap();
        let session = bus
            .block(async move { RemoteSession::start(&client, None, || {}).await })
            .unwrap();
        log.lock().unwrap().clear();
        let input = PortalInput::over(bus, session, scope, active);
        (input, log, server)
    }

    fn take(log: &Log) -> Vec<String> {
        std::mem::take(&mut *log.lock().unwrap())
    }

    #[test]
    fn keys_go_only_where_they_are_meant() {
        let none = |_| -> PlatformResult<bool> { panic!("no need to ask") };
        let to = |pid: Option<i32>| move |want| Ok(pid == Some(want));
        assert!(keys_allowed(KeyDest::Hid, None, none).is_ok());
        assert!(keys_allowed(KeyDest::Pid(7), None, to(Some(7))).is_ok());
        assert!(keys_allowed(KeyDest::Hid, Some(7), to(Some(7))).is_ok());
        for (dest, scope, active) in [
            (KeyDest::Pid(7), None, Some(8)),
            (KeyDest::Pid(7), None, None),
            (KeyDest::Hid, Some(7), Some(8)),
            (KeyDest::Pid(7), Some(8), Some(8)),
        ] {
            assert!(
                matches!(
                    keys_allowed(dest, scope, to(active)),
                    Err(PlatformError::Unsupported(_))
                ),
                "{dest:?} {scope:?} {active:?}"
            );
        }
        assert!(matches!(
            keys_allowed(KeyDest::Pid(7), None, |_| Err(PlatformError::Timeout(
                "bus".into()
            ))),
            Err(PlatformError::Timeout(_))
        ));
        assert!(pointer_allowed(None).is_ok());
        assert!(pointer_allowed(Some(7)).is_err());
        // A press is checked; a release never is (nor asks).
        assert!(key_event_allowed(true, KeyDest::Pid(7), None, to(Some(8))).is_err());
        for (dest, scope) in [(KeyDest::Pid(7), None), (KeyDest::Hid, Some(7))] {
            assert!(key_event_allowed(false, dest, scope, none).is_ok());
        }
    }

    /// The kill switch releases a held key after the user has clicked into
    /// another app: the release goes out, and nothing stays down.
    #[test]
    fn a_held_key_is_released_after_the_focus_moves_on() {
        let active = Arc::new(AtomicI32::new(4242));
        let now = active.clone();
        let (input, log, _server) =
            input_with(None, Arc::new(move || Ok(Some(now.load(Ordering::SeqCst)))));
        let safe = SafeInput::new(Arc::new(input));
        let esc = Key::Named(NamedKey::Escape);
        safe.key_down(esc, KeyDest::Pid(4242)).unwrap();
        active.store(999, Ordering::SeqCst);
        // A new press for the app is refused now…
        assert!(safe.key_down(esc, KeyDest::Pid(4242)).is_err());
        // …but the release of the one it holds goes out.
        let report = safe.emergency_release();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.keys, [esc]);
        assert_eq!(take(&log), ["Keysym 0xff1b 1", "Keysym 0xff1b 0"]);
    }

    #[test]
    fn a_click_with_modifiers_wraps_them_around_the_button() {
        let (input, log, _server) = input(None, None);
        let mods = Modifiers::NONE
            .with(Modifier::Control)
            .with(Modifier::Shift);
        let at = Point::new(2000.0, 30.0);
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
        let mut want: Vec<String> = modifier_keysyms(mods, true)
            .iter()
            .map(|s| format!("Keysym {s:#x} 1"))
            .collect();
        want.push("MotionAbsolute 43 80 30".into());
        want.push("Button 0x110 1".into());
        want.push("MotionAbsolute 43 80 30".into());
        want.push("Button 0x110 0".into());
        want.extend(
            modifier_keysyms(mods, false)
                .iter()
                .map(|s| format!("Keysym {s:#x} 0")),
        );
        assert_eq!(take(&log), want);
        assert_eq!(modifier_keysyms(mods, true).len(), 2);
        assert_eq!(input.cursor_position().unwrap(), at);
    }

    #[test]
    fn text_and_keys_are_keysyms_and_the_pointer_is_unknown_until_placed() {
        let (input, log, _server) = input(None, Some(4242));
        assert!(matches!(
            input.cursor_position(),
            Err(PlatformError::Unsupported(_))
        ));
        input.post_text("a€\n", KeyDest::Hid).unwrap();
        input
            .post_key(Key::Named(NamedKey::Escape), true, KeyDest::Pid(4242))
            .unwrap();
        input.post_scroll(Point::new(10.0, 10.0), 0, -100).unwrap();
        input
            .post_wheel(Point::new(10.0, 10.0), 0, 360, 120.0)
            .unwrap();
        assert_eq!(
            take(&log),
            [
                "Keysym 0x61 1",
                "Keysym 0x61 0",
                "Keysym 0x20ac 1",
                "Keysym 0x20ac 0",
                "Keysym 0xff0d 1",
                "Keysym 0xff0d 0",
                "Keysym 0xff1b 1",
                "MotionAbsolute 42 10 10",
                "Wheel 0 -2",
                "MotionAbsolute 42 10 10",
                "Wheel 0 3",
            ]
        );
        // Another app is active: nothing is typed.
        assert!(input.post_text("x", KeyDest::Pid(1)).is_err());
        assert!(take(&log).is_empty());
    }

    /// The desktop finds a letter only by the keysym that the layout has for
    /// it, and drops the others without a word.
    #[test]
    fn letters_go_out_as_the_layout_has_them() {
        let (mut input, log, _server) = input(None, None);
        assert!(!input.types_exactly());
        // Nobody to ask: it is tried.
        input.read_layouts = || None;
        assert_eq!(input.has_no_key_for("5 €"), None);
        input.read_layouts = || Some(layouts(&[&["eE€"], &["aA"]]));
        assert_eq!(input.has_no_key_for("a€"), None);
        input.post_text("a€", KeyDest::Hid).unwrap();
        // One that knows letters by their numbers only.
        input.read_layouts = || Some(by_number("a€"));
        assert_eq!(input.has_no_key_for("a€"), None);
        input.post_text("€", KeyDest::Hid).unwrap();
        for down in [true, false] {
            let key = Key::Char('€');
            input.post_key(key, down, KeyDest::Hid).unwrap();
        }
        assert_eq!(input.has_no_key_for("aß"), Some('ß'));
        assert_eq!(
            take(&log),
            [
                "Keysym 0x61 1",
                "Keysym 0x61 0",
                "Keysym 0x20ac 1",
                "Keysym 0x20ac 0",
                "Keysym 0x10020ac 1",
                "Keysym 0x10020ac 0",
                "Keysym 0x10020ac 1",
                "Keysym 0x10020ac 0",
            ]
        );
    }

    /// While a Russian layout is in use, the desktop finds no key for "a".
    /// Which layout that is it does not tell.
    #[test]
    fn a_shortcut_goes_out_as_the_key_itself_where_a_layout_lacks_the_letter() {
        let (mut input, log, _server) = input(None, None);
        input.read_layouts = || Some(layouts(&[&["aA", "фФ"], &["1!", "1!"]]));
        for (key, down) in [
            (Key::Modifier(Modifier::Control), true),
            (Key::Char('a'), true),
            (Key::Modifier(Modifier::Control), false),
            (Key::Char('a'), false),
        ] {
            input.post_key(key, down, KeyDest::Hid).unwrap();
        }
        // The first key has X11's number 10, and the kernel's 2.
        let ctrl = ["Keysym 0xffe3 1", "Keysym 0xffe3 0"];
        assert_eq!(take(&log), [ctrl[0], "Keycode 2 1", ctrl[1], "Keycode 2 0"]);
        // Every layout has this one, and a letter is not a shortcut.
        let input = Arc::new(input);
        let safe = SafeInput::new(input.clone());
        safe.tap(&"ctrl+1".parse().unwrap(), KeyDest::Hid).unwrap();
        safe.tap(&"a".parse().unwrap(), KeyDest::Hid).unwrap();
        let one = [ctrl[0], "Keysym 0x31 1", "Keysym 0x31 0", ctrl[1]];
        assert_eq!(take(&log)[..4], one);
        assert!(lock(&input.down).is_empty());
    }

    /// A layout can know a letter by its number only, in a shortcut too.
    #[test]
    fn a_shortcut_has_the_letter_as_the_layout_has_it() {
        let (mut input, log, _server) = input(None, None);
        input.read_layouts = || Some(by_number("€"));
        for key in [Key::Modifier(Modifier::Control), Key::Char('€')] {
            input.post_key(key, true, KeyDest::Hid).unwrap();
        }
        assert_eq!(take(&log), ["Keysym 0xffe3 1", "Keysym 0x10020ac 1"]);
    }

    #[test]
    fn a_scoped_backend_never_moves_the_pointer() {
        let (input, log, _server) = input(Some(4242), Some(4242));
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            at: Point::new(5.0, 5.0),
            click_count: 1,
            modifiers: Modifiers::NONE,
        };
        assert!(input.post_mouse(click).is_err());
        assert!(input.post_scroll(Point::new(5.0, 5.0), 0, 10).is_err());
        input.post_text("ok", KeyDest::Hid).unwrap();
        assert_eq!(take(&log).len(), 4);
    }

    /// Than two frames, at 30 a second. The second click of a double-click
    /// has to come within 400 ms of the first.
    #[test]
    fn a_press_lasts_longer_than_a_frame() {
        let (input, _log, _server) = input(None, None);
        let lasts = input.press_lasts().as_millis();
        assert!(lasts > 67 && lasts * 2 < 200, "{lasts} ms");
    }

    /// The app that is to open a menu gets a key that means nothing, and no
    /// other app does.
    #[test]
    fn an_app_hears_of_a_key_before_it_is_asked_to_open_a_menu() {
        let (input, log, _server) = input(None, Some(4242));
        let safe = SafeInput::new(Arc::new(input));
        let arrives = safe.knock(KeyDest::Pid(4242)).unwrap();
        assert!(arrives.as_millis() > 33 && arrives.as_millis() < 100);
        assert_eq!(take(&log), ["Keycode 240 1", "Keycode 240 0"]);
        assert!(safe.knock(KeyDest::Pid(999)).is_err());
        safe.fuse();
        assert!(safe.knock(KeyDest::Pid(4242)).is_err());
        assert!(take(&log).is_empty());
    }

    /// Between the press and the release the place has gone, with its
    /// screen: the button comes up all the same, where it is, and that is
    /// tried once more. A drag asks for its end before it takes anything.
    #[test]
    fn a_button_comes_up_where_the_pointer_cannot_go() {
        let (input, log, _server) = input(None, None);
        let at = Point::new(2000.0, 30.0);
        let gone = Point::new(-50.0, 30.0);
        assert!(input.reaches(at).is_ok());
        assert!(matches!(
            input.reaches(gone),
            Err(PlatformError::Unsupported(m)) if m.contains("not shared")
        ));
        assert!(take(&log).is_empty(), "asking moves nothing");
        let safe = SafeInput::new(Arc::new(input));
        let (left, none) = (MouseButton::Left, Modifiers::NONE);
        safe.mouse_down(left, at, 1, none).unwrap();
        let mods = none.with(Modifier::Control);
        assert!(safe.mouse_up(left, gone, 1, mods).is_err());
        assert_eq!(
            take(&log),
            [
                "MotionAbsolute 43 80 30",
                "Button 0x110 1",
                "Button 0x110 0",
                "Keysym 0xffe3 0",
            ]
        );
        assert_eq!(safe.release_held().buttons, [left]);
        assert_eq!(take(&log), ["MotionAbsolute 43 80 30", "Button 0x110 0"]);
        assert!(safe.held_buttons().is_empty());
    }

    /// The place goes before the press that holds Control: after deskmage has
    /// asked for it, or before that. Then no key goes down at all.
    #[test]
    fn a_press_that_fails_leaves_no_key_down() {
        let (input, log, _server) = input(None, None);
        let (left, gone) = (MouseButton::Left, Point::new(-50.0, 30.0));
        let control = Modifiers::NONE.with(Modifier::Control);
        let press = input.post_mouse(MouseEvent {
            kind: MouseEventKind::Down(left),
            at: gone,
            click_count: 1,
            modifiers: control,
        });
        assert!(press.is_err());
        assert_eq!(take(&log), ["Keysym 0xffe3 1", "Keysym 0xffe3 0"]);
        let safe = SafeInput::new(Arc::new(input));
        assert!(safe.mouse_down(left, gone, 1, control).is_err());
        assert!(take(&log).is_empty());
    }

    #[test]
    fn closing_ends_the_session() {
        let (input, log, _server) = input(None, None);
        drop(input);
        assert_eq!(take(&log), ["Close"]);
    }
}
