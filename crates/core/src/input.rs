//! Tracked, fusible input.
//!
//! Every synthetic key-down / mouse-down the agent issues goes through
//! [`SafeInput`], which records what is held. [`SafeInput::emergency_release`]
//! (called synchronously from the kill switch) blows a **fuse** and posts the
//! matching key-ups / button-ups, so:
//!
//! * after it returns, nothing the agent pressed is still held, and
//! * no new key-down / button-down can be posted until a human re-arms input.
//!
//! The fuse check and the post happen under the same lock as the release, so
//! there is no window in which a concurrent step can sneak a press in after
//! the release (property-tested with racing threads).
//!
//! Nor does it send the pointer where no screen is: every system takes it to
//! the nearest edge of one then, and what is there would get the click.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::action::MouseButton;
use crate::geometry::{Point, Rect};
use crate::keys::{Key, KeyCombo, Modifier, Modifiers};
use crate::platform::{KeyDest, MouseEvent, MouseEventKind, PlatformError, PlatformInput};

#[derive(Debug, Error, Clone, PartialEq)]
pub enum InputError {
    #[error("input is fused by the kill switch; a human must re-arm it")]
    Fused,
    #[error("refusing synthetic input inside a protected region at {0:?}")]
    Guarded(Point),
    #[error(transparent)]
    Platform(#[from] PlatformError),
}

/// What an emergency release did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReleaseReport {
    pub keys: Vec<Key>,
    pub buttons: Vec<MouseButton>,
    pub elapsed: Duration,
    pub errors: Vec<String>,
}

#[derive(Debug, Default)]
struct Held {
    /// Keys in press order, with their destination.
    keys: Vec<(Key, KeyDest)>,
    buttons: Vec<MouseButton>,
    pointer: Option<Point>,
}

/// Input wrapper enforcing held-key tracking, the kill fuse and protected
/// regions (e.g. the overlay's own review card, which synthetic input must
/// never be able to click).
pub struct SafeInput {
    backend: Arc<dyn PlatformInput>,
    held: Mutex<Held>,
    fused: AtomicBool,
    guards: Mutex<Vec<Rect>>,
}

impl std::fmt::Debug for SafeInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SafeInput")
            .field("fused", &self.is_fused())
            .finish_non_exhaustive()
    }
}

impl SafeInput {
    pub fn new(backend: Arc<dyn PlatformInput>) -> Self {
        Self {
            backend,
            held: Mutex::new(Held::default()),
            fused: AtomicBool::new(false),
            guards: Mutex::new(Vec::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Held> {
        // Safety-critical paths must survive a panic elsewhere.
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn backend(&self) -> &Arc<dyn PlatformInput> {
        &self.backend
    }

    pub fn is_fused(&self) -> bool {
        self.fused.load(Ordering::SeqCst)
    }

    /// Re-arm after an emergency stop. Only human-originated paths call this.
    pub fn rearm(&self) {
        self.fused.store(false, Ordering::SeqCst);
    }

    /// Refuse all synthetic input from now on, without releasing anything
    /// (the kill switch fuses under its own lock, then releases).
    pub fn fuse(&self) {
        self.fused.store(true, Ordering::SeqCst);
    }

    pub fn set_guard_rects(&self, rects: Vec<Rect>) {
        *self.guards.lock().unwrap_or_else(|e| e.into_inner()) = rects;
    }

    /// The regions synthetic clicks are refused in (e.g. a review card).
    pub fn guard_rects(&self) -> Vec<Rect> {
        self.guards
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn check_guard(&self, p: Point) -> Result<(), InputError> {
        let guards = self.guards.lock().unwrap_or_else(|e| e.into_inner());
        if guards.iter().any(|r| r.contains(p)) {
            Err(InputError::Guarded(p))
        } else {
            Ok(())
        }
    }

    pub fn held_keys(&self) -> Vec<Key> {
        self.lock().keys.iter().map(|(k, _)| *k).collect()
    }

    pub fn held_buttons(&self) -> Vec<MouseButton> {
        self.lock().buttons.clone()
    }

    pub fn key_down(&self, key: Key, dest: KeyDest) -> Result<(), InputError> {
        let mut held = self.lock();
        if self.is_fused() {
            return Err(InputError::Fused);
        }
        self.backend.post_key(key, true, dest)?;
        held.keys.push((key, dest));
        Ok(())
    }

    /// Releasing is always allowed; releasing something not held is a no-op
    /// (never posts stray key-ups). What could not be released stays held:
    /// the next release tries again.
    pub fn key_up(&self, key: Key, dest: KeyDest) -> Result<(), InputError> {
        let mut held = self.lock();
        if let Some(pos) = held.keys.iter().rposition(|(k, d)| *k == key && *d == dest) {
            self.backend.post_key(key, false, dest)?;
            held.keys.remove(pos);
        }
        Ok(())
    }

    /// [`Self::key_up`] for each of `keys`, even if one fails.
    fn keys_up(
        &self,
        keys: impl IntoIterator<Item = Key>,
        dest: KeyDest,
    ) -> Result<(), InputError> {
        let up = keys.into_iter().map(|k| self.key_up(k, dest));
        up.fold(Ok(()), Result::and)
    }

    /// Press a combo: modifiers down in canonical order, key down/up,
    /// modifiers up in reverse. On failure, whatever this call pressed is
    /// released before returning.
    pub fn tap(&self, combo: &KeyCombo, dest: KeyDest) -> Result<(), InputError> {
        let mut pressed: Vec<Key> = Vec::new();
        let down = self.keys_down(combo, dest, &mut pressed);
        let up = self.keys_up(pressed.into_iter().rev(), dest);
        down.and(up)
    }

    /// The keys of `combo` down. Those that are, are in `pressed` then.
    fn keys_down(
        &self,
        combo: &KeyCombo,
        dest: KeyDest,
        pressed: &mut Vec<Key>,
    ) -> Result<(), InputError> {
        for key in combo.mods.iter().map(Key::Modifier).chain([combo.key]) {
            self.key_down(key, dest)?;
            pressed.push(key);
        }
        Ok(())
    }

    /// [`Self::tap`], but the keys of a shortcut stay down for as long as
    /// [`PlatformInput::shortcut_lasts`], or until `stop`.
    pub async fn press(
        &self,
        combo: &KeyCombo,
        dest: KeyDest,
        stop: &CancellationToken,
    ) -> Result<(), InputError> {
        let lasts = self.backend.shortcut_lasts();
        if combo.mods.is_empty() || lasts.is_zero() {
            return self.tap(combo, dest);
        }
        let mut pressed: Vec<Key> = Vec::new();
        let down = self.keys_down(combo, dest, &mut pressed);
        if down.is_ok() {
            let over = tokio::time::Instant::now() + lasts;
            tokio::select! {
                () = stop.cancelled() => {}
                () = tokio::time::sleep_until(over) => {}
            }
        }
        let up = self.keys_up(pressed.into_iter().rev(), dest);
        down.and(up)
    }

    /// Type unicode text one character at a time, checking the fuse between
    /// characters (abort granularity: one character).
    pub fn type_text(&self, text: &str, dest: KeyDest) -> Result<(), InputError> {
        let mut buf = [0u8; 4];
        for c in text.chars() {
            let _held = self.lock();
            if self.is_fused() {
                return Err(InputError::Fused);
            }
            self.backend.post_text(c.encode_utf8(&mut buf), dest)?;
        }
        Ok(())
    }

    pub fn mouse_move(&self, at: Point) -> Result<(), InputError> {
        let mut held = self.lock();
        if self.is_fused() {
            return Err(InputError::Fused);
        }
        let kind = match held.buttons.last() {
            Some(b) => MouseEventKind::Drag(*b),
            None => MouseEventKind::Move,
        };
        self.backend.reaches(at)?;
        self.backend.post_mouse(MouseEvent {
            kind,
            at,
            click_count: 1,
            modifiers: Modifiers::NONE,
        })?;
        held.pointer = Some(at);
        Ok(())
    }

    pub fn mouse_down(
        &self,
        button: MouseButton,
        at: Point,
        click_count: u8,
        modifiers: Modifiers,
    ) -> Result<(), InputError> {
        self.check_guard(at)?;
        let mut held = self.lock();
        if self.is_fused() {
            return Err(InputError::Fused);
        }
        self.backend.reaches(at)?;
        self.backend.post_mouse(MouseEvent {
            kind: MouseEventKind::Down(button),
            at,
            click_count,
            modifiers,
        })?;
        held.buttons.push(button);
        held.pointer = Some(at);
        Ok(())
    }

    pub fn mouse_up(
        &self,
        button: MouseButton,
        at: Point,
        click_count: u8,
        modifiers: Modifiers,
    ) -> Result<(), InputError> {
        let mut held = self.lock();
        if let Some(pos) = held.buttons.iter().rposition(|b| *b == button) {
            self.backend.post_mouse(MouseEvent {
                kind: MouseEventKind::Up(button),
                at,
                click_count,
                modifiers,
            })?;
            held.buttons.remove(pos);
        }
        Ok(())
    }

    /// Click at a point, holding `modifiers` (as real key-downs, so apps that
    /// read the modifier state see them) for the duration of the click. Each
    /// press lasts as long as it has to here, unless `stop` comes first.
    pub async fn click(
        &self,
        at: Point,
        button: MouseButton,
        count: u8,
        modifiers: &[Modifier],
        stop: &CancellationToken,
    ) -> Result<(), InputError> {
        self.check_guard(at)?;
        self.backend.reaches(at)?;
        let (mods, dest) = (Modifiers::from_list(modifiers), KeyDest::Hid);
        let lasts = self.backend.press_lasts();
        let mut pressed: Vec<Modifier> = Vec::new();
        let result = async {
            for m in mods.iter() {
                self.key_down(Key::Modifier(m), dest)?;
                pressed.push(m);
            }
            self.mouse_move(at)?;
            for n in 1..=count.max(1) {
                self.mouse_down(button, at, n, mods)?;
                if !lasts.is_zero() {
                    let over = tokio::time::Instant::now() + lasts;
                    tokio::select! {
                        () = stop.cancelled() => {}
                        () = tokio::time::sleep_until(over) => {}
                    }
                }
                self.mouse_up(button, at, n, mods)?;
            }
            Ok(())
        }
        .await;
        let up = self.keys_up(pressed.into_iter().rev().map(Key::Modifier), dest);
        result.and(up)
    }

    /// [`PlatformInput::knock`], unless all input is stopped.
    pub fn knock(&self, dest: KeyDest) -> Result<Duration, InputError> {
        let _held = self.lock();
        if self.is_fused() {
            return Err(InputError::Fused);
        }
        Ok(self.backend.knock(dest)?)
    }

    /// `click`: how far the app goes for one click of the wheel, if that is
    /// known.
    pub fn scroll(
        &self,
        at: Point,
        dx: i32,
        dy: i32,
        click: Option<f64>,
    ) -> Result<(), InputError> {
        let _held = self.lock();
        if self.is_fused() {
            return Err(InputError::Fused);
        }
        self.backend.reaches(at)?;
        match click {
            Some(click) => self.backend.post_wheel(at, dx, dy, click)?,
            None => self.backend.post_scroll(at, dx, dy)?,
        }
        Ok(())
    }

    /// Release all of `held`. What could not be released stays in it.
    fn release_locked(&self, held: &mut Held, started: Instant) -> ReleaseReport {
        let mut report = ReleaseReport::default();
        let at = held.pointer.unwrap_or_default();
        for b in std::mem::take(&mut held.buttons).into_iter().rev() {
            match self.backend.post_mouse(MouseEvent {
                kind: MouseEventKind::Up(b),
                at,
                click_count: 1,
                modifiers: Modifiers::NONE,
            }) {
                Ok(()) => report.buttons.push(b),
                Err(e) => {
                    report.errors.push(e.to_string());
                    held.buttons.insert(0, b);
                }
            }
        }
        // Ordinary keys first, then modifiers, each in reverse press order.
        let (mods, keys): (Vec<_>, Vec<_>) = std::mem::take(&mut held.keys)
            .into_iter()
            .partition(|(k, _)| k.is_modifier());
        for (k, dest) in keys.into_iter().rev().chain(mods.into_iter().rev()) {
            match self.backend.post_key(k, false, dest) {
                Ok(()) => report.keys.push(k),
                Err(e) => {
                    report.errors.push(e.to_string());
                    held.keys.insert(0, (k, dest));
                }
            }
        }
        report.elapsed = started.elapsed();
        report
    }

    /// Blow the fuse, then release everything held.
    pub fn emergency_release(&self) -> ReleaseReport {
        let started = Instant::now();
        self.fused.store(true, Ordering::SeqCst);
        let mut held = self.lock();
        self.release_locked(&mut held, started)
    }

    /// Release everything held without fusing (after a failed step).
    pub fn release_held(&self) -> ReleaseReport {
        let started = Instant::now();
        let mut held = self.lock();
        self.release_locked(&mut held, started)
    }
}

/// A recording [`PlatformInput`] for tests: tracks the OS-level pressed
/// state exactly as a real event system would.
#[cfg(any(test, feature = "testkit"))]
pub mod recording {
    use super::*;
    use crate::platform::{RawEventHandler, StreamHandle, TooltipHere};
    use crate::sovereignty::RawInputEvent;
    use std::sync::atomic::AtomicU64;

    /// The installed physical-input tap, if any.
    #[derive(Default)]
    pub struct TapSlot(Arc<Mutex<Option<(u64, RawEventHandler)>>>, AtomicU64);

    impl std::fmt::Debug for TapSlot {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let installed = self.0.lock().map(|t| t.is_some()).unwrap_or(false);
            f.debug_struct("TapSlot")
                .field("installed", &installed)
                .finish()
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    pub enum Posted {
        Key {
            key: Key,
            down: bool,
            dest: KeyDest,
        },
        Text(String),
        Mouse(MouseEvent),
        Scroll {
            at: Point,
            dx: i32,
            dy: i32,
            click: Option<f64>,
        },
        /// A key that means nothing.
        Knock(KeyDest),
    }

    #[derive(Debug, Default)]
    pub struct RecordingInput {
        pub log: Mutex<Vec<(Instant, Posted)>>,
        pub os_keys: Mutex<Vec<Key>>,
        pub os_buttons: Mutex<Vec<MouseButton>>,
        pub tap: TapSlot,
        /// What the next looks for a tooltip under the pointer find, the
        /// last one first. Then there is none.
        pub tooltips: Mutex<Vec<TooltipHere>>,
        /// How many of the next releases fail: the key or button stays down.
        pub stuck: Mutex<usize>,
        /// How long a button has to be down here.
        pub lasts: Duration,
        /// How long the keys of a shortcut have to be.
        pub shortcut: Duration,
        /// How long a knock takes to arrive here.
        pub knock: Duration,
        /// The screens, where there are ends to them.
        pub screens: Vec<Rect>,
    }

    impl RecordingInput {
        /// Deliver `ev` to the installed tap, as the OS would, on the
        /// calling thread. False when no tap is installed.
        pub fn inject(&self, ev: &RawInputEvent) -> bool {
            let mut tap = self.tap.0.lock().unwrap();
            match tap.as_mut() {
                Some((_, handler)) => {
                    handler(ev);
                    true
                }
                None => false,
            }
        }
        pub fn posted(&self) -> Vec<Posted> {
            self.log
                .lock()
                .unwrap()
                .iter()
                .map(|(_, p)| p.clone())
                .collect()
        }
        pub fn os_held_keys(&self) -> Vec<Key> {
            self.os_keys.lock().unwrap().clone()
        }
        pub fn os_held_buttons(&self) -> Vec<MouseButton> {
            self.os_buttons.lock().unwrap().clone()
        }
        fn turned(&self, at: Point, dx: i32, dy: i32, click: Option<f64>) {
            let wheel = Posted::Scroll { at, dx, dy, click };
            self.log.lock().unwrap().push((Instant::now(), wheel));
        }
        fn releases(&self) -> Result<(), PlatformError> {
            let mut stuck = self.stuck.lock().unwrap();
            let up = stuck.checked_sub(1).map(|left| *stuck = left).is_none();
            up.then_some(())
                .ok_or_else(|| PlatformError::Timeout("a release".into()))
        }
    }

    impl PlatformInput for RecordingInput {
        fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> Result<(), PlatformError> {
            if !down {
                self.releases()?;
            }
            let mut os = self.os_keys.lock().unwrap();
            if down {
                os.push(key);
            } else if let Some(p) = os.iter().rposition(|k| *k == key) {
                os.remove(p);
            }
            self.log
                .lock()
                .unwrap()
                .push((Instant::now(), Posted::Key { key, down, dest }));
            Ok(())
        }
        fn post_text(&self, text: &str, _dest: KeyDest) -> Result<(), PlatformError> {
            self.log
                .lock()
                .unwrap()
                .push((Instant::now(), Posted::Text(text.to_string())));
            Ok(())
        }
        fn post_mouse(&self, ev: MouseEvent) -> Result<(), PlatformError> {
            if matches!(ev.kind, MouseEventKind::Up(_)) {
                self.releases()?;
            }
            let mut os = self.os_buttons.lock().unwrap();
            match ev.kind {
                MouseEventKind::Down(b) => os.push(b),
                MouseEventKind::Up(b) => {
                    if let Some(p) = os.iter().rposition(|x| *x == b) {
                        os.remove(p);
                    }
                }
                _ => {}
            }
            self.log
                .lock()
                .unwrap()
                .push((Instant::now(), Posted::Mouse(ev)));
            Ok(())
        }
        fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> Result<(), PlatformError> {
            self.turned(at, dx, dy, None);
            Ok(())
        }
        fn post_wheel(&self, at: Point, dx: i32, dy: i32, click: f64) -> Result<(), PlatformError> {
            self.turned(at, dx, dy, Some(click));
            Ok(())
        }
        fn press_lasts(&self) -> Duration {
            self.lasts
        }
        fn shortcut_lasts(&self) -> Duration {
            self.shortcut
        }
        fn knock(&self, dest: KeyDest) -> Result<Duration, PlatformError> {
            if !self.knock.is_zero() {
                let mut log = self.log.lock().unwrap();
                log.push((Instant::now(), Posted::Knock(dest)));
            }
            Ok(self.knock)
        }
        fn reaches(&self, at: Point) -> Result<(), PlatformError> {
            crate::platform::on_a_screen(&self.screens, at)
        }
        fn cursor_position(&self) -> Result<Point, PlatformError> {
            Ok(Point::default())
        }
        fn tooltip_here(&self) -> Result<TooltipHere, PlatformError> {
            let next = self.tooltips.lock().unwrap().pop();
            Ok(next.unwrap_or(TooltipHere::No))
        }
        fn watch_physical_input(
            &self,
            handler: RawEventHandler,
        ) -> Result<StreamHandle, PlatformError> {
            let id = self.tap.1.fetch_add(1, Ordering::SeqCst);
            *self.tap.0.lock().unwrap() = Some((id, handler));
            let slot = self.tap.0.clone();
            Ok(StreamHandle::new(move || {
                let mut tap = slot.lock().unwrap();
                if tap.as_ref().is_some_and(|(i, _)| *i == id) {
                    *tap = None;
                }
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::task::{Context, Poll, Waker};

    use super::recording::*;
    use super::*;
    use crate::keys::NamedKey;

    fn setup() -> (Arc<RecordingInput>, SafeInput) {
        let rec = Arc::new(RecordingInput::default());
        let input = SafeInput::new(rec.clone());
        (rec, input)
    }

    /// One click where no press has to last: it is over at once.
    fn click(input: &SafeInput, at: Point, mods: &[Modifier]) -> Result<(), InputError> {
        let stop = CancellationToken::new();
        let click = std::pin::pin!(input.click(at, MouseButton::Left, 1, mods, &stop));
        match click.poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(clicked) => clicked,
            Poll::Pending => panic!("the click waits"),
        }
    }

    #[test]
    fn tap_leaves_nothing_held() {
        let (rec, input) = setup();
        input
            .tap(&"cmd+shift+t".parse().unwrap(), KeyDest::Hid)
            .unwrap();
        assert!(input.held_keys().is_empty());
        assert!(rec.os_held_keys().is_empty());
        let downs: Vec<_> = rec
            .posted()
            .into_iter()
            .filter_map(|p| match p {
                Posted::Key {
                    key, down: true, ..
                } => Some(key),
                _ => None,
            })
            .collect();
        assert_eq!(
            downs,
            vec![
                Key::Modifier(Modifier::Command),
                Key::Modifier(Modifier::Shift),
                Key::Char('t')
            ]
        );
    }

    #[test]
    fn emergency_release_frees_everything_and_fuses() {
        let (rec, input) = setup();
        input
            .key_down(Key::Modifier(Modifier::Command), KeyDest::Hid)
            .unwrap();
        input
            .key_down(Key::Modifier(Modifier::Shift), KeyDest::Pid(42))
            .unwrap();
        input.key_down(Key::Char('a'), KeyDest::Hid).unwrap();
        input
            .mouse_down(MouseButton::Left, Point::new(5.0, 5.0), 1, Modifiers::NONE)
            .unwrap();
        let report = input.emergency_release();
        assert_eq!(
            report.keys,
            vec![
                Key::Char('a'),
                Key::Modifier(Modifier::Shift),
                Key::Modifier(Modifier::Command)
            ]
        );
        assert_eq!(report.buttons, vec![MouseButton::Left]);
        assert!(rec.os_held_keys().is_empty() && rec.os_held_buttons().is_empty());
        assert!(
            report.elapsed < Duration::from_millis(5),
            "release took {:?}",
            report.elapsed
        );
        // Fused: no new presses, typing or clicks.
        assert_eq!(
            input.key_down(Key::Char('b'), KeyDest::Hid),
            Err(InputError::Fused)
        );
        assert_eq!(input.type_text("x", KeyDest::Hid), Err(InputError::Fused));
        assert_eq!(
            input.tap(&KeyCombo::named(NamedKey::Return), KeyDest::Hid),
            Err(InputError::Fused)
        );
        assert!(
            rec.os_held_keys().is_empty(),
            "a failed tap must not leave modifiers down"
        );
        input.rearm();
        assert!(input.key_down(Key::Char('b'), KeyDest::Hid).is_ok());
    }

    /// The desktop does not take a release: all else comes up, and what is
    /// still down does with the next release.
    #[test]
    fn what_could_not_be_released_is_released_later() {
        let combo: KeyCombo = "cmd+shift+t".parse().unwrap();
        for stuck in 1..=3 {
            let (rec, input) = setup();
            *rec.stuck.lock().unwrap() = stuck;
            assert!(input.tap(&combo, KeyDest::Hid).is_err());
            assert_eq!(rec.os_held_keys().len(), stuck);
            assert_eq!(input.held_keys(), rec.os_held_keys());
            let report = input.release_held();
            assert_eq!((report.keys.len(), report.errors.len()), (stuck, 0));
            assert!(rec.os_held_keys().is_empty() && input.held_keys().is_empty());
        }
        let (rec, input) = setup();
        *rec.stuck.lock().unwrap() = 2;
        let at = Point::new(5.0, 5.0);
        let click = click(&input, at, &[Modifier::Command]);
        assert!(click.is_err());
        assert_eq!(rec.os_held_buttons(), [MouseButton::Left]);
        assert_eq!(input.held_keys(), [Key::Modifier(Modifier::Command)]);
        // Not this time either, for one of them.
        *rec.stuck.lock().unwrap() = 1;
        let report = input.emergency_release();
        assert_eq!((report.keys.len(), report.errors.len()), (1, 1));
        assert_eq!(input.held_buttons(), rec.os_held_buttons());
        assert_eq!(input.release_held().buttons, [MouseButton::Left]);
        assert!(rec.os_held_buttons().is_empty() && input.held_buttons().is_empty());
        // Nothing is let go twice.
        let posted = rec.posted().len();
        input.release_held();
        assert_eq!(rec.posted().len(), posted);
    }

    #[test]
    fn key_up_of_unheld_key_posts_nothing() {
        let (rec, input) = setup();
        input.key_up(Key::Char('z'), KeyDest::Hid).unwrap();
        assert!(rec.posted().is_empty());
    }

    #[test]
    fn guarded_regions_reject_synthetic_clicks() {
        let (rec, input) = setup();
        input.set_guard_rects(vec![Rect::new(100.0, 100.0, 50.0, 20.0)]);
        let r = click(&input, Point::new(110.0, 105.0), &[Modifier::Command]);
        assert!(matches!(r, Err(InputError::Guarded(_))));
        assert!(rec.posted().is_empty());
        assert!(click(&input, Point::new(10.0, 10.0), &[]).is_ok());
    }

    /// Where a press that is too short counts for nothing, the button stays
    /// down for long enough, each time. A stop does not wait for that.
    #[tokio::test(start_paused = true)]
    async fn a_press_lasts_as_long_as_it_has_to() {
        let lasts = Duration::from_millis(60);
        let (at, mods) = (Point::new(5.0, 5.0), [Modifier::Command]);
        for (stops, fused) in [(false, false), (true, false), (true, true)] {
            let rec = Arc::new(RecordingInput {
                lasts,
                ..Default::default()
            });
            let input = SafeInput::new(rec.clone());
            let stop = CancellationToken::new();
            let started = tokio::time::Instant::now();
            let when = started + lasts / 3;
            let halt = async {
                tokio::time::sleep_until(when).await;
                assert_eq!(rec.os_held_buttons(), [MouseButton::Left]);
                assert_eq!(rec.os_held_keys(), [Key::Modifier(Modifier::Command)]);
                if fused {
                    input.emergency_release();
                }
                if stops {
                    stop.cancel();
                }
            };
            let click = input.click(at, MouseButton::Left, 2, &mods, &stop);
            let (clicked, ()) = tokio::join!(click, halt);
            let took = started.elapsed();
            assert!(rec.os_held_buttons().is_empty() && rec.os_held_keys().is_empty());
            let presses = rec.posted().into_iter().filter(|p| {
                let Posted::Mouse(m) = p else { return false };
                matches!(m.kind, MouseEventKind::Down(_))
            });
            let presses = presses.count();
            match (stops, fused) {
                (false, _) => {
                    assert_eq!((clicked, presses), (Ok(()), 2));
                    assert!(took >= lasts * 2 && took < lasts * 3, "{took:?}");
                }
                (_, true) => assert_eq!((clicked, presses), (Err(InputError::Fused), 1)),
                (_, false) => assert_eq!((clicked, presses), (Ok(()), 2)),
            }
            if stops {
                assert!(took < lasts, "{took:?}");
            }
        }
    }

    /// An app may look only later which keys are down with that of a
    /// shortcut. They are let go when it has, and at once after a stop.
    #[tokio::test(start_paused = true)]
    async fn a_shortcut_lasts_as_long_as_it_has_to() {
        let lasts = Duration::from_millis(60);
        let ctrl_a = [Key::Modifier(Modifier::Control), Key::Char('a')];
        for (combo, stops, fused) in [
            ("ctrl+a", false, false),
            ("ctrl+a", true, false),
            ("ctrl+a", true, true),
            ("a", false, false),
        ] {
            let rec = Arc::new(RecordingInput {
                shortcut: lasts,
                ..Default::default()
            });
            let input = SafeInput::new(rec.clone());
            let stop = CancellationToken::new();
            let started = tokio::time::Instant::now();
            let halt = async {
                tokio::time::sleep_until(started + lasts / 3).await;
                let down = if combo == "a" { &[] } else { &ctrl_a[..] };
                assert_eq!(rec.os_held_keys(), down, "{combo}");
                if fused {
                    input.emergency_release();
                }
                if stops {
                    stop.cancel();
                }
            };
            let combo_ = combo.parse().unwrap();
            let press = input.press(&combo_, KeyDest::Hid, &stop);
            let (pressed, ()) = tokio::join!(press, halt);
            assert_eq!(pressed, Ok(()), "{combo}");
            let whole = combo == "ctrl+a" && !stops;
            assert_eq!(started.elapsed() >= lasts, whole, "{combo}");
            assert!(rec.os_held_keys().is_empty() && input.held_keys().is_empty());
            let ups = rec.posted().into_iter().filter_map(|p| match p {
                Posted::Key { key, down, .. } if !down => Some(key),
                _ => None,
            });
            let let_go: Vec<_> = match combo {
                "a" => vec![Key::Char('a')],
                _ => ctrl_a.into_iter().rev().collect(),
            };
            assert_eq!(ups.collect::<Vec<_>>(), let_go, "{combo}");
        }
    }

    /// Race the kill switch against a thread hammering combos and typing:
    /// once `emergency_release` returns, nothing may be held and nothing new
    /// may be pressed.
    #[test]
    fn release_wins_every_race() {
        for round in 0..200 {
            let (rec, input) = setup();
            let input = Arc::new(input);
            let worker = {
                let input = input.clone();
                std::thread::spawn(move || {
                    for i in 0..10_000u32 {
                        let combo: KeyCombo = if i % 2 == 0 {
                            "cmd+alt+shift+k".parse().unwrap()
                        } else {
                            "ctrl+x".parse().unwrap()
                        };
                        if input.tap(&combo, KeyDest::Hid).is_err() {
                            break;
                        }
                        if click(&input, Point::new(1.0, 1.0), &[Modifier::Shift]).is_err() {
                            break;
                        }
                    }
                })
            };
            if round % 2 == 0 {
                std::thread::yield_now();
            }
            input.emergency_release();
            let posted_at_release = rec.posted().len();
            worker.join().unwrap();
            assert!(input.held_keys().is_empty());
            assert!(
                rec.os_held_keys().is_empty(),
                "round {round}: OS still holds {:?}",
                rec.os_held_keys()
            );
            assert!(rec.os_held_buttons().is_empty());
            // After the release returned, only releases may follow.
            for p in &rec.posted()[posted_at_release..] {
                match p {
                    Posted::Key { down: true, .. } => {
                        panic!("round {round}: key pressed after release")
                    }
                    Posted::Mouse(MouseEvent {
                        kind: MouseEventKind::Down(_),
                        ..
                    }) => panic!("round {round}: button pressed after release"),
                    _ => {}
                }
            }
        }
    }
}
