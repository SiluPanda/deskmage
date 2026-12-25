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

use std::sync::{Arc, Mutex};

use deskmage_core::action::MouseButton;
use deskmage_core::geometry::Point;
use deskmage_core::keys::{Key, Modifier, Modifiers};
use deskmage_core::platform::{
    KeyDest, MouseEvent, MouseEventKind, PlatformError, PlatformInput, PlatformResult,
    RawEventHandler, StreamHandle,
};

use crate::dbus::{BusThread, from_zbus};
use crate::keys::{char_keysym, key_keysym, wheel_clicks};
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

/// The evdev code of a mouse button (the portal's buttons).
pub fn evdev_button(b: MouseButton) -> i32 {
    match b {
        MouseButton::Left => portal::BTN_LEFT,
        MouseButton::Right => portal::BTN_RIGHT,
        MouseButton::Middle => portal::BTN_MIDDLE,
    }
}

/// Input through the desktop portal's RemoteDesktop session (Wayland).
pub struct PortalInput {
    bus: BusThread,
    session: Arc<RemoteSession>,
    scope: Option<i32>,
    active: ActivePid,
    /// Where deskmage last put the pointer: Wayland tells no app where it
    /// is.
    last: Mutex<Option<Point>>,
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
        let sym = key_keysym(key)
            .ok_or_else(|| PlatformError::unsupported(format!("{key:?} has no Linux key")))?;
        self.keys(vec![(sym, down)])
    }

    fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
        self.check_keys(dest)?;
        let syms = text
            .chars()
            .flat_map(|c| {
                let sym = char_keysym(c);
                [(sym, true), (sym, false)]
            })
            .collect();
        self.keys(syms)
    }

    fn post_mouse(&self, ev: MouseEvent) -> PlatformResult<()> {
        pointer_allowed(self.scope)?;
        let s = self.session.clone();
        self.bus.block(async move {
            let (x, y) = (ev.at.x, ev.at.y);
            match ev.kind {
                MouseEventKind::Move | MouseEventKind::Drag(_) => s.move_to(x, y).await,
                MouseEventKind::Down(b) => {
                    for sym in modifier_keysyms(ev.modifiers, true) {
                        s.key(sym, true).await?;
                    }
                    // The move comes last: a hand on the mouse may have
                    // taken the pointer elsewhere.
                    s.move_to(x, y).await?;
                    s.button(evdev_button(b), true).await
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

    fn reaches(&self, at: Point) -> PlatformResult<()> {
        pointer_allowed(self.scope)?;
        let s = self.session.clone();
        self.bus.block(async move { s.reaches(at.x, at.y).await })
    }

    fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()> {
        pointer_allowed(self.scope)?;
        let s = self.session.clone();
        self.bus.block(async move {
            s.move_to(at.x, at.y).await?;
            let clicks = |by: i32| wheel_clicks(by).cast_signed() * by.signum();
            s.scroll(clicks(dx), clicks(dy)).await
        })?;
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(at);
        Ok(())
    }

    /// Where deskmage last put the pointer. Wayland does not tell apps
    /// where it is, so before deskmage has moved it this is unsupported.
    fn cursor_position(&self) -> PlatformResult<Point> {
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
        assert_eq!(
            take(&log),
            [
                "Keysym 0x61 1",
                "Keysym 0x61 0",
                "Keysym 0x10020ac 1",
                "Keysym 0x10020ac 0",
                "Keysym 0xff0d 1",
                "Keysym 0xff0d 0",
                "Keysym 0xff1b 1",
                "MotionAbsolute 42 10 10",
                "Wheel 0 -2",
            ]
        );
        // Another app is active: nothing is typed.
        assert!(input.post_text("x", KeyDest::Pid(1)).is_err());
        assert!(take(&log).is_empty());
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

    #[test]
    fn closing_ends_the_session() {
        let (input, log, _server) = input(None, None);
        drop(input);
        assert_eq!(take(&log), ["Close"]);
    }
}
